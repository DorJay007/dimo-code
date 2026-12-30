//! Owned subprocess trees: Unix process groups and Windows kill-on-close jobs.

#[cfg(not(windows))]
use std::process::Child;
use std::{
    io,
    process::{ChildStderr, ChildStdin, ChildStdout, Command, ExitStatus},
    time::{Duration, Instant},
};

/// Default graceful shutdown window between `SIGTERM` and `SIGKILL` escalation.
pub const DEFAULT_GRACE_PERIOD: Duration = Duration::from_millis(250);

/// Keep the group handle alive even if its leader exits before its descendants.
pub struct ProcessGroup {
    #[cfg(windows)]
    child: Box<dyn process_wrap::std::ChildWrapper>,
    #[cfg(not(windows))]
    child: Child,
}

impl ProcessGroup {
    #[cfg(windows)]
    pub fn spawn(cmd: Command) -> io::Result<Self> {
        use process_wrap::std::{CommandWrap, CreationFlags, JobObject, KillOnDrop};

        // JobObject suspends the leader until assignment succeeds; a fast child
        // cannot start untracked processes between CreateProcess and assignment.
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let child = CommandWrap::from(cmd)
            .wrap(CreationFlags(CREATE_NO_WINDOW))
            .wrap(JobObject)
            .wrap(KillOnDrop)
            .spawn()?;
        Ok(Self { child })
    }

    #[cfg(not(windows))]
    pub fn spawn(mut cmd: Command) -> io::Result<Self> {
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            cmd.process_group(0);
        }
        Ok(Self {
            child: cmd.spawn()?,
        })
    }

    #[cfg(unix)]
    pub(crate) fn id(&self) -> u32 {
        self.child.id()
    }

    pub fn take_stdin(&mut self) -> Option<ChildStdin> {
        #[cfg(windows)]
        {
            self.child.stdin().take()
        }
        #[cfg(not(windows))]
        {
            self.child.stdin.take()
        }
    }

    pub(crate) fn take_stdout(&mut self) -> Option<ChildStdout> {
        #[cfg(windows)]
        {
            self.child.stdout().take()
        }
        #[cfg(not(windows))]
        {
            self.child.stdout.take()
        }
    }

    pub(crate) fn take_stderr(&mut self) -> Option<ChildStderr> {
        #[cfg(windows)]
        {
            self.child.stderr().take()
        }
        #[cfg(not(windows))]
        {
            self.child.stderr.take()
        }
    }

    // Only skip KillOnDrop and JobObject to poll the leader. Waiting on the
    // wrapped child would block on any helpers the leader left running.
    #[cfg(windows)]
    fn leader(&mut self) -> &mut dyn process_wrap::std::ChildWrapper {
        self.child.inner_mut().inner_mut()
    }

    /// Wait for a command without a timeout (e.g. a clipboard provider).
    pub fn wait(&mut self) -> io::Result<ExitStatus> {
        #[cfg(windows)]
        {
            self.leader().wait()?;
            self.terminate(Duration::ZERO)
        }
        #[cfg(not(windows))]
        {
            self.child.wait()
        }
    }

    /// Stop the entire tree and wait for termination, retaining the leader's status.
    pub fn terminate(&mut self, grace: Duration) -> io::Result<ExitStatus> {
        #[cfg(windows)]
        {
            let _ = grace;
            self.child.start_kill()?;
            self.child.wait()
        }
        #[cfg(not(windows))]
        {
            match terminate_child_process_group(&mut self.child, grace) {
                Some(status) => Ok(status),
                None => self.child.wait(),
            }
        }
    }

    /// Poll the leader, not the whole job: an exited parent may have left
    /// descendants holding files or pipes open. Reap them before returning.
    pub(crate) fn try_wait(&mut self, grace: Duration) -> io::Result<Option<ExitStatus>> {
        #[cfg(windows)]
        {
            if self.leader().try_wait()?.is_none() {
                return Ok(None);
            }
            self.terminate(grace).map(Some)
        }
        #[cfg(not(windows))]
        {
            let status = self.child.try_wait()?;
            if status.is_some() {
                drop(self.child.stdin.take());
                reap_lingering_process_group(self.child.id(), grace);
            }
            Ok(status)
        }
    }

    /// Returns the leader's status and whether the deadline forced termination.
    pub(crate) fn wait_until(
        &mut self,
        timeout: Duration,
        cancelled: impl Fn() -> bool,
    ) -> io::Result<(ExitStatus, bool)> {
        let started = Instant::now();
        loop {
            match self.try_wait(Duration::from_millis(50)) {
                Ok(Some(status)) => return Ok((status, false)),
                Ok(None) => {}
                Err(error) => {
                    let _ = self.terminate(DEFAULT_GRACE_PERIOD);
                    return Err(error);
                }
            }
            let timed_out = started.elapsed() >= timeout;
            if timed_out || cancelled() {
                return Ok((self.terminate(DEFAULT_GRACE_PERIOD)?, timed_out));
            }
            std::thread::sleep(Duration::from_millis(8));
        }
    }
}

#[cfg(unix)]
fn pgid_to_pid(pgid: u32) -> Option<rustix::process::Pid> {
    i32::try_from(pgid)
        .ok()
        .and_then(rustix::process::Pid::from_raw)
}

/// Returns `true` if any process still exists in Unix process group `pgid`.
#[cfg(unix)]
pub fn process_group_alive(pgid: u32) -> bool {
    let Some(pid) = pgid_to_pid(pgid) else {
        return false;
    };
    matches!(
        rustix::process::test_kill_process_group(pid),
        Ok(()) | Err(rustix::io::Errno::PERM)
    )
}

/// Send `SIGTERM` to an entire Unix process group (no-op if already gone).
#[cfg(unix)]
pub fn send_sigterm_process_group(pgid: u32) {
    if let Some(pid) = pgid_to_pid(pgid) {
        let _ = rustix::process::kill_process_group(pid, rustix::process::Signal::TERM);
    }
}

/// Send `SIGKILL` to an entire Unix process group (no-op if already gone).
#[cfg(unix)]
pub fn send_sigkill_process_group(pgid: u32) {
    if let Some(pid) = pgid_to_pid(pgid) {
        let _ = rustix::process::kill_process_group(pid, rustix::process::Signal::KILL);
    }
}

/// Terminate any lingering descendants in `pgid` after the direct child has already exited.
#[cfg(not(windows))]
fn reap_lingering_process_group(pgid: u32, grace: Duration) {
    #[cfg(unix)]
    {
        if pgid == 0 || !process_group_alive(pgid) {
            return;
        }
        send_sigterm_process_group(pgid);
        let deadline = Instant::now() + grace;
        while Instant::now() < deadline {
            if !process_group_alive(pgid) {
                return;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        if process_group_alive(pgid) {
            send_sigkill_process_group(pgid);
            let kill_deadline = Instant::now() + Duration::from_millis(100);
            while Instant::now() < kill_deadline && process_group_alive(pgid) {
                std::thread::sleep(Duration::from_millis(5));
            }
        }
    }
    #[cfg(not(unix))]
    {
        let _ = (pgid, grace);
    }
}

/// Gracefully terminate `child` and its entire process group (`SIGTERM` -> `grace` -> `SIGKILL`)
/// and reap `child` via `wait()`.
#[cfg(not(windows))]
fn terminate_child_process_group(child: &mut Child, grace: Duration) -> Option<ExitStatus> {
    let pgid = child.id();
    let mut status = child.try_wait().ok().flatten();

    #[cfg(unix)]
    {
        if status.is_some() {
            reap_lingering_process_group(pgid, grace.min(Duration::from_millis(100)));
            return status;
        }

        send_sigterm_process_group(pgid);
        let deadline = Instant::now() + grace;
        while Instant::now() < deadline {
            if status.is_none()
                && let Ok(Some(st)) = child.try_wait()
            {
                status = Some(st);
            }
            if status.is_some() && !process_group_alive(pgid) {
                return status;
            }
            std::thread::sleep(Duration::from_millis(5));
        }

        if status.is_none() || process_group_alive(pgid) {
            send_sigkill_process_group(pgid);
            if status.is_none() {
                let _ = child.kill();
                status = child.wait().ok();
            }
            let kill_deadline = Instant::now() + Duration::from_millis(100);
            while Instant::now() < kill_deadline && process_group_alive(pgid) {
                std::thread::sleep(Duration::from_millis(5));
            }
        }
        status
    }

    #[cfg(not(unix))]
    {
        let _ = (pgid, grace);
        if status.is_none() {
            let _ = child.kill();
            status = child.wait().ok();
        }
        status
    }
}
