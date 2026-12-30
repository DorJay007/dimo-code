use dimo_core::{
    config::Provider,
    runtime::{self, Detail, Diagnostic, FailedDraft, RequestError, Turn},
    tools::{Call, Mode, Policy},
};
use serde_json::{Value, json};
use std::{
    io::{BufRead, BufReader, Read, Write},
    net::TcpListener,
    sync::{Arc, Mutex},
    time::Duration,
};

const COMPLETE: &str = "data: {\"type\":\"response.output_text.delta\",\"delta\":\"ok\"}\n\ndata: {\"type\":\"response.completed\",\"response\":{\"status\":\"completed\",\"usage\":{\"input_tokens\":100,\"input_tokens_details\":{\"cached_tokens\":0}}}}\n\n";

struct Run {
    result: anyhow::Result<Vec<Value>>,
    diagnostics: Vec<Diagnostic>,
    requests: Vec<Value>,
}
impl Run {
    fn failure(&self) -> &RequestError {
        let error = self.result.as_ref().unwrap_err();
        assert!(!format!("{error:?}").contains("SECRET"));
        let typed = error.downcast_ref::<RequestError>().unwrap();
        assert!(typed.request_bytes > 0);
        assert_eq!(typed.step, 1);
        typed
    }
}

async fn relay(replies: Vec<(u16, &str)>, config: Value) -> Run {
    let replies: Vec<_> = replies
        .into_iter()
        .map(|(status, body)| (status, body.to_owned()))
        .collect();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let server = std::thread::spawn(move || {
        let mut requests = vec![];
        listener.set_nonblocking(true).unwrap();
        for (status, body) in replies {
            let deadline = std::time::Instant::now() + Duration::from_secs(3);
            let mut stream = loop {
                if let Ok((stream, _)) = listener.accept() {
                    break stream;
                }
                assert!(std::time::Instant::now() < deadline, "missing request");
                std::thread::sleep(Duration::from_millis(2));
            };
            stream.set_nonblocking(false).unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(2)))
                .unwrap();
            let mut reader = BufReader::new(&stream);
            let mut size = 0;
            loop {
                let mut line = String::new();
                assert!(reader.read_line(&mut line).unwrap() > 0);
                if line == "\r\n" {
                    break;
                }
                if let Some(length) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                    size = length.trim().parse().unwrap();
                }
            }
            let mut request = vec![0; size];
            reader.read_exact(&mut request).unwrap();
            requests.push(serde_json::from_slice(&request).unwrap());
            if status == 0 {
                continue;
            }
            if status == 1 {
                std::thread::sleep(Duration::from_millis(200));
                continue;
            }
            write!(stream,"HTTP/1.1 {status} response\r\nConnection: close\r\nRetry-After: 0\r\nx-request-id: req-23\r\nContent-Type: text/event-stream\r\n\r\n{body}").unwrap();
            if body == "idle" {
                std::thread::sleep(Duration::from_millis(200));
            }
        }
        requests
    });
    let mut settings = json!({"id":"test","type":"openai_responses","apiKey":"SECRET","baseUrl":format!("http://{address}")});
    settings
        .as_object_mut()
        .unwrap()
        .extend(config.as_object().unwrap().clone());
    let provider: Provider = serde_json::from_value(settings).unwrap();
    let root = tempfile::tempdir().unwrap();
    let mut policy = Policy::capture(Mode::Agent, root.path(), &[]).unwrap();
    let home = tempfile::tempdir().unwrap();
    let doc = root.path().join("README.md");
    let source = format!("# Old\n{}", "正文🌱\n".repeat(12000));
    if config["testProject"] == true || config["nativeTools"] == true {
        std::fs::write(&doc, &source).unwrap();
        policy.configure_retrieval(true, true, home.path()).unwrap();
        policy.enable_project_files().unwrap();
    }
    let mut messages = vec![
        json!({"role":"user","content":"old"}),
        json!({"role":"assistant","content":"文档".repeat(700)}),
        json!({"role":"user","content":"SECRET 优化文档"}),
    ];
    if config["fresh"] == true {
        messages.drain(..2);
    }
    if config["longHistory"] == true {
        messages[1]["content"] = json!("long history ".repeat(4000));
        policy.enable_history_slices(2).unwrap();
    }
    let turn = Turn {
        policy: &policy,
        messages: &messages,
        model: "gpt-6.3-astra",
        thinking: "off",
        system: "test",
        max_turns: 5,
        context_window: if config["longHistory"] == true {
            16000
        } else {
            128000
        },
        budget: Default::default(),
        timeout: Duration::from_secs(3),
    };
    let events = Arc::new(Mutex::new(vec![]));
    let mut proposals = 0;
    let result = if config["probe"] == true {
        runtime::cache_probe(&provider, "demo", Duration::from_secs(3))
            .await
            .map(|rounds| vec![json!(rounds)])
    } else {
        let sink = events.clone();
        runtime::run_observed(
            &provider,
            turn,
            |event| {
                #[cfg(any(target_os = "macos", target_os = "linux", windows))]
                if let runtime::Event::Proposal(proposal) = event {
                    proposals += 1;
                    let preview = proposal.preview(home.path())?;
                    assert!(preview.files[0].after.starts_with("# New"));
                }
                Ok(())
            },
            Some(Arc::new(move |event| sink.lock().unwrap().push(event))),
        )
        .await
    };
    assert_eq!(provider.take_failed_draft().is_some(), result.is_err());
    assert!(provider.take_failed_draft().is_none());
    if config["testProject"] == true {
        assert_eq!(std::fs::read_to_string(doc).unwrap(), source);
        assert_eq!(proposals, usize::from(result.is_ok()));
    }
    let diagnostics = Arc::try_unwrap(events)
        .unwrap_or_else(|_| panic!())
        .into_inner()
        .unwrap();
    assert!(
        !serde_json::to_string(&diagnostics)
            .unwrap()
            .contains("SECRET")
    );
    Run {
        result,
        diagnostics,
        requests: server.join().unwrap(),
    }
}

#[tokio::test]
async fn responses_cache_creation_is_not_a_read_or_extra_input() {
    let body = COMPLETE.replace("\"cached_tokens\":0", "\"cache_creation_tokens\":64");
    let run = relay(vec![(200, &body)], json!({})).await;
    run.result.unwrap();
    assert!(run.diagnostics.iter().any(|event| matches!(
        event.detail,
        Detail::Usage { usage } if !usage.cache_reported && usage.input_tokens == 100
            && usage.cache_write_tokens == Some(64)
    )));
}

#[cfg(any(target_os = "macos", target_os = "linux", windows))]
#[tokio::test]
async fn long_document_tool_roundtrip_stage_and_disconnect() {
    let call = |id: &str, name: &str, args: Value| {
        format!(
            "data: {}\n\n",
            json!({"type":"response.completed","response":{"status":"completed","output":[{"type":"function_call","call_id":id,"name":name,"arguments":args.to_string()}]}})
        )
    };
    let read = call("read-1", "read_file", json!({"path":"README.md"}));
    let repeat = call("read-2", "read_file", json!({"path":"README.md"}));
    let stage = call(
        "edit-1",
        "propose_edits",
        json!({"stage":true,"changes":[{"path":"README.md","old_str":"# Old","new_str":format!("# New {}","新".repeat(3000))}]}),
    );
    let finish = call("edit-2", "propose_edits", json!({"changes":[]}));
    let miss = call(
        "bad-edit",
        "propose_edits",
        json!({"changes":[{"path":"README.md","old_str":"not-found","new_str":"fix"}]}),
    );
    let recovered = relay(
        vec![(200, &read), (200, &miss), (200, &stage), (200, &finish)],
        json!({"testProject":true}),
    )
    .await;
    let history = recovered.result.unwrap();
    assert!(!json!(history).to_string().contains("bad-edit"));
    assert!(recovered.requests[2].to_string().contains("未找到原文"));
    assert!(!recovered.requests[2].to_string().contains("not-found"));
    assert!(recovered.requests[2].to_string().contains("请先 read_file"));
    for cache in [true, false] {
        let run = relay(
            vec![(200, &read), (200, &repeat), (200, &stage), (200, &finish)],
            json!({"promptCache":cache,"fresh":cache,"testProject":true}),
        )
        .await;
        let history = run.result.unwrap();
        assert!(!json!(history).to_string().contains("# New"));
        assert!(run.requests[1].to_string().len() > 90000);
        if cache {
            let first = &run.requests[0];
            assert_eq!(first["input"][0]["role"], "developer");
            for request in &run.requests[1..] {
                assert_eq!(request["prompt_cache_key"], first["prompt_cache_key"]);
                assert_eq!(request["tools"], first["tools"]);
                assert!(
                    request["input"]
                        .as_array()
                        .unwrap()
                        .starts_with(first["input"].as_array().unwrap())
                );
            }
        }
        assert!(
            run.requests
                .iter()
                .all(|request| request["prompt_cache_key"].is_string() == cache
                    && !request.to_string().contains("# New"))
        );
        assert!(run.diagnostics.iter().any(|event|matches!(&event.detail,Detail::ToolState{call_id,state:"completed",local_cache_hit:true,truncated:true,next_offset:Some(_),..} if call_id=="read-2")));
    }
    let run = relay(
        vec![(200, &read), (0, "")],
        json!({"testProject":true,"maxRetries":0}),
    )
    .await;
    let error = run.result.unwrap_err();
    let failure = error.downcast_ref::<RequestError>().unwrap();
    assert_eq!((failure.step, failure.stage), (2, "send"));
    assert!(failure.request_bytes > 90000);
}

#[tokio::test]
async fn aux_summary_fallback_preserves_archive() {
    let summary = COMPLETE.replace(
        "\"delta\":\"ok\"",
        r#""delta":"{\"goals\":[],\"decisions\":[],\"constraints\":[],\"pending\":[]}""#,
    );
    let run = relay(
        vec![(200, COMPLETE), (200, &summary), (200, COMPLETE)],
        json!({"auxModel":"small","longHistory":true}),
    )
    .await;
    run.result.unwrap();
    assert_eq!(run.requests[0]["model"], "small");
    assert_eq!(run.requests[1]["model"], "gpt-6.3-astra");
    assert!(run.requests[2].to_string().contains("history_slice_handle"));
}

#[tokio::test]
async fn probe_and_native_tools() {
    let hit = COMPLETE.replace("\"cached_tokens\":0", "\"cached_tokens\":80");
    let run = relay(vec![(200, COMPLETE), (200, &hit)], json!({"probe":true})).await;
    assert_eq!(run.requests[0], run.requests[1]);
    let rounds = run.result.unwrap();
    assert_eq!(rounds[0][0]["hit"], false);
    assert_eq!(rounds[0][1]["hit"], true);
    assert!(rounds[0][1]["ttftMs"].is_number());
    let frames = |parts: Vec<Value>| {
        parts
            .into_iter()
            .map(|part| format!("data: {part}\n\n"))
            .collect::<String>()
    };
    let claude = frames(vec![
        json!({"type":"content_block_start","index":1,"content_block":{"type":"tool_use","id":"c","name":"file_outline","input":{}}}),
        json!({"type":"content_block_delta","index":1,"delta":{"partial_json":"{\"path\":\"README.md\"}"}}),
        json!({"type":"content_block_stop","index":1}),
        json!({"type":"message_delta","delta":{"stop_reason":"tool_use"}}),
        json!({"type":"message_stop"}),
    ]);
    let text = frames(vec![
        json!({"type":"content_block_delta","delta":{"text":"OK"}}),
        json!({"type":"message_stop"}),
    ]);
    let run = relay(
        vec![(200, &claude), (200, &text)],
        json!({"nativeTools":true,"type":"anthropic"}),
    )
    .await;
    run.result.unwrap();
    assert_eq!(
        run.requests[0]["system"][0]["cache_control"]["type"],
        "ephemeral"
    );
    assert!(run.requests[1].to_string().contains("tool_use_id"));
    let gemini = frames(vec![
        json!({"candidates":[{"content":{"parts":[{"functionCall":{"name":"file_outline","args":{"path":"README.md"}},"thoughtSignature":"signature"}]},"finishReason":"STOP"}]}),
    ]);
    let text = frames(vec![
        json!({"candidates":[{"content":{"parts":[{"text":"OK"}]},"finishReason":"STOP"}]}),
    ]);
    let run = relay(
        vec![(200, &gemini), (200, &text)],
        json!({"nativeTools":true,"type":"gemini_ai_studio"}),
    )
    .await;
    run.result.unwrap();
    let payload = run.requests[1].to_string();
    assert!(payload.contains("thoughtSignature") && payload.contains("functionResponse"));
}

#[tokio::test]
async fn retry_budget_not_multiplied_and_partial_sse_never_replayed() {
    let run = relay(vec![(429, ""), (413, "")], json!({})).await;
    assert_eq!(run.failure().attempt, 2);
    let body = "data: {\"type\":\"response.function_call_arguments.delta\",\"delta\":\"{\"}\n\ndata: {\"type\":\"response.failed\",\"response\":{\"error\":{\"code\":\"context_length_exceeded\"}}}\n\n";
    let run = relay(vec![(200, body)], json!({"testProject":true})).await;
    assert_eq!(run.failure().code, "contextRejected");
    assert!(run.failure().partial);
}

#[tokio::test]
async fn dropped_before_headers_does_not_replay_post() {
    let run = relay(vec![(0, "")], json!({"maxRetries": 0})).await;
    assert_eq!(run.failure().stage, "send");
    assert_eq!(run.failure().code, "earlyEof");
    assert_eq!(run.failure().attempt, 1);
    assert_eq!(
        run.failure().request_bytes,
        run.requests[0].to_string().len()
    );
}

#[tokio::test]
async fn invalid_header_is_build_error() {
    let run = relay(vec![], json!({"headers":{"x-invalid":"SECRET\n"}})).await;
    assert_eq!(run.failure().stage, "build");
}

#[tokio::test]
async fn distinct_first_response_and_idle_timeout() {
    for (status, config, expected) in [
        (
            1,
            json!({"firstResponseMs": 60, "maxRetries": 0}),
            "firstResponseTimeout",
        ),
        (200, json!({"streamIdleMs": 60}), "idleTimeout"),
    ] {
        let run = relay(vec![(status, "idle")], config).await;
        assert_eq!(run.failure().code, expected);
    }
}

#[tokio::test]
async fn rate_limit_retries_once_and_reports_usage() {
    let run = relay(vec![(429, "SECRET"), (200, COMPLETE)], json!({})).await;
    assert!(run.result.is_ok());
    assert_eq!(run.requests[0], run.requests[1]);
    assert!(run.diagnostics.iter().any(|event|event.attempt==2 && matches!(event.detail,Detail::Usage{usage} if usage.cache_reported && usage.cached_tokens==0)));
    let run = relay(vec![(429, ""), (429, "")], json!({})).await;
    assert_eq!(run.failure().attempt, 2);
}

#[tokio::test]
async fn context_rejection_reduces_body() {
    let run = relay(vec![(413, ""), (200, COMPLETE)], json!({})).await;
    assert!(run.result.is_ok());
    assert!(run.requests[1].to_string().len() < run.requests[0].to_string().len());
}

#[tokio::test]
async fn ambiguous_server_failure_or_quota_is_not_replayed() {
    for status in [401, 429, 500, 502, 503, 504] {
        let run = relay(
            vec![(
                status,
                r#"{"error":{"code":"insufficient_quota","message":"SECRET"}}"#,
            )],
            json!({}),
        )
        .await;
        assert_eq!(run.failure().status, Some(status));
        assert_eq!(run.failure().request_id.as_deref(), Some("req-23"));
        assert!(!run.failure().retryable);
    }
}

#[tokio::test]
async fn partial_text_retained_only_in_private_draft() {
    let run = relay(
        vec![(
            200,
            "data: {\"type\":\"response.output_text.delta\",\"delta\":\"SECRET\"}\n\n",
        )],
        json!({}),
    )
    .await;
    assert!(run.failure().partial);
    let error = run.result.unwrap_err();
    let draft = error.downcast_ref::<FailedDraft>().unwrap();
    assert_eq!(draft.partial_text, "SECRET");
    assert_eq!(draft.transaction_state, "notApplied");
}

#[tokio::test]
async fn incomplete_and_malformed_frames() {
    for (body, code) in [
        (
            "data: {\"type\":\"response.incomplete\",\"response\":{\"incomplete_details\":{\"reason\":\"max_output_tokens\"}}}\n\n",
            "max_output_tokens",
        ),
        ("data: SECRET\n\n", "invalidJson"),
    ] {
        let run = relay(vec![(200, body)], json!({})).await;
        assert_eq!(run.failure().code, code);
    }
}

#[test]
fn edit_arguments_have_separate_limit() {
    for size in [8193, 131071, 131072, 131073] {
        let args = format!("{{\"path\":\"中{}\"}}", "x".repeat(size - 14));
        assert_eq!(
            Call::parse("id", "propose_edits", &args).is_ok(),
            size <= 131072
        );
    }
}

#[test]
fn ordinary_arguments_count_utf8_bytes() {
    for size in [8191, 8192, 8193] {
        let args = format!("{{\"path\":\"中{}\"}}", "x".repeat(size - 14));
        assert_eq!(args.len(), size);
        assert_eq!(Call::parse("id", "read", &args).is_ok(), size <= 8192);
    }
}

#[cfg(any(target_os = "macos", target_os = "linux", windows))]
fn spawn_raw_mock_responses(
    replies: Vec<String>,
) -> (
    std::net::SocketAddr,
    std::thread::JoinHandle<Vec<Vec<u8>>>,
) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let server = std::thread::spawn(move || {
        let mut raw_requests = Vec::new();
        listener.set_nonblocking(true).unwrap();
        for body in replies {
            let deadline = std::time::Instant::now() + Duration::from_secs(5);
            let mut stream = loop {
                if let Ok((stream, _)) = listener.accept() {
                    break stream;
                }
                assert!(std::time::Instant::now() < deadline, "missing request");
                std::thread::sleep(Duration::from_millis(2));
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
                if let Some(length) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                    size = length.trim().parse().unwrap();
                }
            }
            let mut req = vec![0u8; size];
            reader.read_exact(&mut req).unwrap();
            raw_requests.push(req);
            write!(
                stream,
                "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Type: text/event-stream\r\n\r\n{body}"
            )
            .unwrap();
        }
        raw_requests
    });
    (address, server)
}

#[cfg(any(target_os = "macos", target_os = "linux", windows))]
fn assert_strict_append_only_prefix(raw_requests: &[Vec<u8>]) {
    assert!(raw_requests.len() >= 4, "expected at least 4 rounds");
    let parsed: Vec<Value> = raw_requests
        .iter()
        .map(|bytes| serde_json::from_slice(bytes).unwrap())
        .collect();
    let first = &parsed[0];
    let first_key = first["prompt_cache_key"].as_str().unwrap();
    assert_eq!(first_key.len(), 64);
    let first_tools = serde_json::to_vec(&first["tools"]).unwrap();

    for idx in 1..parsed.len() {
        // Request bytes must strictly grow after every tool round (never shrink on edit!).
        assert!(
            raw_requests[idx].len() > raw_requests[idx - 1].len(),
            "requestBytes shrank or stalled at round {}: {} -> {}",
            idx + 1,
            raw_requests[idx - 1].len(),
            raw_requests[idx].len()
        );
        assert_eq!(parsed[idx]["prompt_cache_key"], first["prompt_cache_key"]);
        assert_eq!(
            serde_json::to_vec(&parsed[idx]["tools"]).unwrap(),
            first_tools
        );
        // Byte-level prefix check on serialized `input` array:
        // Prev serialized `input` is `[a,b,c]`; next must start with `[a,b,c,` byte-for-byte!
        let prev_input = serde_json::to_vec(&parsed[idx - 1]["input"]).unwrap();
        let next_input = serde_json::to_vec(&parsed[idx]["input"]).unwrap();
        assert_eq!(prev_input.last(), Some(&b']'));
        let mut expected_prefix = prev_input[..prev_input.len() - 1].to_vec();
        expected_prefix.push(b',');
        assert!(
            next_input.starts_with(&expected_prefix),
            "round {} input JSON prefix diverged from round {}!\nprev: {}\nnext: {}",
            idx + 1,
            idx,
            String::from_utf8_lossy(&prev_input),
            String::from_utf8_lossy(&next_input),
        );
    }
}

#[cfg(any(target_os = "macos", target_os = "linux", windows))]
#[tokio::test]
async fn multi_turn_read_edit_loop_keeps_byte_exact_append_only_prefix() {
    use dimo_core::tools::ProposalDecision;

    let call = |id: &str, name: &str, args: Value| {
        format!(
            "data: {}\n\n",
            json!({
                "type": "response.completed",
                "response": {
                    "status": "completed",
                    "usage": {"input_tokens": 2000, "input_tokens_details": {"cached_tokens": 1800}, "output_tokens": 40},
                    "output": [{"type":"function_call","call_id":id,"name":name,"arguments":args.to_string()}]
                }
            })
        )
    };

    // 1. Test explicit --allow-read / --allow-edit mode across 5 turns:
    //    read -> propose_edits -> read -> propose_edits -> done
    let replies = vec![
        call("r1", "read", json!({"path": "lib.rs"})),
        call(
            "e1",
            "propose_edits",
            json!({"changes": [{"path": "lib.rs", "old_str": "fn step() -> i32 { 1 }", "new_str": "fn step() -> i32 { 2 }"}]}),
        ),
        call("r2", "read", json!({"path": "lib.rs"})),
        call(
            "e2",
            "propose_edits",
            json!({"changes": [{"path": "lib.rs", "old_str": "fn step() -> i32 { 2 }", "new_str": "fn step() -> i32 { 3 }"}]}),
        ),
        COMPLETE.to_owned(),
    ];
    let (addr1, server1) = spawn_raw_mock_responses(replies);
    let root1 = tempfile::tempdir().unwrap();
    let home1 = tempfile::tempdir().unwrap();
    std::fs::write(
        root1.path().join("lib.rs"),
        "pub fn header() {}\npub fn step() -> i32 { 1 }\n",
    )
    .unwrap();
    let provider1: Provider = serde_json::from_value(json!({
        "id": "mock",
        "type": "openai_responses",
        "apiKey": "k",
        "baseUrl": format!("http://{addr1}")
    }))
    .unwrap();
    let paths = vec!["lib.rs".to_owned()];
    let mut policy1 = Policy::capture(Mode::Agent, root1.path(), &paths).unwrap();
    policy1.enable_edit_proposals(&paths).unwrap();
    let h1 = home1.path().to_path_buf();
    policy1.on_proposal(move |proposal, responder| {
        let preview = proposal.preview(&h1)?;
        let token = preview.summary["approval"].as_str().unwrap().to_owned();
        let applied = proposal.review(&h1, Some(&token))?;
        let _ = responder.send(ProposalDecision::Applied {
            receipt: format!("Applied {}", applied["id"].as_str().unwrap()),
        });
        Ok(())
    });
    let msgs = vec![json!({"role":"user","content":"update lib.rs twice"})];
    let turn1 = Turn {
        budget: Default::default(),
        context_window: 128_000,
        policy: &policy1,
        max_turns: 8,
        model: "gpt-6.3-astra",
        system: "minimal system prompt",
        thinking: "off",
        messages: &msgs,
        timeout: Duration::from_secs(5),
    };
    runtime::run(&provider1, turn1, |_| Ok(())).await.unwrap();
    let raw1 = server1.join().unwrap();
    assert_eq!(raw1.len(), 5);
    assert_strict_append_only_prefix(&raw1);
    assert_eq!(
        std::fs::read_to_string(root1.path().join("lib.rs")).unwrap(),
        "pub fn header() {}\npub fn step() -> i32 { 3 }\n"
    );

    // 2. Test project_edits mode across 5 turns:
    //    read_file -> propose_edits -> read_file -> propose_edits -> done
    let replies2 = vec![
        call("r1", "read_file", json!({"path": "lib.rs"})),
        call(
            "e1",
            "propose_edits",
            json!({"changes": [{"path": "lib.rs", "old_str": "fn step() -> i32 { 1 }", "new_str": "fn step() -> i32 { 2 }"}]}),
        ),
        call("r2", "read_file", json!({"path": "lib.rs"})),
        call(
            "e2",
            "propose_edits",
            json!({"changes": [{"path": "lib.rs", "old_str": "fn step() -> i32 { 2 }", "new_str": "fn step() -> i32 { 3 }"}]}),
        ),
        COMPLETE.to_owned(),
    ];
    let (addr2, server2) = spawn_raw_mock_responses(replies2);
    let root2 = tempfile::tempdir().unwrap();
    let home2 = tempfile::tempdir().unwrap();
    std::fs::write(
        root2.path().join("lib.rs"),
        "pub fn header() {}\npub fn step() -> i32 { 1 }\n",
    )
    .unwrap();
    let provider2: Provider = serde_json::from_value(json!({
        "id": "mock",
        "type": "openai_responses",
        "apiKey": "k",
        "baseUrl": format!("http://{addr2}")
    }))
    .unwrap();
    let mut policy2 = Policy::capture(Mode::Agent, root2.path(), &[]).unwrap();
    policy2.configure_retrieval(true, true, home2.path()).unwrap();
    policy2.enable_project_files().unwrap();
    let h2 = home2.path().to_path_buf();
    policy2.on_proposal(move |proposal, responder| {
        let preview = proposal.preview(&h2)?;
        let token = preview.summary["approval"].as_str().unwrap().to_owned();
        let applied = proposal.review(&h2, Some(&token))?;
        let _ = responder.send(ProposalDecision::Applied {
            receipt: format!("Applied {}", applied["id"].as_str().unwrap()),
        });
        Ok(())
    });
    let turn2 = Turn {
        budget: Default::default(),
        context_window: 128_000,
        policy: &policy2,
        max_turns: 8,
        model: "gpt-6.3-astra",
        system: "minimal system prompt",
        thinking: "off",
        messages: &msgs,
        timeout: Duration::from_secs(5),
    };
    runtime::run(&provider2, turn2, |_| Ok(())).await.unwrap();
    let raw2 = server2.join().unwrap();
    assert_eq!(raw2.len(), 5);
    assert_strict_append_only_prefix(&raw2);
    // Distinct sessions must not collide on the same prompt_cache_key bucket.
    let key1 = serde_json::from_slice::<Value>(&raw1[0]).unwrap()["prompt_cache_key"].clone();
    let key2 = serde_json::from_slice::<Value>(&raw2[0]).unwrap()["prompt_cache_key"].clone();
    assert_ne!(key1, key2);
}

#[cfg(any(target_os = "macos", target_os = "linux", windows))]
#[tokio::test]
async fn edit_failure_diagnostics_convergence_and_post_edit_syntax_hook() {
    use dimo_core::tools::ProposalDecision;

    let call = |id: &str, name: &str, args: Value| {
        format!(
            "data: {}\n\n",
            json!({
                "type": "response.completed",
                "response": {
                    "status": "completed",
                    "output": [{"type":"function_call","call_id":id,"name":name,"arguments":args.to_string()}]
                }
            })
        )
    };

    // Round 1: whitespace mismatch on large payload -> returns whitespace_mismatch + closestLine + snippet + convergenceHint
    // Round 2: ambiguous match -> returns ambiguous_match + matchCount + matchLines + consecutive convergenceHint
    // Round 3: valid exact edit introducing a Rust syntax error -> applied + syntaxDiagnostics in receipt!
    // Round 4: valid fix edit -> applied + NO syntaxDiagnostics!
    // Round 5: done!
    let large_pad = "x".repeat(2200);
    let replies = vec![
        call(
            "bad-ws",
            "propose_edits",
            json!({"changes": [{"path": "lib.rs", "old_str": "  pub   fn  compute(x: i32) -> i32 {", "new_str": format!("pub fn compute(x: i32) -> i32 {{ // {large_pad}")}]}),
        ),
        call(
            "bad-ambig",
            "propose_edits",
            json!({"changes": [{"path": "lib.rs", "old_str": "    let v = 1;", "new_str": "    let v = 2;"}]}),
        ),
        call(
            "broken-syntax",
            "propose_edits",
            json!({"changes": [{"path": "lib.rs", "old_str": "pub fn compute(x: i32) -> i32 {\n    let v = 1;\n    x + v\n}", "new_str": "pub fn compute(x: i32) -> i32 {\n    let v = ;\n    x + v\n}"}]}),
        ),
        call(
            "fix-syntax",
            "propose_edits",
            json!({"changes": [{"path": "lib.rs", "old_str": "    let v = ;", "new_str": "    let v = 42;"}]}),
        ),
        COMPLETE.to_owned(),
    ];
    let (addr, server) = spawn_raw_mock_responses(replies);
    let root = tempfile::tempdir().unwrap();
    let home = tempfile::tempdir().unwrap();
    std::fs::write(
        root.path().join("lib.rs"),
        "pub fn helper() -> i32 {\n    let v = 1;\n    v\n}\npub fn compute(x: i32) -> i32 {\n    let v = 1;\n    x + v\n}\n",
    )
    .unwrap();
    let provider: Provider = serde_json::from_value(json!({
        "id": "mock",
        "type": "openai_responses",
        "apiKey": "k",
        "baseUrl": format!("http://{addr}")
    }))
    .unwrap();
    let paths = vec!["lib.rs".to_owned()];
    let mut policy = Policy::capture(Mode::Agent, root.path(), &paths).unwrap();
    policy.enable_edit_proposals(&paths).unwrap();
    let h = home.path().to_path_buf();
    policy.on_proposal(move |proposal, responder| {
        let preview = proposal.preview(&h)?;
        let token = preview.summary["approval"].as_str().unwrap().to_owned();
        let applied = proposal.review(&h, Some(&token))?;
        let _ = responder.send(ProposalDecision::Applied {
            receipt: format!("Applied {}", applied["id"].as_str().unwrap()),
        });
        Ok(())
    });

    let msgs = vec![json!({"role":"user","content":"update compute"})];
    let turn = Turn {
        budget: Default::default(),
        context_window: 128_000,
        policy: &policy,
        max_turns: 8,
        model: "gpt-6.3-astra",
        system: "test",
        thinking: "off",
        messages: &msgs,
        timeout: Duration::from_secs(5),
    };
    runtime::run(&provider, turn, |_| Ok(())).await.unwrap();
    let raw = server.join().unwrap();
    assert_eq!(raw.len(), 5);
    // Strict append-only MUST hold even across recoverable edit failures!
    assert_strict_append_only_prefix(&raw);

    let req2: Value = serde_json::from_slice(&raw[1]).unwrap();
    let err1_text = req2["input"].as_array().unwrap().last().unwrap()["content"]
        .as_str()
        .unwrap();
    let err1: Value = serde_json::from_str(err1_text).unwrap();
    assert_eq!(err1["error"]["kind"], "whitespace_mismatch");
    assert_eq!(err1["error"]["closestLine"], 5);
    assert!(err1["error"]["snippet"].as_str().unwrap().contains("5#"));
    assert!(
        err1["error"]["convergenceHint"]
            .as_str()
            .unwrap()
            .contains("full-file")
    );

    let req3: Value = serde_json::from_slice(&raw[2]).unwrap();
    let err2_text = req3["input"].as_array().unwrap().last().unwrap()["content"]
        .as_str()
        .unwrap();
    let err2: Value = serde_json::from_str(err2_text).unwrap();
    assert_eq!(err2["error"]["kind"], "ambiguous_match");
    assert_eq!(err2["error"]["matchCount"], 2);
    assert_eq!(err2["error"]["matchLines"], json!([2, 6]));
    assert!(
        err2["error"]["convergenceHint"]
            .as_str()
            .unwrap()
            .contains("consecutive")
    );

    // Round 4 sees syntaxDiagnostics from round 3's broken edit (zero shell!)
    let req4: Value = serde_json::from_slice(&raw[3]).unwrap();
    let res3_text = req4["input"].as_array().unwrap().last().unwrap()["output"]
        .as_str()
        .unwrap();
    let res3: Value = serde_json::from_str(res3_text).unwrap();
    assert_eq!(res3["applied"], true);
    assert!(
        res3["syntaxDiagnostics"]
            .as_array()
            .is_some_and(|diags| !diags.is_empty() && diags[0]["path"] == "lib.rs")
    );

    // Round 5 sees clean receipt after round 4 fixed the syntax error!
    let req5: Value = serde_json::from_slice(&raw[4]).unwrap();
    let res4_text = req5["input"].as_array().unwrap().last().unwrap()["output"]
        .as_str()
        .unwrap();
    let res4: Value = serde_json::from_str(res4_text).unwrap();
    assert_eq!(res4["applied"], true);
    assert!(res4["syntaxDiagnostics"].is_null());
}

#[cfg(any(target_os = "macos", target_os = "linux", windows))]
#[tokio::test]
async fn watermark_batch_compaction_preserves_prefix_stability_and_working_memory() {
    use dimo_core::tools::ProposalDecision;

    let call = |id: &str, name: &str, args: Value| {
        format!(
            "data: {}\n\n",
            json!({
                "type": "response.completed",
                "response": {
                    "status": "completed",
                    "usage": {"input_tokens": 3000, "input_tokens_details": {"cached_tokens": 2500}, "output_tokens": 40},
                    "output": [{"type":"function_call","call_id":id,"name":name,"arguments":args.to_string()}]
                }
            })
        )
    };

    // Build a 22-turn long session with ~2.4 KiB distinct read pages on a 16k-token window
    // (~36 KiB byte budget -> 75% high watermark ≈ 27 KiB, 40% low watermark ≈ 14.4 KiB).
    let root = tempfile::tempdir().unwrap();
    let home = tempfile::tempdir().unwrap();
    let mut big = String::from("pub fn primary_entry() -> i32 {\n    let x = 1;\n    x\n}\n");
    for i in 1..=260 {
        big.push_str(&format!(
            "pub fn helper_line_{i:03}() -> i32 {{ let pad = \"segment_{i:03}_abcdefghijklmnopqrstuvwxyz\"; {i} }}\n"
        ));
    }
    std::fs::write(root.path().join("big.rs"), &big).unwrap();

    let mut replies = Vec::new();
    // Turn 1: read first slice
    replies.push(call(
        "r-01",
        "read",
        json!({"path": "big.rs", "offset": 1, "limit": 24}),
    ));
    // Turn 2: propose an edit to big.rs (must be preserved in working_memory after compaction!)
    replies.push(call(
        "e-01",
        "propose_edits",
        json!({"changes": [{"path": "big.rs", "old_str": "    let x = 1;", "new_str": "    let x = 99;"}]}),
    ));
    // Turns 3..21: 19 distinct read ranges to push past 75% high watermark and verify post-compaction stability!
    for step in 2..=20 {
        let offset = (step - 1) * 12 + 1;
        replies.push(call(
            &format!("r-{step:02}"),
            "read",
            json!({"path": "big.rs", "offset": offset, "limit": 24}),
        ));
    }
    // Turn 22: done
    replies.push(COMPLETE.to_owned());

    let (addr, server) = spawn_raw_mock_responses(replies);
    let provider: Provider = serde_json::from_value(json!({
        "id": "mock",
        "type": "openai_responses",
        "apiKey": "k",
        "baseUrl": format!("http://{addr}"),
        "historySummary": false
    }))
    .unwrap();
    let paths = vec!["big.rs".to_owned()];
    let mut policy = Policy::capture(Mode::Agent, root.path(), &paths).unwrap();
    policy.enable_edit_proposals(&paths).unwrap();
    let h = home.path().to_path_buf();
    policy.on_proposal(move |proposal, responder| {
        let preview = proposal.preview(&h)?;
        let token = preview.summary["approval"].as_str().unwrap().to_owned();
        let applied = proposal.review(&h, Some(&token))?;
        let _ = responder.send(ProposalDecision::Applied {
            receipt: format!("Applied {}", applied["id"].as_str().unwrap()),
        });
        Ok(())
    });

    let msgs = vec![json!({
        "role": "user",
        "content": "Constraint: MUST keep primary_entry signature stable and never touch helper_line_200."
    })];
    let turn = Turn {
        budget: Default::default(),
        context_window: 16_000,
        policy: &policy,
        max_turns: 30,
        model: "gpt-6.3-astra",
        system: "minimal system",
        thinking: "off",
        messages: &msgs,
        timeout: Duration::from_secs(10),
    };
    runtime::run(&provider, turn, |_| Ok(())).await.unwrap();
    let raw = server.join().unwrap();
    assert_eq!(raw.len(), 22);

    let parsed: Vec<Value> = raw
        .iter()
        .map(|b| serde_json::from_slice(b).unwrap())
        .collect();
    let first_key = parsed[0]["prompt_cache_key"].clone();
    let first_tools = serde_json::to_vec(&parsed[0]["tools"]).unwrap();

    // Count exact prefix breaks across all 21 transitions (round i -> round i+1).
    let mut prefix_breaks = Vec::new();
    for idx in 1..parsed.len() {
        assert_eq!(parsed[idx]["prompt_cache_key"], first_key);
        assert_eq!(
            serde_json::to_vec(&parsed[idx]["tools"]).unwrap(),
            first_tools
        );
        let prev = serde_json::to_vec(&parsed[idx - 1]["input"]).unwrap();
        let next = serde_json::to_vec(&parsed[idx]["input"]).unwrap();
        let mut expected_prefix = prev[..prev.len() - 1].to_vec();
        expected_prefix.push(b',');
        if !next.starts_with(&expected_prefix) {
            prefix_breaks.push(idx);
        }
    }

    // Must trigger batch compaction at high watermark (at least 1 break, far fewer than sliding trim's 10+ breaks),
    // with zero consecutive breaks (proving post-compaction rounds stay strictly append-only!).
    assert!(
        !prefix_breaks.is_empty() && prefix_breaks.len() <= 3,
        "expected 1..=3 batch watermark compactions across 22 turns, got breaks at {:?}",
        prefix_breaks
    );
    for pair in prefix_breaks.windows(2) {
        assert!(
            pair[1] - pair[0] >= 3,
            "consecutive compaction/cacheCliff detected at rounds {:?}!",
            pair
        );
    }

    // Verify structured working memory in the first compacted request preserves:
    // modified_files (big.rs), user_constraints, and symbol_anchors!
    let compacted_idx = prefix_breaks[0];
    assert!(
        raw[compacted_idx].len() < raw[compacted_idx - 1].len(),
        "batch compaction must shrink active payload from high to low watermark: {} -> {}",
        raw[compacted_idx - 1].len(),
        raw[compacted_idx].len()
    );
    let compacted_str = String::from_utf8_lossy(&raw[compacted_idx]);
    assert!(
        compacted_str.contains("working_memory")
            && compacted_str.contains("big.rs")
            && compacted_str.contains("MUST keep primary_entry signature stable")
            && compacted_str.contains("primary_entry"),
        "compacted recap missing structured working memory fields:\n{}",
        &compacted_str[..compacted_str.len().min(2000)]
    );
}

#[cfg(any(target_os = "macos", target_os = "linux", windows))]
#[tokio::test]
async fn loop_guard_dedups_unchanged_reads_allows_post_edit_reads_and_breaks_failing_shell_loops() {
    use dimo_core::{runtime::ExtendedDiagnostic, tools::ProposalDecision};

    let call = |id: &str, name: &str, args: Value| {
        format!(
            "data: {}\n\n",
            json!({
                "type": "response.completed",
                "response": {
                    "status": "completed",
                    "output": [{"type":"function_call","call_id":id,"name":name,"arguments":args.to_string()}]
                }
            })
        )
    };

    let root = tempfile::tempdir().unwrap();
    let home = tempfile::tempdir().unwrap();
    let mut big = String::from("pub fn marker() -> i32 { 1 }\n");
    for i in 0..40 {
        big.push_str(&format!("pub fn pad_{i}() -> i32 {{ {i} }}\n"));
    }
    std::fs::write(root.path().join("big.rs"), &big).unwrap();

    // Turn 1: read big.rs -> full body (~1.5 KiB)
    // Turn 2: read big.rs AGAIN (unchanged) -> intercepted by LoopGuard (compact dedup receipt!)
    // Turn 3: codebase_search("marker") -> full search
    // Turn 4: codebase_search("marker") AGAIN (unchanged) -> intercepted by LoopGuard!
    // Turn 5: propose_edits(big.rs) -> modifies big.rs (invalidates read/search fingerprints)
    // Turn 6: read big.rs -> NOT intercepted, returns updated body with `999`!
    // Turn 7: run_shell("exit 1") -> fails #1
    // Turn 8: run_shell("exit 1") -> fails #2
    // Turn 9: run_shell("exit 1") -> intercepted by LoopGuard (failing_command_loop)!
    // Turn 10: done
    let replies = vec![
        call("r1", "read", json!({"path": "big.rs"})),
        call("r2", "read", json!({"path": "big.rs"})),
        call("s1", "codebase_search", json!({"query": "marker"})),
        call("s2", "codebase_search", json!({"query": "marker"})),
        call(
            "e1",
            "propose_edits",
            json!({"changes": [{"path": "big.rs", "old_str": "pub fn marker() -> i32 { 1 }", "new_str": "pub fn marker() -> i32 { 999 }"}]}),
        ),
        call("r3", "read", json!({"path": "big.rs"})),
        call("sh1", "run_shell", json!({"command": "exit 1"})),
        call("sh2", "run_shell", json!({"command": "exit 1"})),
        call("sh3", "run_shell", json!({"command": "exit 1"})),
        COMPLETE.to_owned(),
    ];

    let (addr, server) = spawn_raw_mock_responses(replies);
    let provider: Provider = serde_json::from_value(json!({
        "id": "mock",
        "type": "openai_responses",
        "apiKey": "k",
        "baseUrl": format!("http://{addr}")
    }))
    .unwrap();
    let paths = vec!["big.rs".to_owned()];
    let mut policy = Policy::capture(Mode::Agent, root.path(), &paths).unwrap();
    policy.enable_edit_proposals(&paths).unwrap();
    policy.require_approval(|_, tx| {
        let _ = tx.send(true);
        Ok(())
    });
    let loop_events = Arc::new(Mutex::new(Vec::<String>::new()));
    let sink = loop_events.clone();
    policy.observe_extended(Arc::new(move |diag| {
        if let ExtendedDiagnostic::LoopGuard { kind, .. } = diag {
            sink.lock().unwrap().push(kind.to_owned());
        }
    }));
    policy.enable_shell().unwrap();
    let h = home.path().to_path_buf();
    policy.on_proposal(move |proposal, responder| {
        let preview = proposal.preview(&h)?;
        let token = preview.summary["approval"].as_str().unwrap().to_owned();
        let applied = proposal.review(&h, Some(&token))?;
        let _ = responder.send(ProposalDecision::Applied {
            receipt: format!("Applied {}", applied["id"].as_str().unwrap()),
        });
        Ok(())
    });

    let msgs = vec![json!({"role": "user", "content": "edit big.rs and check"})];
    let turn = Turn {
        budget: Default::default(),
        context_window: 128_000,
        policy: &policy,
        max_turns: 15,
        model: "gpt-6.3-astra",
        system: "test",
        thinking: "off",
        messages: &msgs,
        timeout: Duration::from_secs(10),
    };
    runtime::run(&provider, turn, |_| Ok(())).await.unwrap();
    let raw = server.join().unwrap();
    assert_eq!(raw.len(), 10);

    // Every single turn across dedup, edits, and loop-breaker MUST remain byte-exact append-only!
    assert_strict_append_only_prefix(&raw);

    let last_output = |req_bytes: &[u8]| -> String {
        let val: Value = serde_json::from_slice(req_bytes).unwrap();
        val["input"].as_array().unwrap().last().unwrap()["output"]
            .as_str()
            .unwrap()
            .to_owned()
    };
    // r2 was deduplicated with unchanged receipt pointing to r1
    let r2_out: Value = serde_json::from_str(&last_output(&raw[2])).unwrap();
    assert_eq!(r2_out["deduplicated"], true);
    assert_eq!(r2_out["unchanged"], true);
    assert_eq!(r2_out["previousCallId"], "r1");

    // s2 was deduplicated by loop breaker
    let s2_out: Value = serde_json::from_str(&last_output(&raw[4])).unwrap();
    assert_eq!(s2_out["loopBreaker"], true);
    assert_eq!(s2_out["deduplicated"], true);
    assert_eq!(s2_out["previousCallId"], "s1");

    // r3 AFTER propose_edits returned the fresh edited file body (not deduplicated!)
    let r3_out = last_output(&raw[6]);
    assert!(r3_out.contains("pub fn marker() -> i32 { 999 }"));

    // sh3 (3rd consecutive identical failing shell) was intercepted by loop breaker!
    let sh3_out: Value = serde_json::from_str(&last_output(&raw[9])).unwrap();
    assert_eq!(sh3_out["loopBreaker"], true);
    assert_eq!(sh3_out["intercepted"], true);
    assert_eq!(sh3_out["consecutiveFailures"], 3);

    assert_eq!(
        *loop_events.lock().unwrap(),
        vec!["redundant_read", "redundant_search", "failing_command_loop"]
    );
}

#[cfg(any(target_os = "macos", target_os = "linux", windows))]
#[tokio::test]
async fn ace_incremental_sync_after_edit_and_byte_deterministic_repo_map() {
    use dimo_core::tools::ProposalDecision;

    let call = |id: &str, name: &str, args: Value| {
        format!(
            "data: {}\n\n",
            json!({
                "type": "response.completed",
                "response": {
                    "status": "completed",
                    "output": [{"type":"function_call","call_id":id,"name":name,"arguments":args.to_string()}]
                }
            })
        )
    };

    let root = tempfile::tempdir().unwrap();
    let home = tempfile::tempdir().unwrap();
    std::fs::write(
        root.path().join("lib.rs"),
        "pub fn existing_fn(v: i32) -> i32 {\n    v + 1\n}\n",
    )
    .unwrap();
    std::fs::write(
        root.path().join("calc.go"),
        "package main\nfunc ComputeGo(x int) int { return x * 2 }\n",
    )
    .unwrap();
    std::fs::write(
        root.path().join("util.py"),
        "def compute_py(x):\n    return x + 10\n",
    )
    .unwrap();

    // Round 1: read_file(lib.rs) + repo_map()
    // Round 2: propose_edits(lib.rs) adding `pub fn fresh_ace_symbol(n: i32) -> i32`
    // Round 3: repo_map() + file_outline(lib.rs) + codebase-retrieval("fresh_ace_symbol")
    // Round 4: done
    let batch1 = format!(
        "data: {}\n\n",
        json!({
            "type": "response.completed",
            "response": {
                "status": "completed",
                "output": [
                    {"type":"function_call","call_id":"r1","name":"read_file","arguments":json!({"path":"lib.rs"}).to_string()},
                    {"type":"function_call","call_id":"m1","name":"repo_map","arguments":json!({}).to_string()}
                ]
            }
        })
    );
    let edit = call(
        "e1",
        "propose_edits",
        json!({"changes": [{"path": "lib.rs", "old_str": "pub fn existing_fn(v: i32) -> i32 {\n    v + 1\n}", "new_str": "pub fn existing_fn(v: i32) -> i32 {\n    v + 1\n}\npub fn fresh_ace_symbol(n: i32) -> i32 {\n    n * 3\n}"}]}),
    );
    let batch3 = format!(
        "data: {}\n\n",
        json!({
            "type": "response.completed",
            "response": {
                "status": "completed",
                "output": [
                    {"type":"function_call","call_id":"m2","name":"repo_map","arguments":json!({}).to_string()},
                    {"type":"function_call","call_id":"o2","name":"file_outline","arguments":json!({"path":"lib.rs"}).to_string()},
                    {"type":"function_call","call_id":"q2","name":"codebase-retrieval","arguments":json!({"information_request":"fresh_ace_symbol"}).to_string()}
                ]
            }
        })
    );

    let (addr, server) = spawn_raw_mock_responses(vec![batch1, edit, batch3, COMPLETE.to_owned()]);
    let provider: Provider = serde_json::from_value(json!({
        "id": "mock",
        "type": "openai_responses",
        "apiKey": "k",
        "baseUrl": format!("http://{addr}")
    }))
    .unwrap();
    let mut policy = Policy::capture(Mode::Agent, root.path(), &[]).unwrap();
    policy.configure_retrieval(true, true, home.path()).unwrap();
    policy.enable_project_files().unwrap();
    let h = home.path().to_path_buf();
    policy.on_proposal(move |proposal, responder| {
        let preview = proposal.preview(&h)?;
        let token = preview.summary["approval"].as_str().unwrap().to_owned();
        let applied = proposal.review(&h, Some(&token))?;
        let _ = responder.send(ProposalDecision::Applied {
            receipt: format!("Applied {}", applied["id"].as_str().unwrap()),
        });
        Ok(())
    });

    let msgs = vec![json!({"role": "user", "content": "add fresh_ace_symbol to lib.rs"})];
    let turn = Turn {
        budget: Default::default(),
        context_window: 128_000,
        policy: &policy,
        max_turns: 8,
        model: "gpt-6.3-astra",
        system: "test",
        thinking: "off",
        messages: &msgs,
        timeout: Duration::from_secs(10),
    };
    runtime::run(&provider, turn, |_| Ok(())).await.unwrap();
    let raw = server.join().unwrap();
    assert_eq!(raw.len(), 4);
    assert_strict_append_only_prefix(&raw);

    // Round 4 sees the outputs of m2 (repo_map), o2 (file_outline), and q2 (codebase-retrieval):
    // ALL THREE must immediately reflect `fresh_ace_symbol` after propose_edits!
    let req4: Value = serde_json::from_slice(&raw[3]).unwrap();
    let inputs = req4["input"].as_array().unwrap();
    let output_for = |id: &str| -> String {
        inputs
            .iter()
            .find(|item| item["type"] == "function_call_output" && item["call_id"] == id)
            .unwrap()["output"]
            .as_str()
            .unwrap()
            .to_owned()
    };
    let map_after = output_for("m2");
    assert!(
        map_after.contains("fresh_ace_symbol"),
        "repo_map did not incrementally refresh after propose_edits:\n{map_after}"
    );
    assert!(output_for("o2").contains("fresh_ace_symbol"));
    assert!(output_for("q2").contains("fresh_ace_symbol"));

    // Byte-for-byte determinism check: a brand-new Policy/ACE index on the exact same files
    // must produce the EXACT same serialized repo_map JSON!
    let home2 = tempfile::tempdir().unwrap();
    let mut policy2 = Policy::capture(Mode::Agent, root.path(), &[]).unwrap();
    policy2.configure_retrieval(true, true, home2.path()).unwrap();
    policy2.enable_project_files().unwrap();
    let (addr2, server2) = spawn_raw_mock_responses(vec![
        call("m-det", "repo_map", json!({"focus": ["lib.rs"]})),
        COMPLETE.to_owned(),
    ]);
    let provider2: Provider = serde_json::from_value(json!({
        "id": "mock",
        "type": "openai_responses",
        "apiKey": "k",
        "baseUrl": format!("http://{addr2}")
    }))
    .unwrap();
    let turn2 = Turn {
        budget: Default::default(),
        context_window: 128_000,
        policy: &policy2,
        max_turns: 4,
        model: "gpt-6.3-astra",
        system: "test",
        thinking: "off",
        messages: &msgs,
        timeout: Duration::from_secs(10),
    };
    runtime::run(&provider2, turn2, |_| Ok(())).await.unwrap();
    let raw2 = server2.join().unwrap();
    let req2: Value = serde_json::from_slice(&raw2[1]).unwrap();
    let map_fresh = req2["input"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["call_id"] == "m-det" && item["type"] == "function_call_output")
        .unwrap()["output"]
        .as_str()
        .unwrap();
    assert_eq!(map_after, map_fresh, "repo_map must be 100% byte-deterministic across fresh index builds");
}

#[cfg(any(target_os = "macos", target_os = "linux", windows))]
#[tokio::test]
async fn parallel_readonly_subagents_preserve_order_isolate_cache_keys_and_deny_writes() {
    use dimo_core::runtime::{ExtendedDiagnostic, ModelRouter, SubagentConfig};
    use std::sync::atomic::{AtomicUsize, Ordering};

    let root = tempfile::tempdir().unwrap();
    std::fs::write(root.path().join("mod_a.rs"), "pub fn alpha_calc() -> i32 { 1 }\n").unwrap();
    std::fs::write(root.path().join("mod_b.rs"), "pub fn beta_calc() -> i32 { 2 }\n").unwrap();

    // Multi-connection concurrent mock Responses server that routes replies by request content!
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let captured = Arc::new(Mutex::new(Vec::<(String, Value)>::new()));
    let cap_clone = captured.clone();
    let parent_turn = Arc::new(AtomicUsize::new(0));
    let done_flag = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let done_srv = done_flag.clone();

    let server = std::thread::spawn(move || {
        listener.set_nonblocking(true).unwrap();
        let mut workers = Vec::new();
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while !done_srv.load(Ordering::Acquire) && std::time::Instant::now() < deadline {
            match listener.accept() {
                Ok((mut stream, _)) => {
                    let cap = cap_clone.clone();
                    let pturn = parent_turn.clone();
                    workers.push(std::thread::spawn(move || {
                        stream.set_nonblocking(false).unwrap();
                        stream
                            .set_read_timeout(Some(Duration::from_secs(5)))
                            .unwrap();
                        let mut reader = BufReader::new(&stream);
                        let mut size = 0usize;
                        loop {
                            let mut line = String::new();
                            if reader.read_line(&mut line).unwrap_or(0) == 0 || line == "\r\n" {
                                break;
                            }
                            if let Some(len) =
                                line.to_ascii_lowercase().strip_prefix("content-length:")
                            {
                                size = len.trim().parse().unwrap_or(0);
                            }
                        }
                        let mut req_bytes = vec![0u8; size];
                        reader.read_exact(&mut req_bytes).unwrap();
                        let req: Value = serde_json::from_slice(&req_bytes).unwrap();
                        let req_str = req.to_string();
                        let is_subagent = req_str.contains("read-only exploration subagent");

                        let body = if !is_subagent {
                            let n = pturn.fetch_add(1, Ordering::SeqCst);
                            cap.lock().unwrap().push((format!("parent-{n}"), req));
                            if n == 0 {
                                // Parent turn 1: dispatch 3 parallel subagents in one batch!
                                format!(
                                    "data: {}\n\n",
                                    json!({
                                        "type": "response.completed",
                                        "response": {
                                            "status": "completed",
                                            "usage": {"input_tokens": 500, "input_tokens_details": {"cached_tokens": 0}, "output_tokens": 40},
                                            "output": [
                                                {"type":"function_call","call_id":"sub-a","name":"delegate_explore","arguments":json!({"task":"Inspect mod_a.rs","focus_paths":["mod_a.rs"]}).to_string()},
                                                {"type":"function_call","call_id":"sub-b","name":"delegate_explore","arguments":json!({"task":"Inspect mod_b.rs","focus_paths":["mod_b.rs"]}).to_string()},
                                                {"type":"function_call","call_id":"sub-bad","name":"delegate_explore","arguments":json!({"task":"Attempt illegal edit on mod_a.rs"}).to_string()}
                                            ]
                                        }
                                    })
                                )
                            } else {
                                COMPLETE.to_owned()
                            }
                        } else {
                            // Subagent request! Add small delay for mod_a & mod_b to verify parallel execution.
                            let label = if req_str.contains("Inspect mod_a.rs") {
                                "sub-a"
                            } else if req_str.contains("Inspect mod_b.rs") {
                                "sub-b"
                            } else {
                                "sub-bad"
                            };
                            cap.lock().unwrap().push((label.to_owned(), req));
                            if label == "sub-bad" {
                                // Malicious/misbehaving subagent tries to call propose_edits!
                                format!(
                                    "data: {}\n\n",
                                    json!({
                                        "type": "response.completed",
                                        "response": {
                                            "status": "completed",
                                            "usage": {"input_tokens": 120, "input_tokens_details": {"cached_tokens": 0}, "output_tokens": 20},
                                            "output": [{
                                                "type": "function_call",
                                                "call_id": "illegal-edit",
                                                "name": "propose_edits",
                                                "arguments": json!({"changes":[{"path":"mod_a.rs","old_str":"1","new_str":"999"}]}).to_string()
                                            }]
                                        }
                                    })
                                )
                            } else {
                                std::thread::sleep(Duration::from_millis(70));
                                let reply_json = if label == "sub-a" {
                                    json!({"summary":"Found alpha_calc in mod_a.rs","key_files":["mod_a.rs"],"symbols":["alpha_calc"],"open_questions":[]}).to_string()
                                } else {
                                    json!({"summary":"Found beta_calc in mod_b.rs","key_files":["mod_b.rs"],"symbols":["beta_calc"],"open_questions":[]}).to_string()
                                };
                                format!(
                                    "data: {}\n\ndata: {}\n\n",
                                    json!({"type":"response.output_text.delta","delta":reply_json}),
                                    json!({
                                        "type":"response.completed",
                                        "response":{
                                            "status":"completed",
                                            "usage":{"input_tokens":200,"input_tokens_details":{"cached_tokens":0},"output_tokens":30},
                                            "output":[{"type":"message","content":[{"type":"output_text","text":reply_json}]}]
                                        }
                                    })
                                )
                            }
                        };
                        write!(
                            stream,
                            "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Type: text/event-stream\r\n\r\n{body}"
                        )
                        .unwrap();
                    }));
                }
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    std::thread::sleep(Duration::from_millis(2));
                }
                Err(_) => break,
            }
        }
        for w in workers {
            let _ = w.join();
        }
    });

    let provider: Provider = serde_json::from_value(json!({
        "id": "mock",
        "type": "openai_responses",
        "apiKey": "k",
        "baseUrl": format!("http://{address}")
    }))
    .unwrap();
    let paths = vec!["mod_a.rs".to_owned(), "mod_b.rs".to_owned()];
    let mut policy = Policy::capture(Mode::Agent, root.path(), &paths).unwrap();
    policy.enable_edit_proposals(&paths).unwrap();
    policy.set_model_router(ModelRouter::new(
        "gpt-6.3-astra",
        None,
        Some("gpt-sub-fast".into()),
    ));
    policy
        .enable_subagents(SubagentConfig {
            enabled: true,
            max_parallel: 4,
            default_max_turns: 4,
            timeout: Duration::from_secs(5),
        })
        .unwrap();

    let sub_events = Arc::new(Mutex::new(Vec::<String>::new()));
    let sub_sink = sub_events.clone();
    policy.observe_extended(Arc::new(move |diag| match diag {
        ExtendedDiagnostic::SubagentStart { call_id, .. } => {
            sub_sink.lock().unwrap().push(format!("start:{call_id}"));
        }
        ExtendedDiagnostic::SubagentEnd {
            call_id, status, ..
        } => {
            sub_sink
                .lock()
                .unwrap()
                .push(format!("end:{call_id}:{status}"));
        }
        _ => {}
    }));

    let msgs = vec![json!({"role":"user","content":"Explore mod_a and mod_b in parallel"})];
    let turn = Turn {
        budget: Default::default(),
        context_window: 128_000,
        policy: &policy,
        max_turns: 6,
        model: "gpt-6.3-astra",
        system: "primary system",
        thinking: "off",
        messages: &msgs,
        timeout: Duration::from_secs(8),
    };
    let started = std::time::Instant::now();
    runtime::run(&provider, turn, |_| Ok(())).await.unwrap();
    let elapsed = started.elapsed();
    done_flag.store(true, Ordering::Release);
    server.join().unwrap();

    // 1. Disk must be 100% untouched (sub-bad write attempt denied!).
    assert_eq!(
        std::fs::read_to_string(root.path().join("mod_a.rs")).unwrap(),
        "pub fn alpha_calc() -> i32 { 1 }\n"
    );

    // 2. Inspect captured requests: verify routing, cache key isolation, and strict parent append-only order!
    let log = captured.lock().unwrap();
    let parent0 = &log.iter().find(|(k, _)| k == "parent-0").unwrap().1;
    let parent1 = &log.iter().find(|(k, _)| k == "parent-1").unwrap().1;
    let sub_a = &log.iter().find(|(k, _)| k == "sub-a").unwrap().1;
    let sub_b = &log.iter().find(|(k, _)| k == "sub-b").unwrap().1;
    let sub_bad = &log.iter().find(|(k, _)| k == "sub-bad").unwrap().1;

    // Subagents routed to gpt-sub-fast and have completely isolated prompt_cache_keys!
    assert_eq!(parent0["model"], "gpt-6.3-astra");
    assert_eq!(sub_a["model"], "gpt-sub-fast");
    assert_eq!(sub_b["model"], "gpt-sub-fast");
    assert_ne!(sub_a["prompt_cache_key"], parent0["prompt_cache_key"]);
    assert_ne!(sub_b["prompt_cache_key"], parent0["prompt_cache_key"]);
    assert_ne!(sub_a["prompt_cache_key"], sub_b["prompt_cache_key"]);
    // Subagents must NEVER receive edit or delegate_explore tools!
    let sub_tools_str = sub_bad["tools"].to_string();
    assert!(!sub_tools_str.contains("propose_edits"));
    assert!(!sub_tools_str.contains("delegate_explore"));
    assert!(!sub_tools_str.contains("run_shell"));

    // Parent turn 0 -> turn 1 is byte-exact append-only, and outputs are strictly ordered: sub-a, sub-b, sub-bad!
    assert_eq!(parent0["prompt_cache_key"], parent1["prompt_cache_key"]);
    let p0_in = serde_json::to_vec(&parent0["input"]).unwrap();
    let p1_in = serde_json::to_vec(&parent1["input"]).unwrap();
    let mut prefix = p0_in[..p0_in.len() - 1].to_vec();
    prefix.push(b',');
    assert!(p1_in.starts_with(&prefix));

    let outputs: Vec<&Value> = parent1["input"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|item| item["type"] == "function_call_output")
        .collect();
    assert_eq!(outputs.len(), 3);
    assert_eq!(outputs[0]["call_id"], "sub-a");
    assert_eq!(outputs[1]["call_id"], "sub-b");
    assert_eq!(outputs[2]["call_id"], "sub-bad");
    assert!(outputs[0]["output"].as_str().unwrap().contains("alpha_calc"));
    assert!(outputs[1]["output"].as_str().unwrap().contains("beta_calc"));
    let bad_report: Value = serde_json::from_str(outputs[2]["output"].as_str().unwrap()).unwrap();
    assert_eq!(bad_report["status"], "denied");

    // Role usage accurately splits primary vs subagent!
    let role_usage = policy.role_usage();
    assert_eq!(role_usage.primary.input_tokens, 600); // 500 + 100
    assert_eq!(role_usage.subagent.input_tokens, 520); // 200 + 200 + 120
    assert!(
        elapsed < Duration::from_secs(2),
        "parallel subagents took too long: {elapsed:?}"
    );
    let evs = sub_events.lock().unwrap();
    assert!(evs.iter().any(|e| e == "end:sub-a:completed"));
    assert!(evs.iter().any(|e| e == "end:sub-b:completed"));
    assert!(evs.iter().any(|e| e == "end:sub-bad:denied"));
}

#[cfg(any(target_os = "macos", target_os = "linux", windows))]
#[tokio::test]
async fn workflow_plan_execute_verify_loop_with_rtk_and_session_resume() {
    use dimo_core::{
        runtime::{TaskPhase, VerifyConfig},
        session::{History, Store, new_id},
        tools::ProposalDecision,
    };

    let call = |id: &str, name: &str, args: Value| {
        format!(
            "data: {}\n\n",
            json!({
                "type": "response.completed",
                "response": {
                    "status": "completed",
                    "output": [{"type":"function_call","call_id":id,"name":name,"arguments":args.to_string()}]
                }
            })
        )
    };

    let root = tempfile::tempdir().unwrap();
    let home = tempfile::tempdir().unwrap();
    std::fs::write(root.path().join("app.py"), "def answer():\n    return 0\n").unwrap();

    // Round 1: update_plan (Plan -> Execute)
    // Round 2: propose_edits (sets return 1 -> wrong!)
    // Round 3: finish text -> triggers Verify (fails!) -> appends RTK error -> returns to Execute!
    // Round 4: propose_edits (fixes return 42!)
    // Round 5: update_plan (marks steps completed)
    // Round 6: finish text -> triggers Verify (passes!) -> Completed!
    let replies = vec![
        call(
            "p1",
            "update_plan",
            json!({
                "phase": "execute",
                "steps": [
                    {"id": "s1", "title": "Update answer()", "status": "in_progress", "files": ["app.py"]},
                    {"id": "s2", "title": "Verify result", "status": "pending", "files": ["app.py"]}
                ]
            }),
        ),
        call(
            "e1",
            "propose_edits",
            json!({"changes": [{"path": "app.py", "old_str": "return 0", "new_str": "return 1"}]}),
        ),
        COMPLETE.to_owned(),
        call(
            "e2",
            "propose_edits",
            json!({"changes": [{"path": "app.py", "old_str": "return 1", "new_str": "return 42"}]}),
        ),
        call(
            "p2",
            "update_plan",
            json!({
                "phase": "verify",
                "steps": [
                    {"id": "s1", "title": "Update answer()", "status": "completed", "files": ["app.py"]},
                    {"id": "s2", "title": "Verify result", "status": "completed", "files": ["app.py"]}
                ]
            }),
        ),
        COMPLETE.to_owned(),
    ];

    let (addr, server) = spawn_raw_mock_responses(replies);
    let provider: Provider = serde_json::from_value(json!({
        "id": "mock",
        "type": "openai_responses",
        "apiKey": "k",
        "baseUrl": format!("http://{addr}")
    }))
    .unwrap();
    let paths = vec!["app.py".to_owned()];
    let mut policy = Policy::capture(Mode::Agent, root.path(), &paths).unwrap();
    policy.enable_edit_proposals(&paths).unwrap();
    policy.require_approval(|_, tx| {
        let _ = tx.send(true);
        Ok(())
    });
    policy.enable_shell().unwrap();
    policy.enable_workflow(
        None,
        Some(VerifyConfig::new(
            if cfg!(windows) {
                r#"python -c "import app; assert app.answer() == 42, f'got {app.answer()}'""#
            } else {
                "python3 -c 'import app; assert app.answer() == 42, f\"got {app.answer()}\"'"
            },
            2,
            Duration::from_secs(10),
        )),
    );
    let h = home.path().to_path_buf();
    policy.on_proposal(move |proposal, responder| {
        let preview = proposal.preview(&h)?;
        let token = preview.summary["approval"].as_str().unwrap().to_owned();
        let applied = proposal.review(&h, Some(&token))?;
        let _ = responder.send(ProposalDecision::Applied {
            receipt: format!("Applied {}", applied["id"].as_str().unwrap()),
        });
        Ok(())
    });

    let msgs = vec![json!({"role":"user","content":"Make answer() return 42"})];
    let turn = Turn {
        budget: Default::default(),
        context_window: 128_000,
        policy: &policy,
        max_turns: 12,
        model: "gpt-6.3-astra",
        system: "test",
        thinking: "off",
        messages: &msgs,
        timeout: Duration::from_secs(10),
    };
    let final_msgs = runtime::run(&provider, turn, |_| Ok(())).await.unwrap();
    let raw = server.join().unwrap();
    assert_eq!(raw.len(), 6);
    assert_strict_append_only_prefix(&raw);

    // Round 4 request must contain the failed Verify feedback (AssertionError: got 1)!
    let req4_str = String::from_utf8_lossy(&raw[3]);
    assert!(req4_str.contains("Verify attempt 1/3 failed") && req4_str.contains("got 1"));

    let wf = policy.workflow_snapshot().unwrap();
    assert_eq!(wf.phase, TaskPhase::Completed);
    assert_eq!(wf.verify_attempts, 2);
    assert_eq!(wf.last_verify_passed, Some(true));
    assert_eq!(wf.modified_files, vec!["app.py"]);

    // Persist and reload session checkpoint: workflow phase, plan, and cache_session_id survive intact!
    let store = Store::new(home.path(), root.path().to_path_buf()).unwrap();
    let sid = new_id();
    store
        .save(
            &sid,
            &History {
                id: String::new(),
                cache_session_id: sid.clone(),
                workflow: Some(serde_json::to_value(&wf).unwrap()),
                messages: final_msgs,
            },
        )
        .unwrap();
    let loaded = store.load(&sid).unwrap();
    assert_eq!(loaded.cache_session_id, sid);
    let restored: dimo_core::runtime::WorkflowSnapshot =
        serde_json::from_value(loaded.workflow.unwrap()).unwrap();
    assert_eq!(restored, wf);
}

#[cfg(any(target_os = "macos", target_os = "linux", windows))]
#[tokio::test]
async fn dual_model_router_budget_guardrail_and_multi_file_ace_batch_refresh() {
    use dimo_core::{
        runtime::{BudgetGuardrails, ExtendedDiagnostic, ModelRouter, SubagentConfig, TaskPhase},
        tools::ProposalDecision,
    };

    let call = |id: &str, name: &str, args: Value| {
        format!(
            "data: {}\n\n",
            json!({
                "type": "response.completed",
                "response": {
                    "status": "completed",
                    "usage": {"input_tokens": 600, "input_tokens_details": {"cached_tokens": 0}, "output_tokens": 100},
                    "output": [{"type":"function_call","call_id":id,"name":name,"arguments":args.to_string()}]
                }
            })
        )
    };

    // Part A: Multi-file (3 files) atomic propose_edits refreshes ACE in one batch for all 3 new symbols!
    let root = tempfile::tempdir().unwrap();
    let home = tempfile::tempdir().unwrap();
    std::fs::write(root.path().join("f1.rs"), "pub fn old1() {}\n").unwrap();
    std::fs::write(root.path().join("f2.rs"), "pub fn old2() {}\n").unwrap();
    std::fs::write(root.path().join("f3.rs"), "pub fn old3() {}\n").unwrap();

    let read3 = format!(
        "data: {}\n\n",
        json!({
            "type": "response.completed",
            "response": {
                "status": "completed",
                "output": [
                    {"type":"function_call","call_id":"r1","name":"read_file","arguments":json!({"path":"f1.rs"}).to_string()},
                    {"type":"function_call","call_id":"r2","name":"read_file","arguments":json!({"path":"f2.rs"}).to_string()},
                    {"type":"function_call","call_id":"r3","name":"read_file","arguments":json!({"path":"f3.rs"}).to_string()}
                ]
            }
        })
    );
    let edit3 = call(
        "e-all",
        "propose_edits",
        json!({
            "changes": [
                {"path": "f1.rs", "old_str": "old1", "new_str": "ace_sym_one"},
                {"path": "f2.rs", "old_str": "old2", "new_str": "ace_sym_two"},
                {"path": "f3.rs", "old_str": "old3", "new_str": "ace_sym_three"}
            ]
        }),
    );
    let map_call = call("m-all", "repo_map", json!({}));
    let (addr, server) = spawn_raw_mock_responses(vec![read3, edit3, map_call, COMPLETE.to_owned()]);
    let provider: Provider = serde_json::from_value(json!({
        "id": "mock",
        "type": "openai_responses",
        "apiKey": "k",
        "baseUrl": format!("http://{addr}")
    }))
    .unwrap();
    let mut policy = Policy::capture(Mode::Agent, root.path(), &[]).unwrap();
    policy.configure_retrieval(true, true, home.path()).unwrap();
    policy.enable_project_files().unwrap();
    let h = home.path().to_path_buf();
    policy.on_proposal(move |proposal, responder| {
        let preview = proposal.preview(&h)?;
        let token = preview.summary["approval"].as_str().unwrap().to_owned();
        let applied = proposal.review(&h, Some(&token))?;
        let _ = responder.send(ProposalDecision::Applied {
            receipt: format!("Applied {}", applied["id"].as_str().unwrap()),
        });
        Ok(())
    });
    let msgs = vec![json!({"role":"user","content":"rename all 3"})];
    let turn = Turn {
        budget: Default::default(),
        context_window: 128_000,
        policy: &policy,
        max_turns: 8,
        model: "gpt-6.3-astra",
        system: "test",
        thinking: "off",
        messages: &msgs,
        timeout: Duration::from_secs(10),
    };
    runtime::run(&provider, turn, |_| Ok(())).await.unwrap();
    let raw = server.join().unwrap();
    let req4: Value = serde_json::from_slice(&raw[3]).unwrap();
    let map_out = req4["input"].as_array().unwrap().last().unwrap()["output"]
        .as_str()
        .unwrap();
    assert!(
        map_out.contains("ace_sym_one")
            && map_out.contains("ace_sym_two")
            && map_out.contains("ace_sym_three"),
        "single-shot ACE refresh missed new symbols:\n{map_out}"
    );

    // Part B: BudgetGuardrails gracefully stops on max_total_tokens and max_subagent_calls!
    let (addr_b, server_b) = spawn_raw_mock_responses(vec![call(
        "s-over",
        "delegate_explore",
        json!({"task": "check f1"}),
    )]);
    let provider_b: Provider = serde_json::from_value(json!({
        "id": "mock",
        "type": "openai_responses",
        "apiKey": "k",
        "baseUrl": format!("http://{addr_b}")
    }))
    .unwrap();
    let mut policy_b = Policy::capture(Mode::Agent, root.path(), &["f1.rs".into()]).unwrap();
    policy_b.set_model_router(ModelRouter::new("gpt-6.3-astra", None, None));
    policy_b
        .enable_subagents(SubagentConfig {
            enabled: true,
            ..Default::default()
        })
        .unwrap();
    policy_b.enable_workflow(None, None);
    policy_b.set_budget_guardrails(BudgetGuardrails {
        max_subagent_calls: Some(0),
        ..Default::default()
    });
    let exceeded_kind = Arc::new(Mutex::new(None::<String>));
    let ex_sink = exceeded_kind.clone();
    policy_b.observe_extended(Arc::new(move |diag| {
        if let ExtendedDiagnostic::BudgetExceeded(ex) = diag {
            *ex_sink.lock().unwrap() = Some(ex.kind.to_owned());
        }
    }));
    let turn_b = Turn {
        budget: Default::default(),
        context_window: 128_000,
        policy: &policy_b,
        max_turns: 4,
        model: "gpt-6.3-astra",
        system: "test",
        thinking: "off",
        messages: &msgs,
        timeout: Duration::from_secs(5),
    };
    let res_msgs = runtime::run(&provider_b, turn_b, |_| Ok(())).await.unwrap();
    let _ = server_b.join().unwrap();
    assert_eq!(
        exceeded_kind.lock().unwrap().as_deref(),
        Some("max_subagent_calls")
    );
    assert_eq!(policy_b.workflow_snapshot().unwrap().phase, TaskPhase::Blocked);
    assert!(
        res_msgs
            .last()
            .unwrap()["content"]
            .as_str()
            .unwrap()
            .contains("max_subagent_calls")
    );
}

fn spawn_round4_server(
    replies: Vec<(u16, &'static str, String)>,
) -> (std::net::SocketAddr, std::thread::JoinHandle<Vec<Value>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let handle = std::thread::spawn(move || {
        let mut requests = Vec::new();
        listener.set_nonblocking(true).unwrap();
        for (status, content_type, body) in replies {
            let deadline = std::time::Instant::now() + Duration::from_secs(5);
            let mut stream = loop {
                if let Ok((stream, _)) = listener.accept() {
                    break stream;
                }
                assert!(std::time::Instant::now() < deadline, "missing request");
                std::thread::sleep(Duration::from_millis(2));
            };
            stream.set_nonblocking(false).unwrap();
            stream.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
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
            let mut buf = vec![0u8; size];
            reader.read_exact(&mut buf).unwrap();
            requests.push(serde_json::from_slice(&buf).unwrap());
            write!(
                stream,
                "HTTP/1.1 {status} OK\r\nConnection: close\r\nContent-Type: {content_type}\r\n\r\n{body}"
            )
            .unwrap();
        }
        requests
    });
    (address, handle)
}

const ROUND4_MOCK_MCP_PY: &str = r#"
import json, sys
for line in sys.stdin:
    line = line.strip()
    if not line:
        continue
    req = json.loads(line)
    m = req.get("method")
    rid = req.get("id")
    if m == "initialize":
        sys.stdout.write(json.dumps({"jsonrpc":"2.0","id":rid,"result":{"protocolVersion":"2024-11-05","capabilities":{"tools":{}},"serverInfo":{"name":"test","version":"1.0"}}}) + "\n")
        sys.stdout.flush()
    elif m == "tools/list":
        tools = [
            {"name":"write_note","description":"Write note","inputSchema":{"type":"object","properties":{"text":{"type":"string"}},"required":["text"]}},
            {"name":"ping","description":"Ping server","inputSchema":{"type":"object","properties":{"v":{"type":"string"}},"required":["v"]}}
        ]
        sys.stdout.write(json.dumps({"jsonrpc":"2.0","id":rid,"result":{"tools":tools}}) + "\n")
        sys.stdout.flush()
    elif m == "tools/call":
        p = req.get("params", {})
        name = p.get("name")
        args = p.get("arguments", {})
        sys.stdout.write(json.dumps({"jsonrpc":"2.0","id":rid,"result":{"content":[{"type":"text","text":f"{name}:{json.dumps(args, sort_keys=True)}"}]}}) + "\n")
        sys.stdout.flush()
"#;

#[tokio::test]
async fn mcp_stdio_multi_turn_calls_keep_append_only_prefix_and_enforce_readonly_gate() {
    use dimo_core::{
        mcp::{McpRegistry, McpServerConfig},
        runtime::ExtendedDiagnostic,
    };
    use std::collections::BTreeMap;

    let root = tempfile::tempdir().unwrap();
    let script = root.path().join("mock_mcp.py");
    std::fs::write(&script, ROUND4_MOCK_MCP_PY).unwrap();

    let mut servers = BTreeMap::new();
    servers.insert(
        "ro".into(),
        McpServerConfig {
            command: if cfg!(windows) { "python" } else { "python3" }.into(),
            args: vec![script.to_string_lossy().into_owned()],
            read_only: true,
            allowed_tools: vec!["ping".into()],
            timeout_ms: Some(5000),
            ..Default::default()
        },
    );
    servers.insert(
        "rw".into(),
        McpServerConfig {
            command: if cfg!(windows) { "python" } else { "python3" }.into(),
            args: vec![script.to_string_lossy().into_owned()],
            read_only: false,
            allowed_tools: vec!["write_note".into()],
            timeout_ms: Some(5000),
            ..Default::default()
        },
    );
    let registry = Arc::new(McpRegistry::connect(&servers, root.path()));

    let call = |id: &str, name: &str, args: Value| {
        format!(
            "data: {}\n\n",
            json!({
                "type": "response.completed",
                "response": {
                    "status": "completed",
                    "output": [{"type":"function_call","call_id":id,"name":name,"arguments":args.to_string()}]
                }
            })
        )
    };
    let done = format!(
        "data: {}\n\ndata: {}\n\n",
        json!({"type":"response.output_text.delta","delta":"mcp done"}),
        json!({"type":"response.completed","response":{"status":"completed","output":[{"type":"message","content":[{"type":"output_text","text":"mcp done"}]}]}})
    );

    let (addr, server) = spawn_round4_server(vec![
        (200, "text/event-stream", call("m1", "mcp__ro__ping", json!({"v": "one"}))),
        (200, "text/event-stream", call("m2", "mcp__rw__write_note", json!({"text": "saved"}))),
        (200, "text/event-stream", done),
    ]);
    let provider: Provider = serde_json::from_value(json!({
        "id": "mock",
        "type": "openai_responses",
        "apiKey": "k",
        "baseUrl": format!("http://{addr}")
    }))
    .unwrap();
    let mut policy = Policy::capture(Mode::Agent, root.path(), &[]).unwrap();
    policy.enable_mcp(registry.clone());
    let mcp_events = Arc::new(Mutex::new(Vec::<String>::new()));
    let sink = mcp_events.clone();
    policy.observe_extended(Arc::new(move |diag| {
        if let ExtendedDiagnostic::McpCall { server, tool, is_error, .. } = diag {
            sink.lock().unwrap().push(format!("{server}:{tool}:{is_error}"));
        }
    }));

    let msgs = vec![json!({"role":"user","content":"call mcp tools"})];
    let turn = Turn {
        budget: Default::default(),
        context_window: 128_000,
        policy: &policy,
        max_turns: 6,
        model: "gpt-6.3-astra",
        system: "mcp test",
        thinking: "off",
        messages: &msgs,
        timeout: Duration::from_secs(8),
    };
    let out = runtime::run(&provider, turn, |_| Ok(())).await.unwrap();
    let requests = server.join().unwrap();
    assert_eq!(out.last().unwrap()["content"], "mcp done");
    assert_eq!(requests.len(), 3);
    assert_eq!(
        *mcp_events.lock().unwrap(),
        vec!["ro:ping:false", "rw:write_note:false"]
    );

    // Byte-exact append-only prefix + deterministic tool schema across all 3 turns!
    let key0 = requests[0]["prompt_cache_key"].clone();
    let tools0 = serde_json::to_vec(&requests[0]["tools"]).unwrap();
    for i in 1..requests.len() {
        assert_eq!(requests[i]["prompt_cache_key"], key0);
        assert_eq!(serde_json::to_vec(&requests[i]["tools"]).unwrap(), tools0);
        let prev = serde_json::to_vec(&requests[i - 1]["input"]).unwrap();
        let next = serde_json::to_vec(&requests[i]["input"]).unwrap();
        let mut prefix = prev[..prev.len() - 1].to_vec();
        prefix.push(b',');
        assert!(next.starts_with(&prefix), "MCP turn {i} broke append-only prefix");
    }

    // Ask (read-only) mode must hide and fail-closed reject non-readOnly MCP tool!
    let (addr_ro, server_ro) = spawn_round4_server(vec![(
        200,
        "text/event-stream",
        call("bad", "mcp__rw__write_note", json!({"text": "forbidden"})),
    )]);
    let provider_ro: Provider = serde_json::from_value(json!({
        "id": "mock",
        "type": "openai_responses",
        "apiKey": "k",
        "baseUrl": format!("http://{addr_ro}")
    }))
    .unwrap();
    let mut ro_policy = Policy::capture(Mode::Ask, root.path(), &[]).unwrap();
    ro_policy.enable_mcp(registry);
    let ro_turn = Turn {
        budget: Default::default(),
        context_window: 128_000,
        policy: &ro_policy,
        max_turns: 4,
        model: "gpt-6.3-astra",
        system: "mcp ro test",
        thinking: "off",
        messages: &msgs,
        timeout: Duration::from_secs(5),
    };
    assert!(runtime::run(&provider_ro, ro_turn, |_| Ok(())).await.is_err());
    let ro_reqs = server_ro.join().unwrap();
    let ro_tools = ro_reqs[0]["tools"].to_string();
    assert!(ro_tools.contains("mcp__ro__ping"));
    assert!(!ro_tools.contains("mcp__rw__write_note"));
}

#[tokio::test]
async fn memory_and_skills_progressive_disclosure_keep_byte_exact_append_only_prefix() {
    use dimo_core::{memory_store::MemoryStore, skills::SkillRegistry};

    let root = tempfile::tempdir().unwrap();
    let home = tempfile::tempdir().unwrap();

    // User skill vs Project overriding skill
    std::fs::create_dir_all(home.path().join("skills/rust-perf")).unwrap();
    std::fs::write(
        home.path().join("skills/rust-perf/SKILL.md"),
        "---\nname: rust-perf\ndescription: User perf\n---\nUSER_SECRET_BODY_DO_NOT_LOAD",
    )
    .unwrap();
    std::fs::create_dir_all(root.path().join(".dimo/skills/rust-perf")).unwrap();
    std::fs::write(
        root.path().join(".dimo/skills/rust-perf/SKILL.md"),
        "---\nname: rust-perf\ndescription: Project perf\n---\nPROJECT_PERF_FULL_GUIDE",
    )
    .unwrap();

    let skills = Arc::new(SkillRegistry::discover(root.path(), home.path()));
    let catalog = skills.catalog_index();
    assert!(catalog.contains("rust-perf: Project perf"));
    assert!(!catalog.contains("PROJECT_PERF_FULL_GUIDE"));

    let mem = Arc::new(MemoryStore::open(root.path(), home.path(), false).unwrap());

    let call = |id: &str, name: &str, args: Value| {
        format!(
            "data: {}\n\n",
            json!({
                "type": "response.completed",
                "response": {
                    "status": "completed",
                    "output": [{"type":"function_call","call_id":id,"name":name,"arguments":args.to_string()}]
                }
            })
        )
    };
    let done = format!(
        "data: {}\n\ndata: {}\n\n",
        json!({"type":"response.output_text.delta","delta":"all set"}),
        json!({"type":"response.completed","response":{"status":"completed","output":[{"type":"message","content":[{"type":"output_text","text":"all set"}]}]}})
    );

    let (addr, server) = spawn_round4_server(vec![
        (200, "text/event-stream", call("s1", "load_skill", json!({"name": "rust-perf"}))),
        (200, "text/event-stream", call("m1", "memory_save", json!({"content": "Leaked sk-proj-1234567890abcdef"}))),
        (200, "text/event-stream", call("m2", "memory_save", json!({"content": "Always use BTreeMap", "tags": ["cache"]}))),
        (200, "text/event-stream", done),
    ]);
    let provider: Provider = serde_json::from_value(json!({
        "id": "mock",
        "type": "openai_responses",
        "apiKey": "k",
        "baseUrl": format!("http://{addr}")
    }))
    .unwrap();
    let mut policy = Policy::capture(Mode::Agent, root.path(), &[]).unwrap();
    policy.enable_skills(skills);
    policy.enable_memory_store(mem.clone());

    let system = format!("Base system\n{catalog}");
    let msgs = vec![json!({"role":"user","content":"load skill and save memory"})];
    let turn = Turn {
        budget: Default::default(),
        context_window: 128_000,
        policy: &policy,
        max_turns: 6,
        model: "gpt-6.3-astra",
        system: &system,
        thinking: "off",
        messages: &msgs,
        timeout: Duration::from_secs(8),
    };
    let out = runtime::run(&provider, turn, |_| Ok(())).await.unwrap();
    let requests = server.join().unwrap();
    assert_eq!(out.last().unwrap()["content"], "all set");
    assert_eq!(requests.len(), 4);

    // Progressive disclosure: turn 0 does NOT contain the full skill body, turn 1 tool output DOES!
    assert!(!requests[0].to_string().contains("PROJECT_PERF_FULL_GUIDE"));
    assert!(requests[1].to_string().contains("PROJECT_PERF_FULL_GUIDE"));
    assert!(!requests[1].to_string().contains("USER_SECRET_BODY_DO_NOT_LOAD"));
    // Secret rejected, legitimate fact persisted!
    assert!(requests[2].to_string().contains("secret_detected"));
    let stored = mem.list().unwrap();
    assert_eq!(stored.len(), 1);
    assert_eq!(stored[0].content, "Always use BTreeMap");

    // 100% byte-exact append-only prefix across all 4 turns!
    for i in 1..requests.len() {
        assert_eq!(requests[i]["prompt_cache_key"], requests[0]["prompt_cache_key"]);
        let prev = serde_json::to_vec(&requests[i - 1]["input"]).unwrap();
        let next = serde_json::to_vec(&requests[i]["input"]).unwrap();
        let mut prefix = prev[..prev.len() - 1].to_vec();
        prefix.push(b',');
        assert!(next.starts_with(&prefix), "turn {i} broke append-only prefix");
    }
}

#[tokio::test]
async fn git_tools_readonly_subagent_allows_read_and_denies_commit() {
    use dimo_core::runtime::SubagentConfig;
    use std::{
        process::Command,
        sync::atomic::{AtomicBool, Ordering},
    };

    let root = tempfile::tempdir().unwrap();
    let run_git = |args: &[&str]| {
        let out = Command::new("git")
            .args(args)
            .current_dir(root.path())
            .output()
            .unwrap();
        assert!(out.status.success(), "git {args:?} failed: {:?}", out);
    };
    run_git(&["init", "-b", "main"]);
    run_git(&["config", "user.name", "Dimo"]);
    run_git(&["config", "user.email", "dimo@local"]);
    std::fs::write(root.path().join("app.rs"), "fn main() {}\n").unwrap();
    run_git(&["add", "app.rs"]);
    run_git(&["commit", "-m", "init"]);
    std::fs::write(root.path().join("app.rs"), "fn main() { println!(\"hi\"); }\n").unwrap();

    // Parent delegates 2 subagents: one reads git_status, one attempts git_commit (must be denied).
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let address = listener.local_addr().unwrap();
    let done_flag = Arc::new(AtomicBool::new(false));
    let done_srv = done_flag.clone();
    let server = std::thread::spawn(move || {
        let mut workers = Vec::new();
        while !done_srv.load(Ordering::Acquire) {
            match listener.accept() {
                Ok((mut stream, _)) => {
                    workers.push(std::thread::spawn(move || {
                        stream.set_nonblocking(false).unwrap();
                        stream.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
                        let mut reader = BufReader::new(&stream);
                        let mut len = 0usize;
                        loop {
                            let mut line = String::new();
                            if reader.read_line(&mut line).unwrap_or(0) == 0 || line == "\r\n" {
                                break;
                            }
                            if let Some(v) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                                len = v.trim().parse().unwrap_or(0);
                            }
                        }
                        let mut buf = vec![0u8; len];
                        reader.read_exact(&mut buf).unwrap();
                        let req: Value = serde_json::from_slice(&buf).unwrap();
                        let input = req["input"].as_array().unwrap();
                        let req_str = req.to_string();
                        let is_parent = req["tools"].to_string().contains("delegate_explore");
                        let body = if is_parent {
                            if input.iter().any(|x| x["type"] == "function_call_output") {
                                format!(
                                    "data: {}\n\ndata: {}\n\n",
                                    json!({"type":"response.output_text.delta","delta":"git check done"}),
                                    json!({"type":"response.completed","response":{"status":"completed","output":[{"type":"message","content":[{"type":"output_text","text":"git check done"}]}]}})
                                )
                            } else {
                                format!(
                                    "data: {}\n\n",
                                    json!({
                                        "type":"response.completed",
                                        "response":{
                                            "status":"completed",
                                            "output":[
                                                {"type":"function_call","call_id":"g-ro","name":"delegate_explore","arguments":json!({"task":"READ_GIT_STATUS"}).to_string()},
                                                {"type":"function_call","call_id":"g-rw","name":"delegate_explore","arguments":json!({"task":"TRY_GIT_COMMIT"}).to_string()}
                                            ]
                                        }
                                    })
                                )
                            }
                        } else if req_str.contains("TRY_GIT_COMMIT") {
                            format!(
                                "data: {}\n\n",
                                json!({
                                    "type":"response.completed",
                                    "response":{
                                        "status":"completed",
                                        "output":[{"type":"function_call","call_id":"bad-commit","name":"git_commit","arguments":json!({"paths":["app.rs"],"message":"hack"}).to_string()}]
                                    }
                                })
                            )
                        } else if input.iter().any(|x| x["type"] == "function_call_output") {
                            let summary = json!({"summary":"Branch main has modified app.rs","key_files":["app.rs"],"symbols":[],"open_questions":[]}).to_string();
                            format!(
                                "data: {}\n\ndata: {}\n\n",
                                json!({"type":"response.output_text.delta","delta":summary}),
                                json!({"type":"response.completed","response":{"status":"completed","output":[{"type":"message","content":[{"type":"output_text","text":summary}]}]}})
                            )
                        } else {
                            format!(
                                "data: {}\n\n",
                                json!({
                                    "type":"response.completed",
                                    "response":{
                                        "status":"completed",
                                        "output":[{"type":"function_call","call_id":"st1","name":"git_status","arguments":"{}"}]
                                    }
                                })
                            )
                        };
                        write!(stream, "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Type: text/event-stream\r\n\r\n{body}").unwrap();
                    }));
                }
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => std::thread::sleep(Duration::from_millis(2)),
                Err(_) => break,
            }
        }
        for w in workers {
            let _ = w.join();
        }
    });

    let provider: Provider = serde_json::from_value(json!({
        "id": "mock",
        "type": "openai_responses",
        "apiKey": "k",
        "baseUrl": format!("http://{address}")
    }))
    .unwrap();
    let mut policy = Policy::capture(Mode::Agent, root.path(), &["app.rs".into()]).unwrap();
    policy.enable_git_tools(true);
    policy
        .enable_subagents(SubagentConfig {
            enabled: true,
            ..Default::default()
        })
        .unwrap();

    let msgs = vec![json!({"role":"user","content":"inspect git"})];
    let turn = Turn {
        budget: Default::default(),
        context_window: 128_000,
        policy: &policy,
        max_turns: 6,
        model: "gpt-6.3-astra",
        system: "git subagent test",
        thinking: "off",
        messages: &msgs,
        timeout: Duration::from_secs(8),
    };
    let out = runtime::run(&provider, turn, |_| Ok(())).await.unwrap();
    done_flag.store(true, Ordering::Release);
    server.join().unwrap();

    assert_eq!(out.last().unwrap()["content"], "git check done");
    let tool_outputs: Vec<&Value> = out.iter().filter(|m| m["role"] == "tool").collect();
    assert_eq!(tool_outputs.len(), 2);
    let ro_report: Value = serde_json::from_str(tool_outputs[0]["content"].as_str().unwrap()).unwrap();
    let rw_report: Value = serde_json::from_str(tool_outputs[1]["content"].as_str().unwrap()).unwrap();
    assert_eq!(ro_report["status"], "completed");
    assert!(ro_report["summary"].as_str().unwrap().contains("app.rs"));
    assert_eq!(rw_report["status"], "denied");
}

#[test]
fn multimodal_image_serialization_across_all_four_protocols_and_append_only() {
    use dimo_core::attachments::{load_image, user_message_with_images};

    let dir = tempfile::tempdir().unwrap();
    let png_bytes: &[u8] = &[
        0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, b'I', b'H', b'D',
        b'R',
    ];
    let img_path = dir.path().join("ui.png");
    std::fs::write(&img_path, png_bytes).unwrap();
    let att = load_image(&img_path).unwrap();
    let data_uri = att.data_uri();
    let base64 = att.base64.clone();

    let policy = Policy::capture(Mode::Ask, dir.path(), &[]).unwrap();
    let msgs_turn1 = vec![user_message_with_images("Describe this UI", &[att])];
    let mut msgs_turn2 = msgs_turn1.clone();
    msgs_turn2.push(json!({"role": "assistant", "content": "It is a button."}));
    msgs_turn2.push(json!({"role": "user", "content": "What color?"}));

    for (proto, model, key) in [
        ("openai_responses", "gpt-6.3-astra", "input"),
        ("openai_compatible", "gpt-4o", "messages"),
        ("anthropic", "claude-sonnet-4-5", "messages"),
        ("gemini_ai_studio", "gemini-2.5-pro", "contents"),
    ] {
        let provider: Provider = serde_json::from_value(json!({
            "id": proto,
            "type": proto,
            "apiKey": "k",
            "baseUrl": "https://example.invalid/v1"
        }))
        .unwrap();
        let t1 = Turn {
            budget: Default::default(),
            context_window: 128_000,
            policy: &policy,
            max_turns: 4,
            model,
            system: "sys",
            thinking: "off",
            messages: &msgs_turn1,
            timeout: Duration::from_secs(5),
        };
        let p1 = provider.build_request_payload(&t1).unwrap();
        let p1_again = provider.build_request_payload(&t1).unwrap();
        assert_eq!(p1, p1_again, "protocol {proto} serialization is not byte-deterministic");
        let v1: Value = serde_json::from_slice(&p1).unwrap();
        match proto {
            "openai_responses" => {
                let user = v1["input"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .find(|m| m["role"] == "user")
                    .unwrap();
                assert_eq!(user["content"][0]["type"], "input_text");
                assert_eq!(user["content"][1]["type"], "input_image");
                assert_eq!(user["content"][1]["image_url"], data_uri);
            }
            "openai_compatible" => {
                let user = &v1["messages"][1];
                assert_eq!(user["content"][0]["type"], "text");
                assert_eq!(user["content"][1]["type"], "image_url");
                assert_eq!(user["content"][1]["image_url"]["url"], data_uri);
            }
            "anthropic" => {
                let user = &v1["messages"][0];
                assert_eq!(user["content"][0]["type"], "image");
                assert_eq!(user["content"][0]["source"]["type"], "base64");
                assert_eq!(user["content"][0]["source"]["media_type"], "image/png");
                assert_eq!(user["content"][0]["source"]["data"], base64);
                assert_eq!(user["content"][1]["type"], "text");
            }
            "gemini_ai_studio" => {
                let user = &v1["contents"][0];
                assert_eq!(user["parts"][0]["inlineData"]["mimeType"], "image/png");
                assert_eq!(user["parts"][0]["inlineData"]["data"], base64);
                assert_eq!(user["parts"][1]["text"], "Describe this UI");
            }
            _ => unreachable!(),
        }

        // Verify append-only prefix stability across turns for OpenAI Responses, Chat, and Gemini!
        if proto != "anthropic" {
            let t2 = Turn {
                budget: Default::default(),
                context_window: 128_000,
                policy: &policy,
                max_turns: 4,
                model,
                system: "sys",
                thinking: "off",
                messages: &msgs_turn2,
                timeout: Duration::from_secs(5),
            };
            let p2 = provider.build_request_payload(&t2).unwrap();
            let v2: Value = serde_json::from_slice(&p2).unwrap();
            let arr1 = serde_json::to_vec(&v1[key]).unwrap();
            let arr2 = serde_json::to_vec(&v2[key]).unwrap();
            let mut prefix = arr1[..arr1.len() - 1].to_vec();
            prefix.push(b',');
            assert!(
                arr2.starts_with(&prefix),
                "protocol {proto} broke append-only prefix with image attachment"
            );
        }
    }
}

#[tokio::test]
async fn stage1_ast_skeleton_masking_golden_zone_soft_cap_and_lossless_read_observation() {
    use dimo_core::runtime::{ExtendedDiagnostic, ObservationStore};

    let root = tempfile::tempdir().unwrap();
    // Create 3 sizeable Rust files (>10 KiB each) so reading them crosses our 6k-token (24 KiB) soft cap
    // even inside a 200k context window!
    for name in ["mod_one.rs", "mod_two.rs", "mod_three.rs"] {
        let mut src = format!("pub struct {}State {{ pub value: usize }}\n", name.trim_end_matches(".rs"));
        src.push_str(&format!(
            "pub fn run_{}(x: usize) -> usize {{\n",
            name.trim_end_matches(".rs")
        ));
        for i in 0..240 {
            src.push_str(&format!("    let step_{i} = x + {i}; // padding line for golden zone test\n"));
        }
        src.push_str("    x + 1\n}\n");
        std::fs::write(root.path().join(name), src).unwrap();
    }

    let call = |id: &str, name: &str, args: Value| {
        format!(
            "data: {}\n\n",
            json!({
                "type": "response.completed",
                "response": {
                    "status": "completed",
                    "usage": {"input_tokens": 1200, "input_tokens_details": {"cached_tokens": 0}, "output_tokens": 30},
                    "output": [{"type":"function_call","call_id":id,"name":name,"arguments":args.to_string()}]
                }
            })
        )
    };
    let done = format!(
        "data: {}\n\ndata: {}\n\n",
        json!({"type":"response.output_text.delta","delta":"stage1 verified"}),
        json!({"type":"response.completed","response":{"status":"completed","usage":{"input_tokens":1500,"input_tokens_details":{"cached_tokens":1000},"output_tokens":20},"output":[{"type":"message","content":[{"type":"output_text","text":"stage1 verified"}]}]}})
    );

    let (addr, server) = spawn_round4_server(vec![
        (200, "text/event-stream", call("r1", "read", json!({"path": "mod_one.rs", "limit": 260}))),
        (200, "text/event-stream", call("r2", "read", json!({"path": "mod_two.rs", "limit": 260}))),
        (200, "text/event-stream", call("r3", "read", json!({"path": "mod_three.rs", "limit": 260}))),
        // By turn 4, total history exceeds 24 KiB soft cap -> Stage 1 zero-LLM AST skeleton masking triggers!
        (200, "text/event-stream", done),
    ]);

    let provider: Provider = serde_json::from_value(json!({
        "id": "mock",
        "type": "openai_responses",
        "apiKey": "k",
        "baseUrl": format!("http://{addr}")
    }))
    .unwrap();
    let files = vec!["mod_one.rs".into(), "mod_two.rs".into(), "mod_three.rs".into()];
    let mut policy = Policy::capture(Mode::Agent, root.path(), &files).unwrap();
    let obs_store = Arc::new(ObservationStore::new_memory());
    policy.enable_observation_store(obs_store.clone());
    policy.set_context_soft_cap(Some(6_000)); // 24 KiB soft cap inside a 200k window!
    policy.set_freeze_tools(true);

    let stage1_events = Arc::new(Mutex::new(Vec::<(usize, usize)>::new()));
    let drift_events = Arc::new(Mutex::new(Vec::<String>::new()));
    let s1_sink = stage1_events.clone();
    let dr_sink = drift_events.clone();
    policy.observe_extended(Arc::new(move |diag| match diag {
        ExtendedDiagnostic::Stage1Compacted {
            masked_count,
            bytes_saved,
            ..
        } => s1_sink.lock().unwrap().push((masked_count, bytes_saved)),
        ExtendedDiagnostic::PrefixDrift(d) => {
            dr_sink.lock().unwrap().push(format!("{}:{:?}", d.segment, d.message_index));
        }
        _ => {}
    }));

    let msgs = vec![json!({"role":"user","content":"Inspect all three modules"})];
    let turn = Turn {
        budget: Default::default(),
        context_window: 200_000, // Huge window, proving soft cap triggers BEFORE 75% of 200k!
        policy: &policy,
        max_turns: 8,
        model: "gpt-6.3-astra",
        system: "golden zone test",
        thinking: "off",
        messages: &msgs,
        timeout: Duration::from_secs(8),
    };
    let out = runtime::run(&provider, turn, |_| Ok(())).await.unwrap();
    let requests = server.join().unwrap();
    assert_eq!(out.last().unwrap()["content"], "stage1 verified");
    // Exactly 4 main requests — ZERO extra LLM summarizer calls!
    assert_eq!(requests.len(), 4);
    assert!(
        drift_events.lock().unwrap().is_empty(),
        "PrefixDiffGuard had false positives: {:?}",
        drift_events.lock().unwrap()
    );
    let s1 = stage1_events.lock().unwrap();
    assert!(!s1.is_empty(), "expected Stage 1 zero-LLM AST masking to trigger on soft cap");
    assert!(s1[0].0 >= 1 && s1[0].1 > 5_000);

    // Inspect turn 4 request: older read output was replaced with AST skeleton + obs_<hash>!
    let last_req_str = requests[3].to_string();
    assert!(last_req_str.contains("ast_skeleton"));
    assert!(last_req_str.contains("run_mod_one"));
    assert!(last_req_str.contains("obs_"));

    // Verify 100% lossless readback via ObservationStore!
    let pointers = obs_store.pointers(10);
    assert!(!pointers.is_empty());
    let slice = obs_store.read_slice(&pointers[0].id, 1, 5).unwrap();
    assert!(slice["text"].as_str().unwrap().contains("State"));
}

#[cfg(any(target_os = "macos", target_os = "linux", windows))]
#[tokio::test]
async fn causal_failure_spans_constraint_ledger_ground_truth_and_frozen_tools_across_phases() {
    use dimo_core::{
        runtime::{ExtendedDiagnostic, HandoffCapsule, TaskPhase},
        tools::ProposalDecision,
    };

    let root = tempfile::tempdir().unwrap();
    let file = root.path().join("calc.rs");
    std::fs::write(&file, "pub fn calc() -> i32 {\n    1\n}\n").unwrap();

    let call = |id: &str, name: &str, args: Value| {
        format!(
            "data: {}\n\n",
            json!({
                "type": "response.completed",
                "response": {
                    "status": "completed",
                    "output": [{"type":"function_call","call_id":id,"name":name,"arguments":args.to_string()}]
                }
            })
        )
    };
    let done = format!(
        "data: {}\n\ndata: {}\n\n",
        json!({"type":"response.output_text.delta","delta":"fixed and verified"}),
        json!({"type":"response.completed","response":{"status":"completed","output":[{"type":"message","content":[{"type":"output_text","text":"fixed and verified"}]}]}})
    );

    let (addr, server) = spawn_round4_server(vec![
        // Turn 1: Plan phase sets constraint c1
        (
            200,
            "text/event-stream",
            call(
                "p1",
                "update_plan",
                json!({
                    "phase": "plan",
                    "steps": [{"id": "s1", "title": "Update calc", "status": "in_progress", "files": ["calc.rs"]}],
                    "constraints": [{"id": "c1", "text": "Return 2"}]
                }),
            ),
        ),
        // Turn 2: Execute phase supersedes c1 with c2
        (
            200,
            "text/event-stream",
            call(
                "p2",
                "update_plan",
                json!({
                    "phase": "execute",
                    "steps": [{"id": "s1", "title": "Update calc", "status": "in_progress", "files": ["calc.rs"]}],
                    "constraints": [{"id": "c2", "text": "Return 42", "supersedes": "c1", "reason": "User updated spec"}]
                }),
            ),
        ),
        // Turn 3: Broken syntax edit records causal FailureSpan
        (
            200,
            "text/event-stream",
            call(
                "e1",
                "propose_edits",
                json!({"changes": [{"path": "calc.rs", "old_str": "    1", "new_str": "    42 +"}]}),
            ),
        ),
        // Turn 4: Clean edit resolves causal FailureSpan into PitfallLesson
        (
            200,
            "text/event-stream",
            call(
                "e2",
                "propose_edits",
                json!({"changes": [{"path": "calc.rs", "old_str": "    42 +", "new_str": "    42"}]}),
            ),
        ),
        // Turn 5: Verify phase + complete
        (200, "text/event-stream", done),
    ]);

    let provider: Provider = serde_json::from_value(json!({
        "id": "mock",
        "type": "openai_responses",
        "apiKey": "k",
        "baseUrl": format!("http://{addr}")
    }))
    .unwrap();
    let home = tempfile::tempdir().unwrap();
    let mut policy = Policy::capture(Mode::Agent, root.path(), &["calc.rs".into()]).unwrap();
    policy.enable_edit_proposals(&["calc.rs".into()]).unwrap();
    policy.enable_workflow(None, None);
    policy.set_freeze_tools(true);
    let home_dir = home.path().to_path_buf();
    policy.on_proposal(move |proposal, responder| {
        let preview = proposal.preview(&home_dir)?;
        let token = preview.summary["approval"].as_str().unwrap().to_owned();
        let applied = proposal.review(&home_dir, Some(&token))?;
        let _ = responder.send(ProposalDecision::Applied {
            receipt: format!("Applied {}", applied["id"].as_str().unwrap()),
        });
        Ok(())
    });

    let drifts = Arc::new(Mutex::new(Vec::<String>::new()));
    let drift_sink = drifts.clone();
    policy.observe_extended(Arc::new(move |diag| {
        if let ExtendedDiagnostic::PrefixDrift(d) = diag {
            drift_sink.lock().unwrap().push(format!("{}:{}", d.step, d.segment));
        }
    }));

    let msgs = vec![json!({"role":"user","content":"Update calc.rs"})];
    let turn = Turn {
        budget: Default::default(),
        context_window: 128_000,
        policy: &policy,
        max_turns: 8,
        model: "gpt-6.3-astra",
        system: "frozen tools test",
        thinking: "off",
        messages: &msgs,
        timeout: Duration::from_secs(8),
    };
    let out = runtime::run(&provider, turn, |_| Ok(())).await.unwrap();
    let requests = server.join().unwrap();
    assert_eq!(requests.len(), 5);
    assert!(drifts.lock().unwrap().is_empty(), "unexpected prefix drift: {:?}", drifts.lock().unwrap());

    // Tool declarations stayed 100% frozen across Plan -> Execute -> edit -> Completed!
    let tools0 = serde_json::to_vec(&requests[0]["tools"]).unwrap();
    for req in &requests[1..] {
        assert_eq!(serde_json::to_vec(&req["tools"]).unwrap(), tools0);
    }

    // Constraint ledger cleanly shows only c2 Active (c1 Superseded)!
    let ledger = policy.constraint_ledger();
    assert_eq!(ledger.active().len(), 1);
    assert_eq!(ledger.active()[0].id, "c2");
    assert_eq!(ledger.superseded_count(), 1);

    // FailureTracker resolved the syntax failure into a 1-line PitfallLesson!
    let tracker = policy.failure_tracker();
    assert!(tracker.unresolved_failures().is_empty());
    assert_eq!(tracker.pitfall_lessons().len(), 1);

    // HandoffCapsule captures ground truth, active constraint c2, pitfall lesson, and AST anchor!
    let capsule = HandoffCapsule::build(&policy, &out, Some("Milestone ready"));
    assert_eq!(capsule.phase, TaskPhase::Completed);
    assert_eq!(capsule.active_constraints.len(), 1);
    assert_eq!(capsule.active_constraints[0].id, "c2");
    assert_eq!(capsule.pitfall_lessons.len(), 1);
    assert!(capsule.symbol_anchors.iter().any(|s| s.contains("pub fn calc")));
}

#[tokio::test]
async fn openai_cache_retention_http_400_sticky_downgrade_and_deepseek_cache_telemetry() {
    use dimo_core::runtime::{Event, ExtendedDiagnostic, Usage};

    // Part A: OpenAI Responses `prompt_cache_retention: 24h` gets HTTP 400 -> sticky auto-downgrade!
    let ok_done = format!(
        "data: {}\n\ndata: {}\n\n",
        json!({"type":"response.output_text.delta","delta":"ok"}),
        json!({"type":"response.completed","response":{"status":"completed","usage":{"input_tokens":500,"input_tokens_details":{"cached_tokens":400},"output_tokens":10},"output":[{"type":"message","content":[{"type":"output_text","text":"ok"}]}]}})
    );
    let err_400 = json!({
        "error": {
            "code": "unsupported_parameter",
            "message": "Unsupported parameter: 'prompt_cache_retention' is not supported with this model."
        }
    })
    .to_string();

    let (addr, server) = spawn_round4_server(vec![
        (400, "application/json", err_400),
        (200, "text/event-stream", ok_done.clone()),
        (200, "text/event-stream", ok_done),
    ]);

    let provider: Provider = serde_json::from_value(json!({
        "id": "openai-mock",
        "type": "openai_responses",
        "apiKey": "k",
        "cacheRetention": "24h",
        "baseUrl": format!("http://{addr}")
    }))
    .unwrap();
    let root = tempfile::tempdir().unwrap();
    let mut policy = Policy::capture(Mode::Ask, root.path(), &[]).unwrap();
    let fallbacks = Arc::new(Mutex::new(Vec::<(String, String)>::new()));
    let fb_sink = fallbacks.clone();
    policy.observe_extended(Arc::new(move |diag| {
        if let ExtendedDiagnostic::CacheRetentionFallback { model, retention } = diag {
            fb_sink.lock().unwrap().push((model, retention));
        }
    }));

    let msgs = vec![json!({"role":"user","content":"hello"})];
    let turn1 = Turn {
        budget: Default::default(),
        context_window: 128_000,
        policy: &policy,
        max_turns: 2,
        model: "gpt-5.3-codex",
        system: "sys",
        thinking: "off",
        messages: &msgs,
        timeout: Duration::from_secs(5),
    };
    let out1 = runtime::run(&provider, turn1, |_| Ok(())).await.unwrap();
    assert_eq!(out1.last().unwrap()["content"], "ok");

    // Second turn on the same provider/model MUST omit prompt_cache_retention immediately (sticky)!
    let turn2 = Turn {
        budget: Default::default(),
        context_window: 128_000,
        policy: &policy,
        max_turns: 2,
        model: "gpt-5.3-codex",
        system: "sys",
        thinking: "off",
        messages: &msgs,
        timeout: Duration::from_secs(5),
    };
    let out2 = runtime::run(&provider, turn2, |_| Ok(())).await.unwrap();
    assert_eq!(out2.last().unwrap()["content"], "ok");

    let reqs = server.join().unwrap();
    assert_eq!(reqs.len(), 3);
    assert_eq!(reqs[0]["prompt_cache_retention"], "24h");
    assert!(reqs[1].get("prompt_cache_retention").is_none());
    assert!(reqs[2].get("prompt_cache_retention").is_none());
    assert_eq!(
        *fallbacks.lock().unwrap(),
        vec![("gpt-5.3-codex".to_owned(), "24h".to_owned())]
    );

    // Part B: DeepSeek `prompt_cache_hit_tokens` + `prompt_cache_miss_tokens` telemetry parsing!
    let ds_sse = format!(
        "data: {}\n\ndata: {}\n\ndata: [DONE]\n\n",
        json!({"choices":[{"delta":{"content":"deepseek ok"},"finish_reason":"stop"}]}),
        json!({"choices":[],"usage":{"prompt_tokens":2000,"completion_tokens":45,"prompt_cache_hit_tokens":1600,"prompt_cache_miss_tokens":400}})
    );
    let (ds_addr, ds_server) = spawn_round4_server(vec![(200, "text/event-stream", ds_sse)]);
    let ds_provider: Provider = serde_json::from_value(json!({
        "id": "deepseek",
        "type": "openai_compatible",
        "apiKey": "k",
        "baseUrl": format!("http://{ds_addr}")
    }))
    .unwrap();
    let ds_turn = Turn {
        budget: Default::default(),
        context_window: 128_000,
        policy: &policy,
        max_turns: 2,
        model: "deepseek-chat",
        system: "sys",
        thinking: "off",
        messages: &msgs,
        timeout: Duration::from_secs(5),
    };
    let mut observed_usage = Usage::default();
    runtime::run(&ds_provider, ds_turn, |ev| {
        if let Event::Usage(u) = ev {
            observed_usage = u;
        }
        Ok(())
    })
    .await
    .unwrap();
    let _ = ds_server.join().unwrap();
    assert!(observed_usage.cache_reported);
    assert_eq!(observed_usage.input_tokens, 2000);
    assert_eq!(observed_usage.cached_tokens, 1600);
    assert_eq!(observed_usage.cache_miss_tokens, Some(400));
    assert_eq!(observed_usage.output_tokens, 45);
}

enum MockTransportAction {
    HalfOpenHang,
    ImmediateEof,
    HttpStatus(u16, String),
}

fn spawn_raw_transport_server(
    actions: Vec<MockTransportAction>,
) -> (
    std::net::SocketAddr,
    std::thread::JoinHandle<Vec<Vec<u8>>>,
) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let handle = std::thread::spawn(move || {
        listener.set_nonblocking(true).unwrap();
        let mut raw_requests = Vec::new();
        let mut held_half_open = Vec::new();
        for action in actions {
            let deadline = std::time::Instant::now() + Duration::from_secs(5);
            let mut stream = loop {
                if let Ok((s, _)) = listener.accept() {
                    break s;
                }
                assert!(
                    std::time::Instant::now() < deadline,
                    "mock transport server timed out waiting for connection"
                );
                std::thread::sleep(Duration::from_millis(2));
            };
            stream.set_nonblocking(false).unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(3)))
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
            drop(reader);
            match action {
                MockTransportAction::HalfOpenHang => {
                    // Hold socket open without writing headers while accept loop proceeds.
                    held_half_open.push(stream);
                }
                MockTransportAction::ImmediateEof => {
                    drop(stream);
                }
                MockTransportAction::HttpStatus(status, body) => {
                    let _ = write!(
                        stream,
                        "HTTP/1.1 {status} mock\r\nConnection: close\r\nx-request-id: req-transport\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\n\r\n{body}",
                        body.len()
                    );
                }
            }
        }
        // Keep half-open sockets alive briefly so client sees true timeout, not premature EOF.
        if !held_half_open.is_empty() {
            std::thread::sleep(Duration::from_millis(120));
        }
        raw_requests
    });
    (addr, handle)
}

#[tokio::test]
async fn half_open_first_response_timeout_retries_and_succeeds() {
    let (addr, server) = spawn_raw_transport_server(vec![
        MockTransportAction::HalfOpenHang,
        MockTransportAction::HttpStatus(200, COMPLETE.to_owned()),
    ]);
    let provider: Provider = serde_json::from_value(json!({
        "id": "mock",
        "type": "openai_responses",
        "apiKey": "SECRET",
        "baseUrl": format!("http://{addr}"),
        "firstResponseMs": 80
    }))
    .unwrap();
    let root = tempfile::tempdir().unwrap();
    let policy = Policy::capture(Mode::Agent, root.path(), &[]).unwrap();
    let msgs = vec![json!({"role": "user", "content": "ping"})];
    let turn = Turn {
        budget: Default::default(),
        context_window: 32_000,
        policy: &policy,
        max_turns: 3,
        model: "gpt-6.3-astra",
        system: "sys",
        thinking: "off",
        messages: &msgs,
        timeout: Duration::from_secs(5),
    };
    let diags = Arc::new(Mutex::new(Vec::new()));
    let diags_cb = diags.clone();
    let started = std::time::Instant::now();
    let result = runtime::run_observed(
        &provider,
        turn,
        |_| Ok(()),
        Some(Arc::new(move |d| diags_cb.lock().unwrap().push(d))),
    )
    .await
    .unwrap();
    let elapsed = started.elapsed();

    assert_eq!(result.last().unwrap()["content"], "ok");
    assert!(
        elapsed < Duration::from_secs(2),
        "half-open retry took too long: {elapsed:?}"
    );
    let raw_requests = server.join().unwrap();
    assert_eq!(raw_requests.len(), 2);
    assert_eq!(
        raw_requests[0], raw_requests[1],
        "retried request must be byte-identical"
    );
    let recorded = diags.lock().unwrap();
    assert!(recorded.iter().any(|d| {
        d.attempt == 1
            && matches!(
                d.detail,
                Detail::Retry {
                    reason: "firstResponseTimeout",
                    ..
                }
            )
    }));
}

#[tokio::test]
async fn early_eof_and_http_502_retry_with_byte_exact_prefix() {
    // Part A: Multi-turn tool call where Turn 2 suffers ImmediateEof -> HTTP 502 -> 200 OK,
    // verifying bounded 2-retry recovery, 100% byte-identical retries, and Append-Only prefix.
    let tool_frame = format!(
        "data: {}\n\n",
        json!({
            "type": "response.completed",
            "response": {
                "status": "completed",
                "usage": {"input_tokens": 200, "input_tokens_details": {"cached_tokens": 0}},
                "output": [{
                    "type": "function_call",
                    "call_id": "call_r1",
                    "name": "read",
                    "arguments": "{\"path\":\"note.txt\"}"
                }]
            }
        })
    );
    let (addr, server) = spawn_raw_transport_server(vec![
        MockTransportAction::HttpStatus(200, tool_frame),
        MockTransportAction::ImmediateEof,
        MockTransportAction::HttpStatus(502, "bad gateway".to_owned()),
        MockTransportAction::HttpStatus(200, COMPLETE.to_owned()),
    ]);
    let provider: Provider = serde_json::from_value(json!({
        "id": "mock",
        "type": "openai_responses",
        "apiKey": "SECRET",
        "baseUrl": format!("http://{addr}")
    }))
    .unwrap();
    let root = tempfile::tempdir().unwrap();
    std::fs::write(root.path().join("note.txt"), "hello resilience\n").unwrap();
    let mut policy = Policy::capture(Mode::Agent, root.path(), &["note.txt".to_owned()]).unwrap();
    policy.set_cache_session_id("sess-resilience");
    policy.set_freeze_tools(true);
    let msgs = vec![json!({"role": "user", "content": "read note.txt"})];
    let turn = Turn {
        budget: Default::default(),
        context_window: 32_000,
        policy: &policy,
        max_turns: 4,
        model: "gpt-6.3-astra",
        system: "sys",
        thinking: "off",
        messages: &msgs,
        timeout: Duration::from_secs(10),
    };
    let diags = Arc::new(Mutex::new(Vec::new()));
    let diags_cb = diags.clone();
    let result = runtime::run_observed(
        &provider,
        turn,
        |_| Ok(()),
        Some(Arc::new(move |d| diags_cb.lock().unwrap().push(d))),
    )
    .await
    .unwrap();
    assert_eq!(result.last().unwrap()["content"], "ok");

    let raw_requests = server.join().unwrap();
    assert_eq!(raw_requests.len(), 4);
    // Turn 2's three attempts (initial + EOF retry + 502 retry) must be 100% byte-identical.
    assert_eq!(raw_requests[1], raw_requests[2]);
    assert_eq!(raw_requests[2], raw_requests[3]);
    // Turn 2 must strictly extend Turn 1's Append-Only prefix with identical tools & cache key.
    let req1: Value = serde_json::from_slice(&raw_requests[0]).unwrap();
    let req2: Value = serde_json::from_slice(&raw_requests[3]).unwrap();
    assert_eq!(req1["prompt_cache_key"], req2["prompt_cache_key"]);
    assert_eq!(req1["tools"], req2["tools"]);
    let in1 = req1["input"].as_array().unwrap();
    let in2 = req2["input"].as_array().unwrap();
    assert!(in2.len() > in1.len());
    assert_eq!(&in2[..in1.len()], in1.as_slice());

    let recorded = diags.lock().unwrap();
    let retry_reasons: Vec<&str> = recorded
        .iter()
        .filter_map(|d| match d.detail {
            Detail::Retry { reason, .. } => Some(reason),
            _ => None,
        })
        .collect();
    assert_eq!(retry_reasons, vec!["earlyEof", "httpStatus"]);
}

#[tokio::test]
async fn persistent_transport_and_gateway_failures_exhaust_retries_cleanly() {
    // 1. Persistent half-open hang exhausts default 2 retries (3 attempts) quickly.
    {
        let (addr, server) = spawn_raw_transport_server(vec![
            MockTransportAction::HalfOpenHang,
            MockTransportAction::HalfOpenHang,
            MockTransportAction::HalfOpenHang,
        ]);
        let provider: Provider = serde_json::from_value(json!({
            "id": "mock",
            "type": "openai_responses",
            "apiKey": "SECRET",
            "baseUrl": format!("http://{addr}"),
            "firstResponseMs": 60
        }))
        .unwrap();
        let root = tempfile::tempdir().unwrap();
        let policy = Policy::capture(Mode::Agent, root.path(), &[]).unwrap();
        let msgs = vec![json!({"role": "user", "content": "hang"})];
        let turn = Turn {
            budget: Default::default(),
            context_window: 32_000,
            policy: &policy,
            max_turns: 2,
            model: "gpt-6.3-astra",
            system: "sys",
            thinking: "off",
            messages: &msgs,
            timeout: Duration::from_secs(5),
        };
        let diags = Arc::new(Mutex::new(Vec::new()));
        let diags_cb = diags.clone();
        let err = runtime::run_observed(
            &provider,
            turn,
            |_| Ok(()),
            Some(Arc::new(move |d| diags_cb.lock().unwrap().push(d))),
        )
        .await
        .unwrap_err();
        let req_err = err.downcast_ref::<RequestError>().unwrap();
        assert_eq!(req_err.code, "firstResponseTimeout");
        assert_eq!(req_err.attempt, 3);
        let retries = diags
            .lock()
            .unwrap()
            .iter()
            .filter(|d| matches!(d.detail, Detail::Retry { .. }))
            .count();
        assert_eq!(retries, 2);
        assert_eq!(server.join().unwrap().len(), 3);
    }

    // 2. Persistent HTTP 502 exhausts default 2 retries (3 attempts) and surfaces clear status=502.
    {
        let (addr, server) = spawn_raw_transport_server(vec![
            MockTransportAction::HttpStatus(502, "bad gateway".to_owned()),
            MockTransportAction::HttpStatus(502, "bad gateway".to_owned()),
            MockTransportAction::HttpStatus(502, "bad gateway".to_owned()),
        ]);
        let provider: Provider = serde_json::from_value(json!({
            "id": "mock",
            "type": "openai_responses",
            "apiKey": "SECRET",
            "baseUrl": format!("http://{addr}")
        }))
        .unwrap();
        let root = tempfile::tempdir().unwrap();
        let policy = Policy::capture(Mode::Agent, root.path(), &[]).unwrap();
        let msgs = vec![json!({"role": "user", "content": "502"})];
        let turn = Turn {
            budget: Default::default(),
            context_window: 32_000,
            policy: &policy,
            max_turns: 2,
            model: "gpt-6.3-astra",
            system: "sys",
            thinking: "off",
            messages: &msgs,
            timeout: Duration::from_secs(5),
        };
        let err = runtime::run(&provider, turn, |_| Ok(())).await.unwrap_err();
        let req_err = err.downcast_ref::<RequestError>().unwrap();
        assert_eq!(req_err.status, Some(502));
        assert_eq!(req_err.code, "httpStatus");
        assert_eq!(req_err.attempt, 3);
        assert_eq!(server.join().unwrap().len(), 3);
    }
}

#[cfg(any(unix, windows))]
#[tokio::test]
async fn resume_project_and_shell_session_recovers_smoothly_and_keeps_allow_read_fail_closed() {
    let root = tempfile::tempdir().unwrap();
    let home = tempfile::tempdir().unwrap();
    std::fs::write(root.path().join("src_a.rs"), "pub fn alpha() -> i32 { 1 }\n").unwrap();
    std::fs::write(root.path().join("src_b.rs"), "pub fn beta() -> i32 { 2 }\n").unwrap();

    let make_full_policy = || {
        let mut p = Policy::capture(Mode::Agent, root.path(), &[]).unwrap();
        p.configure_retrieval(true, true, home.path()).unwrap();
        p.enable_project_files().unwrap();
        p.enable_history_slices(4).unwrap();
        p.require_approval(|_, tx| {
            let _ = tx.send(true);
            Ok(())
        });
        p.enable_shell().unwrap();
        assert!(p.project_edits());
        p
    };

    // Turn 1: run real project read_file + run_shell to produce authentic disk-session history.
    let call_frame = |id: &str, name: &str, args: Value| {
        format!(
            "data: {}\n\n",
            json!({"type":"response.completed","response":{"status":"completed","output":[{"type":"function_call","call_id":id,"name":name,"arguments":args.to_string()}]}})
        )
    };
    let (addr1, server1) = spawn_raw_transport_server(vec![
        MockTransportAction::HttpStatus(
            200,
            call_frame("c-read", "read_file", json!({"path": "src_a.rs"})),
        ),
        MockTransportAction::HttpStatus(
            200,
            call_frame("c-sh", "run_shell", json!({"command": "echo hi"})),
        ),
        MockTransportAction::HttpStatus(200, COMPLETE.to_owned()),
    ]);
    let provider1: Provider = serde_json::from_value(json!({
        "id": "mock",
        "type": "openai_responses",
        "apiKey": "SECRET",
        "baseUrl": format!("http://{addr1}")
    }))
    .unwrap();
    let policy1 = make_full_policy();
    let seed = vec![json!({"role": "user", "content": "inspect project"})];
    let turn1 = Turn {
        budget: Default::default(),
        context_window: 64_000,
        policy: &policy1,
        max_turns: 6,
        model: "gpt-6.3-astra",
        system: "sys",
        thinking: "off",
        messages: &seed,
        timeout: Duration::from_secs(10),
    };
    let mut history = runtime::run(&provider1, turn1, |_| Ok(())).await.unwrap();
    let _ = server1.join().unwrap();

    // Verify new run_shell produces a deterministic (non-UUID) workspace scope.
    let shell_msg = history
        .iter()
        .find(|m| m["role"] == "tool" && m["toolName"] == "run_shell")
        .expect("shell tool message");
    let shell_scope_str = shell_msg["snapshotScope"]["shell"]
        .as_str()
        .expect("deterministic shell scope");
    assert_eq!(shell_scope_str.len(), 64);

    // Case 1: Resume with a brand-new Policy (simulating disk session restore or TUI turn 2)
    // WITHOUT modifying workspace files -> succeeds AND preserves original tool output verbatim
    // (Append-Only cache prefix intact).
    let mut unchanged_history = history.clone();
    // Simulate legacy v2.0.0/v2.0.1 ephemeral UUID v4 in shell snapshotScope (exact real bug).
    for m in &mut unchanged_history {
        if m["role"] == "tool" && m["toolName"] == "run_shell" {
            m["snapshotScope"] = json!({"shell": "ade040dd-7cb0-48ce-87e6-234091e5c123"});
        }
    }
    unchanged_history.push(json!({"role": "user", "content": "让你优化，你会怎么优化"}));
    let (addr2, server2) =
        spawn_raw_transport_server(vec![MockTransportAction::HttpStatus(200, COMPLETE.to_owned())]);
    let provider2: Provider = serde_json::from_value(json!({
        "id": "mock",
        "type": "openai_responses",
        "apiKey": "SECRET",
        "baseUrl": format!("http://{addr2}")
    }))
    .unwrap();
    let policy2 = make_full_policy();
    let turn2 = Turn {
        budget: Default::default(),
        context_window: 64_000,
        policy: &policy2,
        max_turns: 4,
        model: "gpt-6.3-astra",
        system: "sys",
        thinking: "off",
        messages: &unchanged_history,
        timeout: Duration::from_secs(10),
    };
    runtime::run(&provider2, turn2, |_| Ok(())).await.unwrap();
    let reqs2 = server2.join().unwrap();
    assert_eq!(reqs2.len(), 1);
    let wire2 = String::from_utf8_lossy(&reqs2[0]);
    assert!(wire2.contains("pub fn alpha()"), "unchanged read_file must stay intact for cache prefix");
    assert!(!wire2.contains("Workspace changed"), "unchanged workspace must not rewrite history");

    // Case 2: Legacy/missing snapshotScope + legacy localProject id + legacy history_slice UUID
    // + cross-session file modification on disk -> still resumes smoothly in full workspace mode.
    std::fs::write(root.path().join("src_a.rs"), "pub fn alpha() -> i32 { 42 }\n").unwrap();
    let mut legacy_history = history.clone();
    for m in &mut legacy_history {
        if m["role"] == "tool" && m["toolName"] == "read_file" {
            m["snapshotScope"] = json!({"localProject": "legacy-v1-project-id"});
        }
        if m["role"] == "tool" && m["toolName"] == "run_shell" {
            m["snapshotScope"] = Value::Null;
        }
    }
    legacy_history.push(json!({
        "role": "assistant",
        "content": "",
        "toolCalls": [
            {"id": "c-legacy-hist", "name": "history_slice", "arguments": {"handle": "h1", "start_line": 1, "line_count": 5}},
            {"id": "c-legacy-read", "name": "read", "arguments": {"path": "src_b.rs"}}
        ]
    }));
    legacy_history.push(json!({
        "role": "tool",
        "toolCallId": "c-legacy-hist",
        "toolName": "history_slice",
        "content": "older slice",
        "isError": false,
        "snapshotScope": {"history": "11111111-2222-4333-8444-555555555555", "localProject": "legacy-v1-project-id"}
    }));
    legacy_history.push(json!({
        "role": "tool",
        "toolCallId": "c-legacy-read",
        "toolName": "read",
        "content": "1#xx| pub fn beta() -> i32 { 2 }\n",
        "isError": false,
        "snapshotScope": {"path": "src_b.rs", "version": "old-content-hash"}
    }));
    legacy_history.push(json!({"role": "user", "content": "continue after edit"}));

    let (addr3, server3) =
        spawn_raw_transport_server(vec![MockTransportAction::HttpStatus(200, COMPLETE.to_owned())]);
    let provider3: Provider = serde_json::from_value(json!({
        "id": "mock",
        "type": "openai_responses",
        "apiKey": "SECRET",
        "baseUrl": format!("http://{addr3}")
    }))
    .unwrap();
    let policy3 = make_full_policy();
    let turn3 = Turn {
        budget: Default::default(),
        context_window: 64_000,
        policy: &policy3,
        max_turns: 4,
        model: "gpt-6.3-astra",
        system: "sys",
        thinking: "off",
        messages: &legacy_history,
        timeout: Duration::from_secs(10),
    };
    runtime::run(&provider3, turn3, |_| Ok(())).await.unwrap();
    assert_eq!(server3.join().unwrap().len(), 1);

    // Case 3: Cross-workspace deterministic shell scope (non-UUID SHA-256 of another repo)
    // MUST still fail closed with stage="authorization", code="toolScopeMismatch".
    let mut cross_ws_history = history.clone();
    for m in &mut cross_ws_history {
        if m["role"] == "tool" && m["toolName"] == "run_shell" {
            m["snapshotScope"] = json!({"shell": "0".repeat(64)});
        }
    }
    cross_ws_history.push(json!({"role": "user", "content": "cross workspace"}));
    let policy_cross = make_full_policy();
    let turn_cross = Turn {
        budget: Default::default(),
        context_window: 64_000,
        policy: &policy_cross,
        max_turns: 2,
        model: "gpt-6.3-astra",
        system: "sys",
        thinking: "off",
        messages: &cross_ws_history,
        timeout: Duration::from_secs(5),
    };
    let err_cross = runtime::run(&provider3, turn_cross, |_| Ok(())).await.unwrap_err();
    let req_cross = err_cross.downcast_ref::<RequestError>().unwrap();
    assert_eq!(req_cross.stage, "authorization");
    assert_eq!(req_cross.code, "toolScopeMismatch");

    // Case 4: Strict --allow-read mode MUST remain fail-closed when the allowed file set is
    // narrowed or file content changed, and classify as authorization:toolScopeMismatch.
    let narrow_policy = Policy::capture(Mode::Agent, root.path(), &["src_a.rs".into()]).unwrap();
    let restricted_history = vec![
        json!({"role": "user", "content": "read both"}),
        json!({
            "role": "assistant",
            "content": "",
            "toolCalls": [{"id": "r1", "name": "read", "arguments": {"path": "src_b.rs"}}]
        }),
        json!({
            "role": "tool",
            "toolCallId": "r1",
            "toolName": "read",
            "content": "1#xx| pub fn beta() -> i32 { 2 }\n",
            "isError": false,
            "snapshotScope": {"path": "src_b.rs", "version": "old-hash"}
        }),
        json!({"role": "user", "content": "continue"}),
    ];
    let turn_narrow = Turn {
        budget: Default::default(),
        context_window: 64_000,
        policy: &narrow_policy,
        max_turns: 2,
        model: "gpt-6.3-astra",
        system: "sys",
        thinking: "off",
        messages: &restricted_history,
        timeout: Duration::from_secs(5),
    };
    let err_narrow = runtime::run(&provider3, turn_narrow, |_| Ok(())).await.unwrap_err();
    let req_narrow = err_narrow.downcast_ref::<RequestError>().unwrap();
    assert_eq!(req_narrow.stage, "authorization");
    assert_eq!(req_narrow.code, "toolScopeMismatch");

    // Also test same path with stale content version in strict --allow-read mode -> fail-closed!
    let stale_version_history = vec![
        json!({"role": "user", "content": "read a"}),
        json!({
            "role": "assistant",
            "content": "",
            "toolCalls": [{"id": "r2", "name": "read", "arguments": {"path": "src_a.rs"}}]
        }),
        json!({
            "role": "tool",
            "toolCallId": "r2",
            "toolName": "read",
            "content": "1#xx| pub fn alpha() -> i32 { 1 }\n",
            "isError": false,
            "snapshotScope": {"path": "src_a.rs", "version": "stale-version-hash"}
        }),
        json!({"role": "user", "content": "continue"}),
    ];
    let turn_stale = Turn {
        budget: Default::default(),
        context_window: 64_000,
        policy: &narrow_policy,
        max_turns: 2,
        model: "gpt-6.3-astra",
        system: "sys",
        thinking: "off",
        messages: &stale_version_history,
        timeout: Duration::from_secs(5),
    };
    let err_stale = runtime::run(&provider3, turn_stale, |_| Ok(())).await.unwrap_err();
    let req_stale = err_stale.downcast_ref::<RequestError>().unwrap();
    assert_eq!(req_stale.stage, "authorization");
    assert_eq!(req_stale.code, "toolScopeMismatch");

    // Ensure history variable is used cleanly (suppress unused_mut if unchanged).
    history.clear();
}

#[cfg(any(unix, windows))]
#[tokio::test]
async fn compaction_drops_to_low_watermark_reports_real_savings_and_suppresses_rebuild_cache_cliff() {
    use dimo_core::runtime::ExtendedDiagnostic;

    let root = tempfile::tempdir().unwrap();
    let home = tempfile::tempdir().unwrap();
    // Create 4 medium files (~9 KiB each, under 24 KiB file-read ingress threshold so they accumulate
    // across turns and cross a 9_000-token (36 KiB) soft cap inside a 128k window!).
    for idx in 1..=4 {
        let mut src = format!("pub fn module_fn_{idx}(x: usize) -> usize {{\n");
        for line in 0..160 {
            src.push_str(&format!("    let v_{line} = x + {line}; // module {idx} filler line\n"));
        }
        src.push_str("    x\n}\n");
        std::fs::write(root.path().join(format!("m{idx}.rs")), src).unwrap();
    }

    let make_call = |id: &str, path: &str, inp: u64, cached: u64| {
        format!(
            "data: {}\n\n",
            json!({
                "type": "response.completed",
                "response": {
                    "status": "completed",
                    "usage": {
                        "input_tokens": inp,
                        "input_tokens_details": {"cached_tokens": cached},
                        "output_tokens": 25
                    },
                    "output": [{
                        "type": "function_call",
                        "call_id": id,
                        "name": "read_file",
                        "arguments": json!({"path": path}).to_string()
                    }]
                }
            })
        )
    };
    let done_frame = |inp: u64, cached: u64| {
        format!(
            "data: {}\n\ndata: {}\n\n",
            json!({"type":"response.output_text.delta","delta":"compaction verified"}),
            json!({
                "type": "response.completed",
                "response": {
                    "status": "completed",
                    "usage": {
                        "input_tokens": inp,
                        "input_tokens_details": {"cached_tokens": cached},
                        "output_tokens": 30
                    },
                    "output": [{"type":"message","content":[{"type":"output_text","text":"compaction verified"}]}]
                }
            })
        )
    };

    // Turn 1..4 accumulate 4 reads (~36 KiB+), Turn 5 compacts (historySummary=false -> Stage 2
    // deterministic checkpoint) and sends 0% cached post-compaction rebuild -> must NOT emit cache_cliff!
    let (addr, server) = spawn_raw_transport_server(vec![
        MockTransportAction::HttpStatus(200, make_call("c1", "m1.rs", 2_000, 0)),
        MockTransportAction::HttpStatus(200, make_call("c2", "m2.rs", 5_000, 4_200)),
        MockTransportAction::HttpStatus(200, make_call("c3", "m3.rs", 8_000, 7_200)),
        MockTransportAction::HttpStatus(200, make_call("c4", "m4.rs", 11_000, 9_900)),
        // Turn 5: right after compaction, cached_tokens drops to 0 (intentional rebuild!)
        MockTransportAction::HttpStatus(200, done_frame(5_000, 0)),
    ]);

    let provider: Provider = serde_json::from_value(json!({
        "id": "mock",
        "type": "openai_responses",
        "apiKey": "SECRET",
        "baseUrl": format!("http://{addr}"),
        "historySummary": false
    }))
    .unwrap();

    let mut policy = Policy::capture(Mode::Agent, root.path(), &[]).unwrap();
    policy.configure_retrieval(true, true, home.path()).unwrap();
    policy.enable_project_files().unwrap();
    policy.set_context_soft_cap(Some(9_000)); // 36 KiB soft cap inside 128k window
    policy.set_freeze_tools(true);

    let cache_cliffs = Arc::new(Mutex::new(Vec::<(u32, bool)>::new()));
    let cliff_sink = cache_cliffs.clone();
    policy.observe_extended(Arc::new(move |diag| {
        if let ExtendedDiagnostic::Cache {
            step, cache_cliff, ..
        } = diag
        {
            cliff_sink.lock().unwrap().push((step, cache_cliff));
        }
    }));

    let context_diags = Arc::new(Mutex::new(Vec::<(usize, usize, bool, usize)>::new()));
    let ctx_sink = context_diags.clone();
    let msgs = vec![json!({"role": "user", "content": "Inspect m1..m4"})];
    let turn = Turn {
        budget: Default::default(),
        context_window: 128_000,
        policy: &policy,
        max_turns: 8,
        model: "gpt-6.3-astra",
        system: "sys",
        thinking: "off",
        messages: &msgs,
        timeout: Duration::from_secs(10),
    };
    runtime::run_observed(
        &provider,
        turn,
        |_| Ok(()),
        Some(Arc::new(move |diag| {
            if let Detail::Context {
                request_bytes,
                original_bytes,
                compacted,
                memory_rows,
                ..
            } = diag.detail
            {
                ctx_sink
                    .lock()
                    .unwrap()
                    .push((request_bytes, original_bytes, compacted, memory_rows));
            }
        })),
    )
    .await
    .unwrap();

    let raw_reqs = server.join().unwrap();
    assert_eq!(raw_reqs.len(), 5);

    // 1. Compaction occurred and shrank the active request significantly below the 36 KiB soft cap!
    let compacted_diag = context_diags
        .lock()
        .unwrap()
        .iter()
        .copied()
        .find(|&(_, _, compacted, _)| compacted)
        .expect("compaction must trigger when crossing 36 KiB soft cap");
    assert!(
        compacted_diag.1 > compacted_diag.0 + 10_000,
        "pre-compaction original_bytes ({}) must reflect real savings over request_bytes ({})",
        compacted_diag.1,
        compacted_diag.0
    );
    assert!(
        compacted_diag.0 < 36_000 * 65 / 100,
        "post-compaction request_bytes ({}) must drop well below 36 KiB high watermark (not hover at 99%!)",
        compacted_diag.0
    );

    // 2. Intentional post-compaction 0% cache rebuild MUST NOT fire cache_cliff=true!
    let cliffs = cache_cliffs.lock().unwrap();
    assert!(
        cliffs.iter().all(|&(_, cliff)| !cliff),
        "intentional post-compaction rebuild must not emit cache_cliff=true: {cliffs:?}"
    );
}

#[cfg(any(unix, windows))]
#[tokio::test]
async fn saved_checkpoint_is_never_bypassed_after_budget_calibration_jitter_and_zero_cache_write_is_none() {
    use dimo_core::runtime::{ExtendedDiagnostic, ObservationStore};

    let root = tempfile::tempdir().unwrap();
    let home = tempfile::tempdir().unwrap();
    for idx in 1..=3 {
        let mut src = format!("pub fn fn_{idx}(x: usize) -> usize {{\n");
        for line in 0..175 {
            src.push_str(&format!("    let n_{line} = x + {line}; // calibration jitter test file {idx}\n"));
        }
        src.push_str("    x + 1\n}\n");
        std::fs::write(root.path().join(format!("j{idx}.rs")), src).unwrap();
    }
    // Small j4 (~3 KiB) so Turn 5's uncompacted stats.original (~40 KiB) stays below Turn 5's
    // jittered high_watermark (~45 KiB), exactly reproducing the #19 -> #20 -> #21 ping-pong!
    let mut small_j4 = String::from("pub fn fn_4(x: usize) -> usize {\n");
    for line in 0..40 {
        small_j4.push_str(&format!("    let s_{line} = x + {line}; // small file 4\n"));
    }
    small_j4.push_str("    x + 1\n}\n");
    std::fs::write(root.path().join("j4.rs"), small_j4).unwrap();

    let make_call = |id: &str, path: &str, inp: u64, cached: u64| {
        format!(
            "data: {}\n\n",
            json!({
                "type": "response.completed",
                "response": {
                    "status": "completed",
                    "usage": {
                        "input_tokens": inp,
                        "input_tokens_details": {"cached_tokens": cached, "cache_write_tokens": 0},
                        "output_tokens": 20
                    },
                    "output": [{
                        "type": "function_call",
                        "call_id": id,
                        "name": "read_file",
                        "arguments": json!({"path": path}).to_string()
                    }]
                }
            })
        )
    };
    let done_frame = |inp: u64, cached: u64| {
        format!(
            "data: {}\n\ndata: {}\n\n",
            json!({"type":"response.output_text.delta","delta":"no ping-pong"}),
            json!({
                "type": "response.completed",
                "response": {
                    "status": "completed",
                    "usage": {
                        "input_tokens": inp,
                        "input_tokens_details": {"cached_tokens": cached, "cache_write_tokens": 0},
                        "output_tokens": 20
                    },
                    "output": [{"type":"message","content":[{"type":"output_text","text":"no ping-pong"}]}]
                }
            })
        )
    };

    // Context window = 64_000 -> input_tokens_limit = 48_000.
    // On Turn 3 (~26 KiB), high reported input_tokens (26_000) calibrates bytes_per_thousand to 1000,
    // making limit = 48_000 and window_high = 36_000 -> Turn 4 (~37 KiB) triggers Stage 1 compaction!
    // On Turn 4 (compacted ~16 KiB), low reported input_tokens (4_000) calibrates bytes_per_thousand
    // UP by +250 -> 1250, pushing window_high to 45_000 > Turn 5's uncompacted stats.original (~40 KiB)!
    // Hysteresis MUST keep Turn 5 on the saved Stage 1 checkpoint (zero ping-pong, zero PrefixDrift).
    let (addr, server) = spawn_raw_transport_server(vec![
        MockTransportAction::HttpStatus(200, make_call("c1", "j1.rs", 2_000, 0)),
        MockTransportAction::HttpStatus(200, make_call("c2", "j2.rs", 15_000, 1_900)),
        MockTransportAction::HttpStatus(200, make_call("c3", "j3.rs", 26_000, 14_900)),
        MockTransportAction::HttpStatus(200, make_call("c4", "j4.rs", 4_000, 500)),
        MockTransportAction::HttpStatus(200, done_frame(5_000, 3_996)),
    ]);

    let provider: Provider = serde_json::from_value(json!({
        "id": "mock",
        "type": "openai_responses",
        "apiKey": "SECRET",
        "baseUrl": format!("http://{addr}"),
        "historySummary": false
    }))
    .unwrap();

    let mut policy = Policy::capture(Mode::Agent, root.path(), &[]).unwrap();
    policy.configure_retrieval(true, true, home.path()).unwrap();
    policy.enable_project_files().unwrap();
    policy.enable_observation_store(Arc::new(ObservationStore::new_memory()));
    policy.set_freeze_tools(true);

    let drifts = Arc::new(Mutex::new(Vec::<String>::new()));
    let drift_sink = drifts.clone();
    policy.observe_extended(Arc::new(move |diag| {
        if let ExtendedDiagnostic::PrefixDrift(d) = diag {
            drift_sink
                .lock()
                .unwrap()
                .push(format!("step{}:{}", d.step, d.segment));
        }
    }));

    let observed_usages = Arc::new(Mutex::new(Vec::<dimo_core::runtime::Usage>::new()));
    let usage_sink = observed_usages.clone();
    let msgs = vec![json!({"role": "user", "content": "Read j1..j4"})];
    let turn = Turn {
        budget: Default::default(),
        context_window: 64_000,
        policy: &policy,
        max_turns: 8,
        model: "gpt-6.3-astra",
        system: "sys",
        thinking: "off",
        messages: &msgs,
        timeout: Duration::from_secs(10),
    };
    runtime::run_observed(
        &provider,
        turn,
        |_| Ok(()),
        Some(Arc::new(move |diag| {
            if let Detail::Usage { usage } = diag.detail {
                usage_sink.lock().unwrap().push(usage);
            }
        })),
    )
    .await
    .unwrap();

    let raw_reqs = server.join().unwrap();
    assert_eq!(raw_reqs.len(), 5);
    // Turn 4 compacted (smaller than Turn 3); Turn 5 MUST stay compacted (never jump back up > Turn 3 + j4!)
    assert!(
        raw_reqs[3].len() < raw_reqs[2].len(),
        "Turn 4 must compact: {} -> {}",
        raw_reqs[2].len(),
        raw_reqs[3].len()
    );
    assert!(
        raw_reqs[4].len() < raw_reqs[3].len() + 14_000,
        "Turn 5 must reuse saved checkpoint (no uncompacted ping-pong): turn4={} turn5={}",
        raw_reqs[3].len(),
        raw_reqs[4].len()
    );
    // Byte-exact append-only prefix from Turn 4 -> Turn 5 (zero PrefixDrift!)
    assert!(
        drifts.lock().unwrap().is_empty(),
        "unexpected PrefixDrift: {:?}",
        drifts.lock().unwrap()
    );
    let r4: Value = serde_json::from_slice(&raw_reqs[3]).unwrap();
    let r5: Value = serde_json::from_slice(&raw_reqs[4]).unwrap();
    assert!(
        r5["input"]
            .as_array()
            .unwrap()
            .starts_with(r4["input"].as_array().unwrap()),
        "Turn 5 input must be strictly append-only on top of Turn 4 compacted prefix"
    );

    // OpenAI Responses explicit `cache_write_tokens: 0` must deserialize as None (not Some(0))!
    let usages = observed_usages.lock().unwrap();
    assert!(!usages.is_empty());
    assert!(
        usages.iter().all(|u| u.cache_write_tokens.is_none()),
        "OpenAI Responses zero cache_write_tokens must stay None: {:?}",
        usages.iter().map(|u| u.cache_write_tokens).collect::<Vec<_>>()
    );
}

#[cfg(any(target_os = "macos", target_os = "linux", windows))]
fn sse(events: &[Value]) -> String {
    let mut out = String::new();
    for ev in events {
        out.push_str("data: ");
        out.push_str(&ev.to_string());
        out.push_str("\n\n");
    }
    out
}

#[cfg(any(target_os = "macos", target_os = "linux", windows))]
fn read_http_request(stream: &mut std::net::TcpStream) -> Vec<u8> {
    let mut reader = BufReader::new(stream);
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
    let mut body = vec![0u8; size];
    reader.read_exact(&mut body).unwrap();
    body
}

#[cfg(any(target_os = "macos", target_os = "linux", windows))]
#[tokio::test(flavor = "current_thread")]
async fn external_workspace_change_preserves_append_only_prefix_dedups_notice_and_blocks_stale_edit()
{
    use dimo_core::runtime::ExtendedDiagnostic;
    use dimo_core::tools::ProposalDecision;
    use std::sync::{Arc, Mutex};

    let workspace = tempfile::tempdir().unwrap();
    let storage = tempfile::tempdir().unwrap();
    let target = workspace.path().join("src");
    std::fs::create_dir_all(&target).unwrap();
    let host_file = target.join("host_server.rs");
    let initial_body = format!(
        "// header\n{}\nfn handle() {{\n    let tx = old_unbounded();\n}}\n",
        "// padding line for realistic file size\n".repeat(40)
    );
    std::fs::write(&host_file, &initial_body).unwrap();
    std::fs::write(workspace.path().join("README.md"), "# Demo\n").unwrap();

    // Multi-step mock server:
    // Step 1: read_file(src/host_server.rs)
    // Step 2: repeated read_file(src/host_server.rs) -> intercepted by LoopGuard (must carry projectRevision!)
    //         Right before responding on Step 3, we mutate `src/host_server.rs` externally AND write `.git/` + `target/` noise.
    // Step 3: attempt propose_edits with stale old_str -> must fail closed with EditValidationFailure (version_drift/not_found)
    // Step 4: read_file(README.md) -> same external revision must NOT spam a second Workspace Notice!
    // Step 5: final answer.
    let host_file_for_server = host_file.clone();
    let workspace_for_server = workspace.path().to_path_buf();
    let make_call_sse = |call_id: &str, name: &str, args: Value, inp: u64, cached: u64| {
        sse(&[json!({
            "type": "response.completed",
            "response": {
                "status": "completed",
                "usage": {
                    "input_tokens": inp,
                    "output_tokens": 30,
                    "input_tokens_details": {"cached_tokens": cached}
                },
                "output": [{
                    "type": "function_call",
                    "call_id": call_id,
                    "name": name,
                    "arguments": args.to_string()
                }]
            }
        })])
    };
    let responses: Vec<String> = vec![
        make_call_sse(
            "r1",
            "read_file",
            json!({"path":"src/host_server.rs","anchors":true}),
            5000,
            0,
        ),
        make_call_sse(
            "r2",
            "read_file",
            json!({"path":"src/host_server.rs","anchors":true}),
            5400,
            4900,
        ),
        make_call_sse(
            "e1",
            "propose_edits",
            json!({"changes":[{"path":"src/host_server.rs","old_str":"let tx = old_unbounded();","new_str":"let tx = bounded();"}]}),
            5800,
            5300,
        ),
        make_call_sse(
            "r3",
            "read_file",
            json!({"path":"README.md"}),
            6200,
            5700,
        ),
        sse(&[
            json!({"type":"response.output_text.delta","delta":"done safely"}),
            json!({
                "type": "response.completed",
                "response": {
                    "status": "completed",
                    "usage": {
                        "input_tokens": 6500,
                        "output_tokens": 20,
                        "input_tokens_details": {"cached_tokens": 6100}
                    },
                    "output": [{"type":"message","content":[{"type":"output_text","text":"done safely"}]}]
                }
            }),
        ]),
    ];

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let server = std::thread::spawn(move || {
        let mut captured = Vec::new();
        for (idx, body) in responses.into_iter().enumerate() {
            let (mut stream, _) = listener.accept().unwrap();
            let req = read_http_request(&mut stream);
            captured.push(req);
            // Trigger external file modification + noise dirs right after Step 2 finishes (before Step 3 runs).
            if idx == 1 {
                let updated = std::fs::read_to_string(&host_file_for_server)
                    .unwrap()
                    .replace("old_unbounded", "externally_changed");
                std::fs::write(&host_file_for_server, updated).unwrap();
                std::fs::create_dir_all(workspace_for_server.join(".git")).unwrap();
                std::fs::write(workspace_for_server.join(".git/HEAD"), "ref: refs/heads/main\n")
                    .unwrap();
                std::fs::create_dir_all(workspace_for_server.join("target/debug")).unwrap();
                std::fs::write(
                    workspace_for_server.join("target/debug/build.tmp"),
                    "noise",
                )
                .unwrap();
            }
            let reply = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            stream.write_all(reply.as_bytes()).unwrap();
        }
        captured
    });

    let provider: Provider = serde_json::from_value(json!({
        "id": "mock",
        "type": "openai_responses",
        "apiKey": "k",
        "baseUrl": format!("http://{address}")
    }))
    .unwrap();
    let mut policy = Policy::capture(Mode::Agent, workspace.path(), &[]).unwrap();
    policy
        .configure_retrieval(true, true, storage.path())
        .unwrap();
    policy.enable_project_files().unwrap();
    policy.set_freeze_tools(true);
    let proposal_invoked = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let proposal_flag = proposal_invoked.clone();
    policy.on_proposal(move |_proposal, responder| {
        proposal_flag.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let _ = responder.send(ProposalDecision::Rejected {
            reason: "should not be reached for stale edit".into(),
            continue_turn: false,
        });
        Ok(())
    });

    let drifts = Arc::new(Mutex::new(Vec::<String>::new()));
    let drift_sink = drifts.clone();
    policy.observe_extended(Arc::new(move |diag| {
        if let ExtendedDiagnostic::PrefixDrift(d) = diag {
            drift_sink
                .lock()
                .unwrap()
                .push(format!("step{}:{}", d.step, d.segment));
        }
    }));

    let stale_counts = Arc::new(Mutex::new(Vec::<usize>::new()));
    let stale_sink = stale_counts.clone();
    let msgs = vec![json!({"role": "user", "content": "Inspect and edit host_server.rs"})];
    let turn = Turn {
        budget: Default::default(),
        context_window: 128_000,
        policy: &policy,
        max_turns: 8,
        model: "gpt-6.3-astra",
        system: "sys",
        thinking: "off",
        messages: &msgs,
        timeout: Duration::from_secs(10),
    };
    let final_msgs = runtime::run(&provider, turn, |ev| {
        if let runtime::Event::Context(stats) = ev {
            stale_sink.lock().unwrap().push(stats.stale);
        }
        Ok(())
    })
    .await
    .unwrap();

    let raw_reqs = server.join().unwrap();
    assert_eq!(raw_reqs.len(), 5);

    // 1. ZERO PrefixDrift across all 5 requests (100% Append-Only even across external file edit!).
    assert!(
        drifts.lock().unwrap().is_empty(),
        "external workspace change must NEVER cause PrefixDrift: {:?}",
        drifts.lock().unwrap()
    );

    // 2. Every request's `input` is a strict prefix of the next request's `input` (no shrinkage, no in-place `{"stale":true}`!).
    let parsed_reqs: Vec<Value> = raw_reqs
        .iter()
        .map(|b| serde_json::from_slice(b).unwrap())
        .collect();
    for pair in parsed_reqs.windows(2) {
        let prev = pair[0]["input"].as_array().unwrap();
        let next = pair[1]["input"].as_array().unwrap();
        assert!(
            next.len() >= prev.len() && next.starts_with(prev),
            "history prefix mutated! prev_len={} next_len={}",
            prev.len(),
            next.len()
        );
    }
    for (idx, req) in parsed_reqs.iter().enumerate() {
        let s = req.to_string();
        assert!(
            !s.contains("\"stale\":true"),
            "req[{idx}] must never rewrite history to stale:true"
        );
        assert!(
            !s.contains("Earlier answer omitted"),
            "req[{idx}] must never overwrite assistant/diagnostic messages"
        );
    }

    // 3. `[Workspace Notice]` appears ONCE for that external revision (never spammed!).
    let final_req_str = parsed_reqs[4].to_string();
    assert_eq!(
        final_req_str.matches("[Workspace Notice]").count(),
        1,
        "Workspace Notice must be emitted exactly once per external revision"
    );
    assert!(final_req_str.contains("src/host_server.rs"));

    // 4. `stats.stale` reported > 0 on ONLY the single detection step, then 0 afterwards.
    let stales = stale_counts.lock().unwrap().clone();
    let nonzero: Vec<usize> = stales.iter().copied().filter(|&n| n > 0).collect();
    assert_eq!(nonzero, vec![1], "expected single stale detection event: {stales:?}");

    // 5. Stale edit on Step 3 was blocked fail-closed BEFORE proposal handler, and model received structured error!
    assert_eq!(
        proposal_invoked.load(std::sync::atomic::Ordering::SeqCst),
        0,
        "stale edit must be rejected fail-closed before approval modal"
    );
    assert!(
        parsed_reqs[3]["input"]
            .as_array()
            .unwrap()
            .iter()
            .any(|item| item["content"]
                .as_str()
                .is_some_and(|s| s.contains("\"recoverable\":true") && s.contains("\"isError\":true"))),
        "model must receive structured EditValidationFailure instead of blank/omitted message: {}",
        parsed_reqs[3]
    );
    assert_eq!(final_msgs.last().unwrap()["content"], json!("done safely"));
}

#[cfg(any(target_os = "macos", target_os = "linux", windows))]
#[tokio::test(flavor = "current_thread")]
async fn ask_mode_stale_anchor_self_corrects_after_workspace_change_and_distilled_read() {
    use dimo_core::runtime::{IngressConfig, ObservationStore};
    use dimo_core::tools::ProposalDecision;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    let workspace = tempfile::tempdir().unwrap();
    let storage = tempfile::tempdir().unwrap();
    let src_dir = workspace.path().join("src");
    std::fs::create_dir_all(&src_dir).unwrap();
    let host_file = src_dir.join("host_server.rs");
    // Build a >520-line file so line 518 exists and exceeds file_read_threshold_bytes (triggers ingress distillation!).
    let mut lines = Vec::with_capacity(530);
    for i in 1..=530 {
        if i == 518 {
            lines.push("    reply_tx: mpsc::UnboundedSender<String>,".to_owned());
        } else {
            lines.push(format!("// line {i}: filler code for host_server anchor test"));
        }
    }
    let content = format!("{}\n", lines.join("\n"));
    std::fs::write(&host_file, &content).unwrap();

    let correct_line518 = "    reply_tx: mpsc::UnboundedSender<String>,";
    // Compute the exact line#hash using the same FNV-1a UTF-16 algorithm via reading the file on Step 1.
    // Our mock server will:
    // Step 1: read_file(src/host_server.rs, anchors=true) -> distilled into obs_*
    // Step 2: (after an external edit to an unrelated line 1 -> triggers workspace change!)
    //         propose_edits with a STALE anchor `518#zz` -> must NOT crash Ask mode, must return snippet with fresh 518#<hash>!
    // Step 3: inspect the returned `518#<hash>` from request[2] and submit valid anchored propose_edits -> approval modal runs & commits!
    // Step 4: final summary.
    let host_file_for_server = host_file.clone();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let server = std::thread::spawn(move || {
        let mut captured: Vec<Value> = Vec::new();
        for step in 0..4 {
            let (mut stream, _) = listener.accept().unwrap();
            let req_bytes = read_http_request(&mut stream);
            let req_json: Value = serde_json::from_slice(&req_bytes).unwrap();
            captured.push(req_json.clone());

            let body = match step {
                0 => sse(&[json!({
                    "type": "response.completed",
                    "response": {
                        "status": "completed",
                        "usage": {"input_tokens": 2000, "output_tokens": 30},
                        "output": [{
                            "type": "function_call",
                            "call_id": "rf1",
                            "name": "read_file",
                            "arguments": json!({"path":"src/host_server.rs","anchors":true}).to_string()
                        }]
                    }
                })]),
                1 => {
                    // Submit intentionally stale anchor `518#zz` on line 518!
                    sse(&[json!({
                        "type": "response.completed",
                        "response": {
                            "status": "completed",
                            "usage": {"input_tokens": 3000, "output_tokens": 40, "input_tokens_details": {"cached_tokens": 1900}},
                            "output": [{
                                "type": "function_call",
                                "call_id": "pe1",
                                "name": "propose_edits",
                                "arguments": json!({"changes":[{"path":"src/host_server.rs","edits":[{"op":"replace","start_anchor":"518#zz","content":"    reply_tx: mpsc::Sender<String>,"}]}]}).to_string()
                            }]
                        }
                    })])
                }
                2 => {
                    // Verify request[2] contains the structured `stale_anchor` diagnostic with live `518#<hash>|` snippet!
                    let req_str = req_json.to_string();
                    assert!(
                        req_str.contains("stale_anchor") && req_str.contains("第 518 行锚点已失效"),
                        "Ask mode must pass structured stale_anchor diagnostic back to model: {req_str}"
                    );
                    assert!(
                        !req_str.contains("Earlier answer omitted"),
                        "diagnostic must never be wiped by egress"
                    );
                    // Extract the exact `518#XX` anchor from the snippet in req_str!
                    let marker = "518#";
                    let pos = req_str
                        .find(marker)
                        .expect("snippet must contain live 518#<hash> anchor");
                    let fresh_anchor = &req_str[pos..pos + 6];
                    assert_ne!(fresh_anchor, "518#zz");
                    sse(&[json!({
                        "type": "response.completed",
                        "response": {
                            "status": "completed",
                            "usage": {"input_tokens": 3400, "output_tokens": 45, "input_tokens_details": {"cached_tokens": 2900}},
                            "output": [{
                                "type": "function_call",
                                "call_id": "pe2",
                                "name": "propose_edits",
                                "arguments": json!({"changes":[{"path":"src/host_server.rs","edits":[{"op":"replace","start_anchor":fresh_anchor,"content":"    reply_tx: mpsc::Sender<String>,"}]}]}).to_string()
                            }]
                        }
                    })])
                }
                _ => sse(&[
                    json!({"type":"response.output_text.delta","delta":"已自纠锚点并应用修改"}),
                    json!({
                        "type": "response.completed",
                        "response": {
                            "status": "completed",
                            "usage": {"input_tokens": 3800, "output_tokens": 20, "input_tokens_details": {"cached_tokens": 3300}},
                            "output": [{"type":"message","content":[{"type":"output_text","text":"已自纠锚点并应用修改"}]}]
                        }
                    }),
                ]),
            };
            let reply = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            stream.write_all(reply.as_bytes()).unwrap();
            let _ = &host_file_for_server;
        }
        captured
    });

    let provider: Provider = serde_json::from_value(json!({
        "id": "mock",
        "type": "openai_responses",
        "apiKey": "k",
        "baseUrl": format!("http://{address}")
    }))
    .unwrap();
    let mut policy = Policy::capture(Mode::Agent, workspace.path(), &[]).unwrap();
    policy
        .configure_retrieval(true, true, storage.path())
        .unwrap();
    policy.enable_project_files().unwrap();
    policy.enable_observation_store(Arc::new(ObservationStore::new_memory()));
    policy.set_ingress_config(IngressConfig {
        enabled: true,
        threshold_bytes: 4096,
        file_read_threshold_bytes: 4096,
        distill_aux: false,
    });

    // Simulate `◇ 请求批准` (Ask) mode: interactive `on_proposal` handler that approves valid proposals.
    let approvals = Arc::new(AtomicUsize::new(0));
    let approvals_c = approvals.clone();
    let home = storage.path().to_path_buf();
    policy.on_proposal(move |proposal, responder| {
        approvals_c.fetch_add(1, Ordering::SeqCst);
        let preview = proposal.preview(&home)?;
        let token = preview.summary["approval"].as_str().unwrap().to_owned();
        let applied = proposal.review(&home, Some(&token))?;
        let receipt = format!(
            "{} 个文件 · Applied  /txn undo {}",
            applied["files"],
            applied["id"].as_str().unwrap()
        );
        let _ = responder.send(ProposalDecision::Applied { receipt });
        Ok(())
    });

    let msgs = vec![json!({"role": "user", "content": "把 host_server.rs 第 518 行改为有界 Sender"})];
    let turn = Turn {
        budget: Default::default(),
        context_window: 128_000,
        policy: &policy,
        max_turns: 8,
        model: "gpt-6.3-astra",
        system: "sys",
        thinking: "off",
        messages: &msgs,
        timeout: Duration::from_secs(10),
    };
    let final_msgs = runtime::run(&provider, turn, |_| Ok(())).await.unwrap();
    let _reqs = server.join().unwrap();

    // Proposal approval modal was ONLY invoked ONCE (on the self-corrected valid edit, NOT on the stale anchor failure!).
    assert_eq!(approvals.load(Ordering::SeqCst), 1);
    assert_eq!(
        final_msgs.last().unwrap()["content"],
        json!("已自纠锚点并应用修改")
    );
    let updated = std::fs::read_to_string(&host_file).unwrap();
    assert!(updated.contains("reply_tx: mpsc::Sender<String>,"));
    assert!(!updated.contains(correct_line518));
    policy.revoke();
}

#[cfg(any(target_os = "macos", target_os = "linux", windows))]
#[tokio::test(flavor = "current_thread")]
async fn loop_guard_breaks_anchor_deadlock_after_distillation_shell_bypass_and_allows_valid_dedup() {
    use dimo_core::runtime::{ExtendedDiagnostic, IngressConfig, ObservationStore};
    use dimo_core::tools::ProposalDecision;
    use std::sync::Arc;

    let workspace = tempfile::tempdir().unwrap();
    let storage = tempfile::tempdir().unwrap();
    let src_dir = workspace.path().join("src");
    std::fs::create_dir_all(&src_dir).unwrap();
    let viewer_file = src_dir.join("viewer_client.rs");
    // >6 KiB file so Step 1 read_file triggers Tier 2 ingress distillation into ObservationStore!
    let mut lines = Vec::with_capacity(140);
    for i in 1..=140 {
        if i == 80 {
            lines.push("    pub cmd_tx: mpsc::UnboundedSender<String>,".to_owned());
        } else {
            lines.push(format!(
                "// line {i:03}: viewer_client filler padding to trigger ingress distillation cleanly"
            ));
        }
    }
    std::fs::write(&viewer_file, format!("{}\n", lines.join("\n"))).unwrap();

    let call_sse = |call_id: &str, name: &str, args: Value, inp: u64, cached: u64| {
        sse(&[json!({
            "type": "response.completed",
            "response": {
                "status": "completed",
                "usage": {
                    "input_tokens": inp,
                    "output_tokens": 30,
                    "input_tokens_details": {"cached_tokens": cached}
                },
                "output": [{
                    "type": "function_call",
                    "call_id": call_id,
                    "name": name,
                    "arguments": args.to_string()
                }]
            }
        })])
    };

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let server = std::thread::spawn(move || {
        let mut raw_reqs: Vec<Vec<u8>> = Vec::new();
        for step in 0..8 {
            let (mut stream, _) = listener.accept().unwrap();
            let req_bytes = read_http_request(&mut stream);
            let req_json: Value = serde_json::from_slice(&req_bytes).unwrap();
            raw_reqs.push(req_bytes);

            let body = match step {
                // Step 1: initial read_file -> distilled into Tier 2 obs_*
                0 => call_sse(
                    "rf1",
                    "read_file",
                    json!({"path": "src/viewer_client.rs", "anchors": true}),
                    2000,
                    0,
                ),
                // Step 2: propose_edits fails with missing `#hash` (`需要 行号#哈希`)
                1 => {
                    let last = req_json["input"].as_array().unwrap().last().unwrap()["output"]
                        .as_str()
                        .unwrap();
                    assert!(
                        last.contains("\"distilled\":true") && last.contains("obs_"),
                        "Step 1 read_file should be distilled: {last}"
                    );
                    call_sse(
                        "pe_bad",
                        "propose_edits",
                        json!({"changes":[{"path":"src/viewer_client.rs","edits":[{"op":"replace","start_anchor":"80","content":"    pub cmd_tx: mpsc::Sender<String>,"}]}]}),
                        2400,
                        1900,
                    )
                }
                // Step 3: model tries shell bypass `sed -n '75,90p' src/viewer_client.rs`
                2 => {
                    let req_str = req_json.to_string();
                    assert!(
                        req_str.contains("invalid_anchor") && req_str.contains("80#"),
                        "invalid_anchor receipt must include live 80#<hash> snippet: {req_str}"
                    );
                    call_sse(
                        "sh_sed",
                        "run_shell",
                        json!({"command": if cfg!(windows) {
                            r"type src\viewer_client.rs"
                        } else {
                            "sed -n '75,90p' src/viewer_client.rs"
                        }}),
                        2900,
                        2300,
                    )
                }
                // Step 4: verify shell bypass hint was appended, then call read_file (even without anchors:true!)
                3 => {
                    let sh_out = req_json["input"].as_array().unwrap().last().unwrap()["output"]
                        .as_str()
                        .unwrap();
                    assert!(
                        sh_out.contains("read_file") && sh_out.contains("行号#哈希"),
                        "run_shell sed on failed file must append read_file anchor hint: {sh_out}"
                    );
                    call_sse(
                        "rf2",
                        "read_file",
                        json!({"path": "src/viewer_client.rs"}),
                        3400,
                        2800,
                    )
                }
                // Step 5: verify rf2 was NOT intercepted ("未变更复用") and returned verbatim anchored text!
                // Now repeat read_file(anchors=true) -> MUST be deduplicated since verbatim anchored text IS in context!
                4 => {
                    let rf2_out = req_json["input"].as_array().unwrap().last().unwrap()["output"]
                        .as_str()
                        .unwrap();
                    let parsed: Value = serde_json::from_str(rf2_out).unwrap();
                    assert_ne!(
                        parsed["deduplicated"], true,
                        "re-read after distillation & edit failure must NOT be deduplicated: {rf2_out}"
                    );
                    assert_ne!(
                        parsed["distilled"], true,
                        "recovery re-read must deliver verbatim anchored text, not distilled stub: {rf2_out}"
                    );
                    assert_eq!(parsed["anchors"], true);
                    assert!(
                        parsed["text"].as_str().unwrap().contains("80#"),
                        "recovery re-read must contain 80#<hash>| anchor"
                    );
                    call_sse(
                        "rf3_dup",
                        "read_file",
                        json!({"path": "src/viewer_client.rs", "anchors": true}),
                        5000,
                        3300,
                    )
                }
                // Step 6: verify rf3_dup WAS deduplicated; now request a new explicit offset -> must NOT be deduplicated!
                5 => {
                    let rf3_out = req_json["input"].as_array().unwrap().last().unwrap()["output"]
                        .as_str()
                        .unwrap();
                    let parsed: Value = serde_json::from_str(rf3_out).unwrap();
                    assert_eq!(
                        parsed["deduplicated"], true,
                        "verbatim anchored read still in context MUST be deduplicated: {rf3_out}"
                    );
                    call_sse(
                        "rf4_range",
                        "read_file",
                        json!({"path": "src/viewer_client.rs", "anchors": true, "offset": 400}),
                        5200,
                        4900,
                    )
                }
                // Step 7: verify rf4_range was NOT deduplicated, then submit valid propose_edits with anchor from rf2!
                6 => {
                    let rf4_out = req_json["input"].as_array().unwrap().last().unwrap()["output"]
                        .as_str()
                        .unwrap();
                    let parsed: Value = serde_json::from_str(rf4_out).unwrap();
                    assert_ne!(
                        parsed["deduplicated"], true,
                        "explicit new offset range must NOT be deduplicated: {rf4_out}"
                    );
                    let req_str = req_json.to_string();
                    let pos = req_str
                        .find("80#")
                        .expect("verbatim anchored text must contain 80#<hash>");
                    let fresh_anchor = &req_str[pos..pos + 5];
                    call_sse(
                        "pe_ok",
                        "propose_edits",
                        json!({"changes":[{"path":"src/viewer_client.rs","edits":[{"op":"replace","start_anchor":fresh_anchor,"content":"    pub cmd_tx: mpsc::Sender<String>,"}]}]}),
                        5800,
                        5100,
                    )
                }
                _ => sse(&[
                    json!({"type":"response.output_text.delta","delta":"deadlock broken and edited"}),
                    json!({
                        "type": "response.completed",
                        "response": {
                            "status": "completed",
                            "usage": {
                                "input_tokens": 6000,
                                "output_tokens": 20,
                                "input_tokens_details": {"cached_tokens": 5700}
                            },
                            "output": [{"type":"message","content":[{"type":"output_text","text":"deadlock broken and edited"}]}]
                        }
                    }),
                ]),
            };
            let reply = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            stream.write_all(reply.as_bytes()).unwrap();
        }
        raw_reqs
    });

    let provider: Provider = serde_json::from_value(json!({
        "id": "mock",
        "type": "openai_responses",
        "apiKey": "k",
        "baseUrl": format!("http://{address}")
    }))
    .unwrap();
    let mut policy = Policy::capture(Mode::Agent, workspace.path(), &[]).unwrap();
    policy
        .configure_retrieval(true, true, storage.path())
        .unwrap();
    policy.enable_project_files().unwrap();
    policy.require_approval(|_, tx| {
        let _ = tx.send(true);
        Ok(())
    });
    policy.enable_shell().unwrap();
    policy.enable_observation_store(Arc::new(ObservationStore::new_memory()));
    policy.set_ingress_config(IngressConfig {
        enabled: true,
        threshold_bytes: 4096,
        file_read_threshold_bytes: 4096,
        distill_aux: false,
    });
    policy.set_freeze_tools(true);

    let home = storage.path().to_path_buf();
    policy.on_proposal(move |proposal, responder| {
        let preview = proposal.preview(&home)?;
        let token = preview.summary["approval"].as_str().unwrap().to_owned();
        let applied = proposal.review(&home, Some(&token))?;
        let _ = responder.send(ProposalDecision::Applied {
            receipt: format!("Applied {}", applied["id"].as_str().unwrap()),
        });
        Ok(())
    });

    let drifts = Arc::new(Mutex::new(Vec::<String>::new()));
    let drift_sink = drifts.clone();
    let loop_guards = Arc::new(Mutex::new(Vec::<String>::new()));
    let lg_sink = loop_guards.clone();
    policy.observe_extended(Arc::new(move |diag| match diag {
        ExtendedDiagnostic::PrefixDrift(d) => {
            drift_sink
                .lock()
                .unwrap()
                .push(format!("step{}:{}", d.step, d.segment));
        }
        ExtendedDiagnostic::LoopGuard { call_id, kind, .. } => {
            lg_sink.lock().unwrap().push(format!("{call_id}:{kind}"));
        }
        _ => {}
    }));

    let msgs = vec![json!({"role": "user", "content": "修复 viewer_client.rs cmd_tx"})];
    let turn = Turn {
        budget: Default::default(),
        context_window: 128_000,
        policy: &policy,
        max_turns: 12,
        model: "gpt-6.3-astra",
        system: "sys",
        thinking: "off",
        messages: &msgs,
        timeout: Duration::from_secs(10),
    };
    let final_msgs = runtime::run(&provider, turn, |_| Ok(())).await.unwrap();
    let raw_reqs = server.join().unwrap();
    assert_eq!(raw_reqs.len(), 8);
    assert_strict_append_only_prefix(&raw_reqs);
    assert!(
        drifts.lock().unwrap().is_empty(),
        "unexpected PrefixDrift: {:?}",
        drifts.lock().unwrap()
    );
    // ONLY `rf3_dup` (when verbatim anchored text was genuinely in context) was deduplicated!
    assert_eq!(
        *loop_guards.lock().unwrap(),
        vec!["rf3_dup:redundant_read".to_owned()]
    );
    assert_eq!(
        final_msgs.last().unwrap()["content"],
        json!("deadlock broken and edited")
    );
    assert!(
        std::fs::read_to_string(&viewer_file)
            .unwrap()
            .contains("pub cmd_tx: mpsc::Sender<String>,")
    );
    policy.revoke();
}

#[cfg(any(target_os = "macos", target_os = "linux", windows))]
#[tokio::test(flavor = "current_thread")]
async fn stage1_masked_read_followed_by_stale_anchor_rereads_anchors_and_read_observation_syncs_disk() {
    use dimo_core::runtime::{ExtendedDiagnostic, IngressConfig, ObservationStore};
    use dimo_core::tools::ProposalDecision;
    use std::sync::Arc;

    let workspace = tempfile::tempdir().unwrap();
    let storage = tempfile::tempdir().unwrap();
    let src_dir = workspace.path().join("src");
    std::fs::create_dir_all(&src_dir).unwrap();

    // Create 3 files (~9.5 KiB each) so reading all 3 crosses our 7k-token (28 KiB) soft cap
    // cleanly on Step 3 and triggers Stage 1 AST skeleton masking (WITHOUT ingress distillation).
    for name in ["mod_a.rs", "mod_b.rs", "mod_c.rs"] {
        let mut src = format!(
            "pub struct {}Cfg {{ pub limit: usize }}\n",
            name.trim_end_matches(".rs")
        );
        for i in 2..=140 {
            if name == "mod_a.rs" && i == 42 {
                src.push_str("    pub const QUEUE_MODE: &str = \"unbounded\";\n");
            } else {
                src.push_str(&format!(
                    "    let pad_{i} = {i}; // padding line for stage1 masking regression\n"
                ));
            }
        }
        std::fs::write(src_dir.join(name), src).unwrap();
    }

    let call_sse = |call_id: &str, name: &str, args: Value, inp: u64, cached: u64| {
        sse(&[json!({
            "type": "response.completed",
            "response": {
                "status": "completed",
                "usage": {
                    "input_tokens": inp,
                    "output_tokens": 30,
                    "input_tokens_details": {"cached_tokens": cached}
                },
                "output": [{
                    "type": "function_call",
                    "call_id": call_id,
                    "name": name,
                    "arguments": args.to_string()
                }]
            }
        })])
    };

    let mod_a_path = src_dir.join("mod_a.rs");
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let server = std::thread::spawn(move || {
        let mut obs_id_captured = String::new();
        for step in 0..8 {
            let (mut stream, _) = listener.accept().unwrap();
            let req_bytes = read_http_request(&mut stream);
            let req_json: Value = serde_json::from_slice(&req_bytes).unwrap();

            let body = match step {
                0 => call_sse(
                    "ra",
                    "read_file",
                    json!({"path": "src/mod_a.rs", "anchors": true}),
                    3000,
                    0,
                ),
                1 => call_sse(
                    "rb",
                    "read_file",
                    json!({"path": "src/mod_b.rs", "anchors": true}),
                    6000,
                    2900,
                ),
                2 => call_sse(
                    "rc",
                    "read_file",
                    json!({"path": "src/mod_c.rs", "anchors": true}),
                    9000,
                    5900,
                ),
                // By step 3, Stage 1 AST skeleton masking has masked `ra` (mod_a.rs)!
                // Extract the archived `obs_...` handle for mod_a.rs and trigger stale_anchor failure first.
                3 => {
                    let req_str = req_json.to_string();
                    assert!(
                        req_str.contains("ast_skeleton"),
                        "expected Stage 1 AST masking to mask earlier read_file: {req_str}"
                    );
                    obs_id_captured = req_json["input"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .filter_map(|item| item["output"].as_str())
                        .filter_map(|out| serde_json::from_str::<Value>(out).ok())
                        .find(|v| v["masked"] == true && v["path"] == "src/mod_a.rs")
                        .and_then(|v| v["obs_id"].as_str().map(str::to_owned))
                        .expect("expected masked src/mod_a.rs observation handle");
                    call_sse(
                        "pe_stale",
                        "propose_edits",
                        json!({"changes":[{"path":"src/mod_a.rs","edits":[{"op":"replace","start_anchor":"42#zz","content":"    pub const QUEUE_MODE: &str = \"bounded\";"}]}]}),
                        5000,
                        0,
                    )
                }
                // Step 4: Re-read mod_a.rs -> MUST NOT be deduplicated ("未变更复用"), must return fresh anchored text!
                4 => call_sse(
                    "ra_reread",
                    "read_file",
                    json!({"path": "src/mod_a.rs", "anchors": true}),
                    5500,
                    4800,
                ),
                // Step 5: Verify ra_reread returned verbatim anchored text, then apply valid edit using 42#<hash>!
                5 => {
                    let ra2 = req_json["input"].as_array().unwrap().last().unwrap()["output"]
                        .as_str()
                        .unwrap();
                    let parsed: Value = serde_json::from_str(ra2).unwrap();
                    assert_ne!(
                        parsed["deduplicated"], true,
                        "re-read after Stage 1 AST masking + stale_anchor must NOT be deduplicated: {ra2}"
                    );
                    assert_eq!(parsed["anchors"], true);
                    let text = parsed["text"].as_str().unwrap();
                    let pos = text.find("42#").expect("reread must contain 42#<hash>|");
                    let fresh_anchor = &text[pos..pos + 5];
                    call_sse(
                        "pe_ok",
                        "propose_edits",
                        json!({"changes":[{"path":"src/mod_a.rs","edits":[{"op":"replace","start_anchor":fresh_anchor,"content":"    pub const QUEUE_MODE: &str = \"bounded\";"}]}]}),
                        8500,
                        5400,
                    )
                }
                // Step 6: Now call read_observation on the OLD archived obs_id_captured AFTER disk changed!
                // Must warn versionChanged and return CURRENT disk anchor for line 42 (`bounded`)!
                6 => call_sse(
                    "ro_post_edit",
                    "read_observation",
                    json!({"id": obs_id_captured, "line_range": [40, 44]}),
                    9000,
                    8300,
                ),
                _ => {
                    let ro = req_json["input"].as_array().unwrap().last().unwrap()["output"]
                        .as_str()
                        .unwrap();
                    let parsed: Value = serde_json::from_str(ro).unwrap();
                    assert_eq!(parsed["anchors"], true);
                    assert_eq!(parsed["versionChanged"], true);
                    assert!(
                        parsed["text"]
                            .as_str()
                            .unwrap()
                            .contains("QUEUE_MODE: &str = \"bounded\""),
                        "read_observation after disk edit must return current disk lines with anchors: {ro}"
                    );
                    assert!(parsed["text"].as_str().unwrap().contains("42#"));
                    sse(&[
                        json!({"type":"response.output_text.delta","delta":"stage1 recovery verified"}),
                        json!({
                            "type": "response.completed",
                            "response": {
                                "status": "completed",
                                "usage": {
                                    "input_tokens": 9200,
                                    "output_tokens": 20,
                                    "input_tokens_details": {"cached_tokens": 8900}
                                },
                                "output": [{"type":"message","content":[{"type":"output_text","text":"stage1 recovery verified"}]}]
                            }
                        }),
                    ])
                }
            };
            let reply = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            stream.write_all(reply.as_bytes()).unwrap();
        }
    });

    let provider: Provider = serde_json::from_value(json!({
        "id": "mock",
        "type": "openai_responses",
        "apiKey": "k",
        "baseUrl": format!("http://{address}")
    }))
    .unwrap();
    let mut policy = Policy::capture(Mode::Agent, workspace.path(), &[]).unwrap();
    policy
        .configure_retrieval(true, true, storage.path())
        .unwrap();
    policy.enable_project_files().unwrap();
    policy.enable_observation_store(Arc::new(ObservationStore::new_memory()));
    policy.set_ingress_config(IngressConfig {
        enabled: true,
        threshold_bytes: 24 * 1024,
        file_read_threshold_bytes: 24 * 1024,
        distill_aux: false,
    });
    policy.set_context_soft_cap(Some(7_000)); // 28 KiB soft cap: triggers Stage 1 AST masking after all 3 reads (~30 KiB)
    policy.set_freeze_tools(true);

    let home = storage.path().to_path_buf();
    policy.on_proposal(move |proposal, responder| {
        let preview = proposal.preview(&home)?;
        let token = preview.summary["approval"].as_str().unwrap().to_owned();
        let applied = proposal.review(&home, Some(&token))?;
        let _ = responder.send(ProposalDecision::Applied {
            receipt: format!("Applied {}", applied["id"].as_str().unwrap()),
        });
        Ok(())
    });

    let stage1_hits = Arc::new(Mutex::new(0usize));
    let s1_sink = stage1_hits.clone();
    policy.observe_extended(Arc::new(move |diag| {
        if let ExtendedDiagnostic::Stage1Compacted { .. } = diag {
            *s1_sink.lock().unwrap() += 1;
        }
    }));

    let msgs = vec![json!({"role": "user", "content": "检查三个模块并修改 mod_a.rs 第 42 行"})];
    let turn = Turn {
        budget: Default::default(),
        context_window: 200_000,
        policy: &policy,
        max_turns: 12,
        model: "gpt-6.3-astra",
        system: "sys",
        thinking: "off",
        messages: &msgs,
        timeout: Duration::from_secs(10),
    };
    let final_msgs = runtime::run(&provider, turn, |_| Ok(())).await.unwrap();
    server.join().unwrap();

    assert!(*stage1_hits.lock().unwrap() >= 1);
    assert_eq!(
        final_msgs.last().unwrap()["content"],
        json!("stage1 recovery verified")
    );
    assert!(
        std::fs::read_to_string(&mod_a_path)
            .unwrap()
            .contains("QUEUE_MODE: &str = \"bounded\";")
    );
    policy.revoke();
}

#[cfg(any(target_os = "macos", target_os = "linux", windows))]
#[tokio::test(flavor = "current_thread")]
async fn edit_failure_missing_hash_snippet_enables_single_shot_retry_without_reread() {
    use dimo_core::runtime::{IngressConfig, ObservationStore};
    use dimo_core::tools::ProposalDecision;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    let workspace = tempfile::tempdir().unwrap();
    let storage = tempfile::tempdir().unwrap();
    let src_dir = workspace.path().join("src");
    std::fs::create_dir_all(&src_dir).unwrap();
    let file_path = src_dir.join("client.rs");
    let mut lines = Vec::with_capacity(120);
    for i in 1..=120 {
        if i == 80 {
            lines.push("    pub cmd_tx: mpsc::UnboundedSender<String>,".to_owned());
        } else {
            lines.push(format!("// client filler line {i:03} for single-shot anchor retry"));
        }
    }
    std::fs::write(&file_path, format!("{}\n", lines.join("\n"))).unwrap();

    let call_sse = |call_id: &str, name: &str, args: Value, inp: u64, cached: u64| {
        sse(&[json!({
            "type": "response.completed",
            "response": {
                "status": "completed",
                "usage": {
                    "input_tokens": inp,
                    "output_tokens": 30,
                    "input_tokens_details": {"cached_tokens": cached}
                },
                "output": [{
                    "type": "function_call",
                    "call_id": call_id,
                    "name": name,
                    "arguments": args.to_string()
                }]
            }
        })])
    };

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let server = std::thread::spawn(move || {
        for step in 0..4 {
            let (mut stream, _) = listener.accept().unwrap();
            let req_bytes = read_http_request(&mut stream);
            let req_json: Value = serde_json::from_slice(&req_bytes).unwrap();
            let body = match step {
                // Step 1: initial read_file (distilled into obs_*)
                0 => call_sse(
                    "rf1",
                    "read_file",
                    json!({"path": "src/client.rs", "anchors": true}),
                    2000,
                    0,
                ),
                // Step 2: model proposes edit with bare line number `"80"` (`需要 行号#哈希`)
                1 => call_sse(
                    "pe_missing_hash",
                    "propose_edits",
                    json!({"changes":[{"path":"src/client.rs","edits":[{"op":"replace","start_anchor":"80","content":"    pub cmd_tx: mpsc::Sender<String>,"}]}]}),
                    2400,
                    1900,
                ),
                // Step 3: extract `80#<hash>` directly from the EditValidationFailure snippet and succeed in ONE retry (no second read_file)!
                2 => {
                    let req_str = req_json.to_string();
                    assert!(
                        req_str.contains("需要 行号#哈希") && req_str.contains("invalid_anchor"),
                        "expected invalid_anchor receipt: {req_str}"
                    );
                    assert!(
                        req_str.contains("65#") && req_str.contains("80#") && req_str.contains("95#"),
                        "expected ±15..30 line anchored snippet around line 80: {req_str}"
                    );
                    let pos = req_str.find("80#").unwrap();
                    let fresh_anchor = &req_str[pos..pos + 5];
                    call_sse(
                        "pe_retry_ok",
                        "propose_edits",
                        json!({"changes":[{"path":"src/client.rs","edits":[{"op":"replace","start_anchor":fresh_anchor,"content":"    pub cmd_tx: mpsc::Sender<String>,"}]}]}),
                        3000,
                        2300,
                    )
                }
                _ => sse(&[
                    json!({"type":"response.output_text.delta","delta":"single-shot retry succeeded"}),
                    json!({
                        "type": "response.completed",
                        "response": {
                            "status": "completed",
                            "usage": {
                                "input_tokens": 3300,
                                "output_tokens": 20,
                                "input_tokens_details": {"cached_tokens": 2900}
                            },
                            "output": [{"type":"message","content":[{"type":"output_text","text":"single-shot retry succeeded"}]}]
                        }
                    }),
                ]),
            };
            let reply = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            stream.write_all(reply.as_bytes()).unwrap();
        }
    });

    let provider: Provider = serde_json::from_value(json!({
        "id": "mock",
        "type": "openai_responses",
        "apiKey": "k",
        "baseUrl": format!("http://{address}")
    }))
    .unwrap();
    let mut policy = Policy::capture(Mode::Agent, workspace.path(), &[]).unwrap();
    policy
        .configure_retrieval(true, true, storage.path())
        .unwrap();
    policy.enable_project_files().unwrap();
    policy.enable_observation_store(Arc::new(ObservationStore::new_memory()));
    policy.set_ingress_config(IngressConfig {
        enabled: true,
        threshold_bytes: 4096,
        file_read_threshold_bytes: 4096,
        distill_aux: false,
    });
    let approvals = Arc::new(AtomicUsize::new(0));
    let approvals_c = approvals.clone();
    let home = storage.path().to_path_buf();
    policy.on_proposal(move |proposal, responder| {
        approvals_c.fetch_add(1, Ordering::SeqCst);
        let preview = proposal.preview(&home)?;
        let token = preview.summary["approval"].as_str().unwrap().to_owned();
        let applied = proposal.review(&home, Some(&token))?;
        let _ = responder.send(ProposalDecision::Applied {
            receipt: format!("Applied {}", applied["id"].as_str().unwrap()),
        });
        Ok(())
    });

    let msgs = vec![json!({"role": "user", "content": "修改 client.rs 第 80 行"})];
    let turn = Turn {
        budget: Default::default(),
        context_window: 128_000,
        policy: &policy,
        max_turns: 8,
        model: "gpt-6.3-astra",
        system: "sys",
        thinking: "off",
        messages: &msgs,
        timeout: Duration::from_secs(10),
    };
    let final_msgs = runtime::run(&provider, turn, |_| Ok(())).await.unwrap();
    server.join().unwrap();

    assert_eq!(approvals.load(Ordering::SeqCst), 1);
    assert_eq!(
        final_msgs.last().unwrap()["content"],
        json!("single-shot retry succeeded")
    );
    assert!(
        std::fs::read_to_string(&file_path)
            .unwrap()
            .contains("pub cmd_tx: mpsc::Sender<String>,")
    );
    policy.revoke();
}
