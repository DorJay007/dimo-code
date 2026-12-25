use super::{Attempt, Detail, Provider, RequestKind, Turn, Usage, report};
use anyhow::{Result, ensure};
use serde_json::json;
use std::{fs, io::Write, path::Path};

fn append(path: &Path, mut row: Vec<u8>) -> Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    #[cfg(unix)]
    let mut file = {
        use rustix::fs::{Mode, OFlags, open};
        use std::os::unix::fs::MetadataExt;
        let file = fs::File::from(open(
            path,
            OFlags::WRONLY
                | OFlags::APPEND
                | OFlags::CREATE
                | OFlags::NOFOLLOW
                | OFlags::NONBLOCK
                | OFlags::CLOEXEC,
            Mode::RUSR | Mode::WUSR,
        )?);
        ensure!(file.metadata()?.nlink() == 1, "非独立用量文件");
        file
    };
    #[cfg(not(unix))]
    let mut file = {
        ensure!(!path.is_symlink(), "无效用量文件");
        fs::OpenOptions::new()
            .append(true)
            .create(true)
            .open(path)?
    };
    let metadata = file.metadata()?;
    ensure!(
        metadata.is_file() && metadata.len() + (row.len() as u64) < 20 * 1024 * 1024,
        "用量文件不可写或已满"
    );
    row.push(b'\n');
    file.write_all(&row)?;
    Ok(())
}

impl Provider {
    pub(super) async fn log_usage(
        &self,
        turn: &Turn<'_>,
        usage: Usage,
        attempt: &Attempt,
        calls: Option<usize>,
        kind: RequestKind,
    ) {
        let (cliff, expired) = if kind == RequestKind::Main && calls.is_some() {
            super::cache::observe(self, turn, usage)
        } else {
            (false, false)
        };
        let Some(path) = self.usage_file.clone() else {
            return;
        };
        let summary = kind == RequestKind::Summary;
        let model = turn.model;
        let model = if model.len() <= 100
            && !model.starts_with("sk-")
            && (self.api_key.is_empty() || !model.contains(&self.api_key))
            && model
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b".-_".contains(&byte))
        {
            model
        } else {
            "custom"
        };
        let row = json!({
            "version":1, "ts":chrono::Utc::now().to_rfc3339(),
            "ep":if summary{"rust-summary"}else{"rust-chat"},
            "type":self.protocol, "model":model,
            "input":usage.input_tokens, "output":usage.output_tokens,
            "cached":usage.cache_reported.then_some(usage.cached_tokens),
            "cacheReported":usage.cache_reported, "cacheWriteTokens":usage.cache_write_tokens,
            "cacheCliff":cliff,"ttlExpired":expired,
            "toolCalls":calls, "ms":attempt.started.elapsed().as_millis() as u64,
            "requestBytes":attempt.bytes, "complete":calls.is_some()
        });
        if !matches!(
            tokio::task::spawn_blocking(move || append(&path, row.to_string().into_bytes())).await,
            Ok(Ok(()))
        ) {
            report(Detail::UsageLogUnavailable);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn log_excludes_credentials_prompts_and_paths_and_separates_unknown_cache() -> Result<()>
    {
        use crate::tools::{Mode, Policy};
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("usage.jsonl");
        let mut provider: Provider = serde_json::from_value(
            json!({"type":"openai_responses","id":"private","apiKey":"private-key","baseUrl":"https://private.invalid"}),
        )?;
        provider.usage_file = Some(path.clone());
        let policy = Policy::capture(Mode::Ask, dir.path(), &[])?;
        let turn = Turn {
            budget: Default::default(),
            policy: &policy,
            model: "private/model",
            messages: &[],
            system: "private prompt",
            context_window: 128000,
            max_turns: 1,
            thinking: "off",
            timeout: std::time::Duration::from_secs(1),
        };
        for cache_reported in [false, true] {
            provider
                .log_usage(
                    &turn,
                    Usage {
                        cache_reported,
                        ..Default::default()
                    },
                    &Attempt::new(1000),
                    Some(0),
                    if cache_reported {
                        RequestKind::Main
                    } else {
                        RequestKind::Summary
                    },
                )
                .await;
        }
        let body = fs::read_to_string(path)?;
        assert!(!body.contains("private"));
        let rows = body
            .lines()
            .map(serde_json::from_str::<serde_json::Value>)
            .collect::<Result<Vec<_>, _>>()?;
        assert!(rows[0]["cached"].is_null());
        assert_eq!(rows[1]["cached"], 0);
        assert_eq!(rows[0]["ep"], "rust-summary");
        assert_eq!(rows[1]["ep"], "rust-chat");
        Ok(())
    }
    #[test]
    fn append_jsonl_without_following_links() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("usage.jsonl");
        append(&path, b"{}".to_vec())?;
        append(&path, b"{}".to_vec())?;
        assert_eq!(fs::read_to_string(&path)?, "{}\n{}\n");
        #[cfg(unix)]
        {
            let alias = dir.path().join("alias");
            std::os::unix::fs::symlink(&path, &alias)?;
            assert!(append(&alias, vec![]).is_err());
        }
        Ok(())
    }
}
