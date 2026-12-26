use crate::{
    config::{Config, ID, LABEL, Result, directory, private},
    service::{STOPPED, request},
    transport::BLOCKED,
};
use serde_json::json;
use std::{
    fs::{self, OpenOptions},
    io::Write,
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::Duration,
};

pub(crate) fn profile(root: &Path) -> Result<PathBuf> {
    let home = root.join("profile");
    directory(&home)?;
    let dir = home.join(".claude");
    directory(&dir)?;
    let path = dir.join("settings.json");
    let settings = json!({"model":ID,"availableModels":[ID],"modelPicker":{"replaceBuiltInOptions":true,
        "options":[{"model":ID,"label":LABEL}]},"permissions":{"defaultMode":"default"},
        "autoCompactWindow":140000,"autoMemoryEnabled":false,"disableAllHooks":true,
        "alwaysThinkingEnabled":false,"enableAllProjectMcpServers":false});
    if !path.exists() {
        let mut file = OpenOptions::new()
            .create_new(true)
            .write(true)
            .mode(0o600)
            .open(&path)
            .map_err(|_| "cannot create isolated settings")?;
        file.write_all(settings.to_string().as_bytes())
            .map_err(|_| "cannot write isolated settings")?;
    }
    private(&path, false)?;
    if fs::read_to_string(&path)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        != Some(settings)
    {
        return Err("isolated settings differ; inspect profile/.claude/settings.json");
    }
    Ok(home)
}
pub(crate) fn cli(exe: &Path, home: &Path, cfg: &Config, token: &str) -> Command {
    let mut cmd = Command::new(exe);
    cmd.env_clear()
        .env("HOME", home)
        .env("CLAUDE_CONFIG_DIR", home.join(".claude"))
        .env(
            "PATH",
            "/opt/homebrew/bin:/usr/local/bin:/usr/bin:/bin:/usr/sbin:/sbin",
        )
        .env("ANTHROPIC_BASE_URL", format!("http://{}", cfg.listen))
        .env("ANTHROPIC_AUTH_TOKEN", token)
        .env("CLAUDE_CODE_MAX_CONTEXT_TOKENS", "196608")
        .env("CLAUDE_CODE_MAX_OUTPUT_TOKENS", "32000")
        .env("CLAUDE_CODE_AUTO_COMPACT_WINDOW", "140000")
        .env("CLAUDE_CODE_MAX_RETRIES", "0")
        .env("CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC", "1")
        .env("CLAUDE_CODE_DISABLE_EXPERIMENTAL_BETAS", "1")
        .env("CLAUDE_CODE_DISABLE_1M_CONTEXT", "1")
        .env("CLAUDE_CODE_DISABLE_TERMINAL_TITLE", "1")
        .env("CLAUDE_CODE_DISABLE_AUTO_MEMORY", "1")
        .env("CLAUDE_CODE_DISABLE_STRUCTURED_OUTPUTS", "1")
        .env("CLAUDE_CODE_DISABLE_FEATURE_FLAGS", "1")
        .env("CLAUDE_CODE_DISABLE_FEEDBACK_SURVEY", "1")
        .env("DISABLE_UPDATES", "1")
        .env("DISABLE_TELEMETRY", "1")
        .env("DISABLE_ERROR_REPORTING", "1")
        .env("DISABLE_LOGIN_COMMAND", "1")
        .env("DISABLE_LOGOUT_COMMAND", "1")
        .env("ENABLE_CLAUDEAI_MCP_SERVERS", "false")
        .env("CLAUDE_CODE_ENABLE_TELEMETRY", "0")
        .env("CLAUDE_CODE_ATTRIBUTION_HEADER", "0")
        .args([
            "--setting-sources",
            "user",
            "--strict-mcp-config",
            "--model",
            ID,
            "--permission-mode",
            "default",
        ]);
    for key in [
        "ANTHROPIC_MODEL",
        "ANTHROPIC_DEFAULT_MODEL",
        "ANTHROPIC_DEFAULT_OPUS_MODEL",
        "ANTHROPIC_DEFAULT_SONNET_MODEL",
        "ANTHROPIC_DEFAULT_HAIKU_MODEL",
        "ANTHROPIC_DEFAULT_FABLE_MODEL",
        "ANTHROPIC_SMALL_FAST_MODEL",
        "CLAUDE_CODE_SUBAGENT_MODEL",
    ] {
        cmd.env(key, ID);
    }
    for key in [
        "TERM",
        "LANG",
        "LC_CTYPE",
        "COLORTERM",
        "TMPDIR",
        "CLAUDE_CODE_TMPDIR",
        "XDG_CACHE_HOME",
    ] {
        if let Some(v) = std::env::var_os(key) {
            cmd.env(key, v);
        }
    }
    cmd
}
#[cfg(target_os = "macos")]
pub(crate) fn sandbox(cmd: Command, original: &Path, cfg: &Config) -> Result<Command> {
    let home = original
        .to_str()
        .filter(|p| !p.contains(['"', '\\', '\n']))
        .ok_or("unsupported home path")?;
    let exe = cmd
        .get_program()
        .to_str()
        .filter(|s| !s.contains(['"', '\\', '\n']))
        .ok_or("unsafe CLI path")?;
    let rules = format!(
        r#"(version 1)
(allow default)
(deny network*)
(deny file-read* file-write* (subpath "/Library/Keychains"))
(allow network-outbound (remote tcp "localhost:{}"))
(deny mach-lookup (global-name "com.apple.securityd") (global-name "com.apple.securityd.xpc") (global-name "com.apple.SecurityServer") (global-name "com.apple.security.agent") (global-name "com.apple.securityd.system") (global-name "com.apple.security.keychain"))
(deny file-read* file-write* (subpath "{home}/.claude") (literal "{home}/.claude.json")
 (subpath "{home}/Library/Keychains") (subpath "{home}/Library/Application Support/Claude Code") (subpath "{home}/Library/Caches/Claude") (subpath "{home}/Library/Application Support/Claude")
 (subpath "{home}/.ssh") (subpath "{home}/.aws"))
(allow file-read* (literal "{exe}"))
(deny file-write* (subpath "/Applications/Claude.app") (subpath "{home}/Library/Application Support/Claude")
 (literal "{home}/.local/bin/claude") (subpath "{home}/.config/llm-router"))
(allow file-write* (subpath "{home}/.config/llm-router/profile"))
(deny file-read* (literal "{home}/.config/llm-router/gateway.key") (literal "{home}/.config/llm-router/gateway.crt") (subpath "{home}/.config/llm-router/run") (literal "{home}/.config/llm-router/config.toml"))
"#,
        cfg.listen.port()
    );
    let mut isolated = Command::new("/usr/bin/sandbox-exec");
    isolated
        .env_clear()
        .envs(cmd.get_envs().filter_map(|(k, v)| v.map(|v| (k, v))))
        .args(["-p", &rules])
        .arg(cmd.get_program())
        .args(cmd.get_args());
    Ok(isolated)
}
pub async fn launch(cfg: &Config, config: &Path, original: &Path) -> Result<i32> {
    let root = config.parent().ok_or("missing config parent")?;
    let dir = root.join("run");
    let mut state = request(&dir, cfg, "launch").await;
    if state == Err(STOPPED) {
        use std::os::unix::process::CommandExt;
        let mut child =
            Command::new(std::env::current_exe().map_err(|_| "cannot resolve llm-router")?)
                .env_clear()
                .env("HOME", original)
                .arg("--config")
                .arg(config)
                .arg("serve")
                .arg("--launcher")
                .process_group(0)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .map_err(|_| "cannot start router")?;
        let until = std::time::Instant::now() + Duration::from_secs(cfg.limits.connect_seconds + 2);
        while state == Err(STOPPED) && std::time::Instant::now() < until {
            if let Some(exit) = child.try_wait().map_err(|_| "cannot inspect router")? {
                if exit.code() == Some(3) {
                    return Err(BLOCKED);
                }
                state = request(&dir, cfg, "launch").await;
                break;
            }
            tokio::time::sleep(Duration::from_millis(75)).await;
            state = request(&dir, cfg, "launch").await;
        }
        if state == Err(STOPPED) {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
    let status = state?;
    if status["ready"] != true {
        return Err(if status["reason"] == BLOCKED {
            BLOCKED
        } else {
            "worker unavailable or changed; check claude-local status"
        });
    }
    let token = status["token"]
        .as_str()
        .filter(|v| v.len() == 64 && v.bytes().all(|b| b.is_ascii_hexdigit()))
        .ok_or("invalid router token")?;
    let url = format!("http://{}/health", cfg.listen);
    let client = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .retry(reqwest::retry::never())
        .timeout(Duration::from_secs(cfg.limits.connect_seconds + 1))
        .build()
        .map_err(|_| "local client failed")?;
    let health = client
        .get(url)
        .bearer_auth(token)
        .send()
        .await
        .map_err(|_| "local router unreachable")?;
    if health.status() != 200 {
        return Err("router not ready");
    }
    if !cfg!(target_os = "macos") {
        return Err("Claude launcher requires macOS isolation");
    }
    let exe = original
        .join(".local/bin/claude")
        .canonicalize()
        .map_err(|_| "missing installed claude CLI")?;
    if !exe.starts_with(original.join("Library/Application Support/Claude/claude-code/2.1.358")) {
        return Err("unverified Claude Code version; check isolation and model settings");
    }
    for path in [
        "/Library/Application Support/Claude",
        "/Library/Preferences/com.anthropic.claudecode.plist",
        "/Library/Managed Preferences/com.anthropic.claudecode.plist",
    ] {
        if Path::new(path).exists() {
            return Err("managed Claude configuration detected; verify before launch");
        }
    }
    if let Ok(entries) = fs::read_dir("/Library/Managed Preferences") {
        for entry in entries.flatten() {
            if entry.path().join("com.anthropic.claudecode.plist").exists() {
                return Err("managed Claude configuration detected");
            }
        }
    }
    let home = profile(root)?;
    let cmd = cli(&exe, &home, cfg, token);
    #[cfg(target_os = "macos")]
    let mut cmd = sandbox(cmd, original, cfg)?;
    #[cfg(not(target_os = "macos"))]
    let mut cmd = cmd;
    let result = cmd.status().map_err(|_| "isolated CLI failed to launch")?;
    Ok(result.code().unwrap_or(1))
}
