use crate::{
    config::{Config, Result, private},
    router::{App, handle},
    transport::{Transport, UNAVAILABLE},
};
use axum::{body::Body, extract::State};
use hyper::{server::conn::http1, service::service_fn};
use hyper_util::rt::{TokioIo, TokioTimer};
use serde_json::{Value, json};
use std::{
    convert::Infallible,
    fs::{self, File, OpenOptions},
    hash::{DefaultHasher, Hash, Hasher},
    os::unix::fs::{FileTypeExt, OpenOptionsExt},
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, UnixListener, UnixStream},
    signal::unix::{SignalKind, signal},
    sync::Semaphore,
    task::JoinSet,
    time::timeout,
};

pub const STOPPED: &str = "router stopped";
fn token() -> Result<String> {
    use std::fmt::Write;
    let mut bytes = [0u8; 32];
    getrandom::fill(&mut bytes).map_err(|_| "no secure randomness")?;
    let mut token = String::new();
    for byte in bytes {
        write!(token, "{byte:02x}").unwrap();
    }
    Ok(token)
}
fn fingerprint(cfg: &Config) -> u64 {
    let mut h = DefaultHasher::new();
    cfg.hash(&mut h);
    h.finish()
}
fn lock(dir: &Path) -> Result<File> {
    let path = dir.join("instance.lock");
    let lock = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(&path)
        .map_err(|_| "cannot open instance lock")?;
    private(&path, false)?;
    lock.try_lock().map_err(|_| "router already running")?;
    Ok(lock)
}
struct Control(PathBuf);
impl Drop for Control {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}
fn control(dir: &Path) -> Result<(UnixListener, Control)> {
    let path = dir.join("control.sock");
    if let Ok(m) = fs::symlink_metadata(&path) {
        if !m.file_type().is_socket() || std::os::unix::net::UnixStream::connect(&path).is_ok() {
            return Err("unexpected control listener");
        }
        fs::remove_file(&path).map_err(|_| "cannot clean stale socket")?;
    }
    let listener = UnixListener::bind(&path).map_err(|_| "cannot bind private control socket")?;
    Ok((listener, Control(path)))
}
fn owner(s: &UnixStream) -> bool {
    s.peer_cred()
        .is_ok_and(|cred| cred.uid() == unsafe { libc::geteuid() })
}
pub async fn request(dir: &Path, cfg: &Config, cmd: &str) -> Result<Value> {
    let path = dir.join("control.sock");
    let mut stream = match UnixStream::connect(&path).await {
        Ok(s) if owner(&s) => s,
        Err(e)
            if matches!(
                e.kind(),
                std::io::ErrorKind::NotFound | std::io::ErrorKind::ConnectionRefused
            ) =>
        {
            return Err(STOPPED);
        }
        _ => return Err("cannot verify control peer"),
    };
    let lock = File::open(dir.join("instance.lock")).map_err(|_| "missing instance lock")?;
    if !matches!(lock.try_lock(), Err(std::fs::TryLockError::WouldBlock)) {
        return Err("unverified control listener");
    }
    let message = format!("{} {cmd}", fingerprint(cfg));
    let data = timeout(Duration::from_secs(cfg.limits.connect_seconds + 3), async {
        stream.write_all(message.as_bytes()).await?;
        stream.shutdown().await?;
        let mut data = vec![];
        stream.take(8192).read_to_end(&mut data).await?;
        Ok::<_, std::io::Error>(data)
    })
    .await
    .map_err(|_| "control timed out")?
    .map_err(|_| "control disconnected")?;
    let value: Value = serde_json::from_slice(&data).map_err(|_| "unexpected control service")?;
    if value["version"] != env!("CARGO_PKG_VERSION")
        || value["listen"] != cfg.listen.to_string()
        || value["model"] != crate::config::ID
    {
        return Err("unexpected router identity");
    }
    Ok(value)
}
async fn command(mut stream: UnixStream, app: &Arc<App>) -> bool {
    if !owner(&stream) {
        return false;
    }
    let mut request = String::new();
    if (&mut stream)
        .take(128)
        .read_to_string(&mut request)
        .await
        .is_err()
    {
        return false;
    }
    let Some((hash, cmd)) = request.split_once(' ') else {
        return false;
    };
    if hash.parse::<u64>().ok() != Some(fingerprint(&app.cfg)) {
        return false;
    }
    let mut result = match cmd {
        "status" | "launch" => app.status(app.probe().await),
        "stop" | "cancel" => app.status(Err(UNAVAILABLE)),
        _ => return false,
    };
    let stop = cmd == "cancel" || (cmd == "stop" && !app.busy());
    if stop {
        app.cancel.send_replace(true);
    }
    if cmd == "launch" {
        result["token"] = json!(app.token);
    }
    if cmd == "stop" || cmd == "cancel" {
        result["stopping"] = json!(stop);
    }
    let _ = stream.write_all(result.to_string().as_bytes()).await;
    stop
}
pub(crate) async fn serve_connection(stream: tokio::net::TcpStream, app: Arc<App>) {
    let mut cancel = app.cancel.subscribe();
    if *cancel.borrow() {
        return;
    }
    let service = service_fn(move |req: hyper::Request<hyper::body::Incoming>| {
        let app = app.clone();
        async move { Ok::<_, Infallible>(handle(State(app), req.map(Body::new)).await) }
    });
    let mut http = http1::Builder::new();
    http.timer(TokioTimer::new())
        .header_read_timeout(Duration::from_secs(10))
        .max_buf_size(32768)
        .keep_alive(false);
    let connection = http.serve_connection(TokioIo::new(stream), service);
    tokio::pin!(connection);
    tokio::select! {
        _=&mut connection=>(),
        _=cancel.changed()=>{connection.as_mut().graceful_shutdown();let _=connection.await;}
    }
}
pub async fn serve(cfg: Config, dir: &Path, ssh: &Path, require_guard: bool) -> Result<()> {
    let transport = Transport::new(cfg.clone(), dir, ssh)?;
    serve_with_transport(cfg, dir, transport, require_guard).await
}

pub(crate) async fn serve_with_transport(
    cfg: Config,
    dir: &Path,
    transport: Transport,
    require_guard: bool,
) -> Result<()> {
    let _lock = lock(dir)?;
    let listener = TcpListener::bind(cfg.listen)
        .await
        .map_err(|_| "cannot bind loopback; check port collision")?;
    let app = App::new(cfg, transport, token()?);
    let mut term = signal(SignalKind::terminate()).map_err(|_| "signal setup failed")?;
    let mut interrupt = signal(SignalKind::interrupt()).map_err(|_| "signal setup failed")?;
    let ready = match app.transport.probe().await {
        Ok(ready) => ready,
        Err(e) => {
            app.transport.stop().await;
            return Err(e);
        }
    };
    if require_guard && ready.instance.is_none() {
        app.transport.stop().await;
        return Err(crate::transport::BLOCKED);
    }
    let (control, _socket) = match control(dir) {
        Ok(c) => c,
        Err(e) => {
            app.transport.stop().await;
            return Err(e);
        }
    };
    let mut tasks = JoinSet::new();
    let permits = Arc::new(Semaphore::new(16));
    let result = loop {
        tokio::select! {
            _=term.recv()=>break Ok(()),
            _=interrupt.recv()=>break Ok(()),
            Some(_)=tasks.join_next(),if !tasks.is_empty()=>(),
            conn=listener.accept()=>{
                let Ok((stream,_))=conn else{break Err("loopback listener failed")};
                if let Ok(permit)=permits.clone().try_acquire_owned(){
                    let app=app.clone();
                    tasks.spawn(async move{let _permit=permit;serve_connection(stream,app).await;});
                }
            }
            conn=control.accept()=>{
                let Ok((stream,_))=conn else{break Err("control listener failed")};
                if timeout(Duration::from_secs(app.cfg.limits.connect_seconds+1),command(stream,&app)).await.unwrap_or(false){break Ok(());}
            }
        }
    };
    drop(listener);
    drop(control);
    app.cancel.send_replace(true);
    if timeout(
        Duration::from_secs(app.cfg.limits.shutdown_seconds),
        async { while tasks.join_next().await.is_some() {} },
    )
    .await
    .is_err()
    {
        tasks.shutdown().await;
    }
    app.transport.stop().await;
    result
}
