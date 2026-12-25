use std::collections::BTreeMap;
use std::ffi::{OsStr, OsString};
use std::fmt;
use std::io::{self, Write};

use serde::{Deserialize, Serialize};

#[derive(Clone, Default, Deserialize, Serialize)]
#[serde(from = "StoredAliases")]
pub struct Aliases {
    definitions: BTreeMap<String, String>,
    order: Vec<String>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum StoredAliases {
    Ordered {
        definitions: BTreeMap<String, String>,
        order: Vec<String>,
    },
    Legacy(BTreeMap<String, String>),
}

impl From<StoredAliases> for Aliases {
    fn from(aliases: StoredAliases) -> Self {
        match aliases {
            StoredAliases::Ordered { definitions, order } => Self { definitions, order },
            StoredAliases::Legacy(definitions) => Self {
                order: definitions.keys().cloned().collect(),
                definitions,
            },
        }
    }
}

impl Aliases {
    pub fn get(&self, name: &str) -> Option<&str> {
        self.definitions.get(name).map(String::as_str)
    }

    pub fn is_empty(&self) -> bool {
        self.definitions.is_empty()
    }

    pub(crate) fn define(&mut self, name: &str, value: String) {
        if self.definitions.insert(name.to_owned(), value).is_none() {
            self.order.push(name.to_owned());
        }
    }

    pub(crate) fn undefine(&mut self, name: &str) -> bool {
        self.order.retain(|entry| entry != name);
        self.definitions.remove(name).is_some()
    }

    pub(crate) fn newest_first(&self) -> impl Iterator<Item = (&str, &str)> {
        self.order
            .iter()
            .rev()
            .filter_map(|name| self.get(name).map(|value| (name.as_str(), value)))
    }

    pub fn execute(
        &mut self,
        program: &str,
        arguments: &[OsString],
        output: &mut dyn Write,
        errors: &mut dyn Write,
        location: Option<(&OsStr, usize)>,
    ) -> i32 {
        let unalias = program == "unalias";
        let usage = if unalias {
            "unalias [-a] name [name ...]"
        } else {
            "alias [-p] [name[=value] ... ]"
        };
        let mut option = false;
        let mut operands = arguments;
        while let [first, rest @ ..] = operands {
            let first = first.to_string_lossy();
            if first == "--" {
                operands = rest;
                break;
            }
            let Some(flags) = first.strip_prefix('-').filter(|flags| !flags.is_empty()) else {
                break;
            };
            let flag = if unalias { 'a' } else { 'p' };
            if let Some(invalid) = flags.chars().find(|character| *character != flag) {
                write_alias_message(
                    errors,
                    location,
                    program,
                    format_args!("-{invalid}: invalid option"),
                );
                let _ = writeln!(errors, "{program}: usage: {usage}");
                return 2;
            }
            option = true;
            operands = rest;
        }
        if unalias && option {
            self.definitions.clear();
            self.order.clear();
            return 0;
        }
        if unalias && operands.is_empty() {
            let _ = writeln!(errors, "{program}: usage: {usage}");
            return 2;
        }
        if !unalias && (option || operands.is_empty()) {
            for (name, value) in &self.definitions {
                if print_alias(output, name, value).is_err() {
                    return 1;
                }
            }
        }
        let mut status = 0;
        for argument in operands {
            let argument = argument.to_string_lossy();
            if unalias {
                if !self.undefine(argument.as_ref()) {
                    write_alias_message(
                        errors,
                        location,
                        "unalias",
                        format_args!("{argument}: not found"),
                    );
                    status = 1;
                }
            } else if let Some((name, value)) = argument.split_once('=') {
                if valid_alias_name(name) && !value.contains('\0') {
                    self.define(name, value.to_owned());
                } else {
                    write_alias_message(
                        errors,
                        location,
                        "alias",
                        format_args!("`{name}': invalid alias name"),
                    );
                    status = 1;
                }
            } else if let Some(value) = self.get(&argument) {
                if print_alias(output, &argument, value).is_err() {
                    return 1;
                }
            } else {
                write_alias_message(
                    errors,
                    location,
                    "alias",
                    format_args!("{argument}: not found"),
                );
                status = 1;
            }
        }
        status
    }
}

fn write_alias_message(
    errors: &mut dyn Write,
    location: Option<(&OsStr, usize)>,
    program: &str,
    message: fmt::Arguments<'_>,
) {
    if let Some((name, line)) = location {
        let _ = writeln!(
            errors,
            "{}: line {line}: {program}: {message}",
            crate::shell_text::to_native(name).to_string_lossy()
        );
    } else {
        let _ = writeln!(errors, "wbash: {program}: {message}");
    }
}

fn valid_alias_name(name: &str) -> bool {
    !name.is_empty()
        && !name.chars().any(|character| {
            character.is_ascii_whitespace() || "/$`=\\'\";&|<>()\0".contains(character)
        })
}

fn print_alias(output: &mut dyn Write, name: &str, value: &str) -> io::Result<()> {
    writeln!(output, "alias {name}='{}'", value.replace('\'', "'\\''"))
}
