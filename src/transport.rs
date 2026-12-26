use crate::config::{Config, ID, Result, private};
use futures_util::StreamExt;
use serde_json::Value;
use std::{
    path::{Path, PathBuf},
    process::Stdio,
    sync::atomic::{AtomicBool, Ordering},
    time::Duration,
};
use tokio::{
    io::AsyncReadExt,
    process::{Child, Command},
    sync::Mutex,
    time::{sleep, timeout},
};

pub const HEADER: &str = "X-Strata-Loaded-Only";
pub const UNAVAILABLE: &str = "worker or verified transport unavailable";
pub const BLOCKED: &str = "generation disabled: Strata lacks anthropic_loaded_only v2";
// Fixed read-only inspection. The forwarding connection itself uses -N.
const PROBE: &str = r#"set -eu
unit='{unit}'
lock='{lock}'
test "$(cat "$lock")" = qwen
systemctl is-active --quiet "$unit"
systemctl show "$unit" -p InvocationID,MainPID,ExecMainStartTimestamp,NRestarts
pid=$(systemctl show "$unit" -p MainPID --value)
test "$pid" -gt 1
ps -p "$pid" -o pid=,lstart=
ps --ppid "$pid" -o pid=,lstart=,comm= | awk '$NF=="strata-host"{print; n++}END{if(n!=1)exit 1}'
"#;

#[derive(Clone, Copy)]
pub struct Ready {
    pub generation: u64,
    pub instance: Option<u128>,
    pub idle: bool,
}
pub struct Transport {
    cfg: Config,
    socket: PathBuf,
    ssh: PathBuf,
    client: reqwest::Client,
    origin: String,
    child: Mutex<Option<Child>>,
    identity: Mutex<Option<(String, u64, Option<u128>)>>,
    invalid: AtomicBool,
}
impl Transport {
    pub fn new(cfg: Config, dir: &Path, ssh: &Path) -> Result<Self> {
        let socket = dir.join("strata.sock");
        if socket.as_os_str().len() >= 104 || socket.to_str().is_none_or(|p| p.contains([':', '%']))
        {
            return Err("runtime socket path too long or unsupported");
        }
        let builder = reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .retry(reqwest::retry::never())
            .pool_max_idle_per_host(0)
            .connect_timeout(Duration::from_secs(cfg.limits.connect_seconds));
        let (builder, origin) = if let Some(gateway) = &cfg.gateway {
            let root = dir.parent().ok_or(UNAVAILABLE)?;
            let key = root.join("gateway.key");
            let ca = root.join("gateway.crt");
            private(root, true)?;
            private(&key, false)?;
            private(&ca, false)?;
            let key = std::fs::read_to_string(key).map_err(|_| "cannot read gateway.key")?;
            let key = key.trim();
            if key.len() != 64 || !key.bytes().all(|b| b.is_ascii_hexdigit()) {
                return Err("invalid gateway credential");
            }
            let mut auth = reqwest::header::HeaderValue::from_str(&format!("Bearer {key}"))
                .map_err(|_| UNAVAILABLE)?;
            auth.set_sensitive(true);
            let mut headers = reqwest::header::HeaderMap::new();
            headers.insert(reqwest::header::AUTHORIZATION, auth);
            let pem = std::fs::read(ca).map_err(|_| "cannot read gateway.crt")?;
            let cert = reqwest::Certificate::from_pem(&pem)
                .map_err(|_| "invalid gateway.crt; install the verified PEM trust anchor")?;
            (
                builder
                    .https_only(true)
                    .tls_built_in_root_certs(false)
                    .add_root_certificate(cert)
                    .default_headers(headers),
                format!("https://{}", gateway.ip),
            )
        } else {
            (
                builder.unix_socket(socket.clone()),
                "http://localhost".to_owned(),
            )
        };
        let client = builder.build().map_err(|_| UNAVAILABLE)?;
        Ok(Self {
            cfg,
            socket,
            ssh: ssh.into(),
            client,
            origin,
            child: Mutex::new(None),
            identity: Mutex::new(None),
            invalid: AtomicBool::new(false),
        })
    }
    fn command(&self) -> Command {
        let s = self.cfg.ssh.as_ref().expect("SSH transport");
        let mut cmd = Command::new(&self.ssh);
        cmd.env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("LC_ALL", "C")
            .kill_on_drop(true)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .args([
                "-F",
                "/dev/null",
                "-T",
                "-x",
                "-a",
                "-oBatchMode=yes",
                "-oIdentitiesOnly=yes",
                "-oIdentityAgent=none",
                "-oStrictHostKeyChecking=yes",
                "-oGlobalKnownHostsFile=/dev/null",
                "-oUpdateHostKeys=no",
                "-oControlMaster=no",
                "-oControlPath=none",
                "-oExitOnForwardFailure=yes",
                "-oForwardAgent=no",
                "-oForwardX11=no",
                "-oPermitLocalCommand=no",
                "-oServerAliveInterval=10",
                "-oServerAliveCountMax=2",
                "-oStreamLocalBindMask=0177",
                "-oStreamLocalBindUnlink=no",
            ])
            .arg(format!(
                "-oConnectTimeout={}",
                self.cfg.limits.connect_seconds
            ))
            .arg(format!("-oHostKeyAlias={}", s.host_key_alias))
            .arg(format!(
                "-oUserKnownHostsFile={}",
                s.known_hosts_file.display()
            ))
            .arg("-i")
            .arg(&s.identity_file);
        cmd
    }
    async fn tunnel(&self) -> Result<()> {
        let mut slot = self.child.lock().await;
        if let Some(c) = slot.as_mut() {
            if c.try_wait().map_err(|_| UNAVAILABLE)?.is_none() && self.socket.exists() {
                return Ok(());
            }
            let _ = c.kill().await;
        }
        use std::os::unix::fs::{FileTypeExt, MetadataExt};
        if let Ok(m) = std::fs::symlink_metadata(&self.socket) {
            if !m.file_type().is_socket()
                || std::os::unix::net::UnixStream::connect(&self.socket).is_ok()
            {
                return Err("unexpected Strata socket");
            }
            std::fs::remove_file(&self.socket).map_err(|_| UNAVAILABLE)?;
        }
        let mut c = self
            .command()
            .arg("-N")
            .arg("-L")
            .arg(format!(
                "{}:127.0.0.1:{}",
                self.socket.display(),
                self.cfg.ssh.as_ref().ok_or(UNAVAILABLE)?.remote_port
            ))
            .arg(&self.cfg.ssh.as_ref().ok_or(UNAVAILABLE)?.destination)
            .spawn()
            .map_err(|_| UNAVAILABLE)?;
        while !std::fs::symlink_metadata(&self.socket)
            .is_ok_and(|m| m.file_type().is_socket() && m.mode() & 0o077 == 0)
        {
            if c.try_wait().map_err(|_| UNAVAILABLE)?.is_some() {
                return Err(UNAVAILABLE);
            }
            sleep(Duration::from_millis(30)).await;
        }
        let m = std::fs::symlink_metadata(&self.socket).map_err(|_| UNAVAILABLE)?;
        if !m.file_type().is_socket() || m.mode() & 0o077 != 0 {
            return Err(UNAVAILABLE);
        }
        *slot = Some(c);
        Ok(())
    }
    async fn fingerprint(&self) -> Result<String> {
        let ssh = self.cfg.ssh.as_ref().ok_or(UNAVAILABLE)?;
        let probe = PROBE
            .replace("{unit}", &ssh.service_unit)
            .replace("{lock}", ssh.lock_path.to_str().ok_or(UNAVAILABLE)?);
        let mut child = self
            .command()
            .arg(&self.cfg.ssh.as_ref().ok_or(UNAVAILABLE)?.destination)
            .arg(probe)
            .stdout(Stdio::piped())
            .spawn()
            .map_err(|_| UNAVAILABLE)?;
        let mut out = String::new();
        child
            .stdout
            .take()
            .ok_or(UNAVAILABLE)?
            .take(2048)
            .read_to_string(&mut out)
            .await
            .map_err(|_| UNAVAILABLE)?;
        if !child.wait().await.map_err(|_| UNAVAILABLE)?.success()
            || !out.lines().any(|l| {
                l.strip_prefix("InvocationID=")
                    .is_some_and(|v| v.len() == 32 && v.bytes().all(|b| b.is_ascii_hexdigit()))
            })
            || !out.contains("MainPID=")
            || !out.contains("NRestarts=")
            || !out.contains("ExecMainStartTimestamp=")
            || !out.trim_end().ends_with("strata-host")
        {
            return Err(UNAVAILABLE);
        }
        Ok(out)
    }
    #[cfg(test)]
    pub fn use_loopback_fixture(&mut self, port: u16) {
        assert!(self.cfg.gateway.is_some());
        self.origin = format!("https://127.0.0.1:{port}");
    }
    pub fn post(&self, path: &str) -> reqwest::RequestBuilder {
        self.client.post(format!("{}{path}", self.origin))
    }
    async fn get(&self, path: &str) -> Result<Value> {
        let response = self
            .client
            .get(format!("{}{path}", self.origin))
            .send()
            .await
            .map_err(|e| {
                if self.cfg.gateway.is_some() {
                    gateway_error(&e)
                } else {
                    UNAVAILABLE
                }
            })?;
        if self.cfg.gateway.is_none() {
            if !response.status().is_success() {
                return Err(UNAVAILABLE);
            }
            return json(response, 4 * 1024 * 1024).await;
        }
        match response.status().as_u16() {
            200 => json(response, 4 * 1024 * 1024)
                .await
                .map_err(|_| "invalid or incomplete gateway capability response"),
            401 | 403 => Err("gateway authorization denied; check the scoped gateway.key"),
            404 => Err("gateway capability route missing; check the deployed gateway version"),
            409 | 503 => {
                Err("gateway reports Qwen4 unavailable; verify residency and the owner lock")
            }
            _ => Err("unexpected gateway capability HTTP status"),
        }
    }
    pub async fn status(&self) -> Result<Ready> {
        self.check(false).await
    }
    pub async fn probe(&self) -> Result<Ready> {
        self.check(true).await
    }
    async fn check(&self, reconnect: bool) -> Result<Ready> {
        if self.invalid.load(Ordering::Acquire) {
            return Err("worker changed; stop and recheck deployment");
        }
        timeout(
            Duration::from_secs(self.cfg.limits.connect_seconds),
            self.inspect(reconnect),
        )
        .await
        .map_err(|_| {
            if self.cfg.gateway.is_some() {
                "gateway readiness deadline exceeded"
            } else {
                UNAVAILABLE
            }
        })?
    }
    async fn inspect(&self, reconnect: bool) -> Result<Ready> {
        let mut identity = self.identity.lock().await;
        if self.invalid.load(Ordering::Acquire) {
            return Err("worker changed; stop and recheck deployment");
        }
        if let Some(gateway) = &self.cfg.gateway {
            let cap = self
                .get(&format!("/models/capabilities?model={ID}"))
                .await?;
            let worker = &cap["active_worker"];
            let guard = &cap["anthropic_loaded_only"];
            if cap["schema"] != 1
                || cap["runtime"] != "strata"
                || cap["model"] != ID
                || cap["max_body_bytes"] != 2097152
            {
                return Err(
                    "gateway capability contract mismatch; check model, runtime and body limit",
                );
            }
            if worker["source_commit"] != gateway.source_commit {
                return Err("gateway worker source revision differs from the configured pin");
            }
            if worker["model"] != ID
                || worker["max_context"] != self.cfg.model.context_tokens
                || worker["bounded_reasoning_version"] != 1
                || worker["unit"] != gateway.service_unit
                || worker["pid"].as_u64().is_none_or(|pid| pid <= 1)
            {
                return Err(
                    "gateway worker identity mismatch; verify model, context, runtime and service",
                );
            }
            let generation = guard["generation"]
                .as_u64()
                .filter(|n| *n > 0)
                .ok_or(BLOCKED)?;
            let instance = guarded_instance(guard, generation).ok_or(BLOCKED)?;
            let current = (worker["pid"].to_string(), generation, Some(instance));
            self.pin(&mut identity, current)?;
            return Ok(Ready {
                generation,
                instance: Some(instance),
                idle: false,
            });
        }
        if reconnect {
            self.tunnel().await?;
        } else {
            let mut child = self.child.lock().await;
            if child
                .as_mut()
                .ok_or(UNAVAILABLE)?
                .try_wait()
                .map_err(|_| UNAVAILABLE)?
                .is_some()
                || !self.socket.exists()
            {
                return Err(UNAVAILABLE);
            }
        }
        let (fingerprint, health, metrics) = tokio::try_join!(
            self.fingerprint(),
            self.get("/health"),
            self.get("/metrics")
        )?;
        let engine = &metrics["engine"];
        let live = &metrics["live"];
        let generation = engine["gen"]
            .as_u64()
            .filter(|v| *v > 0)
            .ok_or(UNAVAILABLE)?;
        let cap = &health["capabilities"]["anthropic_loaded_only"];
        let instance = guarded_instance(cap, generation);
        if health["status"] != "ok"
            || health["loaded"] != true
            || health["model"] != ID
            || health["max_context"] != 196608
            || health["images"] != false
            || engine["model"] != ID
            || engine["version"] != "0.1.89"
            || engine["max_context"] != 196608
            || engine["context"] != 196608
            || engine["images"] != false
            || !matches!(
                live["state"].as_str(),
                Some("idle" | "reading" | "generating")
            )
            || !live["queued"].is_u64()
        {
            return Err(UNAVAILABLE);
        }
        let current = (fingerprint, generation, instance);
        self.pin(&mut identity, current)?;
        Ok(Ready {
            generation,
            instance,
            idle: live["state"] == "idle" && live["queued"] == 0,
        })
    }
    fn pin(
        &self,
        identity: &mut Option<(String, u64, Option<u128>)>,
        current: (String, u64, Option<u128>),
    ) -> Result<()> {
        if identity.as_ref().is_some_and(|old| old != &current) {
            self.invalid.store(true, Ordering::Release);
            return Err("worker identity changed; stop and recheck deployment");
        }
        *identity = Some(current);
        Ok(())
    }
    pub async fn stop(&self) {
        if self.cfg.gateway.is_some() {
            return;
        }
        if let Some(mut c) = self.child.lock().await.take() {
            let _ = c.kill().await;
        }
        if self.socket.exists() && std::os::unix::net::UnixStream::connect(&self.socket).is_err() {
            use std::os::unix::fs::FileTypeExt;
            if std::fs::symlink_metadata(&self.socket).is_ok_and(|m| m.file_type().is_socket()) {
                let _ = std::fs::remove_file(&self.socket);
            }
        }
    }
}
// The error chain can contain peer-controlled text. Only return fixed messages.
fn gateway_error(error: &reqwest::Error) -> &'static str {
    if error.is_timeout() {
        return "gateway connection timed out";
    }
    let mut cause = std::error::Error::source(error);
    while let Some(err) = cause {
        if err.is::<native_tls::Error>() {
            return "gateway TLS handshake failed; check gateway.crt, IP SAN and serverAuth";
        }
        cause = err.source();
    }
    if error.is_connect() {
        return "gateway connection failed; check reachability and HTTPS service";
    }
    "gateway capability request failed"
}

fn guarded_instance(cap: &Value, generation: u64) -> Option<u128> {
    if cap["version"] != 2
        || cap["header"] != HEADER
        || cap["generation"] != generation
        || cap["quarantined"] != false
    {
        return None;
    }
    cap["instance"]
        .as_str()
        .filter(|s| {
            s.len() == 32
                && s.bytes()
                    .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
        })
        .and_then(|s| u128::from_str_radix(s, 16).ok())
        .filter(|v| *v != 0)
}
pub async fn json(response: reqwest::Response, limit: usize) -> Result<Value> {
    let mut stream = response.bytes_stream();
    let mut data = Vec::new();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(|_| UNAVAILABLE)?;
        if chunk.len() > limit - data.len() {
            return Err("upstream response exceeds limit");
        }
        data.extend_from_slice(&chunk);
    }
    serde_json::from_slice(&data).map_err(|_| "invalid upstream JSON")
}
