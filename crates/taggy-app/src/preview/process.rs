use std::ffi::OsStr;
use std::io::Read;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

pub(super) const MAX_SUBPROCESS_OUTPUT_BYTES: u64 = 1024 * 1024;
pub(super) const SUBPROCESS_TIMEOUT: Duration = Duration::from_secs(10);
#[cfg(target_os = "windows")]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// Media helpers are console programs; suppress their console windows when
/// launched from this GUI-subsystem app on Windows.
pub(super) fn hidden_command(program: impl AsRef<OsStr>) -> Command {
    let mut command = Command::new(program);
    command.stdin(Stdio::null());
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;

        command.creation_flags(CREATE_NO_WINDOW);
    }
    command
}

#[cfg(windows)]
struct ProcessJob {
    handle: windows_sys::Win32::Foundation::HANDLE,
}

#[cfg(windows)]
impl ProcessJob {
    fn create_kill_on_close() -> Option<Self> {
        use windows_sys::Win32::Foundation::CloseHandle;
        use windows_sys::Win32::System::JobObjects::{
            CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
            JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
            SetInformationJobObject,
        };

        // SAFETY: Passing null pointers creates an anonymous job object with default security.
        let handle = unsafe { CreateJobObjectW(std::ptr::null(), std::ptr::null()) };
        if handle.is_null() {
            return None;
        }
        let mut info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        // SAFETY: `handle` is valid and `info` matches `JobObjectExtendedLimitInformation`.
        let ok = unsafe {
            SetInformationJobObject(
                handle,
                JobObjectExtendedLimitInformation,
                (&raw const info).cast(),
                std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            )
        };
        if ok == 0 {
            // SAFETY: `handle` is a valid Win32 handle owned by this function.
            unsafe {
                CloseHandle(handle);
            }
            return None;
        }
        Some(Self { handle })
    }

    fn assign_child(&self, child: &std::process::Child) {
        use std::os::windows::io::AsRawHandle;
        use windows_sys::Win32::Foundation::HANDLE;
        use windows_sys::Win32::System::JobObjects::AssignProcessToJobObject;

        let proc_handle = child.as_raw_handle() as HANDLE;
        // SAFETY: Both `self.handle` and `proc_handle` are valid kernel handles.
        let _ = unsafe { AssignProcessToJobObject(self.handle, proc_handle) };
    }
}

#[cfg(windows)]
impl Drop for ProcessJob {
    fn drop(&mut self) {
        // SAFETY: `self.handle` is owned by `ProcessJob` and closed once on drop.
        unsafe {
            windows_sys::Win32::Foundation::CloseHandle(self.handle);
        }
    }
}

fn spawn_capped_pipe_reader<R: Read + Send + 'static>(
    mut pipe: R,
) -> std::thread::JoinHandle<Vec<u8>> {
    std::thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = (&mut pipe)
            .take(MAX_SUBPROCESS_OUTPUT_BYTES)
            .read_to_end(&mut buf);
        // Drain any remaining bytes into a sink so noisy tools don't abort with broken pipe
        // while keeping memory bounded to `MAX_SUBPROCESS_OUTPUT_BYTES`.
        let _ = std::io::copy(&mut pipe, &mut std::io::sink());
        buf
    })
}

/// Run an external command with a wall-clock timeout, killing the entire subprocess tree
/// and reaping it if it hangs. Captures stdout and stderr up to 1 MiB each while avoiding
/// pipe deadlocks.
pub fn run_command_with_timeout(
    cmd: &mut Command,
    timeout: Duration,
) -> Option<std::process::Output> {
    cmd.stdout(Stdio::piped()).stderr(Stdio::piped());

    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        // SAFETY: `setpgid` is async-signal-safe and isolates the child in its own
        // process group so timeout termination can kill the entire process tree.
        unsafe {
            cmd.pre_exec(|| {
                if libc::setpgid(0, 0) != 0 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
    }

    #[cfg(windows)]
    let job = ProcessJob::create_kill_on_close();

    let mut child = cmd.spawn().ok()?;

    #[cfg(windows)]
    if let Some(ref j) = job {
        j.assign_child(&child);
    }

    let stdout_handle = child.stdout.take().map(spawn_capped_pipe_reader);
    let stderr_handle = child.stderr.take().map(spawn_capped_pipe_reader);

    let terminate_tree = |child: &mut std::process::Child,
                          #[cfg(windows)] job: Option<ProcessJob>| {
        #[cfg(windows)]
        {
            // Dropping the job closes its handle with `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`,
            // terminating the child and every descendant process.
            drop(job);
        }
        #[cfg(unix)]
        {
            let pgid = child.id() as libc::pid_t;
            if pgid > 0 {
                // SAFETY: `pgid` is the child's own process group from `setpgid(0, 0)`.
                unsafe {
                    libc::kill(-pgid, libc::SIGKILL);
                }
            }
        }
        let _ = child.kill();
        let _ = child.wait();
    };

    let deadline = Instant::now() + timeout;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => {
                let now = Instant::now();
                if now >= deadline {
                    terminate_tree(
                        &mut child,
                        #[cfg(windows)]
                        job,
                    );
                    if let Some(h) = stdout_handle {
                        let _ = h.join();
                    }
                    if let Some(h) = stderr_handle {
                        let _ = h.join();
                    }
                    return None;
                }
                let remaining = deadline.saturating_duration_since(now);
                std::thread::sleep(remaining.min(Duration::from_millis(10)));
            }
            Err(_) => {
                terminate_tree(
                    &mut child,
                    #[cfg(windows)]
                    job,
                );
                if let Some(h) = stdout_handle {
                    let _ = h.join();
                }
                if let Some(h) = stderr_handle {
                    let _ = h.join();
                }
                return None;
            }
        }
    };

    // Ensure any lingering grandchildren are terminated before joining pipe readers.
    #[cfg(windows)]
    drop(job);

    let stdout = stdout_handle
        .and_then(|h| h.join().ok())
        .unwrap_or_default();
    let stderr = stderr_handle
        .and_then(|h| h.join().ok())
        .unwrap_or_default();

    Some(std::process::Output {
        status,
        stdout,
        stderr,
    })
}
