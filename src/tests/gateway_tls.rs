use super::*;
use std::{process::Stdio, time::Duration};
use tokio::{
    io::{AsyncBufReadExt, BufReader, Lines},
    process::{Child, ChildStdout, Command},
    time::timeout,
};

const SCRIPT: &str = "tests/fixtures/gateway_tls.py";
const TLS_ERROR: &str = "gateway TLS handshake failed; check gateway.crt, IP SAN and serverAuth";

struct Gateway {
    process: Child,
    lines: Lines<BufReader<ChildStdout>>,
    port: u16,
}

impl Gateway {
    async fn start(root: &std::path::Path, name: &str) -> Self {
        let mut process = Command::new("python3")
            .args(["-B", SCRIPT])
            .arg(root)
            .arg(name)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let mut lines = BufReader::new(process.stdout.take().unwrap()).lines();
        let port = timeout(Duration::from_secs(10), lines.next_line())
            .await
            .unwrap()
            .unwrap()
            .unwrap()
            .parse()
            .unwrap();
        Self {
            process,
            lines,
            port,
        }
    }

    async fn finish(mut self) -> Vec<String> {
        drop(self.process.stdin.take());
        let line = timeout(Duration::from_secs(5), self.lines.next_line())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        assert!(self.process.wait().await.unwrap().success());
        serde_json::from_str(&line).unwrap()
    }
}

#[tokio::test]
async fn gateway_tls_readiness() {
    let temp = TempDir::new().unwrap();
    let root = temp.path().canonicalize().unwrap();
    fs::set_permissions(&root, fs::Permissions::from_mode(0o700)).unwrap();
    let dir = root.join("run");
    fs::create_dir(&dir).unwrap();
    let mut cfg = gateway_config(&root);
    cfg.gateway.as_mut().unwrap().queue_seconds = 300;
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    cfg.listen = listener.local_addr().unwrap().to_string().parse().unwrap();
    drop(listener);
    let key = root.join("gateway.key");
    fs::write(&key, "b".repeat(64)).unwrap();
    fs::set_permissions(&key, fs::Permissions::from_mode(0o600)).unwrap();
    let certs = root.join("certs");
    fs::create_dir(&certs).unwrap();
    assert!(
        Command::new("python3")
            .args(["-B", SCRIPT])
            .arg(&certs)
            .status()
            .await
            .unwrap()
            .success()
    );

    let transport = |cfg: &Config, port: u16| {
        let mut t = Transport::new(cfg.clone(), &dir, std::path::Path::new("/no-ssh")).unwrap();
        t.use_loopback_fixture(port);
        t
    };
    let ca = root.join("gateway.crt");
    for (identity, pin) in [("gateway", "other"), ("wrong-host", "ca")] {
        fs::copy(certs.join(format!("{pin}.crt")), &ca).unwrap();
        let gateway = Gateway::start(&certs, identity).await;
        let t = transport(&cfg, gateway.port);
        assert_eq!(
            service::serve_with_transport(cfg.clone(), &dir, t, true).await,
            Err(TLS_ERROR)
        );
        assert!(!dir.join("control.sock").exists());
        assert!(gateway.finish().await.is_empty());
    }
    fs::copy(certs.join("ca.crt"), &ca).unwrap();
    #[cfg(target_os = "macos")]
    {
        let gateway = Gateway::start(&certs, "ca").await;
        let t = transport(&cfg, gateway.port);
        assert_eq!(
            service::serve_with_transport(cfg.clone(), &dir, t, true).await,
            Err(TLS_ERROR)
        );
        assert!(gateway.finish().await.is_empty());
    }

    let gateway = Gateway::start(&certs, "gateway").await;
    let mut wrong_unit = cfg.clone();
    wrong_unit.gateway.as_mut().unwrap().service_unit = "other.service".into();
    let t = transport(&wrong_unit, gateway.port);
    assert_eq!(
        service::serve_with_transport(wrong_unit, &dir, t, true).await,
        Err("gateway worker identity mismatch; verify model, context, runtime and service")
    );
    let mut mismatch = cfg.clone();
    mismatch.gateway.as_mut().unwrap().source_commit = "d".repeat(40);
    let t = transport(&mismatch, gateway.port);
    assert_eq!(
        service::serve_with_transport(mismatch, &dir, t, true).await,
        Err("gateway worker source revision differs from the configured pin")
    );
    fs::write(&key, "e".repeat(64)).unwrap();
    let t = transport(&cfg, gateway.port);
    assert_eq!(
        service::serve_with_transport(cfg.clone(), &dir, t, true).await,
        Err("gateway authorization denied; check the scoped gateway.key")
    );
    fs::write(&key, "b".repeat(64)).unwrap();

    let t = transport(&cfg, gateway.port);
    let (result, ()) = tokio::join!(
        service::serve_with_transport(cfg.clone(), &dir, t, true),
        async {
            let status = timeout(Duration::from_secs(10), async {
                loop {
                    if dir.join("control.sock").exists() {
                        break request(&dir, &cfg, "status").await.unwrap();
                    }
                    tokio::time::sleep(Duration::from_millis(20)).await;
                }
            })
            .await
            .unwrap();
            assert_eq!(status["ready"], true);
            assert_eq!(status["generation"], 1);
            diagnose(&cfg, &dir).await.unwrap();
            let status = request(&dir, &cfg, "status").await.unwrap();
            assert_eq!(status["generations"], 0);
            assert_eq!(status["errors"], 0);
            assert_eq!(status["active"], 0);
            assert_eq!(status["counted_input_tokens"], 7);
            assert_eq!(request(&dir, &cfg, "stop").await.unwrap()["stopping"], true);
        }
    );
    result.unwrap();
    assert!(!dir.join("control.sock").exists());
    assert!(std::net::TcpListener::bind(cfg.listen).is_ok());
    let calls = gateway.finish().await;
    assert_eq!(calls.iter().filter(|p| p.as_str() == COUNT).count(), 1);
    assert!(
        calls
            .iter()
            .all(|p| p == COUNT || p.starts_with("/models/capabilities?model="))
    );

    let gateway = Gateway::start(&certs, "gateway").await;
    let t = transport(&cfg, gateway.port);
    let fixture = Fixture {
        dir: temp,
        app: App::new(cfg, t, "local-token".into()),
    };
    let reply = fixture.post(PATH, message()).await;
    assert_eq!(reply.status(), 200);
    assert_eq!(
        gateway
            .finish()
            .await
            .iter()
            .filter(|p| p.as_str() == PATH)
            .count(),
        1
    );
}
