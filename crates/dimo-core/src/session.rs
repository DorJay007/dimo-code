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
    pub cache_session_id: String,
    pub workflow: Option<Value>,
    pub messages: Vec<Value>,
}

impl History {
    pub fn effective_cache_session_id(&self, fallback_id: &str) -> String {
        if !self.cache_session_id.is_empty() {
            self.cache_session_id.clone()
        } else if !self.id.is_empty() {
            self.id.clone()
        } else {
            fallback_id.to_owned()
        }
    }
}

#[derive(Clone, Debug, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionSummary {
    pub id: String,
    pub title: String,
    pub updated_at: String,
    pub message_count: usize,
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
        self.load_exact(id)
    }
    pub fn list_summaries(&self) -> Result<Vec<SessionSummary>> {
        let mut summaries = vec![];
        for id in self.list()? {
            let Ok(modified) = fs::metadata(self.dir.join(format!("{id}.jsonl")))
                .and_then(|metadata| metadata.modified())
            else {
                continue;
            };
            let Ok(history) = self.load_exact(id.clone()) else {
                continue;
            };
            let title = history
                .messages
                .iter()
                .filter(|message| message["role"] == "user")
                .filter_map(|message| message["content"].as_str())
                .find(|text| !text.trim().is_empty())
                .unwrap_or("未命名会话");
            let title = title
                .trim()
                .chars()
                .filter(|ch| !ch.is_control())
                .take(80)
                .collect();
            summaries.push(SessionSummary {
                id,
                title,
                updated_at: chrono::DateTime::<chrono::Utc>::from(modified).to_rfc3339(),
                message_count: history.messages.len(),
            });
        }
        Ok(summaries)
    }
    fn load_exact(&self, id: String) -> Result<History> {
        let file = fs::File::open(self.dir.join(format!("{id}.jsonl")))?;
        let mut messages = vec![];
        let mut meta = false;
        let mut cache_session_id = String::new();
        let mut workflow = None;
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
                    cache_session_id = e["data"]["cacheSessionId"]
                        .as_str()
                        .filter(|s| !s.trim().is_empty())
                        .unwrap_or(&id)
                        .to_owned();
                    if e["data"]["workflow"].is_object() {
                        workflow = Some(e["data"]["workflow"].take());
                    }
                    meta = true;
                }
                Some("message") => messages.push(e["data"].take()),
                Some("compaction") => {
                    ensure!(meta, "缺少会话元数据");
                    let Some(Value::Array(ms)) = e.pointer_mut("/data/messages").map(Value::take)
                    else {
                        anyhow::bail!("压缩记录损坏")
                    };
                    messages = ms;
                }
                _ => {}
            }
        }
        ensure!(meta, "缺少会话元数据");
        Ok(History {
            id,
            cache_session_id,
            workflow,
            messages,
        })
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
        let cache_id = history.effective_cache_session_id(id);
        let mut meta = json!({
            "sessionId": id,
            "cacheSessionId": cache_id,
            "cwd": self.cwd,
            "parentSessionId": (!history.id.is_empty()).then_some(&history.id)
        });
        if let Some(wf) = &history.workflow {
            meta["workflow"] = wf.clone();
        }
        append("meta", &meta)?;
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

#[cfg(test)]
#[test]
fn summaries_skip_corrupt_sessions_and_keep_unicode() -> Result<()> {
    let home = tempfile::tempdir()?;
    let store = Store::new(home.path(), home.path().to_path_buf())?;
    let id = new_id();
    store.save(
        &id,
        &History {
            id: String::new(),
            cache_session_id: String::new(),
            workflow: Some(json!({"phase":"execute","plan":{"steps":[{"id":"s1","title":"edit","status":"in_progress","files":["a.rs"]}]}})),
            messages: vec![
                json!({"role":"user","content":"优化\n文档🌱"}),
                json!({"role":"assistant","content":"ok"}),
            ],
        },
    )?;
    fs::write(store.dir.join("broken.jsonl"), "?")?;
    let rows = store.list_summaries()?;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].title, "优化文档🌱");
    assert_eq!(rows[0].message_count, 2);
    assert_eq!(rows[0].id, id);

    // Resumed branches must preserve the original cache_session_id and exact message order.
    let loaded = store.load(&id)?;
    assert_eq!(loaded.cache_session_id, id);
    let branch_id = new_id();
    let mut branched = loaded;
    branched
        .messages
        .push(json!({"role":"user","content":"follow-up"}));
    store.save(&branch_id, &branched)?;
    let reloaded = store.load(&branch_id)?;
    assert_eq!(reloaded.id, branch_id);
    assert_eq!(reloaded.cache_session_id, id);
    assert_eq!(reloaded.workflow, branched.workflow);
    assert_eq!(reloaded.messages, branched.messages);
    Ok(())
}
