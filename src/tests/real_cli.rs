use super::*;
use std::time::Duration;

// Explicitly opt in to the installed CLI with an external, synthetic HTTPS fixture.
#[tokio::test(flavor = "multi_thread", worker_threads = 3)]
#[ignore = "requires the isolated macOS CLI and synthetic HTTPS fixture"]
async fn real_cli() {
    let project = std::env::current_dir().unwrap();
    assert_eq!(
        project,
        PathBuf::from(std::env::var_os("LLM_ROUTER_SYNTHETIC_PROJECT").unwrap())
    );
    assert_eq!(fs::read_dir(&project).unwrap().count(), 2);
    assert!(
        project.join("arithmetic.py").is_file() && project.join("test_arithmetic.py").is_file()
    );
    config::private(&project, true).unwrap();
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap().to_string().parse().unwrap();
    drop(listener);
    let (tmp, cfg, transport) = gateway_transport(120, Some(address));
    let root = tmp.path().canonicalize().unwrap();
    let dir = root.join("run");
    let task = tokio::spawn({
        let cfg = cfg.clone();
        let dir = dir.clone();
        async move { service::serve_with_transport(cfg, &dir, transport, true).await }
    });
    tokio::time::timeout(Duration::from_secs(15), async {
        while !dir.join("control.sock").exists() {
            assert!(!task.is_finished());
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
    let original = std::env::home_dir().unwrap();
    let result = launcher::launch(&cfg, &root.join("config.toml"), &original).await;
    let state = request(&dir, &cfg, "status").await.unwrap();
    println!("offline counters: {}", state);
    assert_eq!(request(&dir, &cfg, "stop").await.unwrap()["stopping"], true);
    task.await.unwrap().unwrap();
    assert!(!dir.join("control.sock").exists());
    assert_eq!(result.unwrap(), 0);
    assert_eq!(state["errors"], 0);
    assert_eq!(state["active"], 0);
    assert_eq!(state["generations"], 6);
    assert_eq!(state["requests"], 6);
}
