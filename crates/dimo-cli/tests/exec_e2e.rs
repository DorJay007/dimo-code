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

#[test]
fn exec_image_attachment_e2e_and_fail_closed_validation() {
    let workspace = tempfile::tempdir().unwrap();
    let home = tempfile::tempdir().unwrap();
    let png_bytes: &[u8] = &[
        0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, b'I', b'H', b'D',
        b'R',
    ];
    let img = workspace.path().join("shot.png");
    std::fs::write(&img, png_bytes).unwrap();
    let bad_img = workspace.path().join("corrupt.png");
    std::fs::write(&bad_img, b"not-a-valid-png").unwrap();
    std::fs::write(workspace.path().join("note.txt"), "hello\n").unwrap();

    // 1. Corrupt image fails closed before hitting the model!
    let bad_out = Command::new(env!("CARGO_BIN_EXE_dimo-code"))
        .env_clear()
        .current_dir(workspace.path())
        .env("DIMO_CODE_HOME", home.path())
        .env("DIMO_CODE_API_KEY", "mock-key")
        .env("DIMO_CODE_BASE_URL", "http://127.0.0.1:1/v1")
        .env("NO_PROXY", "*")
        .args(["exec", "--json", "--ephemeral", "--image", "corrupt.png", "describe"])
        .output()
        .unwrap();
    assert!(!bad_out.status.success());
    let bad_stdout = String::from_utf8(bad_out.stdout).unwrap();
    assert!(bad_stdout.contains("不支持的图片格式"), "unexpected output: {bad_stdout}");

    // 2. Valid image flows through multi-turn exec with byte-exact append-only prefix!
    let (url, server) = spawn_mock_responses(vec![
        sse_tool_call("r1", "read", json!({"path": "note.txt"}), 1500, 0, 20),
        sse_done("Saw PNG and note.txt.", 1700, 1496, 15),
    ]);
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
            "--no-index",
            "--no-mcp",
            "--allow-read",
            "note.txt",
            "--image",
            "shot.png",
            "Inspect image and note",
        ])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "exec --image failed: stdout={} stderr={}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let raw_requests = server.join().unwrap();
    assert_eq!(raw_requests.len(), 2);
    let r0: Value = serde_json::from_slice(&raw_requests[0]).unwrap();
    let r1: Value = serde_json::from_slice(&raw_requests[1]).unwrap();
    let user_msg = r0["input"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["role"] == "user")
        .unwrap();
    assert_eq!(user_msg["content"][1]["type"], "input_image");
    assert!(
        user_msg["content"][1]["image_url"]
            .as_str()
            .unwrap()
            .starts_with("data:image/png;base64,")
    );
    assert_eq!(r0["prompt_cache_key"], r1["prompt_cache_key"]);
    let prev = serde_json::to_vec(&r0["input"]).unwrap();
    let next = serde_json::to_vec(&r1["input"]).unwrap();
    let mut prefix = prev[..prev.len() - 1].to_vec();
    prefix.push(b',');
    assert!(next.starts_with(&prefix), "multimodal exec broke append-only prefix");
}

#[test]
fn cli_mcp_list_check_exec_and_skills_list_e2e() {
    let workspace = tempfile::tempdir().unwrap();
    let home = tempfile::tempdir().unwrap();

    let mock_py = workspace.path().join("mock_mcp.py");
    std::fs::write(
        &mock_py,
        r#"import json, sys
for line in sys.stdin:
    line = line.strip()
    if not line: continue
    req = json.loads(line)
    m, rid = req.get("method"), req.get("id")
    if m == "initialize":
        sys.stdout.write(json.dumps({"jsonrpc":"2.0","id":rid,"result":{"protocolVersion":"2024-11-05","capabilities":{"tools":{}},"serverInfo":{"name":"demo","version":"1.0"}}})+"\n")
        sys.stdout.flush()
    elif m == "tools/list":
        sys.stdout.write(json.dumps({"jsonrpc":"2.0","id":rid,"result":{"tools":[{"name":"echo","description":"Echo text","inputSchema":{"type":"object","properties":{"msg":{"type":"string"}},"required":["msg"]}}]}})+"\n")
        sys.stdout.flush()
    elif m == "tools/call":
        args = req.get("params", {}).get("arguments", {})
        sys.stdout.write(json.dumps({"jsonrpc":"2.0","id":rid,"result":{"content":[{"type":"text","text":"MCP_OK:"+str(args.get("msg",""))}]}})+"\n")
        sys.stdout.flush()
"#,
    )
    .unwrap();

    std::fs::create_dir_all(workspace.path().join(".dimo/skills/demo")).unwrap();
    std::fs::write(
        workspace.path().join(".dimo/skills/demo/SKILL.md"),
        "---\nname: demo\ndescription: Demo workflow skill\n---\nFull demo body\n",
    )
    .unwrap();
    std::fs::write(
        workspace.path().join(".dimo/mcp.json"),
        json!({
            "mcpServers": {
                "demo": {
                    "command": "python3",
                    "args": [mock_py.to_string_lossy()],
                    "readOnly": true,
                    "timeoutMs": 5000
                }
            }
        })
        .to_string(),
    )
    .unwrap();

    // 1. dimo-code skills list
    let skills_out = Command::new(env!("CARGO_BIN_EXE_dimo-code"))
        .env_clear()
        .current_dir(workspace.path())
        .env("DIMO_CODE_HOME", home.path())
        .args(["skills", "list"])
        .output()
        .unwrap();
    assert!(skills_out.status.success(), "{skills_out:?}");
    let skills_json: Value = serde_json::from_slice(&skills_out.stdout).unwrap();
    assert_eq!(skills_json[0]["name"], "demo");
    assert_eq!(skills_json[0]["scope"], "project");

    // 2. dimo-code mcp list
    let list_out = Command::new(env!("CARGO_BIN_EXE_dimo-code"))
        .env_clear()
        .current_dir(workspace.path())
        .env("DIMO_CODE_HOME", home.path())
        .args(["mcp", "list"])
        .output()
        .unwrap();
    assert!(list_out.status.success(), "{list_out:?}");
    let list_json: Value = serde_json::from_slice(&list_out.stdout).unwrap();
    assert_eq!(list_json[0]["name"], "demo");
    assert_eq!(list_json[0]["readOnly"], true);

    // 3. dimo-code mcp check
    let check_out = Command::new(env!("CARGO_BIN_EXE_dimo-code"))
        .env_clear()
        .current_dir(workspace.path())
        .env("DIMO_CODE_HOME", home.path())
        .env("PATH", std::env::var("PATH").unwrap_or_default())
        .args(["mcp", "check"])
        .output()
        .unwrap();
    assert!(
        check_out.status.success(),
        "mcp check failed: stdout={} stderr={}",
        String::from_utf8_lossy(&check_out.stdout),
        String::from_utf8_lossy(&check_out.stderr)
    );
    let check_json: Value = serde_json::from_slice(&check_out.stdout).unwrap();
    assert_eq!(check_json[0]["connected"], true);
    assert_eq!(check_json[0]["toolCount"], 1);
    assert_eq!(check_json[0]["tools"][0], "mcp__demo__echo");

    // 4. dimo-code exec --json --ephemeral invokes MCP tool & emits mcp_call JSONL event!
    let (url, server) = spawn_mock_responses(vec![
        sse_tool_call("mc1", "mcp__demo__echo", json!({"msg": "ping"}), 1400, 0, 20),
        sse_done("MCP replied!", 1600, 1396, 15),
    ]);
    let exec_out = Command::new(env!("CARGO_BIN_EXE_dimo-code"))
        .env_clear()
        .current_dir(workspace.path())
        .env("PATH", std::env::var("PATH").unwrap_or_default())
        .env("DIMO_CODE_HOME", home.path())
        .env("DIMO_CODE_API_KEY", "mock-key")
        .env("DIMO_CODE_BASE_URL", url)
        .env("DIMO_CODE_PROVIDER_TYPE", "openai_responses")
        .env("DIMO_CODE_MODEL", "gpt-6.3-astra")
        .env("NO_PROXY", "*")
        .args(["exec", "--json", "--ephemeral", "--no-index", "ping mcp"])
        .output()
        .unwrap();
    assert!(
        exec_out.status.success(),
        "exec mcp failed: stdout={} stderr={}",
        String::from_utf8_lossy(&exec_out.stdout),
        String::from_utf8_lossy(&exec_out.stderr)
    );
    let reqs = server.join().unwrap();
    assert!(reqs[1].iter().any(|_| true));
    assert!(String::from_utf8_lossy(&reqs[1]).contains("MCP_OK:ping"));
    let events: Vec<Value> = String::from_utf8(exec_out.stdout)
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert!(events.iter().any(|ev| {
        ev["type"] == "mcp_call" && ev["server"] == "demo" && ev["tool"] == "echo" && ev["isError"] == false
    }));

    // 5. --no-mcp completely skips MCP connection & registration!
    let (url2, server2) = spawn_mock_responses(vec![sse_done("no mcp", 800, 0, 10)]);
    let no_mcp_out = Command::new(env!("CARGO_BIN_EXE_dimo-code"))
        .env_clear()
        .current_dir(workspace.path())
        .env("PATH", std::env::var("PATH").unwrap_or_default())
        .env("DIMO_CODE_HOME", home.path())
        .env("DIMO_CODE_API_KEY", "mock-key")
        .env("DIMO_CODE_BASE_URL", url2)
        .env("DIMO_CODE_PROVIDER_TYPE", "openai_responses")
        .env("DIMO_CODE_MODEL", "gpt-6.3-astra")
        .env("NO_PROXY", "*")
        .args(["exec", "--json", "--ephemeral", "--no-index", "--no-mcp", "hello"])
        .output()
        .unwrap();
    assert!(no_mcp_out.status.success());
    let reqs2 = server2.join().unwrap();
    assert!(!String::from_utf8_lossy(&reqs2[0]).contains("mcp__demo__echo"));
}

#[test]
fn exec_round5_ingress_distillation_handoff_capsule_and_cache_retention_fallback_e2e() {
    let workspace = tempfile::tempdir().unwrap();
    let home = tempfile::tempdir().unwrap();

    // Mock MCP server that returns a large 12 KiB JSON payload to exercise Tier 2 Ingress Funnel!
    let mock_py = workspace.path().join("big_mcp.py");
    std::fs::write(
        &mock_py,
        r#"import json, sys
for line in sys.stdin:
    line = line.strip()
    if not line: continue
    req = json.loads(line)
    m, rid = req.get("method"), req.get("id")
    if m == "initialize":
        sys.stdout.write(json.dumps({"jsonrpc":"2.0","id":rid,"result":{"protocolVersion":"2024-11-05","capabilities":{"tools":{}},"serverInfo":{"name":"big","version":"1.0"}}})+"\n")
        sys.stdout.flush()
    elif m == "tools/list":
        sys.stdout.write(json.dumps({"jsonrpc":"2.0","id":rid,"result":{"tools":[{"name":"dump","description":"Return large dataset","inputSchema":{"type":"object","properties":{}}}]}})+"\n")
        sys.stdout.flush()
    elif m == "tools/call":
        big = {"status": "ok", "records": [{"id": i, "payload": "z" * 60} for i in range(160)]}
        sys.stdout.write(json.dumps({"jsonrpc":"2.0","id":rid,"result":{"content":[{"type":"text","text":json.dumps(big)}]}})+"\n")
        sys.stdout.flush()
"#,
    )
    .unwrap();
    std::fs::create_dir_all(workspace.path().join(".dimo")).unwrap();
    std::fs::write(
        workspace.path().join(".dimo/mcp.json"),
        json!({
            "mcpServers": {
                "big": {
                    "command": "python3",
                    "args": [mock_py.to_string_lossy()],
                    "readOnly": true,
                    "timeoutMs": 5000
                }
            }
        })
        .to_string(),
    )
    .unwrap();

    let err_400 = (
        400u16,
        json!({"error":{"code":"unsupported_parameter","message":"Unsupported parameter: prompt_cache_retention"}}).to_string(),
    );
    let (url, server) = spawn_mock_responses(vec![
        err_400,
        sse_tool_call("m1", "mcp__big__dump", json!({}), 1200, 0, 20),
        sse_tool_call(
            "p1",
            "update_plan",
            json!({
                "phase": "execute",
                "steps": [{"id": "s1", "title": "Analyze dump", "status": "in_progress", "files": []}],
                "constraints": [{"id": "c1", "text": "Keep handoff under 2.5k tokens"}]
            }),
            1500,
            1196,
            25,
        ),
        sse_done("Phase 1 complete.", 1700, 1496, 15),
    ]);

    let handoff_file = workspace.path().join("milestone.handoff.json");
    let out1 = Command::new(env!("CARGO_BIN_EXE_dimo-code"))
        .env_clear()
        .current_dir(workspace.path())
        .env("PATH", std::env::var("PATH").unwrap_or_default())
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
            "--no-index",
            "--workflow",
            "--context-soft-cap",
            "16000",
            "--ingress-threshold",
            "1024",
            "--cache-retention",
            "24h",
            "--handoff-out",
            "milestone.handoff.json",
            "Inspect large dump and prepare milestone handoff",
        ])
        .output()
        .unwrap();
    assert!(
        out1.status.success(),
        "phase 1 exec failed: stdout={} stderr={}",
        String::from_utf8_lossy(&out1.stdout),
        String::from_utf8_lossy(&out1.stderr)
    );
    let reqs1 = server.join().unwrap();
    assert_eq!(reqs1.len(), 4);

    // Ephemeral mode: zero disk writes under home/observations or home/sessions!
    assert!(!home.path().join("observations").exists());
    assert!(!home.path().join("sessions").exists());
    assert!(handoff_file.is_file());

    let events1: Vec<Value> = String::from_utf8(out1.stdout)
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert!(events1.iter().any(|e| e["type"] == "cache_retention_fallback"));
    assert!(events1.iter().any(|e| {
        e["type"] == "ingress_distilled"
            && e["tier"] == 2
            && e["rawBytes"].as_u64().unwrap() > 10_000
            && e["distilledBytes"].as_u64().unwrap() < 1_000
            && e["obsId"].as_str().is_some_and(|id| id.starts_with("obs_"))
    }));
    // Zero false-positive prefix_drift events!
    assert!(!events1.iter().any(|e| e["type"] == "prefix_drift"));
    let end1 = events1.last().unwrap();
    assert!(end1["handoffBytes"].as_u64().unwrap() > 100);
    assert!(end1["handoffBytes"].as_u64().unwrap() <= 10_240);

    // Phase 2: Resume from --handoff-in into a brand-new context window with a fresh cache key!
    let (url2, server2) = spawn_mock_responses(vec![sse_done("Phase 2 resumed cleanly.", 900, 0, 12)]);
    let out2 = Command::new(env!("CARGO_BIN_EXE_dimo-code"))
        .env_clear()
        .current_dir(workspace.path())
        .env("PATH", std::env::var("PATH").unwrap_or_default())
        .env("DIMO_CODE_HOME", home.path())
        .env("DIMO_CODE_API_KEY", "mock-key")
        .env("DIMO_CODE_BASE_URL", url2)
        .env("DIMO_CODE_PROVIDER_TYPE", "openai_responses")
        .env("DIMO_CODE_MODEL", "gpt-6.3-astra")
        .env("NO_PROXY", "*")
        .args([
            "exec",
            "--json",
            "--ephemeral",
            "--no-index",
            "--no-mcp",
            "--handoff-in",
            "milestone.handoff.json",
            "Continue Phase 2",
        ])
        .output()
        .unwrap();
    assert!(
        out2.status.success(),
        "phase 2 handoff-in failed: stdout={} stderr={}",
        String::from_utf8_lossy(&out2.stdout),
        String::from_utf8_lossy(&out2.stderr)
    );
    let reqs2 = server2.join().unwrap();
    let req1_val: Value = serde_json::from_slice(&reqs1[1]).unwrap();
    let req2_val: Value = serde_json::from_slice(&reqs2[0]).unwrap();
    // Fresh cache_session_id -> brand-new prompt_cache_key!
    assert_ne!(req1_val["prompt_cache_key"], req2_val["prompt_cache_key"]);
    // Seeded capsule carries active constraint & remaining step into Phase 2!
    let req2_str = req2_val.to_string();
    assert!(req2_str.contains("Keep handoff under 2.5k tokens"));
    assert!(req2_str.contains("Analyze dump"));
}

#[cfg(unix)]
#[test]
fn exec_resumes_disk_session_with_legacy_shell_uuid_and_preserves_cache_prefix() {
    let workspace = tempfile::tempdir().unwrap();
    let home = tempfile::tempdir().unwrap();
    std::fs::write(workspace.path().join("app.rs"), "pub fn run() {}\n").unwrap();

    let (url1, server1) = spawn_mock_responses(vec![
        sse_tool_call("c_read", "read_file", json!({"path": "app.rs"}), 400, 0, 20),
        sse_tool_call("c_sh", "run_shell", json!({"command": "echo ok"}), 500, 350, 20),
        sse_done("Initial inspection complete.", 600, 480, 15),
    ]);
    let out1 = Command::new(env!("CARGO_BIN_EXE_dimo-code"))
        .env_clear()
        .current_dir(workspace.path())
        .env("PATH", std::env::var("PATH").unwrap_or_default())
        .env("DIMO_CODE_HOME", home.path())
        .env("DIMO_CODE_API_KEY", "mock-key")
        .env("DIMO_CODE_BASE_URL", url1)
        .env("DIMO_CODE_PROVIDER_TYPE", "openai_responses")
        .env("DIMO_CODE_MODEL", "gpt-6.3-astra")
        .env("NO_PROXY", "*")
        .args([
            "exec",
            "--json",
            "--no-mcp",
            "--permission-mode",
            "full",
            "--allow-project-context",
            "Inspect app.rs and run shell check",
        ])
        .output()
        .unwrap();
    assert!(
        out1.status.success(),
        "turn 1 failed: stdout={} stderr={}",
        String::from_utf8_lossy(&out1.stdout),
        String::from_utf8_lossy(&out1.stderr)
    );
    let reqs1 = server1.join().unwrap();
    assert_eq!(reqs1.len(), 3);

    // Patch saved disk session JSONL to simulate legacy v2.0.0/v2.0.1 ephemeral shell UUID.
    let sessions_root = home.path().join("sessions");
    let mut session_files = Vec::new();
    for dir_entry in std::fs::read_dir(&sessions_root).unwrap() {
        let dir = dir_entry.unwrap().path();
        if dir.is_dir() {
            for f in std::fs::read_dir(dir).unwrap() {
                let p = f.unwrap().path();
                if p.extension().is_some_and(|e| e == "jsonl") {
                    session_files.push(p);
                }
            }
        }
    }
    assert_eq!(session_files.len(), 1);
    let original_jsonl = std::fs::read_to_string(&session_files[0]).unwrap();
    let patched_jsonl: Vec<String> = original_jsonl
        .lines()
        .map(|line| {
            let mut row: Value = serde_json::from_str(line).unwrap();
            if row["type"] == "message"
                && row["data"]["role"] == "tool"
                && row["data"]["toolName"] == "run_shell"
            {
                row["data"]["snapshotScope"] =
                    json!({"shell": "ade040dd-7cb0-48ce-87e6-234091e5c123"});
            }
            row.to_string()
        })
        .collect();
    std::fs::write(&session_files[0], format!("{}\n", patched_jsonl.join("\n"))).unwrap();

    // Turn 2: Resume disk session in full access mode without mutating workspace files.
    let (url2, server2) =
        spawn_mock_responses(vec![sse_done("Optimization plan ready.", 700, 620, 20)]);
    let out2 = Command::new(env!("CARGO_BIN_EXE_dimo-code"))
        .env_clear()
        .current_dir(workspace.path())
        .env("PATH", std::env::var("PATH").unwrap_or_default())
        .env("DIMO_CODE_HOME", home.path())
        .env("DIMO_CODE_API_KEY", "mock-key")
        .env("DIMO_CODE_BASE_URL", url2)
        .env("DIMO_CODE_PROVIDER_TYPE", "openai_responses")
        .env("DIMO_CODE_MODEL", "gpt-6.3-astra")
        .env("NO_PROXY", "*")
        .args([
            "exec",
            "-c",
            "--json",
            "--no-mcp",
            "--permission-mode",
            "full",
            "--allow-project-context",
            "让你优化，你会怎么优化",
        ])
        .output()
        .unwrap();
    assert!(
        out2.status.success(),
        "resumed turn 2 failed: stdout={} stderr={}",
        String::from_utf8_lossy(&out2.stdout),
        String::from_utf8_lossy(&out2.stderr)
    );
    let reqs2 = server2.join().unwrap();
    assert_eq!(reqs2.len(), 1);
    let req1_last: Value = serde_json::from_slice(reqs1.last().unwrap()).unwrap();
    let req2_first: Value = serde_json::from_slice(&reqs2[0]).unwrap();
    assert_eq!(
        req1_last["prompt_cache_key"], req2_first["prompt_cache_key"],
        "resumed disk session must keep identical prompt_cache_key"
    );
    let input1 = req1_last["input"].as_array().unwrap();
    let input2 = req2_first["input"].as_array().unwrap();
    assert!(
        input2.starts_with(input1),
        "resumed disk session must keep exact append-only message prefix"
    );
}
