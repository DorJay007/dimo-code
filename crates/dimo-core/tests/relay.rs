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
                #[cfg(any(target_os = "macos", target_os = "linux"))]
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

#[cfg(any(target_os = "macos", target_os = "linux"))]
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
    let run = relay(vec![(200, &read), (0, "")], json!({"testProject":true})).await;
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
    let run = relay(vec![(0, "")], json!({})).await;
    assert_eq!(run.failure().stage, "send");
    assert!(!run.failure().retryable);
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
        (1, json!({"firstResponseMs":60}), "firstResponseTimeout"),
        (200, json!({"streamIdleMs":60}), "idleTimeout"),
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
