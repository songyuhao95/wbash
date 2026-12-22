use std::fs;
use std::io::{self, BufRead, Read, Write};
use std::path::Path;

use crate::files::{display_path, windows_path};
use crate::search::is_reparse_point;

const MAGIC: &[u8; 8] = b"\0mlocate";

pub(super) struct Database<R> {
    input: R,
    pub root: String,
    pub visibility: bool,
    pub bytes_read: u64,
}

impl<R: BufRead> Database<R> {
    pub fn open(mut input: R) -> io::Result<Self> {
        let mut header = [0; 16];
        input.read_exact(&mut header)?;
        if &header[..8] != MAGIC || header[12] != 0 || header[13] > 1 {
            return Err(invalid("invalid mlocate database header"));
        }
        let config_size = u32::from_be_bytes(header[8..12].try_into().unwrap());
        let mut database = Self {
            input,
            root: String::new(),
            visibility: header[13] != 0,
            bytes_read: 16,
        };
        database.root = database.read_string()?;
        if database.root.is_empty() {
            return Err(invalid("database root is empty"));
        }
        let copied = io::copy(
            &mut (&mut database.input).take(u64::from(config_size)),
            &mut io::sink(),
        )?;
        if copied != u64::from(config_size) {
            return Err(invalid("truncated database configuration"));
        }
        database.bytes_read += copied;
        Ok(database)
    }

    pub fn directory(&mut self) -> io::Result<Option<String>> {
        if self.input.fill_buf()?.is_empty() {
            return Ok(None);
        }
        self.input.read_exact(&mut [0; 16])?;
        self.bytes_read += 16;
        self.read_string().map(Some)
    }

    pub fn entry(&mut self) -> io::Result<Option<String>> {
        let mut kind = [0];
        self.input.read_exact(&mut kind)?;
        self.bytes_read += 1;
        match kind[0] {
            0 | 1 => self.read_string().map(Some),
            2 => Ok(None),
            _ => Err(invalid("invalid directory entry type")),
        }
    }

    fn read_string(&mut self) -> io::Result<String> {
        let mut bytes = Vec::new();
        let length = (&mut self.input).take(131_073).read_until(0, &mut bytes)?;
        if bytes.pop() != Some(0) {
            return Err(invalid("missing database string terminator"));
        }
        self.bytes_read += length as u64;
        String::from_utf8(bytes).map_err(|_| invalid("database path is not UTF-8"))
    }
}

#[derive(Default)]
pub(super) struct Pruning {
    pub names: Vec<String>,
    pub paths: Vec<String>,
    pub filesystems: Vec<String>,
    pub debug: bool,
}

pub(super) fn create(
    root: &Path,
    destination: &Path,
    visibility: bool,
    pruning: &Pruning,
    verbose: Option<&mut dyn Write>,
    errors: &mut dyn Write,
) -> io::Result<()> {
    let parent = destination
        .parent()
        .filter(|path| !path.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let mut file = tempfile::Builder::new()
        .prefix(".wbash-locate-")
        .tempfile_in(parent)?;
    let root = path_text(root);
    let temporary = display_path(&fs::canonicalize(file.path())?);
    let mut output = io::BufWriter::new(file.as_file_mut());
    output.write_all(MAGIC)?;
    output.write_all(&[0, 0, 0, 0, 0, u8::from(visibility), 0, 0])?;
    write_string(&mut output, &root)?;
    let mut directories = vec![root.clone()];
    let mut verbose = verbose;
    while let Some(directory) = directories.pop() {
        let path = windows_path(directory.as_ref());
        if pruning
            .paths
            .iter()
            .any(|value| path_equal(value, &directory))
            || directory == root && pruned_filesystem(&path, &pruning.filesystems)?
        {
            if pruning.debug {
                writeln!(errors, "updatedb: pruning {}", path.display())?;
            }
            continue;
        }
        let entries = match fs::read_dir(&path) {
            Ok(entries) => entries,
            Err(error) if directory != root => {
                writeln!(errors, "updatedb: {}: {error}", path.display())?;
                continue;
            }
            Err(error) => return Err(error),
        };
        output.write_all(&[0; 16])?;
        write_string(&mut output, &directory)?;
        let mut children = Vec::new();
        for entry in entries {
            let entry = entry?;
            let name = entry.file_name();
            let entry_path = entry.path();
            if entry_path == temporary {
                continue;
            }
            let name = name
                .to_str()
                .ok_or_else(|| invalid("file name is not UTF-8"))?;
            let metadata = match fs::symlink_metadata(&entry_path) {
                Ok(metadata) => metadata,
                Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
                Err(error) => return Err(error),
            };
            let is_directory = metadata.is_dir() && !is_reparse_point(&metadata);
            if let Some(output) = verbose.as_deref_mut() {
                writeln!(output, "{}", entry_path.display())?;
            }
            children.push((name.to_owned(), is_directory));
        }
        children.sort_unstable_by(|left, right| left.0.cmp(&right.0));
        for (name, is_directory) in &children {
            output.write_all(&[u8::from(*is_directory)])?;
            write_string(&mut output, name)?;
        }
        output.write_all(&[2])?;
        for (name, is_directory) in children.into_iter().rev() {
            if !is_directory {
                continue;
            }
            if pruning.names.iter().any(|value| path_equal(value, &name)) {
                if pruning.debug {
                    writeln!(errors, "updatedb: pruning {}/{}", path.display(), name)?;
                }
                continue;
            }
            directories.push(join(&directory, &name));
        }
    }
    output.flush()?;
    output.get_ref().sync_all()?;
    drop(output);
    file.persist(destination)
        .map(drop)
        .map_err(|error| error.error)
}

#[cfg(windows)]
fn pruned_filesystem(path: &Path, filesystems: &[String]) -> io::Result<bool> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::GetVolumeInformationByHandleW;

    if filesystems.is_empty() {
        return Ok(false);
    }
    let root = crate::windows_metadata::open(path, true)?;
    let mut name = [0; 256];
    let result = unsafe {
        GetVolumeInformationByHandleW(
            root.as_raw_handle(),
            std::ptr::null_mut(),
            0,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            name.as_mut_ptr(),
            name.len() as u32,
        )
    };
    if result == 0 {
        return Err(io::Error::last_os_error());
    }
    let end = name
        .iter()
        .position(|&unit| unit == 0)
        .unwrap_or(name.len());
    let name = String::from_utf16_lossy(&name[..end]);
    Ok(filesystems.iter().any(|value| path_equal(value, &name)))
}

#[cfg(not(windows))]
fn pruned_filesystem(_: &Path, _: &[String]) -> io::Result<bool> {
    Ok(false)
}

pub(super) fn path_text(path: &Path) -> String {
    let path = path.to_string_lossy();
    if cfg!(windows) {
        path.replace('\\', "/")
    } else {
        path.into_owned()
    }
}

pub(super) fn join(parent: &str, name: &str) -> String {
    if parent.ends_with('/') {
        format!("{parent}{name}")
    } else {
        format!("{parent}/{name}")
    }
}

fn path_equal(left: &str, right: &str) -> bool {
    if cfg!(windows) {
        left.eq_ignore_ascii_case(right)
    } else {
        left == right
    }
}

fn write_string(output: &mut dyn Write, value: &str) -> io::Result<()> {
    output.write_all(value.as_bytes())?;
    output.write_all(&[0])
}

fn invalid(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}
