use std::ffi::OsString;
use std::io::{self, Read, Write};
use std::ops::Range;

use super::{
    Difference, differences, lines, range, read_operand, strip_trailing_cr, write_content,
};
use crate::files::windows_path;

const USAGE: &str = "Usage: diff3 [OPTION]... MINE OLDER YOURS";

#[derive(Clone, Copy, PartialEq, Eq)]
enum Style {
    Report,
    All,
    Ed,
    MarkOverlap,
    MarkOverlapOnly,
    OverlapOnly,
    EasyOnly,
}

struct Options {
    files: Vec<OsString>,
    labels: Vec<String>,
    style: Style,
    merge: bool,
    text: bool,
    tab: bool,
    finish_ed: bool,
    strip_cr: bool,
}

impl Options {
    fn parse(arguments: &[OsString]) -> Result<Self, String> {
        let mut options = Self {
            files: Vec::new(),
            labels: Vec::new(),
            style: Style::Report,
            merge: false,
            text: false,
            tab: false,
            finish_ed: false,
            strip_cr: false,
        };
        let mut flags = true;
        let mut arguments = arguments.iter();
        while let Some(argument) = arguments.next() {
            let text = argument.to_str().unwrap_or_default();
            if flags && text == "--" {
                flags = false;
                continue;
            }
            if !flags || text == "-" || !text.starts_with('-') {
                options.files.push(argument.clone());
                continue;
            }
            let (letters, attached) = if let Some(long) = text.strip_prefix("--") {
                let (name, value) = long
                    .split_once('=')
                    .map_or((long, None), |(name, value)| (name, Some(value)));
                match name {
                    "label" => ("L", value),
                    _ if value.is_some() => return Err(format!("invalid option '{text}'")),
                    "text" => ("a", None),
                    "merge" => ("m", None),
                    "initial-tab" => ("T", None),
                    "show-all" => ("A", None),
                    "ed" => ("e", None),
                    "show-overlap" => ("E", None),
                    "overlap-only" => ("x", None),
                    "easy-only" => ("3", None),
                    "strip-trailing-cr" => {
                        options.strip_cr = true;
                        continue;
                    }
                    _ => return Err(format!("unrecognized option '{text}'")),
                }
            } else {
                (&text[1..], None)
            };
            let mut letters = letters.chars();
            while let Some(flag) = letters.next() {
                let style = match flag {
                    'A' => Style::All,
                    'e' => Style::Ed,
                    'E' => Style::MarkOverlap,
                    'X' => Style::MarkOverlapOnly,
                    'x' => Style::OverlapOnly,
                    '3' => Style::EasyOnly,
                    'a' => {
                        options.text = true;
                        continue;
                    }
                    'm' => {
                        options.merge = true;
                        continue;
                    }
                    'i' => {
                        options.finish_ed = true;
                        continue;
                    }
                    'T' => {
                        options.tab = true;
                        continue;
                    }
                    'L' => {
                        let tail = letters.as_str();
                        let label = attached
                            .or_else(|| (!tail.is_empty()).then_some(tail))
                            .or_else(|| arguments.next().and_then(|argument| argument.to_str()))
                            .ok_or("option '-L' requires an argument")?;
                        options.labels.push(label.to_owned());
                        break;
                    }
                    _ => return Err(format!("invalid option -- '{flag}'")),
                };
                if options.style != Style::Report && options.style != style {
                    return Err("incompatible output options".into());
                }
                options.style = style;
            }
        }
        if options.files.len() != 3 {
            return Err(USAGE.into());
        }
        if options.files.iter().filter(|name| *name == "-").count() > 1 {
            return Err("standard input may be used only once".into());
        }
        if options.finish_ed && (options.merge || options.style == Style::Report) {
            return Err("-i requires an ed script option".into());
        }
        if options.merge && options.style == Style::Report {
            options.style = Style::All;
        }
        if options.labels.len() > 3 {
            return Err("too many labels".into());
        }
        options.labels.extend(
            options.files[options.labels.len()..]
                .iter()
                .map(|file| file.to_string_lossy().into_owned()),
        );
        Ok(options)
    }
}

pub fn diff3(
    arguments: &[OsString],
    input: &mut dyn Read,
    output: &mut dyn Write,
    errors: &mut dyn Write,
) -> i32 {
    if arguments == ["--help"] {
        return if writeln!(output, "{USAGE}").is_ok() {
            0
        } else {
            2
        };
    }
    if arguments == ["--version"] || arguments == ["-v"] {
        return if writeln!(output, "diff3 (wbash {})", env!("CARGO_PKG_VERSION")).is_ok() {
            0
        } else {
            2
        };
    }
    match Options::parse(arguments).and_then(|options| run(options, input, output, errors)) {
        Ok(status) => status,
        Err(error) => {
            let _ = writeln!(errors, "diff3: {error}");
            2
        }
    }
}

fn run(
    options: Options,
    input: &mut dyn Read,
    output: &mut dyn Write,
    errors: &mut dyn Write,
) -> Result<i32, String> {
    let mut data = [Vec::new(), Vec::new(), Vec::new()];
    for (name, body) in options.files.iter().zip(&mut data) {
        *body = read_operand(name, &windows_path(name), input)
            .map_err(|error| format!("{}: {error}", name.to_string_lossy()))?;
        if options.strip_cr {
            strip_trailing_cr(body);
        }
    }
    if !options.text {
        for index in [0, 1] {
            if data[index] != data[2] && (data[index].contains(&0) || data[2].contains(&0)) {
                return Err(format!(
                    "diff failed: Binary files {} and {} differ",
                    options.files[index].to_string_lossy(),
                    options.files[2].to_string_lossy(),
                ));
            }
        }
    }
    let file_lines = data.each_ref().map(|body| lines(body));
    let changes = hunks(file_lines.each_ref().map(Vec::as_slice));
    let result = if options.style == Style::Report {
        report(&options, &changes, output).map(|()| 0)
    } else if options.merge {
        merge(&options, &changes, &file_lines[0], output)
    } else {
        script(&options, &changes, output, errors)
    };
    result.map_err(|error| error.to_string())
}

struct Hunk<'a> {
    ranges: [Range<usize>; 3],
    contents: [&'a [&'a [u8]]; 3],
    kind: HunkKind,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum HunkKind {
    Mine,
    Base,
    Yours,
    Conflict,
}

fn hunks<'a>(files: [&'a [&'a [u8]]; 3]) -> Vec<Hunk<'a>> {
    let [mine, base, yours] = files;
    let mut mine_changes = differences(base, mine).into_iter().peekable();
    let mut your_changes = differences(base, yours).into_iter().peekable();
    let mut result = Vec::new();
    let mut previous: [usize; 3] = [0, 0, 0];
    loop {
        let next_mine = mine_changes.peek().map(|item| item.old.start);
        let next_yours = your_changes.peek().map(|item| item.old.start);
        let Some(start) = next_mine.into_iter().chain(next_yours).min() else {
            break;
        };
        let mut end = start;
        let mut last_mine = None;
        let mut last_yours = None;
        while advance(&mut mine_changes, &mut end, &mut last_mine)
            | advance(&mut your_changes, &mut end, &mut last_yours)
        {}
        let offset = start - previous[1];
        let starts = [previous[0] + offset, start, previous[2] + offset];
        let mine_end = last_mine.map_or(starts[0] + end - start, |change: Difference| {
            change.new.end + end - change.old.end
        });
        let your_end = last_yours.map_or(starts[2] + end - start, |change: Difference| {
            change.new.end + end - change.old.end
        });
        previous = [mine_end, end, your_end];
        let ranges = std::array::from_fn(|index| starts[index]..previous[index]);
        let contents = std::array::from_fn(|index| &files[index][ranges[index].clone()]);
        let kind = if contents[1] == contents[2] {
            HunkKind::Mine
        } else if contents[0] == contents[2] {
            HunkKind::Base
        } else if contents[0] == contents[1] {
            HunkKind::Yours
        } else {
            HunkKind::Conflict
        };
        result.push(Hunk {
            ranges,
            contents,
            kind,
        });
    }
    result
}

fn advance(
    changes: &mut std::iter::Peekable<impl Iterator<Item = Difference>>,
    end: &mut usize,
    last: &mut Option<Difference>,
) -> bool {
    let Some(change) = changes.next_if(|item| item.old.start <= *end) else {
        return false;
    };
    *end = (*end).max(change.old.end);
    *last = Some(change);
    true
}

fn report(options: &Options, changes: &[Hunk], output: &mut dyn Write) -> io::Result<()> {
    for hunk in changes {
        let (number, order, omit) = match hunk.kind {
            HunkKind::Mine => ("1", [0, 1, 2], Some(1)),
            HunkKind::Base => ("2", [0, 2, 1], Some(0)),
            HunkKind::Yours => ("3", [0, 1, 2], Some(0)),
            HunkKind::Conflict => ("", [0, 1, 2], None),
        };
        writeln!(output, "===={number}")?;
        for index in order {
            let bounds = &hunk.ranges[index];
            if bounds.is_empty() {
                writeln!(output, "{}:{}a", index + 1, bounds.start)?;
            } else {
                writeln!(
                    output,
                    "{}:{}c",
                    index + 1,
                    range(bounds.start + 1, bounds.len())
                )?;
            }
            if omit != Some(index) {
                for line in hunk.contents[index] {
                    output.write_all(if options.tab { b"\t" } else { b"  " })?;
                    write_content(output, line)?;
                }
            }
        }
    }
    Ok(())
}

#[derive(Clone, Copy)]
enum Action {
    Replace,
    Mark { upper: usize, ancestor: bool },
}

fn action(style: Style, kind: HunkKind) -> Option<Action> {
    match (kind, style) {
        (HunkKind::Mine, _) | (_, Style::Report) => None,
        (HunkKind::Base, Style::All) => Some(Action::Mark {
            upper: 1,
            ancestor: false,
        }),
        (HunkKind::Base, _) => None,
        (HunkKind::Yours, Style::OverlapOnly | Style::MarkOverlapOnly)
        | (HunkKind::Conflict, Style::EasyOnly) => None,
        (HunkKind::Conflict, Style::All) => Some(Action::Mark {
            upper: 0,
            ancestor: true,
        }),
        (HunkKind::Conflict, Style::MarkOverlap | Style::MarkOverlapOnly) => Some(Action::Mark {
            upper: 0,
            ancestor: false,
        }),
        _ => Some(Action::Replace),
    }
}

fn merge(
    options: &Options,
    changes: &[Hunk],
    mine: &[&[u8]],
    output: &mut dyn Write,
) -> io::Result<i32> {
    let mut cursor = 0;
    let mut conflicted = false;
    for hunk in changes {
        let Some(action) = action(options.style, hunk.kind) else {
            continue;
        };
        for line in &mine[cursor..hunk.ranges[0].start] {
            output.write_all(line)?;
        }
        if let Action::Mark { upper, ancestor } = action {
            conflicted = true;
            writeln!(output, "<<<<<<< {}", options.labels[upper])?;
            for line in hunk.contents[upper] {
                output.write_all(line)?;
            }
            if ancestor {
                writeln!(output, "||||||| {}", options.labels[1])?;
                for line in hunk.contents[1] {
                    output.write_all(line)?;
                }
            }
            writeln!(output, "=======")?;
        }
        for line in hunk.contents[2] {
            output.write_all(line)?;
        }
        if matches!(action, Action::Mark { .. }) {
            writeln!(output, ">>>>>>> {}", options.labels[2])?;
        }
        cursor = hunk.ranges[0].end;
    }
    for line in &mine[cursor..] {
        output.write_all(line)?;
    }
    Ok(i32::from(conflicted))
}

fn script(
    options: &Options,
    changes: &[Hunk],
    output: &mut dyn Write,
    errors: &mut dyn Write,
) -> io::Result<i32> {
    let mut conflicted = false;
    for hunk in changes.iter().rev() {
        let Some(action) = action(options.style, hunk.kind) else {
            continue;
        };
        let bounds = &hunk.ranges[0];
        match action {
            Action::Replace => {
                if bounds.is_empty() {
                    writeln!(output, "{}a", bounds.start)?;
                } else if hunk.contents[2].is_empty() {
                    writeln!(output, "{}d", range(bounds.start + 1, bounds.len()))?;
                    continue;
                } else {
                    writeln!(output, "{}c", range(bounds.start + 1, bounds.len()))?;
                }
                ed_text(output, errors, bounds.start, hunk.contents[2])?;
            }
            Action::Mark { upper, ancestor } => {
                conflicted = true;
                let lower = format!(">>>>>>> {}\n", options.labels[2]);
                let separator = b"=======\n".as_slice();
                writeln!(output, "{}a", bounds.end)?;
                if upper == 0 {
                    let ancestor_label = format!("||||||| {}\n", options.labels[1]);
                    let mut tail = Vec::new();
                    if ancestor {
                        tail.push(ancestor_label.as_bytes());
                        tail.extend_from_slice(hunk.contents[1]);
                    }
                    tail.push(separator);
                    tail.extend_from_slice(hunk.contents[2]);
                    tail.push(lower.as_bytes());
                    ed_text(output, errors, bounds.end, &tail)?;
                } else {
                    ed_text(output, errors, bounds.end, &[lower.as_bytes()])?;
                }
                let label = format!("<<<<<<< {}\n", options.labels[upper]);
                let mut head = vec![label.as_bytes()];
                if upper == 1 {
                    head.extend_from_slice(hunk.contents[1]);
                    head.push(separator);
                }
                writeln!(output, "{}a", bounds.start)?;
                ed_text(output, errors, bounds.start, &head)?;
            }
        }
    }
    if options.finish_ed {
        output.write_all(b"w\nq\n")?;
    }
    Ok(i32::from(conflicted))
}

fn ed_text(
    output: &mut dyn Write,
    errors: &mut dyn Write,
    before: usize,
    lines: &[&[u8]],
) -> io::Result<()> {
    let mut dots: Vec<Range<usize>> = Vec::new();
    for (index, line) in lines.iter().enumerate() {
        if line.starts_with(b".") {
            output.write_all(b".")?;
            let number = before + index + 1;
            if let Some(run) = dots.last_mut().filter(|run| run.end == number) {
                run.end += 1;
            } else {
                dots.push(number..number + 1);
            }
        }
        output.write_all(line)?;
        if !line.ends_with(b"\n") {
            writeln!(output)?;
            writeln!(errors, "diff3: No newline at end of file")?;
        }
    }
    writeln!(output, ".")?;
    for run in dots {
        writeln!(output, "{}s/^\\.//", range(run.start, run.len()))?;
    }
    Ok(())
}
