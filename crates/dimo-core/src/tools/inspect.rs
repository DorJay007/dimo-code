use super::{Call, Policy, hash};
use anyhow::{Context, Result, ensure};
use globset::{GlobBuilder, GlobMatcher};
use regex::RegexBuilder;
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    collections::BTreeSet,
    path::{Component, Path},
};

fn schema(name: &str, description: &str, required: &[&str], mut props: Value) -> Value {
    props["case_sensitive"] = json!({"type":"boolean","default":false});
    for key in ["context_lines_before", "context_lines_after"] {
        props[key] = json!({"type":"integer","minimum":0,"maximum":100,"default":5});
    }
    json!({"name":name,"description":description,"parameters":{"type":"object","properties":props,"required":required,"additionalProperties":false}})
}
pub(super) fn view_schema() -> Value {
    schema(
        "view",
        "View an authorized file (inclusive 1-based range, -1 for EOF) or list two levels of authorized paths under a directory. Use . for root.",
        &["path", "type"],
        json!({
            "path":{"type":"string"},"type":{"type":"string","enum":["file","directory"]},
            "view_range":{"type":"array","items":{"type":"integer"},"minItems":2,"maxItems":2},
            "search_query_regex":{"type":"string"}
        }),
    )
}
pub(super) fn grep_schema() -> Value {
    schema(
        "grep-search",
        "Search authorized snapshots by line using Rust regex. Directory defaults to workspace root; exclude glob wins. Hidden paths skipped unless disable_ignore_files.",
        &["query"],
        json!({
            "query":{"type":"string"},"directory_absolute_path":{"type":"string"},
            "files_include_glob_pattern":{"type":"string"},"files_exclude_glob_pattern":{"type":"string"},
            "disable_ignore_files":{"type":"boolean"}
        }),
    )
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct View {
    path: String,
    r#type: String,
    view_range: Option<(usize, i64)>,
    search_query_regex: Option<String>,
    case_sensitive: Option<bool>,
    context_lines_before: Option<usize>,
    context_lines_after: Option<usize>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Grep {
    query: String,
    directory_absolute_path: Option<String>,
    files_include_glob_pattern: Option<String>,
    files_exclude_glob_pattern: Option<String>,
    disable_ignore_files: Option<bool>,
    case_sensitive: Option<bool>,
    context_lines_before: Option<usize>,
    context_lines_after: Option<usize>,
}
fn glob(pattern: String) -> Result<GlobMatcher> {
    ensure!(pattern.len() <= 512 && !pattern.contains('|'), "Glob 无效");
    let pattern = if pattern.contains('/') {
        pattern
    } else {
        format!("**/{pattern}")
    };
    Ok(GlobBuilder::new(&pattern)
        .literal_separator(true)
        .build()
        .map_err(|_| anyhow::anyhow!("Glob 无效"))?
        .compile_matcher())
}

pub(super) type Inspection = Box<dyn FnOnce() -> Result<String> + Send>;

impl Policy {
    fn directory<'a>(&self, dir: &'a str) -> Result<&'a Path> {
        let mut p = Path::new(dir);
        if p.is_absolute() {
            p = p.strip_prefix(&self.root).context("目录未授权")?;
        }
        ensure!(
            !p.components().any(|c| c == Component::ParentDir),
            "目录未授权"
        );
        Ok(p.strip_prefix(".").unwrap_or(p))
    }
    pub(super) fn prepare_inspection(&self, call: &Call) -> Result<Inspection> {
        let mut files = Vec::new();
        let (range, query, case, before, after) = if call.name == "view" {
            let v: View = serde_json::from_value(call.arguments.clone())
                .map_err(|_| anyhow::anyhow!("view 参数错误"))?;
            if v.r#type == "directory" {
                ensure!(
                    v.view_range.is_none()
                        && v.search_query_regex.is_none()
                        && v.context_lines_before.is_none()
                        && v.context_lines_after.is_none()
                        && v.case_sensitive.is_none(),
                    "目录不支持范围或正则"
                );
                let dir = self.directory(&v.path)?;
                let mut entries = BTreeSet::new();
                for path in self.files.keys() {
                    if let Ok(rel) = Path::new(path).strip_prefix(dir) {
                        let mut part = std::path::PathBuf::new();
                        for c in rel.components().take(2) {
                            part.push(c);
                            entries.insert(format!(
                                "{}{}",
                                super::workspace_key(&part.to_string_lossy()),
                                if part == rel { "" } else { "/" }
                            ));
                        }
                    }
                }
                ensure!(!entries.is_empty(), "目录未授权");
                return Ok(Box::new(move || {
                    let mut out = String::new();
                    for entry in entries {
                        if !append(&mut out, &entry) {
                            break;
                        }
                    }
                    Ok(out)
                }));
            }
            ensure!(v.r#type == "file", "无效的 view 类型");
            ensure!(self.files.contains_key(&v.path), "文件未授权");
            files.push(v.path);
            (
                v.view_range,
                v.search_query_regex,
                v.case_sensitive,
                v.context_lines_before,
                v.context_lines_after,
            )
        } else {
            let g: Grep = serde_json::from_value(call.arguments.clone())
                .map_err(|_| anyhow::anyhow!("grep-search 参数错误"))?;
            let dir = self.directory(g.directory_absolute_path.as_deref().unwrap_or("."))?;
            let include = g.files_include_glob_pattern.map(glob).transpose()?;
            let exclude = g.files_exclude_glob_pattern.map(glob).transpose()?;
            for path in self.files.keys() {
                let Ok(rel) = Path::new(path).strip_prefix(dir) else {
                    continue;
                };
                if rel.as_os_str().is_empty()
                    || (!g.disable_ignore_files.unwrap_or(false)
                        && path.split('/').any(|s| s.starts_with('.')))
                    || include.as_ref().is_some_and(|m| !m.is_match(rel))
                    || exclude.as_ref().is_some_and(|m| m.is_match(rel))
                {
                    continue;
                }
                files.push(path.clone());
            }
            (
                None,
                Some(g.query),
                g.case_sensitive,
                g.context_lines_before,
                g.context_lines_after,
            )
        };
        let (start, end) = range.unwrap_or((1, -1));
        ensure!(
            start > 0 && (end == -1 || usize::try_from(end).is_ok_and(|n| n >= start)),
            "行范围无效"
        );
        let end = usize::try_from(end).unwrap_or(usize::MAX);
        let (before, after) = (before.unwrap_or(5), after.unwrap_or(5));
        ensure!(before <= 100 && after <= 100, "上下文超限");
        let re = query
            .map(|q| {
                ensure!(!q.is_empty() && q.len() <= 1024, "正则长度无效");
                RegexBuilder::new(&q)
                    .case_insensitive(!case.unwrap_or(false))
                    .size_limit(1 << 20)
                    .build()
                    .map_err(|_| anyhow::anyhow!("正则无效或过于复杂"))
            })
            .transpose()?;
        let snapshots = self.files.clone();
        Ok(Box::new(move || {
            let mut out = String::new();
            let mut hits = 0;
            for path in files {
                let text = &snapshots[&path];
                let lines: Vec<_> = text.lines().take(end).skip(start - 1).collect();
                let mut next = 0;
                for (i, line) in lines.iter().enumerate() {
                    if re.as_ref().is_some_and(|r| !r.is_match(line)) {
                        continue;
                    }
                    if re.is_some() {
                        hits += 1;
                        if hits > 300 {
                            out.push_str("<response clipped>");
                            return Ok(out);
                        }
                    }
                    let (lo, hi) = if re.is_some() {
                        (i.saturating_sub(before), (i + after + 1).min(lines.len()))
                    } else {
                        (i, i + 1)
                    };
                    if next > 0 && lo > next && !append(&mut out, "...") {
                        return Ok(out);
                    }
                    for (j, &s) in lines.iter().enumerate().take(hi).skip(lo.max(next)) {
                        let marker = if re.as_ref().is_some_and(|r| r.is_match(s)) {
                            "> "
                        } else {
                            ""
                        };
                        if !append(
                            &mut out,
                            &format!("{marker}{path}:{}#{}| {s}", start + j, hash(s)),
                        ) {
                            return Ok(out);
                        }
                    }
                    next = hi;
                }
            }
            if out.is_empty() && re.is_some() {
                out.push_str("No matches in authorized snapshots.")
            }
            Ok(out)
        }))
    }
}

pub(super) fn append(out: &mut String, line: &str) -> bool {
    if out.len() + line.len() + 1 > 23980 {
        out.push_str("<response clipped>");
        return false;
    }
    out.push_str(line);
    out.push('\n');
    true
}
