use std::{fs, path::Path};

#[derive(Clone, Copy)]
pub(super) struct SlashCommand {
    pub primary: &'static str,
    pub aliases: &'static [&'static str],
    pub usage: &'static str,
    pub description: &'static str,
    pub takes_arg: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Suggestion {
    pub label: String,
    pub insert: String,
    pub description: String,
    pub execute_on_enter: bool,
}

pub(super) const COMMANDS: &[SlashCommand] = &[
    SlashCommand {
        primary: "/切换",
        aliases: &["/mode"],
        usage: "/切换 [agent|plan|ask]",
        description: "轮换或指定工作模式（/mode 弹窗选择）",
        takes_arg: false,
    },
    SlashCommand {
        primary: "/权限",
        aliases: &["/approval"],
        usage: "/权限 [请求批准|接受编辑|替我批准|完全访问]",
        description: "打开 4 档权限与批准模式菜单（快捷键 Shift+Tab）",
        takes_arg: false,
    },
    SlashCommand {
        primary: "/读取",
        aliases: &[],
        usage: "/读取 <相对路径>",
        description: "授权模型只读工作区文件（无参数打开选择器）",
        takes_arg: true,
    },
    SlashCommand {
        primary: "/编辑",
        aliases: &[],
        usage: "/编辑 <相对路径>",
        description: "授权读取并允许提议修改（按当前权限审批）",
        takes_arg: true,
    },
    SlashCommand {
        primary: "/项目",
        aliases: &[],
        usage: "/项目 [开启|关闭]",
        description: "授权项目检索、读取；agent 可申请编辑和 Shell",
        takes_arg: false,
    },
    SlashCommand {
        primary: "/清除授权",
        aliases: &[],
        usage: "/清除授权",
        description: "停用全部文件与项目工具授权",
        takes_arg: false,
    },
    SlashCommand {
        primary: "/sessions",
        aliases: &[],
        usage: "/sessions",
        description: "打开交互式会话选择器恢复历史对话",
        takes_arg: false,
    },
    SlashCommand {
        primary: "/resume",
        aliases: &[],
        usage: "/resume <会话ID>",
        description: "按 ID 或前缀恢复指定历史会话",
        takes_arg: true,
    },
    SlashCommand {
        primary: "/new",
        aliases: &["/clear"],
        usage: "/new",
        description: "开启全新空白对话（保留当前授权）",
        takes_arg: false,
    },
    SlashCommand {
        primary: "/handoff",
        aliases: &["/交接"],
        usage: "/handoff [说明]",
        description: "打包零失真里程碑胶囊并开启满血干净新上下文",
        takes_arg: false,
    },
    SlashCommand {
        primary: "/theme",
        aliases: &["/主题"],
        usage: "/theme [auto|dark|light|ansi]",
        description: "切换深色/浅色/16色主题（无参数弹窗选择）",
        takes_arg: false,
    },
    SlashCommand {
        primary: "/记忆",
        aliases: &["/memory"],
        usage: "/记忆",
        description: "查看当前会话检查点与项目长期记忆",
        takes_arg: false,
    },
    SlashCommand {
        primary: "/skills",
        aliases: &["/技能"],
        usage: "/skills",
        description: "查看已发现的项目与用户级 SKILL.md 技能目录",
        takes_arg: false,
    },
    SlashCommand {
        primary: "/status",
        aliases: &[],
        usage: "/status",
        description: "查看模式、双模型、上下文预算与缓存统计",
        takes_arg: false,
    },
    SlashCommand {
        primary: "/gain",
        aliases: &["/省钱"],
        usage: "/gain",
        description: "查看本会话省 Token 战报（缓存/去重/摘要/Shell 降噪）",
        takes_arg: false,
    },
    SlashCommand {
        primary: "/usage",
        aliases: &["/用量"],
        usage: "/usage",
        description: "逐轮 Token 用量与缓存悬崖（Cache Cliff）审计",
        takes_arg: false,
    },
    SlashCommand {
        primary: "/copy",
        aliases: &[],
        usage: "/copy",
        description: "复制最近一条 AI 回复到剪贴板（快捷键 Ctrl+Y）",
        takes_arg: false,
    },
    SlashCommand {
        primary: "/mouse",
        aliases: &[],
        usage: "/mouse",
        description: "切换终端鼠标捕获（关闭后可原生拖选文本，Alt+M）",
        takes_arg: false,
    },
    #[cfg(any(target_os = "macos", target_os = "linux", windows))]
    SlashCommand {
        primary: "/txn",
        aliases: &[],
        usage: "/txn <preview|list|undo|redo|recover|prune>",
        description: "离线本地文件事务预览、Diff 审批与撤销",
        takes_arg: true,
    },
    SlashCommand {
        primary: "/help",
        aliases: &[],
        usage: "/help",
        description: "查看完整指令与快捷键参考",
        takes_arg: false,
    },
    SlashCommand {
        primary: "/exit",
        aliases: &["/quit"],
        usage: "/exit",
        description: "退出 Dimo Code 终端",
        takes_arg: false,
    },
];

pub(super) fn suggestions(input: &str, cwd: &Path) -> Vec<Suggestion> {
    if !input.starts_with('/') || input.contains('\n') {
        return Vec::new();
    }

    if let Some((cmd, rest)) = input.split_once(char::is_whitespace) {
        let arg = rest.trim_start();
        let lower_arg = arg.to_ascii_lowercase();
        match cmd {
            "/切换" | "/mode" => {
                let modes = [
                    ("agent", "读取与编辑已授权文件，按权限审批"),
                    ("plan", "只读分析与制定方案，不提议写入"),
                    ("ask", "轻量只读问答，不提议写入"),
                ];
                return modes
                    .into_iter()
                    .filter(|(m, _)| m.starts_with(&lower_arg))
                    .map(|(m, desc)| Suggestion {
                        label: format!("{cmd} {m}"),
                        insert: format!("{cmd} {m}"),
                        description: desc.to_owned(),
                        execute_on_enter: true,
                    })
                    .collect();
            }
            "/权限" | "/approval" => {
                let perms = [
                    ("请求批准", "ask", "◇ 工具审批与文件写入弹出选项卡片"),
                    ("接受编辑", "edits", "✎ 工作区编辑自动原子写入，保留 Diff 与撤销"),
                    ("替我批准", "auto", "◆ 自动批准常规操作与编辑，风险命令仍提示"),
                    ("完全访问", "full", "▲ 自动批准所有操作不弹窗打断"),
                ];
                return perms
                    .into_iter()
                    .filter(|(cn, en, _)| cn.starts_with(arg) || en.starts_with(&lower_arg))
                    .map(|(cn, _, desc)| Suggestion {
                        label: format!("{cmd} {cn}"),
                        insert: format!("{cmd} {cn}"),
                        description: desc.to_owned(),
                        execute_on_enter: true,
                    })
                    .collect();
            }
            "/theme" | "/主题" => {
                let themes = [
                    ("auto", "自动适配终端真彩/明暗与 NO_COLOR"),
                    ("dark", "深色高对比主题"),
                    ("light", "浅色终端高可读主题"),
                    ("ansi", "16 色兼容回退主题"),
                ];
                return themes
                    .into_iter()
                    .filter(|(t, _)| t.starts_with(&lower_arg))
                    .map(|(t, desc)| Suggestion {
                        label: format!("{cmd} {t}"),
                        insert: format!("{cmd} {t}"),
                        description: desc.to_owned(),
                        execute_on_enter: true,
                    })
                    .collect();
            }
            "/项目" => {
                return [("开启", "授权项目检索与读取；agent 可申请编辑和 Shell"), ("关闭", "停用项目工具")]
                    .into_iter()
                    .filter(|(opt, _)| opt.starts_with(arg))
                    .map(|(opt, desc)| Suggestion {
                        label: format!("/项目 {opt}"),
                        insert: format!("/项目 {opt}"),
                        description: desc.to_owned(),
                        execute_on_enter: true,
                    })
                    .collect();
            }
            "/读取" | "/编辑" => {
                let edit = cmd == "/编辑";
                return list_workspace_files(cwd, arg, 8, edit)
                    .into_iter()
                    .map(|path| Suggestion {
                        label: path.clone(),
                        insert: format!("{cmd} {path}"),
                        description: if edit {
                            "授权读取与提议修改".to_owned()
                        } else {
                            "授权只读访问".to_owned()
                        },
                        execute_on_enter: true,
                    })
                    .collect();
            }
            _ => return Vec::new(),
        }
    }

    let query = input.to_ascii_lowercase();
    let mut ranked: Vec<(u8, Suggestion)> = Vec::new();
    for cmd in COMMANDS {
        let primary_lower = cmd.primary.to_ascii_lowercase();
        let alias_match = cmd
            .aliases
            .iter()
            .find(|a| a.to_ascii_lowercase().starts_with(&query));
        let score = if primary_lower.starts_with(&query) {
            0
        } else if alias_match.is_some() {
            1
        } else if primary_lower.contains(&query[1..])
            || cmd.description.to_ascii_lowercase().contains(&query[1..])
            || cmd
                .aliases
                .iter()
                .any(|a| a.to_ascii_lowercase().contains(&query[1..]))
        {
            2
        } else {
            continue;
        };

        let insert = if cmd.takes_arg {
            format!("{} ", cmd.primary)
        } else {
            cmd.primary.to_owned()
        };
        let label = if cmd.aliases.is_empty() {
            cmd.usage.to_owned()
        } else {
            format!("{} ({})", cmd.usage, cmd.aliases.join(", "))
        };
        ranked.push((
            score,
            Suggestion {
                label,
                insert,
                description: cmd.description.to_owned(),
                execute_on_enter: !cmd.takes_arg,
            },
        ));
    }
    ranked.sort_by_key(|(score, _)| *score);
    ranked.into_iter().map(|(_, s)| s).collect()
}

pub(super) fn list_workspace_files(
    cwd: &Path,
    query: &str,
    limit: usize,
    skip_hidden: bool,
) -> Vec<String> {
    let mut files = Vec::new();
    collect_files(cwd, cwd, 0, skip_hidden, &mut files);
    let q = query.to_ascii_lowercase();
    #[cfg(windows)]
    let q = if q.contains('\\') { q.replace('\\', "/") } else { q };
    let mut matched: Vec<(u8, String)> = files
        .into_iter()
        .filter_map(|rel| {
            if q.is_empty() {
                return Some((0, rel));
            }
            let lower = rel.to_ascii_lowercase();
            if lower.starts_with(&q) {
                Some((0, rel))
            } else if lower.contains(&q) {
                Some((1, rel))
            } else {
                None
            }
        })
        .collect();
    matched.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
    matched.into_iter().take(limit).map(|(_, p)| p).collect()
}

fn collect_files(
    root: &Path,
    dir: &Path,
    depth: usize,
    skip_hidden: bool,
    out: &mut Vec<String>,
) {
    if depth > 4 || out.len() >= 300 {
        return;
    }
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let mut children: Vec<_> = entries.flatten().collect();
    children.sort_by_key(|e| e.file_name());
    for entry in children {
        if out.len() >= 300 {
            break;
        }
        let name = entry.file_name();
        let Some(name_str) = name.to_str() else {
            continue;
        };
        if matches!(
            name_str,
            ".git" | "target" | "node_modules" | ".DS_Store" | "dist"
        ) {
            continue;
        }
        if (skip_hidden && name_str.starts_with('.'))
            || name_str.trim() != name_str
            || name_str.contains('\\')
            || name_str.chars().any(|c| {
                c.is_control() || matches!(c, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
            })
        {
            continue;
        }
        #[cfg(windows)]
        {
            use std::os::windows::fs::MetadataExt;
            // Junctions and other reparse points are not necessarily symlinks.
            const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
            if !entry.metadata().is_ok_and(|meta| {
                meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0
            }) {
                continue;
            }
        }
        let path = entry.path();
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        if ft.is_symlink() {
            continue;
        }
        if ft.is_dir() {
            collect_files(root, &path, depth + 1, skip_hidden, out);
        } else if ft.is_file()
            && let Ok(rel) = path.strip_prefix(root)
            && let Some(s) = rel.to_str()
        {
            out.push(s.replace('\\', "/"));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn filters_slash_commands_and_subargs() {
        let tmp = tempfile::tempdir().unwrap();
        fs::write(tmp.path().join("README.md"), "# hi").unwrap();
        fs::create_dir_all(tmp.path().join("src")).unwrap();
        fs::write(tmp.path().join("src/main.rs"), "fn main() {}").unwrap();

        let root = suggestions("/", tmp.path());
        assert!(root.len() >= 10);

        let theme = suggestions("/th", tmp.path());
        assert_eq!(theme[0].insert, "/theme");

        let theme_args = suggestions("/theme l", tmp.path());
        assert_eq!(theme_args.len(), 1);
        assert_eq!(theme_args[0].insert, "/theme light");

        let read_paths = suggestions("/读取 src", tmp.path());
        assert_eq!(read_paths.len(), 1);
        assert_eq!(read_paths[0].insert, "/读取 src/main.rs");
    }
}
