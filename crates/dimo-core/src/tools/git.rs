use crate::tools::{Call, shell};
use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};
use std::{
    fs,
    io::Read,
    path::{Component, Path},
    process::{Command, Stdio},
    time::{Duration, Instant},
};

const GIT_TIMEOUT: Duration = Duration::from_secs(15);
const DEFAULT_DIFF_MAX_BYTES: usize = 16_384;
const MAX_DIFF_BYTES: usize = 65_536;

pub fn is_git_read_tool(name: &str) -> bool {
    matches!(
        name,
        "git_status" | "git_diff" | "git_log" | "git_blame_range" | "git_pr_summary"
    )
}

pub fn is_git_write_tool(name: &str) -> bool {
    name == "git_commit"
}

pub fn is_git_tool(name: &str) -> bool {
    is_git_read_tool(name) || is_git_write_tool(name)
}

pub fn read_schemas() -> Vec<Value> {
    vec![
        json!({
            "name": "git_status",
            "description": "Structured read-only git repository status (branch, ahead/behind, staged, unstaged, untracked).",
            "parameters": {
                "type": "object",
                "properties": {},
                "additionalProperties": false
            }
        }),
        json!({
            "name": "git_diff",
            "description": "Read-only RTK-compressed git diff with diff stat.",
            "parameters": {
                "type": "object",
                "properties": {
                    "staged": {"type": "boolean", "description": "If true, inspect staged index changes (--cached)."},
                    "paths": {"type": "array", "items": {"type": "string"}, "maxItems": 32},
                    "max_bytes": {"type": "integer", "minimum": 512, "maximum": 65536}
                },
                "additionalProperties": false
            }
        }),
        json!({
            "name": "git_log",
            "description": "Read-only compact git commit history with optional count and path filter.",
            "parameters": {
                "type": "object",
                "properties": {
                    "limit": {"type": "integer", "minimum": 1, "maximum": 50},
                    "path": {"type": "string"}
                },
                "additionalProperties": false
            }
        }),
        json!({
            "name": "git_blame_range",
            "description": "Read-only git blame for a bounded line range (max 200 lines) of a workspace file.",
            "parameters": {
                "type": "object",
                "properties": {
                    "path": {"type": "string"},
                    "start_line": {"type": "integer", "minimum": 1},
                    "end_line": {"type": "integer", "minimum": 1}
                },
                "required": ["path", "start_line", "end_line"],
                "additionalProperties": false
            }
        }),
        json!({
            "name": "git_pr_summary",
            "description": "Read-only structured change summary comparing current HEAD against a base ref.",
            "parameters": {
                "type": "object",
                "properties": {
                    "base": {"type": "string", "description": "Optional base ref (defaults to origin/main, main, master, or HEAD~1)."}
                },
                "additionalProperties": false
            }
        }),
    ]
}

pub fn write_schema() -> Value {
    json!({
        "name": "git_commit",
        "description": "Controlled git commit for an explicit list of workspace-relative paths (never git add -A; blocks sensitive files and secrets).",
        "parameters": {
            "type": "object",
            "properties": {
                "paths": {
                    "type": "array",
                    "minItems": 1,
                    "maxItems": 64,
                    "items": {"type": "string"}
                },
                "message": {"type": "string", "minLength": 1, "maxLength": 2000}
            },
            "required": ["paths", "message"],
            "additionalProperties": false
        }
    })
}

fn validate_rel_path(raw: &str) -> Result<String> {
    let trimmed = raw.trim();
    ensure!(
        !trimmed.is_empty()
            && !trimmed.starts_with('-')
            && !trimmed.starts_with('/')
            && trimmed != "."
            && !trimmed.contains('\0')
            && !trimmed.contains('*'),
        "无效的 Git 相对路径：{raw}"
    );
    let p = Path::new(trimmed);
    let mut parts = Vec::new();
    for comp in p.components() {
        match comp {
            Component::Normal(seg) => {
                let s = seg.to_str().context("路径非 UTF-8")?;
                parts.push(s);
            }
            _ => bail!("仅允许工作区内明确相对路径：{raw}"),
        }
    }
    ensure!(!parts.is_empty(), "无效的 Git 相对路径：{raw}");
    Ok(parts.join("/"))
}

fn validate_ref(raw: &str) -> Result<&str> {
    let trimmed = raw.trim();
    ensure!(
        !trimmed.is_empty()
            && trimmed.len() <= 128
            && !trimmed.starts_with('-')
            && !trimmed.contains("..")
            && trimmed
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '/' | '.' | '_' | '-' | '~' | '^')),
        "无效的 Git 引用名：{raw}"
    );
    Ok(trimmed)
}

pub fn is_sensitive_path(path: &str) -> bool {
    let lower = path.to_ascii_lowercase();
    let file_name = Path::new(&lower)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or(&lower);
    if file_name == ".env"
        || file_name.starts_with(".env.")
        || file_name.ends_with(".env")
        || matches!(
            file_name,
            "id_rsa"
                | "id_ed25519"
                | "id_ecdsa"
                | "id_dsa"
                | ".npmrc"
                | ".netrc"
                | ".pypirc"
                | "credentials.json"
                | "secrets.json"
                | "secrets.yaml"
                | "secrets.yml"
                | "service-account.json"
        )
    {
        return true;
    }
    for ext in [".pem", ".key", ".p12", ".pfx", ".jks", ".keystore", ".kdbx"] {
        if file_name.ends_with(ext) {
            return true;
        }
    }
    lower.contains("private_key") || lower.contains("client_secret")
}

fn run_git(root: &Path, args: &[&str]) -> Result<(i32, String, String)> {
    let mut cmd = Command::new("git");
    crate::process_group::configure_process_group(&mut cmd);
    let mut child = cmd
        .args(args)
        .current_dir(root)
        .env("GIT_TERMINAL_PROMPT", "0")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .context("无法启动 git 命令")?;
    let pgid = child.id();

    let stdout_pipe = child.stdout.take();
    let stderr_pipe = child.stderr.take();
    let out_thread = std::thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(mut pipe) = stdout_pipe {
            let _ = pipe.read_to_end(&mut buf);
        }
        buf
    });
    let err_thread = std::thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(mut pipe) = stderr_pipe {
            let _ = pipe.read_to_end(&mut buf);
        }
        buf
    });

    let deadline = Instant::now() + GIT_TIMEOUT;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                crate::process_group::reap_lingering_process_group(
                    pgid,
                    Duration::from_millis(50),
                );
                break status;
            }
            Ok(None) if Instant::now() >= deadline => {
                let _ = crate::process_group::terminate_child_process_group(
                    &mut child,
                    crate::process_group::DEFAULT_GRACE_PERIOD,
                );
                bail!("git 命令执行超时");
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(10)),
            Err(err) => {
                let _ = crate::process_group::terminate_child_process_group(
                    &mut child,
                    crate::process_group::DEFAULT_GRACE_PERIOD,
                );
                return Err(err.into());
            }
        }
    };
    let stdout = String::from_utf8_lossy(&out_thread.join().unwrap_or_default()).into_owned();
    let stderr = String::from_utf8_lossy(&err_thread.join().unwrap_or_default()).into_owned();
    Ok((status.code().unwrap_or(-1), stdout, stderr))
}

pub fn validate(call: &Call) -> Result<()> {
    let args = call.arguments.as_object().context("git 工具参数必须为对象")?;
    match call.name.as_str() {
        "git_status" => ensure!(args.is_empty(), "git_status 不接受参数"),
        "git_diff" => {
            ensure!(
                args.keys()
                    .all(|k| matches!(k.as_str(), "staged" | "paths" | "max_bytes")),
                "git_diff 参数无效"
            );
            if let Some(paths) = args.get("paths") {
                let arr = paths.as_array().context("paths 必须为数组")?;
                ensure!(arr.len() <= 32, "paths 数量过多");
                for p in arr {
                    validate_rel_path(p.as_str().context("path 必须为字符串")?)?;
                }
            }
            if let Some(max_bytes) = args.get("max_bytes") {
                ensure!(
                    matches!(max_bytes.as_u64(), Some(512..=65536)),
                    "max_bytes 需在 512..=65536"
                );
            }
        }
        "git_log" => {
            ensure!(
                args.keys().all(|k| matches!(k.as_str(), "limit" | "path")),
                "git_log 参数无效"
            );
            if let Some(limit) = args.get("limit") {
                ensure!(matches!(limit.as_u64(), Some(1..=50)), "limit 需在 1..=50");
            }
            if let Some(path) = args.get("path") {
                validate_rel_path(path.as_str().context("path 必须为字符串")?)?;
            }
        }
        "git_blame_range" => {
            let path = args
                .get("path")
                .and_then(Value::as_str)
                .context("缺少 path")?;
            validate_rel_path(path)?;
            let start = args
                .get("start_line")
                .and_then(Value::as_u64)
                .context("缺少 start_line")?;
            let end = args
                .get("end_line")
                .and_then(Value::as_u64)
                .context("缺少 end_line")?;
            ensure!(
                start >= 1 && end >= start && (end - start) < 200,
                "blame 行区间无效（最多 200 行）"
            );
        }
        "git_pr_summary" => {
            ensure!(
                args.keys().all(|k| k == "base"),
                "git_pr_summary 参数无效"
            );
            if let Some(base) = args.get("base") {
                validate_ref(base.as_str().context("base 必须为字符串")?)?;
            }
        }
        "git_commit" => {
            ensure!(
                args.keys().all(|k| matches!(k.as_str(), "paths" | "message")),
                "git_commit 参数无效"
            );
            let paths = args
                .get("paths")
                .and_then(Value::as_array)
                .context("git_commit 必须显式提供 paths 数组")?;
            ensure!(
                !paths.is_empty() && paths.len() <= 64,
                "git_commit paths 数量需在 1..=64"
            );
            for p in paths {
                validate_rel_path(p.as_str().context("path 必须为字符串")?)?;
            }
            let message = args
                .get("message")
                .and_then(Value::as_str)
                .map(str::trim)
                .unwrap_or_default();
            ensure!(
                !message.is_empty() && message.len() <= 2000 && !message.contains('\0'),
                "git_commit message 无效"
            );
        }
        _ => bail!("未知的 git 工具：{}", call.name),
    }
    Ok(())
}

pub fn execute(root: &Path, call: &Call, allow_write: bool) -> Result<String> {
    validate(call)?;
    if is_git_write_tool(&call.name) {
        ensure!(
            allow_write,
            "安全门控拒绝：当前只读模式或子代理禁止调用 `{}`",
            call.name
        );
    }
    match call.name.as_str() {
        "git_status" => exec_status(root),
        "git_diff" => exec_diff(root, &call.arguments),
        "git_log" => exec_log(root, &call.arguments),
        "git_blame_range" => exec_blame_range(root, &call.arguments),
        "git_pr_summary" => exec_pr_summary(root, &call.arguments),
        "git_commit" => exec_commit(root, &call.arguments),
        _ => bail!("未知的 git 工具：{}", call.name),
    }
}

fn exec_status(root: &Path) -> Result<String> {
    let (code, stdout, stderr) = run_git(root, &["status", "--porcelain=v2", "--branch"])?;
    if code != 0 {
        return Ok(json!({"error": stderr.trim()}).to_string());
    }
    let mut branch = String::new();
    let mut upstream: Option<String> = None;
    let mut ahead = 0u64;
    let mut behind = 0u64;
    let mut staged = Vec::new();
    let mut unstaged = Vec::new();
    let mut untracked = Vec::new();
    let mut conflicted = Vec::new();

    for line in stdout.lines() {
        if let Some(rest) = line.strip_prefix("# branch.head ") {
            branch = rest.trim().to_owned();
        } else if let Some(rest) = line.strip_prefix("# branch.upstream ") {
            upstream = Some(rest.trim().to_owned());
        } else if let Some(rest) = line.strip_prefix("# branch.ab ") {
            for part in rest.split_whitespace() {
                if let Some(a) = part.strip_prefix('+') {
                    ahead = a.parse().unwrap_or(0);
                } else if let Some(b) = part.strip_prefix('-') {
                    behind = b.parse().unwrap_or(0);
                }
            }
        } else if let Some(path) = line.strip_prefix("? ") {
            untracked.push(path.to_owned());
        } else if line.starts_with("1 ") || line.starts_with("2 ") {
            let parts: Vec<&str> = line.splitn(9, ' ').collect();
            if parts.len() >= 9 {
                let xy = parts[1].as_bytes();
                let path = if line.starts_with("2 ") {
                    parts[8].split('\t').next().unwrap_or(parts[8]).to_owned()
                } else {
                    parts[8].to_owned()
                };
                if xy.first().is_some_and(|b| *b != b'.') {
                    staged.push(format!("{} {}", xy[0] as char, path));
                }
                if xy.get(1).is_some_and(|b| *b != b'.') {
                    unstaged.push(format!("{} {}", xy[1] as char, path));
                }
            }
        } else if line.starts_with("u ") {
            let parts: Vec<&str> = line.splitn(11, ' ').collect();
            if let Some(path) = parts.last() {
                conflicted.push((*path).to_owned());
            }
        }
    }
    staged.sort();
    unstaged.sort();
    untracked.sort();
    conflicted.sort();

    Ok(json!({
        "branch": branch,
        "upstream": upstream,
        "ahead": ahead,
        "behind": behind,
        "clean": staged.is_empty() && unstaged.is_empty() && untracked.is_empty() && conflicted.is_empty(),
        "staged": staged,
        "unstaged": unstaged,
        "untracked": untracked,
        "conflicted": conflicted
    })
    .to_string())
}

fn exec_diff(root: &Path, args: &Value) -> Result<String> {
    let staged = args["staged"].as_bool().unwrap_or(false);
    let max_bytes = args["max_bytes"]
        .as_u64()
        .map(|n| (n as usize).clamp(512, MAX_DIFF_BYTES))
        .unwrap_or(DEFAULT_DIFF_MAX_BYTES);
    let paths: Vec<String> = args["paths"]
        .as_array()
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .filter_map(|p| validate_rel_path(p).ok())
                .collect()
        })
        .unwrap_or_default();

    let mut stat_args: Vec<&str> = vec!["diff", "--stat"];
    let mut diff_args: Vec<&str> = vec!["diff", "--no-color", "--unified=3"];
    if staged {
        stat_args.push("--cached");
        diff_args.push("--cached");
    }
    if !paths.is_empty() {
        stat_args.push("--");
        diff_args.push("--");
        for p in &paths {
            stat_args.push(p.as_str());
            diff_args.push(p.as_str());
        }
    }
    let (stat_code, stat_out, stat_err) = run_git(root, &stat_args)?;
    if stat_code != 0 {
        return Ok(json!({"error": stat_err.trim()}).to_string());
    }
    let (diff_code, diff_raw, diff_err) = run_git(root, &diff_args)?;
    if diff_code != 0 {
        return Ok(json!({"error": diff_err.trim()}).to_string());
    }
    let raw_bytes = diff_raw.len();
    let mut compressed = shell::compress("git diff", &diff_raw);
    let compressed_bytes = compressed.len();
    let mut truncated = false;
    if compressed.len() > max_bytes {
        let cut = compressed.floor_char_boundary(max_bytes - 16);
        compressed.truncate(cut);
        compressed.push_str("\n[truncated]");
        truncated = true;
    }
    Ok(json!({
        "staged": staged,
        "stat": stat_out.trim(),
        "diff": compressed,
        "truncated": truncated,
        "rawBytes": raw_bytes,
        "compressedBytes": compressed_bytes
    })
    .to_string())
}

fn exec_log(root: &Path, args: &Value) -> Result<String> {
    let limit = args["limit"].as_u64().unwrap_or(15).clamp(1, 50);
    let limit_arg = format!("-n{limit}");
    let path = args["path"]
        .as_str()
        .map(validate_rel_path)
        .transpose()?;
    let mut git_args = vec![
        "log",
        limit_arg.as_str(),
        "--date=short",
        "--format=%H%x1f%h%x1f%an%x1f%ad%x1f%s",
    ];
    if let Some(ref p) = path {
        git_args.push("--");
        git_args.push(p.as_str());
    }
    let (code, stdout, stderr) = run_git(root, &git_args)?;
    if code != 0 {
        return Ok(json!({"error": stderr.trim()}).to_string());
    }
    let commits: Vec<Value> = stdout
        .lines()
        .filter(|l| !l.trim().is_empty())
        .filter_map(|line| {
            let mut parts = line.split('\x1f');
            Some(json!({
                "hash": parts.next()?,
                "shortHash": parts.next()?,
                "author": parts.next()?,
                "date": parts.next()?,
                "subject": parts.next().unwrap_or_default()
            }))
        })
        .collect();
    Ok(json!({ "count": commits.len(), "commits": commits }).to_string())
}

fn exec_blame_range(root: &Path, args: &Value) -> Result<String> {
    let path = validate_rel_path(args["path"].as_str().context("缺少 path")?)?;
    let start = args["start_line"].as_u64().context("缺少 start_line")?;
    let end = args["end_line"].as_u64().context("缺少 end_line")?;
    let range = format!("{start},{end}");
    let (code, stdout, stderr) = run_git(
        root,
        &["blame", "--porcelain", "-L", &range, "--", &path],
    )?;
    if code != 0 {
        return Ok(json!({"error": stderr.trim()}).to_string());
    }
    let mut commit_meta: std::collections::BTreeMap<String, (String, String)> =
        std::collections::BTreeMap::new();
    let mut entries = Vec::new();
    let mut current_commit = String::new();
    let mut current_line = start;
    let mut current_author = String::new();
    let mut current_summary = String::new();

    for line in stdout.lines() {
        if let Some(code_line) = line.strip_prefix('\t') {
            if !current_author.is_empty() || !current_summary.is_empty() {
                commit_meta.insert(
                    current_commit.clone(),
                    (current_author.clone(), current_summary.clone()),
                );
            }
            let (author, summary) = commit_meta
                .get(&current_commit)
                .cloned()
                .unwrap_or_default();
            let short = &current_commit[..current_commit.len().min(8)];
            entries.push(json!({
                "line": current_line,
                "commit": short,
                "author": author,
                "summary": summary,
                "code": code_line
            }));
            current_author.clear();
            current_summary.clear();
        } else if let Some(rest) = line.strip_prefix("author ") {
            current_author = rest.to_owned();
        } else if let Some(rest) = line.strip_prefix("summary ") {
            current_summary = rest.to_owned();
        } else {
            let parts: Vec<&str> = line.split_whitespace().collect();
            if parts.len() >= 3
                && parts[0].len() == 40
                && parts[0].bytes().all(|b| b.is_ascii_hexdigit())
            {
                current_commit = parts[0].to_owned();
                current_line = parts[2].parse().unwrap_or(current_line);
            }
        }
    }
    Ok(json!({
        "path": path,
        "startLine": start,
        "endLine": end,
        "lines": entries
    })
    .to_string())
}

fn resolve_base_ref(root: &Path, explicit: Option<&str>) -> Result<String> {
    if let Some(base) = explicit {
        let valid = validate_ref(base)?;
        let (code, _, _) = run_git(root, &["rev-parse", "--verify", valid])?;
        ensure!(code == 0, "找不到指定的 base ref：{valid}");
        return Ok(valid.to_owned());
    }
    for candidate in ["origin/main", "main", "origin/master", "master", "HEAD~1"] {
        if let Ok((0, _, _)) = run_git(root, &["rev-parse", "--verify", candidate]) {
            return Ok(candidate.to_owned());
        }
    }
    bail!("无法自动定位对比基准（请显式传入 base 参数）")
}

fn exec_pr_summary(root: &Path, args: &Value) -> Result<String> {
    let base = resolve_base_ref(root, args["base"].as_str())?;
    let (_, branch_raw, _) = run_git(root, &["rev-parse", "--abbrev-ref", "HEAD"])?;
    let branch = branch_raw.trim().to_owned();
    let range_log = format!("{base}..HEAD");
    let range_diff = format!("{base}...HEAD");
    let (_, log_out, _) = run_git(root, &["log", &range_log, "--format=%h %s"])?;
    let commits: Vec<String> = log_out
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .map(ToOwned::to_owned)
        .collect();
    let (_, stat_out, _) = run_git(root, &["diff", "--stat", &range_diff])?;
    let (_, diff_raw, _) = run_git(root, &["diff", "--no-color", "--unified=1", &range_diff])?;
    let mut highlights = shell::compress("git diff", &diff_raw);
    if highlights.len() > 8192 {
        let cut = highlights.floor_char_boundary(8176);
        highlights.truncate(cut);
        highlights.push_str("\n[truncated]");
    }
    Ok(json!({
        "branch": branch,
        "base": base,
        "commitCount": commits.len(),
        "commits": commits,
        "diffStat": stat_out.trim(),
        "diffHighlights": highlights
    })
    .to_string())
}

fn exec_commit(root: &Path, args: &Value) -> Result<String> {
    let message = args["message"]
        .as_str()
        .map(str::trim)
        .context("缺少提交信息")?;
    let raw_paths = args["paths"].as_array().context("缺少 paths")?;
    let mut paths = Vec::with_capacity(raw_paths.len());
    for p in raw_paths {
        let rel = validate_rel_path(p.as_str().context("path 必须为字符串")?)?;
        ensure!(
            !is_sensitive_path(&rel),
            "敏感文件提交拦截：拒绝暂存或提交敏感文件 `{rel}`"
        );
        let full = root.join(&rel);
        if full.is_file()
            && let Ok(meta) = fs::metadata(&full)
            && meta.len() <= 1024 * 1024
            && let Ok(content) = fs::read_to_string(&full)
            && crate::memory_store::contains_secret(&content)
        {
            bail!("敏感内容提交拦截：文件 `{rel}` 包含疑似敏感凭据");
        }
        paths.push(rel);
    }

    let mut add_args: Vec<&str> = vec!["add", "--"];
    for p in &paths {
        add_args.push(p.as_str());
    }
    let (add_code, _, add_err) = run_git(root, &add_args)?;
    ensure!(add_code == 0, "git add 失败：{}", add_err.trim());

    let mut commit_args: Vec<&str> = vec!["commit", "-m", message, "--only", "--"];
    for p in &paths {
        commit_args.push(p.as_str());
    }
    let (commit_code, commit_out, commit_err) = run_git(root, &commit_args)?;
    ensure!(
        commit_code == 0,
        "git commit 失败：{}",
        if commit_err.trim().is_empty() {
            commit_out.trim()
        } else {
            commit_err.trim()
        }
    );

    let (_, hash_out, _) = run_git(root, &["rev-parse", "HEAD"])?;
    let hash = hash_out.trim().to_owned();
    let short = hash[..hash.len().min(8)].to_owned();
    Ok(json!({
        "committed": true,
        "commitHash": hash,
        "shortHash": short,
        "paths": paths,
        "summary": commit_out.lines().next().unwrap_or_default().trim()
    })
    .to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn git(root: &Path, args: &[&str]) -> Result<()> {
        let (code, _, err) = run_git(root, args)?;
        ensure!(code == 0, "git {:?} failed: {err}", args);
        Ok(())
    }

    #[test]
    fn git_tools_structured_read_and_guarded_commit() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let root = dir.path();
        git(root, &["init", "-b", "main"])?;
        git(root, &["config", "user.name", "Dimo Test"])?;
        git(root, &["config", "user.email", "test@dimo.local"])?;

        fs::write(root.join("lib.rs"), "pub fn add(a: i32, b: i32) -> i32 {\n    a + b\n}\n")?;
        git(root, &["add", "lib.rs"])?;
        git(root, &["commit", "-m", "initial commit"])?;

        // Modify file + add untracked sensitive file
        fs::write(
            root.join("lib.rs"),
            "pub fn add(a: i32, b: i32) -> i32 {\n    a + b + 1\n}\n",
        )?;
        fs::write(root.join(".env"), "SECRET_TOKEN=topsecret\n")?;

        // git_status
        let status: Value = serde_json::from_str(&execute(
            root,
            &Call {
                id: "s".into(),
                name: "git_status".into(),
                arguments: json!({}),
            },
            false,
        )?)?;
        assert_eq!(status["branch"], "main");
        assert!(status["unstaged"].as_array().unwrap().iter().any(|v| v.as_str().unwrap().contains("lib.rs")));
        assert!(status["untracked"].as_array().unwrap().iter().any(|v| v == ".env"));

        // git_diff
        let diff: Value = serde_json::from_str(&execute(
            root,
            &Call {
                id: "d".into(),
                name: "git_diff".into(),
                arguments: json!({"paths": ["lib.rs"]}),
            },
            false,
        )?)?;
        assert!(diff["stat"].as_str().unwrap().contains("lib.rs"));
        assert!(diff["diff"].as_str().unwrap().contains("a + b + 1"));

        // git_log
        let log: Value = serde_json::from_str(&execute(
            root,
            &Call {
                id: "l".into(),
                name: "git_log".into(),
                arguments: json!({"limit": 5}),
            },
            false,
        )?)?;
        assert_eq!(log["count"], 1);
        assert_eq!(log["commits"][0]["subject"], "initial commit");

        // git_blame_range
        let blame: Value = serde_json::from_str(&execute(
            root,
            &Call {
                id: "b".into(),
                name: "git_blame_range".into(),
                arguments: json!({"path": "lib.rs", "start_line": 1, "end_line": 3}),
            },
            false,
        )?)?;
        assert_eq!(blame["lines"].as_array().unwrap().len(), 3);

        // git_commit denied in read-only mode (e.g. Ask / Subagent)
        let denied = execute(
            root,
            &Call {
                id: "c0".into(),
                name: "git_commit".into(),
                arguments: json!({"paths": ["lib.rs"], "message": "update add"}),
            },
            false,
        );
        assert!(denied.is_err());

        // git_commit blocks sensitive .env even in write mode
        let env_blocked = execute(
            root,
            &Call {
                id: "c1".into(),
                name: "git_commit".into(),
                arguments: json!({"paths": [".env"], "message": "oops"}),
            },
            true,
        );
        assert!(env_blocked.is_err());
        assert!(env_blocked.unwrap_err().to_string().contains("敏感文件"));

        // git_commit succeeds on explicit legitimate file
        let committed: Value = serde_json::from_str(&execute(
            root,
            &Call {
                id: "c2".into(),
                name: "git_commit".into(),
                arguments: json!({"paths": ["lib.rs"], "message": "fix: bump add"}),
            },
            true,
        )?)?;
        assert_eq!(committed["committed"], true);
        assert!(!committed["commitHash"].as_str().unwrap().is_empty());

        // git_pr_summary comparing against HEAD~1
        let pr: Value = serde_json::from_str(&execute(
            root,
            &Call {
                id: "p".into(),
                name: "git_pr_summary".into(),
                arguments: json!({"base": "HEAD~1"}),
            },
            false,
        )?)?;
        assert_eq!(pr["commitCount"], 1);
        assert!(pr["commits"][0].as_str().unwrap().contains("fix: bump add"));
        Ok(())
    }
}
