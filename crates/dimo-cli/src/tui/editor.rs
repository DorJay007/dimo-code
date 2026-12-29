use anyhow::{Context, Result, ensure};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use std::{
    fs::{self, OpenOptions},
    io::Write,
    path::{Path, PathBuf},
    process::Command,
    sync::atomic::{AtomicU64, Ordering},
};
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

use super::{clean, telemetry_adapter::format_bytes};

pub(super) const PASTE_FOLD_MAX_LINES: usize = 8;
pub(super) const PASTE_FOLD_MAX_CHARS: usize = 400;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct PastedChunk {
    pub id: usize,
    pub token: String,
    pub content: String,
    pub lines: usize,
    pub bytes: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct ImageAttachment {
    pub path: PathBuf,
    pub display: String,
    pub bytes: u64,
}

#[derive(Default)]
pub(super) struct Editor {
    pub text: String,
    pub cursor: usize,
    pub history: Vec<String>,
    pub pastes: Vec<PastedChunk>,
    pub attachments: Vec<ImageAttachment>,
    next_paste_id: usize,
    browsing: Option<usize>,
    draft: String,
    preferred_col: Option<usize>,
}

pub(super) fn rows(text: &str, width: usize) -> Vec<(usize, &str)> {
    let width = width.max(1);
    let mut result = Vec::new();
    let mut start = 0;
    let mut column = 0;
    for (index, cluster) in text.grapheme_indices(true) {
        let size = cluster.width();
        if cluster == "\n" || (column > 0 && column + size > width) {
            result.push((start, &text[start..index]));
            start = index;
            column = 0;
        }
        if cluster == "\n" {
            start += 1;
        } else {
            column += size;
        }
    }
    result.push((start, &text[start..]));
    result
}

impl Editor {
    pub fn insert(&mut self, text: &str) {
        let text = clean(text);
        self.text.insert_str(self.cursor, &text);
        self.cursor += text.len();
        self.align();
        self.browsing = None;
        self.preferred_col = None;
    }

    /// Handles `Event::Paste`: detects local image paths (`.png`/`.jpg`/`.jpeg`/`.webp`)
    /// as lightweight attachment badges, folds large pastes (>8 lines or >400 chars) into
    /// a compact inline badge, and inserts short pastes verbatim.
    pub fn paste(&mut self, raw: &str, cwd: &Path) -> Option<String> {
        let cleaned = clean(raw);
        let trimmed = cleaned.trim();

        // Single dragged/pasted local image path -> attach as lightweight badge directly!
        if !trimmed.contains('\n')
            && let Some(att) = resolve_image_path(trimmed, cwd)
        {
            let msg = self.add_attachment(att);
            return Some(msg);
        }

        // Scan pasted text for any embedded local image paths too.
        self.scan_image_paths_in(&cleaned, cwd);

        let line_count = cleaned.split('\n').count();
        let char_count = cleaned.chars().count();
        if line_count > PASTE_FOLD_MAX_LINES || char_count > PASTE_FOLD_MAX_CHARS {
            self.next_paste_id += 1;
            let id = self.next_paste_id;
            let bytes = cleaned.len();
            let size = format_bytes(bytes as u64);
            let token = if id == 1 && !self.text.contains("[已粘贴 ") {
                format!("[已粘贴 {line_count} 行 · {size}]")
            } else {
                format!("[已粘贴 #{id} · {line_count} 行 · {size}]")
            };
            self.pastes.push(PastedChunk {
                id,
                token: token.clone(),
                content: cleaned,
                lines: line_count,
                bytes,
            });
            self.text.insert_str(self.cursor, &token);
            self.cursor += token.len();
            self.align();
            self.browsing = None;
            self.preferred_col = None;
            return Some(format!("已折叠粘贴内容（{line_count} 行 · {size}），发送时自动展开"));
        }

        self.insert(&cleaned);
        None
    }

    pub fn scan_image_paths_in(&mut self, text: &str, cwd: &Path) {
        // A selected @path can contain spaces. Never reinterpret part of it as
        // an independent local image attachment. Explicit image pastes still work.
        if text.split_whitespace().any(|word| word.starts_with('@')) {
            return;
        }
        for candidate in extract_path_candidates(text) {
            if let Some(att) = resolve_image_path(candidate, cwd) {
                let _ = self.add_attachment(att);
            }
        }
    }

    pub fn add_attachment(&mut self, att: ImageAttachment) -> String {
        if let Some(existing) = self.attachments.iter().find(|a| a.path == att.path) {
            return format!("已附加图片 {}", existing.display);
        }
        let label = format!("已附加本地图片 {} ({})", att.display, format_bytes(att.bytes));
        self.attachments.push(att);
        label
    }

    /// Returns the expanded prompt text (substituting any folded paste badges with full text)
    /// without clearing the editor.
    pub fn expanded_text(&self) -> String {
        let mut out = self.text.clone();
        for chunk in &self.pastes {
            if out.contains(&chunk.token) {
                out = out.replacen(&chunk.token, &chunk.content, 1);
            }
        }
        out
    }

    /// Returns active `@query` mention before cursor as `(at_byte_index, query_slice)` if cursor
    /// is inside a fresh `@...` token at start of input or preceded by whitespace.
    pub fn active_at_mention(&self) -> Option<(usize, &str)> {
        let before = &self.text[..self.cursor];
        let at_pos = before.rfind('@')?;
        if at_pos > 0 {
            let prev = before[..at_pos].chars().next_back()?;
            if !prev.is_whitespace() {
                return None;
            }
        }
        let query = &before[at_pos + 1..];
        if query.chars().any(char::is_whitespace) {
            return None;
        }
        Some((at_pos, query))
    }

    /// Replaces the active `@query` range (`at_pos..cursor`) with `@<rel_path> `.
    pub fn complete_at_mention(&mut self, at_pos: usize, rel_path: &str) {
        if at_pos <= self.cursor && self.cursor <= self.text.len() {
            let replacement = format!("@{rel_path} ");
            self.text.replace_range(at_pos..self.cursor, &replacement);
            self.cursor = at_pos + replacement.len();
            self.align();
            self.browsing = None;
            self.preferred_col = None;
        }
    }

    pub fn set_text(&mut self, text: String) {
        self.text = clean(&text);
        self.cursor = self.text.len();
        self.pastes.clear();
        self.browsing = None;
        self.preferred_col = None;
    }

    /// Removes a folded paste badge atomically if backspace/delete lands on it.
    fn try_delete_paste_token(&mut self, is_backspace: bool) -> bool {
        let pos = self.cursor;
        let hit = self.pastes.iter().position(|chunk| {
            if let Some(start) = self.text.find(&chunk.token) {
                let end = start + chunk.token.len();
                if is_backspace {
                    pos > start && pos <= end
                } else {
                    pos >= start && pos < end
                }
            } else {
                false
            }
        });
        if let Some(idx) = hit {
            let token = self.pastes.remove(idx).token;
            if let Some(start) = self.text.find(&token) {
                self.text.replace_range(start..start + token.len(), "");
                self.cursor = start;
                self.align();
                self.browsing = None;
                self.preferred_col = None;
                return true;
            }
        }
        false
    }

    fn align(&mut self) {
        if self.cursor >= self.text.len() {
            self.cursor = self.text.len();
            return;
        }
        self.cursor = self
            .text
            .grapheme_indices(true)
            .map(|(index, _)| index)
            .find(|index| *index >= self.cursor)
            .unwrap_or(self.text.len());
    }

    fn previous(&self) -> usize {
        self.text[..self.cursor]
            .grapheme_indices(true)
            .next_back()
            .map_or(0, |(index, _)| index)
    }

    fn next(&self) -> usize {
        self.cursor
            + self.text[self.cursor..]
                .graphemes(true)
                .next()
                .map_or(0, str::len)
    }

    fn prev_word(&self) -> usize {
        let slice = &self.text[..self.cursor];
        let mut iter = slice.grapheme_indices(true).rev().peekable();
        while let Some(&(_, g)) = iter.peek() {
            if g.chars().all(char::is_whitespace) {
                iter.next();
            } else {
                break;
            }
        }
        let mut target = 0;
        for (idx, g) in iter {
            if g.chars().all(char::is_whitespace) {
                target = idx + g.len();
                break;
            }
            target = idx;
        }
        target
    }

    fn next_word(&self) -> usize {
        let slice = &self.text[self.cursor..];
        let mut iter = slice.grapheme_indices(true).peekable();
        while let Some(&(_, g)) = iter.peek() {
            if !g.chars().all(char::is_whitespace) {
                iter.next();
            } else {
                break;
            }
        }
        while let Some(&(idx, g)) = iter.peek() {
            if g.chars().all(char::is_whitespace) {
                iter.next();
            } else {
                return self.cursor + idx;
            }
        }
        self.text.len()
    }

    fn line_start(&self) -> usize {
        self.text[..self.cursor]
            .rfind('\n')
            .map_or(0, |pos| pos + 1)
    }

    fn line_end(&self) -> usize {
        self.text[self.cursor..]
            .find('\n')
            .map_or(self.text.len(), |rel| self.cursor + rel)
    }

    fn move_vertical(&mut self, down: bool, width: usize) -> bool {
        let visual = rows(&self.text, width);
        if visual.len() <= 1 {
            return false;
        }
        let cur_row = visual
            .partition_point(|(offset, _)| *offset <= self.cursor)
            .saturating_sub(1);
        let target_row = if down {
            if cur_row + 1 >= visual.len() {
                return false;
            }
            cur_row + 1
        } else {
            if cur_row == 0 {
                return false;
            }
            cur_row - 1
        };

        let cur_col = self.text[visual[cur_row].0..self.cursor].width();
        let wanted = *self.preferred_col.get_or_insert(cur_col);
        let (row_start, row_text) = visual[target_row];
        let mut col = 0usize;
        let mut offset = row_text.len();
        for (idx, g) in row_text.grapheme_indices(true) {
            let gw = g.width();
            if col + gw > wanted {
                offset = idx;
                break;
            }
            col += gw;
            if col == wanted {
                offset = idx + g.len();
                break;
            }
        }
        self.cursor = row_start + offset;
        self.align();
        true
    }

    fn browse(&mut self, older: bool) {
        if self.history.is_empty() || (!older && self.browsing.is_none()) {
            return;
        }
        if self.browsing.is_none() {
            self.draft.clone_from(&self.text);
        }
        let current = self.browsing.unwrap_or(self.history.len());
        let index = if older {
            current.saturating_sub(1)
        } else {
            current + 1
        };
        self.browsing = (index < self.history.len()).then_some(index);
        self.text
            .clone_from(self.history.get(index).unwrap_or(&self.draft));
        self.cursor = self.text.len();
        self.preferred_col = None;
    }

    pub fn take(&mut self) -> String {
        let (expanded, _) = self.take_with_attachments();
        expanded
    }

    pub fn take_with_attachments(&mut self) -> (String, Vec<ImageAttachment>) {
        let expanded = self.expanded_text();
        let attachments = std::mem::take(&mut self.attachments);
        self.pastes.clear();
        self.text.clear();
        self.cursor = 0;
        self.browsing = None;
        self.draft.clear();
        self.preferred_col = None;
        (expanded, attachments)
    }

    pub fn has_submittable_content(&self) -> bool {
        !self.text.trim().is_empty() || !self.attachments.is_empty()
    }

    #[cfg(test)]
    pub fn key(&mut self, key: KeyEvent) {
        self.key_with_width(key, usize::MAX);
    }

    pub fn key_with_width(&mut self, key: KeyEvent, width: usize) {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let alt = key.modifiers.contains(KeyModifiers::ALT);
        match key.code {
            KeyCode::Left if ctrl || alt => {
                self.cursor = self.prev_word();
                self.preferred_col = None;
            }
            KeyCode::Right if ctrl || alt => {
                self.cursor = self.next_word();
                self.preferred_col = None;
            }
            KeyCode::Left => {
                self.cursor = self.previous();
                self.preferred_col = None;
            }
            KeyCode::Right => {
                self.cursor = self.next();
                self.preferred_col = None;
            }
            KeyCode::Home | KeyCode::Char('a') if ctrl || key.code == KeyCode::Home => {
                self.cursor = self.line_start();
                self.preferred_col = None;
            }
            KeyCode::End | KeyCode::Char('e') if ctrl || key.code == KeyCode::End => {
                self.cursor = self.line_end();
                self.preferred_col = None;
            }
            KeyCode::Up => {
                if !self.move_vertical(false, width) {
                    self.browse(true);
                }
            }
            KeyCode::Down => {
                if !self.move_vertical(true, width) {
                    self.browse(false);
                }
            }
            KeyCode::Backspace | KeyCode::Delete => {
                let is_bs = key.code == KeyCode::Backspace;
                if self.try_delete_paste_token(is_bs) {
                    return;
                }
                if is_bs && self.text.is_empty() && !self.attachments.is_empty() {
                    self.attachments.pop();
                    return;
                }
                let (start, end) = if is_bs {
                    (self.previous(), self.cursor)
                } else {
                    (self.cursor, self.next())
                };
                self.text.replace_range(start..end, "");
                self.cursor = start;
                self.align();
                self.browsing = None;
                self.preferred_col = None;
            }
            KeyCode::Char('w') if ctrl => {
                let start = self.prev_word();
                self.text.replace_range(start..self.cursor, "");
                self.cursor = start;
                self.align();
                self.browsing = None;
                self.preferred_col = None;
            }
            KeyCode::Char('k') if ctrl => {
                let end = self.line_end();
                let remove_end = if end == self.cursor && end < self.text.len() {
                    end + 1
                } else {
                    end
                };
                self.text.replace_range(self.cursor..remove_end, "");
                self.browsing = None;
                self.preferred_col = None;
            }
            KeyCode::Char('u') if ctrl => {
                self.take();
            }
            KeyCode::Char('j') if ctrl => self.insert("\n"),
            KeyCode::Enter => self.insert("\n"),
            KeyCode::Char(character) if !ctrl && !alt => {
                self.insert(&character.to_string())
            }
            _ => {}
        }
    }
}

fn is_image_ext(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|ext| matches!(ext.to_ascii_lowercase().as_str(), "png" | "jpg" | "jpeg" | "webp"))
}

fn unescape_shell_path(raw: &str) -> String {
    let trimmed = raw.trim();
    if (trimmed.starts_with('\'') && trimmed.ends_with('\'') && trimmed.len() >= 2)
        || (trimmed.starts_with('"') && trimmed.ends_with('"') && trimmed.len() >= 2)
    {
        return trimmed[1..trimmed.len() - 1].to_owned();
    }
    if cfg!(windows) {
        // Native paths use backslashes as separators, not shell escapes.
        return trimmed.replace("\\ ", " ");
    }
    let mut out = String::with_capacity(trimmed.len());
    let mut chars = trimmed.chars();
    while let Some(c) = chars.next() {
        if c == '\\'
            && let Some(next) = chars.next()
        {
            out.push(next);
        } else {
            out.push(c);
        }
    }
    out
}

pub(super) fn resolve_image_path(raw: &str, cwd: &Path) -> Option<ImageAttachment> {
    let cleaned = unescape_shell_path(raw);
    if cleaned.is_empty() || cleaned.starts_with('@') || cleaned.contains('\n') {
        return None;
    }
    let candidate = if let Some(rest) = cleaned.strip_prefix("~/") {
        std::env::home_dir()?.join(rest)
    } else {
        let p = PathBuf::from(&cleaned);
        if p.is_absolute() { p } else { cwd.join(p) }
    };
    if !is_image_ext(&candidate) {
        return None;
    }
    let meta = fs::metadata(&candidate).ok()?;
    if !meta.is_file() {
        return None;
    }
    let display = candidate
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| cleaned.clone());
    Some(ImageAttachment {
        path: candidate,
        display,
        bytes: meta.len(),
    })
}

fn extract_path_candidates(text: &str) -> Vec<&str> {
    text.split_whitespace()
        .map(|tok| tok.trim_matches(|c: char| matches!(c, ',' | ';' | '(' | ')' | '[' | ']' | '<' | '>')))
        .filter(|tok| {
            let lower = tok.to_ascii_lowercase();
            lower.ends_with(".png")
                || lower.ends_with(".jpg")
                || lower.ends_with(".jpeg")
                || lower.ends_with(".webp")
                || lower.ends_with(".png'")
                || lower.ends_with(".png\"")
                || lower.ends_with(".jpg'")
                || lower.ends_with(".jpg\"")
                || lower.ends_with(".jpeg'")
                || lower.ends_with(".jpeg\"")
                || lower.ends_with(".webp'")
                || lower.ends_with(".webp\"")
        })
        .collect()
}

/// Resolves the user's preferred external editor (`$VISUAL` > `$EDITOR` > platform default).
pub(super) fn resolve_editor_command() -> String {
    for key in ["VISUAL", "EDITOR"] {
        if let Ok(val) = std::env::var(key) {
            let trimmed = val.trim();
            if !trimmed.is_empty() {
                return trimmed.to_owned();
            }
        }
    }
    if cfg!(windows) {
        "notepad".to_owned()
    } else {
        "vi".to_owned()
    }
}

pub(super) fn parse_editor_command(cmd: &str) -> Vec<String> {
    let mut parts = Vec::new();
    let mut current = String::new();
    let mut quote: Option<char> = None;
    let mut chars = cmd.chars().peekable();
    while let Some(c) = chars.next() {
        match quote {
            Some(q) if c == q => quote = None,
            Some(_) => current.push(c),
            None if c == '"' || c == '\'' => quote = Some(c),
            None if c == '\\' && !cfg!(windows) => {
                if let Some(next) = chars.next() {
                    current.push(next);
                }
            }
            None if c.is_whitespace() => {
                if !current.is_empty() {
                    parts.push(std::mem::take(&mut current));
                }
            }
            None => current.push(c),
        }
    }
    if !current.is_empty() {
        parts.push(current);
    }
    parts
}

static TMP_EDITOR_SEQ: AtomicU64 = AtomicU64::new(1);

pub(super) fn run_external_editor(initial: &str) -> Result<String> {
    let cmd = resolve_editor_command();
    run_external_editor_with_cmd(initial, &cmd)
}

pub(super) fn run_external_editor_with_cmd(initial: &str, cmd_str: &str) -> Result<String> {
    let parts = parse_editor_command(cmd_str);
    ensure!(!parts.is_empty(), "未找到可用的外部编辑器（请设置 $VISUAL 或 $EDITOR）");

    let seq = TMP_EDITOR_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp_path = std::env::temp_dir().join(format!(
        "dimo-prompt-{}-{seq}.md",
        std::process::id()
    ));

    {
        let mut f = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp_path)
            .with_context(|| format!("无法创建临时编辑文件 {}", tmp_path.display()))?;
        f.write_all(initial.as_bytes())?;
        f.flush()?;
    }

    let status = Command::new(&parts[0])
        .args(&parts[1..])
        .arg(&tmp_path)
        .status()
        .with_context(|| format!("启动外部编辑器 `{}` 失败", parts[0]));

    let content = fs::read_to_string(&tmp_path);
    let _ = fs::remove_file(&tmp_path);

    let status = status?;
    ensure!(
        status.success(),
        "外部编辑器 `{}` 非正常退出 ({status})",
        parts[0]
    );
    Ok(clean(&content?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cursor_moves_over_combined_characters() {
        let mut editor = Editor::default();
        editor.insert("你👩‍💻e\u{301}");
        editor.key(KeyCode::Left.into());
        editor.key(KeyCode::Backspace.into());
        assert_eq!(editor.text, "你e\u{301}");
        editor.key(KeyCode::Delete.into());
        assert_eq!(editor.text, "你");
    }

    #[test]
    fn paste_and_history_preserve_multiline_draft() {
        let mut editor = Editor::default();
        editor.history.push("旧问题".into());
        editor.insert("你好\r\na\u{1b}b");
        // Cursor is on row 2 ("ab"); first Up moves to row 1 ("你好"), second Up enters history.
        editor.key_with_width(KeyCode::Up.into(), 20);
        assert_eq!(editor.text, "你好\nab");
        editor.key_with_width(KeyCode::Up.into(), 20);
        assert_eq!(editor.text, "旧问题");
        editor.key_with_width(KeyCode::Down.into(), 20);
        assert_eq!(editor.text, "你好\nab");
        assert_eq!(rows(&editor.text, 3), [(0, "你"), (3, "好"), (7, "ab")]);
    }

    #[test]
    fn multiline_line_home_end_and_word_delete() {
        let mut editor = Editor::default();
        editor.insert("first line\nsecond word here");
        editor.key_with_width(KeyEvent::new(KeyCode::Char('a'), KeyModifiers::CONTROL), 40);
        assert_eq!(editor.cursor, "first line\n".len());
        editor.key_with_width(KeyEvent::new(KeyCode::Char('e'), KeyModifiers::CONTROL), 40);
        assert_eq!(editor.cursor, editor.text.len());
        editor.key_with_width(KeyEvent::new(KeyCode::Char('w'), KeyModifiers::CONTROL), 40);
        assert_eq!(editor.text, "first line\nsecond word ");
        editor.key_with_width(KeyEvent::new(KeyCode::Char('a'), KeyModifiers::CONTROL), 40);
        editor.key_with_width(KeyEvent::new(KeyCode::Char('k'), KeyModifiers::CONTROL), 40);
        assert_eq!(editor.text, "first line\n");
    }

    #[test]
    fn large_paste_folds_into_badge_and_expands_on_send() {
        let tmp = tempfile::tempdir().unwrap();
        let mut editor = Editor::default();
        let big: String = (1..=12).map(|i| format!("line-{i}\n")).collect();
        editor.insert("请分析：");
        let toast = editor.paste(&big, tmp.path());
        assert!(toast.is_some());
        assert!(editor.text.contains("[已粘贴 13 行"));
        assert!(!editor.text.contains("line-1"));

        let expanded = editor.take();
        assert!(expanded.starts_with("请分析：line-1\n"));
        assert!(expanded.contains("line-12\n"));
        assert!(editor.pastes.is_empty());
    }

    #[test]
    fn detects_local_image_paths_as_attachments() {
        let tmp = tempfile::tempdir().unwrap();
        let img = tmp.path().join("shot.png");
        fs::write(&img, b"\x89PNG\r\n\x1a\n1234").unwrap();

        let mut editor = Editor::default();
        let toast = editor.paste(&img.display().to_string(), tmp.path());
        assert!(toast.is_some());
        assert_eq!(editor.attachments.len(), 1);
        assert_eq!(editor.attachments[0].display, "shot.png");

        // Escaped path with space works too
        let spaced = tmp.path().join("my diagram.webp");
        fs::write(&spaced, b"RIFF1234WEBP").unwrap();
        let escaped = spaced.display().to_string().replace(' ', "\\ ");
        editor.paste(&escaped, tmp.path());
        assert_eq!(editor.attachments.len(), 2);
    }

    #[test]
    fn file_references_do_not_attach_unrelated_images() {
        let tmp = tempfile::tempdir().unwrap();
        fs::write(tmp.path().join("shot.png"), b"private").unwrap();
        fs::write(tmp.path().join("@shot.png"), b"private").unwrap();
        let mut editor = Editor::default();
        editor.paste("@shot.png", tmp.path());
        editor.scan_image_paths_in("check @my shot.png", tmp.path());
        assert!(editor.attachments.is_empty());
        assert_eq!(editor.text, "@shot.png");
    }

    #[test]
    fn parses_external_editor_command_and_edits_via_temp_file() {
        assert_eq!(
            parse_editor_command("code --wait --new-window"),
            vec!["code", "--wait", "--new-window"]
        );
        assert_eq!(
            parse_editor_command("\"/Applications/My Editor/bin\" -w"),
            vec!["/Applications/My Editor/bin", "-w"]
        );
        #[cfg(windows)]
        assert_eq!(
            parse_editor_command(r"C:\Tools\edit.exe --wait"),
            vec![r"C:\Tools\edit.exe", "--wait"]
        );
        #[cfg(unix)]
        {
            let updated = run_external_editor_with_cmd(
                "initial draft",
                "sh -c 'printf \"edited prompt\" > \"$1\"' _",
            )
            .unwrap();
            assert_eq!(updated, "edited prompt");
        }
    }
}
