use anyhow::{Context, Result, ensure};
use serde::Serialize;
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
};

pub const LOAD_SKILL_TOOL: &str = "load_skill";
const MAX_SKILL_BYTES: u64 = 128 * 1024;

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SkillEntry {
    pub name: String,
    pub description: String,
    pub scope: &'static str, // "project" | "user"
    pub path: PathBuf,
    #[serde(skip_serializing)]
    pub body: String,
}

#[derive(Clone, Debug, Default)]
pub struct SkillRegistry {
    skills: BTreeMap<String, SkillEntry>,
}

fn parse_skill_markdown(fallback_name: &str, raw: &str) -> (String, String, String) {
    let normalized = raw.replace("\r\n", "\n");
    let (header, body) = normalized
        .strip_prefix("---\n")
        .and_then(|rest| rest.split_once("\n---\n"))
        .unwrap_or(("", normalized.as_str()));

    let mut name = String::new();
    let mut description = String::new();
    for line in header.lines() {
        if let Some((k, v)) = line.split_once(':') {
            let key = k.trim();
            let val = v.trim().trim_matches(['\'', '"']).to_owned();
            if key == "name" && !val.is_empty() {
                name = val;
            } else if key == "description" && !val.is_empty() {
                description = val;
            }
        }
    }
    if name.is_empty() {
        name = fallback_name.to_owned();
    }
    if description.is_empty() {
        description = body
            .lines()
            .map(str::trim)
            .find(|l| !l.is_empty() && !l.starts_with('#'))
            .unwrap_or("Skill instructions")
            .chars()
            .take(140)
            .collect();
    } else {
        description = description.chars().take(160).collect();
    }
    (name, description, body.trim().to_owned())
}

fn scan_skills_dir(dir: &Path, scope: &'static str, target: &mut BTreeMap<String, SkillEntry>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let mut dirs: Vec<(String, PathBuf)> = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir()
            && let Some(folder) = entry.file_name().to_str()
            && !folder.starts_with('.')
        {
            dirs.push((folder.to_owned(), path));
        }
    }
    dirs.sort_by(|a, b| a.0.cmp(&b.0));

    for (folder, skill_dir) in dirs {
        let skill_file = skill_dir.join("SKILL.md");
        let Ok(meta) = fs::metadata(&skill_file) else {
            continue;
        };
        if !meta.is_file() || meta.len() > MAX_SKILL_BYTES {
            continue;
        }
        let Ok(raw) = fs::read_to_string(&skill_file) else {
            continue;
        };
        let (name, description, body) = parse_skill_markdown(&folder, &raw);
        target.insert(
            name.clone(),
            SkillEntry {
                name,
                description,
                scope,
                path: skill_file,
                body,
            },
        );
    }
}

impl SkillRegistry {
    /// Discover user (`<home>/skills/*/SKILL.md`) and project (`<root>/.dimo/skills/*/SKILL.md`
    /// and `<root>/.dimo-code/skills/*/SKILL.md`) skills. Project skills override user skills
    /// of the same name, and entries are deterministically sorted by name.
    pub fn discover(root: &Path, home: &Path) -> Self {
        let mut skills = BTreeMap::new();
        // Load user skills first, then project skills so project takes precedence.
        scan_skills_dir(&home.join("skills"), "user", &mut skills);
        scan_skills_dir(&root.join(".dimo-code").join("skills"), "project", &mut skills);
        scan_skills_dir(&root.join(".dimo").join("skills"), "project", &mut skills);
        Self { skills }
    }

    pub fn is_empty(&self) -> bool {
        self.skills.is_empty()
    }

    pub fn len(&self) -> usize {
        self.skills.len()
    }

    pub fn list(&self) -> Vec<&SkillEntry> {
        self.skills.values().collect()
    }

    pub fn get(&self, name: &str) -> Option<&SkillEntry> {
        self.skills.get(name)
    }

    /// Minimal progressive-disclosure catalog index (`name: description`) for startup prompt.
    /// Deterministic order, never embeds full skill bodies.
    pub fn catalog_index(&self) -> String {
        if self.skills.is_empty() {
            return String::new();
        }
        let mut out = String::from("Available skills (call load_skill(name) when relevant):\n");
        for skill in self.skills.values() {
            out.push_str(&format!("- {}: {}\n", skill.name, skill.description));
        }
        out
    }

    pub(crate) fn schema(&self) -> Option<Value> {
        if self.skills.is_empty() {
            return None;
        }
        let names: Vec<&str> = self.skills.keys().map(String::as_str).collect();
        Some(json!({
            "name": LOAD_SKILL_TOOL,
            "description": "Load the full instructions of an available SKILL.md on demand (progressive disclosure).",
            "parameters": {
                "type": "object",
                "additionalProperties": false,
                "required": ["name"],
                "properties": {
                    "name": {
                        "type": "string",
                        "enum": names
                    }
                }
            }
        }))
    }

    pub(crate) fn load_tool(&self, args: &Value) -> Result<(String, bool)> {
        let name = args["name"].as_str().context("缺少 skill 名称")?;
        ensure!(!name.trim().is_empty(), "skill 名称不能为空");
        let Some(skill) = self.skills.get(name) else {
            return Ok((
                json!({"error": format!("Unknown skill `{name}`")}).to_string(),
                true,
            ));
        };
        Ok((
            json!({
                "name": skill.name,
                "scope": skill.scope,
                "description": skill.description,
                "body": skill.body,
            })
            .to_string(),
            false,
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn project_skills_override_user_skills_in_deterministic_order() -> Result<()> {
        let root = tempfile::tempdir()?;
        let home = tempfile::tempdir()?;

        fs::create_dir_all(home.path().join("skills/zeta"))?;
        fs::write(
            home.path().join("skills/zeta/SKILL.md"),
            "---\nname: zeta\ndescription: User zeta skill\n---\nUser zeta body",
        )?;
        fs::create_dir_all(home.path().join("skills/alpha"))?;
        fs::write(
            home.path().join("skills/alpha/SKILL.md"),
            "---\nname: alpha\ndescription: User alpha skill\n---\nUser alpha body",
        )?;
        fs::create_dir_all(root.path().join(".dimo/skills/alpha"))?;
        fs::write(
            root.path().join(".dimo/skills/alpha/SKILL.md"),
            "---\nname: alpha\ndescription: Project alpha override\n---\nProject alpha full instructions",
        )?;

        let reg = SkillRegistry::discover(root.path(), home.path());
        let names: Vec<&str> = reg.list().iter().map(|s| s.name.as_str()).collect();
        assert_eq!(names, vec!["alpha", "zeta"]);
        assert_eq!(reg.get("alpha").unwrap().scope, "project");
        assert_eq!(
            reg.get("alpha").unwrap().description,
            "Project alpha override"
        );
        assert_eq!(reg.get("zeta").unwrap().scope, "user");

        // Progressive disclosure catalog omits full bodies!
        let catalog = reg.catalog_index();
        assert!(catalog.contains("- alpha: Project alpha override"));
        assert!(catalog.contains("- zeta: User zeta skill"));
        assert!(!catalog.contains("Project alpha full instructions"));

        // On-demand load_skill returns full body!
        let (loaded, is_err) = reg.load_tool(&json!({"name": "alpha"}))?;
        assert!(!is_err);
        let parsed: Value = serde_json::from_str(&loaded)?;
        assert_eq!(parsed["body"], "Project alpha full instructions");
        assert_eq!(parsed["scope"], "project");
        Ok(())
    }
}
