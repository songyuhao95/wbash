use std::ffi::{OsStr, OsString};
use std::fs;
use std::io::{self, Read, Write};
use std::ops::Range;
use std::path::Path;

use crate::files::windows_path;
use crate::search::is_reparse_point;

mod patch;
mod side;
mod three;

pub use patch::patch;
pub use side::sdiff;
pub use three::diff3;

pub fn diff(
    arguments: &[OsString],
    input: &mut dyn Read,
    output: &mut dyn Write,
    errors: &mut dyn Write,
) -> i32 {
    if arguments == ["--help"] {
        return i32::from(writeln!(output, "Usage: diff [OPTION]... FILE1 FILE2").is_err()) * 2;
    }
    let (options, files) = match parse_arguments(arguments) {
        Ok(parsed) => parsed,
        Err(message) => {
            let _ = writeln!(errors, "diff: {message}");
            return 2;
        }
    };
    let operands = [&files[0], &files[1]];
    match compare_paths(
        operands.map(OsString::as_os_str),
        &options,
        input,
        output,
        false,
    ) {
        Ok(different) => i32::from(different),
        Err(error) => {
            let _ = writeln!(errors, "diff: {error}");
            2
        }
    }
}

#[derive(Default)]
struct Options {
    unified: Option<usize>,
    recursive: bool,
    brief: bool,
    identical: bool,
    new_file: bool,
    text: bool,
    strip_cr: bool,
    comparison_options: Vec<OsString>,
}

fn compare_paths(
    names: [&OsStr; 2],
    options: &Options,
    input: &mut dyn Read,
    output: &mut dyn Write,
    directory_member: bool,
) -> io::Result<bool> {
    let mut paths = names.map(windows_path);
    let metadata = |path: &Path, name: &OsStr| {
        if name == "-" {
            return Ok(None);
        }
        match fs::symlink_metadata(path) {
            Ok(metadata) => Ok(Some(metadata)),
            Err(error) if options.new_file && error.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(io::Error::new(
                error.kind(),
                format!("{}: {error}", name.to_string_lossy()),
            )),
        }
    };
    let mut meta = [
        metadata(&paths[0], names[0])?,
        metadata(&paths[1], names[1])?,
    ];
    let is_dir = |metadata: Option<&fs::Metadata>| {
        metadata.is_some_and(|metadata| metadata.is_dir() && !is_reparse_point(metadata))
    };
    let directory = meta.each_ref().map(|meta| is_dir(meta.as_ref()));
    let mut displays = names.map(|name| name.to_string_lossy().replace('\\', "/"));
    if directory == [true, true] {
        return if directory_member && !options.recursive {
            writeln!(
                output,
                "Common subdirectories: {} and {}",
                displays[0], displays[1]
            )?;
            Ok(false)
        } else {
            compare_directories(&paths[0], &paths[1], options, output)
        };
    }
    if directory.contains(&true) {
        let dir = usize::from(directory[1]);
        let other = 1 - dir;
        if directory_member {
            if options.new_file && meta[other].is_none() {
                return compare_directories(&paths[0], &paths[1], options, output);
            }
            let describe = |index: usize| {
                if directory[index] {
                    "a directory"
                } else {
                    "a regular file"
                }
            };
            writeln!(
                output,
                "File {} is {} while file {} is {}",
                displays[0],
                describe(0),
                displays[1],
                describe(1)
            )?;
            return Ok(true);
        }
        if names[other] == "-" {
            return Err(io::Error::other(
                "cannot compare a directory to standard input",
            ));
        }
        let name = paths[other]
            .file_name()
            .ok_or_else(|| io::Error::other("missing file name"))?
            .to_owned();
        paths[dir].push(name);
        displays[dir] = paths[dir].to_string_lossy().replace('\\', "/");
        meta[dir] = metadata(&paths[dir], OsStr::new(&displays[dir]))?;
    }
    let read = |index: usize, input: &mut dyn Read| {
        if let Some(metadata) = &meta[index]
            && is_reparse_point(metadata)
            && metadata.is_dir()
        {
            return Err(io::Error::other(format!(
                "{}: directory reparse point",
                displays[index]
            )));
        }
        if names[index] != "-" && meta[index].is_none() {
            return Ok(Vec::new());
        }
        read_operand(names[index], &paths[index], input)
            .map_err(|error| io::Error::new(error.kind(), format!("{}: {error}", displays[index])))
    };
    let (mut left, mut right) = (read(0, input)?, read(1, input)?);
    if options.strip_cr {
        strip_trailing_cr(&mut left);
        strip_trailing_cr(&mut right);
    }
    compare_files(&left, &right, &displays, options, output, directory_member)
}

fn compare_directories(
    left: &Path,
    right: &Path,
    options: &Options,
    output: &mut dyn Write,
) -> io::Result<bool> {
    fn entries(
        path: &Path,
        allow_missing: bool,
    ) -> io::Result<std::collections::BTreeSet<OsString>> {
        match fs::read_dir(path) {
            Ok(entries) => entries
                .map(|entry| entry.map(|entry| entry.file_name()))
                .collect(),
            Err(error) if allow_missing && error.kind() == io::ErrorKind::NotFound => {
                Ok(Default::default())
            }
            Err(error) => Err(error),
        }
    }
    let left_names = entries(left, options.new_file)?;
    let right_names = entries(right, options.new_file)?;
    let mut changed = false;
    for name in left_names.union(&right_names) {
        if !options.new_file && !(left_names.contains(name) && right_names.contains(name)) {
            let parent = if left_names.contains(name) {
                left
            } else {
                right
            };
            writeln!(
                output,
                "Only in {}: {}",
                parent.to_string_lossy().replace('\\', "/"),
                name.to_string_lossy()
            )?;
            changed = true;
            continue;
        }
        let left = left.join(name);
        let right = right.join(name);
        changed |= compare_paths(
            [left.as_os_str(), right.as_os_str()],
            options,
            &mut io::empty(),
            output,
            true,
        )?;
    }
    Ok(changed)
}

fn compare_files(
    left: &[u8],
    right: &[u8],
    displays: &[String; 2],
    options: &Options,
    output: &mut dyn Write,
    directory_member: bool,
) -> io::Result<bool> {
    let [left_name, right_name] = displays;
    if left == right {
        if options.identical {
            writeln!(output, "Files {left_name} and {right_name} are identical")?;
        }
        return Ok(false);
    }
    if options.brief {
        writeln!(output, "Files {left_name} and {right_name} differ")?;
        return Ok(true);
    }
    if !options.text && (left.contains(&0) || right.contains(&0)) {
        writeln!(output, "Binary files {left_name} and {right_name} differ")?;
        return Ok(true);
    }
    if directory_member {
        write!(output, "diff")?;
        for argument in &options.comparison_options {
            write!(output, " {}", argument.to_string_lossy())?;
        }
        writeln!(output, " {left_name} {right_name}")?;
    }
    let left_lines = lines(left);
    let right_lines = lines(right);
    let changes = operations(&left_lines, &right_lines);
    if let Some(context) = options.unified {
        write_unified(
            output,
            displays,
            &left_lines,
            &right_lines,
            &changes,
            context,
        )?;
    } else {
        write_normal(output, &left_lines, &right_lines, &changes)?;
    }
    Ok(true)
}

fn read_operand(
    operand: &std::ffi::OsStr,
    path: &std::path::Path,
    input: &mut dyn Read,
) -> std::io::Result<Vec<u8>> {
    if operand == "-" {
        let mut data = Vec::new();
        input.read_to_end(&mut data)?;
        Ok(data)
    } else {
        fs::read(path)
    }
}

fn parse_arguments(arguments: &[OsString]) -> Result<(Options, Vec<OsString>), String> {
    let mut options = Options::default();
    let mut files = Vec::new();
    let mut flags = true;
    let mut arguments = arguments.iter();
    while let Some(argument) = arguments.next() {
        let text = argument.to_str().unwrap_or_default();
        if flags && text == "--" {
            flags = false;
        } else if flags && text != "-" && text.starts_with('-') {
            options.comparison_options.push(argument.clone());
            if let Some(long) = text.strip_prefix("--") {
                match long {
                    "unified" => options.unified = Some(3),
                    "recursive" => options.recursive = true,
                    "brief" => options.brief = true,
                    "report-identical-files" => options.identical = true,
                    "new-file" => options.new_file = true,
                    "text" => options.text = true,
                    "strip-trailing-cr" => options.strip_cr = true,
                    _ if long.starts_with("unified=") => {
                        options.unified =
                            Some(long[8..].parse().map_err(|_| "invalid context length")?);
                    }
                    _ => return Err(format!("unsupported option {text}")),
                }
                continue;
            }
            let mut letters = text[1..].chars();
            while let Some(letter) = letters.next() {
                match letter {
                    'u' => options.unified = Some(3),
                    'r' => options.recursive = true,
                    'q' => options.brief = true,
                    's' => options.identical = true,
                    'N' => options.new_file = true,
                    'a' => options.text = true,
                    'U' => {
                        let trailing = letters.as_str();
                        let value = if trailing.is_empty() {
                            let next = arguments.next().ok_or("option -U requires a number")?;
                            options.comparison_options.push(next.clone());
                            next.to_str().unwrap_or_default()
                        } else {
                            trailing
                        };
                        options.unified =
                            Some(value.parse().map_err(|_| "invalid context length")?);
                        break;
                    }
                    _ => return Err(format!("unsupported option -{letter}")),
                }
            }
        } else {
            files.push(argument.clone());
        }
    }
    if files.len() != 2 {
        return Err("usage: diff [-u] FILE1 FILE2".into());
    }
    if files[0] == "-" && files[1] == "-" {
        return Err("standard input may be used only once".into());
    }
    Ok((options, files))
}

fn lines(data: &[u8]) -> Vec<&[u8]> {
    data.split_inclusive(|byte| *byte == b'\n').collect()
}

fn strip_trailing_cr(data: &mut Vec<u8>) {
    let mut write = 0;
    for read in 0..data.len() {
        if data[read] != b'\r' || data.get(read + 1) != Some(&b'\n') {
            data[write] = data[read];
            write += 1;
        }
    }
    data.truncate(write);
}

struct Difference {
    old: Range<usize>,
    new: Range<usize>,
}

fn differences<T: Eq + std::hash::Hash + Ord>(old: &[T], new: &[T]) -> Vec<Difference> {
    similar::capture_diff_slices(similar::Algorithm::Myers, old, new)
        .into_iter()
        .filter(|operation| operation.tag() != similar::DiffTag::Equal)
        .map(|operation| Difference {
            old: operation.old_range(),
            new: operation.new_range(),
        })
        .collect()
}

#[derive(Clone, Copy)]
enum Change {
    Equal(usize),
    Delete(usize),
    Add(usize),
}

fn operations(left: &[&[u8]], right: &[&[u8]]) -> Vec<Change> {
    let mut result = Vec::new();
    let ops = similar::capture_diff_slices(similar::Algorithm::Myers, left, right);
    for operation in ops {
        match operation {
            similar::DiffOp::Equal {
                old_index,
                new_index: _,
                len,
            } => {
                result.extend((old_index..old_index + len).map(Change::Equal));
            }
            similar::DiffOp::Delete {
                old_index,
                old_len,
                new_index: _,
            } => {
                result.extend((old_index..old_index + old_len).map(Change::Delete));
            }
            similar::DiffOp::Insert {
                old_index: _,
                new_index,
                new_len,
            } => {
                result.extend((new_index..new_index + new_len).map(Change::Add));
            }
            similar::DiffOp::Replace {
                old_index,
                old_len,
                new_index,
                new_len,
            } => {
                result.extend((old_index..old_index + old_len).map(Change::Delete));
                result.extend((new_index..new_index + new_len).map(Change::Add));
            }
        }
    }
    result
}

fn write_normal(
    output: &mut dyn Write,
    left: &[&[u8]],
    right: &[&[u8]],
    changes: &[Change],
) -> std::io::Result<()> {
    let mut left_line = 1usize;
    let mut right_line = 1usize;
    let mut index = 0;
    while index < changes.len() {
        if let Change::Equal(_) = changes[index] {
            left_line += 1;
            right_line += 1;
            index += 1;
            continue;
        }
        let first_left = left_line;
        let first_right = right_line;
        let mut deleted = Vec::new();
        let mut added = Vec::new();
        while index < changes.len() {
            match changes[index] {
                Change::Delete(line) => {
                    deleted.push(left[line]);
                    left_line += 1;
                    index += 1;
                }
                Change::Add(line) => {
                    added.push(right[line]);
                    right_line += 1;
                    index += 1;
                }
                Change::Equal(_) => break,
            }
        }
        if deleted.is_empty() {
            writeln!(
                output,
                "{}a{}",
                first_left.saturating_sub(1),
                range(first_right, added.len())
            )?;
        } else if added.is_empty() {
            writeln!(
                output,
                "{}d{}",
                range(first_left, deleted.len()),
                first_right.saturating_sub(1)
            )?;
        } else {
            writeln!(
                output,
                "{}c{}",
                range(first_left, deleted.len()),
                range(first_right, added.len())
            )?;
        }
        for line in &deleted {
            output.write_all(b"< ")?;
            write_content(output, line)?;
        }
        if !deleted.is_empty() && !added.is_empty() {
            writeln!(output, "---")?;
        }
        for line in added {
            output.write_all(b"> ")?;
            write_content(output, line)?;
        }
    }
    Ok(())
}

fn write_unified(
    output: &mut dyn Write,
    files: &[String; 2],
    left: &[&[u8]],
    right: &[&[u8]],
    changes: &[Change],
    context: usize,
) -> std::io::Result<()> {
    writeln!(output, "--- {}", patch_header_name(&files[0]))?;
    writeln!(output, "+++ {}", patch_header_name(&files[1]))?;
    let mut hunks: Vec<Range<usize>> = Vec::new();
    for (index, change) in changes.iter().enumerate() {
        if matches!(change, Change::Equal(_)) {
            continue;
        }
        let start = index.saturating_sub(context);
        let end = index
            .saturating_add(context)
            .saturating_add(1)
            .min(changes.len());
        if let Some(hunk) = hunks.last_mut().filter(|hunk| hunk.end >= start) {
            hunk.end = end;
        } else {
            hunks.push(start..end);
        }
    }
    let mut previous = 0;
    let mut line_numbers = [0, 0];
    for hunk in hunks {
        let [left_gap, right_gap] = change_lengths(&changes[previous..hunk.start]);
        line_numbers[0] += left_gap;
        line_numbers[1] += right_gap;
        let [left_count, right_count] = change_lengths(&changes[hunk.clone()]);
        writeln!(
            output,
            "@@ -{} +{} @@",
            hunk_range(line_numbers[0], left_count),
            hunk_range(line_numbers[1], right_count)
        )?;
        line_numbers[0] += left_count;
        line_numbers[1] += right_count;
        previous = hunk.end;
        for change in &changes[hunk] {
            let (prefix, line) = match *change {
                Change::Equal(line) => (b' ', left[line]),
                Change::Delete(line) => (b'-', left[line]),
                Change::Add(line) => (b'+', right[line]),
            };
            output.write_all(&[prefix])?;
            write_content(output, line)?;
        }
    }
    Ok(())
}

fn patch_header_name(name: &str) -> String {
    if !name.contains(|character: char| character.is_whitespace() || character == '"') {
        return name.to_owned();
    }
    let mut quoted = String::from("\"");
    for character in name.chars() {
        match character {
            '\t' => quoted.push_str("\\011"),
            '\r' => quoted.push_str("\\015"),
            '\n' => quoted.push_str("\\012"),
            '"' => quoted.push_str("\\\""),
            character => quoted.push(character),
        }
    }
    quoted.push('"');
    quoted
}

fn change_lengths(changes: &[Change]) -> [usize; 2] {
    changes
        .iter()
        .fold([0, 0], |[left, right], change| match change {
            Change::Equal(_) => [left + 1, right + 1],
            Change::Delete(_) => [left + 1, right],
            Change::Add(_) => [left, right + 1],
        })
}

fn range(start: usize, count: usize) -> String {
    if count == 1 {
        start.to_string()
    } else {
        format!("{start},{}", start + count - 1)
    }
}

fn hunk_range(before: usize, count: usize) -> String {
    let start = if count == 0 { before } else { before + 1 };
    if count == 1 {
        start.to_string()
    } else {
        format!("{start},{count}")
    }
}

fn write_content(output: &mut dyn Write, line: &[u8]) -> std::io::Result<()> {
    output.write_all(line)?;
    if !line.ends_with(b"\n") {
        output.write_all(b"\n\\ No newline at end of file\n")?;
    }
    Ok(())
}
