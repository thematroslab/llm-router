mod config;
mod launcher;
mod protocol;
mod router;
mod service;
#[cfg(test)]
mod tests;
mod transport;
use clap::{Parser, Subcommand};
use config::{Config, Result, directory, private};
use service::{STOPPED, request};
use std::path::PathBuf;

#[derive(Parser)]
#[command(version, about = "Loopback Swift Qwen4 router")]
struct RouterCli {
    #[arg(long)]
    config: Option<PathBuf>,
    #[command(subcommand)]
    command: RouterCommand,
}
#[derive(Subcommand)]
enum RouterCommand {
    Check,
    Serve {
        #[arg(long, hide = true)]
        launcher: bool,
    },
    /// Check local discovery and count a fixed synthetic message without generation
    Diagnose,
}
#[derive(Parser)]
#[command(
    name = "claude-local",
    version,
    about = "Isolated Swift Qwen4 Claude Code"
)]
struct LocalCli {
    #[command(subcommand)]
    command: Option<LocalCliCommand>,
}
#[derive(Subcommand)]
enum LocalCliCommand {
    Status,
    Stop {
        #[arg(long)]
        cancel: bool,
    },
}
async fn diagnose(cfg: &Config, dir: &std::path::Path) -> Result<()> {
    let state = request(dir, cfg, "launch").await?;
    let token = state["token"].as_str().ok_or("missing local token")?;
    let url = format!("http://{}", cfg.listen);
    let client = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .retry(reqwest::retry::never())
        .timeout(std::time::Duration::from_secs(
            cfg.limits.connect_seconds + 5,
        ))
        .build()
        .map_err(|_| "local client unavailable")?;
    for path in ["/health", "/v1/models", "/v1/messages/count_tokens"] {
        let req = if path.ends_with("count_tokens") {
            client.post(format!("{url}{path}")).header("content-type","application/json")
            .body(serde_json::json!({"model":config::ID,"messages":[{"role":"user","content":"synthetic marker"}]}).to_string())
        } else {
            client.get(format!("{url}{path}"))
        };
        let response = req
            .bearer_auth(token)
            .send()
            .await
            .map_err(|_| "local request failed")?;
        let code = response.status().as_u16();
        let data = transport::json(response, 65536).await?;
        match path {
            "/health" => println!("health HTTP {code}"),
            "/v1/models" if code == 200 && data["first_id"] == config::ID => {
                println!("model {}", config::ID)
            }
            "/v1/messages/count_tokens" if code == 200 && data["input_tokens"].is_u64() => {
                println!("input_tokens {}", data["input_tokens"])
            }
            _ => return Err("discovery or token count failed"),
        }
    }
    Ok(())
}
async fn run() -> Result<i32> {
    let original = std::env::home_dir().ok_or("missing home directory")?;
    let path = original.join(".config/llm-router/config.toml");
    if std::env::args_os().next().is_some_and(|a| {
        std::path::Path::new(&a)
            .file_name()
            .is_some_and(|n| n == "claude-local")
    }) {
        let cli = LocalCli::parse();
        let cfg = Config::read(&path)?;
        let dir = path.parent().unwrap().join("run");
        if !dir.exists() && cli.command.is_some() {
            println!("{STOPPED}");
            return Ok(0);
        }
        directory(&dir)?;
        let cmd = match cli.command {
            None => return launcher::launch(&cfg, &path, &original).await,
            Some(LocalCliCommand::Status) => "status",
            Some(LocalCliCommand::Stop { cancel: false }) => "stop",
            Some(LocalCliCommand::Stop { cancel: true }) => "cancel",
        };
        match request(&dir, &cfg, cmd).await {
            Err(STOPPED) => println!("{STOPPED}"),
            Err(e) => return Err(e),
            Ok(v) => {
                if cmd == "status" {
                    println!("{v}");
                } else if v["stopping"] != true {
                    return Err("active work; wait or use stop --cancel");
                } else {
                    let deadline = std::time::Instant::now()
                        + std::time::Duration::from_secs(cfg.limits.shutdown_seconds + 3);
                    while dir.join("strata.sock").exists() || dir.join("control.sock").exists() {
                        if std::time::Instant::now() >= deadline {
                            return Err("shutdown pending");
                        }
                        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
                    }
                    println!("{STOPPED}");
                }
            }
        }
    } else {
        let cli = RouterCli::parse();
        let path = cli.config.unwrap_or(path);
        let cfg = Config::read(&path)?;
        let dir = path.parent().unwrap().join("run");
        match cli.command {
            RouterCommand::Check => println!("configuration valid for {}", config::ID),
            RouterCommand::Serve { launcher } => {
                directory(&dir)?;
                service::serve(cfg, &dir, std::path::Path::new("/usr/bin/ssh"), launcher).await?;
            }
            RouterCommand::Diagnose => {
                private(&dir, true)?;
                diagnose(&cfg, &dir).await?;
            }
        }
    }
    Ok(0)
}
#[tokio::main]
async fn main() {
    match run().await {
        Ok(code) => std::process::exit(code),
        Err(e) => {
            eprintln!("llm-router: {e}");
            std::process::exit(if e == transport::BLOCKED { 3 } else { 1 })
        }
    }
}
