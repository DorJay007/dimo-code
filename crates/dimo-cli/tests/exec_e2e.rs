#![forbid(unsafe_code)]
use serde_json::{Value, json};
use std::{
    io::{BufRead, BufReader, Read, Write},
    net::TcpListener,
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant},
};

fn spawn_mock_responses(
    replies: Vec<(u16, String)>,
) -> (
    String,
    thread::JoinHandle<Vec<Vec<u8>>>,
) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let url = format!("http://{}/v1", listener.local_addr().unwrap());
    let server = thread::spawn(move || {
        let mut raw_requests = Vec::new();
        for (status, body) in replies {
            let deadline = Instant::now() + Duration::from_secs(8);
            let mut stream = loop {
                if let Ok((s, _)) = listener.accept() {
                    break s;
                }
                assert!(Instant::now() < deadline, "mock server timed out waiting for request");
                thread::sleep(Duration::from_millis(2));
            };
            stream.set_nonblocking(false).unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            let mut reader = BufReader::new(&stream);
            let mut size = 0usize;
            loop {
                let mut line = String::new();
                assert!(reader.read_line(&mut line).unwrap() > 0);
                if line == "\r\n" {
                    break;
                }
                if let Some(len) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                    size = len.trim().parse().unwrap();
                }
            }
            let mut req = vec![0u8; size];
            reader.read_exact(&mut req).unwrap();
            raw_requests.push(req);
            write!(
                stream,
                "HTTP/1.1 {status} OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            )
            .unwrap();
        }
        raw_requests
    });
    (url, server)
}

fn sse_tool_call(
    call_id: &str,
    name: &str,
    args: Value,
    input_tokens: u64,
    cached_tokens: u64,
    output_tokens: u64,
) -> (u16, String) {
    let frame = json!({
        "type": "response.completed",
        "response": {
            "status": "completed",
            "usage": {
                "input_tokens": input_tokens,
                "input_tokens_details": {"cached_tokens": cached_tokens},
                "output_tokens": output_tokens
            },
            "output": [{
                "type": "function_call",
                "call_id": call_id,
                "name": name,
                "arguments": args.to_string()
            }]
        }
    });
    (200, format!("data: {frame}\n\n"))
}

fn sse_done(text: &str, input_tokens: u64, cached_tokens: u64, output_tokens: u64) -> (u16, String) {
    let delta = json!({"type": "response.output_text.delta", "delta": text});
    let completed = json!({
        "type": "response.completed",
        "response": {
            "status": "completed",
            "usage": {
                "input_tokens": input_tokens,
                "input_tokens_details": {"cached_tokens": cached_tokens},
                "output_tokens": output_tokens
            },
            "output": [{
                "type": "message",
                "content": [{"type": "output_text", "text": text}]
            }]
        }
    });
    (200, format!("data: {delta}\n\ndata: {completed}\n\n"))
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
#[test]
fn exec_json_ephemeral_runs_multi_turn_edit_loop_with_byte_exact_prefix() {
    let workspace = tempfile::tempdir().unwrap();
    let home = tempfile::tempdir().unwrap();
    let target = workspace.path().join("solution.rs");
    std::fs::write(&target, "pub fn answer() -> i32 {\n    1\n}\n").unwrap();

    let (url, server) = spawn_mock_responses(vec![
        sse_tool_call("r1", "read", json!({"path": "solution.rs"}), 1600, 0, 30),
        sse_tool_call(
            "e1",
            "propose_edits",
            json!({"changes": [{"path": "solution.rs", "old_str": "    1", "new_str": "    2"}]}),
            1900,
            1596,
            60,
        ),
        sse_tool_call("r2", "read", json!({"path": "solution.rs"}), 2200, 1896, 30),
        sse_tool_call(
            "e2",
            "propose_edits",
            json!({"changes": [{"path": "solution.rs", "old_str": "    2", "new_str": "    42"}]}),
            2500,
            2196,
            60,
        ),
        sse_done("Updated answer to 42.", 2800, 2496, 20),
    ]);

    let started = Instant::now();
    let output = Command::new(env!("CARGO_BIN_EXE_dimo-code"))
        .env_clear()
        .current_dir(workspace.path())
        .env("DIMO_CODE_HOME", home.path())
        .env("DIMO_CODE_API_KEY", "mock-key")
        .env("DIMO_CODE_BASE_URL", url)
        .env("DIMO_CODE_PROVIDER_TYPE", "openai_responses")
        .env("DIMO_CODE_MODEL", "gpt-6.3-astra")
        .env("NO_PROXY", "*")
        .args([
            "exec",
            "--json",
            "--ephemeral",
            "-m",
            "gpt-6.3-astra",
            "--thinking",
            "medium",
            "--max-turns",
            "8",
            "--no-index",
            "--no-mcp",
            "--allow-read",
            "solution.rs",
            "--allow-edit",
            "solution.rs",
            "--permission-mode",
            "edits",
            "Update answer() to 42",
        ])
        .output()
        .unwrap();
    let wall = started.elapsed();

    assert!(
        output.status.success(),
        "exec failed: status={:?} stdout={} stderr={}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    // Headless execution must avoid TUI/PTY startup overhead.
    assert!(
        wall < Duration::from_secs(3),
        "headless exec overhead too high: {wall:?}"
    );
    // Ephemeral mode must not persist any session history.
    assert!(!home.path().join("sessions").exists());
    // File was edited twice atomically on disk.
    assert_eq!(
        std::fs::read_to_string(&target).unwrap(),
        "pub fn answer() -> i32 {\n    42\n}\n"
    );

    // Every stdout line must be valid JSONL with expected lifecycle, tool, usage, and final events.
    let stdout = String::from_utf8(output.stdout).unwrap();
    let events: Vec<Value> = stdout
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).expect("valid JSONL line"))
        .collect();
    let types: Vec<&str> = events
        .iter()
        .map(|ev| ev["type"].as_str().unwrap())
        .collect();
    assert_eq!(types.first(), Some(&"session_start"));
    assert_eq!(types.last(), Some(&"turn_end"));
    assert_eq!(events[0]["ephemeral"], true);
    assert_eq!(events[0]["permissionMode"], "edits");
    assert_eq!(
        events.iter().filter(|ev| ev["type"] == "llm_start").count(),
        5
    );
    assert_eq!(
        events.iter().filter(|ev| ev["type"] == "usage").count(),
        5
    );
    assert!(
        events
            .iter()
            .any(|ev| ev["type"] == "tool_result" && ev["name"] == "read")
    );
    assert!(events.iter().any(|ev| {
        ev["type"] == "tool_result" && ev["name"] == "propose_edits" && ev["applied"] == true
    }));
    let end = events.last().unwrap();
    assert_eq!(end["turns"], 5);
    assert_eq!(end["appliedEdits"], 2);
    assert_eq!(end["ephemeral"], true);
    assert_eq!(end["cacheCliff"], false);
    assert_eq!(end["text"], "Updated answer to 42.");
    assert_eq!(end["usage"]["inputTokens"], 1600 + 1900 + 2200 + 2500 + 2800);
    assert_eq!(end["usage"]["cachedTokens"], 1596 + 1896 + 2196 + 2496);

    // Verify all 5 requests sent over HTTP have byte-exact append-only `input` prefix,
    // monotonically increasing requestBytes, and identical prompt_cache_key & tools!
    let raw_requests = server.join().unwrap();
    assert_eq!(raw_requests.len(), 5);
    let parsed: Vec<Value> = raw_requests
        .iter()
        .map(|bytes| serde_json::from_slice(bytes).unwrap())
        .collect();
    let first_key = parsed[0]["prompt_cache_key"].as_str().unwrap();
    assert_eq!(first_key.len(), 64);
    let first_tools = serde_json::to_vec(&parsed[0]["tools"]).unwrap();
    for idx in 1..parsed.len() {
        assert!(
            raw_requests[idx].len() > raw_requests[idx - 1].len(),
            "requestBytes did not grow at round {}: {} -> {}",
            idx + 1,
            raw_requests[idx - 1].len(),
            raw_requests[idx].len()
        );
        assert_eq!(parsed[idx]["prompt_cache_key"], first_key);
        assert_eq!(serde_json::to_vec(&parsed[idx]["tools"]).unwrap(), first_tools);
        let prev = serde_json::to_vec(&parsed[idx - 1]["input"]).unwrap();
        let next = serde_json::to_vec(&parsed[idx]["input"]).unwrap();
        let mut prefix = prev[..prev.len() - 1].to_vec();
        prefix.push(b',');
        assert!(
            next.starts_with(&prefix),
            "CLI exec round {} broke append-only prefix!",
            idx + 1
        );
    }
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
#[test]
fn exec_reads_stdin_dash_tracks_cache_cliff_and_classifies_errors() {
    let workspace = tempfile::tempdir().unwrap();
    let home = tempfile::tempdir().unwrap();
    std::fs::write(workspace.path().join("a.txt"), "hello\n").unwrap();

    // 1. Stdin via `-` and cacheCliff detection (round 2 high hit -> round 3 zero hit)
    let (url, server) = spawn_mock_responses(vec![
        sse_tool_call("r1", "read", json!({"path": "a.txt"}), 1500, 1200, 10),
        sse_done("All set", 1800, 0, 10),
    ]);
    let mut child = Command::new(env!("CARGO_BIN_EXE_dimo-code"))
        .env_clear()
        .current_dir(workspace.path())
        .env("DIMO_CODE_HOME", home.path())
        .env("DIMO_CODE_API_KEY", "mock-key")
        .env("DIMO_CODE_BASE_URL", url)
        .env("DIMO_CODE_PROVIDER_TYPE", "openai_responses")
        .env("NO_PROXY", "*")
        .args([
            "exec",
            "--json",
            "--ephemeral",
            "--no-index",
            "--no-mcp",
            "--allow-read",
            "a.txt",
            "-",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(b"Inspect a.txt from stdin")
        .unwrap();
    let output = child.wait_with_output().unwrap();
    assert!(output.status.success(), "{output:?}");
    let reqs = server.join().unwrap();
    assert!(String::from_utf8_lossy(&reqs[0]).contains("Inspect a.txt from stdin"));
    let events: Vec<Value> = String::from_utf8(output.stdout)
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert!(
        events
            .iter()
            .any(|ev| ev["type"] == "usage" && ev["cacheCliff"] == true)
    );
    assert_eq!(events.last().unwrap()["cacheCliff"], true);

    // 2. HTTP 401 emits classified JSONL error and non-zero exit code
    let (err_url, err_server) = spawn_mock_responses(vec![(
        401,
        r#"{"error":{"code":"invalid_api_key","message":"bad key"}}"#.to_owned(),
    )]);
    let err_out = Command::new(env!("CARGO_BIN_EXE_dimo-code"))
        .env_clear()
        .current_dir(workspace.path())
        .env("DIMO_CODE_HOME", home.path())
        .env("DIMO_CODE_API_KEY", "mock-key")
        .env("DIMO_CODE_BASE_URL", err_url)
        .env("DIMO_CODE_PROVIDER_TYPE", "openai_responses")
        .env("NO_PROXY", "*")
        .args(["exec", "--json", "--ephemeral", "hello"])
        .output()
        .unwrap();
    let _ = err_server.join().unwrap();
    assert!(!err_out.status.success());
    let err_events: Vec<Value> = String::from_utf8(err_out.stdout)
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    let last = err_events.last().unwrap();
    assert_eq!(last["type"], "error");
    assert_eq!(last["stage"], "http");
    assert_eq!(last["status"], 401);
    assert_eq!(last["code"], "invalid_api_key");
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
#[test]
fn exec_permission_mode_ask_rejects_edits_without_modifying_disk() {
    let workspace = tempfile::tempdir().unwrap();
    let home = tempfile::tempdir().unwrap();
    let target = workspace.path().join("note.txt");
    std::fs::write(&target, "original\n").unwrap();

    let (url, server) = spawn_mock_responses(vec![sse_tool_call(
        "e1",
        "propose_edits",
        json!({"changes": [{"path": "note.txt", "old_str": "original", "new_str": "hacked"}]}),
        500,
        0,
        20,
    )]);

    let output = Command::new(env!("CARGO_BIN_EXE_dimo-code"))
        .env_clear()
        .current_dir(workspace.path())
        .env("DIMO_CODE_HOME", home.path())
        .env("DIMO_CODE_API_KEY", "mock-key")
        .env("DIMO_CODE_BASE_URL", url)
        .env("DIMO_CODE_PROVIDER_TYPE", "openai_responses")
        .env("NO_PROXY", "*")
        .args([
            "exec",
            "--json",
            "--ephemeral",
            "--allow-read",
            "note.txt",
            "--allow-edit",
            "note.txt",
            "--permission-mode",
            "ask",
            "try to edit",
        ])
        .output()
        .unwrap();
    let _ = server.join().unwrap();
    assert!(output.status.success(), "{output:?}");
    assert_eq!(std::fs::read_to_string(&target).unwrap(), "original\n");
    let events: Vec<Value> = String::from_utf8(output.stdout)
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert!(events.iter().any(|ev| {
        ev["type"] == "tool_result" && ev["name"] == "propose_edits" && ev["applied"] == false
    }));
    assert_eq!(events.last().unwrap()["appliedEdits"], 0);
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
#[test]
fn exec_emits_budget_exceeded_role_usage_and_persists_workflow_checkpoint() {
    let workspace = tempfile::tempdir().unwrap();
    let home = tempfile::tempdir().unwrap();
    std::fs::write(workspace.path().join("a.rs"), "pub fn a() {}\n").unwrap();

    // Round 1 uses 1200 input + 200 output = 1400 total tokens (> max_total_tokens 1000) ->
    // step 2 gracefully triggers budget_exceeded and persists workflow checkpoint!
    let (url, server) = spawn_mock_responses(vec![sse_tool_call(
        "r1",
        "read",
        json!({"path": "a.rs"}),
        1200,
        0,
        200,
    )]);

    let output = Command::new(env!("CARGO_BIN_EXE_dimo-code"))
        .env_clear()
        .current_dir(workspace.path())
        .env("DIMO_CODE_HOME", home.path())
        .env("DIMO_CODE_API_KEY", "mock-key")
        .env("DIMO_CODE_BASE_URL", url)
        .env("DIMO_CODE_PROVIDER_TYPE", "openai_responses")
        .env("NO_PROXY", "*")
        .args([
            "exec",
            "--json",
            "--workflow",
            "--no-subagents",
            "--aux-model",
            "gpt-aux-mini",
            "--subagent-model",
            "gpt-sub-fast",
            "--max-total-tokens",
            "1000",
            "--allow-read",
            "a.rs",
            "inspect a.rs",
        ])
        .output()
        .unwrap();
    let _ = server.join().unwrap();
    assert!(
        output.status.success(),
        "expected graceful exit on budget guardrail: stdout={} stderr={}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let events: Vec<Value> = String::from_utf8(output.stdout)
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert!(events.iter().any(|ev| {
        ev["type"] == "budget_exceeded" && ev["kind"] == "max_total_tokens"
    }));
    let end = events.last().unwrap();
    assert_eq!(end["type"], "turn_end");
    assert_eq!(end["budgetExceeded"]["kind"], "max_total_tokens");
    assert_eq!(end["roleUsage"]["primary"]["inputTokens"], 1200);
    assert_eq!(end["workflow"]["phase"], "blocked");
    // Session (with workflow checkpoint) must have been persisted under home/sessions!
    assert!(home.path().join("sessions").exists());
}
