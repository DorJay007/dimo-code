# Rust 离线文件事务

`txn` 不调用模型，不读取供应商配置，不授予 Agent 写权限。仅为 macOS 和 Linux 编译，需要支持原子交换的文件系统。先用普通用户在独立工作区试用，`DIMO_CODE_HOME` 要放在工作区外的可信私有目录。

## 编辑与审批

生命周期计划示例：`[{"op":"create_file","path":"docs/new.md","content":"新文档"},{"op":"rename_file","path":"a.txt","to":"archive/a.txt"},{"op":"delete_file","path":"old.txt"}]`。新增和删除用 `/dev/null` 展示差异；移动按目标创建和源删除两个文件镜像计入同一检查点，保留文本与权限，不是单次 inode rename。目标必须不存在，源须与预览版本一致；提交时创建缺失父目录，撤销或回滚只尝试清理本事务创建且身份未变的空目录。多文件操作使用日志恢复，不保证并发读者看不到中间态。

模型在一次 Agent 任务内可多次单独调用 `propose_edits`。从本轮 `read_file`（`anchors:true`）或显式授权 `read` 获取原始行锚点。分块使用 `{"stage":true,"changes":[{"path":"guide.md","edits":[{"op":"replace","start_anchor":"3#ab","content":"新段落"}]}]}`；`3#ab` 只是示意，须替换为实际锚点。每块均基于原文而非前一块结果，支持 `insert_before`、`insert_after`、`replace`、`delete`，可加闭区间 `end_anchor`。同一目标只能合并不重叠锚点；唯一原文替换使用 `old_str` / `new_str`，不能与锚点混用。每包 128 KiB、累计 2 MiB、最多 16 文件，每文件最多 256 个锚点操作。

暂存只存在于当前运行的内存中，不执行写入，不把提案正文作为工具结果回传。最后一次传 `{"changes":[]}` 或带最后一块的 `changes` 且省略 `stage`，统一展示并审批一次 Diff。取消、模型提前结束、原文变化、冲突或超限时不会写入暂存内容。确认后仍执行原有审批摘要、版本校验、事务日志和整笔撤销。提交或恢复失败可从 `transaction::TransactionFailure` 获取事务 ID 和已保存状态，状态未知时先检查 `txn list`，不要自动重做。

在项目根目录执行 `cargo build --locked -p dimo-cli`。假设工作区已有 `src/message.txt`，且 `old label` 只出现一次，准备 `plan.json`：

```json
[{"path":"src/message.txt","old_str":"old label","new_str":"new label"}]
```

### 交互终端

启动 `./target/debug/dimo-code`，输入 `/txn` 查看帮助。以下是交互命令，不是 Shell 命令：

```text
/txn preview plan.json
/txn list
/txn undo <事务ID>
/txn redo <事务ID>
/txn recover <事务ID>
/txn prune 20
```

`preview` 按文件显示增删统计、原始与新行号，绿行为新增、红行为删除。滚轮、↑/↓ 或 PgUp/PgDn 翻页。点击文件名或按 Tab 查看完整文件，点击顶部标签或按 ←/→ 切换修改前后，Esc 返回差异。提交成功后，仍可在当前对话中回看差异；完整代码快照仅在界面内存中临时保留，较旧的快照可能被释放。

核对工作区、路径和内容后，在差异末页**手动输入屏幕显示的六位确认码**并回车，才会提交；不需要另发 `apply`。详情窗口中的输入不能用于批准。差异页按 Esc 或 Ctrl+C 取消。撤销、重做、恢复、永久清理同样需要审批。只读工具的 `yes` 不适用于文件事务。

确认码是本次审批摘要的前六位，用于防止误按，不是密码。提交时重新核对完整摘要。若计划或文件已变化，请重新预览。Diff 中制表符、回车、控制字符和反斜杠使用转义显示。超过 4 MiB 或 10 万行的 Diff 不在交互界面截断审批，请拆分计划或改用下方命令。

这些命令、预览和确认码不加入模型对话。事务日志独立于聊天记录，`--no-session` 不会禁用事务日志；已授权的文件在后续对话中仍可能被模型读取。

### 单次命令

```sh
bin=./target/debug/dimo-code
"$bin" txn preview plan.json
"$bin" txn apply plan.json --approve <预览返回的approval>
"$bin" txn list
"$bin" txn undo <事务ID>
"$bin" txn undo <事务ID> --approve <撤销预览返回的approval>
"$bin" txn redo <事务ID>
"$bin" txn redo <事务ID> --approve <重做预览返回的approval>
```

将尖括号占位符整体替换为对应值。输出是 JSON，核对 `diffs` 后再手工传入 `approval`。摘要绑定操作、工作区、文件身份、内容、权限以及已有事务 ID；它检查是否仍是同一份计划，不是用户身份认证。预览不改目标文件，不创建事务记录，可能初始化私有日志目录。计划路径相对进程当前目录，目标路径相对 `-C` 指定的工作区。

精确替换默认拒绝多处匹配，显式 `replace_all: true` 才会全部替换。另一种方式是用 `read` 输出的原文行锚点，同一个文件的多项操作写在同一组 `edits`，例如：

```json
[{"path":"src/message.txt","edits":[{"op":"replace","start_anchor":"2#jk","content":"新文本"}]}]
```

仅当原文件第二行的实际锚点为 `2#jk` 时才适用。`replace`、`insert_before`、`insert_after`、`delete` 以原文行号为准，`end_anchor` 包含末行。删除不传 `content`；其余操作传不带行号的文本。拒绝重叠区间和混合换行，保留原有 LF/CRLF 及末尾换行习惯。短锚点不是完整版本标识，仍须检查预览。

## 中断与冲突

同一工作区及存储目录的命令使用互斥锁。先保存并同步日志，再用同目录临时文件逐个交换。**只有单个文件交换是原子的**，其他进程可能看到部分结果。提交失败时尝试逆序恢复已交换文件，不覆盖检测到的第三方内容。

发生中断后运行 `txn list`。`Applying` 或 `Undoing` 会阻止新的事务，运行 `txn recover <事务ID>` 核对恢复 Diff，再附加 `--approve <恢复摘要>`。恢复目标是本次操作之前的状态，未完成的撤销会恢复至 `Applied`。如发现第三种内容、权限冲突或损坏日志，先保留现场、备份并人工核对。不要直接删除未完成日志。异常退出可能留下 `.dimo-stage-*`，需检查后人工处理。

## 容量管理与清理

每个工作区在同一 `DIMO_CODE_HOME` 下最多保留 30 条记录，日志总预算 64 MiB。`txn list` 按最后一次日志更新的时间从新到旧返回记录，时间相同按 ID 排序。撤销、重做、恢复都会更新日志。`usedBytes` 为日志文件的实际字节数，`reservedBytes` 另计状态切换所需的空间，不含同目录临时文件及文件系统额外开销。不是磁盘可用空间检查。

新增事务在预览和提交时分别检查容量，不自动删除旧记录。超限会给出建议保留数量，已有记录仍可撤销、重做或恢复。清理只删除历史日志，不撤销文件内容。删除后无法再通过这些日志撤销或重做。

```sh
"$bin" txn list
"$bin" txn prune 20
"$bin" txn prune 20 --approve <清理预览返回的approval>
```

`20` 表示保留最新 20 条，并非删除 20 条。`0` 表示清空全部记录。先核对 `remove` 列表及 `freeBytes`；记录发生变化后需重新预览。遇到未完成事务或损坏日志，拒绝清理。清理从最旧记录开始逐个删除，不保证批量删除的原子性；若被中断，请重新运行 `txn list` 核对剩余记录。

## 边界与验收

- 每份计划不超过 2 MiB，1–16 个不同文件镜像，每个原文和结果不超过 1 MiB，仅限 UTF-8 普通文本。拒绝隐藏路径、跨目录逃逸、链接、特殊权限和 NUL。不支持二进制、Node 会话 rewind 或自动恢复。
- 只保留普通权限位；替换会改变 inode，不保证所有者、ACL、扩展属性或文件时间。不要用于依赖这些元数据的文件。工作区锁不能约束其他程序，也不是针对不可信并发写入者的系统沙箱。
- 每份日志的 JSON 负载最多 32 MiB，另有 65 字节校验头，保存在 `DIMO_CODE_HOME/.transactions-v1-*/`，包含明文前后内容。摘要用于检测损坏，不防恶意篡改。不同工作区、存储目录之间不共享锁和恢复记录。
- `cargo test --locked -p dimo-core transaction` 验证锚点、并发冲突、容量、日志损坏与锁。中断测试在提交及撤销的第一个文件交换完成后向测试子进程发送 SIGKILL，确认重启后可以恢复。这不等于断电测试，也未覆盖每一个写盘时刻。
- `cargo test --locked -p dimo-cli --test transaction` 验证跨进程预览、审批、撤销、重做、权限保留、清理和路径边界。
