use serde_json::{Value, json};
use std::{
    io::{Read, Write},
    net::TcpListener,
    process::{Command, Output},
    thread,
    time::{Duration, Instant},
};
use tempfile::TempDir;

fn cli(d: &TempDir) -> Command {
    let mut c = Command::new(env!("CARGO_BIN_EXE_dimo-code"));
    c.env_clear()
        .current_dir(d.path())
        .env("DIMO_CODE_HOME", d.path())
        .env("NO_PROXY", "*");
    c
}

fn exchange(d: &TempDir, kind: &str, frames: &[Value], args: &[&str]) -> (Output, String) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let url = format!("http://{}/v1", listener.local_addr().unwrap());
    let body = frames
        .iter()
        .map(|v| format!("data: {v}\r\n\r\n"))
        .collect::<String>();
    let server = thread::spawn(move || {
        let start = Instant::now();
        let mut s = loop {
            if let Ok((s, _)) = listener.accept() {
                break s;
            }
            assert!(start.elapsed() < Duration::from_secs(8));
            thread::sleep(Duration::from_millis(5));
        };
        s.set_nonblocking(false).unwrap();
        s.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        let mut data = vec![];
        let mut buf = [0; 4096];
        loop {
            let n = s.read(&mut buf).unwrap();
            assert_ne!(n, 0);
            data.extend_from_slice(&buf[..n]);
            if let Some(i) = data.windows(4).position(|w| w == b"\r\n\r\n")
                && serde_json::from_slice::<Value>(&data[i + 4..]).is_ok()
            {
                break;
            }
        }
        write!(s,"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",body.len(),body).unwrap();
        String::from_utf8(data).unwrap()
    });
    let out = cli(d)
        .env("DIMO_CODE_API_KEY", "fixture-key")
        .env("DIMO_CODE_BASE_URL", url)
        .env("DIMO_CODE_PROVIDER_TYPE", kind)
        .args(args)
        .args(["-m", "byok:env:demo", "你好"])
        .output()
        .unwrap();
    (out, server.join().unwrap())
}

#[test]
fn config_redacts_credentials() {
    let d = tempfile::tempdir().unwrap();
    std::fs::write(d.path().join("cli-config.json"),json!({"providers":[{"id":"local","type":"anthropic","apiKey":"secret-key","headers":{"x-api-key":"secret-header"},"requestDefaults":{"secret":1}}]}).to_string()).unwrap();
    let o = cli(&d).args(["config", "show"]).output().unwrap();
    assert!(o.status.success());
    assert!(!String::from_utf8_lossy(&o.stdout).contains("secret"));
    assert_eq!(
        serde_json::from_slice::<Value>(&o.stdout).unwrap()["providers"][0]["configured"],
        true
    );
}

#[test]
fn protocols_and_usage() {
    let d = tempfile::tempdir().unwrap();
    for (kind, path, auth, frames) in [
        (
            "openai_responses",
            "responses",
            "authorization: Bearer",
            vec![
                json!({"type":"response.output_text.delta","delta":"答"}),
                json!({"type":"response.completed","response":{"usage":{"input_tokens":7,"input_tokens_details":{"cached_tokens":2},"output_tokens":3}}}),
            ],
        ),
        (
            "openai_compatible",
            "chat/completions",
            "authorization: Bearer",
            vec![
                json!({"choices":[{"delta":{"content":"答"},"finish_reason":"stop"}]}),
                json!({"choices":[],"usage":{"prompt_tokens":7,"prompt_cache_hit_tokens":2,"completion_tokens":3}}),
            ],
        ),
        (
            "anthropic",
            "messages",
            "x-api-key:",
            vec![
                json!({"type":"message_start","message":{"usage":{"input_tokens":4,"cache_creation_input_tokens":1,"cache_read_input_tokens":2}}}),
                json!({"type":"content_block_delta","delta":{"text":"答"}}),
                json!({"type":"message_delta","usage":{"output_tokens":3}}),
                json!({"type":"message_stop"}),
            ],
        ),
        (
            "gemini_ai_studio",
            "models/demo:streamGenerateContent?alt=sse",
            "x-goog-api-key:",
            vec![
                json!({"candidates":[{"content":{"parts":[{"text":"答"}]},"finishReason":"STOP"}],"usageMetadata":{"promptTokenCount":7,"cachedContentTokenCount":2,"candidatesTokenCount":3}}),
            ],
        ),
    ] {
        let (o, req) = exchange(&d, kind, &frames, &["--no-session", "--mode", "json"]);
        assert!(o.status.success(), "{kind}: {o:?}");
        assert!(req.starts_with(&format!("POST /v1/{path} ")));
        assert!(req.contains(&format!("{auth} fixture-key")));
        assert!(req.contains("你好"));
        let events: Vec<Value> = String::from_utf8(o.stdout)
            .unwrap()
            .lines()
            .map(|s| serde_json::from_str(s).unwrap())
            .collect();
        assert_eq!(events[2]["type"], "text_delta");
        let end = events.last().unwrap();
        assert_eq!(end["type"], "turn_end");
        assert_eq!(end["text"], "答");
        assert_eq!(
            end["usage"],
            json!({"inputTokens":7,"cachedTokens":2,"outputTokens":3})
        );
    }
    assert!(!d.path().join("sessions").exists());
}

#[test]
fn truncated_or_tool_stream_is_not_published() {
    let d = tempfile::tempdir().unwrap();
    for last in [
        json!({"type":"ping"}),
        json!({"type":"response.output_item.added","item":{"type":"function_call"}}),
        json!({"type":"error","error":{"message":"fixture-key"}}),
    ] {
        let (o, _) = exchange(
            &d,
            "openai_responses",
            &[
                json!({"type":"response.output_text.delta","delta":"partial"}),
                last,
            ],
            &["-p"],
        );
        assert_eq!(o.status.code(), Some(1));
        assert!(!String::from_utf8_lossy(&o.stderr).contains("fixture-key"));
        assert!(!d.path().join("sessions").exists());
    }
}

#[test]
fn continuation_branches_after_compaction() {
    let d = tempfile::tempdir().unwrap();
    let frames = [
        json!({"type":"response.completed","response":{"output":[{"type":"message","content":[{"type":"output_text","text":"original"}]}]}}),
    ];
    let (o, _) = exchange(&d, "openai_responses", &frames, &["-p"]);
    assert!(o.status.success());
    let list =
        || String::from_utf8(cli(&d).args(["sessions", "list"]).output().unwrap().stdout).unwrap();
    let ids = list();
    let id = ids.trim();
    assert!(!id.is_empty());
    let path = std::fs::read_dir(d.path().join("sessions"))
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path()
        .join(format!("{id}.jsonl"));
    writeln!(
        std::fs::OpenOptions::new()
            .append(true)
            .open(&path)
            .unwrap(),
        "{}",
        json!({"type":"compaction","data":{"messages":[{"role":"user","content":"摘要"}]}})
    )
    .unwrap();
    let before = std::fs::read(&path).unwrap();
    let (o, req) = exchange(&d, "openai_responses", &frames, &["-p", "-r", &id[..8]]);
    assert!(o.status.success());
    assert!(req.contains("摘要") && !req.contains("original"));
    assert_eq!(list().lines().count(), 2);
    assert_eq!(before, std::fs::read(path).unwrap());
}
