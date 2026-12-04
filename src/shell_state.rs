use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::ffi::{OsStr, OsString};
use std::fs::File;
use std::io::{self, BufReader, BufWriter, Read, Write};

use serde::{Deserialize, Serialize};
use tempfile::NamedTempFile;

use crate::{
    aliases::Aliases,
    children::BackgroundJob,
    history::History,
    shell::{UnboundParameter, valid_variable_name},
};

const SHOPT_OPTIONS: &[&str] = &[
    "dotglob",
    "expand_aliases",
    "extglob",
    "failglob",
    "globstar",
    "nocaseglob",
    "nocasematch",
    "nullglob",
    "sourcepath",
];

#[derive(Default, Deserialize, Serialize)]
pub struct ShellState {
    pub aliases: Aliases,
    pub history: History,
    #[serde(default)]
    pub variables: HashMap<String, String>,
    #[serde(default)]
    pub(crate) arrays: HashMap<String, BTreeMap<usize, String>>,
    #[serde(default)]
    pub(crate) assigned_arrays: BTreeSet<String>,
    #[serde(default)]
    pub(crate) integer_attributes: BTreeSet<String>,
    #[serde(default)]
    pub(crate) readonly: BTreeSet<String>,
    #[serde(default)]
    pub(crate) exported: BTreeSet<String>,
    #[serde(default)]
    pub(crate) functions: HashMap<String, String>,
    #[serde(default)]
    pub(crate) shopt: BTreeSet<String>,
    #[serde(default)]
    pub(crate) disabled_shopt: BTreeSet<String>,
    #[serde(default)]
    pub(crate) nounset: bool,
    #[serde(default)]
    pub(crate) allexport: bool,
    #[serde(default)]
    pub(crate) posix: bool,
    #[serde(default)]
    pub(crate) bash_arrays_initialized: bool,
    #[serde(default)]
    pub invocation: Invocation,
    #[serde(default)]
    pub(crate) shell_pid: Option<u32>,
    #[serde(default)]
    pub last_background_pid: Option<u32>,
    #[serde(skip)]
    pub(crate) background_jobs: Vec<BackgroundJob>,
    #[serde(skip)]
    pub(crate) next_job_id: usize,
}

#[derive(Clone, Default, Deserialize, Serialize)]
pub struct Invocation {
    pub name: OsString,
    pub arguments: Vec<OsString>,
}

pub(crate) fn array_index(values: &BTreeMap<usize, String>, index: i64) -> Option<usize> {
    if index < 0 {
        let last = i64::try_from(*values.keys().next_back()?).ok()?;
        usize::try_from(last.checked_add(index + 1)?).ok()
    } else {
        usize::try_from(index).ok()
    }
}

#[derive(Debug)]
pub(crate) struct ReadonlyVariable(String);

impl std::fmt::Display for ReadonlyVariable {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "{}: readonly variable", self.0)
    }
}

impl std::error::Error for ReadonlyVariable {}

pub(crate) fn is_readonly_error(error: &io::Error) -> bool {
    let mut cause: Option<&(dyn std::error::Error + 'static)> = Some(error);
    while let Some(error) = cause {
        if error.is::<ReadonlyVariable>() {
            return true;
        }
        cause = if let Some(io_error) = error.downcast_ref::<io::Error>() {
            io_error
                .get_ref()
                .map(|cause| cause as &(dyn std::error::Error + 'static))
        } else {
            error.source()
        };
    }
    false
}

impl Invocation {
    pub fn new(name: &OsStr, arguments: &[OsString]) -> Self {
        Self {
            name: name.to_owned(),
            arguments: arguments.to_vec(),
        }
    }

    pub fn positional(&self, index: usize) -> Option<&OsStr> {
        match index.checked_sub(1) {
            Some(index) => self.arguments.get(index).map(OsString::as_os_str),
            None => Some(&self.name),
        }
    }
}

pub fn has_session_builtin(program: &str) -> bool {
    matches!(
        program,
        "alias"
            | "cd"
            | "declare"
            | "export"
            | "let"
            | "read"
            | "readonly"
            | "set"
            | "shift"
            | "unalias"
            | "unset"
            | "history"
            | "type"
            | "shopt"
            | "jobs"
            | "wait"
            | "typeset"
    )
}

impl ShellState {
    pub(crate) fn initialize_bash(&mut self, source: Option<&OsStr>) {
        if self.bash_arrays_initialized {
            return;
        }
        self.bash_arrays_initialized = true;
        self.shell_pid = Some(std::process::id());
        self.initialize_directory_variables();
        for name in ["BASH_ARGC", "BASH_ARGV", "DIRSTACK", "FUNCNAME"] {
            self.arrays.entry(name.to_owned()).or_default();
        }
        self.arrays.entry("GROUPS".to_owned()).or_default();
        self.arrays
            .entry("BASH_VERSINFO".to_owned())
            .or_insert_with(|| {
                BTreeMap::from([
                    (0, "4".to_owned()),
                    (1, "4".to_owned()),
                    (2, "20".to_owned()),
                    (3, "1".to_owned()),
                    (4, "release".to_owned()),
                    (5, "x86_64-redhat-linux-gnu".to_owned()),
                ])
            });
        self.readonly.insert("BASH_VERSINFO".to_owned());
        self.arrays
            .entry("BASH_LINENO".to_owned())
            .or_insert_with(|| BTreeMap::from([(0, "0".to_owned())]));
        let source_values = self.arrays.entry("BASH_SOURCE".to_owned()).or_default();
        if let Some(source) = source {
            source_values.insert(0, source.to_string_lossy().into_owned());
        }
    }

    pub(crate) fn shell_pid(&self) -> u32 {
        self.shell_pid.unwrap_or_else(std::process::id)
    }

    pub(crate) fn initialize_directory_variables(&mut self) {
        if cfg!(windows)
            && std::env::var_os("HOME").is_none()
            && let Some(profile) = std::env::var_os("USERPROFILE")
        {
            unsafe { std::env::set_var("HOME", profile) };
        }
        if let Ok(current) = std::env::current_dir() {
            let inherited = std::env::var_os("PWD").is_some_and(|value| {
                let path = crate::files::windows_path(&value);
                path.is_absolute()
                    && crate::file_management::same_file(&path, &current).unwrap_or(false)
            });
            if !inherited {
                unsafe { std::env::set_var("PWD", current) };
            }
            self.exported.insert("PWD".to_owned());
        }
        if std::env::var_os("OLDPWD")
            .is_some_and(|value| !crate::files::windows_path(&value).is_dir())
        {
            unsafe { std::env::remove_var("OLDPWD") };
        }
        self.exported.insert("OLDPWD".to_owned());
    }

    pub(crate) fn assign_oldpwd(&mut self, value: Option<&OsStr>) -> io::Result<()> {
        if let Some(value) = value {
            self.assign("OLDPWD", &value.to_string_lossy())
        } else {
            self.check_writable("OLDPWD").map_err(io::Error::other)?;
            self.variables.remove("OLDPWD");
            if let Some(array) = self.arrays.get_mut("OLDPWD") {
                array.remove(&0);
            }
            unsafe { std::env::remove_var("OLDPWD") };
            Ok(())
        }
    }

    pub fn variable(&self, name: &str) -> Option<OsString> {
        self.variables
            .get(name)
            .map(OsString::from)
            .or_else(|| self.array_element(name, 0))
            .or_else(|| std::env::var_os(name))
    }

    pub(crate) fn variable_is_set(&self, name: &str) -> bool {
        if let Some((array_name, index)) = name
            .strip_suffix(']')
            .and_then(|name| name.rsplit_once('['))
            && crate::shell::valid_variable_name(array_name)
        {
            let Ok(index) = index.parse::<i64>() else {
                return false;
            };
            if self.arrays.contains_key(array_name) {
                return self.array_element(array_name, index).is_some();
            }
            return index == 0
                && (self.variables.contains_key(array_name)
                    || std::env::var_os(array_name).is_some());
        }
        self.variables.contains_key(name)
            || self.array_element(name, 0).is_some()
            || std::env::var_os(name).is_some()
    }

    pub(crate) fn array_entries(&self, name: &str) -> Option<Vec<(usize, OsString)>> {
        self.with_indexed_array(name, |values| {
            values
                .iter()
                .map(|(&index, value)| (index, OsString::from(value)))
                .collect()
        })
    }

    pub(crate) fn array_element(&self, name: &str, index: i64) -> Option<OsString> {
        self.with_indexed_array(name, |values| {
            values.get(&array_index(values, index)?).map(OsString::from)
        })
        .flatten()
    }

    pub(crate) fn invalid_negative_array_subscript(&self, name: &str, index: i64) -> bool {
        if index >= 0 {
            return false;
        }
        let Some(last) = self
            .array_entries(name)
            .and_then(|entries| entries.last().map(|(index, _)| *index))
        else {
            return true;
        };
        i128::try_from(last).is_ok_and(|last| last + i128::from(index) + 1 < 0)
    }

    fn with_indexed_array<T>(
        &self,
        name: &str,
        read: impl FnOnce(&BTreeMap<usize, String>) -> T,
    ) -> Option<T> {
        let values = self.arrays.get(name)?;
        if values.is_empty()
            && let Some(special_values) = self.dynamic_special_array(name)
        {
            return Some(read(&special_values));
        }
        Some(read(values))
    }

    fn dynamic_special_array(&self, name: &str) -> Option<BTreeMap<usize, String>> {
        match name {
            "DIRSTACK" => Some(BTreeMap::from([(
                0,
                std::env::current_dir()
                    .map(|path| path.to_string_lossy().into_owned())
                    .unwrap_or_default(),
            )])),
            "GROUPS" => Some(BTreeMap::from([(0, "0".to_owned())])),
            _ => None,
        }
    }

    pub(crate) fn check_writable(&self, name: &str) -> Result<(), ReadonlyVariable> {
        if self.readonly.contains(name) {
            return Err(ReadonlyVariable(name.to_owned()));
        }
        Ok(())
    }

    pub(crate) fn assign(&mut self, name: &str, value: &str) -> io::Result<()> {
        self.check_writable(name).map_err(io::Error::other)?;
        let value = self.assignment_value(name, value)?;
        if let Some(values) = self.arrays.get_mut(name) {
            values.insert(0, value);
            self.assigned_arrays.insert(name.to_owned());
            return Ok(());
        }
        let exported =
            self.allexport || self.exported.contains(name) || std::env::var_os(name).is_some();
        if exported {
            self.exported.insert(name.to_owned());
            unsafe { std::env::set_var(name, &value) };
        }
        if self.variables.contains_key(name) || !exported {
            self.variables.insert(name.to_owned(), value);
        }
        Ok(())
    }

    pub(crate) fn assign_array(
        &mut self,
        name: &str,
        mut values: BTreeMap<usize, String>,
    ) -> io::Result<()> {
        self.check_writable(name).map_err(io::Error::other)?;
        for value in values.values_mut() {
            *value = self.assignment_value(name, value)?;
        }
        self.variables.remove(name);
        self.arrays.insert(name.to_owned(), values);
        self.assigned_arrays.insert(name.to_owned());
        Ok(())
    }

    pub(crate) fn set_integer_attribute(
        &mut self,
        name: &str,
        enabled: bool,
    ) -> Result<(), ReadonlyVariable> {
        self.check_writable(name)?;
        if enabled {
            self.integer_attributes.insert(name.to_owned());
        } else {
            self.integer_attributes.remove(name);
        }
        Ok(())
    }

    fn assignment_value(&mut self, name: &str, value: &str) -> io::Result<String> {
        if self.integer_attributes.contains(name) {
            crate::shell_arithmetic::evaluate(value, self).map(|value| value.to_string())
        } else {
            Ok(value.to_owned())
        }
    }

    pub(crate) fn declare_indexed_array(&mut self, name: &str) -> Result<(), ReadonlyVariable> {
        self.check_writable(name)?;
        if self.arrays.contains_key(name) {
            return Ok(());
        }
        let mut values = BTreeMap::new();
        if let Some(value) = self
            .variables
            .remove(name)
            .or_else(|| std::env::var(name).ok())
        {
            values.insert(0, value);
        }
        self.arrays.insert(name.to_owned(), values);
        Ok(())
    }

    pub(crate) fn assign_array_element(
        &mut self,
        name: &str,
        index: i64,
        value: &str,
    ) -> io::Result<bool> {
        let index = match self.arrays.get(name) {
            Some(values) => array_index(values, index),
            None if index == -1 && self.variable(name).is_some() => Some(0),
            None => usize::try_from(index).ok(),
        };
        let Some(index) = index else {
            return Ok(false);
        };
        self.check_writable(name).map_err(io::Error::other)?;
        let value = self.assignment_value(name, value)?;
        self.declare_indexed_array(name).map_err(io::Error::other)?;
        self.arrays.get_mut(name).unwrap().insert(index, value);
        self.assigned_arrays.insert(name.to_owned());
        Ok(true)
    }

    pub(crate) fn unset_array_element(
        &mut self,
        name: &str,
        index: i64,
    ) -> Result<(), ReadonlyVariable> {
        self.check_writable(name)?;
        if let Some(values) = self.arrays.get_mut(name)
            && let Some(index) = array_index(values, index)
            && values.remove(&index).is_some()
        {
            self.assigned_arrays.insert(name.to_owned());
        }
        Ok(())
    }

    fn unset_variable(&mut self, name: &str) {
        self.exported.remove(name);
        self.variables.remove(name);
        self.arrays.remove(name);
        self.assigned_arrays.remove(name);
        self.integer_attributes.remove(name);
        unsafe { std::env::remove_var(name) };
    }

    pub fn execute(
        &mut self,
        program: &str,
        arguments: &[OsString],
        input: &mut dyn Read,
        input_is_terminal: bool,
        output: &mut dyn Write,
        errors: &mut dyn Write,
    ) -> Result<i32, UnboundParameter> {
        Ok(match program {
            "cd" => crate::shell_builtins::cd_in_session(self, arguments, output, errors),
            "declare" | "typeset" => self.declare(arguments, output, errors),
            "read" => self.read(arguments, input, input_is_terminal, errors),
            "let" => self.let_arithmetic(arguments, errors)?,
            "export" => self.export(arguments, output, errors),
            "readonly" => self.mark_readonly(arguments, output, errors),
            "unset" => self.unset(arguments, errors),
            "history" => self.history.execute(arguments, output, errors),
            "type" => crate::type_builtin::execute(
                arguments,
                &self.aliases,
                &self.functions,
                output,
                errors,
            ),
            "shopt" => self.shopt(arguments, output, errors),
            "jobs" => self.jobs(arguments, output, errors),
            "wait" => self.wait(arguments, output, errors),
            "set" => set(self, arguments, output, errors),
            "shift" => shift_positional(&mut self.invocation, arguments, errors),
            _ => self.aliases.execute(program, arguments, output, errors),
        })
    }

    fn read(
        &mut self,
        arguments: &[OsString],
        input: &mut dyn Read,
        input_is_terminal: bool,
        errors: &mut dyn Write,
    ) -> i32 {
        let mut array = false;
        let mut raw = false;
        let mut prompt = None;
        let mut names = Vec::new();
        let mut index = 0;
        while index < arguments.len() {
            let argument = arguments[index].to_string_lossy();
            if argument == "--" {
                names.extend_from_slice(&arguments[index + 1..]);
                break;
            }
            if argument == "-a" {
                array = true;
                index += 1;
                if let Some(name) = arguments.get(index) {
                    names.push(name.clone());
                } else {
                    let _ = writeln!(errors, "read: -a: option requires an argument");
                    return 2;
                }
            } else if argument == "-r" {
                raw = true;
            } else if argument == "-p" {
                index += 1;
                let Some(value) = arguments.get(index) else {
                    let _ = writeln!(errors, "read: -p: option requires an argument");
                    return 2;
                };
                prompt = Some(value);
            } else if argument.starts_with('-') {
                let _ = writeln!(errors, "read: unsupported option {argument}");
                return 2;
            } else {
                names.push(arguments[index].clone());
            }
            index += 1;
        }
        if let Some(prompt) = prompt.filter(|_| input_is_terminal) {
            let _ = errors.write_all(prompt.as_encoded_bytes());
            let _ = errors.flush();
        }

        let mut line = Vec::new();
        let mut byte = [0_u8; 1];
        let mut read_any = false;
        loop {
            match input.read(&mut byte) {
                Ok(0) => break,
                Ok(_) if byte[0] == b'\n' => {
                    if cfg!(windows) && input_is_terminal && line.last() == Some(&b'\r') {
                        line.pop();
                    }
                    read_any = true;
                    break;
                }
                Ok(_) => {
                    read_any = true;
                    line.push(byte[0]);
                }
                Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                Err(error) => {
                    let _ = writeln!(errors, "read: {error}");
                    return 1;
                }
            }
        }
        if !read_any {
            return 1;
        }
        let mut line = String::from_utf8_lossy(&line).into_owned();
        if !raw {
            let mut unescaped = String::with_capacity(line.len());
            let mut characters = line.chars();
            while let Some(character) = characters.next() {
                if character == '\\' {
                    if let Some(next) = characters.next() {
                        unescaped.push(next);
                    } else {
                        unescaped.push(character);
                    }
                } else {
                    unescaped.push(character);
                }
            }
            line = unescaped;
        }
        if !array && names.is_empty() {
            return match self.assign("REPLY", &line) {
                Ok(()) => 0,
                Err(error) => {
                    let _ = writeln!(errors, "read: {error}");
                    1
                }
            };
        }
        let ifs = self
            .variable("IFS")
            .and_then(|value| value.into_string().ok())
            .unwrap_or_else(|| " \t\n".to_owned());
        let fields = if ifs.is_empty() {
            vec![line]
        } else {
            line.split(|character: char| ifs.contains(character))
                .filter(|field| !field.is_empty())
                .map(str::to_owned)
                .collect()
        };

        if array {
            let Some(name) = names.first().and_then(|name| name.to_str()) else {
                let _ = writeln!(errors, "read: -a: invalid array name");
                return 2;
            };
            if !valid_variable_name(name) {
                let _ = writeln!(errors, "read: {name}: not a valid identifier");
                return 2;
            }
            let values = fields.into_iter().enumerate().collect();
            return match self.assign_array(name, values) {
                Ok(()) => 0,
                Err(error) => {
                    let _ = writeln!(errors, "read: {error}");
                    1
                }
            };
        }

        let separator = ifs.chars().next().unwrap_or(' ').to_string();
        for (position, name) in names.iter().enumerate() {
            let name = name.to_string_lossy();
            let element = array_reference_operand(&name);
            if element.is_none() && !valid_variable_name(&name) {
                let _ = writeln!(errors, "read: {name}: not a valid identifier");
                return 2;
            }
            let value = if position + 1 == names.len() {
                fields
                    .iter()
                    .skip(position)
                    .cloned()
                    .collect::<Vec<_>>()
                    .join(&separator)
            } else {
                fields.get(position).cloned().unwrap_or_default()
            };
            let assigned = match element {
                Some((_, "")) => Err(io::Error::other(format!("{name}: bad array subscript"))),
                Some((_, "@" | "*")) => {
                    Err(io::Error::other(format!("{name}: bad array subscript")))
                }
                Some((array, index)) => crate::shell::arithmetic_word(index)
                    .and_then(|word| crate::shell_arithmetic::evaluate(&word.text, self))
                    .and_then(|index| {
                        if self.assign_array_element(array, index, &value)? {
                            Ok(())
                        } else {
                            Err(io::Error::other(format!("{name}: bad array subscript")))
                        }
                    }),
                None => self.assign(&name, &value),
            };
            if let Err(error) = assigned {
                let _ = writeln!(errors, "read: {error}");
                return 1;
            }
        }
        0
    }

    fn wait(
        &mut self,
        arguments: &[OsString],
        _output: &mut dyn Write,
        errors: &mut dyn Write,
    ) -> i32 {
        if arguments.is_empty() {
            let jobs = std::mem::take(&mut self.background_jobs);
            let mut status = 0;
            for mut job in jobs {
                status = match job.process.wait() {
                    Ok(Some(status)) => status,
                    Ok(None) => 130,
                    Err(error) => {
                        let _ = writeln!(errors, "wait: {}: {error}", job.pid);
                        127
                    }
                };
            }
            return status;
        }
        let mut status = 0;
        for argument in arguments {
            let Some(pid) = argument
                .to_str()
                .and_then(|value| value.parse::<u32>().ok())
            else {
                let _ = writeln!(errors, "wait: {}: not a child", argument.to_string_lossy());
                status = 127;
                continue;
            };
            let Some(index) = self.background_jobs.iter().position(|job| job.pid == pid) else {
                let _ = writeln!(errors, "wait: {pid}: not a child");
                status = 127;
                continue;
            };
            let mut job = self.background_jobs.remove(index);
            status = match job.process.wait() {
                Ok(Some(status)) => status,
                Ok(None) => 130,
                Err(error) => {
                    let _ = writeln!(errors, "wait: {pid}: {error}");
                    127
                }
            };
        }
        status
    }

    fn jobs(
        &mut self,
        arguments: &[OsString],
        output: &mut dyn Write,
        errors: &mut dyn Write,
    ) -> i32 {
        if !arguments.is_empty() {
            let _ = writeln!(
                errors,
                "jobs: options and job specifications are not supported"
            );
            return 2;
        }
        let count = self.background_jobs.len();
        for (index, job) in self.background_jobs.iter_mut().enumerate() {
            if job.status.is_none() {
                match job.process.try_wait() {
                    Ok(status) => job.status = status,
                    Err(error) => {
                        let _ = writeln!(errors, "jobs: {}: {error}", job.pid);
                        continue;
                    }
                }
            }
            let marker = if index + 1 == count {
                '+'
            } else if index + 2 == count {
                '-'
            } else {
                ' '
            };
            let state = job
                .status
                .map_or_else(|| "Running".to_owned(), |status| format!("Done ({status})"));
            if writeln!(output, "[{}]{marker} {state}\t{}", job.id, job.command).is_err() {
                return 1;
            }
        }
        0
    }

    pub(crate) fn shopt_enabled(&self, option: &str) -> bool {
        if option == "sourcepath" {
            !self.disabled_shopt.contains(option)
        } else if option == "expand_aliases" {
            self.shopt.contains(option) && !self.disabled_shopt.contains(option)
        } else {
            self.shopt.contains(option)
        }
    }

    fn shopt(
        &mut self,
        arguments: &[OsString],
        output: &mut dyn Write,
        errors: &mut dyn Write,
    ) -> i32 {
        let mut mode = 'p';
        let mut operands = Vec::new();
        for argument in arguments {
            match argument.to_str() {
                Some("-s") => mode = 's',
                Some("-u") => mode = 'u',
                Some("-q") => mode = 'q',
                Some("-p") => mode = 'p',
                Some("--") => continue,
                Some(option) if option.starts_with('-') => {
                    let _ = writeln!(errors, "shopt: {option}: invalid option");
                    return 2;
                }
                _ => operands.push(argument.to_string_lossy().into_owned()),
            }
        }
        if operands.is_empty() {
            if mode == 's' || mode == 'u' {
                let _ = writeln!(errors, "shopt: -s or -u requires an argument");
                return 2;
            }
            if mode == 'p' {
                for &option in SHOPT_OPTIONS {
                    let _ = writeln!(
                        output,
                        "shopt -{} {option}",
                        if self.shopt_enabled(option) { 's' } else { 'u' }
                    );
                }
            }
            return 0;
        }
        let mut status = 0;
        for option in operands {
            if !SHOPT_OPTIONS.contains(&option.as_str()) {
                let _ = writeln!(errors, "shopt: {option}: invalid shell option name");
                status = 1;
                continue;
            }
            match mode {
                's' => {
                    if option == "sourcepath" {
                        self.disabled_shopt.remove(&option);
                    } else {
                        self.disabled_shopt.remove(&option);
                        self.shopt.insert(option);
                    }
                }
                'u' => {
                    if option == "sourcepath" {
                        self.disabled_shopt.insert(option);
                    } else {
                        self.shopt.remove(&option);
                        if option == "expand_aliases" {
                            self.disabled_shopt.insert(option);
                        }
                    }
                }
                'q' => status |= i32::from(!self.shopt_enabled(&option)),
                _ => {
                    let _ = writeln!(
                        output,
                        "shopt -{} {option}",
                        if self.shopt_enabled(&option) {
                            's'
                        } else {
                            'u'
                        }
                    );
                }
            }
        }
        status
    }

    fn let_arithmetic(
        &mut self,
        arguments: &[OsString],
        errors: &mut dyn Write,
    ) -> Result<i32, UnboundParameter> {
        let mut result = 0;
        for argument in arguments {
            let Some(expression) = argument.to_str() else {
                let _ = writeln!(errors, "let: arithmetic expression is not valid Unicode");
                return Ok(1);
            };
            match crate::shell_arithmetic::evaluate(expression, self) {
                Ok(value) => result = value,
                Err(error) => match error.downcast::<UnboundParameter>() {
                    Ok(error) => return Err(error),
                    Err(error) => {
                        let _ = writeln!(errors, "let: {error}");
                        return Ok(1);
                    }
                },
            }
        }
        Ok(i32::from(result == 0))
    }

    fn declare(
        &mut self,
        arguments: &[OsString],
        output: &mut dyn Write,
        errors: &mut dyn Write,
    ) -> i32 {
        let arguments = arguments
            .strip_prefix(&[OsString::from("--")])
            .unwrap_or(arguments);
        if arguments.is_empty() {
            return self.print_declarations(&[], output, errors);
        }
        let mut indexed = false;
        let mut remove_indexed = false;
        let mut readonly = false;
        let mut print = false;
        let mut integer = None;
        let mut option_index = 0;
        while let Some(options) = arguments
            .get(option_index)
            .and_then(|option| option.to_str())
            .filter(|options| {
                options.len() > 1 && (options.starts_with('-') || options.starts_with('+'))
            })
        {
            if options == "--" {
                option_index += 1;
                break;
            }
            let options_on = options.starts_with('-');
            for flag in options[1..].bytes() {
                match (flag, options_on) {
                    (b'a', true) => {
                        indexed = true;
                        remove_indexed = false;
                    }
                    (b'a', false) => {
                        indexed = false;
                        remove_indexed = true;
                    }
                    (b'i', enabled) => integer = Some(enabled),
                    (b'r', true) => readonly = true,
                    (b'p', true) => print = true,
                    _ => {
                        let _ = writeln!(errors, "declare: unsupported option {}", options);
                        return 2;
                    }
                }
            }
            option_index += 1;
        }
        let options_present = option_index > 0;
        let operands = &arguments[option_index..];
        if print {
            return if operands.is_empty() && integer == Some(true) {
                self.print_integer_declarations(indexed, readonly, output, errors)
            } else if indexed && operands.is_empty() {
                self.print_indexed_arrays(output)
            } else {
                self.print_declarations(operands, output, errors)
            };
        }
        if options_present && !indexed && !remove_indexed && !readonly && integer.is_none() {
            let _ = writeln!(
                errors,
                "declare: unsupported option {}",
                arguments[option_index - 1].to_string_lossy()
            );
            return 2;
        }
        if operands.is_empty() {
            return if integer == Some(true) {
                self.print_integer_declarations(indexed, readonly, output, errors)
            } else if remove_indexed {
                0
            } else if indexed && readonly {
                self.print_readonly_arrays(output, false)
            } else if indexed {
                self.print_indexed_arrays(output)
            } else {
                self.print_readonly(output)
            };
        }
        let mut status = 0;
        for operand in operands {
            let operand = operand.to_string_lossy();
            let (name, value) = operand
                .split_once('=')
                .map_or((operand.as_ref(), None), |(name, value)| {
                    (name, Some(value))
                });
            let array_element = (!valid_variable_name(name))
                .then(|| array_reference_operand(name))
                .flatten();
            let variable_name = array_element.map_or(name, |(array_name, _)| array_name);
            if !valid_variable_name(variable_name) {
                let _ = writeln!(errors, "declare: `{operand}': not a valid identifier");
                status = 1;
                continue;
            }
            if array_element.is_some_and(|(_, index)| index.is_empty()) {
                if value.is_some() {
                    let _ = writeln!(errors, "declare: {variable_name}[]: bad array subscript");
                } else {
                    let _ = writeln!(errors, "declare: `{operand}': not a valid identifier");
                }
                status = 1;
                continue;
            }
            if remove_indexed {
                if self.arrays.contains_key(variable_name) {
                    let _ = writeln!(
                        errors,
                        "declare: {variable_name}: cannot destroy array variables in this way"
                    );
                    status = 1;
                }
                continue;
            }
            if (indexed || array_element.is_some())
                && let Err(error) = self.declare_indexed_array(variable_name)
            {
                let _ = writeln!(errors, "declare: {error}");
                status = 1;
                continue;
            }
            if let Some(enabled) = integer
                && let Err(error) = self.set_integer_attribute(variable_name, enabled)
            {
                let _ = writeln!(errors, "declare: {error}");
                status = 1;
                continue;
            }
            if let Some(value) = value {
                let assignment: Result<(), String> = if let Some((_, index)) = array_element {
                    let expression = crate::shell::arithmetic_word(index)
                        .map(|word| word.text)
                        .map_err(|error| error.to_string());
                    match expression.and_then(|expression| {
                        crate::shell_arithmetic::evaluate(&expression, self)
                            .map_err(|error| error.to_string())
                    }) {
                        Ok(index) => match self.assign_array_element(variable_name, index, value) {
                            Ok(true) => Ok(()),
                            Ok(false) => Err("bad array subscript".to_owned()),
                            Err(error) => Err(error.to_string()),
                        },
                        Err(error) => Err(error),
                    }
                } else {
                    self.assign(variable_name, value)
                        .map_err(|error| error.to_string())
                };
                if let Err(error) = assignment {
                    let _ = writeln!(errors, "declare: {error}");
                    status = 1;
                    continue;
                }
            } else if indexed {
                if let Err(error) = self.declare_indexed_array(variable_name) {
                    let _ = writeln!(errors, "declare: {error}");
                    status = 1;
                    continue;
                }
            } else if !self.arrays.contains_key(variable_name) {
                self.variables.entry(variable_name.to_owned()).or_default();
            }
            if readonly {
                self.readonly.insert(variable_name.to_owned());
            }
        }
        status
    }

    fn print_declarations(
        &self,
        operands: &[OsString],
        output: &mut dyn Write,
        errors: &mut dyn Write,
    ) -> i32 {
        let names: Vec<String> = if operands.is_empty() {
            let mut names = self.variables.keys().cloned().collect::<BTreeSet<_>>();
            names.extend(self.arrays.keys().cloned());
            names.extend(self.exported.iter().cloned());
            names.extend(self.integer_attributes.iter().cloned());
            names.extend(self.readonly.iter().cloned());
            names.extend(std::env::vars_os().filter_map(|(name, _)| name.into_string().ok()));
            names.into_iter().collect()
        } else {
            operands
                .iter()
                .map(|name| name.to_string_lossy().into_owned())
                .collect()
        };
        let mut status = 0;
        for name in names {
            if let Some(values) = self.arrays.get(&name) {
                if self
                    .write_array_declaration(&name, values, self.readonly.contains(&name), output)
                    .is_err()
                {
                    return 1;
                }
                continue;
            }
            let value = self.variable(&name);
            let mut attributes = String::new();
            if self.integer_attributes.contains(&name) {
                attributes.push('i');
            }
            if self.readonly.contains(&name) {
                attributes.push('r');
            }
            if self.exported.contains(&name) || std::env::var_os(&name).is_some() {
                attributes.push('x');
            }
            if value.is_none() && attributes.is_empty() {
                let _ = writeln!(errors, "declare: {name}: not found");
                status = 1;
                continue;
            }
            let flags = if attributes.is_empty() {
                "--".to_owned()
            } else {
                format!("-{attributes}")
            };
            let result = if let Some(value) = value {
                let value = quote_declaration_value(&value);
                writeln!(output, "declare {flags} {name}={value}")
            } else {
                writeln!(output, "declare {flags} {name}")
            };
            if result.is_err() {
                return 1;
            }
        }
        status
    }

    fn print_indexed_arrays(&self, output: &mut dyn Write) -> i32 {
        let mut arrays = self.arrays.iter().collect::<Vec<_>>();
        arrays.sort_unstable_by_key(|(name, _)| *name);
        for (name, values) in arrays {
            if self
                .write_array_declaration(
                    name,
                    values,
                    self.readonly.contains(name.as_str()),
                    output,
                )
                .is_err()
            {
                return 1;
            }
        }
        0
    }

    fn print_integer_declarations(
        &self,
        indexed_only: bool,
        readonly_only: bool,
        output: &mut dyn Write,
        errors: &mut dyn Write,
    ) -> i32 {
        let names = self
            .integer_attributes
            .iter()
            .filter(|name| {
                (!indexed_only || self.arrays.contains_key(name.as_str()))
                    && (!readonly_only || self.readonly.contains(name.as_str()))
            })
            .map(OsString::from)
            .collect::<Vec<_>>();
        if names.is_empty() {
            return 0;
        }
        self.print_declarations(&names, output, errors)
    }

    fn print_readonly_arrays(&self, output: &mut dyn Write, readonly_command: bool) -> i32 {
        let mut arrays = self.arrays.iter().collect::<Vec<_>>();
        arrays.sort_unstable_by_key(|(name, _)| *name);
        for (name, values) in arrays {
            if !self.readonly.contains(name.as_str()) {
                continue;
            }
            let result = if readonly_command {
                let elements = values
                    .iter()
                    .map(|(index, value)| {
                        format!("[{index}]={}", quote_declaration_value(OsStr::new(value)))
                    })
                    .collect::<Vec<_>>()
                    .join(" ");
                if values.is_empty() && !self.array_has_value(name) {
                    writeln!(output, "readonly -a {name}")
                } else {
                    writeln!(output, "readonly -a {name}=({elements})")
                }
            } else {
                self.write_array_declaration(name, values, true, output)
            };
            if result.is_err() {
                return 1;
            }
        }
        0
    }

    fn write_array_declaration(
        &self,
        name: &str,
        values: &BTreeMap<usize, String>,
        readonly: bool,
        output: &mut dyn Write,
    ) -> io::Result<()> {
        let mut attributes = String::from("a");
        if self.integer_attributes.contains(name) {
            attributes.push('i');
        }
        if readonly {
            attributes.push('r');
        }
        let flags = format!("-{attributes}");
        if values.is_empty() {
            if self.array_has_value(name) {
                writeln!(output, "declare {flags} {name}=()")
            } else {
                writeln!(output, "declare {flags} {name}")
            }
        } else {
            let elements = values
                .iter()
                .map(|(index, value)| {
                    format!("[{index}]={}", quote_declaration_value(OsStr::new(value)))
                })
                .collect::<Vec<_>>()
                .join(" ");
            writeln!(output, "declare {flags} {name}=({elements})")
        }
    }

    fn array_has_value(&self, name: &str) -> bool {
        self.assigned_arrays.contains(name)
            || matches!(name, "BASH_ARGC" | "BASH_ARGV" | "DIRSTACK" | "GROUPS")
    }

    fn print_readonly(&self, output: &mut dyn Write) -> i32 {
        for name in &self.readonly {
            if let Some(values) = self.arrays.get(name) {
                if self
                    .write_array_declaration(name, values, true, output)
                    .is_err()
                {
                    return 1;
                }
                continue;
            }
            let exported = std::env::var_os(name).is_some();
            let mut attributes = String::new();
            if self.integer_attributes.contains(name) {
                attributes.push('i');
            }
            attributes.push('r');
            if exported {
                attributes.push('x');
            }
            let flags = format!("-{attributes}");
            let result = if let Some(value) = self.variable(name) {
                let value = quote_declaration_value(&value);
                writeln!(output, "declare {flags} {name}={value}")
            } else {
                writeln!(output, "declare {flags} {name}")
            };
            if result.is_err() {
                return 1;
            }
        }
        0
    }

    pub(crate) fn export(
        &mut self,
        arguments: &[OsString],
        output: &mut dyn Write,
        errors: &mut dyn Write,
    ) -> i32 {
        let arguments = arguments
            .strip_prefix(&[OsString::from("--")])
            .unwrap_or(arguments);
        if arguments.is_empty() || arguments == ["-p"] {
            let mut variables = std::env::vars_os().collect::<Vec<_>>();
            variables.sort_by(|left, right| left.0.cmp(&right.0));
            let mut printed = BTreeSet::new();
            for (name, value) in variables {
                let name = name.to_string_lossy();
                let value = quote_declaration_value(&value);
                if writeln!(output, "declare -x {name}={value}").is_err() {
                    return 1;
                }
                printed.insert(name.into_owned());
            }
            for name in &self.exported {
                if !printed.contains(name) && writeln!(output, "declare -x {name}").is_err() {
                    return 1;
                }
            }
            return 0;
        }
        if arguments.iter().any(|argument| argument == "-p") {
            let _ = writeln!(errors, "export: -p must be used without operands");
            return 2;
        }
        let mut status = 0;
        for argument in arguments {
            let operand = argument.to_string_lossy();
            let (name, value) = operand
                .split_once('=')
                .map_or((operand.as_ref(), None), |(name, value)| {
                    (name, Some(value))
                });
            if !valid_variable_name(name) {
                let _ = writeln!(errors, "export: not a valid identifier: {operand}");
                status = 1;
                continue;
            }
            if value.is_some()
                && let Err(error) = self.check_writable(name)
            {
                let _ = writeln!(errors, "{error}");
                status = 1;
                continue;
            }
            self.exported.insert(name.to_owned());
            let local = self.variables.remove(name);
            if let Some(value) = value.or(local.as_deref()) {
                unsafe { std::env::set_var(name, value) };
            }
        }
        status
    }

    fn mark_readonly(
        &mut self,
        arguments: &[OsString],
        output: &mut dyn Write,
        errors: &mut dyn Write,
    ) -> i32 {
        let arguments = arguments
            .strip_prefix(&[OsString::from("--")])
            .unwrap_or(arguments);
        if arguments.is_empty() || arguments == ["-p"] {
            return self.print_readonly(output);
        }
        let (indexed, operands) = if arguments.first() == Some(&OsString::from("-a")) {
            (true, &arguments[1..])
        } else {
            (false, arguments)
        };
        if indexed && operands.is_empty() {
            return self.print_readonly_arrays(output, self.posix);
        }
        let mut status = 0;
        for argument in operands {
            let operand = argument.to_string_lossy();
            let (name, value) = operand
                .split_once('=')
                .map_or((operand.as_ref(), None), |(name, value)| {
                    (name, Some(value))
                });
            if indexed && valid_variable_name(name) {
                if let Err(error) = self.declare_indexed_array(name) {
                    let _ = writeln!(errors, "readonly: {error}");
                    status = 1;
                    continue;
                }
            } else if !valid_variable_name(name) {
                let _ = writeln!(errors, "readonly: `{operand}': not a valid identifier");
                status = 1;
                continue;
            }
            if let Some(value) = value
                && let Err(error) = self.assign(name, value)
            {
                let _ = writeln!(errors, "{error}");
                status = 1;
                continue;
            }
            self.readonly.insert(name.to_owned());
        }
        status
    }

    fn unset(&mut self, arguments: &[OsString], errors: &mut dyn Write) -> i32 {
        let arguments = arguments
            .strip_prefix(&[OsString::from("--")])
            .unwrap_or(arguments);
        let (function_mode, arguments) = match arguments {
            [option, rest @ ..] if option == "-f" => (true, rest),
            [option, rest @ ..] if option == "-v" => (false, rest),
            _ => (false, arguments),
        };
        let arguments = arguments
            .strip_prefix(&[OsString::from("--")])
            .unwrap_or(arguments);
        let mut status = 0;
        for argument in arguments {
            let name = argument.to_string_lossy();
            if function_mode {
                self.functions.remove(name.as_ref());
            } else if let Some((array_name, index)) = crate::shell::array_parameter(&name) {
                if self.check_writable(array_name).is_err() {
                    let _ = writeln!(
                        errors,
                        "unset: {array_name}: cannot unset: readonly variable"
                    );
                    status = 1;
                } else if !self.arrays.contains_key(array_name)
                    && (self.variables.contains_key(array_name)
                        || std::env::var_os(array_name).is_some())
                {
                    let _ = writeln!(errors, "unset: {array_name}: not an array variable");
                    status = 1;
                } else if matches!(index, "@" | "*") {
                    self.unset_variable(array_name);
                } else if index.is_empty() {
                    let _ = writeln!(errors, "unset: {name}: bad array subscript");
                    status = 1;
                } else {
                    match crate::shell_arithmetic::evaluate(index, self) {
                        Ok(index) => {
                            if let Err(error) = self.unset_array_element(array_name, index) {
                                let _ = writeln!(errors, "unset: {error}");
                                status = 1;
                            }
                        }
                        Err(_) => {
                            let _ = writeln!(errors, "unset: {name}: bad array subscript");
                            status = 1;
                        }
                    }
                }
            } else if !valid_variable_name(&name) {
                let _ = writeln!(errors, "unset: `{name}': not a valid identifier");
                status = 1;
            } else if self.check_writable(&name).is_err() {
                let _ = writeln!(errors, "unset: {name}: cannot unset: readonly variable");
                status = 1;
            } else {
                self.unset_variable(&name);
            }
        }
        status
    }

    pub fn snapshot(&self) -> io::Result<Option<NamedTempFile>> {
        if self.aliases.is_empty()
            && self.history.is_empty()
            && self.variables.is_empty()
            && self.arrays.is_empty()
            && self.integer_attributes.is_empty()
            && self.readonly.is_empty()
            && self.exported.is_empty()
            && self.functions.is_empty()
            && self.shopt.is_empty()
            && self.disabled_shopt.is_empty()
            && !self.nounset
            && !self.bash_arrays_initialized
            && self.invocation.name.is_empty()
            && self.invocation.arguments.is_empty()
        {
            return Ok(None);
        }
        let mut file = NamedTempFile::new()?;
        let mut output = BufWriter::new(file.as_file_mut());
        serde_json::to_writer(&mut output, self)?;
        output.flush()?;
        drop(output);
        Ok(Some(file))
    }

    pub fn from_snapshot(path: &OsStr) -> io::Result<Self> {
        if path.is_empty() {
            return Ok(Self::default());
        }
        Ok(serde_json::from_reader(BufReader::new(File::open(path)?))?)
    }
}

fn quote_declaration_value(value: &OsStr) -> String {
    let value = value
        .to_string_lossy()
        .replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace('$', "\\$")
        .replace('`', "\\`");
    format!("\"{value}\"")
}

pub(crate) fn array_reference_operand(operand: &str) -> Option<(&str, &str)> {
    crate::shell::array_parameter(operand)
}

fn set(
    state: &mut ShellState,
    arguments: &[OsString],
    _output: &mut dyn Write,
    errors: &mut dyn Write,
) -> i32 {
    let mut index = 0;
    while let Some(argument) = arguments.get(index) {
        if argument == "--" {
            state.invocation.arguments = arguments[index + 1..].to_vec();
            return 0;
        }
        match argument.to_str() {
            Some("-o" | "+o") => {
                let enabled = argument == "-o";
                index += 1;
                match arguments.get(index).and_then(|name| name.to_str()) {
                    Some("nounset" | "u") => state.nounset = enabled,
                    Some("allexport" | "a") => state.allexport = enabled,
                    Some("posix") => state.posix = enabled,
                    _ => {
                        let _ = writeln!(errors, "set: only nounset is supported by -o");
                        return 2;
                    }
                }
            }
            Some(option) if option.starts_with('-') && option.len() > 1 => {
                if option[1..].is_empty()
                    || !option[1..]
                        .bytes()
                        .all(|letter| matches!(letter, b'u' | b'a'))
                {
                    let _ = writeln!(errors, "set: unsupported option {option}");
                    return 2;
                }
                for letter in option[1..].bytes() {
                    match letter {
                        b'u' => state.nounset = true,
                        b'a' => state.allexport = true,
                        _ => unreachable!(),
                    }
                }
            }
            Some(option) if option.starts_with('+') && option.len() > 1 => {
                if option[1..].is_empty()
                    || !option[1..]
                        .bytes()
                        .all(|letter| matches!(letter, b'u' | b'a'))
                {
                    let _ = writeln!(errors, "set: unsupported option {option}");
                    return 2;
                }
                for letter in option[1..].bytes() {
                    match letter {
                        b'u' => state.nounset = false,
                        b'a' => state.allexport = false,
                        _ => unreachable!(),
                    }
                }
            }
            _ => break,
        }
        index += 1;
    }
    if index == arguments.len() {
        return 0;
    }
    state.invocation.arguments = arguments[index..].to_vec();
    0
}

fn shift_positional(
    invocation: &mut Invocation,
    arguments: &[OsString],
    errors: &mut dyn Write,
) -> i32 {
    let amount = match arguments {
        [] => 1,
        [amount] => match amount
            .to_str()
            .and_then(|value| value.parse::<usize>().ok())
        {
            Some(amount) => amount,
            None => {
                let _ = writeln!(
                    errors,
                    "shift: {}: numeric argument required",
                    arguments[0].to_string_lossy()
                );
                return 2;
            }
        },
        _ => {
            let _ = writeln!(errors, "shift: too many arguments");
            return 2;
        }
    };
    if amount > invocation.arguments.len() {
        return 1;
    }
    invocation.arguments.drain(..amount);
    0
}
