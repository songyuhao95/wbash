use std::collections::BTreeMap;
use std::ffi::OsString;
use std::io::{self, Write};

use serde::{Deserialize, Serialize};

#[derive(Default, Deserialize, Serialize)]
pub struct Aliases(BTreeMap<String, String>);

impl Aliases {
    pub fn get(&self, name: &str) -> Option<&str> {
        self.0.get(name).map(String::as_str)
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub fn execute(
        &mut self,
        program: &str,
        arguments: &[OsString],
        output: &mut dyn Write,
        errors: &mut dyn Write,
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
                let _ = writeln!(errors, "wbash: {program}: -{invalid}: invalid option");
                let _ = writeln!(errors, "{program}: usage: {usage}");
                return 2;
            }
            option = true;
            operands = rest;
        }
        if unalias && option {
            self.0.clear();
            return 0;
        }
        if unalias && operands.is_empty() {
            let _ = writeln!(errors, "{program}: usage: {usage}");
            return 2;
        }
        if !unalias && (option || operands.is_empty()) {
            for (name, value) in &self.0 {
                if print_alias(output, name, value).is_err() {
                    return 1;
                }
            }
        }
        let mut status = 0;
        for argument in operands {
            let argument = argument.to_string_lossy();
            if unalias {
                if self.0.remove(argument.as_ref()).is_none() {
                    let _ = writeln!(errors, "wbash: unalias: {argument}: not found");
                    status = 1;
                }
            } else if let Some((name, value)) = argument.split_once('=') {
                if valid_alias_name(name) && !value.contains('\0') {
                    self.0.insert(name.to_owned(), value.to_owned());
                } else {
                    let _ = writeln!(errors, "wbash: alias: `{name}': invalid alias name");
                    status = 1;
                }
            } else if let Some(value) = self.get(&argument) {
                if print_alias(output, &argument, value).is_err() {
                    return 1;
                }
            } else {
                let _ = writeln!(errors, "wbash: alias: {argument}: not found");
                status = 1;
            }
        }
        status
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
