mod edit;
mod history;
#[cfg(unix)]
mod target;
#[cfg(windows)]
mod windows;
#[cfg(windows)]
use windows as target;

use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::HashSet,
    fs::{self, File},
    io::{Read, Write},
    path::{Path, PathBuf},
    time::Duration,
};
#[cfg(unix)]
use std::os::unix::fs::{DirBuilderExt, MetadataExt};
use target::{Image, Target};
use uuid::Uuid;

const LIMIT: usize = 1 << 20;
const JOURNAL_LIMIT: usize = 32 * LIMIT;
const HEADER: usize = 65;

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Change {
    #[serde(default)]
    created: bool,
    #[serde(default)]
    deleted: bool,
    path: String,
    #[cfg(unix)]
    mode: u32,
    #[cfg(windows)]
    mode: Option<String>, // SDDL DACL; new files inherit from the destination directory.
    before: String,
    after: String,
}

impl Change {
    fn valid_mode(&self) -> bool {
        #[cfg(unix)]
        return self.mode <= 0o777;
        #[cfg(windows)]
        return self.mode.is_some() || self.created;
    }

    fn matches_mode(&self, image: &Image) -> bool {
        #[cfg(windows)]
        if self.mode.is_none() {
            return self.created;
        }
        self.mode == image.mode
    }

    fn side(&self, after: bool) -> Option<&str> {
        if after {
            (!self.deleted).then_some(&self.after)
        } else {
            (!self.created).then_some(&self.before)
        }
    }
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Step {
    Edit(edit::Edit),
    File(FileOp),
}
#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
enum FileOp {
    #[serde(rename = "create_file")]
    Create { path: String, content: String },
    #[serde(rename = "delete_file")]
    Delete { path: String },
    #[serde(rename = "rename_file")]
    Rename { path: String, to: String },
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EditValidationFailure {
    pub path: String,
    pub reason: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub kind: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub closest_line: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub match_count: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub match_lines: Option<Vec<usize>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub snippet: Option<String>,
    pub suggestion: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub convergence_hint: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub file_failures: Option<Vec<EditValidationFailure>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub syntax_diagnostics: Option<Vec<crate::tools::post_edit::SyntaxDiagnostic>>,
    #[serde(skip)]
    source: Option<anyhow::Error>,
}
impl EditValidationFailure {
    pub(crate) fn new(path: &str, reason: &'static str) -> Self {
        Self {
            path: path
                .chars()
                .filter(|ch| !ch.is_control())
                .take(256)
                .collect(),
            reason: reason.into(),
            kind: None,
            closest_line: None,
            match_count: None,
            match_lines: None,
            snippet: None,
            suggestion: "文件未写入。请先 read_file（或 read）核对最新内容、唯一原文和行锚点，再重试失败的分块。",
            convergence_hint: None,
            file_failures: None,
            syntax_diagnostics: None,
            source: None,
        }
    }
    fn precommit_syntax(diags: Vec<crate::tools::post_edit::SyntaxDiagnostic>) -> Self {
        let first_path = diags
            .first()
            .map(|d| d.path.as_str())
            .unwrap_or("事务组");
        let mut failure = Self::new(first_path, "预提交语法校验失败，整组修改未落盘");
        failure.kind = Some("precommit_syntax_error");
        failure.closest_line = diags.first().map(|d| d.line);
        failure.snippet = diags.first().map(|d| d.snippet.clone());
        failure.syntax_diagnostics = Some(diags);
        failure.suggestion = "整组文件均未写入（0 落盘）。请根据 syntaxDiagnostics 修复全部语法错误后再提交。";
        failure
    }
    fn batch_failure(mut failures: Vec<Self>) -> Self {
        if failures.len() == 1
            && let Some(single) = failures.pop()
        {
            return single;
        }
        let mut primary = failures[0].clone_shallow();
        primary.suggestion = "多文件事务组校验失败，所有文件均未写入（0 落盘）。请按 fileFailures 逐文件修复后再提交。";
        primary.file_failures = Some(failures);
        primary
    }
    fn clone_shallow(&self) -> Self {
        Self {
            path: self.path.clone(),
            reason: self.reason.clone(),
            kind: self.kind,
            closest_line: self.closest_line,
            match_count: self.match_count,
            match_lines: self.match_lines.clone(),
            snippet: self.snippet.clone(),
            suggestion: self.suggestion,
            convergence_hint: self.convergence_hint.clone(),
            file_failures: None,
            syntax_diagnostics: self.syntax_diagnostics.clone(),
            source: None,
        }
    }
    pub(crate) fn with_convergence_hint(&self, hint: String) -> Value {
        let mut val = serde_json::to_value(self).unwrap_or_else(|_| json!({"reason": self.reason}));
        if let Some(obj) = val.as_object_mut() {
            obj.insert("convergenceHint".into(), Value::String(hint));
        }
        val
    }
    fn version_drift(path: &str, current: &str, center_line: Option<usize>) -> Self {
        let mut failure = Self::new(path, "授权文件已变化");
        failure.kind = Some("version_drift");
        let lines: Vec<&str> = current.lines().collect();
        let center_zero = center_line
            .map(|ln| ln.saturating_sub(1))
            .unwrap_or(0)
            .min(lines.len().saturating_sub(1));
        failure.closest_line = Some(center_zero + 1);
        failure.snippet =
            edit::format_anchor_snippet(&lines, center_zero, edit::ANCHOR_SNIPPET_RADIUS);
        failure.suggestion = "文件未写入。目标文件版本已变化，请先 read_file（或 read）读取最新行号#哈希后再提交最小差量编辑。";
        failure
    }
    fn apply(path: &str, error: anyhow::Error) -> Self {
        let mut failure = Self::new(path, "编辑参数无效");
        if let Some(detail) = error.downcast_ref::<edit::EditError>() {
            failure.reason = detail.reason.clone();
            failure.kind = Some(detail.kind);
            failure.closest_line = detail.closest_line;
            failure.match_count = detail.match_count;
            failure.match_lines = detail.match_lines.clone();
            failure.snippet = detail.snippet.clone();
            if let Some(suggestion) = detail.suggestion {
                failure.suggestion = suggestion;
            }
            failure.source = Some(error);
            return failure;
        }
        let reason = error.to_string();
        if matches!(
            reason.as_str(),
            "需要 行号#哈希"
                | "行号从 1 开始"
                | "锚点超出文件范围"
                | "需要非空 old_str"
                | "需要 new_str"
                | "未找到原文"
                | "原文不唯一"
                | "替换结果超过文件限制"
                | "不能混用编辑模式"
                | "锚点操作数量须为 1–256"
                | "混合换行请使用精确替换"
                | "锚点范围倒置"
                | "锚点范围重叠"
                | "删除操作不接受 content"
                | "缺少 content"
                | "不支持单独的 CR"
        ) || reason
            .strip_prefix("第 ")
            .and_then(|text| text.strip_suffix(" 行锚点已失效"))
            .is_some_and(|number| number.parse::<usize>().is_ok())
        {
            failure.reason = reason;
        }
        failure.source = Some(error);
        failure
    }
}
impl std::fmt::Display for EditValidationFailure {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            formatter,
            "编辑 {} 失败：{}。{}",
            self.path, self.reason, self.suggestion
        )
    }
}
impl std::error::Error for EditValidationFailure {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        self.source.as_ref().map(|error| error.as_ref() as _)
    }
}

#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Debug)]
pub enum State {
    Applying,
    Applied,
    Undoing,
    Undone,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TransactionFailure {
    pub id: String,
    pub state: Option<State>,
    pub recovery_required: bool,
    #[serde(skip)]
    pub message: String,
}
impl std::fmt::Display for TransactionFailure {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            formatter,
            "{} · 事务 {} · {}",
            self.message,
            self.id,
            self.state.map_or_else(
                || "状态未知，请检查 txn list".to_owned(),
                |state| format!("{state:?}")
            )
        )
    }
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct FileDiffStat {
    path: String,
    added_lines: usize,
    removed_lines: usize,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Journal {
    #[serde(default)]
    created_dirs: Vec<(String, u64, u64)>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    checkpoint_id: Option<String>,
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    file_hashes: std::collections::BTreeMap<String, (String, String)>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    diff_stats: Vec<FileDiffStat>,
    workspace: String,
    state: State,
    changes: Vec<Change>,
}

pub struct Proposal {
    root: PathBuf,
    journal: Journal,
}

#[derive(Default)]
pub(crate) struct Staging {
    changes: Vec<Value>,
    bases: std::collections::BTreeMap<String, String>,
    bytes: usize,
}

impl Staging {
    pub fn pending(&self) -> bool {
        !self.changes.is_empty()
    }
    pub fn accept(
        &mut self,
        policy: &crate::tools::Policy,
        args: &Value,
    ) -> Result<Option<Proposal>> {
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Chunk {
            #[serde(default)]
            stage: bool,
            changes: Vec<Value>,
        }
        let size = serde_json::to_vec(args)?.len();
        ensure!(
            size <= crate::tools::EDIT_ARGUMENT_BYTES && self.bytes + size <= 2 * LIMIT,
            EditValidationFailure::new("分块", "编辑分块超过 128 KiB 或累计超过 2 MiB")
        );
        let chunk: Chunk = serde_json::from_value(args.clone())
            .context(EditValidationFailure::new("分块", "编辑分块格式错误"))?;
        ensure!(
            !chunk.stage || !chunk.changes.is_empty(),
            EditValidationFailure::new("分块", "暂存分块不能为空")
        );
        ensure!(
            chunk.changes.len() <= 16,
            EditValidationFailure::new("分块", "单次最多编辑 16 个文件")
        );
        let mut merged = self.changes.clone();
        for mut change in chunk.changes {
            let _: edit::Edit = serde_json::from_value(change.clone())
                .context(EditValidationFailure::new("分块", "编辑格式错误"))?;
            if let Some(previous) = merged
                .iter_mut()
                .find(|prior| prior["path"] == change["path"])
            {
                ensure!(
                    change.as_object().is_some_and(|fields| fields.len() == 2),
                    EditValidationFailure::new("分块", "不能混用编辑模式")
                );
                let edits = previous["edits"]
                    .as_array_mut()
                    .context(EditValidationFailure::new("分块", "同文件分块需使用锚点"))?;
                edits.append(
                    change["edits"]
                        .as_array_mut()
                        .context(EditValidationFailure::new("分块", "同文件分块需使用锚点"))?,
                );
            } else {
                merged.push(change);
            }
        }
        ensure!(
            (1..=16).contains(&merged.len()),
            EditValidationFailure::new("分块", "累计需要 1–16 个文件")
        );
        let proposal = policy.propose(&json!({"changes":merged}))?;
        let mut bases = self.bases.clone();
        for change in &proposal.journal.changes {
            let version = digest(change.before.as_bytes());
            ensure!(
                bases
                    .entry(change.path.clone())
                    .or_insert_with(|| version.clone())
                    == &version,
                EditValidationFailure::version_drift(
                    &change.path,
                    &change.before,
                    first_changed_line(&change.before, &change.after),
                )
            );
        }
        self.bases = bases;
        self.bytes += size;
        self.changes = merged;
        Ok((!chunk.stage).then_some(proposal))
    }
}

pub struct FilePreview {
    pub path: String,
    pub before: String,
    pub after: String,
}

pub struct Preview {
    pub summary: Value,
    pub files: Vec<FilePreview>,
}

impl Proposal {
    pub(crate) fn lifecycle(
        root: &Path,
        versions: &std::collections::BTreeMap<String, String>,
        calls: &[crate::tools::Call],
    ) -> Result<Self> {
        let root = root.canonicalize()?;
        let steps = calls
            .iter()
            .map(|call| {
                let mut args = call.arguments.clone();
                ensure!(
                    args.is_object() && args.get("op").is_none(),
                    "文件操作参数无效"
                );
                args["op"] = json!(call.name);
                Ok(Step::File(serde_json::from_value(args)?))
            })
            .collect::<Result<Vec<_>>>()?;
        let journal =
            Journal::from_steps(&root, digest(root.as_os_str().as_encoded_bytes()), steps)?;
        for change in &journal.changes {
            ensure!(
                change.created
                    || versions.get(&change.path) == Some(&digest(change.before.as_bytes())),
                "请先读取源文件，检查是否变化"
            );
        }
        journal.inspect(&root, false)?;
        Ok(Self { root, journal })
    }
    pub(crate) fn new_with_options(
        root: &Path,
        versions: &std::collections::BTreeMap<String, String>,
        arguments: &Value,
        strict_syntax: bool,
        checkpoint_id: Option<String>,
    ) -> Result<Self> {
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Request {
            changes: Vec<edit::Edit>,
        }
        let request: Request = serde_json::from_value(arguments.clone())
            .context(EditValidationFailure::new("提案", "编辑提案格式错误"))?;
        for change in &request.changes {
            ensure!(
                versions.contains_key(&change.path),
                EditValidationFailure::new(&change.path, "未读取或未授权编辑目标文件")
            );
            ensure!(
                change.is_exact() || change.is_anchored(),
                EditValidationFailure::new(&change.path, "模型提案仅支持唯一原文或锚点编辑")
            );
        }
        let root = root.canonicalize()?;
        let workspace = digest(root.as_os_str().as_encoded_bytes());
        let mut journal = Journal::from_edits(&root, workspace, request.changes)?;
        let mut drift_failures = Vec::new();
        for change in &journal.changes {
            if versions[&change.path] != digest(change.before.as_bytes()) {
                drift_failures.push(EditValidationFailure::version_drift(
                    &change.path,
                    &change.before,
                    first_changed_line(&change.before, &change.after),
                ));
            }
        }
        if !drift_failures.is_empty() {
            return Err(EditValidationFailure::batch_failure(drift_failures).into());
        }
        if strict_syntax {
            let buffers: Vec<(String, String)> = journal
                .changes
                .iter()
                .filter(|c| !c.deleted)
                .map(|c| (c.path.clone(), c.after.clone()))
                .collect();
            let syntax_diags = crate::tools::post_edit::check_syntax_batch(&buffers);
            if !syntax_diags.is_empty() {
                return Err(EditValidationFailure::precommit_syntax(syntax_diags).into());
            }
        }
        journal.checkpoint_id = checkpoint_id;
        Ok(Self { root, journal })
    }

    pub(crate) fn modified_files(&self) -> Vec<(String, String)> {
        self.journal
            .changes
            .iter()
            .filter(|change| !change.deleted)
            .map(|change| (change.path.clone(), change.after.clone()))
            .collect()
    }

    pub(crate) fn all_affected_paths(&self) -> Vec<String> {
        let mut paths: Vec<String> = self
            .journal
            .changes
            .iter()
            .map(|change| change.path.clone())
            .collect();
        paths.sort();
        paths.dedup();
        paths
    }

    pub fn review(&self, home: &Path, approval: Option<&str>) -> Result<Value> {
        let action = if approval.is_some() {
            "apply"
        } else {
            "preview"
        };
        execute_inner(
            &self.root,
            home,
            action,
            None,
            approval,
            Some(&self.journal),
            None,
        )
    }

    pub fn preview(&self, home: &Path) -> Result<Preview> {
        let mut files = Vec::new();
        let summary = execute_inner(
            &self.root,
            home,
            "preview",
            None,
            None,
            Some(&self.journal),
            Some(&mut files),
        )?;
        Ok(Preview { summary, files })
    }
}

fn digest(data: &[u8]) -> String {
    format!("{:x}", Sha256::digest(data))
}

fn first_changed_line(before: &str, after: &str) -> Option<usize> {
    let mut b_lines = before.lines();
    let mut a_lines = after.lines();
    let mut line_no = 1usize;
    loop {
        match (b_lines.next(), a_lines.next()) {
            (Some(b), Some(a)) if b == a => line_no += 1,
            (None, None) => return None,
            _ => return Some(line_no),
        }
    }
}

fn read_bytes(path: &Path, limit: usize) -> Result<Vec<u8>> {
    #[cfg(unix)]
    let file = {
        use rustix::fs::{Mode, OFlags, open};
        let file = File::from(open(
            path,
            OFlags::RDONLY | OFlags::CLOEXEC | OFlags::NOFOLLOW | OFlags::NONBLOCK,
            Mode::empty(),
        )?);
        ensure!(file.metadata()?.is_file(), "需要普通文件");
        file
    };
    #[cfg(windows)]
    let file = crate::windows_fs::read_file(path)?;
    let mut data = Vec::new();
    file.take((limit + 1) as u64).read_to_end(&mut data)?;
    ensure!(data.len() <= limit, "输入文件过大");
    Ok(data)
}

impl Journal {
    fn load(path: &Path) -> Result<Self> {
        Ok(Self::verified(path)?.0)
    }

    fn verified(path: &Path) -> Result<(Self, String)> {
        let data = read_bytes(path, JOURNAL_LIMIT + HEADER)?;
        let (checksum, payload) = data.split_at_checked(HEADER).context("事务日志不完整")?;
        let version = digest(payload);
        ensure!(
            checksum == format!("{version}\n").as_bytes(),
            "事务日志校验失败"
        );
        Ok((serde_json::from_slice(payload)?, version))
    }

    fn plan(root: &Path, workspace: String, input: &str) -> Result<Self> {
        let edits: Vec<Step> = serde_json::from_slice(&read_bytes(Path::new(input), 2 * LIMIT)?)?;
        #[cfg(windows)]
        let edits = {
            let mut edits = edits;
            let normalize = |path: &mut String| {
                if path.contains('\\') {
                    *path = path.replace('\\', "/");
                }
            };
            for step in &mut edits {
                match step {
                    Step::Edit(edit) => normalize(&mut edit.path),
                    Step::File(FileOp::Create { path, .. } | FileOp::Delete { path }) => {
                        normalize(path);
                    }
                    Step::File(FileOp::Rename { path, to }) => {
                        normalize(path);
                        normalize(to);
                    }
                }
            }
            edits
        };
        Self::from_steps(root, workspace, edits)
    }

    fn from_edits(root: &Path, workspace: String, edits: Vec<edit::Edit>) -> Result<Self> {
        Self::from_steps(root, workspace, edits.into_iter().map(Step::Edit).collect())
    }
    fn from_steps(root: &Path, workspace: String, edits: Vec<Step>) -> Result<Self> {
        ensure!((1..=16).contains(&edits.len()), "每次事务需要 1–16 个文件");
        let mut changes = Vec::new();
        let mut failures = Vec::new();
        for step in edits {
            let edit = match step {
                Step::Edit(edit) => edit,
                Step::File(FileOp::Create { path, content }) => {
                    changes.push(Change {
                        created: true,
                        deleted: false,
                        path,
                        #[cfg(unix)]
                        mode: 0o644,
                        #[cfg(windows)]
                        mode: None,
                        before: String::new(),
                        after: content,
                    });
                    continue;
                }
                Step::File(op) => {
                    let (path, to) = match op {
                        FileOp::Delete { path } => (path, None),
                        FileOp::Rename { path, to } => (path, Some(to)),
                        _ => unreachable!(),
                    };
                    let image = Target::open(root, &path)?.read()?;
                    if let Some(to) = to {
                        changes.push(Change {
                            created: true,
                            deleted: false,
                            path: to,
                            #[cfg(unix)]
                            mode: image.mode,
                            #[cfg(windows)]
                            mode: image.mode.clone(),
                            before: String::new(),
                            after: image.text.clone(),
                        });
                    }
                    changes.push(Change {
                        created: false,
                        deleted: true,
                        path,
                        mode: image.mode,
                        before: image.text,
                        after: String::new(),
                    });
                    continue;
                }
            };
            let image = Target::open(root, &edit.path)?.read()?;
            let after = match edit.apply(&image.text) {
                Ok(text) => text,
                Err(error) => {
                    failures.push(EditValidationFailure::apply(&edit.path, error));
                    continue;
                }
            };
            if after == image.text || after.len() > LIMIT || after.contains('\0') {
                failures.push(EditValidationFailure::new(
                    &edit.path,
                    "结果无变化、包含 NUL 或超过 1 MiB",
                ));
                continue;
            }
            changes.push(Change {
                created: false,
                deleted: false,
                path: edit.path,
                mode: image.mode,
                before: image.text,
                after,
            });
        }
        if !failures.is_empty() {
            return Err(EditValidationFailure::batch_failure(failures).into());
        }
        let mut file_hashes = std::collections::BTreeMap::new();
        let mut diff_stats = Vec::with_capacity(changes.len());
        for change in &changes {
            file_hashes.insert(
                change.path.clone(),
                (
                    digest(change.before.as_bytes()),
                    digest(change.after.as_bytes()),
                ),
            );
            let diff = similar::TextDiff::configure()
                .timeout(Duration::from_millis(200))
                .diff_lines(change.before.as_str(), change.after.as_str());
            let mut added_lines = 0usize;
            let mut removed_lines = 0usize;
            for op in diff.iter_all_changes() {
                match op.tag() {
                    similar::ChangeTag::Insert => added_lines += 1,
                    similar::ChangeTag::Delete => removed_lines += 1,
                    similar::ChangeTag::Equal => {}
                }
            }
            diff_stats.push(FileDiffStat {
                path: change.path.clone(),
                added_lines,
                removed_lines,
            });
        }
        Ok(Self {
            created_dirs: Vec::new(),
            checkpoint_id: None,
            file_hashes,
            diff_stats,
            workspace,
            state: State::Undone,
            changes,
        })
    }

    fn save(&self, path: &Path) -> Result<()> {
        let dir = path.parent().context("缺少日志目录")?;
        let data = serde_json::to_vec(self)?;
        ensure!(data.len() <= JOURNAL_LIMIT, "事务日志超过 32 MiB");
        let mut temp = tempfile::NamedTempFile::new_in(dir)?;
        writeln!(temp, "{}", digest(&data))?;
        temp.write_all(&data)?;
        temp.as_file().sync_all()?;
        temp.persist(path)?;
        #[cfg(unix)]
        File::open(dir)?.sync_all()?;
        Ok(())
    }

    fn inspect(&self, root: &Path, recovery: bool) -> Result<Vec<Option<Image>>> {
        ensure!((1..=16).contains(&self.changes.len()), "事务文件数量无效");
        let mut identities = HashSet::new();
        let mut paths = HashSet::new();
        let mut images = Vec::new();
        let mut conflicts = Vec::new();
        for change in &self.changes {
            #[cfg(unix)]
            let key = &change.path;
            #[cfg(windows)]
            let key = change.path.to_uppercase();
            ensure!(
                change.side(false) != change.side(true) && change.valid_mode() && paths.insert(key),
                "{} 没有变化或路径重复",
                change.path
            );
            ensure!(
                [&change.before, &change.after]
                    .iter()
                    .all(|text| text.len() <= LIMIT && !text.contains('\0')),
                "无效的文本或结果超过 1 MiB"
            );
            let image = Target::current(root, &change.path)?;
            if let Some(live) = &image {
                ensure!(identities.insert(live.identity), "同一文件不能重复编辑");
            }
            let text = image.as_ref().map(|live| live.text.as_str());
            let expected = change.side(self.state == State::Applied);
            let valid = if recovery {
                text == change.side(true) || text == change.side(false)
            } else {
                text == expected
            };
            if !valid || image.as_ref().is_some_and(|live| !change.matches_mode(live)) {
                conflicts.push(change.path.clone());
            }
            images.push(image);
        }
        ensure!(
            conflicts.is_empty(),
            "冲突文件 [{}] 内容或权限冲突，未覆盖外部修改",
            conflicts.join(", ")
        );
        Ok(images)
    }

    fn clean_dirs(&mut self, root: &Path) {
        for (path, dev, ino) in self.created_dirs.drain(..).rev() {
            let _ = Target::remove_empty(root, &path, dev, ino);
        }
    }
    fn restore(&mut self, root: &Path, path: &Path, count: usize) -> Result<()> {
        let forward = self.state == State::Undoing;
        for change in self.changes[..count].iter().rev() {
            let image = Target::current(root, &change.path)?;
            let text = image.as_ref().map(|live| live.text.as_str());
            ensure!(
                image.as_ref().is_none_or(|live| change.matches_mode(live))
                    && (text == change.side(false) || text == change.side(true)),
                "恢复时发现外部修改：{}",
                change.path
            );
            let original = change.side(forward);
            if text != original {
                if text.is_none() {
                    Target::resolve(root, &change.path, Some(&mut self.created_dirs))?;
                }
                Target::put(
                    root,
                    &change.path,
                    image.as_ref(),
                    original,
                    &change.mode,
                    &mut false,
                )?;
            }
        }
        if !forward {
            self.clean_dirs(root);
        }
        self.state = if forward {
            State::Applied
        } else {
            State::Undone
        };
        self.save(path)
    }

    fn commit(
        &mut self,
        root: &Path,
        path: &Path,
        images: &[Option<Image>],
        forward: bool,
    ) -> Result<()> {
        self.state = if forward {
            State::Applying
        } else {
            State::Undoing
        };
        self.save(path)?;
        for (index, image) in images.iter().enumerate() {
            let mut swapped = false;
            let result = (|| -> Result<()> {
                let change = &self.changes[index];
                if image.is_none() {
                    let previous = self.created_dirs.len();
                    Target::resolve(root, &change.path, Some(&mut self.created_dirs))?;
                    if previous != self.created_dirs.len() {
                        self.save(path)?;
                    }
                }
                let result = Target::put(
                    root,
                    &change.path,
                    image.as_ref(),
                    change.side(forward),
                    &change.mode,
                    &mut swapped,
                );
                #[cfg(unix)]
                result?;
                #[cfg(windows)]
                if let Some(inherited) = result? {
                    self.changes[index].mode = Some(inherited);
                }
                Ok(())
            })();
            if let Err(error) = result {
                self.restore(root, path, index + usize::from(swapped))
                    .with_context(|| {
                        format!("提交失败：{error:#}；自动恢复未完成，请检查 txn list")
                    })?;
                return Err(error.context("提交失败，已回滚"));
            }
            #[cfg(test)]
            if index == 0 {
                tests::pause_after_exchange();
            }
        }
        if !forward {
            self.clean_dirs(root);
        }
        self.state = if forward {
            State::Applied
        } else {
            State::Undone
        };
        self.save(path).context("最终状态写入失败，请检查 txn list")
    }
}

fn directory(root: &Path, home: &Path, workspace: &str) -> Result<PathBuf> {
    let mut ancestor = home.canonicalize();
    if ancestor.is_err() {
        let absolute = std::path::absolute(home)?;
        ensure!(
            !absolute
                .components()
                .any(|part| part == std::path::Component::ParentDir),
            "事务目录不能包含 .."
        );
        for parent in absolute.ancestors().skip(1) {
            ancestor = parent.canonicalize();
            if ancestor.is_ok() {
                break;
            }
        }
    }
    ensure!(
        !ancestor?.starts_with(root),
        "事务存储 DIMO_CODE_HOME 必须位于工作区外"
    );
    let mut builder = fs::DirBuilder::new();
    #[cfg(unix)]
    builder.mode(0o700);
    builder.recursive(true).create(home)?;
    let home = home.canonicalize()?;
    ensure!(
        !home.starts_with(root),
        "事务存储 DIMO_CODE_HOME 必须位于工作区外"
    );
    let dir = home.join(format!(".transactions-v1-{workspace}"));
    #[cfg(unix)]
    {
        match builder.recursive(false).create(&dir) {
            Err(error) if error.kind() != std::io::ErrorKind::AlreadyExists => {
                return Err(error.into());
            }
            _ => {}
        }
        let meta = dir.symlink_metadata()?;
        ensure!(
            meta.is_dir() && meta.mode() & 0o077 == 0,
            "事务目录必须是私有目录"
        );
    }
    #[cfg(windows)]
    crate::windows_fs::create_private_dir(&dir)?;
    Ok(dir)
}

fn lock_file(dir: &Path) -> Result<File> {
    #[cfg(unix)]
    return Ok(File::open(dir)?);
    #[cfg(windows)]
    return windows::lock_file(dir);
}

pub fn execute(
    root: &Path,
    home: &Path,
    action: &str,
    input: Option<&str>,
    approval: Option<&str>,
) -> Result<Value> {
    execute_inner(root, home, action, input, approval, None, None)
}

pub fn preview(root: &Path, home: &Path, action: &str, input: &str) -> Result<Preview> {
    let mut files = Vec::new();
    let summary = execute_inner(
        root,
        home,
        action,
        Some(input),
        None,
        None,
        Some(&mut files),
    )?;
    Ok(Preview { summary, files })
}

fn execute_inner(
    root: &Path,
    home: &Path,
    action: &str,
    input: Option<&str>,
    approval: Option<&str>,
    proposal: Option<&Journal>,
    mut files: Option<&mut Vec<FilePreview>>,
) -> Result<Value> {
    let root = root.canonicalize()?;
    ensure!(root.parent().is_some(), "不能修改系统根目录");
    let workspace = digest(root.as_os_str().as_encoded_bytes());
    let fresh = matches!(action, "preview" | "apply");
    let recovery = action == "recover";
    struct LockGuard(File);
    impl Drop for LockGuard {
        fn drop(&mut self) {
            let _ = self.0.unlock();
        }
    }
    let dir = directory(&root, home, &workspace)?;
    #[cfg(windows)]
    let _directory = crate::windows_fs::check_private_dir(&dir)?;
    let lock = lock_file(&dir)?;
    lock.try_lock().context("工作区已有事务执行中")?;
    let _lock_guard = LockGuard(lock);
    let history = history::History::scan(&dir, &workspace)?;
    if action == "list" {
        ensure!(approval.is_none() && input.is_none(), "list 无需参数");
        return Ok(history.summary());
    }
    history.check_pending(if recovery { input } else { None })?;
    if action == "prune" {
        let keep = input
            .context("请指定保留的最新事务数量")?
            .parse::<usize>()?;
        return history.prune(&dir, &workspace, keep, approval);
    }
    let input = || input.context("需要编辑计划路径或事务 ID");
    let id = if fresh {
        Uuid::new_v4()
    } else {
        Uuid::parse_str(input()?)?
    };
    let path = dir.join(format!("{id}.txn"));
    let mut journal = if fresh {
        let plan = if let Some(plan) = proposal {
            ensure!(plan.workspace == workspace, "提案工作区已变化");
            plan.clone()
        } else {
            Journal::plan(&root, workspace, input()?)?
        };
        let bytes = serde_json::to_vec(&plan)?.len() + plan.state.headroom();
        ensure!(bytes <= JOURNAL_LIMIT, "事务日志超过 32 MiB");
        history.reserve(bytes + HEADER)?;
        plan
    } else {
        ensure!(history.contains(input()?), "事务不存在");
        Journal::load(&path)?
    };
    let forward = match (action, journal.state) {
        ("preview" | "apply" | "redo", State::Undone) | ("recover", State::Undoing) => true,
        ("undo", State::Applied) | ("recover", State::Applying) => false,
        _ => bail!("事务当前状态不允许该操作"),
    };
    let images = journal.inspect(&root, recovery)?;
    let operation = if fresh { "apply" } else { action };
    let identities: Vec<_> = images
        .iter()
        .map(|entry| {
            entry
                .as_ref()
                .map(|image| (image.identity, digest(image.text.as_bytes())))
        })
        .collect();
    let token = digest(&serde_json::to_vec(&(
        operation,
        (!fresh).then_some(id.to_string()),
        &journal,
        identities,
    ))?);
    if approval.is_none() {
        ensure!(
            action != "apply",
            "请先执行 txn preview，再用 --approve 指定摘要"
        );
        let mut diffs = Vec::new();
        for (change, image) in journal.changes.iter().zip(&images) {
            let current = image.as_ref().map_or("", |live| live.text.as_str());
            let next = if forward {
                &change.after
            } else {
                &change.before
            };
            if let Some(previews) = &mut files {
                previews.push(FilePreview {
                    path: change.path.clone(),
                    before: current.to_owned(),
                    after: next.clone(),
                });
            }
            let diff = similar::TextDiff::configure()
                .timeout(Duration::from_millis(500))
                .diff_lines(current, next.as_str());
            let from = if image.is_none() {
                "/dev/null".into()
            } else {
                format!("a/{}", change.path)
            };
            let to = if change.side(forward).is_none() {
                "/dev/null".into()
            } else {
                format!("b/{}", change.path)
            };
            let mut patch = diff.unified_diff().header(&from, &to).to_string();
            if patch.is_empty() && image.is_none() != change.side(forward).is_none() {
                patch = format!("--- {from}\n+++ {to}\n");
            }
            diffs.push(patch);
        }
        let precommit_buffers: Vec<(String, String)> = if forward {
            journal
                .changes
                .iter()
                .filter(|c| !c.deleted)
                .map(|c| (c.path.clone(), c.after.clone()))
                .collect()
        } else {
            Vec::new()
        };
        let syntax_diagnostics = crate::tools::post_edit::check_syntax_batch(&precommit_buffers);
        let files_list: Vec<&str> = journal.changes.iter().map(|c| c.path.as_str()).collect();
        return Ok(json!({
            "operation": operation,
            "approval": token,
            "diffs": diffs,
            "filesList": files_list,
            "fileHashes": journal.file_hashes,
            "diffStats": journal.diff_stats,
            "checkpointId": journal.checkpoint_id,
            "syntaxDiagnostics": syntax_diagnostics,
        }));
    }
    ensure!(
        action != "preview" && approval == Some(&token),
        "审批摘要失效，请重新预览"
    );
    let result = if recovery {
        journal.restore(&root, &path, images.len())
    } else {
        journal.commit(&root, &path, &images, forward)
    };
    result.map_err(|error| {
        let state = Journal::load(&path).ok().map(|saved| saved.state);
        let message = format!("{error:#}");
        error.context(TransactionFailure {
            id: id.to_string(),
            state,
            recovery_required: matches!(state, Some(State::Applying | State::Undoing)),
            message,
        })
    })?;
    let files_list: Vec<&str> = journal.changes.iter().map(|c| c.path.as_str()).collect();
    Ok(json!({
        "id": id.to_string(),
        "state": journal.state,
        "files": images.len(),
        "filesList": files_list,
        "fileHashes": journal.file_hashes,
        "diffStats": journal.diff_stats,
        "checkpointId": journal.checkpoint_id,
    }))
}

#[cfg(test)]
mod tests;
