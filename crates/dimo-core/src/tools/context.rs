use super::Policy;
use anyhow::{Result, ensure};
use serde_json::{Value, json};
use std::{collections::BTreeSet, sync::Arc};

pub(super) struct Engram {
    path: String,
    tags: BTreeSet<String>,
    globs: Vec<globset::GlobMatcher>,
    digest: [u8; 32],
    always: bool,
}

fn tags(text: &str) -> BTreeSet<String> {
    text.split(|ch: char| !ch.is_alphanumeric())
        .filter(|word| {
            (3..=80).contains(&word.len())
                && !matches!(
                    *word,
                    "the" | "and" | "for" | "with" | "skill" | "rules" | "description"
                )
        })
        .take(128)
        .map(str::to_lowercase)
        .collect()
}

impl Policy {
    pub fn enable_engrams(&mut self) -> Result<usize> {
        self.ensure_active()?;
        ensure!(self.project_files, "按需规则需要项目文件授权");
        let mut index = Vec::new();
        let walker = ignore::WalkBuilder::new(&self.root)
            .hidden(false)
            .git_global(false)
            .git_exclude(false)
            .parents(false)
            .require_git(false)
            .add_custom_ignore_filename(".dimoignore")
            .follow_links(false)
            .max_depth(Some(4))
            .filter_entry(|entry| {
                let name = entry.file_name().to_string_lossy();
                match entry.depth() {
                    0 => true,
                    1 => matches!(
                        name.as_ref(),
                        "AGENTS.md" | "CLAUDE.md" | ".dimo" | ".agents" | ".dimo-code" | ".claude"
                    ),
                    2 => matches!(name.as_ref(), "rules" | "skills"),
                    _ => !name.starts_with('.'),
                }
            })
            .build();
        for entry in walker {
            let entry = entry?;
            if entry.error().is_some()
                || !entry.file_type().is_some_and(|kind| kind.is_file())
                || entry.metadata()?.len() > 65536
            {
                continue;
            }
            let Some(path) = entry.path().strip_prefix(&self.root)?.to_str() else {
                continue;
            };
            #[cfg(windows)]
            let normalized = path.replace('\\', "/");
            #[cfg(windows)]
            let path = normalized.as_str();
            let parts = path.split('/').collect::<Vec<_>>();
            if !matches!(
                parts.as_slice(),
                ["AGENTS.md" | "CLAUDE.md"] | [_, "skills", _, "SKILL.md"] | [_, "rules", _]
            ) {
                continue;
            }
            let Ok(text) = super::snapshot(&self.root, path) else {
                continue;
            };
            if super::engine::store::sensitive(&text) {
                continue;
            }
            let mut keywords = tags(path);
            let mut globs = Vec::new();
            let mut always = false;
            for line in text.lines().take(32) {
                if let Some(value) = line.strip_prefix("globs:") {
                    globs.extend(value.trim_matches([' ', '[', ']']).split(',').filter_map(
                        |pattern| {
                            globset::Glob::new(pattern.trim_matches([' ', '\'', '"']))
                                .ok()
                                .map(|glob| glob.compile_matcher())
                        },
                    ));
                } else if line.trim() == "alwaysApply: true" {
                    always = true;
                } else if line.starts_with(['#', '-'])
                    || line.starts_with("description:")
                    || line.starts_with("name:")
                {
                    keywords.extend(tags(line));
                }
            }
            if keywords.is_empty() || parts.len() == 1 {
                keywords.extend(tags(&text));
            }
            index.push(Engram {
                path: path.to_owned(),
                tags: keywords,
                globs,
                always,
                digest: super::engine::store::digest(text),
            });
            if index.len() == 256 {
                break;
            }
        }
        index.sort_by(|left, right| left.path.cmp(&right.path));
        let count = index.len();
        self.engrams = Arc::new(index);
        Ok(count)
    }

    pub(crate) async fn contextual(&self, rows: &[Value]) -> Result<Self> {
        let mut policy = self.clone();
        if self.engrams.is_empty() || !self.project_files {
            return Ok(policy);
        }
        let start = rows
            .iter()
            .rposition(|row| row["role"] == "user")
            .unwrap_or(0);
        if let Ok(guard) = self.frozen_engrams.lock()
            && let Some((frozen_start, frozen_refs)) = guard.as_ref()
            && *frozen_start == start
        {
            policy.references = frozen_refs.clone();
            return Ok(policy);
        }
        let current = &rows[start..];
        let prompt = current
            .first()
            .and_then(|row| row["content"].as_str())
            .unwrap_or_default()
            .to_lowercase();
        let paths: Vec<_> = current
            .iter()
            .filter_map(|row| row["toolCalls"].as_array())
            .flatten()
            .filter_map(|call| call["arguments"]["path"].as_str())
            .collect();
        let mut terms = tags(&prompt);
        for path in &paths {
            terms.extend(tags(path));
        }
        let mut selected = Vec::new();
        for entry in self.engrams.iter() {
            let hit = entry.globs.iter().any(|glob| {
                paths.iter().any(|path| glob.is_match(path))
                    || prompt.split_whitespace().any(|word| glob.is_match(word))
            });
            let score = usize::from(entry.always) * 100
                + usize::from(hit) * 50
                + entry.tags.intersection(&terms).count();
            if score > 0 && (entry.globs.is_empty() || hit || entry.always) {
                selected.push((std::cmp::Reverse(score), entry.path.clone(), entry.digest));
            }
        }
        selected.sort();
        let root = self.root.clone();
        let mut output = self.references().unwrap_or_default().to_owned();
        let data=tokio::task::spawn_blocking(move||{
            for (_,path,digest) in selected.into_iter().take(4){
                let Ok(text)=super::snapshot(&root,&path) else{continue};
                if super::engine::store::digest(&text)!=digest {continue;}
                let entry=json!({"path":path,"kind":"engram","content":&text[..text.floor_char_boundary(text.len().min(3000))]}).to_string();
                if output.len()+entry.len()<=12000{output.push('\n');output.push_str(&entry);}
            }
            output
        }).await?;
        let computed = (!data.is_empty()).then(|| Arc::from(data));
        if let Ok(mut guard) = self.frozen_engrams.lock() {
            *guard = Some((start, computed.clone()));
        }
        policy.references = computed;
        Ok(policy)
    }
    pub fn workspace_context(&self) -> String {
        let mut out = String::new();
        for (path, text) in self.files.iter() {
            let parts = path.split('/').collect::<Vec<_>>();
            let kind = match parts.as_slice() {
                ["AGENTS.md" | "DIMO.md" | "CLAUDE.md"] => "rule",
                [".dimo-code" | ".cursor", "rules", file]
                    if matches!(file.rsplit('.').next(), Some("md" | "mdc" | "txt")) =>
                {
                    "rule"
                }
                [".dimo-code" | ".agents", "skills", _, "SKILL.md"] => "skill",
                [".dimo-code", "memories.md"] => "memory",
                _ => continue,
            };
            let normalized = text.replace("\r\n", "\n");
            let (header, body) = normalized
                .strip_prefix("---\n")
                .and_then(|s| s.split_once("\n---\n"))
                .unwrap_or(("", &normalized));
            let field = |key: &str| {
                header
                    .lines()
                    .filter_map(|line| line.split_once(':'))
                    .find(|(k, _)| k.trim() == key)
                    .map(|(_, v)| v.trim().trim_matches(['\'', '"']))
            };
            if kind == "rule" && field("alwaysApply") == Some("false") {
                continue;
            }
            let content = if kind == "skill" {
                field("description")
                    .unwrap_or("Read SKILL.md when relevant")
                    .chars()
                    .take(160)
                    .collect::<String>()
            } else {
                body.trim().to_owned()
            };
            let entry = serde_json::json!({"kind":kind,"path":path,"content":content}).to_string();
            if out.len() + entry.len() > 12000 {
                out.push_str("\n[workspace context clipped]");
                break;
            }
            out.push('\n');
            out.push_str(&entry);
        }
        out
    }
}

#[cfg(all(test, any(unix, windows)))]
#[tokio::test]
async fn rules_are_on_demand() -> Result<()> {
    let root = tempfile::tempdir()?;
    let home = tempfile::tempdir()?;
    std::fs::create_dir_all(root.path().join(".dimo/skills/widget"))?;
    std::fs::write(
        root.path().join(".dimo/skills/widget/SKILL.md"),
        "description: widget\nonly if selected",
    )?;
    std::fs::write(root.path().join("AGENTS.md"), "postgres migrations")?;
    let mut policy = Policy::capture(super::Mode::Ask, root.path(), &[])?;
    policy.configure_retrieval(true, true, home.path())?;
    policy.enable_project_files()?;
    assert_eq!(policy.enable_engrams()?, 2);
    let selected = policy
        .contextual(&[json!({"role":"user","content":"widget"})])
        .await?;
    assert!(selected.references().unwrap().contains("only if selected"));
    assert!(!selected.references().unwrap().contains("postgres"));
    assert!(policy.references().is_none());
    Ok(())
}
