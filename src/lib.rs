mod aliases;
mod awk;
mod bc;
mod checksum;
mod children;
mod clear;
mod cmp;
mod command_cache;
mod completion;
mod compression;
mod cpio;
mod diff;
mod external;
mod file_management;
mod file_modes;
mod file_type;
mod files;
mod function_print;
mod glob;
mod grep;
mod hexdump;
mod history;
mod iconv;
mod install;
mod interactive;
mod job_control;
mod jq;
mod less;
#[cfg(windows)]
mod line_editor;
mod line_endings;
mod locate;
#[cfg(windows)]
mod nohup;
mod pager;
mod pipeline;
mod printf;
mod printf_time;
#[cfg(windows)]
mod process_search;
#[cfg(windows)]
mod ps;
mod regex_tools;
mod rename;
mod rev;
#[cfg(windows)]
mod scp_local;
mod search;
mod sed;
mod shell;
mod shell_arithmetic;
mod shell_builtins;
mod shell_devices;
mod shell_help;
mod shell_state;
mod shell_text;
#[cfg(windows)]
mod stat;
mod storage;
mod strings;
mod tar;
mod text;
#[cfg(windows)]
mod top;
mod tree;
mod type_builtin;
mod upstream;
mod watch;
mod whereis;
mod which;
#[cfg(windows)]
mod windows_acl;
#[cfg(windows)]
mod windows_attributes;
#[cfg(windows)]
mod windows_identity;
#[cfg(windows)]
mod windows_metadata;
#[cfg(windows)]
mod windows_openssh;
#[cfg(windows)]
mod windows_permissions;
#[cfg(windows)]
mod windows_sync;
mod xxd;
mod zip_archive;
mod zipinfo;

use std::ffi::{OsStr, OsString};
use std::io::{IsTerminal, Read, Write};
use std::path::Path;
use std::{env, process};

use crate::shell_state::{Invocation, ShellState, session_builtin_required};

pub fn main() {
    process::exit(run(false));
}

#[doc(hidden)]
pub fn test_driver() {
    process::exit(run(true));
}

fn run(test_driver: bool) -> i32 {
    printf_time::mark_shell_start();
    let mut arguments = env::args_os();
    let argv_zero = arguments.next();
    let executable = env::current_exe()
        .ok()
        .or_else(|| argv_zero.as_ref().map(Into::into));
    #[allow(unused_mut)]
    let mut arguments: Vec<_> = arguments.collect();
    #[cfg(windows)]
    let descriptors = match children::take_inherited_descriptors(&mut arguments) {
        Ok(descriptors) => descriptors,
        Err(error) => {
            eprintln!("wbash: cannot load inherited descriptors: {error}");
            return 2;
        }
    };
    #[cfg(not(windows))]
    let descriptors = Default::default();
    let script_name_override =
        if arguments.first() == Some(&OsString::from(pipeline::SCRIPT_PATH_FLAG)) {
            let name = arguments.get(1).cloned();
            if name.is_some() {
                arguments.drain(..2);
            }
            name
        } else {
            None
        };
    let argv_zero_override = if arguments.first() == Some(&OsString::from(pipeline::ARGV0_FLAG)) {
        let name = arguments.get(1).cloned();
        if name.is_some() {
            arguments.drain(..2);
        }
        name
    } else {
        None
    };
    if let [flag, source] = arguments.as_slice()
        && flag == "--wbash-run-command-string"
    {
        return source.to_str().map_or(2, |source| {
            interactive::execute_noninteractive(source, &mut ShellState::default(), true, None)
        });
    }
    if let [flag, command, operands @ ..] = arguments.as_slice()
        && flag == pipeline::BUILTIN_FLAG
    {
        return command.to_str().map_or(127, |name| {
            if grep::handles(name) {
                pipeline::grep(name, operands)
            } else if let Some(utility) = builtin(name) {
                pipeline::utility(utility, operands)
            } else {
                upstream::resolve(name)
                    .map_or(127, |utility| upstream::run(name, utility, operands))
            }
        });
    }
    if let [flag, program, snapshot, operands @ ..] = arguments.as_slice()
        && flag == pipeline::SESSION_BUILTIN_FLAG
        && let Some(program) = program
            .to_str()
            .filter(|program| session_builtin_required(program, operands))
    {
        return with_state(snapshot, descriptors, |state| {
            pipeline::run_session_builtin_worker(program, operands, state)
        });
    }
    if let [
        flag,
        snapshot,
        status,
        loop_depth,
        expand_aliases,
        operands @ ..,
    ] = arguments.as_slice()
        && flag == pipeline::SOURCE_FLAG
    {
        let Some(status) = status.to_str().and_then(|value| value.parse().ok()) else {
            return 2;
        };
        let Some(loop_depth) = loop_depth.to_str().and_then(|value| value.parse().ok()) else {
            return 2;
        };
        return with_state(snapshot, descriptors, |state| {
            pipeline::run_source_worker(operands, status, loop_depth, expand_aliases == "1", state)
        });
    }
    if let [flag, source, snapshot, status, loop_depth, origin @ ..] = arguments.as_slice()
        && matches!(
            flag.to_str(),
            Some(
                pipeline::SUBSTITUTION_FLAG
                    | pipeline::STAGE_FLAG
                    | pipeline::BACKGROUND_FLAG
                    | pipeline::EXPANSION_STAGE_FLAG
            )
        )
    {
        let Some(status) = status.to_str().and_then(|value| value.parse().ok()) else {
            return 2;
        };
        let Some(loop_depth) = loop_depth.to_str().and_then(|value| value.parse().ok()) else {
            return 2;
        };
        let substitution_line = if flag == pipeline::SUBSTITUTION_FLAG {
            match origin {
                [] => 1,
                [line] => match line.to_str().and_then(|value| value.parse().ok()) {
                    Some(line) => line,
                    None => return 2,
                },
                [line, _] => match line.to_str().and_then(|value| value.parse().ok()) {
                    Some(line) => line,
                    None => return 2,
                },
                _ => return 2,
            }
        } else {
            0
        };
        let worker_origin = if flag == pipeline::SUBSTITUTION_FLAG {
            None
        } else {
            match origin {
                [] => None,
                [name, line] if flag == pipeline::STAGE_FLAG => {
                    let Some(line) = line.to_str().and_then(|value| value.parse().ok()) else {
                        return 2;
                    };
                    Some((name.clone(), line, false))
                }
                [name, line, marker] if flag == pipeline::STAGE_FLAG && marker == "script" => {
                    let Some(line) = line.to_str().and_then(|value| value.parse().ok()) else {
                        return 2;
                    };
                    Some((name.clone(), line, true))
                }
                _ => return 2,
            }
        };
        return with_state(snapshot, descriptors, |state| {
            state.reset_subshell_traps();
            if flag == pipeline::BACKGROUND_FLAG {
                if !snapshot.is_empty() {
                    let _ = std::fs::remove_file(snapshot);
                }
                state.background_context = true;
                children::ignore_console_interrupts();
            }
            source.to_str().map_or(2, |source| {
                if flag == pipeline::SUBSTITUTION_FLAG {
                    state.xtrace_depth += 1;
                    if !state.shopt_enabled("inherit_errexit") {
                        state.set_option("errexit", false);
                    }
                    interactive::substitute(
                        source,
                        status,
                        state,
                        loop_depth,
                        substitution_line,
                        origin.get(1).map(|name| name.as_os_str()),
                    )
                } else {
                    let mode = if flag == pipeline::EXPANSION_STAGE_FLAG {
                        pipeline::RunMode::CommandString
                    } else {
                        pipeline::RunMode::Worker
                    };
                    pipeline::run_script_at(source, status, state, mode, loop_depth, worker_origin)
                }
            })
        });
    }
    let entry = executable
        .as_deref()
        .and_then(Path::file_stem)
        .and_then(OsStr::to_str)
        .unwrap_or("wbash")
        .to_ascii_lowercase();

    if entry != "wbash" {
        if arguments.as_slice().len() == 1
            && arguments[0] == "--help"
            && shell_help::contains(&entry)
        {
            return match shell_help::write(&entry, &mut std::io::stdout().lock()) {
                Ok(_) => 0,
                Err(_) => 1,
            };
        }
        if grep::handles(&entry) {
            return pipeline::grep(&entry, &arguments);
        }
        if let Some(utility) = builtin(&entry) {
            return pipeline::standalone(&entry, utility, &arguments);
        }
        if let Some(utility) = upstream::resolve(&entry) {
            return upstream::run(&entry, utility, &arguments);
        }
    }

    if test_driver && let [flag, source] = arguments.as_slice() {
        if flag == "-c" {
            return source.to_str().map_or(2, |source| {
                interactive::execute(source, 0, &mut ShellState::default())
            });
        }
        if flag == "--wbash-test-session" {
            return source.to_str().map_or(2, interactive::execute_session);
        }
    }
    if arguments
        .first()
        .is_some_and(|argument| argument == "--help")
    {
        print_wbash_help();
        return 0;
    }
    let Some(invocation) = parse_invocation(&arguments) else {
        eprintln!(
            "usage: wbash [-c command [name [argument ...]] | -s [argument ...] | [--] script [argument ...]]"
        );
        return 2;
    };
    match invocation.mode {
        InvocationMode::Stdin(parameters) if !std::io::stdin().is_terminal() => {
            run_stdin_script(&invocation.options, parameters, descriptors)
        }
        InvocationMode::Stdin(parameters) => {
            if parameters.is_empty() {
                interactive::launch()
            } else {
                run_stdin_script(&invocation.options, parameters, descriptors)
            }
        }
        #[cfg(windows)]
        InvocationMode::Session => interactive::console_session(),
        InvocationMode::Command(source, operands) => {
            let (name, parameters) = match operands.split_first() {
                Some((name, parameters)) if !name.is_empty() || argv_zero_override.is_none() => {
                    (name.as_os_str(), parameters)
                }
                _ => (
                    argv_zero_override.as_deref().unwrap_or(OsStr::new("wbash")),
                    &[][..],
                ),
            };
            let mut state = invocation.options.state(Invocation::new(name, parameters));
            state.descriptors = descriptors;
            let Some(source) = source.to_str() else {
                eprintln!("wbash: command text is not valid Unicode");
                return 2;
            };
            execute_noninteractive(source, &mut state, true, None)
        }
        InvocationMode::Script(script, parameters) => run_script(
            &invocation.options,
            script,
            parameters,
            descriptors,
            script_name_override.as_deref(),
            argv_zero_override.as_deref(),
        ),
    }
}

fn print_wbash_help() {
    println!(
        r#"wbash - Windows 原生 Bash 兼容 Shell

Usage:
  wbash                           打开交互终端
  wbash -c command [name [arg...]]
  wbash -s [arg...]               从标准输入读取脚本
  wbash [--] script [arg...]      执行脚本文件

Options:
  -c command  执行命令字符串，可选名称成为 $0。
  -s          从标准输入读取命令。
  -e          遇到未处理的命令失败时退出。
  -u          将未定义变量的展开视为错误。
  -x          将命令跟踪输出到标准错误。
  -E          让函数和子 Shell 继承 ERR 处理器。
  -a          自动导出赋值的变量。
  -f          关闭路径名展开。
  -o name     启用命名选项，例如 pipefail。
  --posix     启用 POSIX 模式。
  --          结束选项解析。
  --help      显示此帮助并退出。

Examples:
  wbash -c 'printf "%s\n" hello'
  wbash -e -- script.sh first
  wbash -o pipefail -c 'false | true'"#
    );
}

#[derive(Default)]
struct InvocationOptions {
    interactive: bool,
    login: bool,
    nounset: bool,
    allexport: bool,
    noglob: bool,
    posix: bool,
    errexit: bool,
    pipefail: bool,
    xtrace: bool,
    errtrace: bool,
}

impl InvocationOptions {
    fn state(&self, invocation: Invocation) -> ShellState {
        let mut state = ShellState {
            nounset: self.nounset,
            allexport: self.allexport,
            noglob: self.noglob,
            invocation,
            ..ShellState::default()
        };
        let initial_last_argument = state.invocation.name.clone();
        state.set_last_argument(&initial_last_argument);
        if self.login {
            state.shopt.insert("login_shell".to_owned());
        }
        if self.interactive {
            state.shopt.insert("expand_aliases".to_owned());
            state.shopt.insert("interactive_comments".to_owned());
        }
        state.set_option("posix", self.posix);
        for (name, enabled) in [
            ("errexit", self.errexit),
            ("pipefail", self.pipefail),
            ("xtrace", self.xtrace),
            ("errtrace", self.errtrace),
        ] {
            if enabled {
                state.set_option(name, true);
            }
        }
        state
    }
}

enum InvocationMode<'a> {
    Command(&'a OsStr, &'a [OsString]),
    Stdin(&'a [OsString]),
    Script(&'a OsStr, &'a [OsString]),
    #[cfg(windows)]
    Session,
}

struct ParsedInvocation<'a> {
    options: InvocationOptions,
    mode: InvocationMode<'a>,
}

fn parse_invocation(arguments: &[OsString]) -> Option<ParsedInvocation<'_>> {
    #[cfg(windows)]
    if let [flag] = arguments
        && flag == interactive::SESSION_FLAG
    {
        return Some(ParsedInvocation {
            options: InvocationOptions::default(),
            mode: InvocationMode::Session,
        });
    }
    let mut options = InvocationOptions::default();
    let mut command = false;
    let mut stdin_script = false;
    let mut index = 0;
    while let Some(argument) = arguments.get(index) {
        if !argument.as_encoded_bytes().starts_with(b"-") {
            break;
        }
        let text = argument.to_str()?;
        if text == "--" {
            index += 1;
            break;
        }
        if text == "-" {
            index += 1;
            return Some(ParsedInvocation {
                options,
                mode: InvocationMode::Stdin(&arguments[index..]),
            });
        }
        if text.starts_with("--") {
            match text {
                "--posix" => options.posix = true,
                "--login" => options.login = true,
                "--norc" | "--noprofile" | "--noediting" | "--verbose" => {}
                _ => return None,
            }
            index += 1;
            continue;
        }
        let letters = &text[1..];
        let mut offset = 0;
        while offset < letters.len() {
            let letter = letters.as_bytes()[offset] as char;
            offset += 1;
            match letter {
                'c' => command = true,
                's' => stdin_script = true,
                'u' => options.nounset = true,
                'a' => options.allexport = true,
                'f' => options.noglob = true,
                'e' => options.errexit = true,
                'x' => options.xtrace = true,
                'E' => options.errtrace = true,
                'i' => options.interactive = true,
                'l' => options.login = true,
                'm' | 'b' | 'B' | 'C' | 'H' | 'P' | 'T' | 'h' | 'k' | 'p' | 't' | 'v' | 'n'
                | 'r' => {}
                'o' => {
                    let name = if offset < letters.len() {
                        let name = &letters[offset..];
                        offset = letters.len();
                        name.to_owned()
                    } else {
                        index += 1;
                        arguments.get(index)?.to_str()?.to_owned()
                    };
                    match name.as_str() {
                        "nounset" | "u" => options.nounset = true,
                        "allexport" | "a" => options.allexport = true,
                        "noglob" | "f" => options.noglob = true,
                        "posix" => options.posix = true,
                        "errexit" => options.errexit = true,
                        "pipefail" => options.pipefail = true,
                        "xtrace" => options.xtrace = true,
                        "errtrace" => options.errtrace = true,
                        "history" => {}
                        _ => return None,
                    }
                }
                _ => return None,
            }
        }
        index += 1;
    }
    let operands = &arguments[index..];
    if command {
        let (source, name) = operands.split_first()?;
        return Some(ParsedInvocation {
            options,
            mode: InvocationMode::Command(source, name),
        });
    }
    if stdin_script || operands.is_empty() {
        return Some(ParsedInvocation {
            options,
            mode: InvocationMode::Stdin(operands),
        });
    }
    #[cfg(windows)]
    if operands.len() == 1 && operands[0] == interactive::SESSION_FLAG {
        return Some(ParsedInvocation {
            options,
            mode: InvocationMode::Session,
        });
    }
    let (script, parameters) = operands.split_first()?;
    Some(ParsedInvocation {
        options,
        mode: InvocationMode::Script(script, parameters),
    })
}

fn run_stdin_script(
    options: &InvocationOptions,
    parameters: &[OsString],
    descriptors: std::collections::BTreeMap<u32, std::fs::File>,
) -> i32 {
    let mut state = options.state(Invocation::new(OsStr::new("wbash"), parameters));
    state.descriptors = descriptors;
    state.initialize_bash(None);
    if let Some(startup) = env::var_os("BASH_ENV")
        && let Ok(startup) = std::fs::read_to_string(files::windows_path(&startup))
    {
        interactive::execute_noninteractive(&startup, &mut state, false, None);
    }
    pipeline::run_stdin_script(&mut state)
}

fn resolve_script_path(script: &OsStr) -> std::path::PathBuf {
    let path = files::windows_path(script);
    if path.is_file() || path.is_absolute() {
        return path;
    }
    let has_separator = script
        .to_string_lossy()
        .chars()
        .any(|character| matches!(character, '/' | '\\'));
    if !has_separator && let Some(path_variable) = env::var_os("PATH") {
        for directory in files::split_path_list(&path_variable) {
            let candidate = directory.join(&path);
            if candidate.is_file() {
                return candidate;
            }
        }
    }
    path
}

fn run_script(
    options: &InvocationOptions,
    script: &OsStr,
    parameters: &[OsString],
    descriptors: std::collections::BTreeMap<u32, std::fs::File>,
    display_name: Option<&OsStr>,
    shell_name: Option<&OsStr>,
) -> i32 {
    let path = resolve_script_path(script);
    let display_name = display_script_name(display_name.unwrap_or(script));
    let source = std::fs::metadata(&path).and_then(|metadata| {
        if metadata.is_dir() {
            return Err(std::io::ErrorKind::IsADirectory.into());
        }
        #[cfg(windows)]
        if external::is_pe_executable(&path) {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "cannot execute binary file",
            ));
        }
        pipeline::read_source_file(&path)
    });
    match source {
        Ok(source) => {
            let mut state = options.state(Invocation::new(&display_name, parameters));
            state.descriptors = descriptors;
            execute_noninteractive(&source, &mut state, false, Some(&display_name))
        }
        Err(error) => {
            let prefix = if error.kind() == std::io::ErrorKind::InvalidData
                || error.kind() == std::io::ErrorKind::IsADirectory && display_name == "/"
            {
                display_name.to_string_lossy().into_owned()
            } else {
                shell_name
                    .unwrap_or(OsStr::new("wbash"))
                    .to_string_lossy()
                    .into_owned()
            };
            eprintln!(
                "{prefix}: {}: {}",
                display_name.to_string_lossy(),
                display_script_error(&error)
            );
            if error.kind() == std::io::ErrorKind::NotFound {
                127
            } else {
                126
            }
        }
    }
}

fn display_script_name(name: &OsStr) -> OsString {
    #[cfg(windows)]
    if let Some(text) = name.to_str()
        && let Some(rest) = text.strip_prefix(r".\")
    {
        return format!("./{}", rest.replace('\\', "/")).into();
    }
    name.to_owned()
}

fn display_script_error(error: &std::io::Error) -> String {
    if error.kind() == std::io::ErrorKind::NotFound {
        "No such file or directory".to_owned()
    } else if error.kind() == std::io::ErrorKind::PermissionDenied
        && error.raw_os_error() == Some(5)
    {
        "Permission denied".to_owned()
    } else if error.kind() == std::io::ErrorKind::IsADirectory {
        "Is a directory".to_owned()
    } else if cfg!(windows) && error.raw_os_error() == Some(267) {
        "Not a directory".to_owned()
    } else {
        error.to_string()
    }
}

fn execute_noninteractive(
    source: &str,
    state: &mut ShellState,
    command_string: bool,
    source_name: Option<&OsStr>,
) -> i32 {
    state.initialize_bash(source_name);
    if let Some(startup) = env::var_os("BASH_ENV")
        && let Ok(startup) = std::fs::read_to_string(files::windows_path(&startup))
    {
        interactive::execute_noninteractive(&startup, state, false, None);
    }
    interactive::execute_noninteractive(source, state, command_string, source_name)
}

fn with_state(
    snapshot: &OsStr,
    descriptors: std::collections::BTreeMap<u32, std::fs::File>,
    run: impl FnOnce(&mut ShellState) -> i32,
) -> i32 {
    match ShellState::from_snapshot(snapshot) {
        Ok(mut state) => {
            state.descriptors = descriptors;
            if state.background_context {
                children::ignore_console_interrupts();
            }
            run(&mut state)
        }
        Err(error) => {
            eprintln!("wbash: cannot load shell state: {error}");
            1
        }
    }
}

type Utility = fn(&[OsString], &mut dyn Read, &mut dyn Write, &mut dyn Write) -> i32;

fn has_utility(name: &str) -> bool {
    grep::handles(name) || builtin(name).is_some() || upstream::resolve(name).is_some()
}

fn builtin(command: &str) -> Option<Utility> {
    match command {
        "cat" => Some(files::cat),
        "clear" => Some(clear::clear),
        "hexdump" => Some(hexdump::hexdump),
        "strings" => Some(strings::strings),
        "xxd" => Some(xxd::xxd),
        "install" => Some(install::install),
        "file" => Some(file_type::file),
        "cmp" => Some(cmp::cmp),
        "gzip" => Some(|args, input, output, errors| {
            compression::run("gzip", args, input, output, errors)
        }),
        "gunzip" => Some(|args, input, output, errors| {
            compression::run("gunzip", args, input, output, errors)
        }),
        "zcat" => Some(|args, input, output, errors| {
            compression::run("zcat", args, input, output, errors)
        }),
        "zgrep" => Some(compression::zgrep),
        "bzip2" => Some(|args, input, output, errors| {
            compression::run("bzip2", args, input, output, errors)
        }),
        "bunzip2" => Some(|args, input, output, errors| {
            compression::run("bunzip2", args, input, output, errors)
        }),
        "bzcat" => Some(|args, input, output, errors| {
            compression::run("bzcat", args, input, output, errors)
        }),
        "xz" => {
            Some(|args, input, output, errors| compression::run("xz", args, input, output, errors))
        }
        "unxz" => Some(|args, input, output, errors| {
            compression::run("unxz", args, input, output, errors)
        }),
        "xzcat" => Some(|args, input, output, errors| {
            compression::run("xzcat", args, input, output, errors)
        }),
        "tar" => Some(tar::tar),
        "cpio" => Some(cpio::cpio),
        "zip" => Some(zip_archive::zip),
        "unzip" => Some(zip_archive::unzip),
        "zipinfo" => Some(zipinfo::zipinfo),
        "which" => Some(which::which),
        "whereis" => Some(whereis::whereis),
        "locate" => Some(locate::locate),
        "updatedb" => Some(locate::updatedb),
        "rename" => Some(rename::rename),
        "dos2unix" => Some(line_endings::dos2unix),
        "iconv" => Some(iconv::iconv),
        "unix2dos" => Some(line_endings::unix2dos),
        "tree" => Some(tree::tree),
        #[cfg(windows)]
        "stat" => Some(stat::stat),
        #[cfg(windows)]
        "chmod" => Some(|args, _, output, errors| windows_permissions::chmod(args, output, errors)),
        #[cfg(windows)]
        "chown" => Some(|args, _, output, errors| {
            windows_permissions::ownership("chown", args, output, errors)
        }),
        #[cfg(windows)]
        "chgrp" => Some(|args, _, output, errors| {
            windows_permissions::ownership("chgrp", args, output, errors)
        }),
        #[cfg(windows)]
        "chattr" => Some(|args, _, output, errors| {
            windows_attributes::flags("chattr", args, output, errors)
        }),
        #[cfg(windows)]
        "lsattr" => Some(|args, _, output, errors| {
            windows_attributes::flags("lsattr", args, output, errors)
        }),
        #[cfg(windows)]
        "getfacl" => {
            Some(|args, _, output, errors| windows_acl::run("getfacl", args, output, errors))
        }
        #[cfg(windows)]
        "setfacl" => {
            Some(|args, _, output, errors| windows_acl::run("setfacl", args, output, errors))
        }
        #[cfg(windows)]
        "getfattr" => Some(|args, _, output, errors| {
            windows_attributes::xattr("getfattr", args, output, errors)
        }),
        #[cfg(windows)]
        "setfattr" => Some(|args, _, output, errors| {
            windows_attributes::xattr("setfattr", args, output, errors)
        }),
        #[cfg(windows)]
        "shred" => Some(|args, _, output, errors| windows_sync::shred(args, output, errors)),
        #[cfg(windows)]
        "sync" => Some(|args, _, output, errors| windows_sync::sync(args, output, errors)),
        "rev" => Some(rev::rev),
        "head" => Some(files::head),
        "tail" => Some(files::tail),
        "sed" => Some(sed::sed),
        "awk" => Some(awk::awk),
        "cut" => Some(text::cut),
        "sort" => Some(text::sort),
        "uniq" => Some(text::uniq),
        "wc" => Some(text::wc),
        "tr" => Some(text::tr),
        "tee" => Some(text::tee),
        "find" => Some(search::find),
        "xargs" => Some(search::xargs),
        "cd" => Some(shell_builtins::cd),
        "pwd" => Some(shell_builtins::pwd),
        "echo" => Some(shell_builtins::echo),
        ":" | "true" => Some(shell_builtins::no_op),
        "false" => Some(shell_builtins::false_command),
        "export" => Some(shell_builtins::export),
        "test" => Some(shell_builtins::test),
        "[" => Some(shell_builtins::bracket),
        "printf" => Some(printf::printf),
        "bc" => Some(bc::bc),
        "jq" => Some(jq::jq),
        "watch" => Some(watch::watch),
        #[cfg(windows)]
        "nohup" => Some(nohup::nohup),
        #[cfg(windows)]
        "top" => Some(top::top),
        #[cfg(windows)]
        "id" => Some(windows_identity::id),
        #[cfg(windows)]
        "pgrep" => Some(process_search::pgrep),
        #[cfg(windows)]
        "pkill" => Some(process_search::pkill),
        #[cfg(windows)]
        "ssh" => Some(windows_openssh::ssh),
        #[cfg(windows)]
        "scp" => Some(windows_openssh::scp),
        #[cfg(windows)]
        "ps" => Some(ps::ps),
        "printenv" => Some(|args, _, output, _| shell_builtins::printenv(args, output)),
        "ls" => Some(file_management::ls),
        "ll" => Some(ll),
        "touch" => Some(file_management::touch),
        "mkdir" => Some(file_management::mkdir),
        "rmdir" => Some(file_management::rmdir),
        "cp" => Some(file_management::cp),
        "mv" => Some(file_management::mv),
        "rm" => Some(file_management::rm),
        "du" => Some(storage::du),
        "df" => Some(storage::df),
        "diff" => Some(diff::diff),
        "sdiff" => Some(diff::sdiff),
        "diff3" => Some(diff::diff3),
        "patch" => Some(diff::patch),
        "sum" => Some(checksum::sum),
        _ => None,
    }
}

fn ll(
    arguments: &[OsString],
    input: &mut dyn Read,
    output: &mut dyn Write,
    errors: &mut dyn Write,
) -> i32 {
    let arguments = std::iter::once("-l".into())
        .chain(arguments.iter().cloned())
        .collect::<Vec<_>>();
    file_management::ls(&arguments, input, output, errors)
}
