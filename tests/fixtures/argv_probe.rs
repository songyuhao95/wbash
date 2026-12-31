use std::env;
use std::io::{self, Write};
use std::os::windows::ffi::OsStrExt;
use std::process::Command;
use std::time::Duration;

fn main() {
    let arguments: Vec<_> = env::args_os().skip(1).collect();
    match arguments.first().and_then(|argument| argument.to_str()) {
        Some("--produce") => {
            let mut output = io::stdout().lock();
            let mut chunk = [0xfe; 8192];
            chunk[..6].copy_from_slice(b"first\n");
            eprintln!("probe: diagnostic");
            for _ in 0..1024 {
                if output.write_all(&chunk).is_err() {
                    break;
                }
            }
            return;
        }
        Some("--copy") => {
            let _ = io::copy(&mut io::stdin().lock(), &mut io::stdout().lock());
            return;
        }
        Some("--spawn-sleeper") => {
            Command::new(env::current_exe().unwrap())
                .arg("--sleep")
                .status()
                .unwrap();
            return;
        }
        Some("--sleep") => {
            println!("{}", std::process::id());
            std::thread::sleep(Duration::from_secs(120));
            return;
        }
        _ => {}
    }
    let mut output = io::stdout().lock();
    let _ = writeln!(output, "cwd:{}", env::current_dir().unwrap().display());
    let _ = writeln!(
        output,
        "probe:{}",
        env::var("WBASH_PROBE_ENV").unwrap_or_default()
    );
    for argument in &arguments {
        let encoded: Vec<_> = argument.encode_wide().collect();
        let _ = write!(output, "arg:");
        for unit in encoded {
            let _ = write!(output, "{unit:04x}");
        }
        let _ = writeln!(output);
    }
    if let Some(exit_code) = arguments
        .iter()
        .find_map(|argument| argument.to_str()?.strip_prefix("--exit=")?.parse().ok())
    {
        std::process::exit(exit_code);
    }
}
