#![forbid(unsafe_code)]
#![cfg(unix)]

use std::{
    process::Command,
    time::Duration,
};

fn shutdown_budget_ms() -> u128 {
    if std::env::var("CI")
        .is_ok_and(|v| v.eq_ignore_ascii_case("true") || v == "1")
    {
        2000
    } else {
        500
    }
}

#[derive(Debug)]
struct PtyShutdownOutcome {
    elapsed_ms: f64,
    returncode: i32,
    still_alive_after_exit: bool,
    drawn_bytes: usize,
}

fn run_pty_shutdown_case(mode: &str) -> PtyShutdownOutcome {
    let bin = env!("CARGO_BIN_EXE_dimo-code");
    let script = r#"
import fcntl, json, os, pty, shutil, signal, struct, subprocess, sys, tempfile, termios, threading, time

bin_path = sys.argv[1]
mode = sys.argv[2]

home = tempfile.mkdtemp(prefix="dimo_pty_shutdown_")
try:
    cfg_dir = os.path.join(home, ".dimo-code")
    os.makedirs(cfg_dir, exist_ok=True)
    with open(os.path.join(cfg_dir, "config.json"), "w") as f:
        json.dump(
            {"providers": [{"id": "mock", "type": "openai_responses", "apiKey": "test", "models": ["mock"]}]},
            f,
        )

    master, slave = pty.openpty()
    fcntl.ioctl(slave, termios.TIOCSWINSZ, struct.pack("HHHH", 24, 80, 0, 0))
    env = os.environ.copy()
    env["HOME"] = home
    env["DIMO_CODE_HOME"] = cfg_dir
    env["TERM"] = "xterm-256color"

    proc = subprocess.Popen(
        [bin_path, "--no-index", "--no-mcp", "--no-session"],
        stdin=slave,
        stdout=slave,
        stderr=slave,
        env=env,
        cwd=home,
        close_fds=True,
        start_new_session=True,
    )
    os.close(slave)

    # Continuously drain PTY master output in a background thread just like a
    # real terminal emulator so the 1024-byte macOS PTY buffer never stalls writes.
    drawn = 0
    last_read_at = 0.0
    stop_drain = threading.Event()
    master_lock = threading.Lock()
    master_closed = False

    def drain_master():
        global drawn, last_read_at
        os.set_blocking(master, False)
        while not stop_drain.is_set():
            with master_lock:
                if master_closed:
                    break
                try:
                    chunk = os.read(master, 4096)
                    if chunk:
                        drawn += len(chunk)
                        last_read_at = time.monotonic()
                    else:
                        break
                except BlockingIOError:
                    pass
                except OSError:
                    break
            time.sleep(0.005)

    drainer = threading.Thread(target=drain_master, daemon=True)
    drainer.start()

    # Wait until initial TUI frame finishes rendering and output settles.
    t_start = time.monotonic()
    while time.monotonic() - t_start < 5.0:
        if proc.poll() is not None:
            raise RuntimeError(f"dimo-code exited prematurely rc={proc.returncode}")
        if drawn >= 200 and (time.monotonic() - last_read_at) >= 0.08:
            break
        time.sleep(0.01)

    if drawn < 200:
        stop_drain.set()
        proc.kill()
        proc.wait()
        raise RuntimeError(f"TUI failed to draw within 5s (drawn={drawn})")

    # Trigger the requested disconnect / termination scenario.
    if mode == "close_master":
        # Inject a noisy SGR mouse-move sequence first to verify mouse moves
        # never trap the TUI in blocking crossterm::event::read().
        with master_lock:
            try:
                os.write(master, b"\x1b[<35;10;10M")
            except OSError:
                pass
        time.sleep(0.05)
        t0 = time.monotonic()
        with master_lock:
            os.close(master)
            master_closed = True
    elif mode == "sighup":
        t0 = time.monotonic()
        proc.send_signal(signal.SIGHUP)
    elif mode == "sigterm":
        t0 = time.monotonic()
        proc.send_signal(signal.SIGTERM)
    elif mode == "sigint":
        t0 = time.monotonic()
        proc.send_signal(signal.SIGINT)
    elif mode == "close_and_sighup":
        t0 = time.monotonic()
        with master_lock:
            os.close(master)
            master_closed = True
        try:
            proc.send_signal(signal.SIGHUP)
        except ProcessLookupError:
            pass
    else:
        raise ValueError(f"unknown mode: {mode}")

    # Wait up to 3s for exit while measuring exact latency.
    deadline = t0 + 3.0
    while time.monotonic() < deadline:
        if proc.poll() is not None:
            break
        time.sleep(0.005)
    elapsed_ms = (time.monotonic() - t0) * 1000.0

    rc = proc.poll()
    if rc is None:
        proc.kill()
        proc.wait()
        rc = -999

    still_alive = False
    try:
        os.kill(proc.pid, 0)
        still_alive = True
    except ProcessLookupError:
        still_alive = False

    stop_drain.set()
    with master_lock:
        if not master_closed:
            try:
                os.close(master)
            except OSError:
                pass
            master_closed = True
    drainer.join(timeout=1.0)

    print(json.dumps({
        "elapsed_ms": elapsed_ms,
        "returncode": rc,
        "still_alive": still_alive,
        "drawn": drawn,
    }))
finally:
    shutil.rmtree(home, ignore_errors=True)
"#;

    let output = Command::new("python3")
        .args(["-c", script, bin, mode])
        .output()
        .expect("failed to execute python3 PTY test harness");
    assert!(
        output.status.success(),
        "PTY harness failed for mode `{mode}`:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let parsed: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap_or_else(|err| {
        panic!(
            "invalid JSON from PTY harness ({err}): {}",
            String::from_utf8_lossy(&output.stdout)
        )
    });
    PtyShutdownOutcome {
        elapsed_ms: parsed["elapsed_ms"].as_f64().unwrap(),
        returncode: parsed["returncode"].as_i64().unwrap() as i32,
        still_alive_after_exit: parsed["still_alive"].as_bool().unwrap(),
        drawn_bytes: parsed["drawn"].as_u64().unwrap() as usize,
    }
}

#[test]
fn tui_exits_promptly_on_pty_master_close() {
    let budget = shutdown_budget_ms();
    let outcome = run_pty_shutdown_case("close_master");
    assert!(
        outcome.drawn_bytes >= 200,
        "TUI should have rendered before disconnect: {outcome:?}"
    );
    assert_eq!(
        outcome.returncode, 0,
        "TUI must exit cleanly (rc=0, no SIGABRT/SIGKILL) on PTY master close: {outcome:?}"
    );
    assert!(
        !outcome.still_alive_after_exit,
        "TUI process must not remain alive after PTY master close: {outcome:?}"
    );
    assert!(
        (outcome.elapsed_ms as u128) < budget,
        "TUI took {:.1}ms to exit on PTY master close (budget < {budget}ms): {outcome:?}",
        outcome.elapsed_ms
    );
    eprintln!(
        "[tui_shutdown] close_master: {:.1}ms (budget < {}ms, drawn={}B)",
        outcome.elapsed_ms,
        Duration::from_millis(budget as u64).as_millis(),
        outcome.drawn_bytes
    );
}

#[test]
fn tui_exits_promptly_on_sighup() {
    let budget = shutdown_budget_ms();
    let outcome = run_pty_shutdown_case("sighup");
    assert_eq!(
        outcome.returncode, 0,
        "TUI must exit cleanly on SIGHUP: {outcome:?}"
    );
    assert!(!outcome.still_alive_after_exit);
    assert!(
        (outcome.elapsed_ms as u128) < budget,
        "TUI took {:.1}ms to exit on SIGHUP (budget < {budget}ms): {outcome:?}",
        outcome.elapsed_ms
    );
    eprintln!(
        "[tui_shutdown] sighup: {:.1}ms (budget < {budget}ms)",
        outcome.elapsed_ms
    );
}

#[test]
fn tui_exits_promptly_on_sigterm_and_sigint() {
    let budget = shutdown_budget_ms();
    for mode in ["sigterm", "sigint"] {
        let outcome = run_pty_shutdown_case(mode);
        assert_eq!(
            outcome.returncode, 0,
            "TUI must exit cleanly on {mode}: {outcome:?}"
        );
        assert!(!outcome.still_alive_after_exit);
        assert!(
            (outcome.elapsed_ms as u128) < budget,
            "TUI took {:.1}ms to exit on {mode} (budget < {budget}ms): {outcome:?}",
            outcome.elapsed_ms
        );
        eprintln!(
            "[tui_shutdown] {mode}: {:.1}ms (budget < {budget}ms)",
            outcome.elapsed_ms
        );
    }
}

#[test]
fn tui_exits_cleanly_when_pty_closed_with_sighup() {
    let budget = shutdown_budget_ms();
    let outcome = run_pty_shutdown_case("close_and_sighup");
    assert_eq!(
        outcome.returncode, 0,
        "TUI must exit cleanly without panicking when PTY closes + SIGHUP arrives: {outcome:?}"
    );
    assert!(!outcome.still_alive_after_exit);
    assert!(
        (outcome.elapsed_ms as u128) < budget,
        "TUI took {:.1}ms to exit on close+SIGHUP (budget < {budget}ms): {outcome:?}",
        outcome.elapsed_ms
    );
    eprintln!(
        "[tui_shutdown] close_and_sighup: {:.1}ms (budget < {budget}ms)",
        outcome.elapsed_ms
    );
}
