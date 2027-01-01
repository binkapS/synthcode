//! Thin CLI frontend for synthcode (Apache-2.0).

use std::io::{self, Write};
use std::path::PathBuf;
use std::sync::atomic::AtomicBool;
use synthcode_channels::HarnessEvent;
use synthcode_config::{Config, PermissionMode};
use synthcode_core::{Harness, session};

const HELP: &str = "\
synthcode — minimal Rust code-editing harness (Apache-2.0)

USAGE:
  synthcode [OPTIONS] [PROMPT...]
  synthcode sessions
  synthcode config

OPTIONS:
  --provider <ID>     openai | anthropic | ollama | llamacpp | vllm | custom.<name>
  --model <MODEL>     Override model name
  --read-only         Force read-only mode
  --auto-edit         Allow workspace edits without prompting
  --format <FMT>      text (default) | json
  --max-steps <N>     Maximum tool loop iterations (default: 16)
  -h, --help          Show this help
";

pub fn run_from_env() -> i32 {
    match run() {
        Ok(code) => code,
        Err(e) => {
            eprintln!("synthcode error: {e}");
            1
        }
    }
}

fn run() -> Result<i32, Box<dyn std::error::Error>> {
    let mut pargs = pico_args::Arguments::from_env();

    if pargs.contains(["-h", "--help"]) {
        print!("{HELP}");
        return Ok(0);
    }

    let provider: Option<String> = pargs.opt_value_from_str("--provider")?;
    let model: Option<String> = pargs.opt_value_from_str("--model")?;
    let read_only = pargs.contains("--read-only");
    let auto_edit = pargs.contains("--auto-edit");
    let format: String = pargs
        .opt_value_from_str("--format")?
        .unwrap_or_else(|| "text".to_string());
    let max_steps: usize = pargs.opt_value_from_str("--max-steps")?.unwrap_or(16);

    let rest = pargs.finish();
    let workspace = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    let mut cfg = Config::load(&workspace)?;
    if read_only {
        cfg.permission_mode = PermissionMode::ReadOnly;
    } else if auto_edit {
        cfg.permission_mode = PermissionMode::AutoEdit;
    }

    if rest.is_empty() {
        print!("{HELP}");
        return Ok(0);
    }

    let first = rest[0].to_string_lossy();
    match first.as_ref() {
        "sessions" => {
            let ids = session::list_sessions();
            if ids.is_empty() {
                println!("No saved sessions.");
            } else {
                for id in ids {
                    println!("{id}");
                }
            }
            return Ok(0);
        }
        "config" => {
            let resolved = cfg.resolve_provider(provider.as_deref(), model.as_deref())?;
            println!(
                "provider: {} ({:?})\nbase_url: {}\nmodel: {}\nvoice: {} (stt: {})\nworktree_isolation_default: {}",
                resolved.id,
                resolved.kind,
                resolved.base_url,
                resolved.model,
                cfg.voice.default_voice,
                cfg.voice.stt_model,
                cfg.subagents.default_worktree_isolation,
            );
            return Ok(0);
        }
        _ => {}
    }

    let prompt = rest
        .iter()
        .map(|s| s.to_string_lossy())
        .collect::<Vec<_>>()
        .join(" ");

    let mut harness = Harness::new(cfg, workspace, provider.as_deref(), model.as_deref())?;
    let cancel = AtomicBool::new(false);
    let json_mode = format == "json";

    harness.run_turn(
        &prompt,
        &cancel,
        max_steps,
        &mut |evt| {
            if json_mode {
                if let Ok(line) = serde_json::to_string(&evt) {
                    println!("{line}");
                }
                return;
            }
            match evt {
                HarnessEvent::TokenDelta { text, .. } => {
                    print!("{text}");
                    let _ = io::stdout().flush();
                }
                HarnessEvent::ToolRequested { tool, summary, .. } => {
                    eprintln!("[tool] {tool}: {summary}");
                }
                HarnessEvent::ToolCompleted {
                    ok, output_summary, ..
                } => {
                    let tag = if ok { "ok" } else { "err" };
                    eprintln!("[{tag}] {output_summary}");
                }
                HarnessEvent::SubagentEvent {
                    subagent_id,
                    role,
                    status,
                    summary,
                    ..
                } => {
                    eprintln!("[subagent:{subagent_id}:{role}] {status} — {summary}");
                }
                HarnessEvent::DiffUpdated { path, .. } => {
                    eprintln!("[diff] updated {path}");
                }
                HarnessEvent::TurnFinished { stats, .. } => {
                    eprintln!(
                        "\n[done] {} tool call(s), {} ms",
                        stats.tool_calls, stats.duration_ms
                    );
                }
                HarnessEvent::Error { message, .. } => {
                    eprintln!("[error] {message}");
                }
                _ => {}
            }
        },
        &mut |_call_id, tool, preview| {
            eprint!("Allow '{tool}' with args {preview}? [y/N]: ");
            let _ = io::stderr().flush();
            let mut input = String::new();
            if io::stdin().read_line(&mut input).is_err() {
                return false;
            }
            matches!(input.trim().to_ascii_lowercase().as_str(), "y" | "yes")
        },
    );

    Ok(0)
}
