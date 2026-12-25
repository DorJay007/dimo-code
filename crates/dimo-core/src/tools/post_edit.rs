use super::{Mode, Policy, engine::syntax, shell};
use anyhow::{Result, ensure};
use serde::Serialize;
use std::{
    collections::{BTreeSet, HashSet},
    fs::File,
    io::Read,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::{Duration, Instant},
};
use tree_sitter::Parser;

const MAX_SYNTAX_DIAGNOSTICS_PER_FILE: usize = 8;
const MAX_CHECK_OUTPUT_BYTES: usize = 1500;

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SyntaxDiagnostic {
    pub path: String,
    pub line: usize,
    pub column: usize,
    pub kind: &'static str,
    pub message: String,
    pub snippet: String,
}

#[derive(Clone, Debug)]
pub struct PostEditCheckConfig {
    pub enabled: bool,
    pub timeout: Duration,
    pub max_diagnostics: usize,
}

impl Default for PostEditCheckConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            timeout: Duration::from_secs(10),
            max_diagnostics: 8,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CheckResult {
    pub tool: &'static str,
    pub status: &'static str,
    pub diagnostics: Vec<String>,
}

fn clip_line(line: &str, max_bytes: usize) -> String {
    let trimmed = line.trim();
    if trimmed.len() <= max_bytes {
        trimmed.to_owned()
    } else {
        format!("{}…", &trimmed[..trimmed.floor_char_boundary(max_bytes)])
    }
}

/// Zero-shell millisecond Tree-sitter syntax verification for modified files.
pub fn check_syntax(path: &str, source: &str) -> Vec<SyntaxDiagnostic> {
    let Some(ext) = Path::new(path)
        .extension()
        .and_then(|value| value.to_str())
        .map(str::to_ascii_lowercase)
    else {
        return Vec::new();
    };
    let Some(lang) = syntax::language(&ext) else {
        return Vec::new();
    };
    let mut parser = Parser::new();
    if parser.set_language(&lang).is_err() {
        return Vec::new();
    }
    let Some(tree) = parser.parse(source, None) else {
        return Vec::new();
    };
    if !tree.root_node().has_error() {
        return Vec::new();
    }

    let lines: Vec<&str> = source.lines().collect();
    let mut diagnostics = Vec::new();
    let mut seen = HashSet::new();
    let mut cursor = tree.walk();

    'walk: loop {
        let node = cursor.node();
        let mut descend = true;
        if node.is_error() || node.is_missing() {
            let pos = node.start_position();
            let line_no = pos.row + 1;
            let col_no = pos.column + 1;
            let kind = if node.is_missing() {
                "missing_token"
            } else {
                "syntax_error"
            };
            if seen.insert((line_no, col_no, kind)) {
                let snippet = lines
                    .get(pos.row)
                    .map(|text| clip_line(text, 120))
                    .unwrap_or_default();
                let message = if node.is_missing() {
                    format!("Missing expected `{}`", node.kind())
                } else {
                    let near = source
                        .get(node.byte_range())
                        .map(|text| clip_line(text.lines().next().unwrap_or_default(), 48))
                        .filter(|text| !text.is_empty());
                    match near {
                        Some(token) => format!("Syntax error near `{token}`"),
                        None => "Syntax error".to_owned(),
                    }
                };
                diagnostics.push(SyntaxDiagnostic {
                    path: path.to_owned(),
                    line: line_no,
                    column: col_no,
                    kind,
                    message,
                    snippet,
                });
                if diagnostics.len() >= MAX_SYNTAX_DIAGNOSTICS_PER_FILE {
                    break 'walk;
                }
            }
            if node.is_error() {
                descend = false;
            }
        }
        if descend && cursor.goto_first_child() {
            continue;
        }
        while !cursor.goto_next_sibling() {
            if !cursor.goto_parent() {
                break 'walk;
            }
        }
    }

    diagnostics
}

pub fn check_syntax_batch(files: &[(String, String)]) -> Vec<SyntaxDiagnostic> {
    let mut all = Vec::new();
    for (path, content) in files {
        all.extend(check_syntax(path, content));
    }
    all
}

struct CheckCommand {
    tool: &'static str,
    program: &'static str,
    args: Vec<String>,
    label: String,
}

fn plan_commands(root: &Path, modified_paths: &[String]) -> Vec<CheckCommand> {
    let mut commands = Vec::new();
    let mut py_files = BTreeSet::new();
    let mut go_files = BTreeSet::new();
    let mut has_rust = false;

    for path in modified_paths {
        let ext = Path::new(path)
            .extension()
            .and_then(|value| value.to_str())
            .map(str::to_ascii_lowercase);
        match ext.as_deref() {
            Some("py") => {
                py_files.insert(path.clone());
            }
            Some("go") => {
                go_files.insert(path.clone());
            }
            Some("rs") => {
                has_rust = true;
            }
            _ => {}
        }
    }

    for py in py_files.into_iter().take(4) {
        commands.push(CheckCommand {
            tool: "py_compile",
            program: "python3",
            args: vec!["-m".into(), "py_compile".into(), py.clone()],
            label: format!("python3 -m py_compile {py}"),
        });
    }

    if !go_files.is_empty() {
        if root.join("go.mod").is_file() {
            commands.push(CheckCommand {
                tool: "go_vet",
                program: "go",
                args: vec!["vet".into(), "./...".into()],
                label: "go vet ./...".into(),
            });
        } else {
            let mut args = vec!["vet".into()];
            args.extend(go_files.into_iter().take(8));
            commands.push(CheckCommand {
                tool: "go_vet",
                program: "go",
                args,
                label: "go vet".into(),
            });
        }
    }

    if has_rust && root.join("Cargo.toml").is_file() {
        commands.push(CheckCommand {
            tool: "cargo_check",
            program: "cargo",
            args: vec!["check".into(), "--message-format=short".into()],
            label: "cargo check".into(),
        });
    }

    commands
}

fn run_single_command(
    root: &Path,
    cmd: &CheckCommand,
    timeout: Duration,
    max_diagnostics: usize,
) -> Option<CheckResult> {
    let temp = tempfile::NamedTempFile::new().ok()?;
    let output_file = temp.reopen().ok()?;
    let mut process = Command::new(cmd.program);
    crate::process_group::configure_process_group(&mut process);
    process
        .args(&cmd.args)
        .current_dir(root)
        .stdin(Stdio::null())
        .stdout(output_file.try_clone().ok()?)
        .stderr(output_file);
    let mut child = match process.spawn() {
        Ok(child) => child,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return None,
        Err(_) => return None,
    };

    let pgid = child.id();
    let started = Instant::now();
    let mut timed_out = false;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                crate::process_group::reap_lingering_process_group(
                    pgid,
                    Duration::from_millis(50),
                );
                break status;
            }
            Ok(None) => {
                if started.elapsed() >= timeout {
                    timed_out = true;
                    let terminated = crate::process_group::terminate_child_process_group(
                        &mut child,
                        crate::process_group::DEFAULT_GRACE_PERIOD,
                    );
                    break match terminated {
                        Some(st) => st,
                        None => {
                            return Some(CheckResult {
                                tool: cmd.tool,
                                status: "timeout",
                                diagnostics: vec![format!(
                                    "{} timed out after {}ms",
                                    cmd.label,
                                    timeout.as_millis()
                                )],
                            });
                        }
                    };
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            Err(_) => {
                let _ = crate::process_group::terminate_child_process_group(
                    &mut child,
                    crate::process_group::DEFAULT_GRACE_PERIOD,
                );
                return None;
            }
        }
    };

    if timed_out {
        return Some(CheckResult {
            tool: cmd.tool,
            status: "timeout",
            diagnostics: vec![format!(
                "{} timed out after {}ms",
                cmd.label,
                timeout.as_millis()
            )],
        });
    }

    if status.success() {
        return None;
    }

    let mut raw = Vec::new();
    if let Ok(file) = File::open(temp.path()) {
        let _ = file.take(65536).read_to_end(&mut raw);
    }
    let compressed = shell::compress(&cmd.label, &String::from_utf8_lossy(&raw));
    let mut diagnostics = Vec::new();
    let mut used_bytes = 0usize;
    for line in compressed.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('[') && trimmed.ends_with("lines omitted]") {
            continue;
        }
        let clipped = clip_line(trimmed, 200);
        if used_bytes + clipped.len() > MAX_CHECK_OUTPUT_BYTES {
            break;
        }
        used_bytes += clipped.len();
        diagnostics.push(clipped);
        if diagnostics.len() >= max_diagnostics.max(1) {
            break;
        }
    }
    if diagnostics.is_empty() {
        diagnostics.push(format!("{} exited with status {:?}", cmd.tool, status.code()));
    }
    Some(CheckResult {
        tool: cmd.tool,
        status: "failed",
        diagnostics,
    })
}

/// Strictly permission-gated post-edit compile/static check hook.
/// Never spawns any subprocess unless Agent mode + Shell enabled + explicitly configured.
pub(crate) async fn run_checks(policy: &Policy, modified_paths: &[String]) -> Vec<CheckResult> {
    if !policy.post_edit_check_allowed() || modified_paths.is_empty() {
        return Vec::new();
    }
    let config = policy.post_edit_check_config().clone();
    let root: PathBuf = policy.root_path().to_path_buf();
    let paths = modified_paths.to_vec();
    tokio::task::spawn_blocking(move || {
        let commands = plan_commands(&root, &paths);
        let mut results = Vec::new();
        for cmd in &commands {
            if let Some(result) =
                run_single_command(&root, cmd, config.timeout, config.max_diagnostics)
            {
                results.push(result);
            }
        }
        results
    })
    .await
    .unwrap_or_default()
}

impl Policy {
    pub fn enable_post_edit_checks(&mut self, config: PostEditCheckConfig) -> Result<()> {
        self.ensure_active()?;
        ensure!(
            matches!(self.mode, Mode::Agent) && self.shell.is_some(),
            "编辑后静态检查需要 Agent 模式且已启用 Shell 权限"
        );
        self.post_edit_checks = config;
        Ok(())
    }

    pub(crate) fn post_edit_check_allowed(&self) -> bool {
        self.post_edit_checks.enabled
            && matches!(self.mode, Mode::Agent)
            && self.shell.is_some()
            && self.ensure_active().is_ok()
    }

    pub(crate) fn post_edit_check_config(&self) -> &PostEditCheckConfig {
        &self.post_edit_checks
    }

    pub(crate) fn root_path(&self) -> &Path {
        &self.root
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn valid_code_has_zero_syntax_diagnostics() {
        let cases = [
            (
                "src/lib.rs",
                "pub fn add(a: i32, b: i32) -> i32 {\n    a + b\n}\n",
            ),
            (
                "main.go",
                "package main\n\nfunc add(a, b int) int {\n\treturn a + b\n}\n",
            ),
            ("app.py", "def add(a: int, b: int) -> int:\n    return a + b\n"),
            (
                "index.ts",
                "export function add(a: number, b: number): number {\n  return a + b;\n}\n",
            ),
            ("notes.txt", "unstructured plain text {{{{("),
        ];
        for (path, source) in cases {
            let diags = check_syntax(path, source);
            assert!(
                diags.is_empty(),
                "expected 0 diagnostics for valid {path}, got {diags:?}"
            );
        }
    }

    #[test]
    fn broken_rust_go_python_and_ts_report_precise_syntax_errors() {
        let cases = [
            (
                "src/lib.rs",
                "pub fn broken(a: i32) -> i32 {\n    let x = ;\n    a\n}\n",
                2usize,
            ),
            (
                "main.go",
                "package main\n\nfunc broken() {\n\tx := (1 +\n}\n",
                4usize,
            ),
            (
                "app.py",
                "def broken(x):\n    if x == 1\n        return x\n",
                2usize,
            ),
            (
                "index.ts",
                "export function broken(x: number) {\n  return (x + ;\n}\n",
                2usize,
            ),
        ];
        for (path, source, expected_line) in cases {
            let diags = check_syntax(path, source);
            assert!(!diags.is_empty(), "expected syntax diagnostics for {path}");
            assert!(
                diags.iter().any(|d| d.line == expected_line || d.line == expected_line + 1),
                "expected diagnostic near line {expected_line} for {path}, got {diags:?}"
            );
            assert!(diags.iter().all(|d| d.path == path && d.column >= 1));
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn post_edit_checks_strictly_respect_permissions() -> Result<()> {
        let root = tempfile::tempdir()?;
        let broken_py = root.path().join("broken.py");
        std::fs::write(&broken_py, "def broken(:\n    pass\n")?;

        // 1. Ask / Plan / Agent without shell cannot enable post-edit checks and never run commands.
        for mode in [Mode::Ask, Mode::Plan, Mode::Agent] {
            let mut policy = Policy::capture(mode, root.path(), &["broken.py".into()])?;
            assert!(
                policy
                    .enable_post_edit_checks(PostEditCheckConfig {
                        enabled: true,
                        ..Default::default()
                    })
                    .is_err()
            );
            assert!(!policy.post_edit_check_allowed());
            let results = run_checks(&policy, &["broken.py".into()]).await;
            assert!(results.is_empty());
        }

        // 2. Agent with shell enabled, but post-edit checks disabled by default -> does not run.
        let mut policy = Policy::capture(Mode::Agent, root.path(), &["broken.py".into()])?;
        policy.require_approval(|_, answer| {
            let _ = answer.send(true);
            Ok(())
        });
        policy.enable_shell()?;
        assert!(!policy.post_edit_check_allowed());
        assert!(run_checks(&policy, &["broken.py".into()]).await.is_empty());

        // 3. Explicitly enabled with Agent + Shell -> runs py_compile and returns compact diagnostic.
        policy.enable_post_edit_checks(PostEditCheckConfig {
            enabled: true,
            timeout: Duration::from_secs(5),
            max_diagnostics: 4,
        })?;
        assert!(policy.post_edit_check_allowed());
        let results = run_checks(&policy, &["broken.py".into()]).await;
        // python3 is standard on macOS/Linux; if present, assert structured failure diagnostic.
        if Command::new("python3").arg("--version").output().is_ok() {
            assert_eq!(results.len(), 1, "expected py_compile failure: {results:?}");
            assert_eq!(results[0].tool, "py_compile");
            assert_eq!(results[0].status, "failed");
            assert!(!results[0].diagnostics.is_empty());
        }

        // 4. Revoked policy never runs external commands.
        policy.revoke();
        assert!(!policy.post_edit_check_allowed());
        assert!(run_checks(&policy, &["broken.py".into()]).await.is_empty());
        Ok(())
    }
}
