#[cfg(unix)]
use std::sync::atomic::AtomicU32;
use super::{Call, Mode, Policy};
use crate::runtime::{ExtendedDiagnostic, ExtendedObserver};
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    fs::File,
    io::{BufRead, BufReader, Read, Seek, SeekFrom},
    sync::{
        Arc, Condvar, LazyLock, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, serde::Serialize)]
pub enum Risk {
    ReadOnly,
    WorkspaceWrite,
    NetworkOrExternal,
    Destructive,
}

#[cfg(windows)]
pub fn risk(command: &str) -> Risk {
    use Risk::*;

    // cmd.exe expands variables, handles escapes and splits pipelines before
    // dispatching builtins. Never automatically approve those, or an executable
    // found via the workspace or PATH, even if its name resembles a Unix tool.
    if command.contains(['&', '|', '<', '>', '^', '%', '!', '(', ')', '\r', '\n']) {
        return Destructive;
    }
    let lower = command.trim_matches(' ').to_ascii_lowercase();
    let first = lower.split_ascii_whitespace().next().unwrap_or_default();
    if lower.bytes().all(|b| b.is_ascii_alphanumeric() || b" ._/-".contains(&b))
        && (first == "echo" || matches!(lower.as_str(), "dir" | "dir /b" | "cd" | "ver"))
    {
        return ReadOnly;
    }
    if lower.split([' ', '\t', '\\', '/', ':', ';', ',', '=', '"', '@']).any(|word| {
        matches!(
            word.trim_end_matches(".exe"),
            "del" | "erase" | "rd" | "rmdir" | "rm" | "remove-item" | "format"
                | "diskpart" | "shutdown" | "taskkill" | "reg" | "robocopy" | "takeown"
                | "icacls" | "reset" | "clean" | "--force" | "-rf" | "dd" | "truncate"
                | "mkfs" | "sudo" | "cmd" | "powershell" | "pwsh" | "call" | "start"
        )
    }) {
        return Destructive;
    }
    match first {
        "mkdir" | "md" | "copy" | "move" | "ren" | "rename" => WorkspaceWrite,
        _ => NetworkOrExternal,
    }
}

#[cfg(not(windows))]
pub fn risk(command: &str) -> Risk {
    use Risk::*;
    let words: Vec<_> = command.split_whitespace().collect();
    if words.iter().any(|word| {
        matches!(
            word.rsplit('/').next().unwrap_or_default(),
            "rm" | "rmdir"
                | "reset"
                | "clean"
                | "dd"
                | "truncate"
                | "mkfs"
                | "sudo"
                | "--force"
                | "-rf"
        )
    }) || command.contains('>')
    {
        return Destructive;
    }
    if command.contains("..")
        || command.contains('\n')
        || words.iter().any(|word| {
            word.starts_with('/')
                || !word
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || b"./_-:".contains(&byte))
        })
    {
        return NetworkOrExternal;
    }
    match words.as_slice() {
        ["pwd" | "ls" | "cat" | "wc" | "head" | "tail", ..] => ReadOnly,
        ["rg", args @ ..] if args.iter().all(|arg| !arg.starts_with("--pre")) => ReadOnly,
        ["git", "status" | "log" | "diff", args @ ..]
            if args.iter().all(|arg| !arg.starts_with("--")) =>
        {
            ReadOnly
        }
        ["mkdir" | "touch" | "cp" | "mv", ..] => WorkspaceWrite,
        _ => NetworkOrExternal,
    }
}

static ANSI: LazyLock<Option<regex::Regex>> = LazyLock::new(|| {
    regex::Regex::new(r"\x1b(?:\[[0-?]*[ -/]*[@-~]|\][^\x07\x1b]*(?:\x07|\x1b\\))").ok()
});

fn detect_tool_family(command: &str) -> (&str, &str) {
    let mut tokens = command
        .split_whitespace()
        .skip_while(|tok| tok.contains('=') && !tok.starts_with('-'));
    let first = tokens
        .next()
        .map(|t| t.rsplit('/').next().unwrap_or(t))
        .unwrap_or_default();
    let second = tokens.next().unwrap_or_default();
    if matches!(first, "npx" | "pnpx" | "bunx") && !second.is_empty() {
        let third = tokens.next().unwrap_or_default();
        return (second, third);
    }
    if matches!(first, "python" | "python3") && second == "-m" {
        let module = tokens.next().unwrap_or_default();
        return (module, "");
    }
    (first, second)
}

fn is_critical_diagnostic(line: &str, trimmed: &str) -> bool {
    // Always preserve compiler error codes, file:line:col pointers, failures, diffs, panics.
    [
        "error[E",
        "error:",
        "error TS",
        "Error:",
        "FAILED",
        "--- FAIL:",
        "FAIL\t",
        "FAIL ",
        "Traceback",
        "panicked at",
        "panic:",
        "thread '",
        "assertion",
        "AssertionError",
        "SyntaxError",
        "TypeError",
        "ValueError",
        "npm ERR",
        "failures:",
        "test result: FAILED",
        "=== FAILURES ===",
        "=== ERRORS ===",
        "=== short test summary info ===",
        "Expected:",
        "Received:",
        "left:",
        "right:",
        "stack backtrace:",
        " --> ",
    ]
    .iter()
    .any(|marker| trimmed.contains(marker))
        || trimmed.starts_with("E       ")
        || trimmed.starts_with("● ")
        || trimmed.starts_with("✕ ")
        || trimmed.starts_with("× ")
        || (trimmed.starts_with("___ ") && trimmed.ends_with(" ___"))
        || line.starts_with("diff --git ")
        || line.starts_with("@@ ")
        || (trimmed.contains(".go:") && (trimmed.contains("cannot ") || trimmed.contains("undefined:") || trimmed.contains("expected ")))
        || (trimmed.contains(".rs:") && (trimmed.contains("error") || trimmed.contains("warning")))
}

pub fn compress(command: &str, raw: &str) -> String {
    let clean = match ANSI.as_ref() {
        Some(re) => re.replace_all(raw, ""),
        None => std::borrow::Cow::Borrowed(raw),
    };
    let mut result = String::new();
    let mut previous = "";
    let mut hidden = 0usize;
    let family = detect_tool_family(command);
    let mut keep_context: usize = 0;
    let mut in_failures_section = false;

    for line in clean.split(['\r', '\n']) {
        let text = line.trim();
        if text.is_empty() {
            continue;
        }
        if matches!(
            text,
            "failures:" | "=== FAILURES ===" | "=== ERRORS ===" | "=== short test summary info ==="
        ) || text.starts_with("failures:")
            || text.starts_with("==== FAILURES ====")
            || text.starts_with("==== ERRORS ====")
            || text.starts_with("==== short test summary info ====")
        {
            in_failures_section = true;
        } else if text.starts_with("test result:") || text.starts_with("running ") {
            in_failures_section = false;
        }

        let critical = is_critical_diagnostic(line, text)
            || text.starts_with("warning:")
            || text.starts_with("warning[");
        if critical {
            // Keep immediate diagnostic detail lines (source snippet, caret, note/help, stack frame)
            // without permanently disabling noise filtering for the rest of the log!
            keep_context = 6;
        } else if in_failures_section {
            keep_context = keep_context.max(1);
        }

        let is_pass_or_build_noise = match family {
            ("cargo", "test" | "check" | "build" | "clippy") => {
                [
                    "Compiling ",
                    "Checking ",
                    "Fresh ",
                    "Downloading ",
                    "Downloaded ",
                    "Updating ",
                    "Locking ",
                    "Building [",
                    "Blocking waiting for file lock",
                    "Finished ",
                    "Running unittests ",
                    "Running tests/",
                    "Doc-tests ",
                ]
                .iter()
                .any(|prefix| text.starts_with(*prefix))
                    || (text.starts_with("test ") && (text.ends_with(" ... ok") || text.ends_with(" ... ignored")))
            }
            ("go", "test" | "vet" | "build") => {
                text.starts_with("=== RUN")
                    || text.starts_with("=== PAUSE")
                    || text.starts_with("=== CONT")
                    || text.starts_with("--- PASS:")
                    || text.starts_with("ok  \t")
                    || text.starts_with("ok\t")
                    || text.starts_with("?   \t")
                    || text == "PASS"
            }
            ("pytest" | "py_compile", _) => {
                text.starts_with("platform ")
                    || text.starts_with("rootdir:")
                    || text.starts_with("configfile:")
                    || text.starts_with("plugins:")
                    || text.starts_with("cachedir:")
                    || text.starts_with("collecting ")
                    || (text.starts_with("collected ") && text.ends_with(" items"))
                    || (text.starts_with("===") && text.contains("test session starts"))
                    || text.contains(" PASSED")
                    || text.ends_with(" PASSED")
                    || (!text.is_empty()
                        && text.bytes().all(|byte| b".sFx %[]0123456789".contains(&byte)))
            }
            ("jest" | "vitest" | "tsc" | "pnpm" | "npm" | "bun", _) => {
                text.starts_with("Progress:")
                    || text.starts_with("npm http ")
                    || text.starts_with("npm timing ")
                    || text.starts_with("PASS ")
                    || text.starts_with("✓")
                    || text.starts_with("✔")
                    || text.starts_with("RUN  v")
            }
            ("git", "status") => text.starts_with("(use "),
            ("git", "diff") => text.starts_with("index ") || line.starts_with(' '),
            ("git", "log") => text.starts_with("Author: ") || text.starts_with("Date: "),
            ("ls" | "rg", _) => {
                text == previous || (text.starts_with("total ") && family.0 == "ls")
            }
            _ => false,
        };

        // Pure progress/pass/compiling noise is always filtered unless inside an active failure block,
        // and never filters critical diagnostic lines.
        if !critical
            && !in_failures_section
            && (is_pass_or_build_noise || (text.ends_with('%') && text.contains("##")))
        {
            hidden += 1;
            continue;
        }

        if keep_context > 0 && !critical {
            keep_context -= 1;
        }
        previous = text;
        result.push_str(line);
        result.push('\n');
    }
    if hidden > 0 {
        result.push_str(&format!("[{hidden} lines omitted]"));
    }
    result
}

pub(super) fn schemas() -> [Value; 4] {
    let handle = json!({"type":"string"});
    #[cfg(windows)]
    let command = json!({"type":"string","description":"Windows cmd.exe /D /S /C command, not POSIX shell or PowerShell syntax."});
    #[cfg(not(windows))]
    let command = json!({"type":"string"});
    let schema = |name: &str, props: Value, required: Value| json!({"name":name,"description":"Call alone. Timeout in ms (1–600000); output lines start at 1. Use handle returned by run_shell.","parameters":{"type":"object","additionalProperties":false,"properties":props,"required":required}});
    [
        schema(
            "run_shell",
            json!({"command":command,"background":{"type":"boolean"},"timeout_ms":{"type":"integer"}}),
            json!(["command"]),
        ),
        schema("shell_status", json!({"handle":handle}), json!(["handle"])),
        schema("shell_kill", json!({"handle":handle}), json!(["handle"])),
        schema(
            "output_slice",
            json!({"handle":handle,"start_line":{"type":"integer"},"line_count":{"type":"integer"}}),
            json!(["handle", "start_line", "line_count"]),
        ),
    ]
}

pub(super) fn validate(call: &Call) -> Result<()> {
    let args = &call.arguments;
    let fields = args.as_object().context("expected object")?;
    if call.name == "run_shell" {
        ensure!(
            fields
                .keys()
                .all(|key| matches!(key.as_str(), "command" | "timeout_ms" | "background"))
                && args["command"]
                    .as_str()
                    .is_some_and(|cmd| !cmd.trim().is_empty() && !cmd.contains('\0'))
                && fields
                    .get("timeout_ms")
                    .is_none_or(|value| matches!(value.as_u64(), Some(1..=600000)))
                && fields.get("background").is_none_or(Value::is_boolean),
            "invalid command"
        );
    } else {
        ensure!(args["handle"].is_string(), "expected handle");
        if matches!(call.name.as_str(), "output_slice" | "history_slice") {
            ensure!(
                fields.len() == 3
                    && matches!(args["start_line"].as_u64(), Some(1..))
                    && matches!(args["line_count"].as_u64(), Some(1..=2000)),
                "invalid line range"
            );
        } else {
            ensure!(fields.len() == 1, "unexpected arguments");
        }
    }
    Ok(())
}

#[derive(Default)]
struct Job {
    stop: AtomicBool,
    #[cfg(unix)]
    pgid: AtomicU32,
    done: (Mutex<bool>, Condvar),
    result: Mutex<Option<String>>,
}

impl Job {
    fn mark_done(&self) {
        let mut finished = self.done.0.lock().unwrap_or_else(|e| e.into_inner());
        *finished = true;
        self.done.1.notify_all();
    }

    fn signal_stop(&self) {
        self.stop.store(true, Ordering::Release);
        #[cfg(unix)]
        {
            let pgid = self.pgid.load(Ordering::Acquire);
            if pgid != 0 {
                crate::process_group::send_sigterm_process_group(pgid);
            }
        }
    }

    fn wait_done(&self, timeout: Duration) {
        let deadline = Instant::now() + timeout;
        let mut finished = self.done.0.lock().unwrap_or_else(|e| e.into_inner());
        while !*finished {
            let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
                break;
            };
            let (guard, wait_res) = self
                .done
                .1
                .wait_timeout(finished, remaining)
                .unwrap_or_else(|e| e.into_inner());
            finished = guard;
            if wait_res.timed_out() {
                break;
            }
        }
        #[cfg(unix)]
        if !*finished {
            let pgid = self.pgid.load(Ordering::Acquire);
            if pgid != 0 {
                crate::process_group::send_sigkill_process_group(pgid);
            }
        }
    }
}

struct JobDoneGuard<'a>(&'a Job);
impl Drop for JobDoneGuard<'_> {
    fn drop(&mut self) {
        self.0.mark_done();
    }
}
pub(super) struct Session {
    pub id: String,
    root: std::path::PathBuf,
    dir: Arc<tempfile::TempDir>,
    jobs: Mutex<HashMap<String, Arc<Job>>>,
    closed: AtomicBool,
    observer: Option<ExtendedObserver>,
}
impl Policy {
    pub fn observe_extended(&mut self, observer: ExtendedObserver) {
        self.diagnostics = Some(observer);
    }
    pub fn enable_shell(&mut self) -> Result<()> {
        self.ensure_active()?;
        ensure!(
            cfg!(any(unix, windows)) && matches!(self.mode, Mode::Agent) && self.approval.is_some(),
            "Shell 需要 Unix 或 Windows、Agent 模式和审批回调"
        );
        let root = self.root.canonicalize()?;
        ensure!(root.parent().is_some() && root.is_dir(), "invalid root");
        let id = super::engine::store::identity(&root);
        self.shell = Some(Arc::new(Session {
            id,
            root,
            dir: Arc::new(tempfile::tempdir()?),
            jobs: Default::default(),
            closed: Default::default(),
            observer: self.diagnostics.clone(),
        }));
        Ok(())
    }
}

#[cfg(all(test, windows))]
#[test]
fn windows_auto_approval_only_permits_simple_builtins() {
    for command in ["ECHO hello", "DIR /B", "cd", "ver"] {
        assert_eq!(risk(command), Risk::ReadOnly, "{command}");
    }
    for command in [
        "Del/q file", "ERASE file", "rd /s tree", "Format D:", "powershell -Command Get-Date",
        r#""C:\Windows\System32\cmd.exe" /c del file"#, "echo %PATH%", "echo hello&rd tree",
        "echo ^& del file", "dir|more", "echo hello > changed", "echo hi\r\nwhoami",
    ] {
        assert_eq!(risk(command), Risk::Destructive, "{command}");
    }
    for command in ["dir.exe", "git status", "ls", "type file", "echo.exe hello"] {
        assert_ne!(risk(command), Risk::ReadOnly, "{command}");
    }
}

#[cfg(all(test, any(unix, windows)))]
#[tokio::test]
async fn shell_lifecycle() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut policy = Policy::capture(Mode::Agent, root.path(), &[])?;
    assert!(policy.enable_shell().is_err());
    policy.require_approval(|_, answer| {
        let _ = answer.send(true);
        Ok(())
    });
    policy.enable_shell()?;
    let session = policy.shell.as_ref().unwrap();
    let run = |args: Value| Call::parse("id", "run_shell", &args.to_string()).unwrap();
    #[cfg(unix)]
    let (print, slow, background) = ("echo hello; echo error >&2; exit 7", "sleep 2", "sleep 5 & wait");
    #[cfg(windows)]
    let (print, slow, background) = (
        "echo hello&1>&2 echo error&exit /b 7",
        "ping.exe -n 5 127.0.0.1",
        "ping.exe -n 10 127.0.0.1",
    );
    let output = session.dispatch(&run(json!({"command":print}))).await?;
    assert!(
        output.contains("Some(7)") && output.contains("hello\nerror"),
        "{output}"
    );
    let handle = output
        .split_whitespace()
        .next()
        .unwrap()
        .trim_start_matches("handle=");
    let slice = Call::parse(
        "slice",
        "output_slice",
        &json!({"handle":handle,"start_line":2,"line_count":1}).to_string(),
    )?;
    assert_eq!(session.dispatch(&slice).await?, if cfg!(windows) { "error\r\n" } else { "error\n" });
    let output = session
        .dispatch(&run(json!({"command":slow,"timeout_ms":80})))
        .await?;
    assert!(output.contains("timed_out=true"), "{output}");
    let running: Value = serde_json::from_str(
        &session
            .dispatch(&run(json!({"command":background,"background":true})))
            .await?,
    )?;
    let args = json!({"handle":running["handle"]}).to_string();
    tokio::time::sleep(Duration::from_millis(80)).await;
    session
        .dispatch(&Call::parse("kill", "shell_kill", &args)?)
        .await?;
    let status = Call::parse("check", "shell_status", &args)?;
    tokio::time::timeout(Duration::from_secs(2), async {
        while session
            .dispatch(&status)
            .await
            .unwrap()
            .contains("\"running\":true")
        {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await?;
    #[cfg(target_os = "macos")]
    {
        let other = tempfile::tempdir()?;
        let outside = other.path().join("blocked");
        session
            .dispatch(&run(
                json!({"command":format!("echo no > '{}'",outside.display())}),
            ))
            .await?;
        assert!(!outside.exists());
    }
    assert_eq!(
        compress(
            "cargo test",
            "\x1b[32mtest foo ... ok\x1b[0m\nerror: failure\n --> file.rs:4:5"
        ),
        "error: failure\n --> file.rs:4:5\n[1 lines omitted]"
    );
    Ok(())
}

#[cfg(all(test, windows))]
#[tokio::test]
async fn windows_shell_reaps_descendants_on_cancellation_shutdown_and_leader_exit() -> Result<()> {
    use std::{fs::OpenOptions, os::windows::fs::OpenOptionsExt};

    for case in ["cancel", "kill", "revoke", "drop", "exit"] {
        let root = tempfile::Builder::new().prefix("shell tree ").tempdir()?;
        let mut policy = Policy::capture(Mode::Agent, root.path(), &[])?;
        policy.require_approval(|_, answer| {
            let _ = answer.send(true);
            Ok(())
        });
        policy.enable_shell()?;
        // The nested cmd holds this file open until its long-running command
        // exits. An exclusive open is a direct check, independent of PID reuse.
        std::fs::write(
            root.path().join("lock file.cmd"),
            "@echo off\r\n(\r\necho ready\r\necho ready>started\r\nping.exe -n 60 127.0.0.1\r\n)>locked\r\n",
        )?;
        let locked = root.path().join("locked");
        let exclusive = || OpenOptions::new().read(true).share_mode(0).open(&locked);
        let mut command = r#""%ComSpec%" /D /S /C "".\lock file.cmd"""#;
        if case == "exit" {
            std::fs::write(
                root.path().join("launcher.cmd"),
                "@echo off\r\nstart \"\" /B \"%ComSpec%\" /D /S /C \"\".\\lock file.cmd\"\"\r\n:wait\r\nif not exist started goto wait\r\nexit /b 17\r\n",
            )?;
            command = r".\launcher.cmd";
        }
        let call = Call::parse(
            "id",
            "run_shell",
            &json!({
                "command": command,
                "timeout_ms": 5000,
                "background": matches!(case, "kill" | "revoke" | "drop"),
            }).to_string(),
        )?;
        let session = policy.shell.as_ref().unwrap();
        let started = root.path().join("started");
        let ready = async {
            while !started.exists() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            assert_eq!(exclusive().unwrap_err().raw_os_error(), Some(32));
        };
        match case {
            "exit" => {
                let result = session.dispatch(&call).await?;
                assert!(result.contains("exit_code=Some(17)"), "{result}");
            }
            "cancel" => {
                tokio::select! {
                    result = session.dispatch(&call) => panic!("unexpected exit: {result:?}"),
                    _ = ready => {}
                }
            }
            _ => {
                let running: Value = serde_json::from_str(&session.dispatch(&call).await?)?;
                tokio::time::timeout(Duration::from_secs(4), ready).await?;
                match case {
                    "kill" => {
                        let args = json!({"handle":running["handle"]}).to_string();
                        session.dispatch(&Call::parse("kill", "shell_kill", &args)?).await?;
                        let status = Call::parse("status", "shell_status", &args)?;
                        tokio::time::timeout(Duration::from_secs(2), async {
                            while session.dispatch(&status).await?.contains("\"running\":true") {
                                tokio::time::sleep(Duration::from_millis(10)).await;
                            }
                            Ok::<_, anyhow::Error>(())
                        }).await??;
                    }
                    "revoke" => policy.revoke(),
                    _ => drop(policy),
                }
            }
        }
        // The job's active count reaches zero before NTFS completes handle
        // teardown. Wait only for that sharing violation, not other errors.
        tokio::time::timeout(Duration::from_secs(2), async {
            loop {
                match exclusive() {
                    Err(e) if e.raw_os_error() == Some(32) => {
                        tokio::time::sleep(Duration::from_millis(10)).await;
                    }
                    result => return result,
                }
            }
        })
        .await
        .with_context(|| format!("descendant survived {case}"))??;
    }
    Ok(())
}

#[cfg(all(test, unix))]
#[tokio::test]
async fn shell_cancel_and_session_drop_reaps_entire_process_group_including_grandchildren()
-> Result<()> {
    fn pid_alive(pid: u32) -> bool {
        i32::try_from(pid)
            .ok()
            .and_then(rustix::process::Pid::from_raw)
            .is_some_and(|p| {
                matches!(
                    rustix::process::test_kill_process(p),
                    Ok(()) | Err(rustix::io::Errno::PERM)
                )
            })
    }

    async fn wait_for_pid_file(path: &std::path::Path) -> u32 {
        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            if let Ok(raw) = std::fs::read_to_string(path)
                && let Ok(pid) = raw.trim().parse::<u32>()
                && pid > 0
            {
                return pid;
            }
            assert!(
                Instant::now() < deadline,
                "timed out waiting for pid file {}",
                path.display()
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    let root = tempfile::tempdir()?;
    let run = |args: Value| Call::parse("id", "run_shell", &args.to_string()).unwrap();

    // Case 1: Foreground future cancellation (dropping dispatch future) must reap both
    // the direct shell and its spawned grandchild `sleep 60` process group.
    {
        let mut policy = Policy::capture(Mode::Agent, root.path(), &[])?;
        policy.require_approval(|_, answer| {
            let _ = answer.send(true);
            Ok(())
        });
        policy.enable_shell()?;
        let session = policy.shell.as_ref().unwrap().clone();
        let grandchild_file = root.path().join("fg_grandchild.pid");
        let cmd = format!(
            "sleep 60 & echo $! > '{}' ; wait",
            grandchild_file.display()
        );
        let call = run(json!({"command": cmd, "timeout_ms": 30000}));
        let mut fut = Box::pin(session.dispatch(&call));

        // Poll the future while waiting for the grandchild PID to be written.
        let grandchild_pid = tokio::select! {
            _ = &mut fut => panic!("shell command exited unexpectedly before cancellation"),
            pid = wait_for_pid_file(&grandchild_file) => pid,
        };

        let pgid = {
            let jobs = session.jobs.lock().unwrap();
            jobs.values()
                .map(|j| j.pgid.load(Ordering::Acquire))
                .find(|&p| p != 0)
                .expect("expected spawned shell job pgid")
        };
        assert!(
            crate::process_group::process_group_alive(pgid),
            "process group -{pgid} should be alive before cancellation"
        );
        assert!(
            pid_alive(grandchild_pid),
            "grandchild sleep pid {grandchild_pid} should be alive before cancellation"
        );

        // Drop the foreground future -> triggers Cancel::drop -> SIGTERM -> grace -> SIGKILL + wait.
        drop(fut);

        assert!(
            !crate::process_group::process_group_alive(pgid),
            "process group -{pgid} must be completely reaped after foreground cancel"
        );
        assert!(
            !pid_alive(grandchild_pid),
            "grandchild sleep pid {grandchild_pid} must be dead after foreground cancel"
        );
        let kill_zero = std::process::Command::new("/bin/kill")
            .args(["-0", "--", &format!("-{pgid}")])
            .stderr(std::process::Stdio::null())
            .status()?;
        assert!(
            !kill_zero.success(),
            "`kill -0 -{pgid}` must fail (no processes left in group)"
        );
    }

    // Case 2: Background shell task with grandchild must be completely reaped when
    // Policy / Session is dropped (e.g. on TUI shutdown).
    {
        let mut policy = Policy::capture(Mode::Agent, root.path(), &[])?;
        policy.require_approval(|_, answer| {
            let _ = answer.send(true);
            Ok(())
        });
        policy.enable_shell()?;
        let grandchild_file = root.path().join("bg_grandchild.pid");
        let cmd = format!(
            "sleep 60 & echo $! > '{}' ; wait",
            grandchild_file.display()
        );
        let _ = policy
            .shell
            .as_ref()
            .unwrap()
            .dispatch(&run(json!({"command": cmd, "background": true})))
            .await?;

        let grandchild_pid = wait_for_pid_file(&grandchild_file).await;
        let pgid = {
            let jobs = policy.shell.as_ref().unwrap().jobs.lock().unwrap();
            jobs.values()
                .map(|j| j.pgid.load(Ordering::Acquire))
                .find(|&p| p != 0)
                .expect("expected background shell job pgid")
        };
        assert!(crate::process_group::process_group_alive(pgid));
        assert!(pid_alive(grandchild_pid));

        // Dropping policy drops Session -> stop_all() -> full process-group reap.
        drop(policy);

        assert!(
            !crate::process_group::process_group_alive(pgid),
            "background process group -{pgid} must be completely reaped on Session drop"
        );
        assert!(
            !pid_alive(grandchild_pid),
            "background grandchild pid {grandchild_pid} must be dead on Session drop"
        );
        let kill_zero = std::process::Command::new("/bin/kill")
            .args(["-0", "--", &format!("-{pgid}")])
            .stderr(std::process::Stdio::null())
            .status()?;
        assert!(
            !kill_zero.success(),
            "`kill -0 -{pgid}` must fail after Session drop"
        );
    }

    Ok(())
}

#[test]
fn rtk_compress_filters_noise_and_preserves_all_critical_diagnostics() {
    // 1. Cargo test with early warning + 80 compiling/passing noise lines + E0631 + failed test + panic
    let mut cargo_log = String::from("warning: unused variable `x`\n --> src/helper.rs:3:9\n");
    for i in 0..40 {
        cargo_log.push_str(&format!("   Compiling dep_{i} v0.1.0\n"));
        cargo_log.push_str(&format!("test module::test_pass_{i} ... ok\n"));
    }
    cargo_log.push_str(
        "error[E0631]: type mismatch in closure arguments\n --> src/lib.rs:42:9\n  |\n42 |     iter.map(f)\n   |          ^^^ expected signature\ntest module::test_broken ... FAILED\nfailures:\n---- module::test_broken stdout ----\nthread 'module::test_broken' panicked at src/lib.rs:88:5:\nassertion `left == right` failed\n  left: 1\n right: 2\ntest result: FAILED. 40 passed; 1 failed;\n",
    );
    let filtered_cargo = compress("cargo test", &cargo_log);
    assert!(
        filtered_cargo.len() * 3 < cargo_log.len(),
        "expected >66% compression on cargo log: {} -> {}",
        cargo_log.len(),
        filtered_cargo.len()
    );
    for must_keep in [
        "error[E0631]",
        "src/lib.rs:42:9",
        "test module::test_broken ... FAILED",
        "panicked at src/lib.rs:88:5",
        "left: 1",
        "right: 2",
    ] {
        assert!(
            filtered_cargo.contains(must_keep),
            "cargo filter dropped `{must_keep}`:\n{filtered_cargo}"
        );
    }
    assert!(!filtered_cargo.contains("Compiling dep_15"));
    assert!(!filtered_cargo.contains("test_pass_15 ... ok"));

    // 2. Go test with noisy RUN/PASS lines + real failure
    let mut go_log = String::new();
    for i in 0..30 {
        go_log.push_str(&format!(
            "=== RUN   TestPass{i}\n--- PASS: TestPass{i} (0.00s)\n"
        ));
    }
    go_log.push_str(
        "ok  \tpkg/passing\t0.012s\n--- FAIL: TestBroken (0.01s)\n    calc_test.go:19: expected 42, got 0\nFAIL\tpkg/calc\t0.020s\n",
    );
    let filtered_go = compress("go test ./...", &go_log);
    assert!(filtered_go.len() * 4 < go_log.len());
    assert!(filtered_go.contains("--- FAIL: TestBroken"));
    assert!(filtered_go.contains("calc_test.go:19"));
    assert!(filtered_go.contains("FAIL\tpkg/calc"));
    assert!(!filtered_go.contains("--- PASS: TestPass10"));

    // 3. Pytest with noisy PASSED lines + assertion diff
    let mut py_log = String::from(
        "=== test session starts ===\nplatform darwin -- Python 3.12\nrootdir: /tmp/app\ncollected 31 items\n",
    );
    for i in 0..30 {
        py_log.push_str(&format!("tests/test_app.py::test_ok_{i} PASSED [ 90%]\n"));
    }
    py_log.push_str(
        "tests/test_app.py::test_div FAILED [100%]\n=== FAILURES ===\n___ test_div ___\n    def test_div():\n>       assert div(4, 2) == 3\nE       assert 2 == 3\ntests/test_app.py:44: AssertionError\n",
    );
    let filtered_py = compress("pytest -v", &py_log);
    assert!(filtered_py.len() * 3 < py_log.len());
    assert!(filtered_py.contains("test_div FAILED"));
    assert!(filtered_py.contains("E       assert 2 == 3"));
    assert!(filtered_py.contains("tests/test_app.py:44"));
    assert!(!filtered_py.contains("test_ok_12 PASSED"));

    // 4. Vitest/Jest & tsc
    let mut js_log = String::from("RUN  v2.0.0\n");
    for i in 0..25 {
        js_log.push_str(&format!("PASS src/mod_{i}.test.ts\n✓ handles case {i}\n"));
    }
    js_log.push_str(
        "FAIL src/core.test.ts\n● parses config\nExpected: 10\nReceived: 20\nsrc/core.ts:12:4: error TS2322: Type 'string' is not assignable to type 'number'.\n",
    );
    let filtered_js = compress("npx vitest run", &js_log);
    assert!(filtered_js.len() * 3 < js_log.len());
    assert!(filtered_js.contains("FAIL src/core.test.ts"));
    assert!(filtered_js.contains("Expected: 10"));
    assert!(filtered_js.contains("error TS2322"));
    assert!(!filtered_js.contains("PASS src/mod_5"));
}
impl Drop for Session {
    fn drop(&mut self) {
        self.stop_all();
    }
}
struct Cancel(Arc<Job>);
impl Drop for Cancel {
    fn drop(&mut self) {
        self.0.signal_stop();
        self.0.wait_done(Duration::from_millis(600));
    }
}
impl Session {
    pub fn stop_all(&self) {
        self.closed.store(true, Ordering::Release);
        let jobs: Vec<Arc<Job>> = self
            .jobs
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .values()
            .cloned()
            .collect();
        for job in &jobs {
            job.signal_stop();
        }
        for job in &jobs {
            job.wait_done(Duration::from_millis(600));
        }
    }
    pub async fn dispatch(&self, call: &Call) -> Result<String> {
        let args = &call.arguments;
        let handle = if call.name == "run_shell" {
            uuid::Uuid::new_v4().to_string()
        } else {
            args["handle"]
                .as_str()
                .context("expected handle")?
                .to_owned()
        };
        let running = || json!({"handle":handle,"running":true}).to_string();
        if call.name == "run_shell" {
            let job = Arc::new(Job::default());
            let output;
            {
                let mut jobs = self.jobs.lock().unwrap_or_else(|e| e.into_inner());
                ensure!(
                    !self.closed.load(Ordering::Acquire)
                        && jobs
                            .values()
                            .filter(|job| {
                                job.result
                                    .lock()
                                    .unwrap_or_else(|e| e.into_inner())
                                    .is_none()
                            })
                            .count()
                            < 8,
                    "shell unavailable or busy"
                );
                output = File::create_new(self.dir.path().join(&handle))?;
                jobs.insert(handle.clone(), job.clone());
            }
            let background = args["background"] == true;
            let guard = (!background).then(|| Cancel(job.clone()));
            let root = self.root.clone();
            let dir = self.dir.clone();
            let observer = self.observer.clone();
            let id = handle.clone();
            let call = call.clone();
            let (sender, receiver) = tokio::sync::oneshot::channel();
            if let Err(error) = std::thread::Builder::new().spawn(move || {
                let _done_guard = JobDoneGuard(&job);
                let result = execute(
                    &root,
                    &dir.path().join(&id),
                    output,
                    &id,
                    &call,
                    &job,
                    observer,
                )
                .unwrap_or_else(|error| json!({"handle":id,"error":error.to_string()}).to_string());
                *job.result.lock().unwrap_or_else(|e| e.into_inner()) = Some(result.clone());
                let _ = sender.send(result);
            }) {
                self.jobs
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .remove(&handle);
                return Err(error.into());
            }
            if background {
                return Ok(running());
            }
            let result = receiver.await?;
            drop(guard);
            return Ok(result);
        }
        let job = self
            .jobs
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&handle)
            .cloned()
            .context("unknown shell handle")?;
        if call.name == "output_slice" {
            let path = self.dir.path().join(&handle);
            let start = args["start_line"].as_u64().context("expected start_line")?;
            let count = args["line_count"].as_u64().context("expected line_count")?;
            return tokio::task::spawn_blocking(move || slice(File::open(path)?, start, count))
                .await?;
        }
        if call.name == "shell_kill" {
            job.signal_stop();
        }
        Ok(job
            .result
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
            .unwrap_or_else(running))
    }
}

pub(crate) fn slice(file: File, start: u64, count: u64) -> Result<String> {
    let mut reader = BufReader::new(file);
    let mut bytes = Vec::new();
    for _ in 1..start {
        if reader.skip_until(b'\n')? == 0 {
            break;
        }
    }
    let mut reader = reader.take(23000);
    for _ in 0..count {
        if reader.read_until(b'\n', &mut bytes)? == 0 {
            break;
        }
    }
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

#[cfg(windows)]
pub(crate) fn windows_command(
    root: &std::path::Path,
    command: &str,
) -> Result<std::process::Command> {
    use std::{os::windows::process::CommandExt, path::Path, process::Command};

    // cmd.exe falls back to the Windows directory for a UNC cwd. Never execute
    // against a different directory than the one the user authorized.
    let raw = root.to_str().context("non UTF8 root")?;
    let cwd = raw.strip_prefix(r"\\?\").unwrap_or(raw);
    ensure!(
        !cwd.starts_with(r"\\") && Path::new(cwd).is_absolute() && Path::new(cwd).canonicalize()? == root,
        "cmd.exe 需要本地磁盘工作目录"
    );
    let system = std::env::var_os("SystemRoot").context("missing SystemRoot")?;
    let exe = Path::new(&system).join(r"System32\cmd.exe");
    ensure!(exe.is_absolute(), "invalid SystemRoot");
    let mut process = Command::new(exe);
    process
        .current_dir(cwd)
        .args(["/D", "/S", "/C"])
        // /D disables AutoRun. /S removes just the outer quotes; CRT argument
        // escaping would change the approved script's embedded quotes. chcp
        // affects only the job's private console (CREATE_NO_WINDOW).
        .raw_arg(format!(r#"""%SystemRoot%\System32\chcp.com" 65001 >nul & {command}""#));
    Ok(process)
}

fn execute(
    root: &std::path::Path,
    path: &std::path::Path,
    output: File,
    id: &str,
    call: &Call,
    job: &Job,
    observer: Option<ExtendedObserver>,
) -> Result<String> {
    use std::process::Stdio;
    let cmd = call.arguments["command"]
        .as_str()
        .context("expected command")?;
    let timeout = Duration::from_millis(call.arguments["timeout_ms"].as_u64().unwrap_or(30000));
    #[cfg(windows)]
    let mut process = {
        let mut process = windows_command(root, cmd)?;
        let exe = process.get_program().to_owned();
        process
            .env_clear()
            .env("ComSpec", exe)
            .env("NoDefaultCurrentDirectoryInExePath", "1")
            .stdin(Stdio::null());
        for key in ["SystemRoot", "WINDIR", "PATH", "PATHEXT", "TEMP", "TMP"] {
            if let Some(value) = std::env::var_os(key) {
                process.env(key, value);
            }
        }
        process
    };
    #[cfg(not(windows))]
    let mut process = {
        let mut process = std::process::Command::new("/bin/sh");
        process
            .current_dir(root)
            .env_clear()
            .env("PATH", std::env::var_os("PATH").unwrap_or_default())
            .env("LANG", "en_US.UTF-8")
            .stdin(Stdio::piped())
            .args(["-c", r#"exec 3<&0; (read -r ignored <&3; kill -KILL 0) >/dev/null 2>&1 & exec 3<&-; exec "$@" </dev/null"#, "dimo"]);
        #[cfg(target_os = "macos")]
        process.args(["/usr/bin/sandbox-exec", "-D"]).arg(format!("ROOT={}", root.to_str().context("non UTF8 root")?)).args(["-p", r#"(version 1)(allow default)(deny file-write*)(allow file-write* (subpath (param "ROOT")) (literal "/dev/null"))"#]);
        process.args(["/bin/sh", "-c", cmd]);
        process
    };
    process.stdout(output.try_clone()?).stderr(output);
    ensure!(!job.stop.load(Ordering::Acquire), "cancelled");
    let mut child = crate::process_group::ProcessGroup::spawn(process)?;
    #[cfg(unix)]
    job.pgid.store(child.id(), Ordering::Release);
    let outcome = child.wait_until(timeout, || job.stop.load(Ordering::Acquire));
    #[cfg(unix)]
    job.pgid.store(0, Ordering::Release);
    let (status, timed_out) = outcome?;
    drop(child);
    let mut file = File::open(path)?;
    let raw_bytes = file.metadata()?.len();
    let mut bytes = Vec::new();
    if raw_bytes > 1024 * 1024 {
        file.by_ref().take(256 * 1024).read_to_end(&mut bytes)?;
        bytes.extend_from_slice(b"\n[... see output_slice ...]\n");
        file.seek(SeekFrom::End(-768 * 1024))?;
    }
    file.take(1024 * 1024).read_to_end(&mut bytes)?;
    let mut text = compress(cmd, &String::from_utf8_lossy(&bytes));
    if text.len() > 18000 {
        text = format!(
            "{}\n…\n{}",
            &text[..text.floor_char_boundary(6000)],
            &text[text.ceil_char_boundary(text.len() - 12000)..]
        );
    }
    let compressed_bytes = text.len() as u64;
    if let Some(observer) = observer {
        observer(ExtendedDiagnostic::ShellGain {
            call_id: call.id.clone(),
            handle: id.into(),
            raw_bytes,
            compressed_bytes,
            estimated_tokens_saved: raw_bytes.saturating_sub(compressed_bytes) / 4,
            exit_code: status.code(),
            timed_out,
        });
    }
    Ok(format!(
        "handle={id} exit_code={:?} timed_out={timed_out} raw_bytes={raw_bytes} compressed_bytes={compressed_bytes}\n{text}",
        status.code()
    ))
}
