#![forbid(unsafe_code)]
use anyhow::{Result, bail, ensure};
use clap::{Parser, Subcommand};
use dimo_core::{
    config::{self, Config},
    runtime::{self, Event, Turn},
    session::{Store, new_id},
};
use serde_json::{Value, json};
use std::{
    io::{self, IsTerminal, Read, Write},
    path::PathBuf,
    process::ExitCode,
    time::{Duration, Instant},
};

#[derive(Parser)]
#[command(
    name = "dimo-code",
    version,
    about = "❯● Dimo Code · Rust 无头文本预览（无工具）",
    disable_version_flag = true
)]
struct Args {
    #[arg(short='v',long,action=clap::ArgAction::Version)]
    version: Option<bool>,
    #[command(subcommand)]
    command: Option<Command>,
    #[arg(short = 'C', long, global = true)]
    cwd: Option<PathBuf>,
    #[arg(short, long)]
    print: bool,
    #[arg(long,value_parser=["print","json"])]
    mode: Option<String>,
    #[arg(short, long, default_value = "")]
    model: String,
    #[arg(long, global = true)]
    provider: Option<String>,
    #[arg(long,value_parser=["off","low","medium","high","xhigh"])]
    thinking: Option<String>,
    #[arg(
        long,
        default_value = "You are Dimo Code, a coding assistant. No tools or workspace access are available."
    )]
    system: String,
    #[arg(long,conflicts_with_all=["resume","again"])]
    no_session: bool,
    #[arg(long)]
    no_index: bool,
    #[arg(long)]
    no_mcp: bool,
    /// 读取源会话，成功后保存为新分支
    #[arg(short,long,aliases=["session","fork"])]
    resume: Option<String>,
    #[arg(short = 'c', long = "continue", conflicts_with = "resume")]
    again: bool,
    prompt: Vec<String>,
}
#[derive(Subcommand)]
enum Command {
    Config {
        #[arg(default_value="show",value_parser=["path","show"])]
        action: String,
    },
    Models,
    Doctor,
    Sessions {
        #[command(subcommand)]
        action: Option<Sessions>,
    },
}
#[derive(Subcommand)]
enum Sessions {
    List,
    Show { id: String },
}

fn record(mut event: Value) -> Result<()> {
    event["ts"] = json!(chrono::Utc::now().to_rfc3339());
    writeln!(io::stdout().lock(), "{event}")?;
    Ok(())
}
fn prompt(args: &[String]) -> Result<String> {
    let mut text = args.join(" ");
    if !io::stdin().is_terminal() {
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let mut input = io::stdin().lock();
            let mut bytes = [0; 8192];
            loop {
                match input.read(&mut bytes) {
                    Ok(0) => break,
                    Ok(n) => {
                        if tx.send(Ok(bytes[..n].to_vec())).is_err() {
                            break;
                        }
                    }
                    Err(e) => {
                        let _ = tx.send(Err(e));
                        break;
                    }
                }
            }
        });
        let mut buf = vec![];
        if text.is_empty() {
            for part in rx {
                buf.extend(part?);
            }
        } else if let Ok(first) = rx.recv_timeout(Duration::from_millis(60)) {
            buf.extend(first?);
            for part in rx {
                buf.extend(part?);
            }
        }
        if !buf.is_empty() {
            text = format!("{}\n\n{text}", String::from_utf8(buf)?);
        }
    }
    ensure!(
        !text.trim().is_empty(),
        "请使用 -p <问题> 或管道输入，交互界面请使用 npm start"
    );
    Ok(text.trim().into())
}
fn execute(a: Args, ndjson: bool) -> Result<ExitCode> {
    let (home, path) = config::paths()?;
    let cwd = std::path::absolute(a.cwd.unwrap_or_else(|| ".".into()))?
        .components()
        .collect::<PathBuf>();
    ensure!(cwd.is_dir(), "工作目录无效");
    let store = Store::new(&home, cwd.clone())?;
    let mut out = io::stdout();
    match &a.command {
        Some(Command::Config { action }) if action == "path" => {
            writeln!(out, "{}", path.display())?;
            return Ok(ExitCode::SUCCESS);
        }
        Some(Command::Sessions { action }) => {
            match action {
                Some(Sessions::Show { id }) => {
                    for m in store.load(id)?.messages {
                        writeln!(out, "{m}")?
                    }
                }
                _ => {
                    for id in store.list()?.iter().take(30) {
                        writeln!(out, "{id}")?
                    }
                }
            }
            return Ok(ExitCode::SUCCESS);
        }
        _ => {}
    }
    let cfg = Config::load(&path)?;
    if let Some(cmd) = a.command {
        let providers = cfg
            .providers
            .iter()
            .filter(|p| a.provider.as_ref().is_none_or(|id| *id == p.id))
            .map(|p| p.summary())
            .collect::<Vec<_>>();
        ensure!(!providers.is_empty(), "供应商不存在");
        let data = match cmd {
            Command::Models => json!(providers),
            Command::Doctor => {
                json!({"version":env!("CARGO_PKG_VERSION"),"os":std::env::consts::OS,"arch":std::env::consts::ARCH,"configured":providers.iter().any(|p|p["configured"]==true),"tools":false})
            }
            _ => {
                json!({"providers":providers,"defaultProviderId":cfg.default_provider_id,"defaultModel":cfg.default_model,"thinking":cfg.thinking,"timeoutMs":cfg.timeout_ms})
            }
        };
        writeln!(out, "{}", serde_json::to_string_pretty(&data)?)?;
        return Ok(ExitCode::SUCCESS);
    }
    if !a.print && a.mode.is_none() && io::stdin().is_terminal() && io::stdout().is_terminal() {
        bail!("Rust 预览请指定 -p；完整 TUI 请使用 npm start")
    }
    let question = prompt(&a.prompt)?;
    let (provider, model) = cfg.select(a.provider.as_deref(), &a.model)?;
    let source = if a.again {
        store.list()?.into_iter().next()
    } else {
        a.resume
    };
    let mut history = source
        .as_deref()
        .map(|id| store.load(id))
        .transpose()?
        .unwrap_or_default();
    history
        .messages
        .push(json!({"role":"user","content":question}));
    let id = new_id();
    let start = Instant::now();
    if ndjson {
        record(
            json!({"type":"session_start","sessionId":id,"provider":provider.id,"model":model,"cwd":cwd}),
        )?;
        record(json!({"type":"llm_start","step":1,"provider":provider.id,"model":model}))?;
    }
    let turn = Turn {
        model,
        system: &a.system,
        thinking: a.thinking.as_deref().unwrap_or(&cfg.thinking),
        messages: &history.messages,
        timeout: Duration::from_millis(cfg.timeout_ms),
    };
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    let mut usage = None;
    let answer = rt.block_on(async {
        let task = runtime::run(provider, turn, |ev| {
            let (kind, text) = match ev {
                Event::Text(s) => ("text_delta", s),
                Event::Thinking(s) => ("thinking_delta", s),
                Event::Usage(u) => {
                    usage = Some(u);
                    return Ok(());
                }
            };
            if ndjson {
                record(json!({"type":kind,"text":text}))?;
            } else if kind == "text_delta" {
                let safe: String = text
                    .chars()
                    .filter(|c| !c.is_control() || matches!(c, '\n' | '\t'))
                    .collect();
                write!(out, "{safe}")?;
                out.flush()?;
            }
            Ok(())
        });
        tokio::select! {
            biased;
            signal=tokio::signal::ctrl_c()=>signal.map(|_|None).map_err(anyhow::Error::from),
            result=task=>result.map(Some)
        }
    })?;
    let Some(text) = answer else {
        if ndjson {
            record(json!({"type":"aborted"}))?;
        }
        return Ok(130.into());
    };
    history
        .messages
        .push(json!({"role":"assistant","content":text}));
    if !a.no_session {
        store.save(&id, &history)?;
    }
    if ndjson {
        if let Some(u) = usage {
            record(
                json!({"type":"usage","usage":u,"model":model,"elapsedMs":start.elapsed().as_millis()}),
            )?;
        }
        record(
            json!({"type":"turn_end","turns":1,"usage":usage.unwrap_or_default(),"text":text,"elapsedMs":start.elapsed().as_millis()}),
        )?;
    } else {
        writeln!(out)?;
    }
    Ok(ExitCode::SUCCESS)
}
fn main() -> ExitCode {
    let args = Args::parse();
    let json_mode = args.mode.as_deref() == Some("json");
    execute(args, json_mode).unwrap_or_else(|e| {
        if e.downcast_ref::<io::Error>()
            .is_some_and(|x| x.kind() == io::ErrorKind::BrokenPipe)
        {
            return ExitCode::SUCCESS;
        }
        if json_mode {
            let _ = record(json!({"type":"error","message":e.to_string()}));
        } else {
            eprintln!("dimo-code error: {e}");
        }
        ExitCode::FAILURE
    })
}
