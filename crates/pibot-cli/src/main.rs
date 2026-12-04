use std::path::PathBuf;

use anyhow::{anyhow, Context};
use clap::{Args, Parser, Subcommand};
use pibot_core::BackendConfig;
use pibot_daemon::{client_base_url, load_config, RuntimeConfig};
use serde_json::{json, Value};

#[derive(Parser)]
#[command(
    name = "pibot",
    version,
    about = "Headless team of AI coding agents for a Raspberry Pi"
)]
struct Cli {
    /// Daemon base URL. Defaults to the bind address in the config file.
    #[arg(long, global = true)]
    server: Option<String>,
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Run the always-on daemon.
    Daemon {
        #[arg(long)]
        bind: Option<String>,
        #[arg(long)]
        data_dir: Option<PathBuf>,
    },
    /// Add, list, or remove agents.
    Agent {
        #[command(subcommand)]
        action: AgentCmd,
    },
    /// Send a message to an agent and print the reply.
    Send { name: String, text: String },
    /// List tasks, or add one with `tasks add`.
    Tasks(TasksArgs),
    /// Show recent daemon events.
    Logs {
        #[arg(short = 'n', default_value_t = 50)]
        limit: u32,
    },
}

#[allow(clippy::large_enum_variant)]
#[derive(Subcommand)]
enum AgentCmd {
    Add {
        name: String,
        #[arg(long)]
        role: String,
        #[arg(long)]
        command: Option<String>,
        #[arg(long)]
        arg: Vec<String>,
        #[arg(long)]
        openai_url: Option<String>,
        #[arg(long)]
        model: Option<String>,
        #[arg(long)]
        api_key_env: Option<String>,
        #[arg(long)]
        fallback_command: Option<String>,
        #[arg(long)]
        fallback_openai_url: Option<String>,
        #[arg(long)]
        fallback_model: Option<String>,
    },
    List,
    Rm {
        name: String,
    },
}

#[derive(Args)]
struct TasksArgs {
    #[command(subcommand)]
    action: Option<TasksAction>,
}

#[derive(Subcommand)]
enum TasksAction {
    Add {
        #[arg(long)]
        assignee: String,
        #[arg(long)]
        title: String,
        #[arg(long, default_value = "")]
        body: String,
    },
}

fn main() -> anyhow::Result<()> {
    let cli = Cli::parse();
    match cli.cmd {
        Cmd::Daemon { bind, data_dir } => run_daemon(bind, data_dir),
        other => {
            let server = cli.server;
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()?;
            runtime.block_on(dispatch(other, server))
        }
    }
}

fn run_daemon(bind: Option<String>, data_dir: Option<PathBuf>) -> anyhow::Result<()> {
    let mut config = load_config(None)?;
    if let Some(bind) = bind {
        config.bind = bind;
    }
    if let Some(data_dir) = data_dir {
        config.data_dir = Some(data_dir);
    }
    let runtime_config = RuntimeConfig::from_config(config);
    let threads = runtime_config.worker_threads;
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(threads)
        .enable_all()
        .build()?;
    runtime.block_on(pibot_daemon::run(runtime_config))?;
    Ok(())
}

async fn dispatch(cmd: Cmd, server: Option<String>) -> anyhow::Result<()> {
    let config = load_config(None)?;
    let base = client_base_url(&config, server.as_deref())?;
    match cmd {
        Cmd::Daemon { .. } => unreachable!("daemon is handled outside the client runtime"),
        Cmd::Agent { action } => match action {
            AgentCmd::Add {
                name,
                role,
                command,
                arg,
                openai_url,
                model,
                api_key_env,
                fallback_command,
                fallback_openai_url,
                fallback_model,
            } => {
                let backend = backend_from_flags(command, arg, openai_url, model, api_key_env)?;
                let fallback =
                    optional_backend(fallback_command, fallback_openai_url, fallback_model)?;
                let body = json!({
                    "name": name,
                    "role": role,
                    "backend": backend,
                    "fallback": fallback,
                });
                let created = send(&base, "POST", "/api/agents", Some(body)).await?;
                println!(
                    "added {} on {}",
                    created["name"].as_str().unwrap_or(&name),
                    created["backend"].as_str().unwrap_or("backend")
                );
            }
            AgentCmd::List => {
                let agents = send(&base, "GET", "/api/agents", None).await?;
                let agents = agents.as_array().cloned().unwrap_or_default();
                if agents.is_empty() {
                    println!("no agents");
                    return Ok(());
                }
                for agent in agents {
                    let fallback = agent["fallback"].as_str().unwrap_or("-");
                    println!(
                        "{}\t{}\t{}\tfallback={}",
                        agent["name"].as_str().unwrap_or("?"),
                        agent["active_slot"].as_str().unwrap_or("primary"),
                        agent["backend"].as_str().unwrap_or("?"),
                        fallback
                    );
                }
            }
            AgentCmd::Rm { name } => {
                send(&base, "DELETE", &format!("/api/agents/{name}"), None).await?;
                println!("removed {name}");
            }
        },
        Cmd::Send { name, text } => {
            let reply = send(
                &base,
                "POST",
                &format!("/api/agents/{name}/messages"),
                Some(json!({"text": text})),
            )
            .await?;
            println!("{}", reply["reply"].as_str().unwrap_or(""));
        }
        Cmd::Tasks(args) => match args.action {
            None => {
                let tasks = send(&base, "GET", "/api/tasks", None).await?;
                let tasks = tasks.as_array().cloned().unwrap_or_default();
                if tasks.is_empty() {
                    println!("no tasks");
                    return Ok(());
                }
                for task in tasks {
                    println!(
                        "{}\t{}\t{}\t{}",
                        task["status"].as_str().unwrap_or("?"),
                        task["assignee"].as_str().unwrap_or("?"),
                        task["title"].as_str().unwrap_or("?"),
                        task["id"].as_str().unwrap_or("")
                    );
                }
            }
            Some(TasksAction::Add {
                assignee,
                title,
                body,
            }) => {
                let task = send(
                    &base,
                    "POST",
                    "/api/tasks",
                    Some(json!({"assignee": assignee, "title": title, "body": body})),
                )
                .await?;
                println!(
                    "task {} {}",
                    task["status"].as_str().unwrap_or("?"),
                    task["id"].as_str().unwrap_or("")
                );
            }
        },
        Cmd::Logs { limit } => {
            let events = send(&base, "GET", &format!("/api/logs?limit={limit}"), None).await?;
            let events = events.as_array().cloned().unwrap_or_default();
            for event in events.iter().rev() {
                println!(
                    "{}\t{}\t{}",
                    event["created_at"].as_str().unwrap_or(""),
                    event["kind"].as_str().unwrap_or(""),
                    event["message"].as_str().unwrap_or("")
                );
            }
        }
    }
    Ok(())
}

fn backend_from_flags(
    command: Option<String>,
    args: Vec<String>,
    openai_url: Option<String>,
    model: Option<String>,
    api_key_env: Option<String>,
) -> anyhow::Result<BackendConfig> {
    match (command, openai_url) {
        (Some(command), None) => Ok(BackendConfig::Acp {
            command,
            args,
            env: Default::default(),
        }),
        (None, Some(base_url)) => Ok(BackendConfig::Openai {
            base_url,
            model: model.ok_or_else(|| anyhow!("--model is required with --openai-url"))?,
            api_key: None,
            api_key_env,
        }),
        _ => Err(anyhow!(
            "pass either --command or --openai-url with --model"
        )),
    }
}

fn optional_backend(
    command: Option<String>,
    openai_url: Option<String>,
    model: Option<String>,
) -> anyhow::Result<Option<BackendConfig>> {
    if command.is_none() && openai_url.is_none() {
        return Ok(None);
    }
    backend_from_flags(command, Vec::new(), openai_url, model, None).map(Some)
}

async fn send(base: &str, method: &str, path: &str, body: Option<Value>) -> anyhow::Result<Value> {
    let client = reqwest::Client::new();
    let url = format!("{base}{path}");
    let mut request = client.request(method.parse().context("http method")?, &url);
    if let Some(body) = body {
        request = request.json(&body);
    }
    let response = request.send().await.with_context(|| {
        format!("cannot reach the pibot daemon at {base}. Start it with `pibot daemon`.")
    })?;
    let status = response.status();
    if status == reqwest::StatusCode::NO_CONTENT {
        return Ok(Value::Null);
    }
    let text = response.text().await.context("read response")?;
    if !status.is_success() {
        return Err(anyhow!("{text}"));
    }
    if text.is_empty() {
        return Ok(Value::Null);
    }
    serde_json::from_str(&text).with_context(|| format!("response was not JSON: {text}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn flags_build_acp_and_openai_backends() {
        let acp =
            backend_from_flags(Some("claude-code-acp".into()), vec![], None, None, None).unwrap();
        assert!(matches!(acp, BackendConfig::Acp { .. }));
        let openai = backend_from_flags(
            None,
            vec![],
            Some("http://127.0.0.1:11434/v1".into()),
            Some("qwen".into()),
            Some("OLLAMA_API_KEY".into()),
        )
        .unwrap();
        assert!(matches!(openai, BackendConfig::Openai { .. }));
        assert!(backend_from_flags(None, vec![], None, None, None).is_err());
    }
}
