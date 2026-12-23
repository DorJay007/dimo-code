use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use sha1::{Digest, Sha1};
use std::{
    fs,
    io::{BufRead, BufReader, Write},
    path::{Path, PathBuf},
};
use uuid::Uuid;

pub struct Store {
    dir: PathBuf,
    cwd: PathBuf,
}
#[derive(Default)]
pub struct History {
    pub id: String,
    pub messages: Vec<Value>,
}

impl Store {
    pub fn new(home: &Path, cwd: PathBuf) -> Result<Self> {
        let hash = format!(
            "{:x}",
            Sha1::digest(cwd.to_str().context("工作目录需要 UTF-8")?)
        );
        Ok(Self {
            dir: home.join("sessions").join(&hash[..14]),
            cwd,
        })
    }
    pub fn list(&self) -> Result<Vec<String>> {
        if !self.dir.try_exists()? {
            return Ok(vec![]);
        }
        let mut items = vec![];
        for entry in fs::read_dir(&self.dir)? {
            let entry = entry?;
            if entry.file_type()?.is_file()
                && let Some(name) = entry
                    .file_name()
                    .to_str()
                    .and_then(|s| s.strip_suffix(".jsonl"))
            {
                items.push((entry.metadata()?.modified()?, name.to_owned()));
            }
        }
        items.sort_unstable_by(|a, b| b.cmp(a));
        Ok(items.into_iter().map(|(_, id)| id).collect())
    }
    pub fn load(&self, prefix: &str) -> Result<History> {
        ensure!(!prefix.is_empty(), "需要会话 ID");
        let mut matches = self.list()?.into_iter().filter(|s| s.starts_with(prefix));
        let id = matches.next().context("会话不存在")?;
        ensure!(id == prefix || matches.next().is_none(), "会话前缀不唯一");
        let file = fs::File::open(self.dir.join(format!("{id}.jsonl")))?;
        let mut messages = vec![];
        let mut meta = false;
        for line in BufReader::new(file).lines() {
            let line = line?;
            if line.trim().is_empty() {
                continue;
            }
            let mut e: Value =
                serde_json::from_str(&line).map_err(|_| anyhow::anyhow!("会话 JSONL 损坏"))?;
            match e["type"].as_str() {
                Some("meta") => {
                    ensure!(
                        !meta
                            && e["data"]["sessionId"] == id
                            && e["data"]["cwd"] == json!(self.cwd),
                        "会话与工作区不匹配"
                    );
                    meta = true;
                }
                Some("message") => messages.push(e["data"].take()),
                Some("compaction") => {
                    let Value::Array(ms) = e["data"]["messages"].take() else {
                        anyhow::bail!("压缩记录损坏")
                    };
                    messages = ms;
                }
                _ => {}
            }
        }
        ensure!(meta, "缺少会话元数据");
        Ok(History { id, messages })
    }
    /// Publish a new branch only after the entire turn succeeded. Never append to the source.
    pub fn save(&self, id: &str, history: &History) -> Result<()> {
        ensure!(Uuid::parse_str(id).is_ok(), "无效的新会话 ID");
        fs::create_dir_all(&self.dir)?;
        let mut tmp = tempfile::NamedTempFile::new_in(&self.dir)?;
        let mut parent = None;
        let mut append = |kind: &str, data: &Value| -> Result<()> {
            let entry = Uuid::new_v4().to_string();
            writeln!(
                tmp,
                "{}",
                json!({"id":entry,"parentId":parent,"type":kind,"ts":chrono::Utc::now().to_rfc3339(),"data":data})
            )?;
            parent = Some(entry);
            Ok(())
        };
        append(
            "meta",
            &json!({"sessionId":id,"cwd":self.cwd,"parentSessionId":(!history.id.is_empty()).then_some(&history.id)}),
        )?;
        for m in &history.messages {
            append("message", m)?;
        }
        tmp.as_file().sync_all()?;
        tmp.persist_noclobber(self.dir.join(format!("{id}.jsonl")))?;
        Ok(())
    }
}
pub fn new_id() -> String {
    Uuid::new_v4().to_string()
}
