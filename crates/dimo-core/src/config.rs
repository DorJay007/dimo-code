use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use std::{
    collections::BTreeMap,
    env, fs,
    path::{Path, PathBuf},
};

#[derive(Clone, Copy, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Protocol {
    OpenaiResponses,
    OpenaiCompatible,
    Anthropic,
    GeminiAiStudio,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Provider {
    #[serde(default)]
    pub aux_model: Option<String>,
    #[serde(default)]
    pub subagent_model: Option<String>,
    #[serde(default)]
    pub cache_ttl_seconds: Option<u64>,
    #[serde(default)]
    pub cache_retention: Option<String>,
    #[serde(skip)]
    pub(crate) retention_unsupported: std::sync::Mutex<std::collections::BTreeSet<String>>,
    #[serde(skip)]
    pub(crate) draft: std::sync::Mutex<Option<crate::runtime::FailedDraft>>,
    #[serde(skip)]
    pub(crate) budgets: std::sync::Mutex<BTreeMap<(String, usize), crate::runtime::InputBudget>>,
    #[serde(skip)]
    pub(crate) usage_file: Option<PathBuf>,
    #[serde(skip)]
    pub(crate) client: std::sync::OnceLock<reqwest::Client>,
    #[serde(default)]
    pub(crate) connect_timeout_ms: Option<u64>,
    #[serde(default)]
    pub(crate) stream_idle_ms: Option<u64>,
    #[serde(default)]
    pub(crate) first_response_ms: Option<u64>,
    #[serde(default)]
    pub(crate) max_retries: Option<u32>,
    pub id: String,
    #[serde(rename = "type")]
    pub protocol: Protocol,
    #[serde(default)]
    pub(crate) base_url: String,
    #[serde(default)]
    pub(crate) api_key: String,
    #[serde(default)]
    pub models: Vec<String>,
    #[serde(default)]
    pub default_model: String,
    #[serde(default)]
    pub context_window: Option<usize>,
    #[serde(default)]
    pub model_context_windows: BTreeMap<String, usize>,
    #[serde(default)]
    pub(crate) history_summary: Option<bool>,
    #[serde(default)]
    pub(crate) prompt_cache: Option<bool>,
    #[serde(default)]
    pub(crate) headers: BTreeMap<String, String>,
    #[serde(default)]
    pub(crate) request_defaults: Map<String, Value>,
}
impl Provider {
    pub fn ready(&self) -> bool {
        !self.api_key.is_empty()
            || self.headers.iter().any(|(k, v)| {
                matches!(
                    k.to_ascii_lowercase().as_str(),
                    "authorization" | "x-api-key" | "x-goog-api-key"
                ) && !v.trim().is_empty()
            })
    }
    pub fn summary(&self) -> Value {
        json!({"id":self.id,"type":self.protocol,"models":self.models,"defaultModel":self.default_model,"configured":self.ready()})
    }
}
#[derive(Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
pub struct Config {
    pub aux_model: Option<String>,
    pub subagent_model: Option<String>,
    pub mcp_servers: BTreeMap<String, crate::mcp::McpServerConfig>,
    pub providers: Vec<Provider>,
    pub default_provider_id: String,
    pub default_model: String,
    pub thinking: String,
    pub timeout_ms: u64,
    pub max_turns: u32,
    pub context_window: Option<usize>,
    pub context_soft_cap: Option<usize>,
    pub cache_retention: Option<String>,
    version: Option<u32>,
}
fn var(k: &str) -> String {
    env::var(k).unwrap_or_default().trim().to_owned()
}
pub fn paths() -> Result<(PathBuf, PathBuf)> {
    let mut home = PathBuf::from(var("DIMO_CODE_HOME"));
    if home.as_os_str().is_empty() {
        home = env::home_dir()
            .context("无法定位用户目录")?
            .join(".dimo-code");
    }
    let cfg = var("DIMO_CODE_CONFIG");
    let path = if cfg.is_empty() {
        home.join("cli-config.json")
    } else {
        cfg.into()
    };
    Ok((home, std::path::absolute(path)?))
}
impl Config {
    pub fn load(path: &Path) -> Result<Self> {
        let mut c: Self = match fs::read(path) {
            Ok(bytes) => {
                serde_json::from_slice(&bytes).map_err(|_| anyhow::anyhow!("配置格式无效"))?
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Self::default(),
            Err(e) => return Err(e.into()),
        };
        ensure!(c.version.unwrap_or(1) == 1, "不支持的配置版本");
        if c.providers.is_empty() {
            c.providers = serde_json::from_value(json!([
 {"id":"openai","type":"openai_responses","models":["gpt-5.3-codex","gpt-5.2"]},
 {"id":"anthropic","type":"anthropic","models":["claude-sonnet-4-5","claude-opus-4-5"]},
 {"id":"gemini","type":"gemini_ai_studio","models":["gemini-2.5-pro","gemini-2.5-flash"]}]))?;
        }
        if c.max_turns == 0 {
            c.max_turns = 40;
        }
        let window = var("DIMO_CODE_CONTEXT_WINDOW");
        if !window.is_empty() {
            c.context_window = Some(
                window
                    .parse()
                    .context("DIMO_CODE_CONTEXT_WINDOW 需要填写 token 数")?,
            );
        }
        if c.timeout_ms < 5000 {
            c.timeout_ms = 180000;
        }
        if !matches!(
            c.thinking.as_str(),
            "off" | "low" | "medium" | "high" | "xhigh"
        ) {
            c.thinking = "medium".into();
        }
        let key = var("DIMO_CODE_API_KEY");
        if !key.is_empty() {
            let mut model = var("DIMO_CODE_MODEL");
            if model.is_empty() {
                model = "gpt-5.3-codex".into();
            }
            let mut kind = var("DIMO_CODE_PROVIDER_TYPE");
            if kind.is_empty() {
                kind = "openai_responses".into();
            }
            c.providers.retain(|p| p.id != "env");
            c.providers.insert(0,serde_json::from_value(json!({"id":"env","type":kind,"apiKey":key,"baseUrl":var("DIMO_CODE_BASE_URL"),"models":[model]})).map_err(|_|anyhow::anyhow!("无效的环境协议"))?);
            if c.default_provider_id.is_empty() {
                c.default_provider_id = "env".into();
            }
        }
        let mut bound = std::collections::HashSet::new();
        let usage_file = match var("DIMO_CODE_USAGE_FILE").as_str() {
            value if value.eq_ignore_ascii_case("off") => None,
            "" => paths().ok().map(|(home, _)| home.join("usage.jsonl")),
            path => Some(PathBuf::from(path)),
        };
        let connect_timeout_env = var("DIMO_CODE_CONNECT_TIMEOUT_MS")
            .parse::<u64>()
            .ok()
            .filter(|ms| *ms >= 100);
        let first_response_env = var("DIMO_CODE_FIRST_RESPONSE_MS")
            .parse::<u64>()
            .ok()
            .filter(|ms| *ms >= 100);
        let stream_idle_env = var("DIMO_CODE_STREAM_IDLE_MS")
            .parse::<u64>()
            .ok()
            .filter(|ms| *ms >= 100);
        let max_retries_env = var("DIMO_CODE_MAX_RETRIES").parse::<u32>().ok();
        for p in &mut c.providers {
            if p.connect_timeout_ms.is_none() {
                p.connect_timeout_ms = connect_timeout_env;
            }
            if p.first_response_ms.is_none() {
                p.first_response_ms = first_response_env;
            }
            if p.stream_idle_ms.is_none() {
                p.stream_idle_ms = stream_idle_env;
            }
            if p.max_retries.is_none() {
                p.max_retries = max_retries_env;
            }
            if p.aux_model.is_none() {
                p.aux_model = c.aux_model.clone();
            }
            if p.subagent_model.is_none() {
                p.subagent_model = c.subagent_model.clone();
            }
            if p.cache_retention.is_none() {
                p.cache_retention = c.cache_retention.clone();
            }
            p.usage_file = usage_file.clone();
            use Protocol::*;
            let (prefix, base) = match p.protocol {
                OpenaiResponses | OpenaiCompatible => ("OPENAI", "https://api.openai.com/v1"),
                Anthropic => ("ANTHROPIC", "https://api.anthropic.com/v1"),
                GeminiAiStudio => ("GEMINI", "https://generativelanguage.googleapis.com/v1beta"),
            };
            p.api_key = p.api_key.trim().to_owned();
            if p.api_key.is_empty() && bound.insert(prefix) {
                p.api_key = var(&format!("{prefix}_API_KEY"));
                let url = var(&format!("{prefix}_BASE_URL"));
                if !p.api_key.is_empty() && !url.is_empty() {
                    p.base_url = url;
                }
            }
            if p.base_url.is_empty() {
                p.base_url = base.into();
            }
            if p.default_model.is_empty() {
                p.default_model = p.models.first().cloned().unwrap_or_default();
            } else if !p.models.contains(&p.default_model) {
                p.models.insert(0, p.default_model.clone());
            }
        }
        Ok(c)
    }
    pub fn select<'a>(
        &'a self,
        mut id: Option<&'a str>,
        mut model: &'a str,
    ) -> Result<(&'a Provider, &'a str)> {
        let find = |key: &str| self.providers.iter().find(|p| p.id == key);
        if id.is_none()
            && let Some((key, name)) = model.trim_start_matches("byok:").split_once(':')
            && (model.starts_with("byok:") || find(key).is_some())
        {
            id = Some(key);
            model = name;
        }
        let p = if let Some(key) = id {
            find(key)
        } else {
            self.providers
                .iter()
                .find(|p| p.ready() && p.models.iter().any(|m| m == model))
                .or_else(|| find(&self.default_provider_id).filter(|p| p.ready()))
                .or_else(|| self.providers.iter().find(|p| p.ready()))
                .or_else(|| self.providers.first())
        }
        .context("未找到供应商")?;
        if model.is_empty() {
            model = if self.default_provider_id == p.id && !self.default_model.is_empty() {
                &self.default_model
            } else {
                &p.default_model
            };
        }
        Ok((p, model))
    }
}
