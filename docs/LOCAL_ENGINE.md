# Rust 本地项目检索

`cargo build --release --locked` 后在项目根目录运行。以下命令扫描当前目录、写入本地缓存，不需要 BYOK，也不下载模型：

```sh
bin=./target/release/dimo-code
"$bin" index status
"$bin" index search '会话压缩功能'
"$bin" index graph compactMessages
"$bin" index eval bench/context.json
"$bin" index watch
```

`status` 和 `refresh` 都会核对磁盘，`rebuild` 忽略已有缓存。`watch` 持续监听，Ctrl+C 退出。已知文件改动按路径和内容哈希更新语法、BM25 倒排及关联符号；语义检索复用已有向量，仅重建受影响的路径分片。新增、删除、忽略规则、目录变化或监听异常可能触发目录对账，发送前仍有元数据核对。多个进程不共享内存，缓存原子替换但不合并并发写入。

默认 `--rank hybrid` 融合 BM25、路径、符号与调用关系，并对部分中文术语扩词。Tree-sitter 支持 Rust、JS、TS、Python、Go、Java、C、C++，其他文本按行分块。图关系仅为同名候选，不做类型解析。`--rank bm25` 可单测词法排序。可将 `DIMO_EMBED_MODEL` 指向可信本地 Model2Vec 目录的绝对路径（tokenizer.json、model.safetensors、config.json），启用 HNSW 和 `--rank vector`。检查 `index.semantic`，模型不可用时混合检索仍可用。评测输入是 `[问题, 相对路径]` 数组，须在索引范围外；本仓库用 `.dimoignore` 排除评测文件。十条样例仅用于回归，非独立质量基准。

**授权范围**：Windows 交互终端需用 `/项目 开启` 或 `--allow-project-context` 授权项目访问；Unix 交互终端在普通项目目录默认开启。Agent 可用 `list_files` 和 `read_file` 从过滤后的索引列出路径、分页读取原文。`--confirm-tools` 开启逐轮审批。单次调用不自动启用项目工具：`--allow-read` 仅授权指定快照；`--allow-project-context` 独立授权项目检索，允许模型多次索取路径、片段和符号关系，可能覆盖整个小文件，包括运行中新建的文件。项目查询前重新核对磁盘，`--context-window` 用于估算工具返回预算和模型请求体上限。

项目工具结果绑定查询时的索引版本。交互模式下，索引改变后，`read_file` 会额外核对文件版本，未变的文件仍可复用。已变更、删除或不再可见的文件，以及旧目录列表和检索结果，在发送副本中替换为需重新读取的提示；同轮相关回答也会隐藏，保留本地审批结论。原会话日志不改写。发送前再次复核，期间版本又发生变化则停止。单次调用的 `--allow-project-context` 仍要求完整索引版本匹配，显式授权快照也不放宽。大项目需考虑额外遍历和内容校验开销。

项目引擎按工具、参数和返回预算在内存中缓存最近使用的 32 项结果，`index-status` 不缓存。同一次调度的连续项目查询共享扫描；独立的版本核对或监听刷新会结束共享，发送前仍独立复核。索引变化时仅保留路径仍可见且内容版本相同的 `read_file`，其他查询失效。命中缓存仍需检查权限和索引。发送历史时，同工具、同项目版本且正文完全相同的结果（超过 256 字节）默认保留首次正文，后续结果引用首次调用 ID，避免改写已发前缀。需要裁剪历史时改为保留最新正文，避免最新调用引用已移除的内容。

`.md`、`.markdown` 和 `.mdx` 使用轻量标题分块，识别 ATX 和 Setext 标题，跳过反引号和波浪号围栏内的伪标题。每文档最多 4096 个标题，不是完整 Markdown 语法树。检索结果的 `offset` 为原文件片段起点，`snippet` 截断后可从该位置用 `read_file` 重读；继续翻页必须使用同文件的 `next_offset`（UTF-8 字节，`null` 停止）。`anchors:true` 为完整行加 `行号#哈希| ` 前缀，过长的单行退回原文分页，不要根据残行猜锚点。显式快照 `read` 的偏移是从 1 开始的行号，不能与项目字节偏移混用。

扫描遵循项目内 `.gitignore`、`.ignore`、`.dimoignore`，跳过隐藏路径、常见构建目录、链接和部分敏感内容。单文件最多 1 MiB UTF-8，合计最多 128 MiB。过滤不能保证识别所有秘密；仅在可信工作区使用，敏感项目请只授权具体文件。`DIMO_CODE_HOME`（默认 `~/.dimo-code`）下 `.local-index-v1-<工作区摘要>/index-v2.bin` 明文保存路径、符号、签名、导入和可选向量。使用独立可信目录；`--no-session` 不禁用此缓存。退出相关进程后可删除对应缓存目录。
