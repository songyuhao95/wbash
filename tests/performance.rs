#![cfg(windows)]

#[path = "../src/children/windows.rs"]
#[allow(dead_code)]
mod windows;

use std::collections::BTreeSet;
use std::ffi::OsString;
use std::fs::{self, File};
use std::io::{BufWriter, Write};
use std::mem::size_of_val;
use std::os::windows::io::AsRawHandle;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use windows::Group;
use windows_sys::Win32::System::JobObjects::{
    JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
    QueryInformationJobObject,
};

const WBASH: &str = env!("CARGO_BIN_EXE_wbash-test-driver");
const WARMUP: usize = 3;
const SAMPLES: usize = 30;

struct Benchmark {
    name: &'static str,
    wbash: &'static str,
    powershell: &'static str,
    expected: &'static str,
}

const TASKS: [Benchmark; 3] = [
    Benchmark {
        name: "first line",
        wbash: r#"head -n 1 "sample.txt""#,
        powershell: "Get-Content -LiteralPath 'sample.txt' -TotalCount 1",
        expected: "first line",
    },
    Benchmark {
        name: "directory scan",
        wbash: r#"find "tree" -type f -name '*.rs' -print | wc -l"#,
        powershell: "(Get-ChildItem -LiteralPath 'tree' -File -Force -Recurse -Filter '*.rs' | Measure-Object).Count",
        expected: "10000",
    },
    Benchmark {
        name: "log filter",
        wbash: r#"cat "records.txt" | grep -E '^ERROR ' | wc -l"#,
        powershell: "(Select-String -LiteralPath 'records.txt' -Pattern '^ERROR ' -CaseSensitive | Measure-Object).Count",
        expected: "65536",
    },
];

struct Fixture(PathBuf);

impl Fixture {
    fn create(stamp: u128) -> Self {
        let path = std::env::temp_dir().join(format!("wbash-performance-{stamp}"));
        fs::create_dir(&path).unwrap();
        fs::write(path.join("sample.txt"), b"first line\nsecond line\n").unwrap();
        fs::create_dir(path.join("tree")).unwrap();
        for directory in 0..100 {
            let folder = path.join(format!("tree/dir-{directory:03}"));
            fs::create_dir(&folder).unwrap();
            for entry in 0..100 {
                fs::write(folder.join(format!("file-{entry:03}.rs")), b"").unwrap();
                fs::write(folder.join(format!("file-{entry:03}.txt")), b"").unwrap();
            }
        }
        let mut records = [[b' '; 128]; 8];
        for (index, record) in records.iter_mut().enumerate() {
            record[..6].copy_from_slice(if index == 0 { b"ERROR " } else { b"INFO  " });
            record[127] = b'\n';
        }
        let block = records.concat().repeat(64);
        let mut output = BufWriter::new(File::create(path.join("records.txt")).unwrap());
        for _ in 0..1024 {
            output.write_all(&block).unwrap();
        }
        output.flush().unwrap();
        assert_eq!(
            fs::metadata(path.join("records.txt")).unwrap().len(),
            64 << 20
        );
        Self(path)
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

struct Sample {
    ms: f64,
    peak: usize,
    stdout: String,
}

fn measure(executable: &Path, arguments: &[OsString], expected: &str) -> Sample {
    let group = Group::new().unwrap();
    let stdout = File::create("stdout.bin").unwrap();
    let stderr = File::create("stderr.bin").unwrap();
    let stdin = File::open("NUL").unwrap();
    let start = Instant::now();
    let status = group
        .spawn(
            executable,
            arguments,
            [Some(&stdin), Some(&stdout), Some(&stderr)],
        )
        .unwrap()
        .wait()
        .unwrap();
    group.wait_for_empty().unwrap();
    let ms = start.elapsed().as_secs_f64() * 1000.0;
    let mut info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
    let succeeded = unsafe {
        QueryInformationJobObject(
            group.as_raw_handle(),
            JobObjectExtendedLimitInformation,
            (&mut info as *mut JOBOBJECT_EXTENDED_LIMIT_INFORMATION).cast(),
            size_of_val(&info) as u32,
            std::ptr::null_mut(),
        )
    };
    assert_ne!(succeeded, 0, "{}", std::io::Error::last_os_error());
    assert_ne!(info.PeakJobMemoryUsed, 0);
    drop((stdout, stderr));
    let stdout = fs::read_to_string("stdout.bin").unwrap();
    let stderr = fs::read_to_string("stderr.bin").unwrap();
    assert_eq!(status, Some(0), "{}: {stderr}", executable.display());
    assert!(stderr.is_empty(), "{}: {stderr}", executable.display());
    assert_eq!(stdout.trim(), expected, "{}", executable.display());
    Sample {
        ms,
        peak: info.PeakJobMemoryUsed,
        stdout,
    }
}

fn powershell_arguments(source: &str) -> Vec<OsString> {
    [
        "-NoLogo",
        "-NoProfile",
        "-NonInteractive",
        "-Command",
        source,
    ]
    .into_iter()
    .map(OsString::from)
    .collect()
}

fn check_paths(powershell: &Path) {
    let wbash = Command::new(WBASH)
        .args(["-c", r#"find "tree" -type f -name '*.rs' -print"#])
        .output()
        .unwrap();
    let powershell = Command::new(powershell)
        .args(powershell_arguments(
            r#"Get-ChildItem -LiteralPath 'tree' -File -Force -Recurse -Filter '*.rs' | ForEach-Object { [IO.Path]::GetRelativePath($PWD.Path, $_.FullName) }"#,
        ))
        .output()
        .unwrap();
    let expected: BTreeSet<_> = (0..100)
        .flat_map(|directory| {
            (0..100).map(move |entry| format!("tree/dir-{directory:03}/file-{entry:03}.rs"))
        })
        .collect();
    for output in [wbash, powershell] {
        assert!(output.status.success(), "{output:?}");
        assert!(output.stderr.is_empty(), "{output:?}");
        let actual: Vec<_> = String::from_utf8(output.stdout)
            .unwrap()
            .lines()
            .map(|line| line.replace('\\', "/"))
            .collect();
        assert_eq!(actual.len(), expected.len());
        assert_eq!(actual.into_iter().collect::<BTreeSet<_>>(), expected);
    }
}

fn stats(samples: &[Sample]) -> (f64, f64, f64, usize) {
    let mut times: Vec<_> = samples.iter().map(|sample| sample.ms).collect();
    times.sort_by(f64::total_cmp);
    let count = times.len();
    let median = (times[(count - 1) / 2] + times[count / 2]) / 2.0;
    let p95 = times[(count * 95).div_ceil(100) - 1];
    let peak = samples.iter().map(|sample| sample.peak).max().unwrap();
    (median, p95, p95 - median, peak)
}

#[test]
#[ignore = "manual release benchmark with 180 process launches plus warmup"]
fn windows_powershell_baseline() {
    let build = Path::new(WBASH);
    assert_eq!(build.parent().unwrap().file_name().unwrap(), "release");
    let powershell = std::env::split_paths(&std::env::var_os("PATH").unwrap())
        .map(|directory| directory.join("pwsh.exe"))
        .find(|candidate| candidate.is_file())
        .expect("PowerShell 7.6.9 must be on PATH");
    let version = Command::new(&powershell)
        .args(powershell_arguments("$PSVersionTable.PSVersion.ToString()"))
        .output()
        .unwrap();
    assert!(version.status.success());
    assert_eq!(String::from_utf8(version.stdout).unwrap().trim(), "7.6.9");
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let results = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("target")
        .join(format!("performance-{stamp}"));
    fs::create_dir_all(&results).unwrap();
    let fixture = Fixture::create(stamp);
    let cwd = std::env::current_dir().unwrap();
    std::env::set_current_dir(&fixture.0).unwrap();
    check_paths(&powershell);

    let mut raw = File::create(results.join("samples.csv")).unwrap();
    writeln!(
        raw,
        "task,tool,iteration,elapsed_ms,peak_job_memory_bytes,exit_code,stdout_escaped,stderr"
    )
    .unwrap();
    let mut table = String::from(
        "Task | wbash median ms | wbash P95 ms | pwsh median ms | pwsh P95 ms | pwsh P95 minus median ms | wbash max peak bytes | pwsh max peak bytes | result\n",
    );
    table.push_str("--- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---\n");
    let mut passed = true;
    for task in TASKS {
        let wbash_args = ["-c".into(), task.wbash.into()];
        let powershell_args = powershell_arguments(task.powershell);
        let runs = [
            ("wbash", build, wbash_args.as_slice()),
            (
                "powershell",
                powershell.as_path(),
                powershell_args.as_slice(),
            ),
        ];
        let mut samples = [Vec::new(), Vec::new()];
        for iteration in 0..(WARMUP + SAMPLES) {
            for index in [iteration % 2, 1 - iteration % 2] {
                let (name, executable, args) = runs[index];
                let sample = measure(executable, args, task.expected);
                if iteration >= WARMUP {
                    writeln!(
                        raw,
                        "{},{},{},{:.3},{},0,{},",
                        task.name,
                        name,
                        iteration - WARMUP + 1,
                        sample.ms,
                        sample.peak,
                        sample.stdout.escape_default()
                    )
                    .unwrap();
                    samples[index].push(sample);
                }
            }
        }
        let (wb_median, wb_p95, _, wb_peak) = stats(&samples[0]);
        let (ps_median, ps_p95, ps_range, ps_peak) = stats(&samples[1]);
        let passed_task =
            ps_median - wb_median > ps_range && wb_p95 <= ps_p95 && wb_peak <= ps_peak;
        passed &= passed_task;
        table.push_str(&format!(
            "{} | {:.3} | {:.3} | {:.3} | {:.3} | {:.3} | {} | {} | {}\n",
            task.name,
            wb_median,
            wb_p95,
            ps_median,
            ps_p95,
            ps_range,
            wb_peak,
            ps_peak,
            if passed_task { "pass" } else { "fail" }
        ));
        println!("{} complete", task.name);
    }
    let os = Command::new("cmd.exe")
        .args(["/c", "ver"])
        .output()
        .unwrap();
    let rust = Command::new("rustc").arg("--version").output().unwrap();
    let metadata = format!(
        "{}\n{}\nPowerShell 7.6.9 ({})\nwbash release ({})\nFixture v1 ({}), 3 warmups and 30 measured samples per tool/task.\nCorrectness passed for every invocation and the complete 10,000-path set.\n\n{table}",
        String::from_utf8_lossy(&os.stdout).trim(),
        String::from_utf8_lossy(&rust.stdout).trim(),
        powershell.display(),
        build.display(),
        fixture.0.display()
    );
    fs::write(results.join("summary.md"), metadata).unwrap();
    std::env::set_current_dir(cwd).unwrap();
    assert!(
        passed,
        "performance threshold failed: {}",
        results.display()
    );
    println!("Results at {}", results.display());
}
