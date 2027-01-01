use std::collections::BTreeSet;
use std::ffi::OsString;
use std::io::{self, Write};

fn guide(name: &str) -> Option<(&'static str, &'static str, &'static str, &'static str)> {
    include_str!("help_zh.txt").lines().find_map(|line| {
        let mut fields = line.split('\t');
        let names = fields.next()?;
        if !names.split_whitespace().any(|candidate| candidate == name) {
            return None;
        }
        Some((
            fields.next()?,
            fields.next()?,
            fields.next()?,
            fields.next()?,
        ))
    })
}

pub fn contains(name: &str) -> bool {
    guide(name).is_some()
}

pub fn write(name: &str, output: &mut dyn Write) -> io::Result<bool> {
    let Some((usage, description, options, example)) = guide(name) else {
        return Ok(false);
    };
    let options = options.replace('，', "\n  ");
    writeln!(
        output,
        "{name} - {description}\n\nUsage: {name} {usage}\n\n常用选项与说明\n  {options}\n  --help 显示此帮助并退出\n\nExample: {}",
        example.replace("{cmd}", name)
    )?;
    Ok(true)
}

fn write_man(
    name: &str,
    usage: &str,
    description: &str,
    options: &str,
    example: &str,
    output: &mut dyn Write,
) -> io::Result<()> {
    writeln!(output, "NAME\n    {name} - {description}\n")?;
    writeln!(output, "SYNOPSIS\n    {name} {usage}\n")?;
    writeln!(output, "DESCRIPTION\n    {description}\n")?;
    writeln!(output, "OPTIONS")?;
    for option in options.split('，') {
        writeln!(output, "    {}", option.trim())?;
    }
    writeln!(output, "\nEXAMPLE\n    {}", example.replace("{cmd}", name))
}

fn builtin_topics() -> Vec<String> {
    let mut topics = BTreeSet::new();
    for line in include_str!("help_zh.txt").lines() {
        if let Some(names) = line.split('\t').next() {
            for name in names.split_whitespace() {
                if crate::type_builtin::is_builtin(name) {
                    topics.insert(name.to_owned());
                }
            }
        }
    }
    topics.into_iter().collect()
}

fn matching_topics(pattern: &str) -> Vec<String> {
    if guide(pattern).is_some() {
        return vec![pattern.to_owned()];
    }
    let mut topics = BTreeSet::new();
    for line in include_str!("help_zh.txt").lines() {
        if let Some(names) = line.split('\t').next() {
            for name in names.split_whitespace() {
                if crate::glob::matches_pattern(pattern, name) {
                    topics.insert(name.to_owned());
                }
            }
        }
    }
    topics.into_iter().collect()
}

pub(crate) fn builtin_help(
    arguments: &[OsString],
    output: &mut dyn Write,
    errors: &mut dyn Write,
) -> i32 {
    let mut short = false;
    let mut man = false;
    let mut synopsis = false;
    let mut topics = Vec::new();
    let mut options = true;
    for argument in arguments {
        let value = argument.to_string_lossy();
        if options && value == "--" {
            options = false;
            continue;
        }
        if options && value.starts_with('-') && value != "-" {
            for flag in value[1..].chars() {
                match flag {
                    'd' => short = true,
                    'm' => man = true,
                    's' => synopsis = true,
                    _ => {
                        let _ = writeln!(errors, "help: -{flag}: invalid option");
                        let _ = writeln!(errors, "help: usage: help [-dms] [pattern ...]");
                        return 2;
                    }
                }
            }
        } else {
            options = false;
            topics.push(value.into_owned());
        }
    }
    if topics.is_empty() {
        topics = builtin_topics();
    }
    let mut status = 0;
    if arguments.is_empty() && writeln!(output, "Shell commands:").is_err() {
        return 1;
    }
    for pattern in topics {
        let matches = matching_topics(&pattern);
        if matches.is_empty() {
            let _ = writeln!(errors, "help: no help topics match `{pattern}'");
            status = 1;
            continue;
        }
        for topic in matches {
            let Some((usage, description, options, example)) = guide(&topic) else {
                status = 1;
                continue;
            };
            if short {
                if writeln!(output, "{topic} - {description}").is_err() {
                    return 1;
                }
            } else if man {
                if write_man(topic.as_str(), usage, description, options, example, output).is_err()
                {
                    return 1;
                }
            } else if synopsis {
                if writeln!(output, "{topic}: {usage}").is_err() {
                    return 1;
                }
            } else if write(&topic, output).is_err() {
                return 1;
            }
        }
    }
    status
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;
    use std::ffi::OsString;

    use super::{builtin_help, guide};

    #[test]
    fn help_expands_topic_patterns_and_reports_unmatched_patterns() {
        let arguments = ["-s", "read*", "no-such-topic*"].map(OsString::from);
        let mut output = Vec::new();
        let mut errors = Vec::new();
        assert_eq!(builtin_help(&arguments, &mut output, &mut errors), 1);
        let output = String::from_utf8(output).unwrap();
        assert!(output.contains("read: "), "{output}");
        assert!(output.contains("readarray: "), "{output}");
        assert!(
            String::from_utf8(errors)
                .unwrap()
                .contains("no-such-topic*")
        );
    }

    #[test]
    fn help_keeps_literal_bracket_topics() {
        let arguments = ["-s", "["].map(OsString::from);
        let mut output = Vec::new();
        let mut errors = Vec::new();
        assert_eq!(builtin_help(&arguments, &mut output, &mut errors), 0);
        assert!(String::from_utf8(output).unwrap().starts_with("[: "));
        assert!(errors.is_empty());
    }

    #[test]
    fn every_published_command_has_a_unique_complete_guide() {
        let mut names = HashSet::new();
        for line in include_str!("help_zh.txt").lines() {
            let fields: Vec<_> = line.split('\t').collect();
            assert_eq!(fields.len(), 5, "{line}");
            assert!(fields[2..].iter().all(|field| !field.is_empty()), "{line}");
            for name in fields[0].split_whitespace() {
                assert!(names.insert(name), "duplicate guide for {name}");
                assert!(guide(name).is_some(), "invalid guide for {name}");
            }
        }
        for name in include_str!("commands.txt").split_whitespace() {
            assert!(names.contains(name), "missing guide for {name}");
        }
        for name in "alias unalias cd dirs pushd popd pwd echo printf read mapfile readarray declare typeset local export readonly unset set shopt ulimit umask enable shift let getopts hash type command builtin exec eval source . return exit logout break continue trap kill jobs fg bg wait disown history fc complete compgen compopt test [ true false : help times suspend".split_whitespace() {
            assert!(names.contains(name), "missing builtin guide for {name}");
        }
    }

    #[test]
    fn man_help_uses_named_sections() {
        let arguments = vec![OsString::from("-m"), OsString::from("cd")];
        let mut output = Vec::new();
        let mut errors = Vec::new();
        assert_eq!(builtin_help(&arguments, &mut output, &mut errors), 0);
        assert!(errors.is_empty());
        let output = String::from_utf8(output).unwrap();
        assert!(output.contains("NAME\n"));
        assert!(output.contains("SYNOPSIS\n"));
        assert!(output.contains("DESCRIPTION\n"));
        assert!(output.contains("OPTIONS\n"));
        assert!(output.contains("EXAMPLE\n"));
        assert!(!output.contains("Usage:"));
    }
}
