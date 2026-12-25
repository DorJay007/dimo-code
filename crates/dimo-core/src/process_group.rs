//! Safe Unix process-group isolation and full-group reaping helpers.
//!
//! Ensures every spawned subprocess runs in its own process group (`PGID == child PID`)
//! and is terminated cleanly (`SIGTERM` -> grace period -> `SIGKILL` + `wait`) so
//! grandchildren (e.g. `sh -c 'sleep 60 & wait'` or MCP worker helpers) never leak.

use std::{
    process::{Child, Command, ExitStatus},
    time::{Duration, Instant},
};

/// Default graceful shutdown window between `SIGTERM` and `SIGKILL` escalation.
pub const DEFAULT_GRACE_PERIOD: Duration = Duration::from_millis(250);

/// Configure `cmd` to launch in its own isolated Unix process group (`PGID = child PID`).
pub fn configure_process_group(cmd: &mut Command) {
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    #[cfg(not(unix))]
    {
        let _ = cmd;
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
pub fn reap_lingering_process_group(pgid: u32, grace: Duration) {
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
pub fn terminate_child_process_group(child: &mut Child, grace: Duration) -> Option<ExitStatus> {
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
