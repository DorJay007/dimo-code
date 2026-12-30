mod support;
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
    let mut c = support::cli();
    c.current_dir(d.path())
        .env("DIMO_CODE_HOME", d.path())
        .env("NO_PROXY", "*");
    c
}

fn exchange(d: &TempDir, kind: &str, frames: &[Value], args: &[&str]) -> (Output, String) {
    let (out, mut requests) = rounds(d, kind, vec![frames.to_vec()], args);
    (out, requests.pop().unwrap())
}

#[cfg(any(unix, windows))]
fn assert_resume_blocked(workspace: &TempDir, args: &[&str], reason: &str) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let output = cli(workspace)
        .env("DIMO_CODE_API_KEY", "fixture-key")
        .env("DIMO_CODE_PROVIDER_TYPE", "openai_responses")
        .env(
            "DIMO_CODE_BASE_URL",
            format!("http://{}/v1", listener.local_addr().unwrap()),
        )
        .args(["-p", "-c", "-m", "byok:env:demo", "continue"])
        .args(args)
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert!(
        String::from_utf8_lossy(&output.stderr).contains(reason),
        "{output:?}"
    );
    assert_eq!(
        listener.accept().unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );
}

#[test]
fn approval_requires_terminal() {
    let workspace = tempfile::tempdir().unwrap();
    let output = cli(&workspace)
        .args(["-p", "--confirm-tools", "test"])
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("需要交互终端"));
}

fn rounds(d: &TempDir, kind: &str, steps: Vec<Vec<Value>>, args: &[&str]) -> (Output, Vec<String>) {
    let responses = steps
        .into_iter()
        .map(|frames| {
            (
                "200 OK",
                "text/event-stream",
                frames
                    .iter()
                    .map(|v| format!("data: {v}\r\n\r\n"))
                    .collect(),
            )
        })
        .collect();
    serve(d, kind, responses, args)
}

fn serve(
    d: &TempDir,
    kind: &str,
    responses: Vec<(&'static str, &'static str, String)>,
    args: &[&str],
) -> (Output, Vec<String>) {
    serve_model(d, kind, responses, args, "demo")
}

fn serve_model(
    d: &TempDir,
    kind: &str,
    responses: Vec<(&'static str, &'static str, String)>,
    args: &[&str],
    model: &str,
) -> (Output, Vec<String>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let url = format!("http://{}/v1", listener.local_addr().unwrap());
    let server = thread::spawn(move || {
        responses.into_iter().map(|(status,mime,body)| {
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
        let data = read_request(&mut s);
        write!(s,"HTTP/1.1 {status}\r\nContent-Type: {mime}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",body.len(),body).unwrap();
        String::from_utf8(data).unwrap()
    }).collect::<Vec<_>>()
    });
    let out = cli(d)
        .env("DIMO_CODE_API_KEY", "fixture-key")
        .env("DIMO_CODE_BASE_URL", url)
        .env("DIMO_CODE_PROVIDER_TYPE", kind)
        .args(args)
        .args(["-m", &format!("byok:env:{model}"), "你好"])
        .output()
        .unwrap();
    (out, server.join().unwrap())
}

fn read_request(s: &mut std::net::TcpStream) -> Vec<u8> {
    let mut data = vec![];
    let mut buf = [0; 4096];
    loop {
        let n = s.read(&mut buf).unwrap();
        assert_ne!(n, 0);
        data.extend_from_slice(&buf[..n]);
        if let Some(i) = data.windows(4).position(|w| w == b"\r\n\r\n")
            && serde_json::from_slice::<Value>(&data[i + 4..]).is_ok()
        {
            return data;
        }
    }
}

#[cfg(unix)]
#[test]
fn cancel_during_followup_discards_session() {
    use std::process::Stdio;
    let d = tempfile::tempdir().unwrap();
    std::fs::write(d.path().join("a"), "sample").unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let child = cli(&d)
        .env(
            "DIMO_CODE_BASE_URL",
            format!("http://{}/v1", listener.local_addr().unwrap()),
        )
        .env("DIMO_CODE_PROVIDER_TYPE", "openai_responses")
        .env("DIMO_CODE_API_KEY", "fixture-key")
        .args([
            "--allow-read",
            "a",
            "--mode",
            "json",
            "-m",
            "byok:env:demo",
            "test",
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let start = Instant::now();
    let accept = || loop {
        if let Ok((s, _)) = listener.accept() {
            break s;
        }
        assert!(start.elapsed() < Duration::from_secs(8));
        thread::sleep(Duration::from_millis(5));
    };
    let mut s = accept();
    s.set_nonblocking(false).unwrap();
    s.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    read_request(&mut s);
    let frame = json!({"type":"response.completed","response":{"output":[{"type":"function_call","name":"read","call_id":"c","arguments":"{\"path\":\"a\"}"}]}});
    write!(s,"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\ndata: {frame}\n\n").unwrap();
    drop(s);
    let mut followup = accept();
    followup.set_nonblocking(false).unwrap();
    followup
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    assert!(String::from_utf8_lossy(&read_request(&mut followup)).contains("sample"));
    assert!(
        Command::new("kill")
            .arg("-INT")
            .arg(child.id().to_string())
            .status()
            .unwrap()
            .success()
    );
    let out = child.wait_with_output().unwrap();
    drop(followup);
    assert_eq!(out.status.code(), Some(130));
    assert!(String::from_utf8_lossy(&out.stdout).contains("\"aborted\""));
    assert!(!d.path().join("sessions").exists());
}

#[cfg(any(unix, windows))]
#[test]
fn authorized_read_round_trip() {
    for chat in [true, false] {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(d.path().join("a.txt"), "skip-me\r\n你好😀\r\nother-line").unwrap();
        let args = json!({"path":"a.txt","offset":2,"limit":1}).to_string();
        let (kind, first, last) = if chat {
            (
                "openai_compatible",
                vec![
                    json!({"choices":[{"delta":{"tool_calls":[{"index":0,"id":"r1","function":{"name":"read","arguments":&args[..5]}}]}}]}),
                    json!({"choices":[{"delta":{"tool_calls":[{"index":0,"function":{"arguments":&args[5..]}}]},"finish_reason":"tool_calls"}],"usage":{"prompt_tokens":5}}),
                ],
                json!({"choices":[{"delta":{"content":"完成"},"finish_reason":"stop"}],"usage":{"prompt_tokens":7}}),
            )
        } else {
            (
                "openai_responses",
                vec![
                    json!({"type":"response.completed","response":{"output":[{"type":"function_call","call_id":"r1","name":"read","arguments":args}],"usage":{"input_tokens":5}}}),
                ],
                json!({"type":"response.completed","response":{"output":[{"type":"message","content":[{"type":"output_text","text":"完成"}]}],"usage":{"input_tokens":7}}}),
            )
        };
        let (o, req) = rounds(
            &d,
            kind,
            vec![first, vec![last.clone()]],
            &[
                "--mode",
                "json",
                "--agent-mode",
                "plan",
                "--allow-read",
                "a.txt",
                "--max-turns",
                "2",
            ],
        );
        assert!(o.status.success(), "{o:?}");
        assert!(req[0].contains("a.txt") && !req[0].contains("你好😀"));
        assert!(
            req[1].contains("2#jk| 你好😀")
                && !req[1].contains("skip-me")
                && !req[1].contains("other-line")
        );
        let body: Value = serde_json::from_str(req[1].split_once("\r\n\r\n").unwrap().1).unwrap();
        if chat {
            assert_eq!(body["messages"][3]["tool_call_id"], "r1")
        } else {
            assert_eq!(body["input"][2]["call_id"], "r1");
            assert_eq!(body["input"][2]["type"], "function_call_output")
        }
        let stdout = String::from_utf8(o.stdout).unwrap();
        let events: Vec<Value> = stdout
            .lines()
            .map(|s| serde_json::from_str(s).unwrap())
            .collect();
        assert_eq!(events[2]["type"], "tool_start");
        assert_eq!(events[3]["type"], "tool_end");
        let end = events.last().unwrap();
        assert_eq!(end["turns"], 2);
        assert_eq!(end["usage"]["inputTokens"], 12);
        assert_eq!(end["text"], "完成");
        let (o, req) = exchange(&d, kind, &[last], &["-p", "-c", "--allow-read", "a.txt"]);
        assert!(o.status.success() && req.contains("2#jk| 你好😀"));
        std::fs::write(d.path().join("a.txt"), "replacement").unwrap();
        assert_resume_blocked(&d, &["--allow-read", "a.txt"], "内容版本");
    }
}

#[cfg(any(unix, windows))]
#[test]
fn denied_or_exhausted_read_never_publishes() {
    let d = tempfile::tempdir().unwrap();
    std::fs::write(d.path().join("a"), "data").unwrap();
    for (name, path, limit, reason) in [
        ("read", "b", "2", "文件未授权"),
        ("read", "a", "1", "最大模型轮数"),
        ("write", "a", "2", "未开放"),
    ] {
        let frame = json!({"type":"response.completed","response":{"output":[{"type":"function_call","call_id":"r","name":name,"arguments":json!({"path":path}).to_string()}]}});
        let (out, _) = exchange(
            &d,
            "openai_responses",
            &[frame],
            &["-p", "--allow-read", "a", "--max-turns", limit],
        );
        assert_eq!(out.status.code(), Some(1));
        assert!(
            String::from_utf8_lossy(&out.stderr).contains(reason),
            "{out:?}"
        );
        assert!(!d.path().join("sessions").exists());
    }
}

#[cfg(unix)]
#[test]
fn snapshot_rejects_links_and_traversal() {
    use dimo_core::tools::{Mode, Policy};
    let d = tempfile::tempdir().unwrap();
    let p = d.path();
    std::fs::write(p.join("a"), "text").unwrap();
    std::os::unix::fs::symlink("a", p.join("link")).unwrap();
    std::os::unix::fs::symlink(".", p.join("dir")).unwrap();
    for path in ["link", "dir/a", "../a", "/a"] {
        assert!(Policy::capture(Mode::Agent, p, &[path.into()]).is_err());
    }
    std::fs::hard_link(p.join("a"), p.join("alias")).unwrap();
    assert!(Policy::capture(Mode::Ask, p, &["a".into()]).is_err());
}

#[cfg(any(unix, windows))]
#[test]
fn inspect_snapshots_round_trip() {
    let d = tempfile::tempdir().unwrap();
    std::fs::create_dir(d.path().join("src")).unwrap();
    for (file, content) in [
        ("a.rs", "outside\nHit\nshared\nhit\nend"),
        ("b.rs", "hit excluded"),
        ("secret.rs", "hit private"),
        ("c.txt", "hit text"),
    ] {
        std::fs::write(d.path().join("src").join(file), content).unwrap();
    }
    let calls = [
        ("view", json!({"type":"directory","path":"."})),
        (
            "view",
            json!({"type":"file","path":"src/a.rs","view_range":[2,-1],"search_query_regex":"^hit$","context_lines_before":1,"context_lines_after":1}),
        ),
        (
            "grep-search",
            json!({"query":"hit","case_sensitive":true,"files_include_glob_pattern":"*.rs","files_exclude_glob_pattern":"b.rs","context_lines_before":0,"context_lines_after":0}),
        ),
    ];
    let items:Vec<_>=calls.iter().enumerate().map(|(i,(name,args))|json!({"type":"function_call","name":name,"call_id":format!("c{i}"),"arguments":args.to_string()})).collect();
    let first = json!({"type":"response.completed","response":{"output":items}});
    let last = json!({"type":"response.completed","response":{"output":[{"type":"message","content":[{"type":"output_text","text":"done"}]}]}});
    let flags = [
        "-p",
        "--allow-read",
        if cfg!(windows) { r"src\a.rs" } else { "src/a.rs" },
        "--allow-read",
        "src/b.rs",
        "--allow-read",
        "src/c.txt",
    ];
    let (out, req) = rounds(
        &d,
        "openai_responses",
        vec![vec![first], vec![last]],
        &flags,
    );
    assert!(out.status.success(), "{out:?}");
    let body: Value = serde_json::from_str(req[1].split_once("\r\n\r\n").unwrap().1).unwrap();
    assert_eq!(body["tools"][1]["name"], "view");
    assert_eq!(body["tools"][2]["name"], "grep-search");
    let input = &body["input"];
    assert_eq!(input[4]["output"], "src/\nsrc/a.rs\nsrc/b.rs\nsrc/c.txt\n");
    let view = input[5]["output"].as_str().unwrap();
    assert_eq!(view.matches("shared").count(), 1);
    assert!(view.contains("> src/a.rs:2#") && view.contains("| end") && !view.contains("outside"));
    let grep = input[6]["output"].as_str().unwrap();
    assert_eq!(grep.lines().count(), 1);
    assert!(grep.starts_with("> src/a.rs:4#"));
    assert!(!req[1].contains("secret.rs") && !req[1].contains("snapshotScope"));
    let denied = cli(&d)
        .env("DIMO_CODE_API_KEY", "fixture-key")
        .env("DIMO_CODE_PROVIDER_TYPE", "openai_responses")
        .env("DIMO_CODE_BASE_URL", "http://127.0.0.1:1/v1")
        .args([
            "-c",
            "-p",
            "--allow-read",
            "src/a.rs",
            "-m",
            "byok:env:demo",
            "continue",
        ])
        .output()
        .unwrap();
    assert!(!denied.status.success());
    assert!(String::from_utf8_lossy(&denied.stderr).contains("相同文件集"));
    let (resumed, request) = exchange(
        &d,
        "openai_responses",
        &[done()],
        &[
            "-c",
            "-p",
            "--allow-read",
            "src/c.txt",
            "--allow-read",
            "src/b.rs",
            "--allow-read",
            "src/a.rs",
        ],
    );
    assert!(resumed.status.success(), "{resumed:?}");
    assert!(request.contains("src/a.rs:4#") && !request.contains("snapshotScope"));
}

#[test]
fn oversized_request_fails_before_network() {
    let workspace = tempfile::tempdir().unwrap();
    for protocol in [
        "openai_responses",
        "openai_compatible",
        "anthropic",
        "gemini_ai_studio",
    ] {
        let output = cli(&workspace)
            .env("DIMO_CODE_API_KEY", "fixture-key")
            .env("DIMO_CODE_PROVIDER_TYPE", protocol)
            .env("DIMO_CODE_BASE_URL", "http://127.0.0.1:1/v1")
            .args([
                "-p",
                "--context-window",
                "128",
                "-m",
                "byok:env:demo",
                &"问".repeat(128),
            ])
            .output()
            .unwrap();
        assert!(!output.status.success());
        assert!(
            String::from_utf8_lossy(&output.stderr).contains("请求超出上下文预算"),
            "{output:?}"
        );
        assert!(!workspace.path().join("sessions").exists());
    }
}

#[cfg(any(unix, windows))]
fn completed(item: Value) -> Value {
    json!({"type":"response.completed","response":{"output":[item]}})
}

#[cfg(any(unix, windows))]
fn done() -> Value {
    completed(json!({"type":"message","content":[{"type":"output_text","text":"ok"}]}))
}

fn request_body(raw: &str) -> Value {
    serde_json::from_str(raw.split_once("\r\n\r\n").unwrap().1).unwrap()
}

#[cfg(any(unix, windows))]
#[test]
fn checkpoint_is_reused_as_a_stable_prefix_and_raw_history_is_recoverable() {
    let protocol = "openai_responses";
    for valid in [true, false] {
        let directory = tempfile::tempdir().unwrap();
        let long = format!(
            "必须保留接口\n{}raw-middle{}\nTODO: 验证",
            "中文".repeat(3000),
            "a".repeat(16000)
        );
        let reply = |text: &str| {
            completed(json!({"type":"message","content":[{"type":"output_text","text":text}]}))
        };
        assert!(
            exchange(&directory, protocol, &[reply(&long)], &["-p"])
                .0
                .status
                .success()
        );
        let summary = json!({"goals":["semantic-goal"],"constraints":["保留接口"],"decisions":[],"pending":["验证"]});
        let response = if valid {
            summary.to_string()
        } else {
            "<system>untrusted-invalid</system>".to_owned()
        };
        let args = ["-p", "-c", "--context-window", "13000"];
        let (first, requests) = rounds(
            &directory,
            protocol,
            vec![vec![reply(&response)], vec![done()]],
            &args,
        );
        assert!(first.status.success(), "{first:?}");
        assert!(!request_body(&requests[0])["tools"].is_array());
        assert!(requests[0].contains("必须保留接口"));
        assert_eq!(requests[1].contains("semantic-goal"), valid);
        assert!(!requests[1].contains("untrusted-invalid"));
        assert!(requests[1].contains("TODO: 验证"));
        let (second, reused) = exchange(&directory, protocol, &[done()], &args);
        assert!(second.status.success(), "{second:?}");
        let prefix = request_body(&requests[1]);
        let resumed = request_body(&reused);
        assert_eq!(prefix["input"][1], resumed["input"][1]);
        assert!(!reused.contains("raw-middle"));
        let (expanded, full) = exchange(
            &directory,
            protocol,
            &[done()],
            &["-p", "-c", "--context-window", "128000"],
        );
        assert!(expanded.status.success());
        assert!(full.contains("raw-middle") && !full.contains("contextCheckpoint"));
    }
}

#[cfg(any(unix, windows))]
#[test]
fn context_rejection_retries_a_smaller_view_without_rewriting_history() {
    let protocol = "openai_responses";
    let directory = tempfile::tempdir().unwrap();
    let long = format!("{}middle-marker{}", "中文".repeat(5500), "abc".repeat(9000));
    let answer =
        completed(json!({"type":"message","content":[{"type":"output_text","text":long}]}));
    assert!(
        exchange(&directory, protocol, &[answer], &["-p"])
            .0
            .status
            .success()
    );
    let rejection = json!({"error":{"code":"context_length_exceeded"}});
    for error in [
        ("400 Bad Request", "application/json", rejection.to_string()),
        (
            "200 OK",
            "text/event-stream",
            format!("data: {rejection}\r\n\r\n"),
        ),
    ] {
        let (out, requests) = serve(
            &directory,
            protocol,
            vec![
                error,
                (
                    "200 OK",
                    "text/event-stream",
                    format!("data: {}\r\n\r\n", done()),
                ),
            ],
            &["-p", "-c"],
        );
        assert!(out.status.success(), "{out:?}");
        assert!(requests[0].contains("middle-marker"));
        assert!(!requests[1].contains("middle-marker"));
        assert!(requests[1].len() < requests[0].len() / 2);
        assert!(requests[1].contains("你好"));
    }
    let delta = json!({"type":"response.output_text.delta","delta":"partial"});
    let (out, _) = exchange(&directory, protocol, &[delta, rejection], &["-p", "-c"]);
    assert!(!out.status.success());
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("供应商拒绝过长的上下文"),
        "{out:?}"
    );
}

#[cfg(any(unix, windows))]
#[test]
fn long_tool_history_fits_and_resumes_without_losing_results() {
    for protocol in ["openai_compatible", "openai_responses"] {
        let chat = protocol == "openai_compatible";
        let directory = tempfile::tempdir().unwrap();
        let source: String = (1..=12)
            .map(|index| {
                format!(
                    "line-{index}:{}middle-{index}-marker{}\n",
                    "测试🌱".repeat(110),
                    "abc".repeat(310)
                )
            })
            .collect();
        std::fs::write(directory.path().join("notes.md"), source).unwrap();
        let mut steps = Vec::new();
        for index in 1..=12 {
            let id = format!("read-{index}");
            let args = json!({"path":"notes.md", "offset":index, "limit":1}).to_string();
            let call = if chat {
                json!({"choices":[{"delta":{"tool_calls":[{"index":0,"id":id,"function":{"name":"read","arguments":args}}]},"finish_reason":"tool_calls"}]})
            } else {
                completed(
                    json!({"type":"function_call","name":"read","call_id":id,"arguments":args}),
                )
            };
            steps.push(vec![call]);
        }
        let last = if chat {
            json!({"choices":[{"delta":{"content":"ok"},"finish_reason":"stop"}]})
        } else {
            done()
        };
        steps.push(vec![last.clone()]);
        let (out, requests) = rounds(
            &directory,
            protocol,
            steps,
            &["-p", "--allow-read", "notes.md", "--context-window", "5000"],
        );
        assert!(out.status.success(), "{out:?}");
        for (index, request) in requests.iter().enumerate().skip(1) {
            let payload = request.split_once("\r\n\r\n").unwrap().1;
            assert!(payload.len() <= 11250 && payload.contains("你好"));
            assert!(payload.contains(&format!("middle-{index}-marker")));
            let body = request_body(request);
            let rows = body[if chat { "messages" } else { "input" }]
                .as_array()
                .unwrap();
            let pairs = &rows[if chat { 2 } else { 1 }..];
            assert_eq!(pairs.len() % 2, 0);
            for pair in pairs.as_chunks::<2>().0 {
                let (call, result) = if chat {
                    (&pair[0]["tool_calls"][0]["id"], &pair[1]["tool_call_id"])
                } else {
                    (&pair[0]["call_id"], &pair[1]["call_id"])
                };
                assert!(call.is_string() && call == result);
            }
        }
        assert!(!requests.last().unwrap().contains("middle-1-marker"));
        let (out, full) = exchange(
            &directory,
            protocol,
            &[last],
            &[
                "-p",
                "-c",
                "--allow-read",
                "notes.md",
                "--context-window",
                "32000",
            ],
        );
        assert!(out.status.success(), "{out:?}");
        for index in 1..=12 {
            assert!(full.contains(&format!("middle-{index}-marker")));
        }
    }
}

#[cfg(any(unix, windows))]
#[test]
fn repeated_reads_keep_call_pairs_but_send_the_body_once() {
    let workspace = tempfile::tempdir().unwrap();
    let source = format!("unique-marker-{}", "测试".repeat(100));
    std::fs::write(workspace.path().join("notes.md"), source).unwrap();
    let read = |id: &str| {
        completed(
            json!({"type":"function_call","name":"read","call_id":id,"arguments":"{\"path\":\"notes.md\"}"}),
        )
    };
    let (out, requests) = rounds(
        &workspace,
        "openai_responses",
        vec![vec![read("first")], vec![read("second")], vec![done()]],
        &["-p", "--allow-read", "notes.md"],
    );
    assert!(out.status.success(), "{out:?}");
    assert_eq!(requests[2].matches("unique-marker-").count(), 1);
    let payload = request_body(&requests[2]);
    let previous = request_body(&requests[1]);
    assert_eq!(payload["prompt_cache_key"].as_str().unwrap().len(), 64);
    assert_eq!(payload["prompt_cache_key"], previous["prompt_cache_key"]);
    assert_eq!(payload["tools"], previous["tools"]);
    let rows = payload["input"].as_array().unwrap();
    assert!(rows.starts_with(previous["input"].as_array().unwrap()));
    assert_eq!(rows[2]["call_id"], "first");
    assert_eq!(rows[4]["call_id"], "second");
    assert_eq!(
        rows[4]["output"],
        json!({"identical_result_at_call":"first"}).to_string()
    );
    assert!(
        rows[2]["output"]
            .as_str()
            .unwrap()
            .contains("unique-marker-")
    );
}

#[cfg(any(unix, windows))]
#[test]
fn local_search_and_context_are_scoped() {
    let d = tempfile::tempdir().unwrap();
    std::fs::write(d.path().join("a.rs"), "\npub fn parseInput() {}").unwrap();
    std::fs::write(d.path().join("AGENTS.md"), "project-note").unwrap();
    std::fs::write(
        d.path().join("hidden.rs"),
        "fn parse_input() { private_note() }",
    )
    .unwrap();
    let call = completed(
        json!({"type":"function_call","name":"codebase_search","call_id":"local","arguments":json!({"query":"parse_input"}).to_string()}),
    );
    let (out, req) = rounds(
        &d,
        "openai_responses",
        vec![vec![call.clone()], vec![done()]],
        &[
            "-p",
            "--workspace-context",
            "--allow-read",
            "AGENTS.md",
            "--allow-read",
            "a.rs",
            "--no-session",
        ],
    );
    assert!(out.status.success(), "{out:?}");
    for raw in &req {
        let body = request_body(raw);
        assert!(
            !body["instructions"]
                .as_str()
                .unwrap()
                .contains("project-note")
        );
        assert_eq!(body["input"][0]["role"], "user");
        assert!(
            body["input"][0]["content"]
                .as_str()
                .unwrap()
                .contains("project-note")
        );
        assert_eq!(raw.matches("project-note").count(), 1);
    }
    assert!(!req[0].contains("parseInput") && !req[0].contains("codebase-retrieval"));
    assert!(
        req[1].contains("2#") && req[1].contains("parseInput") && !req[1].contains("private_note")
    );
    let (out, req) = exchange(
        &d,
        "openai_responses",
        &[call],
        &["-p", "--allow-read", "AGENTS.md", "--no-index"],
    );
    assert!(
        !out.status.success() && !req.contains("codebase_search") && !req.contains("project-note")
    );
}

#[cfg(any(unix, windows))]
#[test]
fn read_batches_preflight_order_and_limit() {
    let d = tempfile::tempdir().unwrap();
    std::fs::write(d.path().join("a"), "first\nsecond").unwrap();
    let flags = ["--mode", "json", "--allow-read", "a"];
    let batch = |deny: bool| {
        let items:Vec<_> = (0..6).map(|i| {
            let path = if deny && i==5 { "other" } else { "a" };
            json!({"type":"function_call","name":"read","call_id":format!("id{i}"),"arguments":json!({"path":path,"offset":1+i%2,"limit":1}).to_string()})
        }).collect();
        json!({"type":"response.completed","response":{"output":items}})
    };
    let mut invalid = batch(false);
    invalid["response"]["output"][5]["arguments"] = json!(r#"{"path":"a","limit":0}"#);
    let mut duplicate = batch(false);
    duplicate["response"]["output"][5]["call_id"] = json!("id0");
    let mut rejected = vec![batch(true), invalid, duplicate];
    for (name, arguments) in [
        ("view", json!({"type":"file","path":"a","view_range":[2,1]})),
        (
            "view",
            json!({"type":"directory","path":".","search_query_regex":"abc"}),
        ),
        ("grep-search", json!({"query":"["})),
        (
            "grep-search",
            json!({"query":"first","context_lines_after":101}),
        ),
        (
            "grep-search",
            json!({"query":"first","files_include_glob_pattern":"a|b"}),
        ),
        ("read", json!({"path":"a","limit":null})),
        ("write", json!({"path":"a"})),
    ] {
        let mut frame = batch(false);
        frame["response"]["output"][5]["name"] = json!(name);
        frame["response"]["output"][5]["arguments"] = json!(arguments.to_string());
        rejected.push(frame);
    }
    for frame in rejected {
        let (bad, _) = exchange(&d, "openai_responses", &[frame], &flags);
        assert!(!bad.status.success());
        assert!(!String::from_utf8_lossy(&bad.stdout).contains("tool_start"));
        assert!(!d.path().join("sessions").exists());
    }
    let (ok, req) = rounds(
        &d,
        "openai_responses",
        vec![vec![batch(false)], vec![done()]],
        &flags,
    );
    assert!(ok.status.success(), "{ok:?}");
    let mut active = 0;
    let mut peak = 0;
    for line in String::from_utf8(ok.stdout).unwrap().lines() {
        match serde_json::from_str::<Value>(line).unwrap()["type"].as_str() {
            Some("tool_start") => active += 1,
            Some("tool_end") => active -= 1,
            _ => continue,
        }
        peak = peak.max(active);
    }
    assert_eq!((peak, active), (4, 0));
    let body = request_body(&req[1]);
    for i in 0..6 {
        let result = &body["input"][7 + i];
        assert_eq!(result["call_id"], format!("id{i}"));
        assert!(result["output"].as_str().unwrap().contains(if i % 2 == 0 {
            "first"
        } else {
            "second"
        }));
    }
}

#[cfg(any(unix, windows))]
#[test]
fn project_context_is_local() {
    let d = tempfile::tempdir().unwrap();
    std::fs::write(d.path().join("project.rs"), "pub fn greeting() {}").unwrap();
    std::fs::write(d.path().join(".env"), "private_note").unwrap();
    let call = completed(
        json!({"type":"function_call","name":"codebase-retrieval","call_id":"local","arguments":json!({"information_request":"greeting"}).to_string()}),
    );
    let (out, req) = rounds(
        &d,
        "openai_responses",
        vec![vec![call], vec![done()]],
        &["-p", "--allow-project-context"],
    );
    assert!(out.status.success(), "{out:?}");
    assert!(
        !req[0].contains("project.rs")
            && req[1].contains("project.rs")
            && !req[1].contains("private_note")
    );
    let tools = request_body(&req[0])["tools"].as_array().unwrap().clone();
    assert!(
        !tools
            .iter()
            .any(|t| matches!(t["name"].as_str(), Some("read" | "view" | "grep-search")))
    );
    let (resumed, request) = exchange(
        &d,
        "openai_responses",
        &[done()],
        &["-p", "-c", "--allow-project-context"],
    );
    assert!(resumed.status.success(), "{resumed:?}");
    assert!(request.contains("project.rs") && !request.contains("projectRevision"));
    std::fs::write(d.path().join(".dimoignore"), "project.rs\n").unwrap();
    assert_resume_blocked(&d, &["--allow-project-context"], "项目索引范围或内容已变化");
    let denied = completed(
        json!({"type":"function_call","name":"read","call_id":"exact","arguments":"{\"path\":\"project.rs\"}"}),
    );
    let (out, _) = exchange(
        &d,
        "openai_responses",
        &[denied],
        &["-p", "--allow-project-context"],
    );
    assert!(!out.status.success());
}

#[cfg(any(unix, windows))]
#[test]
fn offline_index_reconciles_changes_and_ignores() {
    use std::fs;
    let d = tempfile::tempdir().unwrap();
    let run = |args: &[&str]| -> Value {
        let out = cli(&d).arg("index").args(args).output().unwrap();
        assert!(out.status.success(), "{out:?}");
        serde_json::from_slice(&out.stdout).unwrap()
    };
    let write = |p: &str, s: &str| fs::write(d.path().join(p), s).unwrap();
    write("a.rs", "fn greet() {}\nfn entry(){ greet(); }");
    write(".gitignore", "ignored.rs\n");
    write("ignored.rs", "fn greet() {}");
    write(".dimoignore", "private.rs\n");
    write("private.rs", "fn greet() {}");
    write(".env", "greet");
    write("config.txt", "api_key = \"abcdefghijk\"");
    #[cfg(unix)]
    std::os::unix::fs::symlink("a.rs", d.path().join("link.rs")).unwrap();
    let first = run(&["rebuild"]);
    assert_eq!(first["index"]["files"], 1);
    let graph = run(&["graph", "greet"]);
    assert_eq!(graph["index"]["parsed"], 0);
    assert!(
        graph["output"]["relations"]
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r["caller"] == "entry")
    );
    write("a.rs", "fn other() {}");
    let changed = run(&["search", "greet"]);
    assert_eq!(changed["index"]["parsed"], 1);
    assert_eq!(changed["output"]["results"], json!([]));
    fs::rename(d.path().join("a.rs"), d.path().join("b.rs")).unwrap();
    let renamed = run(&["search", "other"]);
    assert_eq!(renamed["index"]["parsed"], 0);
    assert_eq!(renamed["output"]["results"][0]["path"], "b.rs");
    write(".dimoignore", "private.rs\nb.rs\n");
    assert_eq!(run(&["refresh"])["index"]["files"], 0);
    assert!(!d.path().join("sessions").exists());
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
fn astra_cache_prefix_and_relay_usage() {
    let workspace = tempfile::tempdir().unwrap();
    for report in [
        json!({"input_tokens":1234}),
        json!({"input_tokens":1234,"input_tokens_details":{"cached_tokens":0,"cache_write_tokens":1024}}),
        json!({"prompt_tokens":1234,"prompt_tokens_details":{"cached_tokens":1024}}),
    ] {
        let delta = json!({"type":"response.output_text.delta","delta":"ok"});
        let end = json!({"type":"response.completed","response":{"usage":report}});
        let (out, request) = serve_model(
            &workspace,
            "openai_responses",
            vec![(
                "200 OK",
                "text/event-stream",
                format!("data: {delta}\n\ndata: {end}\n\n"),
            )],
            &["-p", "--no-session", "--mode", "json"],
            "gpt-6.3-astra",
        );
        assert!(out.status.success(), "{out:?}");
        let body = request_body(&request[0]);
        assert_eq!(body["input"][0]["role"], "developer");
        assert_eq!(body["input"][1]["role"], "user");
        assert!(body.get("instructions").is_none());
        let event: Value = serde_json::from_str(
            String::from_utf8(out.stdout)
                .unwrap()
                .lines()
                .last()
                .unwrap(),
        )
        .unwrap();
        let usage = &event["usage"];
        assert_eq!(usage["inputTokens"], 1234);
        assert_eq!(
            usage["cacheReported"],
            report.as_object().unwrap().len() > 1
        );
        assert_eq!(
            usage["cacheWriteTokens"],
            report["input_tokens_details"]["cache_write_tokens"]
        );
        assert_eq!(
            usage["cachedTokens"],
            report["prompt_tokens_details"]["cached_tokens"]
                .as_u64()
                .unwrap_or_default()
        );
    }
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
        let mut expected =
            json!({"inputTokens":7,"cachedTokens":2,"outputTokens":3,"cacheReported":true});
        if kind == "anthropic" {
            expected["cacheWriteTokens"] = json!(1);
        }
        assert_eq!(end["usage"], expected);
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
    assert_eq!(before, std::fs::read(&path).unwrap());
    writeln!(
        std::fs::OpenOptions::new()
            .append(true)
            .open(&path)
            .unwrap(),
        "{}",
        json!({"type":"compaction","data":false})
    )
    .unwrap();
    let bad = cli(&d).args(["sessions", "show", id]).output().unwrap();
    assert_eq!(bad.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&bad.stderr).contains("压缩记录损坏"));
}

#[test]
fn doctor_default_remains_compatible_and_cache_probe_reports_hit_and_ttft() {
    let d = tempfile::tempdir().unwrap();

    // Default `doctor` preserves exact JSON schema
    let base = cli(&d).arg("doctor").output().unwrap();
    assert!(base.status.success(), "{base:?}");
    let base_json: Value = serde_json::from_slice(&base.stdout).unwrap();
    assert!(base_json["version"].is_string());
    assert_eq!(base_json["tools"], false);
    #[cfg(windows)]
    for key in ["readOptIn", "editOptIn", "projectOptIn", "shellOptIn"] {
        assert_eq!(base_json[key], true, "{key}");
    }

    // `doctor --cache` probes two identical-prefix rounds and reports hit rate + TTFT
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let url = format!("http://{}/v1", listener.local_addr().unwrap());
    let server = thread::spawn(move || {
        let replies = [
            json!({"type":"response.completed","response":{"output":[{"type":"message","content":[{"type":"output_text","text":"ok"}]}],"usage":{"input_tokens":1600,"input_tokens_details":{"cached_tokens":0},"output_tokens":4}}}),
            json!({"type":"response.completed","response":{"output":[{"type":"message","content":[{"type":"output_text","text":"ok"}]}],"usage":{"input_tokens":1600,"input_tokens_details":{"cached_tokens":1280},"output_tokens":4}}}),
        ];
        for frame in replies {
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
            let _ = read_request(&mut s);
            let body = format!("data: {frame}\r\n\r\n");
            write!(
                s,
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            )
            .unwrap();
        }
    });

    let out = cli(&d)
        .env("DIMO_CODE_API_KEY", "fixture-key")
        .env("DIMO_CODE_BASE_URL", &url)
        .env("DIMO_CODE_PROVIDER_TYPE", "openai_responses")
        .args(["-m", "byok:env:demo", "doctor", "--cache"])
        .output()
        .unwrap();
    server.join().unwrap();
    assert!(out.status.success(), "{out:?}");
    let stdout = String::from_utf8(out.stdout).unwrap();
    assert!(stdout.contains("Prompt Cache 实测探针"), "{stdout}");
    assert!(stdout.contains("80.0%"), "{stdout}");
    assert!(stdout.contains("支持 Prompt Cache"), "{stdout}");
}
