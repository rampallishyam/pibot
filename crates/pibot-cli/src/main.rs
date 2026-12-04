use std::collections::BTreeMap;
use std::path::PathBuf;

use anyhow::{anyhow, Context};
use clap::{Args, Parser, Subcommand};
use pibot_core::BackendConfig;
use pibot_daemon::{
    api_token_path, client_api_token, client_base_url, load_config, resolve_data_dir, RuntimeConfig,
};
use serde_json::{json, Value};

#[derive(Parser)]
#[command(
    name = "pibot",
    version,
    about = "Headless team of AI coding agents for a Raspberry Pi"
)]
struct Cli {
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Args, Clone)]
struct Remote {
    /// Daemon base URL. Defaults to the bind address in the config file.
    #[arg(long)]
    server: Option<String>,
}

#[derive(Subcommand)]
enum Cmd {
    /// Run the always-on daemon.
    Daemon {
        #[arg(long)]
        bind: Option<String>,
        #[arg(long)]
        data_dir: Option<PathBuf>,
        /// Disable API authentication. Anyone who can reach the daemon can register an agent and run a command.
        #[arg(long)]
        insecure: bool,
    },
    /// Add, list, or remove agents.
    Agent {
        #[command(flatten)]
        remote: Remote,
        #[command(subcommand)]
        action: AgentCmd,
    },
    /// Send a message to an agent and print the reply.
    Send {
        #[command(flatten)]
        remote: Remote,
        name: String,
        text: String,
    },
    /// List tasks, or add one with `tasks add`.
    Tasks {
        #[command(flatten)]
        remote: Remote,
        #[command(subcommand)]
        action: Option<TasksAction>,
    },
    /// Show recent daemon events.
    Logs {
        #[command(flatten)]
        remote: Remote,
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
        /// Environment entry for an ACP agent, as KEY=VAL. Repeat for more.
        #[arg(long = "env", value_name = "KEY=VAL")]
        env: Vec<String>,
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
    /// Return an agent to its primary backend.
    Reset {
        name: String,
    },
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
        Cmd::Daemon {
            bind,
            data_dir,
            insecure,
        } => run_daemon(bind, data_dir, insecure),
        other => {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()?;
            runtime.block_on(dispatch(other))
        }
    }
}

fn run_daemon(
    bind: Option<String>,
    data_dir: Option<PathBuf>,
    insecure: bool,
) -> anyhow::Result<()> {
    let mut config = load_config(None)?;
    if let Some(bind) = bind {
        config.bind = bind;
    }
    if let Some(data_dir) = data_dir {
        config.data_dir = Some(data_dir);
    }
    let runtime_config = RuntimeConfig::from_config(config).insecure(insecure);
    let threads = runtime_config.worker_threads;
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(threads)
        .enable_all()
        .build()?;
    runtime.block_on(pibot_daemon::run(runtime_config))?;
    Ok(())
}

async fn dispatch(cmd: Cmd) -> anyhow::Result<()> {
    let config = load_config(None)?;
    let token = client_api_token(&config)?;
    let data_dir = resolve_data_dir(&config);
    let remote = match &cmd {
        Cmd::Agent { remote, .. } => remote.clone(),
        Cmd::Send { remote, .. } => remote.clone(),
        Cmd::Tasks { remote, .. } => remote.clone(),
        Cmd::Logs { remote, .. } => remote.clone(),
        Cmd::Daemon { .. } => unreachable!("daemon is handled outside the client runtime"),
    };
    let base = client_base_url(&config, remote.server.as_deref())?;
    let token = token.as_deref();
    let token_file = api_token_path(&data_dir);
    match cmd {
        Cmd::Daemon { .. } => unreachable!("daemon is handled outside the client runtime"),
        Cmd::Agent { action, .. } => match action {
            AgentCmd::Add {
                name,
                role,
                command,
                arg,
                env,
                openai_url,
                model,
                api_key_env,
                fallback_command,
                fallback_openai_url,
                fallback_model,
            } => {
                let backend =
                    backend_from_flags(command, arg, env, openai_url, model, api_key_env)?;
                let fallback =
                    optional_backend(fallback_command, fallback_openai_url, fallback_model)?;
                let body = json!({
                    "name": name,
                    "role": role,
                    "backend": backend,
                    "fallback": fallback,
                });
                let created =
                    send(&base, token, &token_file, "POST", "/api/agents", Some(body)).await?;
                let label = created["active_backend"]
                    .as_str()
                    .or(created["backend"].as_str())
                    .unwrap_or("backend");
                println!(
                    "added {} on {label}",
                    created["name"].as_str().unwrap_or(&name)
                );
            }
            AgentCmd::List => {
                let agents = send(&base, token, &token_file, "GET", "/api/agents", None).await?;
                let agents = agents.as_array().cloned().unwrap_or_default();
                if agents.is_empty() {
                    println!("no agents");
                    return Ok(());
                }
                for agent in agents {
                    let fallback = agent["fallback"].as_str().unwrap_or("-");
                    println!(
                        "{}\t{}\t{}\tprimary={}\tfallback={}",
                        agent["name"].as_str().unwrap_or("?"),
                        agent["active_slot"].as_str().unwrap_or("primary"),
                        agent["active_backend"]
                            .as_str()
                            .or(agent["backend"].as_str())
                            .unwrap_or("?"),
                        agent["backend"].as_str().unwrap_or("?"),
                        fallback
                    );
                }
            }
            AgentCmd::Rm { name } => {
                send(
                    &base,
                    token,
                    &token_file,
                    "DELETE",
                    &format!("/api/agents/{name}"),
                    None,
                )
                .await?;
                println!("removed {name}");
            }
            AgentCmd::Reset { name } => {
                let agent = send(
                    &base,
                    token,
                    &token_file,
                    "POST",
                    &format!("/api/agents/{name}/reset-backend"),
                    None,
                )
                .await?;
                println!(
                    "{name} active {}",
                    agent["active_backend"].as_str().unwrap_or("primary")
                );
            }
        },
        Cmd::Send { name, text, .. } => {
            let reply = send(
                &base,
                token,
                &token_file,
                "POST",
                &format!("/api/agents/{name}/messages"),
                Some(json!({"text": text})),
            )
            .await?;
            println!("{}", reply["reply"].as_str().unwrap_or(""));
        }
        Cmd::Tasks { action, .. } => match action {
            None => {
                let tasks = send(&base, token, &token_file, "GET", "/api/tasks", None).await?;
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
                    token,
                    &token_file,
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
        Cmd::Logs { limit, .. } => {
            let events = send(
                &base,
                token,
                &token_file,
                "GET",
                &format!("/api/logs?limit={limit}"),
                None,
            )
            .await?;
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
    env: Vec<String>,
    openai_url: Option<String>,
    model: Option<String>,
    api_key_env: Option<String>,
) -> anyhow::Result<BackendConfig> {
    match (command, openai_url) {
        (Some(command), None) => Ok(BackendConfig::Acp {
            command,
            args,
            env: parse_env(&env)?,
        }),
        (None, Some(base_url)) => {
            if !env.is_empty() {
                return Err(anyhow!(
                    "--env is for ACP agents; use --api-key-env for HTTP"
                ));
            }
            Ok(BackendConfig::Openai {
                base_url,
                model: model.ok_or_else(|| anyhow!("--model is required with --openai-url"))?,
                api_key: None,
                api_key_env,
            })
        }
        _ => Err(anyhow!(
            "pass either --command or --openai-url with --model"
        )),
    }
}

fn parse_env(pairs: &[String]) -> anyhow::Result<BTreeMap<String, String>> {
    let mut env = BTreeMap::new();
    for pair in pairs {
        let Some((key, value)) = pair.split_once('=') else {
            return Err(anyhow!("--env must be KEY=VAL, got {pair}"));
        };
        if key.is_empty() {
            return Err(anyhow!("--env key is empty in {pair}"));
        }
        env.insert(key.to_string(), value.to_string());
    }
    Ok(env)
}

fn optional_backend(
    command: Option<String>,
    openai_url: Option<String>,
    model: Option<String>,
) -> anyhow::Result<Option<BackendConfig>> {
    if command.is_none() && openai_url.is_none() {
        return Ok(None);
    }
    backend_from_flags(command, Vec::new(), Vec::new(), openai_url, model, None).map(Some)
}

async fn send(
    base: &str,
    token: Option<&str>,
    token_file: &std::path::Path,
    method: &str,
    path: &str,
    body: Option<Value>,
) -> anyhow::Result<Value> {
    let client = reqwest::Client::new();
    let url = format!("{base}{path}");
    let mut request = client.request(method.parse().context("http method")?, &url);
    if let Some(token) = token {
        request = request.bearer_auth(token);
    }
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
    if status == reqwest::StatusCode::UNAUTHORIZED {
        return Err(anyhow!(
            "{text}\nThe daemon requires a bearer token. Set PIBOT_TOKEN, set `token` in the config, or read {}.",
            token_file.display()
        ));
    }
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
        let acp = backend_from_flags(
            Some("claude-code-acp".into()),
            vec![],
            vec!["FOO=bar".into()],
            None,
            None,
            None,
        )
        .unwrap();
        match acp {
            BackendConfig::Acp { env, .. } => {
                assert_eq!(env.get("FOO").map(String::as_str), Some("bar"))
            }
            BackendConfig::Openai { .. } => panic!("expected acp"),
        }
        let openai = backend_from_flags(
            None,
            vec![],
            vec![],
            Some("https://api.x.ai/v1".into()),
            Some("grok-4-fast".into()),
            Some("XAI_API_KEY".into()),
        )
        .unwrap();
        match openai {
            BackendConfig::Openai {
                base_url,
                model,
                api_key_env,
                api_key,
            } => {
                assert_eq!(base_url, "https://api.x.ai/v1");
                assert_eq!(model, "grok-4-fast");
                assert_eq!(api_key_env.as_deref(), Some("XAI_API_KEY"));
                assert!(api_key.is_none());
            }
            BackendConfig::Acp { .. } => panic!("expected openai"),
        }
        assert!(backend_from_flags(None, vec![], vec![], None, None, None).is_err());
        assert!(backend_from_flags(
            Some("cmd".into()),
            vec![],
            vec!["not-a-pair".into()],
            None,
            None,
            None,
        )
        .is_err());
    }
}
