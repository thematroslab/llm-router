use serde::Deserialize;
use std::{
    fs,
    net::SocketAddrV4,
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
};

pub const ID: &str = "swift-qwen4-35b-a3b";
pub const LABEL: &str = "Swift Qwen4 · Local";
pub type Result<T> = std::result::Result<T, &'static str>;

#[derive(Clone, Deserialize, Hash)]
#[serde(deny_unknown_fields)]
pub struct Config {
    pub listen: SocketAddrV4,
    pub model: Model,
    pub ssh: Option<Ssh>,
    pub gateway: Option<Gateway>,
    pub limits: Limits,
}
#[derive(Clone, Deserialize, Hash)]
#[serde(deny_unknown_fields)]
pub struct Model {
    pub id: String,
    pub label: String,
    pub context_tokens: u64,
    pub max_output_tokens: u64,
}
#[derive(Clone, Deserialize, Hash)]
#[serde(deny_unknown_fields)]
pub struct Gateway {
    pub service_unit: String,
    pub queue_seconds_header: String,
    pub queue_ms_header: String,
    pub ip: std::net::Ipv4Addr,
    pub source_commit: String,
    pub queue_seconds: u64,
}
#[derive(Clone, Deserialize, Hash)]
#[serde(deny_unknown_fields)]
pub struct Ssh {
    pub service_unit: String,
    pub lock_path: PathBuf,
    pub destination: String,
    pub identity_file: PathBuf,
    pub known_hosts_file: PathBuf,
    pub host_key_alias: String,
    pub remote_port: u16,
}
#[derive(Clone, Deserialize, Hash)]
#[serde(deny_unknown_fields)]
pub struct Limits {
    pub body_bytes: usize,
    pub in_flight: usize,
    pub connect_seconds: u64,
    pub first_seconds: u64,
    pub idle_seconds: u64,
    pub total_seconds: u64,
    pub shutdown_seconds: u64,
}

pub fn private(path: &Path, directory: bool) -> Result<()> {
    let m = fs::symlink_metadata(path).map_err(|_| "missing private file or directory")?;
    if m.uid() != unsafe { libc::geteuid() }
        || m.mode() & 0o077 != 0
        || if directory { !m.is_dir() } else { !m.is_file() }
    {
        return Err("require owner-only regular file or directory (0600 or 0700)");
    }
    Ok(())
}
pub fn directory(path: &Path) -> Result<()> {
    use std::os::unix::fs::DirBuilderExt;
    if !path.exists() {
        fs::DirBuilder::new()
            .mode(0o700)
            .create(path)
            .map_err(|_| "cannot create private directory")?;
    }
    private(path, true)
}
fn name(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 253
        && !s.starts_with('-')
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
}
fn service_unit(value: &str) -> bool {
    name(value) && value.strip_suffix(".service").is_some_and(name)
}

fn queue_header(value: &str, suffix: &str) -> bool {
    let lower = value.to_ascii_lowercase();
    value.len() <= 128
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-')
        && lower.starts_with("x-")
        && lower.ends_with(suffix)
}

impl Config {
    pub fn read(path: &Path) -> Result<Self> {
        if !path.is_absolute() {
            return Err("use an absolute configuration path");
        }
        private(path.parent().ok_or("missing config directory")?, true)?;
        private(path, false)?;
        if fs::metadata(path).map_err(|_| "config unavailable")?.len() > 65536 {
            return Err("config too large");
        }
        let raw = fs::read_to_string(path).map_err(|_| "cannot read config")?;
        let config: Self = toml::from_str(&raw).map_err(|_| "invalid TOML, duplicate, unknown or missing fields, or wrong type. Compare examples/config.toml")?;
        config.validate()?;
        Ok(config)
    }
    fn validate(&self) -> Result<()> {
        if !self.listen.ip().is_loopback() || self.listen.port() < 1024 {
            return Err("listen must be IPv4 loopback on an unprivileged port");
        }
        let m = &self.model;
        if m.id != ID || m.label != LABEL {
            return Err("invalid model.id or model.label");
        }
        if m.context_tokens != 196608 || m.max_output_tokens != 49152 {
            return Err("invalid model.context_tokens or model.max_output_tokens");
        }
        match (&self.ssh, &self.gateway) {
            (Some(s), None) => s.validate()?,
            (None, Some(g))
                if service_unit(&g.service_unit)
                    && queue_header(&g.queue_seconds_header, "-queue-seconds")
                    && queue_header(&g.queue_ms_header, "-queue-ms")
                    && !g.ip.is_unspecified()
                    && !g.ip.is_multicast()
                    && !g.ip.is_broadcast()
                    && (1..=1800).contains(&g.queue_seconds)
                    && g.source_commit.len() == 40
                    && g.source_commit
                        .bytes()
                        .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase()) => {}
            _ => return Err("configure exactly one SSH or pinned gateway transport"),
        }
        let l = &self.limits;
        if !(1024..=16 * 1024 * 1024).contains(&l.body_bytes)
            || (self.gateway.is_some() && l.body_bytes > 2 * 1024 * 1024)
            || l.in_flight != 1
            || !(1..=30).contains(&l.connect_seconds)
            || !(1..=600).contains(&l.first_seconds)
            || !(1..=300).contains(&l.idle_seconds)
            || !(1..=7200).contains(&l.total_seconds)
            || l.total_seconds < l.first_seconds.max(l.idle_seconds)
            || !(1..=60).contains(&l.shutdown_seconds)
        {
            return Err("invalid limits. Check body_bytes, in_flight and timeouts against README");
        }
        Ok(())
    }
}

impl Ssh {
    fn validate(&self) -> Result<()> {
        let s = self;
        // These values are interpolated into a fixed remote shell command.
        if !service_unit(&s.service_unit)
            || !s.lock_path.to_str().is_some_and(|path| {
                path.len() <= 1024
                    && path.starts_with('/')
                    && path[1..]
                        .split('/')
                        .all(|part| name(part) && !matches!(part, "." | ".."))
            })
        {
            return Err("invalid ssh.service_unit or ssh.lock_path");
        }

        if s.remote_port != 18082
            || !name(&s.host_key_alias)
            || !s
                .destination
                .split_once('@')
                .is_some_and(|(u, h)| name(u) && name(h))
        {
            return Err("invalid ssh.destination, ssh.host_key_alias or ssh.remote_port");
        }
        for p in [&s.identity_file, &s.known_hosts_file] {
            if !p.is_absolute()
                || !p.to_str().is_some_and(|v| {
                    v.bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b"/._-".contains(&b))
                })
            {
                return Err(
                    "use absolute, literal ssh.identity_file and ssh.known_hosts_file paths",
                );
            }
            private(p, false)?;
        }
        Ok(())
    }
}
