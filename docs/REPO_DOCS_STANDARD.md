# 仓库文档与 README 编写规范（Dimo 风格）

本规范总结自 Dimo 官方仓库的文档体系与排版美学，用于统一 `dimo-code` 仓库的 README、架构图、子文档目录与维护纪律。

---

## 一、高颜值 README 排版结构（8 段式黄金骨架）

Dimo 的 `README.md` / `README.zh-CN.md` 之所以清爽美观，核心在于**视觉节奏分明、信息层级克制、图文交替不堆砌**：

1. **居中 Hero 首屏（`<div align="center">`）**
   - `108×108` 圆角 Logo 图
   - 项目名 `<h1>` + 语言切换行（`English · 简体中文`）
   - 1 句加粗定位标语 + 2–3 行核心价值摘要（用 `<br/>` 控制断行，避免铺满整屏）
   - `shields.io` 统一 `style=for-the-badge` 动作徽章行（官网、下载、文档、版本）
2. **为什么选择（痛点 → 3 条核心价值）**
   - 先用 2 句话精准描述开发者真实痛点，再给 3 条 `**加粗小标题**：一句话阐述` 的无序列表。
3. **核心功能与特色（`### 1.` – `### N.`）**
   - 每个能力控制在 2–3 行内，关键概念加粗，不写冗长教程。
4. **产品界面一览（`<p align="center">` + `width="100%"`）**
   - 统一使用居中 HTML `<img>` 标签控制比例，避免原生 Markdown 图片大小不一。
5. **平台全景架构图（静态矢量 SVG）**
   - 优先使用手绘/现代卡片风 **SVG 架构图**（存放在 `docs/readme/*.svg`），在 GitHub 深浅主题与 Retina 屏下始终锐利清晰，不模糊、不走样。
   - 架构图视觉规范：
     - 浅灰圆角卡片底 + 清晰的层级分组（接入层 → 调度/核心层 → 能力三栏 → 多端交互层）
     - 深色胶囊横条作为核心总线视觉锚点
     - 控制主色在 3–4 种高饱和低噪点品牌色内，留白充足
6. **横向对比表（Markdown Table）**
   - 对比 `传统方案` vs `竞品/单一工具` vs `本项目`，本项目列的关键优势全部加粗。
7. **快速开始（分场景一键命令）**
   - 先给最推荐的 1 步安装/运行命令（代码块带简短注释），再链接到深入部署文档。
8. **本地开发、文档导航与社区卡片**
   - 环境要求 1 行 + 3 条核心命令（安装 / 开发 / 检查）+ 文档索引链接。
   - 二维码/社区入口使用居中 HTML `<table>` 并排展示，下方用 `<sub><b>标题</b></sub>` 注释。

### README 首屏模板（可直接复用）

```markdown
<div align="center">
  <img src="./assets/logo.svg" alt="Project Logo" width="108" height="108" />

  <h1>Dimo Code</h1>

  <p>
    <a href="./README.md">English</a> · <strong>简体中文</strong>
  </p>

  <p><strong>一句话产品定位（加粗，不超过 30 字）</strong></p>
  <p>
    用两到三行凝练描述核心能力与差异化优势，<br/>
    通过手动断行保持居中视觉平衡。
  </p>

  <p>
    <a href="https://example.com"><img src="https://img.shields.io/badge/Docs-文档中心-4F46E5?style=for-the-badge" alt="Docs" /></a>
    <a href="https://example.com"><img src="https://img.shields.io/badge/Quick%20Start-快速开始-0F172A?style=for-the-badge" alt="Quick Start" /></a>
    <a href="https://example.com"><img src="https://img.shields.io/badge/License-MIT-059669?style=for-the-badge" alt="License" /></a>
  </p>
</div>

---
```

---

## 二、仓库文档目录分类规范

每个文档在仓库中只应有一个规范落点，避免在根目录堆放零散说明：

| 目录 / 范围 | 规范用途 | 命名约定 | 约束与禁区 |
| :--- | :--- | :--- | :--- |
| `/`（仓库根目录） | 跨模块顶层宪章文档（`README.md`、`AGENTS.md`、`CLAUDE.md`、`CONTEXT.md`、`DESIGN.md`） | `UPPER_SNAKE.md` | 禁止在根目录放置单功能方案、临时计划或排障记录 |
| `docs/` | 总索引（`INDEX.md`）、人类阅读入口（`README.md`）与全局架构（`ARCHITECTURE.md`） | `INDEX.md` / `kebab-case.md` | 保持 `docs/` 根目录精简，子文档放进分类目录 |
| `docs/adr/` | 架构决策记录（ADR） | `NNNN-kebab-case.md` | 顶部附带 YAML frontmatter（`status` / `date` / `title` / `scope`） |
| `docs/specs/` | 生效中的跨模块技术规范 | `kebab-case.md` | 只写当前生效契约；废弃后直接合并或删除 |
| `docs/guides/` | 部署、使用、排障操作手册 | `kebab-case.md` | 只保留当前有效步骤，不留历史调试流水账 |
| `docs/readme/` | README 引用的高清静态 SVG 架构图与流程图 | `kebab-case.svg` | 仅放视觉资源文件 |

> **什么不应该提交进 `docs/`**：已完成的实施计划、临时 Todo、单次审查流水账、截图堆砌或本机绝对路径。功能上线后，只把长期有效的契约沉淀到 `ARCHITECTURE.md` / `specs/` / `adr/`，并清理临时文档。

---

## 三、文档编写四条铁律

1. **就地写当前真相（Write current truth in place）**
   - 当架构或行为变化时，直接修改原章节内容。
   - **禁止**追加“状态注记”“## Amendment”“原先是 A，现改为 B”之类的历史补丁块。
2. **高信噪比与精炼表达（Keep prose high-signal and brief）**
   - 重点记录长期有效的契约、边界和关键权衡；历史背景压缩在 2–3 句话内；省略冲刺日志与逐行实现流水账。
3. **及时清理过时文档（Delete obsolete docs cleanly）**
   - 方案落地或被新规范替代后，把有效内容合入主文档并直接删除旧文件。
4. **同步维护索引（Keep `docs/INDEX.md` in sync）**
   - 任何新增、移动、重命名或删除文档的改动，必须在同一次提交中更新文档索引与任务路由表（“修改哪块代码 → 先读哪几篇文档”）。
