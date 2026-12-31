use std::ffi::OsString;
use std::fs::File;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::process::Command;

use std::os::windows::ffi::OsStringExt;
use windows_sys::Win32::System::SystemInformation::GetSystemDirectoryW;

const SSH_HELP: &str = "ssh - connect to a remote host using Windows OpenSSH\n\nUsage: ssh [OPTION]... [USER@]HOST [COMMAND [ARG]...]\n\nThe Windows OpenSSH client handles authentication, host keys and SSH config.\nOptions are passed to that client unchanged.\n\n  -p PORT       connect to a nondefault port\n  -i FILE       use an identity file\n  -F FILE       read an alternative SSH configuration\n  -J HOST       connect through a jump host\n  -L SPEC       forward a local port\n  -N            do not execute a remote command\n  -T / -t       disable or request a pseudo-terminal\n  -v            show connection diagnostics\n  -o OPTION     set an OpenSSH configuration option\n      --help    display this help\n\nExamples\n  ssh user@example.com\n  ssh -p 2222 user@example.com hostname\n  ssh -i ~/.ssh/id_ed25519 user@example.com\n\nSet WBASH_OPENSSH_DIR to use a different trusted OpenSSH installation.\n";

const SCP_HELP: &str = "scp - copy local files or transfer files with Windows OpenSSH\n\nUsage: scp [OPTION]... SOURCE... TARGET\n\nRemote paths use USER@HOST:PATH. Remote transfers use the installed OpenSSH\nclient. Local copies support Unicode paths and the -r, -p, -q and -C options.\n\n  -P PORT       connect to a nondefault port\n  -i FILE       use an identity file\n  -F FILE       read an alternative SSH configuration\n  -J HOST       connect through a jump host\n  -r            copy directories recursively\n  -p            preserve file times and modes where supported\n  -C            enable compression\n  -o OPTION     set an OpenSSH configuration option\n      --help    display this help\n\nExamples\n  scp report.txt user@example.com:/tmp/report.txt\n  scp -r folder user@example.com:/tmp/folder\n  scp user@example.com:/tmp/report.txt .\n\nSet WBASH_OPENSSH_DIR to use a different trusted OpenSSH installation.\n";

pub fn ssh(
    arguments: &[OsString],
    _input: &mut dyn Read,
    output: &mut dyn Write,
    errors: &mut dyn Write,
) -> i32 {
    run("ssh", SSH_HELP, arguments, output, errors)
}

pub fn scp(
    arguments: &[OsString],
    _input: &mut dyn Read,
    output: &mut dyn Write,
    errors: &mut dyn Write,
) -> i32 {
    if let Some(status) = crate::scp_local::copy(arguments, errors) {
        return status;
    }
    run("scp", SCP_HELP, arguments, output, errors)
}

fn run(
    name: &str,
    help: &str,
    arguments: &[OsString],
    output: &mut dyn Write,
    errors: &mut dyn Write,
) -> i32 {
    if arguments
        .first()
        .is_some_and(|argument| argument == "--help")
    {
        return if output.write_all(help.as_bytes()).is_ok() {
            0
        } else {
            1
        };
    }
    let executable = match client_path(name) {
        Ok(path) => path,
        Err(error) => {
            let _ = writeln!(errors, "{name}: {error}");
            return 127;
        }
    };
    match Command::new(executable).args(arguments).status() {
        Ok(status) => status.code().unwrap_or(1),
        Err(error) => {
            let _ = writeln!(errors, "{name}: cannot start OpenSSH client: {error}");
            1
        }
    }
}

fn client_path(name: &str) -> io::Result<PathBuf> {
    let directory = if let Some(directory) = std::env::var_os("WBASH_OPENSSH_DIR")
        && !directory.is_empty()
    {
        PathBuf::from(directory)
    } else {
        let mut buffer = vec![0u16; 32_768];
        let length = unsafe { GetSystemDirectoryW(buffer.as_mut_ptr(), buffer.len() as u32) };
        if length == 0 {
            return Err(io::Error::last_os_error());
        }
        if length as usize >= buffer.len() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "system directory path is too long",
            ));
        }
        PathBuf::from(OsString::from_wide(&buffer[..length as usize])).join("OpenSSH")
    };
    let path = directory.join(format!("{name}.exe"));
    if !path.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            "OpenSSH client not found. Install the Windows OpenSSH Client or set WBASH_OPENSSH_DIR",
        ));
    }
    let current = std::env::current_exe()?;
    if same_executable(&path, &current)? {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "OpenSSH client points to wbash",
        ));
    }
    std::path::absolute(path)
}

fn same_executable(left: &Path, right: &Path) -> io::Result<bool> {
    if std::fs::canonicalize(left)? == std::fs::canonicalize(right)? {
        return Ok(true);
    }
    let mut left = File::open(left)?;
    let mut right = File::open(right)?;
    let length = left.metadata()?.len();
    if length != right.metadata()?.len() {
        return Ok(false);
    }
    let mut left_buffer = [0u8; 8192];
    let mut right_buffer = [0u8; 8192];
    let mut remaining = length;
    while remaining != 0 {
        let count = remaining.min(left_buffer.len() as u64) as usize;
        left.read_exact(&mut left_buffer[..count])?;
        right.read_exact(&mut right_buffer[..count])?;
        if left_buffer[..count] != right_buffer[..count] {
            return Ok(false);
        }
        remaining -= count as u64;
    }
    Ok(true)
}
