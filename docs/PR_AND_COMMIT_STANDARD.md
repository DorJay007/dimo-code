# PR 与 Commit 规范（Dimo 风格）

本规范沿用 Dimo 仓库的极简高信噪比 PR 标准，让评审者在 30 秒内看懂**改了什么、怎么证明有效、合并风险有多大**。

---

## 一、PR 正文三段式结构

仓库已在 [`.github/PULL_REQUEST_TEMPLATE.md`](../.github/PULL_REQUEST_TEMPLATE.md) 配置自动模板，所有 PR 须包含以下三部分（跳过寒暄与废话，直接使用项目领域术语）：

### 1. `## Summary`（最小可视化摘要）

根据改动性质，挑选**最紧凑的一种可视化形式**并辅以 1–2 句说明：

| 改动类型 | 推荐展示方式 | 示例 |
| :--- | :--- | :--- |
| 逻辑 / 算法变更 | 伪代码或 `diff` 伪代码 | `on(save)` 分支变更 |
| 调用链 / 控制流变更 | 缩进调用树（Call Tree） | `submit -> persist -> dispatch` |
| 模块拆分 / 重构 | 浅层文件树（`diff` 文件树） | `+ src/transport/stream.ts` |
| 跨模块交互 / 协议时序 | Mermaid `sequenceDiagram` | `Client ->> Server: request` |
| UI 组件结构变化 | 组件树 `diff` | `+ <RunButton />` |

### 2. `## Evidence`（可验证证据）

必须提供 **Before / After** 对比证据，禁止只写“已自测通过”：

- **S-tier（视觉/UI 改动必选）**：改动前后截图或录屏对比。
- **A-tier（逻辑/后端/CLI 改动必选）**：具体测试命令与关键输出（例如 `cargo test`、`npm test` 通过的用例名与结果）。

### 3. `## Merge Danger`（合并风险评估）

- **Door（单向门 / 双向门）**：
  - `two-way`：可低成本直接 revert，无数据/协议破坏。
  - `one-way`：涉及数据库不可逆迁移、公共协议破坏性变更、外部发布等难以回滚的改动，需额外说明缓解方案。
- **Blast Radius（爆炸半径）**：
  - 用一个词标明影响面（如 `Localized`、`Parser`、`CLI`、`Protocol`、`Workspace`），并简述潜在副作用。

---

## 二、Commit Message 规范

采用精简 Conventional Commits 格式：

```text
<type>(<scope>): <concise summary>
```

常用 `type`：
- `feat`：新功能
- `fix`：Bug 修复
- `refactor`：不改变外部行为的结构重构
- `perf`：性能优化
- `docs`：文档或规范更新
- `test`：补充或修复测试
- `chore`：构建、依赖、CI 或工具脚本调整

示例：
- `feat(cli): add incremental index sync command`
- `fix(parser): handle nested generic bounds without panic`
- `docs(readme): add architecture svg and comparison table`

---

## 三、提交前自检清单

- [ ] 类型检查、Lint 与针对性单元测试全部通过
- [ ] 无遗留调试打印、临时文件或无关格式化噪音
- [ ] 如新增/变更架构契约或目录结构，已同步更新对应文档与索引
