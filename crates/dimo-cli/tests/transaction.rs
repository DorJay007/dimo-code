#![cfg(any(target_os = "macos", target_os = "linux", windows))]

mod support;
#[cfg(unix)]
use std::os::unix::fs::{PermissionsExt, symlink};
use serde_json::{Value, json};
use std::{
    fs,
    path::Path,
    process::Output,
};

fn txn(base: &Path, args: &[&str]) -> Output {
    support::cli()
        .env("DIMO_CODE_HOME", base.join("home"))
        .current_dir(base.join("workspace"))
        .arg("txn")
        .args(args)
        .output()
        .unwrap()
}

fn success(base: &Path, args: &[&str]) -> Value {
    let output = txn(base, args);
    assert!(output.status.success(), "{args:?} {output:?}");
    serde_json::from_slice(&output.stdout).unwrap()
}

#[test]
fn pruning_is_explicit_versioned_and_never_rewrites_workspace_files() {
    let temp = tempfile::tempdir().unwrap();
    let base = temp.path();
    let root = base.join("workspace");
    fs::create_dir(&root).unwrap();
    let file = root.join("note");
    fs::write(&file, "a").unwrap();
    let apply = |old: &str, new: &str| {
        fs::write(
            root.join("plan.json"),
            json!([{"path":"note","old_str":old,"new_str":new}]).to_string(),
        )
        .unwrap();
        let preview = success(base, &["preview", "plan.json"]);
        success(
            base,
            &[
                "apply",
                "plan.json",
                "--approve",
                preview["approval"].as_str().unwrap(),
            ],
        );
    };
    apply("a", "b");
    let stale = success(base, &["prune", "0"]);
    apply("b", "c");
    assert!(
        !txn(
            base,
            &[
                "prune",
                "0",
                "--approve",
                stale["approval"].as_str().unwrap()
            ]
        )
        .status
        .success()
    );
    let before = success(base, &["list"]);
    assert_eq!(before["transactions"].as_array().unwrap().len(), 2);
    let prune = success(base, &["prune", "1"]);
    assert_eq!(prune["remove"][0], before["transactions"][1]);
    assert_eq!(success(base, &["list"]), before);
    let approved = prune["approval"].as_str().unwrap();
    assert!(
        !txn(base, &["prune", "0", "--approve", approved])
            .status
            .success()
    );
    let result = success(base, &["prune", "1", "--approve", approved]);
    assert_eq!(result["freedBytes"], prune["freeBytes"]);
    let after = success(base, &["list"]);
    assert_eq!(after["transactions"], json!([before["transactions"][0]]));
    assert_eq!(after["usedBytes"], before["transactions"][0]["bytes"]);
    assert_eq!(fs::read_to_string(file).unwrap(), "c");
}

#[test]
fn approval_binds_content_and_undo_redo_survive_restart() {
    let temp = tempfile::tempdir().unwrap();
    let base = temp.path();
    let root = base.join("workspace");
    fs::create_dir_all(root.join("src")).unwrap();
    let first = root.join("src/a");
    let second = root.join("b");
    fs::write(&first, "old\r\n").unwrap();
    #[cfg(unix)]
    fs::set_permissions(&first, fs::Permissions::from_mode(0o750)).unwrap();
    fs::write(&second, "one one").unwrap();
    fs::write(
        root.join("plan.json"),
        json!([
            {"path":"src/a","old_str":"old","new_str":"新"},
            {"path":"b","old_str":"one","new_str":"two","replace_all":true}
        ])
        .to_string(),
    )
    .unwrap();
    let preview = success(base, &["preview", "plan.json"]);
    assert!(preview["diffs"][0].as_str().unwrap().contains("+新"));
    assert_eq!(fs::read_to_string(&first).unwrap(), "old\r\n");
    assert!(!txn(base, &["apply", "plan.json"]).status.success());
    fs::write(&second, "one more").unwrap();
    let apply = |token| txn(base, &["apply", "plan.json", "--approve", token]);
    assert!(
        !apply(preview["approval"].as_str().unwrap())
            .status
            .success()
    );
    assert_eq!(fs::read_to_string(&first).unwrap(), "old\r\n");
    assert_eq!(success(base, &["list"])["transactions"], json!([]));
    fs::write(&second, "one one").unwrap();
    let preview = success(base, &["preview", "plan.json"]);
    let token = preview["approval"].as_str().unwrap();
    let applied = success(base, &["apply", "plan.json", "--approve", token]);
    let id = applied["id"].as_str().unwrap();
    assert_eq!(applied["state"], "Applied");
    assert_eq!(fs::read_to_string(&first).unwrap(), "新\r\n");
    assert_eq!(fs::read_to_string(&second).unwrap(), "two two");
    assert!(!apply(token).status.success());
    fs::write(&second, "external").unwrap();
    assert!(!txn(base, &["undo", id]).status.success());
    assert_eq!(fs::read_to_string(&first).unwrap(), "新\r\n");
    fs::write(&second, "two two").unwrap();
    for (operation, state, text) in [("undo", "Undone", "old\r\n"), ("redo", "Applied", "新\r\n")]
    {
        let preview = success(base, &[operation, id]);
        let token = preview["approval"].as_str().unwrap();
        let result = success(base, &[operation, id, "--approve", token]);
        assert_eq!(result["state"], state);
        assert_eq!(fs::read_to_string(&first).unwrap(), text);
        #[cfg(unix)]
        assert_eq!(
            first.metadata().unwrap().permissions().mode() & 0o777,
            0o750
        );
    }
    assert_eq!(success(base, &["list"])["transactions"][0]["id"], id);
}

#[test]
fn rejects_ambiguous_edits_aliases_and_unsafe_paths() {
    let temp = tempfile::tempdir().unwrap();
    let base = temp.path();
    let root = base.join("workspace");
    fs::create_dir(&root).unwrap();
    fs::write(base.join("outside"), "old").unwrap();
    fs::write(root.join("ok"), "old").unwrap();
    fs::write(root.join("binary"), b"old\0").unwrap();
    fs::write(root.join("ambiguous"), "old old").unwrap();
    fs::write(root.join(".hidden"), "old").unwrap();
    #[cfg(unix)]
    {
        symlink(base, root.join("redirect")).unwrap();
        symlink("ok", root.join("link")).unwrap();
    }
    fs::hard_link(base.join("outside"), root.join("hard")).unwrap();
    let edit = |path: &str| json!({"path":path,"old_str":"old","new_str":"new"});
    for path in [
        "../outside",
        #[cfg(unix)]
        "redirect/outside",
        "hard",
        #[cfg(unix)]
        "link",
        #[cfg(windows)]
        "OK",
        #[cfg(windows)]
        "ok::$DATA",
        "binary",
        ".hidden",
        "ambiguous",
        "ok",
    ] {
        fs::write(
            root.join("plan.json"),
            json!([edit("ok"), edit(path)]).to_string(),
        )
        .unwrap();
        assert!(
            !txn(base, &["preview", "plan.json"]).status.success(),
            "{path}"
        );
    }
    assert_eq!(fs::read_to_string(root.join("ok")).unwrap(), "old");
    assert_eq!(fs::read_to_string(base.join("outside")).unwrap(), "old");
}
