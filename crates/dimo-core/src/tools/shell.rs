use super::{Call, Mode, Policy};
use crate::runtime::{ExtendedDiagnostic, ExtendedObserver};
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    fs::File,
    io::{BufRead, BufReader, Read, Seek, SeekFrom},
    sync::{
        Arc, LazyLock, Mutex,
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

static ANSI: LazyLock<regex::Regex> = LazyLock::new(|| {
    regex::Regex::new(r"\x1b(?:\[[0-?]*[ -/]*[@-~]|\][^\x07\x1b]*(?:\x07|\x1b\\))").unwrap()
});

pub fn compress(command: &str, raw: &str) -> String {
    let clean = ANSI.replace_all(raw, "");
    let mut result = String::new();
    let mut previous = "";
    let mut hidden = 0;
    let mut words = command.split_whitespace();
    let family = (
        words.next().unwrap_or_default(),
        words.next().unwrap_or_default(),
    );
    let mut in_error = false;
    for line in clean.split(['\r', '\n']) {
        let text = line.trim();
        if text.is_empty() {
            continue;
        }
        if [
            "error",
            "Error",
            "FAILED",
            "FAIL ",
            "Traceback",
            "panic",
            "warning:",
            "npm ERR",
            "failures:",
        ]
        .iter()
        .any(|marker| text.contains(marker))
        {
            in_error = true;
        }
        let noise = match family {
            ("cargo", "test" | "check" | "build") => {
                [
                    "Compiling ",
                    "Checking ",
                    "Fresh ",
                    "Downloading ",
                    "Building [",
                ]
                .iter()
                .any(|prefix| text.starts_with(*prefix))
                    || text.starts_with("test ") && text.ends_with(" ... ok")
            }
            ("git", "status") => text.starts_with("(use "),
            ("git", "diff") => text.starts_with("index ") || line.starts_with(' '),
            ("git", "log") => text.starts_with("Author: ") || text.starts_with("Date: "),
            ("pnpm" | "npm", _) => {
                text.starts_with("Progress:")
                    || text.starts_with("npm http ")
                    || text.starts_with("npm timing ")
                    || text.starts_with("✓")
            }
            ("pytest", _) => {
                text.contains(" PASSED")
                    || text.bytes().all(|byte| b". %[]0123456789".contains(&byte))
            }
            ("ls" | "rg", _) => text == previous || text.starts_with("total ") && family.0 == "ls",
            _ => false,
        };
        if !in_error && (noise || text.ends_with('%') && text.contains("##")) {
            hidden += 1;
            continue;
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
    let schema = |name: &str, props: Value, required: Value| json!({"name":name,"description":"Call alone. Timeout in ms (1–600000); output lines start at 1. Use handle returned by run_shell.","parameters":{"type":"object","additionalProperties":false,"properties":props,"required":required}});
    [
        schema(
            "run_shell",
            json!({"command":{"type":"string"},"background":{"type":"boolean"},"timeout_ms":{"type":"integer"}}),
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
    result: Mutex<Option<String>>,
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
            cfg!(unix) && matches!(self.mode, Mode::Agent) && self.approval.is_some(),
            "Shell 需要 Unix、Agent 模式和审批回调"
        );
        let root = self.root.canonicalize()?;
        ensure!(root.parent().is_some() && root.is_dir(), "invalid root");
        self.shell = Some(Arc::new(Session {
            id: uuid::Uuid::new_v4().to_string(),
            root,
            dir: Arc::new(tempfile::tempdir()?),
            jobs: Default::default(),
            closed: Default::default(),
            observer: self.diagnostics.clone(),
        }));
        Ok(())
    }
}

#[cfg(all(test, unix))]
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
    let output = session
        .dispatch(&run(
            json!({"command":"echo hello; echo error >&2; exit 7"}),
        ))
        .await?;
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
    assert_eq!(session.dispatch(&slice).await?, "error\n");
    let output = session
        .dispatch(&run(json!({"command":"sleep 2","timeout_ms":80})))
        .await?;
    assert!(output.contains("timed_out=true"), "{output}");
    let running: Value = serde_json::from_str(
        &session
            .dispatch(&run(json!({"command":"sleep 5 & wait","background":true})))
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
impl Drop for Session {
    fn drop(&mut self) {
        self.stop_all();
    }
}
struct Cancel(Arc<Job>);
impl Drop for Cancel {
    fn drop(&mut self) {
        self.0.stop.store(true, Ordering::Release);
    }
}
impl Session {
    pub fn stop_all(&self) {
        self.closed.store(true, Ordering::Release);
        for job in self.jobs.lock().unwrap().values() {
            job.stop.store(true, Ordering::Release);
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
                let mut jobs = self.jobs.lock().unwrap();
                ensure!(
                    !self.closed.load(Ordering::Acquire)
                        && jobs
                            .values()
                            .filter(|job| job.result.lock().unwrap().is_none())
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
                *job.result.lock().unwrap() = Some(result.clone());
                let _ = sender.send(result);
            }) {
                self.jobs.lock().unwrap().remove(&handle);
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
            .unwrap()
            .get(&handle)
            .cloned()
            .context("unknown shell handle")?;
        if call.name == "output_slice" {
            let path = self.dir.path().join(&handle);
            let start = args["start_line"].as_u64().unwrap();
            let count = args["line_count"].as_u64().unwrap();
            return tokio::task::spawn_blocking(move || slice(File::open(path)?, start, count))
                .await?;
        }
        if call.name == "shell_kill" {
            job.stop.store(true, Ordering::Release);
        }
        Ok(job.result.lock().unwrap().clone().unwrap_or_else(running))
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

fn execute(
    root: &std::path::Path,
    path: &std::path::Path,
    output: File,
    id: &str,
    call: &Call,
    job: &Job,
    observer: Option<ExtendedObserver>,
) -> Result<String> {
    use std::process::{Command, Stdio};
    let cmd = call.arguments["command"].as_str().unwrap();
    let timeout = Duration::from_millis(call.arguments["timeout_ms"].as_u64().unwrap_or(30000));
    let mut process = Command::new("/bin/sh");
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        process.process_group(0);
    }
    process
        .current_dir(root)
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .env("LANG", "en_US.UTF-8")
        .stdin(Stdio::piped())
        .stdout(output.try_clone()?)
        .stderr(output);
    process.args(["-c",r#"exec 3<&0; (read -r ignored <&3; kill -KILL 0) >/dev/null 2>&1 & exec 3<&-; exec "$@" </dev/null"#,"dimo"]);
    #[cfg(target_os="macos")]
    process.args(["/usr/bin/sandbox-exec","-D"]).arg(format!("ROOT={}",root.to_str().context("non UTF8 root")?)).args(["-p",r#"(version 1)(allow default)(deny file-write*)(allow file-write* (subpath (param "ROOT")) (literal "/dev/null"))"#]);
    ensure!(!job.stop.load(Ordering::Acquire), "cancelled");
    let mut child = process.args(["/bin/sh", "-c", cmd]).spawn()?;
    let started = Instant::now();
    let mut timed_out = false;
    let status = loop {
        if let Some(status) = child.try_wait()? {
            break status;
        }
        timed_out = started.elapsed() >= timeout;
        if timed_out || job.stop.load(Ordering::Acquire) {
            #[cfg(unix)]
            if let Some(group) = rustix::process::Pid::from_raw(child.id() as i32) {
                let _ = rustix::process::kill_process_group(group, rustix::process::Signal::KILL);
            }
            drop(child.stdin.take());
            break child.wait()?;
        }
        std::thread::sleep(Duration::from_millis(8));
    };
    drop(child.stdin.take());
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
