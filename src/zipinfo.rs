use std::ffi::OsString;
use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::Path;

use zip::read::ZipFile;
use zip::{DateTime, ZipArchive};

use crate::files::windows_path;
use crate::glob::matches_pattern;
use crate::zip_archive::archive_path;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Listing {
    Names,
    Short,
    Ratio,
    Long,
}

#[derive(Default)]
struct Options {
    archive: OsString,
    listing: Option<Listing>,
    header: bool,
    totals: bool,
    comment: bool,
    quiet_names: bool,
    insensitive: bool,
    decimal_time: bool,
    include: Vec<String>,
    exclude: Vec<String>,
}

impl Options {
    fn parse(arguments: &[OsString]) -> Result<Self, String> {
        let mut options = Self::default();
        let mut excluding = false;
        let mut flags = true;
        for argument in arguments {
            let text = argument.to_string_lossy();
            if flags && text == "--" {
                flags = false;
            } else if flags && text == "-x" && !options.archive.is_empty() {
                excluding = true;
            } else if flags && text.starts_with('-') && text.len() > 1 {
                for flag in text[1..].chars() {
                    match flag {
                        '1' | '2' => {
                            options.listing = Some(Listing::Names);
                            options.quiet_names = flag == '1';
                        }
                        's' => options.listing = Some(Listing::Short),
                        'm' => options.listing = Some(Listing::Ratio),
                        'l' => options.listing = Some(Listing::Long),
                        'h' => options.header = true,
                        't' => options.totals = true,
                        'z' => options.comment = true,
                        'C' => options.insensitive = true,
                        'T' => options.decimal_time = true,
                        _ => return Err(format!("invalid option -- '{flag}'")),
                    }
                }
            } else if options.archive.is_empty() {
                options.archive = argument.clone();
            } else if excluding {
                options.exclude.push(text.into_owned());
            } else {
                options.include.push(text.into_owned());
            }
        }
        if options.archive.is_empty() {
            return Err("missing archive operand".into());
        }
        let filtered = !options.include.is_empty() || !options.exclude.is_empty();
        if options.listing.is_none() && (filtered || !options.header && !options.totals) {
            options.listing = Some(Listing::Short);
        }
        if options.listing == Some(Listing::Names) && options.quiet_names {
            options.header = false;
            options.totals = false;
            options.comment = false;
        } else if !filtered
            && matches!(
                options.listing,
                Some(Listing::Short | Listing::Ratio | Listing::Long)
            )
        {
            options.header = true;
            options.totals = true;
        }
        Ok(options)
    }
}

pub fn zipinfo(
    arguments: &[OsString],
    _: &mut dyn Read,
    output: &mut dyn Write,
    errors: &mut dyn Write,
) -> i32 {
    if arguments == [OsString::from("--help")] {
        return i32::from(
            writeln!(
                output,
                "Usage: zipinfo [-12smlhtTzC] ARCHIVE [MEMBER ...] [-x PATTERN ...]"
            )
            .is_err(),
        );
    }
    let options = match Options::parse(arguments) {
        Ok(options) => options,
        Err(error) => {
            let _ = writeln!(errors, "zipinfo: {error}");
            return 10;
        }
    };
    match report(&options, output, errors) {
        Ok(status) => status,
        Err(error) if error.kind() == io::ErrorKind::BrokenPipe => 0,
        Err(error) => {
            let _ = writeln!(errors, "zipinfo: {error}");
            2
        }
    }
}

fn open(requested: &Path, implied: &Path) -> io::Result<(File, bool)> {
    match File::open(requested) {
        Err(error) if error.kind() == io::ErrorKind::NotFound && requested != implied => {
            File::open(implied).map(|file| (file, true))
        }
        result => result.map(|file| (file, false)),
    }
}

fn report(options: &Options, output: &mut dyn Write, errors: &mut dyn Write) -> io::Result<i32> {
    let requested = windows_path(&options.archive);
    let implied = archive_path(&options.archive);
    let (file, used_suffix) = match open(&requested, &implied) {
        Ok(pair) => pair,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            writeln!(
                errors,
                "zipinfo:  cannot find or open {}, {} or {}.ZIP.",
                requested.display(),
                implied.display(),
                requested.display()
            )?;
            return Ok(9);
        }
        Err(error) => return Err(error),
    };
    let mut headers = file.try_clone()?;
    let length = file.metadata()?.len();
    let display = if used_suffix { implied } else { requested };
    let mut archive = ZipArchive::new(file)?;
    if options.header {
        writeln!(output, "Archive:  {}", display.display())?;
    }
    if options.comment && !archive.comment().is_empty() {
        output.write_all(archive.comment())?;
        if !archive.comment().ends_with(b"\n") {
            writeln!(output)?;
        }
    }
    if options.header {
        writeln!(
            output,
            "Zip file size: {length} bytes, number of entries: {}",
            archive.len()
        )?;
    }

    let mut count = 0;
    let mut compressed = 0_u64;
    let mut uncompressed = 0_u64;
    let mut includes = vec![false; options.include.len()];
    let mut excludes = vec![false; options.exclude.len()];
    for index in 0..archive.len() {
        let name = archive.name_for_index(index).unwrap_or_default();
        let included = options.include.is_empty()
            || selected(name, &options.include, &mut includes, options.insensitive);
        if !included || selected(name, &options.exclude, &mut excludes, options.insensitive) {
            continue;
        }
        let member = archive.by_index_raw(index)?;
        count += 1;
        let stored_size = member
            .compressed_size()
            .saturating_sub(if member.encrypted() { 12 } else { 0 });
        compressed = compressed.saturating_add(stored_size);
        uncompressed = uncompressed.saturating_add(member.size());
        match options.listing {
            Some(Listing::Names) => writeln!(output, "{name}", name = member.name())?,
            Some(format) => row(
                &mut headers,
                &member,
                format,
                options.decimal_time,
                stored_size,
                output,
            )?,
            None => {}
        }
    }
    if options.totals {
        let label = if count == 1 { "file" } else { "files" };
        let ratio = ratio(uncompressed, compressed);
        let sign = if ratio < 0 { "-" } else { "" };
        let magnitude = ratio.abs();
        writeln!(
            output,
            "{count} {label}, {uncompressed} bytes uncompressed, {compressed} bytes compressed:  {sign}{}.{}%",
            magnitude / 10,
            magnitude % 10
        )?;
    }
    for (name, found) in options.include.iter().zip(includes) {
        if !found {
            writeln!(errors, "caution: filename not matched:  {name}")?;
        }
    }
    for (name, found) in options.exclude.iter().zip(excludes) {
        if !found {
            writeln!(errors, "caution: excluded filename not matched:  {name}")?;
        }
    }
    Ok(if count == 0 { 11 } else { 0 })
}

fn selected(name: &str, patterns: &[String], found: &mut [bool], insensitive: bool) -> bool {
    let mut selected = false;
    for (pattern, matched) in patterns.iter().zip(found) {
        let matches = if insensitive {
            matches_pattern(&pattern.to_ascii_lowercase(), &name.to_ascii_lowercase())
        } else {
            matches_pattern(pattern, name)
        };
        *matched |= matches;
        selected |= matches;
    }
    selected
}

fn row(
    headers: &mut File,
    member: &ZipFile<'_, File>,
    listing: Listing,
    decimal_time: bool,
    stored_size: u64,
    output: &mut dyn Write,
) -> io::Result<()> {
    let mut header = [0; 46];
    headers.seek(SeekFrom::Start(member.central_header_start()))?;
    headers.read_exact(&mut header)?;
    if &header[..4] != b"PK\x01\x02" {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "invalid central directory entry",
        ));
    }
    let version = header[4];
    let host = header[5];
    let flags = u16::from_le_bytes([header[8], header[9]]);
    let method = u16::from_le_bytes([header[10], header[11]]);
    let metadata = u32::from_le_bytes(header[38..42].try_into().unwrap());
    let text = header[36] & 1 != 0;
    let file_type = match (text, member.encrypted()) {
        (true, true) => 'T',
        (true, false) => 't',
        (false, true) => 'B',
        (false, false) => 'b',
    };
    let has_extra = header[30] != 0 || header[31] != 0;
    let extra = match (has_extra, flags & 8 != 0) {
        (true, true) => 'X',
        (true, false) => 'x',
        (false, true) => 'l',
        (false, false) => '-',
    };
    let host = HOSTS.get(usize::from(host)).unwrap_or(&"???");
    let mode = permissions(metadata, member.name());
    let date = date(member.last_modified().unwrap_or_default(), decimal_time);
    write!(
        output,
        "{mode} {:>2}.{} {host} {:>8} {file_type}{extra}",
        version / 10,
        version % 10,
        member.size()
    )?;
    match listing {
        Listing::Ratio => write!(
            output,
            "{:>3}%",
            (ratio(member.size(), stored_size) + 5) / 10
        )?,
        Listing::Long => write!(output, " {:>8}", member.compressed_size())?,
        _ => {}
    }
    let method = match method {
        0 => "stor",
        1 => "shrk",
        2 => "re:1",
        3 => "re:2",
        4 => "re:3",
        5 => "re:4",
        6 => "impl",
        8 => ["defN", "defX", "defF", "defS"][usize::from((flags >> 1) & 3)],
        9 => "d64N",
        12 => "bzp2",
        14 => "lzma",
        95 => "xz  ",
        _ => "unkn",
    };
    writeln!(output, " {method} {date} {}", member.name())
}

const HOSTS: &[&str] = &[
    "fat", "ami", "vms", "unx", "cms", "atr", "hpf", "mac", "zzz", "cpm", "t20", "ntf", "qds",
    "aco", "vfs", "mvs", "beo", "tan", "osx",
];

fn permissions(metadata: u32, name: &str) -> String {
    let mode = metadata >> 16;
    if mode == 0 {
        let mut bits = ['-', 'r', 'w', '-', '-', '-', '-'];
        if metadata & 0x10 != 0 {
            bits[0] = 'd';
        }
        if metadata & 1 != 0 {
            bits[2] = '-';
        }
        if [".exe", ".com", ".bat", ".cmd", ".btm"]
            .iter()
            .any(|ext| name.to_ascii_lowercase().ends_with(ext))
        {
            bits[3] = 'x';
        }
        for (position, mask, flag) in [(4, 0x20, 'a'), (5, 2, 'h'), (6, 4, 's')] {
            if metadata & mask != 0 {
                bits[position] = flag;
            }
        }
        return bits.into_iter().collect();
    }
    crate::file_modes::unix_permissions(mode)
}

fn ratio(uncompressed: u64, compressed: u64) -> i128 {
    if uncompressed == 0 {
        return 0;
    }
    let size = i128::from(uncompressed);
    let saved = size - i128::from(compressed);
    saved.signum() * (saved.abs() * 1000 + size / 2) / size
}

fn date(value: DateTime, decimal: bool) -> String {
    if decimal {
        return format!(
            "{:04}{:02}{:02}.{:02}{:02}{:02}",
            value.year(),
            value.month(),
            value.day(),
            value.hour(),
            value.minute(),
            value.second()
        );
    }
    let months = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    let month = value
        .month()
        .checked_sub(1)
        .and_then(|month| months.get(usize::from(month)))
        .unwrap_or(&"???");
    format!(
        "{:02}-{month}-{:02} {:02}:{:02}",
        value.year() % 100,
        value.day(),
        value.hour(),
        value.minute()
    )
}
