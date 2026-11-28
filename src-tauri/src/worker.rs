// Shared launcher for the bundled Python worker. Keeping it here avoids a
// circular dependency between the ASR, translation and smart-turn modules.
use std::io;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::os::windows::process::{ChildExt, CommandExt};
use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::time::{Duration, Instant};
use windows::Win32::Foundation::HANDLE;
use windows::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
    SetInformationJobObject,
};
use windows::Win32::System::Threading::{CREATE_NO_WINDOW, CREATE_SUSPENDED, ResumeThread};
use windows::core::PCWSTR;

pub fn command(path: &Path) -> Command {
    let mut command = Command::new(path);
    command.creation_flags(CREATE_NO_WINDOW.0); // Keep the worker console hidden.
    command
}

pub struct IsolatedProcess {
    pub child: Child,
    job: Option<OwnedHandle>,
    scratch: tempfile::TempDir,
}

impl IsolatedProcess {
    pub fn spawn(command: &mut Command) -> io::Result<Self> {
        // Both PyInstaller and Python put their temporary runtime files below this directory.
        let scratch = tempfile::Builder::new()
            .prefix("autotranslate-worker-")
            .tempdir()?;
        let job = unsafe {
            let handle = CreateJobObjectW(None, PCWSTR::null()).map_err(io::Error::other)?;
            let job = OwnedHandle::from_raw_handle(handle.0);
            let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
            limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            SetInformationJobObject(
                handle,
                JobObjectExtendedLimitInformation,
                (&raw const limits).cast(),
                size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            )
            .map_err(io::Error::other)?;
            job
        };
        let mut child = command
            .creation_flags((CREATE_NO_WINDOW | CREATE_SUSPENDED).0)
            .env("TEMP", scratch.path())
            .env("TMP", scratch.path())
            .env("TMPDIR", scratch.path())
            .spawn()?;
        // Suspend the launcher until it is in the job so no PyInstaller child can escape it.
        let started = unsafe {
            AssignProcessToJobObject(HANDLE(job.as_raw_handle()), HANDLE(child.as_raw_handle()))
                .map_err(io::Error::other)
                .and_then(|()| {
                    (ResumeThread(HANDLE(child.main_thread_handle().as_raw_handle())) != u32::MAX)
                        .then_some(())
                        .ok_or_else(io::Error::last_os_error)
                })
        };
        if let Err(error) = started {
            let _ = child.kill();
            let _ = child.wait();
            return Err(error);
        }
        Ok(Self {
            child,
            job: Some(job),
            scratch,
        })
    }
}

impl Drop for IsolatedProcess {
    fn drop(&mut self) {
        // EOF lets the launcher and Python remove their private runtime files normally.
        drop(self.child.stdin.take());
        let grace = Instant::now() + Duration::from_millis(500);
        while Instant::now() < grace && matches!(self.child.try_wait(), Ok(None)) {
            std::thread::sleep(Duration::from_millis(25));
        }
        // Closing the job also terminates descendants whose launcher exited unexpectedly.
        drop(self.job.take());
        let cleanup = Instant::now() + Duration::from_millis(250);
        loop {
            match std::fs::remove_dir_all(self.scratch.path()) {
                Ok(()) => break,
                Err(error) if error.kind() == io::ErrorKind::NotFound => break,
                Err(_) if Instant::now() < cleanup => std::thread::sleep(Duration::from_millis(25)),
                Err(_) => break,
            }
        }
    }
}

pub fn path() -> Result<PathBuf, &'static str> {
    #[cfg(debug_assertions)]
    {
        let path = std::env::var_os("AUTO_TRANSLATE_ARGOS")
            .map(PathBuf::from)
            .unwrap_or_else(|| {
                PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                    .join("binaries/argos-worker-x86_64-pc-windows-msvc.exe")
            });
        if path.is_file() {
            return Ok(path);
        }
    }
    let path = std::env::current_exe()
        .map_err(|_| "translator_unavailable")?
        .with_file_name("argos-worker.exe");
    path.is_file()
        .then_some(path)
        .ok_or("translator_unavailable")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader};
    use std::process::Stdio;
    use windows::Win32::Foundation::WAIT_OBJECT_0;
    use windows::Win32::System::Threading::{
        OpenProcess, PROCESS_SYNCHRONIZE, WaitForSingleObject,
    };

    #[test]
    fn forced_shutdown_reaps_the_process_tree_and_its_scratch_files() {
        let powershell = Path::new(&std::env::var_os("SystemRoot").unwrap())
            .join("System32/WindowsPowerShell/v1.0/powershell.exe");
        let mut process = IsolatedProcess::spawn(
            command(&powershell)
                .args(["-NoProfile", "-NonInteractive", "-Command"])
                .arg(concat!(
                    "$child = Start-Process -FilePath (Join-Path $PSHOME 'powershell.exe') ",
                    "-ArgumentList '-NoProfile -NonInteractive -Command Start-Sleep -Seconds 30' ",
                    "-WindowStyle Hidden -PassThru; ",
                    "Set-Content -LiteralPath (Join-Path $env:TEMP 'fixture') -Value 'ready'; ",
                    "[Console]::WriteLine($child.Id); Start-Sleep -Seconds 30"
                ))
                .stdin(Stdio::piped())
                .stdout(Stdio::piped()),
        )
        .unwrap();
        let mut pid = String::new();
        BufReader::new(process.child.stdout.take().unwrap())
            .read_line(&mut pid)
            .unwrap();
        let child = unsafe {
            let handle = OpenProcess(PROCESS_SYNCHRONIZE, false, pid.trim().parse().unwrap())
                .expect("descendant is still running");
            OwnedHandle::from_raw_handle(handle.0)
        };
        let scratch = process.scratch.path().to_path_buf();
        assert!(scratch.join("fixture").is_file());

        drop(process);

        assert_eq!(
            unsafe { WaitForSingleObject(HANDLE(child.as_raw_handle()), 1_000) },
            WAIT_OBJECT_0,
        );
        assert!(!scratch.exists());
    }
}
