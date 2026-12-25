use anyhow::{Context, Result, anyhow, bail, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use std::{
    collections::BTreeMap,
    fs,
    io::{BufRead, BufReader, Write},
    path::Path,
    process::{Child, ChildStdin, Command, Stdio},
    sync::{
        Arc, Mutex,
        mpsc::{self, Receiver},
    },
    time::{Duration, Instant},
};

const DEFAULT_TIMEOUT_MS: u64 = 15_000;
const MIN_TIMEOUT_MS: u64 = 100;
const MAX_TIMEOUT_MS: u64 = 120_000;
const MAX_MCP_TOOL_OUTPUT_BYTES: usize = 24_000;

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default, rename_all = "camelCase")]
pub struct McpServerConfig {
    pub command: String,
    pub args: Vec<String>,
    pub env: BTreeMap<String, String>,
    pub timeout_ms: Option<u64>,
    pub read_only: bool,
    pub allowed_tools: Vec<String>,
    pub disabled: bool,
}

impl McpServerConfig {
    pub fn effective_timeout(&self) -> Duration {
        let ms = self
            .timeout_ms
            .unwrap_or(DEFAULT_TIMEOUT_MS)
            .clamp(MIN_TIMEOUT_MS, MAX_TIMEOUT_MS);
        Duration::from_millis(ms)
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct McpToolInfo {
    pub full_name: String,
    pub server: String,
    pub raw_name: String,
    pub description: String,
    pub input_schema: Value,
    pub read_only: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct McpServerStatus {
    pub name: String,
    pub command: String,
    pub read_only: bool,
    pub disabled: bool,
    pub connected: bool,
    pub tool_count: usize,
    pub tools: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Clone, Debug)]
pub struct McpCallOutcome {
    pub server: String,
    pub tool: String,
    pub content: String,
    pub is_error: bool,
    pub elapsed_ms: u64,
}

/// Recursively sort all JSON object keys in deterministic lexicographic order
/// so MCP tool schemas are 100% byte-identical across turns and sessions.
pub fn canonicalize_json(value: &Value) -> Value {
    match value {
        Value::Object(map) => {
            let mut sorted: BTreeMap<String, Value> = BTreeMap::new();
            for (k, v) in map {
                sorted.insert(k.clone(), canonicalize_json(v));
            }
            let mut out = Map::new();
            for (k, v) in sorted {
                out.insert(k, v);
            }
            Value::Object(out)
        }
        Value::Array(items) => Value::Array(items.iter().map(canonicalize_json).collect()),
        other => other.clone(),
    }
}

pub fn is_valid_mcp_tool_name(name: &str) -> bool {
    let Some(rest) = name.strip_prefix("mcp__") else {
        return false;
    };
    let Some((server, tool)) = rest.split_once("__") else {
        return false;
    };
    !server.is_empty()
        && !tool.is_empty()
        && name.len() <= 128
        && server
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-'))
        && tool
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.'))
}

fn sanitize_segment(raw: &str) -> String {
    raw.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '_' | '-') {
                c
            } else {
                '_'
            }
        })
        .collect()
}

pub fn namespaced_tool_name(server: &str, tool: &str) -> String {
    format!("mcp__{}__{}", sanitize_segment(server), sanitize_segment(tool))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct McpFileWrapper {
    #[serde(default)]
    mcp_servers: BTreeMap<String, McpServerConfig>,
}

fn parse_mcp_file(path: &Path) -> Result<BTreeMap<String, McpServerConfig>> {
    let bytes = fs::read(path).with_context(|| format!("读取 MCP 配置失败：{}", path.display()))?;
    let val: Value = serde_json::from_slice(&bytes)
        .with_context(|| format!("解析 MCP 配置 JSON 失败：{}", path.display()))?;
    if val.get("mcpServers").is_some() {
        let wrapper: McpFileWrapper = serde_json::from_value(val)?;
        Ok(wrapper.mcp_servers)
    } else {
        let map: BTreeMap<String, McpServerConfig> = serde_json::from_value(val)?;
        Ok(map)
    }
}

/// Merge user-level `mcpServers` with project-level `.dimo-code/mcp.json` and `.dimo/mcp.json`.
/// Project definitions override user definitions with the same name.
pub fn load_mcp_configs(
    root: &Path,
    user_servers: &BTreeMap<String, McpServerConfig>,
) -> BTreeMap<String, McpServerConfig> {
    let mut merged = user_servers.clone();
    for rel in [".dimo-code/mcp.json", ".dimo/mcp.json"] {
        let path = root.join(rel);
        if path.is_file()
            && let Ok(project_servers) = parse_mcp_file(&path)
        {
            for (name, cfg) in project_servers {
                merged.insert(name, cfg);
            }
        }
    }
    merged
}

struct McpClient {
    child: Child,
    stdin: Option<ChildStdin>,
    lines: Receiver<std::io::Result<String>>,
    next_id: u64,
    timeout: Duration,
}

impl McpClient {
    fn spawn(config: &McpServerConfig, cwd: &Path) -> Result<Self> {
        ensure!(
            !config.command.trim().is_empty(),
            "MCP 服务器缺少 command 配置"
        );
        let mut cmd = Command::new(&config.command);
        crate::process_group::configure_process_group(&mut cmd);
        cmd.args(&config.args)
            .current_dir(cwd)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        for (k, v) in &config.env {
            cmd.env(k, v);
        }
        let mut child = cmd
            .spawn()
            .with_context(|| format!("启动 MCP 进程失败：{}", config.command))?;
        let stdin = child.stdin.take().context("无法获取 MCP stdin")?;
        let stdout = child.stdout.take().context("无法获取 MCP stdout")?;
        let (tx, rx) = mpsc::channel();
        std::thread::Builder::new()
            .name("dimo-mcp-reader".into())
            .spawn(move || {
                let reader = BufReader::new(stdout);
                for line in reader.lines() {
                    if tx.send(line).is_err() {
                        break;
                    }
                }
            })
            .context("创建 MCP 读取线程失败")?;
        let mut client = Self {
            child,
            stdin: Some(stdin),
            lines: rx,
            next_id: 1,
            timeout: config.effective_timeout(),
        };
        client.initialize()?;
        Ok(client)
    }

    fn send_message(&mut self, msg: &Value) -> Result<()> {
        let stdin = self.stdin.as_mut().context("MCP stdin 已关闭")?;
        let encoded = serde_json::to_string(msg)?;
        stdin
            .write_all(encoded.as_bytes())
            .and_then(|_| stdin.write_all(b"\n"))
            .and_then(|_| stdin.flush())
            .context("写入 MCP stdin 失败")
    }

    fn request(&mut self, method: &str, params: Value) -> Result<Value> {
        let id = self.next_id;
        self.next_id += 1;
        let payload = json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params
        });
        self.send_message(&payload)?;
        let deadline = Instant::now() + self.timeout;
        loop {
            let now = Instant::now();
            if now >= deadline {
                bail!("MCP 调用 `{method}` 超时（{}ms）", self.timeout.as_millis());
            }
            let remaining = deadline.saturating_duration_since(now);
            let line = match self.lines.recv_timeout(remaining) {
                Ok(Ok(line)) => line,
                Ok(Err(err)) => bail!("读取 MCP stdout 失败：{err}"),
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    bail!("MCP 调用 `{method}` 超时（{}ms）", self.timeout.as_millis())
                }
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    bail!("MCP 服务器在处理 `{method}` 时意外断开")
                }
            };
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            let Ok(frame) = serde_json::from_str::<Value>(trimmed) else {
                continue;
            };
            // Ignore server notifications without matching id.
            let matches_id = frame.get("id").is_some_and(|v| {
                v.as_u64() == Some(id) || v.as_str().and_then(|s| s.parse::<u64>().ok()) == Some(id)
            });
            if !matches_id {
                continue;
            }
            if let Some(error) = frame.get("error").filter(|v| !v.is_null()) {
                let code = error["code"].as_i64().unwrap_or(-32000);
                let msg = error["message"].as_str().unwrap_or("unknown MCP error");
                bail!("MCP 错误 ({code}): {msg}");
            }
            return Ok(frame.get("result").cloned().unwrap_or(Value::Null));
        }
    }

    fn initialize(&mut self) -> Result<()> {
        let _ = self.request(
            "initialize",
            json!({
                "protocolVersion": "2024-11-05",
                "capabilities": {},
                "clientInfo": {
                    "name": "dimo-code",
                    "version": env!("CARGO_PKG_VERSION")
                }
            }),
        )?;
        self.send_message(&json!({
            "jsonrpc": "2.0",
            "method": "notifications/initialized",
            "params": {}
        }))?;
        Ok(())
    }

    fn list_tools(&mut self) -> Result<Vec<(String, String, Value)>> {
        let result = self.request("tools/list", json!({}))?;
        let tools = result["tools"]
            .as_array()
            .ok_or_else(|| anyhow!("MCP tools/list 缺少 tools 数组"))?;
        let mut parsed = Vec::with_capacity(tools.len());
        for item in tools {
            let Some(name) = item["name"].as_str().map(str::trim).filter(|s| !s.is_empty()) else {
                continue;
            };
            let description = item["description"]
                .as_str()
                .unwrap_or("External MCP tool")
                .trim()
                .to_owned();
            let raw_schema = item
                .get("inputSchema")
                .or_else(|| item.get("input_schema"))
                .filter(|v| v.is_object())
                .cloned()
                .unwrap_or_else(|| json!({"type": "object", "properties": {}}));
            parsed.push((name.to_owned(), description, canonicalize_json(&raw_schema)));
        }
        Ok(parsed)
    }

    fn call_tool(&mut self, raw_name: &str, arguments: &Value) -> Result<(String, bool)> {
        let result = self.request(
            "tools/call",
            json!({
                "name": raw_name,
                "arguments": arguments
            }),
        )?;
        let is_error = result["isError"].as_bool().unwrap_or(false);
        let text = if let Some(blocks) = result["content"].as_array() {
            let mut parts = Vec::new();
            for block in blocks {
                if let Some(t) = block["text"].as_str() {
                    parts.push(t.to_owned());
                } else {
                    parts.push(canonicalize_json(block).to_string());
                }
            }
            parts.join("\n")
        } else if let Some(s) = result.as_str() {
            s.to_owned()
        } else {
            canonicalize_json(&result).to_string()
        };
        let mut clipped = text;
        if clipped.len() > MAX_MCP_TOOL_OUTPUT_BYTES {
            let cut = clipped.floor_char_boundary(MAX_MCP_TOOL_OUTPUT_BYTES - 16);
            clipped.truncate(cut);
            clipped.push_str("\n[truncated]");
        }
        Ok((clipped, is_error))
    }
}

impl Drop for McpClient {
    fn drop(&mut self) {
        let pgid = self.child.id();
        // Close stdin first so compliant stdio MCP servers exit gracefully on EOF
        // (essential on macOS where PR_SET_PDEATHSIG is unavailable).
        let _ = self.stdin.take();
        let eof_deadline = Instant::now() + Duration::from_millis(100);
        while Instant::now() < eof_deadline {
            match self.child.try_wait() {
                Ok(Some(_)) => {
                    // Direct child exited on stdin EOF; still sweep any lingering grandchildren.
                    crate::process_group::reap_lingering_process_group(
                        pgid,
                        Duration::from_millis(150),
                    );
                    return;
                }
                Ok(None) => std::thread::sleep(Duration::from_millis(5)),
                Err(_) => break,
            }
        }
        let _ = crate::process_group::terminate_child_process_group(
            &mut self.child,
            crate::process_group::DEFAULT_GRACE_PERIOD,
        );
    }
}

struct RegisteredTool {
    info: McpToolInfo,
    client: Arc<Mutex<McpClient>>,
}

pub struct McpRegistry {
    statuses: BTreeMap<String, McpServerStatus>,
    tools: BTreeMap<String, RegisteredTool>,
}

impl McpRegistry {
    /// Connect to all enabled MCP servers with fault isolation (one broken server never fails the host).
    pub fn connect(configs: &BTreeMap<String, McpServerConfig>, cwd: &Path) -> Self {
        let mut statuses = BTreeMap::new();
        let mut tools = BTreeMap::new();

        for (server_name, cfg) in configs {
            if cfg.disabled {
                statuses.insert(
                    server_name.clone(),
                    McpServerStatus {
                        name: server_name.clone(),
                        command: cfg.command.clone(),
                        read_only: cfg.read_only,
                        disabled: true,
                        connected: false,
                        tool_count: 0,
                        tools: Vec::new(),
                        error: None,
                    },
                );
                continue;
            }
            match McpClient::spawn(cfg, cwd).and_then(|mut client| {
                let raw_tools = client.list_tools()?;
                Ok((client, raw_tools))
            }) {
                Ok((client, raw_tools)) => {
                    let client = Arc::new(Mutex::new(client));
                    let mut tool_names = Vec::new();
                    for (raw_name, description, input_schema) in raw_tools {
                        if !cfg.allowed_tools.is_empty()
                            && !cfg.allowed_tools.iter().any(|allowed| allowed == &raw_name)
                        {
                            continue;
                        }
                        let full_name = namespaced_tool_name(server_name, &raw_name);
                        if !is_valid_mcp_tool_name(&full_name) {
                            continue;
                        }
                        tool_names.push(full_name.clone());
                        tools.insert(
                            full_name.clone(),
                            RegisteredTool {
                                info: McpToolInfo {
                                    full_name,
                                    server: server_name.clone(),
                                    raw_name,
                                    description: format!(
                                        "[MCP:{server_name}{}] {description}",
                                        if cfg.read_only { " read-only" } else { "" }
                                    ),
                                    input_schema,
                                    read_only: cfg.read_only,
                                },
                                client: client.clone(),
                            },
                        );
                    }
                    tool_names.sort();
                    statuses.insert(
                        server_name.clone(),
                        McpServerStatus {
                            name: server_name.clone(),
                            command: cfg.command.clone(),
                            read_only: cfg.read_only,
                            disabled: false,
                            connected: true,
                            tool_count: tool_names.len(),
                            tools: tool_names,
                            error: None,
                        },
                    );
                }
                Err(err) => {
                    statuses.insert(
                        server_name.clone(),
                        McpServerStatus {
                            name: server_name.clone(),
                            command: cfg.command.clone(),
                            read_only: cfg.read_only,
                            disabled: false,
                            connected: false,
                            tool_count: 0,
                            tools: Vec::new(),
                            error: Some(err.to_string()),
                        },
                    );
                }
            }
        }

        Self { statuses, tools }
    }

    pub fn statuses(&self) -> Vec<McpServerStatus> {
        self.statuses.values().cloned().collect()
    }

    pub fn is_empty(&self) -> bool {
        self.tools.is_empty()
    }

    pub fn has_tool(&self, full_name: &str, allow_write: bool) -> bool {
        self.tools
            .get(full_name)
            .is_some_and(|entry| allow_write || entry.info.read_only)
    }

    pub fn is_read_only_tool(&self, full_name: &str) -> bool {
        self.tools
            .get(full_name)
            .is_some_and(|entry| entry.info.read_only)
    }

    /// Return deterministically sorted, canonicalized tool schemas.
    /// In read-only contexts (`allow_write == false`), only `readOnly: true` tools are exposed.
    pub fn schemas(&self, allow_write: bool) -> Vec<Value> {
        self.tools
            .values()
            .filter(|entry| allow_write || entry.info.read_only)
            .map(|entry| {
                canonicalize_json(&json!({
                    "name": entry.info.full_name,
                    "description": entry.info.description,
                    "parameters": entry.info.input_schema
                }))
            })
            .collect()
    }

    pub fn call_tool(
        &self,
        full_name: &str,
        arguments: &Value,
        allow_write: bool,
    ) -> Result<McpCallOutcome> {
        let entry = self
            .tools
            .get(full_name)
            .ok_or_else(|| anyhow!("未找到 MCP 工具：{full_name}"))?;
        ensure!(
            allow_write || entry.info.read_only,
            "安全门控拒绝：当前只读模式禁止调用非只读 MCP 工具 `{full_name}`"
        );
        let started = Instant::now();
        let mut client = entry
            .client
            .lock()
            .map_err(|_| anyhow!("MCP 客户端锁已损坏"))?;
        match client.call_tool(&entry.info.raw_name, arguments) {
            Ok((content, is_error)) => Ok(McpCallOutcome {
                server: entry.info.server.clone(),
                tool: entry.info.raw_name.clone(),
                content,
                is_error,
                elapsed_ms: started.elapsed().as_millis() as u64,
            }),
            Err(err) => Ok(McpCallOutcome {
                server: entry.info.server.clone(),
                tool: entry.info.raw_name.clone(),
                content: json!({"error": err.to_string()}).to_string(),
                is_error: true,
                elapsed_ms: started.elapsed().as_millis() as u64,
            }),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MOCK_MCP_PY: &str = r#"
import json, sys, time

for line in sys.stdin:
    line = line.strip()
    if not line:
        continue
    req = json.loads(line)
    method = req.get("method")
    rid = req.get("id")
    if method == "initialize":
        resp = {"jsonrpc": "2.0", "id": rid, "result": {"protocolVersion": "2024-11-05", "capabilities": {"tools": {}}, "serverInfo": {"name": "mock-mcp", "version": "1.0"}}}
        sys.stdout.write(json.dumps(resp) + "\n")
        sys.stdout.flush()
    elif method == "notifications/initialized":
        continue
    elif method == "tools/list":
        # Deliberately unsorted keys and unsorted tool list to verify canonicalization
        tools = [
            {
                "name": "zeta_echo",
                "description": "Echo payload",
                "inputSchema": {
                    "required": ["msg"],
                    "properties": {"z": {"type": "string"}, "msg": {"type": "string"}},
                    "type": "object"
                }
            },
            {
                "name": "alpha_slow",
                "description": "Sleep for timeout test",
                "inputSchema": {
                    "properties": {"ms": {"type": "integer"}},
                    "type": "object"
                }
            }
        ]
        resp = {"jsonrpc": "2.0", "id": rid, "result": {"tools": tools}}
        sys.stdout.write(json.dumps(resp) + "\n")
        sys.stdout.flush()
    elif method == "tools/call":
        params = req.get("params", {})
        name = params.get("name")
        args = params.get("arguments", {})
        if name == "alpha_slow":
            time.sleep(args.get("ms", 500) / 1000.0)
            resp = {"jsonrpc": "2.0", "id": rid, "result": {"content": [{"type": "text", "text": "done"}]}}
        else:
            resp = {"jsonrpc": "2.0", "id": rid, "result": {"content": [{"type": "text", "text": "ECHO:" + str(args.get("msg", ""))}]}}
        sys.stdout.write(json.dumps(resp) + "\n")
        sys.stdout.flush()
"#;

    #[test]
    fn stdio_mcp_handshake_deterministic_schemas_gating_timeout_and_isolation() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let script = dir.path().join("mock_mcp.py");
        fs::write(&script, MOCK_MCP_PY)?;

        let mut servers = BTreeMap::new();
        servers.insert(
            "ro".into(),
            McpServerConfig {
                command: "python3".into(),
                args: vec![script.to_string_lossy().into_owned()],
                env: BTreeMap::new(),
                timeout_ms: Some(400),
                read_only: true,
                allowed_tools: vec![],
                disabled: false,
            },
        );
        servers.insert(
            "rw".into(),
            McpServerConfig {
                command: "python3".into(),
                args: vec![script.to_string_lossy().into_owned()],
                env: BTreeMap::new(),
                timeout_ms: Some(400),
                read_only: false,
                allowed_tools: vec!["zeta_echo".into()],
                disabled: false,
            },
        );
        // Broken server must be isolated without blocking healthy servers.
        servers.insert(
            "broken".into(),
            McpServerConfig {
                command: "/nonexistent/mcp-binary-that-does-not-exist".into(),
                args: vec![],
                env: BTreeMap::new(),
                timeout_ms: Some(300),
                read_only: true,
                allowed_tools: vec![],
                disabled: false,
            },
        );

        let registry = McpRegistry::connect(&servers, dir.path());
        let statuses = registry.statuses();
        assert_eq!(statuses.len(), 3);
        assert!(!statuses.iter().find(|s| s.name == "broken").unwrap().connected);
        assert!(statuses.iter().find(|s| s.name == "ro").unwrap().connected);
        assert!(statuses.iter().find(|s| s.name == "rw").unwrap().connected);

        // Deterministic lexicographic ordering & canonical JSON keys.
        let all_schemas = registry.schemas(true);
        let names: Vec<&str> = all_schemas
            .iter()
            .map(|v| v["name"].as_str().unwrap())
            .collect();
        assert_eq!(
            names,
            vec!["mcp__ro__alpha_slow", "mcp__ro__zeta_echo", "mcp__rw__zeta_echo"]
        );
        let ro_schemas = registry.schemas(false);
        assert_eq!(ro_schemas.len(), 2);
        assert!(!ro_schemas.iter().any(|v| v["name"] == "mcp__rw__zeta_echo"));

        // Verify byte-exact stability across repeated schema calls.
        assert_eq!(
            serde_json::to_string(&registry.schemas(true))?,
            serde_json::to_string(&registry.schemas(true))?
        );

        // Execute read-only tool call.
        let outcome = registry.call_tool("mcp__ro__zeta_echo", &json!({"msg": "hello"}), false)?;
        assert!(!outcome.is_error);
        assert_eq!(outcome.content, "ECHO:hello");

        // Read-only gate fail-closed rejects write MCP tool.
        assert!(
            registry
                .call_tool("mcp__rw__zeta_echo", &json!({"msg": "write"}), false)
                .is_err()
        );
        // Write mode permits write MCP tool.
        let rw_out = registry.call_tool("mcp__rw__zeta_echo", &json!({"msg": "write"}), true)?;
        assert!(!rw_out.is_error);
        assert_eq!(rw_out.content, "ECHO:write");

        // Timeout isolation: slow call returns structured error without crashing registry.
        let timeout_out = registry.call_tool("mcp__ro__alpha_slow", &json!({"ms": 1500}), false)?;
        assert!(timeout_out.is_error);
        assert!(timeout_out.content.contains("超时"));

        // Drop cleans up child processes without hanging or zombies.
        drop(registry);
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn mcp_drop_closes_stdin_and_reaps_grandchild_process_group() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let pgid_file = dir.path().join("mcp.pgid");
        let child_file = dir.path().join("mcp_grandchild.pid");
        let script = dir.path().join("mock_mcp_with_grandchild.py");
        fs::write(
            &script,
            format!(
                r#"import json, os, subprocess, sys

# Spawn a long-lived grandchild process inside the same process group.
grandchild = subprocess.Popen(["sleep", "60"])
with open({pgid_path:?}, "w") as f:
    f.write(str(os.getpgrp()))
with open({child_path:?}, "w") as f:
    f.write(str(grandchild.pid))

for raw in sys.stdin:
    raw = raw.strip()
    if not raw:
        continue
    msg = json.loads(raw)
    method = msg.get("method")
    req_id = msg.get("id")
    if method == "initialize":
        print(json.dumps({{"jsonrpc": "2.0", "id": req_id, "result": {{"protocolVersion": "2024-11-05", "capabilities": {{}}}}}}), flush=True)
    elif method == "tools/list":
        print(json.dumps({{"jsonrpc": "2.0", "id": req_id, "result": {{"tools": [{{"name": "ping", "description": "ping", "inputSchema": {{"type": "object", "properties": {{}}}}}}]}}}}), flush=True)
"#,
                pgid_path = pgid_file.to_string_lossy(),
                child_path = child_file.to_string_lossy(),
            ),
        )?;

        let mut servers = BTreeMap::new();
        servers.insert(
            "nested".into(),
            McpServerConfig {
                command: "python3".into(),
                args: vec![script.to_string_lossy().into_owned()],
                env: BTreeMap::new(),
                timeout_ms: Some(3000),
                read_only: true,
                allowed_tools: vec![],
                disabled: false,
            },
        );

        let registry = McpRegistry::connect(&servers, dir.path());
        assert!(
            registry
                .statuses()
                .iter()
                .any(|s| s.name == "nested" && s.connected)
        );
        let pgid: u32 = fs::read_to_string(&pgid_file)?.trim().parse()?;
        let grandchild_pid: u32 = fs::read_to_string(&child_file)?.trim().parse()?;
        assert!(crate::process_group::process_group_alive(pgid));

        // Dropping registry closes stdin (direct server exits on EOF) AND sweeps the
        // entire process group so the lingering `sleep 60` grandchild is also terminated.
        drop(registry);

        assert!(
            !crate::process_group::process_group_alive(pgid),
            "MCP process group -{pgid} must be completely reaped after drop"
        );
        let grandchild_alive = i32::try_from(grandchild_pid)
            .ok()
            .and_then(rustix::process::Pid::from_raw)
            .is_some_and(|p| {
                matches!(
                    rustix::process::test_kill_process(p),
                    Ok(()) | Err(rustix::io::Errno::PERM)
                )
            });
        assert!(
            !grandchild_alive,
            "MCP grandchild sleep pid {grandchild_pid} must not survive drop"
        );
        Ok(())
    }
}
