use super::*;
use crate::tools::hash;

#[test]
fn staged_anchors_review_commit_and_undo_together() -> Result<()> {
    use crate::tools::{Mode, Policy};
    let root = tempfile::tempdir()?;
    let home = tempfile::tempdir()?;
    let path = root.path().join("doc.md");
    let original = "old\r\nkeep\r\ntail\r\n";
    fs::write(&path, original)?;
    let paths = ["doc.md".into()];
    let mut policy = Policy::capture(Mode::Agent, root.path(), &paths)?;
    policy.enable_edit_proposals(&paths)?;
    let chunk = |line: usize, source: &str, content: &str| json!({"stage":true,"changes":[{"path":"doc.md","edits":[{"op":"replace","start_anchor":format!("{line}#{}",hash(source)),"content":content}]}]});
    let mut staging = Staging::default();
    let first = chunk(1, "old", &"中文".repeat(2000));
    assert!(staging.accept(&policy, &first)?.is_none());
    assert!(staging.accept(&policy, &first).is_err());
    assert!(staging.accept(&policy, &chunk(3, "tail", "new"))?.is_none());
    assert_eq!(fs::read_to_string(&path)?, original);
    let finish = json!({"changes":[]});
    let proposal = staging.accept(&policy, &finish)?.unwrap();
    let preview = proposal.preview(home.path())?;
    assert_eq!(preview.files.len(), 1);
    assert_eq!(
        preview.files[0].after,
        format!("{}\r\nkeep\r\nnew\r\n", "中文".repeat(2000))
    );
    let receipt = proposal.review(home.path(), preview.summary["approval"].as_str())?;
    assert_eq!(receipt["state"], "Applied");
    let undo = |token: Option<&str>| {
        execute(
            root.path(),
            home.path(),
            "undo",
            receipt["id"].as_str(),
            token,
        )
    };
    undo(undo(None)?["approval"].as_str())?;
    assert_eq!(fs::read_to_string(&path)?, original);
    fs::write(&path, "old\r\nexternal\r\ntail\r\n")?;
    assert!(staging.accept(&policy, &finish).is_err());
    Ok(())
}

#[test]
fn proposals_require_agent_and_exact_edit_scope() -> Result<()> {
    use crate::tools::{Mode, Policy};
    let directory = tempfile::tempdir()?;
    let root = directory.path();
    let paths = ["note".to_owned(), "reference".to_owned()];
    for path in &paths {
        fs::write(root.join(path), "before")?;
    }
    for mode in [Mode::Ask, Mode::Plan] {
        let mut policy = Policy::capture(mode, root, &paths)?;
        assert!(policy.enable_edit_proposals(&paths).is_err());
    }
    let mut policy = Policy::capture(Mode::Agent, root, &paths)?;
    let change = json!({"path":"note","old_str":"before","new_str":"after"});
    let valid = json!({"changes":[change]});
    assert!(policy.propose(&valid).is_err());
    assert!(policy.enable_edit_proposals(&["unknown".into()]).is_err());
    policy.enable_edit_proposals(&paths[..1])?;
    for chat in [false, true] {
        let schema = policy.schema(chat).unwrap();
        let tool = schema.as_array().unwrap().last().unwrap();
        let tool = if chat { &tool["function"] } else { tool };
        assert_eq!(tool["name"], "propose_edits");
        assert_eq!(
            tool["parameters"]["properties"]["changes"]["items"]["properties"]["path"]["enum"],
            json!(["note"])
        );
    }
    for invalid in [
        json!({"changes":[change,{"path":"reference","old_str":"before","new_str":"after"}]}),
        json!({"changes":[{"path":"note","old_str":"before","new_str":"after","replace_all":true}]}),
        json!({"changes":[change], "approve":true}),
    ] {
        assert!(policy.propose(&invalid).is_err());
    }
    let proposal = policy.propose(&valid)?;
    let storage = tempfile::tempdir()?;
    let home = storage.path();
    let preview = proposal.review(home, None)?;
    assert_eq!(fs::read_to_string(root.join("note"))?, "before");
    assert!(proposal.review(home, Some("yes")).is_err());
    fs::write(root.join("note"), "before + concurrent edit")?;
    assert!(policy.propose(&valid).is_err());
    assert!(proposal.review(home, preview["approval"].as_str()).is_err());
    assert_eq!(
        fs::read_to_string(root.join("note"))?,
        "before + concurrent edit"
    );
    assert_eq!(
        execute(root, home, "list", None, None)?["transactions"],
        json!([])
    );
    Ok(())
}

#[tokio::test(flavor = "current_thread")]
async fn proposal_is_terminal_and_never_dispatched_as_a_read() -> Result<()> {
    use crate::runtime::{Event, TextProvider, Turn, run};
    use crate::tools::{Call, Mode, Policy};
    struct Provider(Vec<Call>);
    impl TextProvider for Provider {
        async fn stream(
            &self,
            _: Turn<'_>,
            _: impl FnMut(Event<'_>) -> Result<()>,
        ) -> Result<Vec<Call>> {
            Ok(self.0.clone())
        }
    }
    let directory = tempfile::tempdir()?;
    let root = directory.path();
    fs::write(root.join("note"), "before")?;
    let paths = ["note".to_owned()];
    let mut policy = Policy::capture(Mode::Agent, root, &paths)?;
    policy.enable_edit_proposals(&paths)?;
    let turn = || Turn {
        budget: Default::default(),
        policy: &policy,
        messages: &[],
        system: "",
        model: "mock",
        thinking: "off",
        timeout: Duration::from_secs(2),
        max_turns: 1,
        context_window: 8000,
    };
    let edit = Call::parse(
        "edit",
        "propose_edits",
        r#"{"changes":[{"path":"note","old_str":"before","new_str":"after"}]}"#,
    )?;
    let read = Call::parse("read", "read", r#"{"path":"note"}"#)?;
    let mixed = Provider(vec![read, edit.clone()]);
    let error = run(&mixed, turn(), |event| {
        assert!(matches!(event, Event::Start(_)));
        Ok(())
    })
    .await
    .unwrap_err();
    assert!(error.to_string().contains("混用"));
    let miss = Provider(vec![Call::parse(
        "miss",
        "propose_edits",
        r#"{"changes":[{"path":"note","old_str":"absent","new_str":"after"}]}"#,
    )?]);
    let failure = run(&miss, turn(), |_| Ok(())).await.unwrap_err();
    assert_eq!(
        failure
            .downcast_ref::<EditValidationFailure>()
            .unwrap()
            .reason,
        "未找到原文"
    );
    assert!(failure.to_string().contains("未找到原文"));
    let mut pending = None;
    let messages = run(&Provider(vec![edit]), turn(), |event| {
        if let Event::Proposal(proposal) = event {
            pending = Some(proposal);
        }
        Ok(())
    })
    .await?;
    assert!(!serde_json::to_string(&messages)?.contains("after"));
    assert_eq!(fs::read_to_string(root.join("note"))?, "before");
    let storage = tempfile::tempdir()?;
    let proposal = pending.unwrap();
    let preview = proposal.review(storage.path(), None)?;
    let receipt = proposal.review(storage.path(), preview["approval"].as_str())?;
    assert_eq!(receipt["state"], "Applied");
    assert_eq!(fs::read_to_string(root.join("note"))?, "after");
    policy.revoke();
    let revoked = run(&miss, turn(), |_| Ok(())).await.unwrap_err();
    assert!(revoked.to_string().contains("撤销"));
    assert!(revoked.downcast_ref::<EditValidationFailure>().is_none());
    Ok(())
}

thread_local! {
    static PAUSE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

#[test]
fn lifecycle_undo_conflict() -> Result<()> {
    let base = tempfile::tempdir()?;
    let root = base.path().join("project");
    fs::create_dir(&root)?;
    fs::write(root.join("a"), "old")?;
    fs::write(root.join("b"), "")?;
    let plan = base.path().join("plan.json");
    fs::write(&plan,json!([{"op":"rename_file","path":"a","to":"nested/new"},{"op":"delete_file","path":"b"},{"op":"create_file","path":"c","content":""}]).to_string())?;
    let run = |action: &str, input: Option<&str>, approval: Option<&str>| {
        execute(&root, base.path(), action, input, approval)
    };
    let preview = run("preview", plan.to_str(), None)?;
    assert!(!root.join("nested").exists());
    assert!(preview["diffs"].to_string().contains("/dev/null"));
    let result = run("apply", plan.to_str(), preview["approval"].as_str())?;
    assert_eq!(fs::read_to_string(root.join("nested/new"))?, "old");
    assert!(!root.join("a").exists() && !root.join("b").exists());
    let id = result["id"].as_str();
    let undo = run("undo", id, None)?;
    fs::write(root.join("c"), "external")?;
    assert!(run("undo", id, undo["approval"].as_str()).is_err());
    fs::write(root.join("c"), "")?;
    run("undo", id, undo["approval"].as_str())?;
    assert_eq!(fs::read_to_string(root.join("a"))?, "old");
    assert!(root.join("b").exists() && !root.join("c").exists());
    assert!(!root.join("nested").exists());
    let redo = run("redo", id, None)?;
    run("redo", id, redo["approval"].as_str())?;
    assert_eq!(fs::read_to_string(root.join("nested/new"))?, "old");
    Ok(())
}

pub(super) fn pause_after_exchange() {
    if PAUSE.get() {
        fs::write(
            PathBuf::from(std::env::var_os("DIMO_TXN_TEST_CHILD_HOME").unwrap()).join("swapped"),
            "ready",
        )
        .unwrap();
        std::thread::sleep(Duration::from_secs(20));
        panic!("测试父进程未在期限内终止子进程");
    }
}

#[test]
fn killed_writer_recovers_after_restart() -> Result<()> {
    #[cfg(unix)]
    use std::os::unix::process::ExitStatusExt;
    use std::{process::Command, time::Instant};
    if let Some(home) = std::env::var_os("DIMO_TXN_TEST_CHILD_HOME") {
        let base = PathBuf::from(home);
        let root = base.join("project");
        let action = std::env::var("DIMO_TXN_TEST_ACTION")?;
        let input = std::env::var("DIMO_TXN_TEST_INPUT")?;
        let token = std::env::var("DIMO_TXN_TEST_APPROVAL")?;
        PAUSE.set(true);
        execute(&root, &base, &action, Some(&input), Some(&token))?;
        bail!("子进程不应正常提交");
    }
    for undo in [false, true] {
        let (base, root, _, _) = fixture()?;
        let plan = base.path().join("edits.json");
        let run = |action: &str, input: Option<&str>, token: Option<&str>| {
            execute(&root, base.path(), action, input, token)
        };
        let preview = run("preview", plan.to_str(), None)?;
        let (action, input, approval) = if undo {
            let applied = run("apply", plan.to_str(), preview["approval"].as_str())?;
            let id = applied["id"].as_str().unwrap();
            let approval = run("undo", Some(id), None)?;
            ("undo", id.to_owned(), approval)
        } else {
            ("apply", plan.to_str().unwrap().to_owned(), preview)
        };
        let mut child = Command::new(std::env::current_exe()?)
            .args([
                "--exact",
                "transaction::tests::killed_writer_recovers_after_restart",
            ])
            .env("DIMO_TXN_TEST_CHILD_HOME", base.path())
            .env("DIMO_TXN_TEST_ACTION", action)
            .env("DIMO_TXN_TEST_INPUT", input)
            .env(
                "DIMO_TXN_TEST_APPROVAL",
                approval["approval"].as_str().unwrap(),
            )
            .spawn()?;
        let (original, changed) = if undo { ("new", "old") } else { ("old", "new") };
        let start = Instant::now();
        while !base.path().join("swapped").exists() {
            if let Some(status) = child.try_wait()? {
                bail!("子进程提前退出：{status}");
            }
            if start.elapsed() > Duration::from_secs(8) {
                child.kill()?;
                child.wait()?;
                bail!("未观察到文件交换");
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        child.kill()?;
        let status = child.wait()?;
        #[cfg(unix)]
        assert_eq!(status.signal(), Some(9));
        #[cfg(windows)]
        assert!(!status.success());
        assert_eq!(fs::read_to_string(root.join("first"))?, changed);
        assert_eq!(fs::read_to_string(root.join("second"))?, original);
        let list = run("list", None, None)?;
        let entry = &list["transactions"][0];
        assert_eq!(entry["state"], if undo { "Undoing" } else { "Applying" });
        assert!(run("prune", Some("0"), None).is_err());
        assert!(run("preview", plan.to_str(), None).is_err());
        let id = entry["id"].as_str();
        let recovery = run("recover", id, None)?;
        run("recover", id, recovery["approval"].as_str())?;
        for name in ["first", "second"] {
            assert_eq!(fs::read_to_string(root.join(name))?, original);
        }
        assert!(run("recover", id, None).is_err());
    }
    Ok(())
}

fn fixture() -> Result<(tempfile::TempDir, PathBuf, PathBuf, Journal)> {
    let base = tempfile::tempdir()?;
    let root = base.path().join("project");
    fs::create_dir(&root)?;
    let root = root.canonicalize()?;
    let workspace = digest(root.as_os_str().as_encoded_bytes());
    let dir = directory(&root, base.path(), &workspace)?;
    let path = dir.join(format!("{}.txn", Uuid::new_v4()));
    for name in ["first", "second"] {
        fs::write(root.join(name), "old")?;
    }
    let plan = base.path().join("edits.json");
    fs::write(&plan, json!([{"path":"first","old_str":"old","new_str":"new"},{"path":"second","old_str":"old","new_str":"new"}]).to_string())?;
    let journal = Journal::plan(&root, workspace, plan.to_str().unwrap())?;
    Ok((base, root, path, journal))
}

#[test]
fn full_history_blocks_new_plans_but_allows_recovery() -> Result<()> {
    let (base, root, path, mut journal) = fixture()?;
    let dir = path.parent().unwrap();
    for _ in 0..29 {
        journal.save(&dir.join(format!("{}.txn", Uuid::new_v4())))?;
    }
    let plan = base.path().join("edits.json");
    let run = |action: &str, input: Option<&str>, token: Option<&str>| {
        execute(&root, base.path(), action, input, token)
    };
    let preview = run("preview", plan.to_str(), None)?;
    journal.state = State::Applying;
    journal.save(&path)?;
    let id = path.file_stem().unwrap().to_str();
    let recovery = run("recover", id, None)?;
    run("recover", id, recovery["approval"].as_str())?;
    let error = run("apply", plan.to_str(), preview["approval"].as_str()).unwrap_err();
    assert!(error.to_string().contains("txn prune 29"), "{error}");
    assert_eq!(fs::read_to_string(root.join("first"))?, "old");
    let cleanup = run("prune", Some("29"), None)?;
    assert_eq!(cleanup["remove"].as_array().unwrap().len(), 1);
    run("prune", Some("29"), cleanup["approval"].as_str())?;
    run("apply", plan.to_str(), preview["approval"].as_str())?;
    assert_eq!(
        run("list", None, None)?["transactions"]
            .as_array()
            .unwrap()
            .len(),
        30
    );
    Ok(())
}

#[test]
fn concurrent_change_rolls_back_only_exchanged_files() -> Result<()> {
    let (_base, root, path, mut journal) = fixture()?;
    let images = journal.inspect(&root, false)?;
    fs::write(root.join("second"), "external")?;
    let error = journal.commit(&root, &path, &images, true).unwrap_err();
    assert!(error.to_string().contains("已回滚"), "{error:#}");
    assert_eq!(fs::read_to_string(root.join("first"))?, "old");
    assert_eq!(fs::read_to_string(root.join("second"))?, "external");
    assert_eq!(fs::read_dir(root)?.count(), 2);
    let disk = Journal::load(&path)?;
    assert_eq!(disk.state, State::Undone);
    Ok(())
}

#[cfg(windows)]
#[test]
fn windows_replacement_preserves_streams_and_rejects_new_file_identity() -> Result<()> {
    let (base, root, _, _) = fixture()?;
    let plan = base.path().join("edits.json");
    let first = root.join("first");
    let stream = root.join("first:metadata");
    let run = |action: &str, input: Option<&str>, approval: Option<&str>| {
        execute(&root, base.path(), action, input, approval)
    };
    let preview = run("preview", plan.to_str(), None)?;
    fs::rename(&first, root.join("original"))?;
    fs::write(&first, "old")?;
    assert!(run("apply", plan.to_str(), preview["approval"].as_str()).is_err());
    assert_eq!(fs::read_to_string(&first)?, "old");
    fs::write(&stream, "external metadata")?;
    let preview = run("preview", plan.to_str(), None)?;
    let receipt = run("apply", plan.to_str(), preview["approval"].as_str())?;
    assert_eq!(fs::read_to_string(&first)?, "new");
    assert_eq!(fs::read_to_string(&stream)?, "external metadata");
    let id = receipt["id"].as_str();
    let undo = run("undo", id, None)?;
    run("undo", id, undo["approval"].as_str())?;
    assert_eq!(fs::read_to_string(&first)?, "old");
    assert_eq!(fs::read_to_string(stream)?, "external metadata");
    Ok(())
}

#[cfg(windows)]
#[test]
fn windows_conflicting_create_never_overwrites_and_rolls_back() -> Result<()> {
    let (base, root, path, original) = fixture()?;
    let plan = base.path().join("edits.json");
    fs::write(&plan, json!([
        {"path":"first", "old_str":"old", "new_str":"new"},
        {"op":"create_file", "path":"second", "content":"new"}
    ]).to_string())?;
    fs::remove_file(root.join("second"))?;
    let mut journal = Journal::plan(&root, original.workspace, plan.to_str().unwrap())?;
    let images = journal.inspect(&root, false)?;
    fs::write(root.join("second"), "external")?;
    assert!(journal.commit(&root, &path, &images, true).is_err());
    assert_eq!(fs::read_to_string(root.join("first"))?, "old");
    assert_eq!(fs::read_to_string(root.join("second"))?, "external");
    assert_eq!(Journal::load(&path)?.state, State::Undone);
    assert_eq!(fs::read_dir(root)?.count(), 2);
    Ok(())
}

#[cfg(windows)]
#[test]
fn windows_rejects_linked_history_and_case_aliases() -> Result<()> {
    let (base, root, path, journal) = fixture()?;
    journal.save(&path)?;
    let alias = base.path().join("journal-link");
    fs::hard_link(&path, &alias)?;
    assert!(execute(&root, base.path(), "list", None, None).is_err());
    fs::remove_file(alias)?;
    let plan = base.path().join("edits.json");
    fs::write(&plan, json!([
        {"op":"create_file", "path":r"sub\new.txt", "content":"a"},
        {"op":"create_file", "path":"sub/NEW.txt", "content":"b"}
    ]).to_string())?;
    assert!(execute(&root, base.path(), "preview", plan.to_str(), None).is_err());
    assert!(!root.join("sub").exists());
    Ok(())
}

#[test]
fn damaged_journal_blocks_writes_and_keeps_workspace_intact() -> Result<()> {
    let (base, root, path, journal) = fixture()?;
    journal.save(&path)?;
    let text = fs::read_to_string(&path)?;
    fs::write(&path, text.replace("old", "bad"))?;
    assert!(Journal::load(&path).is_err());
    assert!(execute(&root, base.path(), "list", None, None).is_err());
    assert_eq!(fs::read_to_string(root.join("first"))?, "old");
    let home = root.join("must-not-create");
    assert!(execute(&root, &home, "list", None, None).is_err());
    assert!(!home.exists());
    Ok(())
}

#[test]
fn interrupted_apply_and_undo_require_explicit_recovery() -> Result<()> {
    for pending in [State::Applying, State::Undoing] {
        let (base, root, path, mut journal) = fixture()?;
        let id = path.file_stem().unwrap().to_str().unwrap();
        journal.state = pending;
        journal.save(&path)?;
        fs::write(root.join("first"), "new")?;
        let run = |action, token| execute(&root, base.path(), action, Some(id), token);
        assert!(run("undo", None).is_err());
        let preview = run("recover", None)?;
        assert_eq!(fs::read_to_string(root.join("first"))?, "new");
        assert!(run("recover", Some("incorrect")).is_err());
        run("recover", preview["approval"].as_str())?;
        let expected = if pending == State::Applying {
            "old"
        } else {
            "new"
        };
        for name in ["first", "second"] {
            assert_eq!(fs::read_to_string(root.join(name))?, expected);
        }
        assert!(run("recover", None).is_err());
    }
    Ok(())
}

#[test]
fn anchors_validate_original_and_preserve_line_endings() -> Result<()> {
    let source = "甲\r\n乙\r\n丙\r\n";
    let first = format!("1#{}", hash("甲"));
    let second = format!("2#{}", hash("乙"));
    let third = format!("3#{}", hash("丙"));
    let edit = |edits: Value| -> Result<String> {
        serde_json::from_value::<edit::Edit>(json!({"path":"example","edits":edits}))?.apply(source)
    };
    let replace = json!({"op":"replace","start_anchor":first,"end_anchor":second,"content":"丁"});
    let insert = json!({"op":"insert_after","start_anchor":third,"content":"戊"});
    assert_eq!(edit(json!([insert, replace]))?, "丁\r\n丙\r\n戊\r\n");
    assert!(edit(json!([replace, {"op":"delete","start_anchor":second}])).is_err());
    assert!(edit(json!([{"op":"delete","start_anchor":"2#!!"}])).is_err());
    Ok(())
}

#[test]
fn lock_and_conflicting_recovery_fail_closed() -> Result<()> {
    let (base, root, path, mut journal) = fixture()?;
    let lock = lock_file(path.parent().unwrap())?;
    lock.try_lock()?;
    assert!(execute(&root, base.path(), "list", None, None).is_err());
    drop(lock);
    journal.state = State::Applying;
    journal.save(&path)?;
    fs::write(root.join("second"), "external")?;
    let id = path.file_stem().unwrap().to_str();
    assert!(execute(&root, base.path(), "recover", id, None).is_err());
    assert_eq!(fs::read_to_string(root.join("second"))?, "external");
    Ok(())
}

#[tokio::test(flavor = "current_thread")]
async fn auto_approved_proposals_continue_across_multiple_files_and_preserve_undo() -> Result<()> {
    use crate::{
        config::Provider,
        runtime::{self, Turn},
        tools::{Mode, Policy, ProposalDecision},
    };
    use std::{
        io::{BufRead, BufReader, Read, Write},
        net::TcpListener,
    };

    let call = |id: &str, name: &str, args: Value| {
        format!(
            "data: {}\n\n",
            json!({
                "type": "response.completed",
                "response": {
                    "status": "completed",
                    "output": [{
                        "type": "function_call",
                        "call_id": id,
                        "name": name,
                        "arguments": args.to_string()
                    }]
                }
            })
        )
    };
    let done = "data: {\"type\":\"response.output_text.delta\",\"delta\":\"全部修改完成\"}\n\ndata: {\"type\":\"response.completed\",\"response\":{\"status\":\"completed\",\"output\":[{\"type\":\"message\",\"content\":[{\"type\":\"output_text\",\"text\":\"全部修改完成\"}]}]}}\n\n";

    let replies = vec![
        format!(
            "data: {}\n\n",
            json!({
                "type": "response.completed",
                "response": {
                    "status": "completed",
                    "output": [
                        {"type":"function_call","call_id":"r-a","name":"read_file","arguments":json!({"path":"a.txt"}).to_string()},
                        {"type":"function_call","call_id":"r-b","name":"read_file","arguments":json!({"path":"b.txt"}).to_string()}
                    ]
                }
            })
        ),
        call(
            "e-a",
            "propose_edits",
            json!({"changes":[{"path":"a.txt","old_str":"old-a","new_str":"new-a"}]}),
        ),
        call(
            "e-b",
            "propose_edits",
            json!({"changes":[{"path":"b.txt","old_str":"old-b","new_str":"new-b"}]}),
        ),
        call(
            "c-c",
            "create_file",
            json!({"path":"c.txt","content":"created-c"}),
        ),
        done.to_owned(),
    ];

    let listener = TcpListener::bind("127.0.0.1:0")?;
    let address = listener.local_addr()?;
    let server = std::thread::spawn(move || {
        let mut requests = Vec::new();
        listener.set_nonblocking(true).unwrap();
        for body in replies {
            let deadline = std::time::Instant::now() + Duration::from_secs(5);
            let mut stream = loop {
                if let Ok((s, _)) = listener.accept() {
                    break s;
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
            let mut req = vec![0; size];
            reader.read_exact(&mut req).unwrap();
            requests.push(serde_json::from_slice::<Value>(&req).unwrap());
            write!(
                stream,
                "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Type: text/event-stream\r\n\r\n{body}"
            )
            .unwrap();
        }
        requests
    });

    let workspace = tempfile::tempdir()?;
    let storage = tempfile::tempdir()?;
    fs::write(workspace.path().join("a.txt"), "old-a")?;
    fs::write(workspace.path().join("b.txt"), "old-b")?;

    let provider: Provider = serde_json::from_value(json!({
        "id": "mock",
        "type": "openai_responses",
        "apiKey": "k",
        "baseUrl": format!("http://{address}")
    }))?;
    let mut policy = Policy::capture(Mode::Agent, workspace.path(), &[])?;
    policy.configure_retrieval(true, true, storage.path())?;
    policy.enable_project_files()?;
    let home = storage.path().to_path_buf();
    policy.on_proposal(move |proposal, responder| {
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

    let messages = vec![json!({"role":"user","content":"依次修改 a.txt、b.txt 并创建 c.txt"})];
    let turn = Turn {
        budget: Default::default(),
        context_window: 128_000,
        policy: &policy,
        max_turns: 10,
        model: "gpt-6.3-astra",
        system: "test",
        thinking: "off",
        messages: &messages,
        timeout: Duration::from_secs(5),
    };
    let final_messages = runtime::run(&provider, turn, |_| Ok(())).await?;
    let requests = server.join().unwrap();

    assert_eq!(requests.len(), 5);
    let has_applied_output = |req: &Value, call_id: &str| {
        req["input"].as_array().is_some_and(|items| {
            items.iter().any(|item| {
                item["type"] == "function_call_output"
                    && item["call_id"] == call_id
                    && item["output"]
                        .as_str()
                        .is_some_and(|s| s.contains("\"applied\":true"))
            })
        })
    };
    assert!(has_applied_output(&requests[2], "e-a"));
    assert!(has_applied_output(&requests[3], "e-b"));
    assert!(has_applied_output(&requests[4], "c-c"));
    assert_eq!(
        final_messages.last().unwrap()["content"],
        json!("全部修改完成")
    );
    assert_eq!(fs::read_to_string(workspace.path().join("a.txt"))?, "new-a");
    assert_eq!(fs::read_to_string(workspace.path().join("b.txt"))?, "new-b");
    assert_eq!(
        fs::read_to_string(workspace.path().join("c.txt"))?,
        "created-c"
    );

    // Every auto-applied edit must preserve full transaction history & /txn undo!
    let list = execute(workspace.path(), storage.path(), "list", None, None)?;
    let txns = list["transactions"].as_array().unwrap();
    assert_eq!(txns.len(), 3);
    for txn in txns {
        let id = txn["id"].as_str().unwrap();
        let undo_preview = execute(workspace.path(), storage.path(), "undo", Some(id), None)?;
        let token = undo_preview["approval"].as_str().unwrap();
        execute(
            workspace.path(),
            storage.path(),
            "undo",
            Some(id),
            Some(token),
        )?;
    }
    assert_eq!(fs::read_to_string(workspace.path().join("a.txt"))?, "old-a");
    assert_eq!(fs::read_to_string(workspace.path().join("b.txt"))?, "old-b");
    assert!(!workspace.path().join("c.txt").exists());
    policy.revoke();
    Ok(())
}

#[test]
fn edit_validation_failure_reports_structured_anchor_and_drift_diagnostics() -> Result<()> {
    use crate::tools::{Mode, Policy};
    let root = tempfile::tempdir()?;
    let path = root.path().join("sample.rs");
    fs::write(
        &path,
        "fn alpha() -> i32 {\n    let value = 10;\n    value + 1\n}\n",
    )?;
    let paths = ["sample.rs".to_owned()];
    let mut policy = Policy::capture(Mode::Agent, root.path(), &paths)?;
    policy.enable_edit_proposals(&paths)?;

    // 1. Stale anchor returns kind=stale_anchor, closest_line=2, and fresh line#hash snippet
    let stale_err = policy
        .propose(&json!({
            "changes": [{
                "path": "sample.rs",
                "edits": [{"op": "replace", "start_anchor": "2#zz", "content": "    let value = 20;"}]
            }]
        }))
        .err()
        .unwrap();
    let stale = stale_err.downcast_ref::<EditValidationFailure>().unwrap();
    assert_eq!(stale.kind, Some("stale_anchor"));
    assert_eq!(stale.closest_line, Some(2));
    let expected_hash = format!("2#{}|", hash("    let value = 10;"));
    assert!(
        stale.snippet.as_deref().unwrap().contains(&expected_hash),
        "snippet={:?}",
        stale.snippet
    );

    // 2. Out-of-range anchor returns kind=anchor_out_of_range and last valid line snippet
    let oor_err = policy
        .propose(&json!({
            "changes": [{
                "path": "sample.rs",
                "edits": [{"op": "replace", "start_anchor": "99#00", "content": "x"}]
            }]
        }))
        .err()
        .unwrap();
    let oor = oor_err.downcast_ref::<EditValidationFailure>().unwrap();
    assert_eq!(oor.kind, Some("anchor_out_of_range"));
    assert_eq!(oor.closest_line, Some(4));

    // 3. Fuzzy near-miss returns kind=not_found with closest_line pointing to the closest line
    let fuzzy_err = policy
        .propose(&json!({
            "changes": [{
                "path": "sample.rs",
                "old_str": "let value = 999;",
                "new_str": "let value = 20;"
            }]
        }))
        .err()
        .unwrap();
    let fuzzy = fuzzy_err.downcast_ref::<EditValidationFailure>().unwrap();
    assert_eq!(fuzzy.kind, Some("not_found"));
    assert_eq!(fuzzy.closest_line, Some(2));
    assert!(fuzzy.snippet.as_deref().unwrap().contains("2#"));

    // 4. Version drift when file changed on disk returns kind=version_drift
    fs::write(
        &path,
        "fn alpha() -> i32 {\n    let value = 10;\n    value + 99\n}\n",
    )?;
    let drift_err = policy
        .propose(&json!({
            "changes": [{
                "path": "sample.rs",
                "old_str": "let value = 10;",
                "new_str": "let value = 20;"
            }]
        }))
        .err()
        .unwrap();
    let drift = drift_err.downcast_ref::<EditValidationFailure>().unwrap();
    assert_eq!(drift.kind, Some("version_drift"));
    assert!(drift.snippet.is_some());
    Ok(())
}

#[test]
fn cross_file_atomic_group_all_or_nothing_precommit_syntax_and_group_undo() -> Result<()> {
    use crate::tools::{Mode, Policy};
    let root = tempfile::tempdir()?;
    let home = tempfile::tempdir()?;
    let a = root.path().join("a.rs");
    let b = root.path().join("b.rs");
    let c = root.path().join("c.rs");
    fs::write(&a, "pub fn a() -> i32 { 1 }\n")?;
    fs::write(&b, "pub fn b() -> i32 { 2 }\n")?;
    fs::write(&c, "pub fn c() -> i32 { 3 }\n")?;

    let paths = vec!["a.rs".into(), "b.rs".into(), "c.rs".into()];
    let mut policy = Policy::capture(Mode::Agent, root.path(), &paths)?;
    policy.enable_edit_proposals(&paths)?;

    // 1. All-or-nothing: 3rd file fails match -> 0 disk writes on files 1, 2, 3!
    let err3 = policy
        .propose(&json!({
            "changes": [
                {"path": "a.rs", "old_str": "{ 1 }", "new_str": "{ 10 }"},
                {"path": "b.rs", "old_str": "{ 2 }", "new_str": "{ 20 }"},
                {"path": "c.rs", "old_str": "NOT_THERE", "new_str": "{ 30 }"}
            ]
        }))
        .err()
        .unwrap();
    let f3 = err3.downcast_ref::<EditValidationFailure>().unwrap();
    assert_eq!(f3.path, "c.rs");
    assert_eq!(fs::read_to_string(&a)?, "pub fn a() -> i32 { 1 }\n");
    assert_eq!(fs::read_to_string(&b)?, "pub fn b() -> i32 { 2 }\n");
    assert_eq!(fs::read_to_string(&c)?, "pub fn c() -> i32 { 3 }\n");

    // 1b. Multiple failures collect all failing files in `file_failures`.
    let err_multi = policy
        .propose(&json!({
            "changes": [
                {"path": "a.rs", "old_str": "{ 1 }", "new_str": "{ 10 }"},
                {"path": "b.rs", "old_str": "NOPE_B", "new_str": "{ 20 }"},
                {"path": "c.rs", "old_str": "NOPE_C", "new_str": "{ 30 }"}
            ]
        }))
        .err()
        .unwrap();
    let fm = err_multi.downcast_ref::<EditValidationFailure>().unwrap();
    let sub = fm.file_failures.as_ref().unwrap();
    assert_eq!(sub.len(), 2);
    assert_eq!(sub[0].path, "b.rs");
    assert_eq!(sub[1].path, "c.rs");

    // 2. Strict pre-commit Tree-sitter syntax validation rejects broken Rust in file 3 with 0 disk writes!
    policy.set_strict_precommit_syntax(true);
    let err_syn = policy
        .propose(&json!({
            "changes": [
                {"path": "a.rs", "old_str": "{ 1 }", "new_str": "{ 10 }"},
                {"path": "b.rs", "old_str": "{ 2 }", "new_str": "{ 20 }"},
                {"path": "c.rs", "old_str": "{ 3 }", "new_str": "{ let = ; }"}
            ]
        }))
        .err()
        .unwrap();
    let fsyn = err_syn.downcast_ref::<EditValidationFailure>().unwrap();
    assert_eq!(fsyn.kind, Some("precommit_syntax_error"));
    assert!(
        fsyn.syntax_diagnostics
            .as_ref()
            .is_some_and(|d| !d.is_empty() && d[0].path == "c.rs")
    );
    assert_eq!(fs::read_to_string(&a)?, "pub fn a() -> i32 { 1 }\n");
    assert_eq!(fs::read_to_string(&b)?, "pub fn b() -> i32 { 2 }\n");
    assert_eq!(fs::read_to_string(&c)?, "pub fn c() -> i32 { 3 }\n");

    // 3. Valid 3-file atomic commit succeeds with full metadata, and single undo reverts all 3 files!
    let proposal = policy.propose(&json!({
        "changes": [
            {"path": "a.rs", "old_str": "{ 1 }", "new_str": "{ 10 }"},
            {"path": "b.rs", "old_str": "{ 2 }", "new_str": "{ 20 }"},
            {"path": "c.rs", "old_str": "{ 3 }", "new_str": "{ 30 }"}
        ]
    }))?;
    let preview = proposal.preview(home.path())?;
    assert_eq!(preview.summary["filesList"], json!(["a.rs", "b.rs", "c.rs"]));
    assert!(preview.summary["fileHashes"]["a.rs"].is_array());
    assert_eq!(preview.summary["diffStats"].as_array().unwrap().len(), 3);
    assert_eq!(preview.summary["syntaxDiagnostics"], json!([]));
    let token = preview.summary["approval"].as_str().unwrap();
    let receipt = proposal.review(home.path(), Some(token))?;
    assert_eq!(receipt["files"], 3);
    assert_eq!(fs::read_to_string(&a)?, "pub fn a() -> i32 { 10 }\n");
    assert_eq!(fs::read_to_string(&b)?, "pub fn b() -> i32 { 20 }\n");
    assert_eq!(fs::read_to_string(&c)?, "pub fn c() -> i32 { 30 }\n");

    let txn_id = receipt["id"].as_str().unwrap();
    let undo_preview = execute(root.path(), home.path(), "undo", Some(txn_id), None)?;
    execute(
        root.path(),
        home.path(),
        "undo",
        Some(txn_id),
        undo_preview["approval"].as_str(),
    )?;
    assert_eq!(fs::read_to_string(&a)?, "pub fn a() -> i32 { 1 }\n");
    assert_eq!(fs::read_to_string(&b)?, "pub fn b() -> i32 { 2 }\n");
    assert_eq!(fs::read_to_string(&c)?, "pub fn c() -> i32 { 3 }\n");

    // 4. Redo all 3, then externally tamper a.rs and c.rs -> undo MUST fail closed listing BOTH!
    let redo_preview = execute(root.path(), home.path(), "redo", Some(txn_id), None)?;
    execute(
        root.path(),
        home.path(),
        "redo",
        Some(txn_id),
        redo_preview["approval"].as_str(),
    )?;
    fs::write(&a, "pub fn a() -> i32 { 999 }\n")?;
    fs::write(&c, "pub fn c() -> i32 { 888 }\n")?;
    let conflict = execute(root.path(), home.path(), "undo", Some(txn_id), None).unwrap_err();
    let msg = conflict.to_string();
    assert!(
        msg.contains("a.rs") && msg.contains("c.rs"),
        "expected both conflicted files in error: {msg}"
    );
    // b.rs must NOT be partially reverted!
    assert_eq!(fs::read_to_string(&b)?, "pub fn b() -> i32 { 20 }\n");
    Ok(())
}

#[test]
fn edit_failure_receipts_attach_wide_anchored_context_for_invalid_stale_not_found_and_drift()
-> Result<()> {
    use crate::tools::{Mode, Policy, hash};
    let root = tempfile::tempdir()?;
    let path = root.path().join("viewer_client.rs");
    let mut src_lines = Vec::with_capacity(120);
    for i in 1..=120 {
        if i == 80 {
            src_lines.push("    pub cmd_tx: mpsc::UnboundedSender<String>,".to_owned());
        } else {
            src_lines.push(format!("// viewer line {i}: filler content"));
        }
    }
    let content = format!("{}\n", src_lines.join("\n"));
    fs::write(&path, &content)?;
    let paths = ["viewer_client.rs".to_owned()];
    let mut policy = Policy::capture(Mode::Agent, root.path(), &paths)?;
    policy.enable_edit_proposals(&paths)?;

    let expected_l80 = format!(
        "80#{}|     pub cmd_tx: mpsc::UnboundedSender<String>,",
        hash("    pub cmd_tx: mpsc::UnboundedSender<String>,")
    );
    let expected_l65 = format!("65#{}|", hash("// viewer line 65: filler content"));
    let expected_l95 = format!("95#{}|", hash("// viewer line 95: filler content"));

    // 1. Missing `#hash` (`需要 行号#哈希`) must still attach ±15..30 line anchored snippet around line 80.
    let missing_hash = policy
        .propose(&json!({
            "changes": [{
                "path": "viewer_client.rs",
                "edits": [{"op": "replace", "start_anchor": "80", "content": "    pub cmd_tx: mpsc::Sender<String>,"}]
            }]
        }))
        .err()
        .unwrap();
    let f_invalid = missing_hash
        .downcast_ref::<EditValidationFailure>()
        .unwrap();
    assert_eq!(f_invalid.kind, Some("invalid_anchor"));
    assert_eq!(f_invalid.reason, "需要 行号#哈希");
    assert_eq!(f_invalid.closest_line, Some(80));
    let snip_invalid = f_invalid.snippet.as_deref().unwrap();
    assert!(snip_invalid.contains(&expected_l80), "snippet={snip_invalid}");
    assert!(snip_invalid.contains(&expected_l65), "snippet={snip_invalid}");
    assert!(snip_invalid.contains(&expected_l95), "snippet={snip_invalid}");
    assert!(
        snip_invalid.lines().count() >= 31,
        "expected >=31 anchored lines (±15..20), got {}",
        snip_invalid.lines().count()
    );

    // 2. Stale anchor (`第 80 行锚点已失效`) returns wide anchored snippet around line 80.
    let stale_err = policy
        .propose(&json!({
            "changes": [{
                "path": "viewer_client.rs",
                "edits": [{"op": "replace", "start_anchor": "80#zz", "content": "    pub cmd_tx: mpsc::Sender<String>,"}]
            }]
        }))
        .err()
        .unwrap();
    let f_stale = stale_err.downcast_ref::<EditValidationFailure>().unwrap();
    assert_eq!(f_stale.kind, Some("stale_anchor"));
    let snip_stale = f_stale.snippet.as_deref().unwrap();
    assert!(snip_stale.contains(&expected_l80));
    assert!(snip_stale.contains(&expected_l65));
    assert!(snip_stale.contains(&expected_l95));

    // 3. `not_found` (`未找到原文`) returns wide anchored snippet near closest line.
    let nf_err = policy
        .propose(&json!({
            "changes": [{
                "path": "viewer_client.rs",
                "old_str": "pub cmd_tx: mpsc::BoundedSender<String>,",
                "new_str": "pub cmd_tx: mpsc::Sender<String>,"
            }]
        }))
        .err()
        .unwrap();
    let f_nf = nf_err.downcast_ref::<EditValidationFailure>().unwrap();
    assert_eq!(f_nf.kind, Some("not_found"));
    assert_eq!(f_nf.closest_line, Some(80));
    let snip_nf = f_nf.snippet.as_deref().unwrap();
    assert!(snip_nf.contains(&expected_l80));
    assert!(snip_nf.contains(&expected_l65));
    assert!(snip_nf.contains(&expected_l95));

    // 4. Using the anchor extracted directly from `invalid_anchor` snippet succeeds in one shot!
    let fresh_anchor = expected_l80.split('|').next().unwrap();
    let proposal = policy.propose(&json!({
        "changes": [{
            "path": "viewer_client.rs",
            "edits": [{"op": "replace", "start_anchor": fresh_anchor, "content": "    pub cmd_tx: mpsc::Sender<String>,"}]
        }]
    }))?;
    let home = tempfile::tempdir()?;
    let preview = proposal.preview(home.path())?;
    let token = preview.summary["approval"].as_str().unwrap();
    proposal.review(home.path(), Some(token))?;
    assert!(fs::read_to_string(&path)?.contains("pub cmd_tx: mpsc::Sender<String>,"));
    Ok(())
}
