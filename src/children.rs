#[cfg(windows)]
mod signals;
#[cfg(windows)]
mod suspension;
#[cfg(windows)]
mod windows;

#[cfg(windows)]
#[cfg_attr(test, allow(unused_imports))]
pub use signals::{
    CoprocessMarker, child_completion_pending, is_coprocess, mark_coprocess,
    notify_child_completion, send_signal, set_async_job_notifications, subscribe_signal,
    take_child_completion_wake, take_pending_signals, unsubscribe_signal,
};
#[cfg(windows)]
pub use suspension::Suspension;

#[cfg(windows)]
pub(crate) use suspension::set_process_suspended;

#[cfg(windows)]
pub(crate) use windows::decode_console_unit;

#[cfg(not(windows))]
pub(crate) fn set_process_suspended(_pid: u32, _suspended: bool) -> std::io::Result<()> {
    Err(std::io::ErrorKind::Unsupported.into())
}

#[cfg(windows)]
pub use windows::{
    CpuTimes, ForegroundInput, Group, Process, ProcessSubstitutionCancellation,
    ProcessSubstitutionPipe, attach_interrupt, clear_interrupt, console_signal,
    create_foreground_input, current_process_times, has_console, ignore_console_interrupts,
    interrupted, parent_process_id, process_exists, spawn_console, standard_input,
    take_inherited_descriptors, terminate_process, wait_console_input,
};

#[cfg(not(windows))]
mod portable {
    use std::ffi::OsString;
    use std::fs::File;
    use std::io;
    use std::path::Path;
    use std::process::{Child, Command, Stdio};

    pub struct Group;
    pub struct Process(Child);
    pub struct CoprocessMarker;
    #[derive(Clone, Copy, Default)]
    pub struct CpuTimes {
        pub user: u64,
        pub system: u64,
    }

    pub struct ProcessSubstitutionPipe;
    pub struct ForegroundInput;

    impl ProcessSubstitutionPipe {
        pub fn new(_server_writes: bool) -> io::Result<Self> {
            Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "named process substitution pipes are only available on Windows",
            ))
        }

        pub fn path(&self) -> &std::ffi::OsStr {
            unreachable!()
        }

        pub fn server_clone(&self) -> io::Result<File> {
            unreachable!()
        }

        pub fn connection_state(&self) -> std::sync::Arc<std::sync::atomic::AtomicBool> {
            unreachable!()
        }

        pub fn connect(self) -> io::Result<()> {
            unreachable!()
        }
    }

    pub fn mark_coprocess(_pid: u32) -> io::Result<CoprocessMarker> {
        Ok(CoprocessMarker)
    }

    pub fn create_foreground_input() -> io::Result<Option<ForegroundInput>> {
        Ok(None)
    }

    pub fn is_coprocess(_pid: u32) -> bool {
        false
    }

    impl Group {
        pub fn new() -> io::Result<Self> {
            Ok(Self)
        }

        pub fn spawn(
            &self,
            executable: &Path,
            arguments: &[OsString],
            streams: [Option<&File>; 3],
        ) -> io::Result<Process> {
            let [input, output, errors] = streams;
            Command::new(executable)
                .args(arguments)
                .stdin(child_stdio(input)?)
                .stdout(child_stdio(output)?)
                .stderr(child_stdio(errors)?)
                .spawn()
                .map(Process)
        }

        pub fn spawn_shell(
            &self,
            executable: &Path,
            arguments: &[OsString],
            streams: [Option<&File>; 3],
            _descriptors: &[(u32, &File)],
        ) -> io::Result<Process> {
            self.spawn(executable, arguments, streams)
        }

        pub fn interrupt(&self) -> io::Result<()> {
            Ok(())
        }

        pub fn allow_remaining_processes(&self) -> io::Result<()> {
            Ok(())
        }

        pub fn cpu_times(&self) -> io::Result<CpuTimes> {
            Ok(CpuTimes::default())
        }
    }

    pub fn current_process_times() -> io::Result<CpuTimes> {
        Ok(CpuTimes::default())
    }

    fn child_stdio(file: Option<&File>) -> io::Result<Stdio> {
        file.map(|file| file.try_clone().map(Stdio::from))
            .unwrap_or_else(|| Ok(Stdio::inherit()))
    }

    impl Process {
        pub fn wait(&mut self) -> io::Result<Option<i32>> {
            self.0.wait().map(|status| Some(status.code().unwrap_or(1)))
        }

        pub fn try_wait(&mut self) -> io::Result<Option<i32>> {
            self.0
                .try_wait()
                .map(|status| status.map(|status| status.code().unwrap_or(1)))
        }

        pub fn id(&self) -> u32 {
            self.0.id()
        }

        pub fn terminate(&mut self, _exit_code: u32) -> io::Result<()> {
            self.0.kill()
        }
    }

    pub fn terminate_process(_pid: u32, _exit_code: u32) -> io::Result<()> {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "terminate_process is only available on Windows",
        ))
    }

    pub fn process_exists(_pid: u32) -> bool {
        false
    }

    pub fn parent_process_id(_pid: u32) -> Option<u32> {
        None
    }

    pub fn attach_interrupt() -> io::Result<()> {
        Ok(())
    }

    pub fn standard_input() -> io::Result<File> {
        File::open("/dev/stdin")
    }

    pub fn has_console() -> bool {
        false
    }

    pub fn interrupted() -> bool {
        false
    }

    pub fn clear_interrupt() {}

    pub fn console_signal() -> i32 {
        2
    }

    pub fn ignore_console_interrupts() {}

    pub fn subscribe_signal(_signal: i32) -> io::Result<()> {
        Ok(())
    }

    pub fn send_signal(_pid: u32, _signal: i32) -> io::Result<bool> {
        Ok(false)
    }

    pub fn take_pending_signals() -> Vec<i32> {
        Vec::new()
    }

    pub fn notify_child_completion() {}

    pub fn set_async_job_notifications(_enabled: bool) {}

    pub fn child_completion_pending() -> bool {
        false
    }

    pub fn take_child_completion_wake() -> bool {
        false
    }

    pub fn unsubscribe_signal(_signal: i32) {}
}

#[cfg(not(windows))]
pub use portable::{
    CoprocessMarker, CpuTimes, ForegroundInput, Group, Process, ProcessSubstitutionPipe,
    attach_interrupt, child_completion_pending, clear_interrupt, console_signal,
    create_foreground_input, current_process_times, has_console, ignore_console_interrupts,
    interrupted, is_coprocess, mark_coprocess, notify_child_completion, parent_process_id,
    process_exists, send_signal, subscribe_signal, take_child_completion_wake,
    take_pending_signals, terminate_process, unsubscribe_signal,
};

const COPROCESS_SIGNAL_EXIT: u32 = 0xE0B4_0000;

pub fn coprocess_signal_exit(signal: i32) -> u32 {
    COPROCESS_SIGNAL_EXIT | signal as u32
}

fn coprocess_exit_signal(status: i32) -> Option<i32> {
    let status = status as u32;
    let signal = (status & 0xffff) as i32;
    (status & 0xffff_0000 == COPROCESS_SIGNAL_EXIT && (1..=31).contains(&signal)).then_some(signal)
}

pub struct BackgroundJob {
    pub id: usize,
    pub pid: u32,
    pub command: String,
    pub process: Process,
    pub group: Group,
    pub job_control: bool,
    pub monitor_generation: u64,
    pub activity: u64,
    pub was_stopped: bool,
    pub status: Option<i32>,
    pub notified: bool,
    pub suspension: Option<Suspension>,
    pub stop_signal: Option<i32>,
    pub hup_ignored: bool,
    pub coprocess_marker: Option<CoprocessMarker>,
    pub termination_signal: Option<i32>,
    pub internal: bool,
    #[cfg(windows)]
    pub foreground_input: Option<ForegroundInput>,
}

impl BackgroundJob {
    pub fn try_wait(&mut self) -> std::io::Result<Option<i32>> {
        let Some(status) = self.process.try_wait()? else {
            return Ok(None);
        };
        if self.coprocess_marker.is_some()
            && let Some(signal) = coprocess_exit_signal(status)
        {
            self.termination_signal = Some(signal);
            return Ok(Some(128 + signal));
        }
        Ok(Some(status))
    }

    pub fn signal(&mut self, signal: i32) -> std::io::Result<()> {
        match signal {
            0 => Ok(()),
            19 => self.stop(signal),
            20..=22 => {
                if send_signal(self.pid, signal)? {
                    Ok(())
                } else {
                    self.stop(signal)
                }
            }
            18 => {
                self.resume()?;
                let _ = send_signal(self.pid, signal)?;
                Ok(())
            }
            17 | 23 | 28 => {
                let _ = send_signal(self.pid, signal)?;
                Ok(())
            }
            32.. => Err(std::io::ErrorKind::Unsupported.into()),
            _ => {
                if signal != 9 && send_signal(self.pid, signal)? {
                    return Ok(());
                }
                self.terminate(128 + signal as u32)?;
                self.termination_signal = Some(signal);
                Ok(())
            }
        }
    }

    #[cfg(windows)]
    pub fn signal_group(&mut self, signal: i32) -> std::io::Result<()> {
        let process_ids = self.group.process_ids()?;
        if process_ids.is_empty() {
            return self.signal(signal);
        }
        match signal {
            0 => Ok(()),
            9 => {
                self.terminate(128 + signal as u32)?;
                self.termination_signal = Some(signal);
                Ok(())
            }
            19 => self.stop(signal),
            20..=22 => {
                let mut stop = false;
                for pid in process_ids {
                    if !send_signal(pid, signal)? {
                        stop = true;
                    }
                }
                if stop { self.stop(signal) } else { Ok(()) }
            }
            18 => {
                self.resume()?;
                for pid in process_ids {
                    let _ = send_signal(pid, signal)?;
                }
                Ok(())
            }
            17 | 23 | 28 => {
                for pid in process_ids {
                    let _ = send_signal(pid, signal)?;
                }
                Ok(())
            }
            32.. => Err(std::io::ErrorKind::Unsupported.into()),
            _ => {
                let mut terminate = Vec::new();
                let mut signaled = Vec::new();
                for pid in process_ids {
                    let result = send_signal(pid, signal)?;
                    if result {
                        signaled.push(pid);
                    } else {
                        terminate.push(pid);
                    }
                }
                let mut protected = Vec::new();
                for pid in terminate.iter().copied() {
                    if self.group.is_ancestor_of_any(pid, &signaled)? {
                        protected.push(pid);
                    }
                }
                if !terminate.is_empty() {
                    std::thread::sleep(std::time::Duration::from_millis(100));
                }
                terminate.reverse();
                for pid in terminate {
                    if protected.contains(&pid) {
                        continue;
                    }
                    let mut error = None;
                    for _ in 0..100 {
                        match terminate_process(pid, 128 + signal as u32) {
                            Ok(()) => {
                                error = None;
                                break;
                            }
                            Err(_current) if !process_exists(pid) => {
                                error = None;
                                break;
                            }
                            Err(current) => {
                                error = Some(current);
                                std::thread::sleep(std::time::Duration::from_millis(10));
                            }
                        }
                    }
                    if let Some(error) = error {
                        if self.group.terminate_member(pid, 128 + signal as u32)? {
                            continue;
                        }
                        if process_exists(pid) {
                            return Err(error);
                        }
                    }
                }
                Ok(())
            }
        }
    }

    #[cfg(not(windows))]
    pub fn signal_group(&mut self, signal: i32) -> std::io::Result<()> {
        self.signal(signal)
    }

    pub fn terminate(&mut self, exit_code: u32) -> std::io::Result<()> {
        #[cfg(windows)]
        let result = self.group.terminate(exit_code);
        #[cfg(not(windows))]
        let result = self.process.terminate(exit_code);
        if result.is_ok() {
            self.suspension = None;
            self.stop_signal = None;
            self.notified = false;
        }
        result
    }

    pub fn stop(&mut self, signal: i32) -> std::io::Result<()> {
        if self.suspension.is_some() {
            return Ok(());
        }
        #[cfg(windows)]
        {
            self.suspension = Some(suspension::suspend(&self.group)?);
            self.stop_signal = Some(signal);
            self.was_stopped = true;
            self.notified = false;
            Ok(())
        }
        #[cfg(not(windows))]
        {
            let _ = signal;
            Err(std::io::ErrorKind::Unsupported.into())
        }
    }

    pub fn resume(&mut self) -> std::io::Result<()> {
        if let Some(suspension) = &mut self.suspension {
            suspension.resume()?;
        }
        self.suspension = None;
        self.stop_signal = None;
        self.notified = false;
        Ok(())
    }
}

#[cfg(not(windows))]
pub struct Suspension;

#[cfg(not(windows))]
impl Suspension {
    pub fn resume(&mut self) -> std::io::Result<()> {
        Err(std::io::ErrorKind::Unsupported.into())
    }
}
