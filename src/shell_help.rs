use std::io::{self, Write};

pub fn write(name: &str, output: &mut dyn Write) -> io::Result<bool> {
    let Some((usage, description, example)) = details(name) else {
        return Ok(false);
    };
    writeln!(
        output,
        "{name} - {description}\n\nUsage: {usage}\n\nExample: {example}"
    )?;
    Ok(true)
}

pub fn contains(name: &str) -> bool {
    details(name).is_some()
}

fn details(name: &str) -> Option<(&'static str, &'static str, &'static str)> {
    Some(match name {
        ":" => (": [argument ...]", "Do nothing and return success", ":"),
        "true" => ("true", "Return a successful status", "true && echo ready"),
        "false" => ("false", "Return a failure status", "false || echo failed"),
        "alias" => (
            "alias [-p] [name[=value] ...]",
            "Define or display command aliases",
            "alias ll='ls -l'",
        ),
        "unalias" => (
            "unalias [-a] [name ...]",
            "Remove aliases by name or remove all with -a",
            "unalias ll",
        ),
        "cd" => (
            "cd [-L|-P] [directory]",
            "Change the current directory; use - for the previous directory",
            "cd /tmp",
        ),
        "pwd" => ("pwd", "Print the current directory", "pwd"),
        "echo" => (
            "echo [-n] [-e|-E] [text ...]",
            "Print text; -n omits the final newline and -e enables escapes",
            "echo hello",
        ),
        "printf" => (
            "printf [-v variable] format [argument ...]",
            "Format arguments; -v stores the result in a variable",
            "printf '%s\\n' hello",
        ),
        "read" => (
            "read [-r] [-a array] [-d delimiter] [-n count|-N count] [-p prompt] [-t seconds] [-u fd] [name ...]",
            "Read input into variables; -r preserves backslashes",
            "read -r -p 'Name: ' name",
        ),
        "mapfile" | "readarray" => (
            "mapfile [-d delimiter] [-n count] [-O origin] [-s count] [-t] [-u fd] [array]",
            "Read records into an indexed array; -t removes the delimiter",
            "mapfile -t lines < input.txt",
        ),
        "declare" | "typeset" | "local" => (
            "declare [-aAfFgilnprtux] [name[=value] ...]",
            "Declare variables or inspect attributes; local creates function scope",
            "declare -a items=(one two)",
        ),
        "export" => (
            "export [-fn] [name[=value] ...] or export -p",
            "Mark variables for inheritance by child processes",
            "export NAME=value",
        ),
        "readonly" => (
            "readonly [-aAf] [name[=value] ...] or readonly -p",
            "Mark variables or functions read only",
            "readonly LIMIT=10",
        ),
        "unset" => (
            "unset [-fnv] [name ...]",
            "Remove variables or functions; -f selects functions",
            "unset value",
        ),
        "set" => (
            "set [-aefuxE] [-o option] [-- [argument ...]]",
            "Change shell options or replace positional arguments after --",
            "set -o pipefail",
        ),
        "shopt" => (
            "shopt [-pqsu] [-o] [option ...]",
            "Inspect, enable or disable shell options",
            "shopt -s lastpipe",
        ),
        "shift" => (
            "shift [count]",
            "Remove positional arguments from the front",
            "shift 1",
        ),
        "let" => (
            "let expression [expression ...]",
            "Evaluate integer arithmetic; return success for a nonzero result",
            "let 'count += 1'",
        ),
        "getopts" => (
            "getopts optstring name [argument ...]",
            "Parse the next option into a variable; OPTARG holds its value",
            "getopts 'ab:' option \"$@\"",
        ),
        "hash" => (
            "hash [-r] [-p path] [-d] [name ...]",
            "Inspect or update the remembered command paths",
            "hash -r",
        ),
        "type" => (
            "type [-afptP] name [name ...]",
            "Describe how each command name is resolved; -t prints its kind",
            "type -t printf",
        ),
        "command" => (
            "command [-p] [-v|-V] name [argument ...]",
            "Run a command or describe its resolution with -v or -V",
            "command -v grep",
        ),
        "builtin" => (
            "builtin [name [argument ...]]",
            "Invoke a shell builtin by name",
            "builtin printf '%s\\n' hello",
        ),
        "exec" => (
            "exec [-cl] [-a name] [command [argument ...]]",
            "Apply redirections permanently or execute a command and exit",
            "exec >output.txt",
        ),
        "eval" => (
            "eval [argument ...]",
            "Join arguments and execute them as shell code",
            "eval 'echo hello'",
        ),
        "." | "source" => (
            "source filename [argument ...]",
            "Execute a script in the current shell",
            "source settings.sh",
        ),
        "return" => (
            "return [status]",
            "Return from a function or sourced script",
            "return 0",
        ),
        "exit" => (
            "exit [status]",
            "Exit the shell with the given status",
            "exit 0",
        ),
        "break" => (
            "break [count]",
            "Leave one or more enclosing loops",
            "break 1",
        ),
        "continue" => (
            "continue [count]",
            "Start the next iteration of an enclosing loop",
            "continue",
        ),
        "trap" => (
            "trap [-lp] [action] [signal ...]",
            "Register or inspect signal handlers; EXIT runs on shell exit",
            "trap 'echo finished' EXIT",
        ),
        "kill" => (
            "kill [-s signal|-n number|-signal] pid|jobspec ... or kill -l",
            "Send a signal to a process or job; -l lists signals",
            "kill -0 \"$pid\"",
        ),
        "jobs" => (
            "jobs",
            "List background jobs and their current status",
            "jobs",
        ),
        "wait" => (
            "wait [pid ...]",
            "Wait for background processes and return their status",
            "wait \"$!\"",
        ),
        "history" => (
            "history [-c] [-d offset] [n] or history [-anrw] [file]",
            "List, remove or save command history",
            "history 10",
        ),
        "test" | "[" => (
            "test expression or [ expression ]",
            "Evaluate a string, file or integer condition using the exit status",
            "test -f file.txt",
        ),
        _ => return None,
    })
}
