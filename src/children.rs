#[cfg(windows)]
mod windows;

#[cfg(windows)]
pub use windows::{
    Group, Process, attach_interrupt, clear_interrupt, has_console, interrupted, process_exists,
    spawn_console, take_inherited_descriptors, terminate_process, wait_console_input,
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

    pub fn attach_interrupt() -> io::Result<()> {
        Ok(())
    }

    pub fn has_console() -> bool {
        false
    }

    pub fn interrupted() -> bool {
        false
    }

    pub fn clear_interrupt() {}
}

#[cfg(not(windows))]
pub use portable::{
    Group, Process, attach_interrupt, clear_interrupt, has_console, interrupted, process_exists,
    terminate_process,
};

pub struct BackgroundJob {
    pub id: usize,
    pub pid: u32,
    pub command: String,
    pub process: Process,
    pub status: Option<i32>,
    pub notified: bool,
}
