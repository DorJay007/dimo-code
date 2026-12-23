import { AUTHOR_NAME, AUTHOR_URL, CLI_NAME, CLI_VERSION, THINKING_LEVELS } from "../config/defaults.js";
import { SANDBOX_MODES } from "../sandbox/engine.js";

const SUBCOMMANDS = new Set(["config", "models", "sessions", "index", "mcp", "usage", "doctor"]);

export function parseCliArgs(argv) {
  const args = Array.isArray(argv) ? [...argv] : [];
  const opts = {
    subcommand: null,
    subargs: [],
    mode: "", // "", "interactive", "print", "json", "rpc", "acp"
    print: false,
    tui: "native",
    auto: false,
    model: "",
    provider: "",
    thinking: "",
    sandbox: "",
    sandboxNetwork: false,
    addDirs: [],
    cwd: "",
    continueSession: false,
    resume: "",
    fork: "",
    session: "",
    noSession: false,
    noMcp: false,
    noIndex: false,
    enhance: false,
    maxTurns: 0,
    system: "",
    tools: [],
    images: [],
    help: false,
    version: false,
    positionals: []
  };

  if (args.length > 0 && SUBCOMMANDS.has(args[0])) {
    opts.subcommand = args[0];
    opts.subargs = args.slice(1);
    if (opts.subargs.includes("-h") || opts.subargs.includes("--help")) opts.help = true;
    return opts;
  }

  const takeValue = (flag, inline, i) => {
    if (inline !== undefined) return { val: inline, step: 1 };
    if (i + 1 >= args.length) throw new Error(`Option ${flag} requires a value.`);
    return { val: args[i + 1], step: 2 };
  };

  for (let i = 0; i < args.length; ) {
    const raw = args[i];
    if (raw === "--") {
      opts.positionals.push(...args.slice(i + 1));
      break;
    }
    if (!raw.startsWith("-") || raw === "-") {
      opts.positionals.push(raw);
      i += 1;
      continue;
    }
    const eq = raw.indexOf("=");
    const flag = eq === -1 ? raw : raw.slice(0, eq);
    const inline = eq === -1 ? undefined : raw.slice(eq + 1);

    switch (flag) {
      case "-h":
      case "--help":
        opts.help = true;
        i += 1;
        break;
      case "-v":
      case "--version":
        opts.version = true;
        i += 1;
        break;
      case "-p":
      case "--print":
        opts.print = true;
        i += 1;
        break;
      case "-y":
      case "--auto":
      case "--yes":
        opts.auto = true;
        i += 1;
        break;
      case "-c":
      case "--continue":
        opts.continueSession = true;
        i += 1;
        break;
      case "--no-session":
        opts.noSession = true;
        i += 1;
        break;
      case "--no-mcp":
        opts.noMcp = true;
        i += 1;
        break;
      case "--no-index":
        opts.noIndex = true;
        i += 1;
        break;
      case "--enhance":
        opts.enhance = true;
        i += 1;
        break;
      case "--sandbox-network":
        opts.sandboxNetwork = true;
        i += 1;
        break;
      case "-s":
      case "--sandbox": {
        const { val, step } = takeValue(flag, inline, i);
        if (!SANDBOX_MODES.includes(val)) {
          throw new Error(`Invalid --sandbox "${val}". Expected one of: ${SANDBOX_MODES.join(", ")}`);
        }
        opts.sandbox = val;
        i += step;
        break;
      }
      case "--add-dir": {
        const { val, step } = takeValue(flag, inline, i);
        opts.addDirs.push(val);
        i += step;
        break;
      }
      case "--tui": {
        const { val, step } = takeValue(flag, inline, i);
        if (!["native", "ink"].includes(val)) throw new Error("--tui requires native or ink");
        opts.tui = val;
        i += step;
        break;
      }
      case "--mode": {
        const { val, step } = takeValue(flag, inline, i);
        opts.mode = val.toLowerCase();
        i += step;
        break;
      }
      case "-m":
      case "--model": {
        const { val, step } = takeValue(flag, inline, i);
        opts.model = val;
        i += step;
        break;
      }
      case "--provider": {
        const { val, step } = takeValue(flag, inline, i);
        opts.provider = val;
        i += step;
        break;
      }
      case "--thinking": {
        const { val, step } = takeValue(flag, inline, i);
        if (!THINKING_LEVELS.includes(val)) {
          throw new Error(`Invalid --thinking "${val}". Expected one of: ${THINKING_LEVELS.join(", ")}`);
        }
        opts.thinking = val;
        i += step;
        break;
      }
      case "-C":
      case "--cwd": {
        const { val, step } = takeValue(flag, inline, i);
        opts.cwd = val;
        i += step;
        break;
      }
      case "-r":
      case "--resume": {
        const { val, step } = takeValue(flag, inline, i);
        opts.resume = val;
        i += step;
        break;
      }
      case "--fork": {
        const { val, step } = takeValue(flag, inline, i);
        opts.fork = val;
        i += step;
        break;
      }
      case "--session": {
        const { val, step } = takeValue(flag, inline, i);
        opts.session = val;
        i += step;
        break;
      }
      case "--max-turns": {
        const { val, step } = takeValue(flag, inline, i);
        opts.maxTurns = Number(val) || 0;
        i += step;
        break;
      }
      case "--system": {
        const { val, step } = takeValue(flag, inline, i);
        opts.system = val;
        i += step;
        break;
      }
      case "--tools": {
        const { val, step } = takeValue(flag, inline, i);
        opts.tools.push(...val.split(",").map((s) => s.trim()).filter(Boolean));
        i += step;
        break;
      }
      case "-i":
      case "--image":
      case "--attach": {
        const { val, step } = takeValue(flag, inline, i);
        opts.images.push(val);
        i += step;
        break;
      }
      default:
        throw new Error(`Unknown option: ${flag}. Run \`${CLI_NAME} --help\` to see available flags.`);
    }
  }

  return opts;
}

export function formatHelpText() {
  return `
Dimo Code (${CLI_NAME}) v${CLI_VERSION} — by ${AUTHOR_NAME} (${AUTHOR_URL})

用法:
  ${CLI_NAME} [选项] [提示词]
  ${CLI_NAME} <子命令> [参数]

常用选项:
  -p, --print                无头打印模式（执行单轮任务并输出到 stdout）
  -i, --image <path>         附加图片/PDF/文件（可重复传入多张）
  --mode <mode>              运行模式: interactive | print | json | rpc | acp
  --tui <native|ink>         交互界面，默认 native；ink 为实验版
  -m, --model <spec>         指定模型（支持 model 或 provider:model）
  --provider <id>            指定供应商 ID
  --thinking <level>         推理强度: ${THINKING_LEVELS.join(" | ")}
  -y, --auto                 开启全自动执行（默认修改文件/执行命令需逐次确认）
  -s, --sandbox <mode>       OS 内核沙箱策略: ${SANDBOX_MODES.join(" | ")}
  --add-dir <dir>            向 workspace-write 沙箱追加额外可写目录（可重复）
  --sandbox-network          允许沙箱内 bash 访问外部网络（默认仅允许本地回环）
  --enhance                  先使用提示词增强器优化输入再执行
  -c, --continue             续聊当前工作区最近一次会话
  -r, --resume <id|path>     按会话 ID（支持前缀）或路径恢复会话
  --fork <id|path>           从指定会话分支出新会话
  --no-session               纯内存会话，不落盘
  -C, --cwd <dir>            指定工作目录
  --tools <list>             仅启用逗号分隔的工具子集
  --no-mcp                   跳过 MCP 服务器连接
  --no-index                 跳过本地代码库索引
  --max-turns <n>            单次任务最大工具循环步数
  --system <text>            追加额外系统提示词
  -v, --version              显示版本号
  -h, --help                 显示此帮助

管理子命令:
  ${CLI_NAME} config [init|show|add-provider|set-default|import <file>|path]
  ${CLI_NAME} models [--fetch] [--provider <id>]
  ${CLI_NAME} sessions [list|show <id>]
  ${CLI_NAME} index [rebuild|search <query>]
  ${CLI_NAME} mcp [list|test]
  ${CLI_NAME} usage [--limit <n>]
  ${CLI_NAME} doctor

环境变量快速配置:
  DIMO_CODE_API_KEY / DIMO_CODE_BASE_URL / DIMO_CODE_MODEL / DIMO_CODE_PROVIDER_TYPE
  OPENAI_API_KEY / ANTHROPIC_API_KEY / GEMINI_API_KEY
`.trim();
}
