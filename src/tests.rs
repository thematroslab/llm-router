mod gateway_tls;
#[cfg(target_os = "macos")]
mod real_cli;

use super::*;
use crate::{
    router::{App, handle},
    transport::Transport,
};
use axum::{
    body::{Body, to_bytes},
    extract::State,
    http::{Request, StatusCode},
    response::Response,
};
use futures_util::StreamExt;
use serde_json::{Value, json};
use std::{fs, os::unix::fs::PermissionsExt, sync::Arc};
use tempfile::TempDir;

const SAMPLE: &str = include_str!("../examples/config.toml");
const EVENTS: &str = concat!(
    "event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"delta\":{\"type\":\"input_json_delta\",\"partial_json\":\"雪\"}}\n\n",
    "event: message_delta\ndata: {\"type\":\"message_delta\",\"usage\":{\"output_tokens\":4}}\n\n",
    "event: message_stop\ndata: {\"type\":\"message_stop\"}\n\n"
);
const PATH: &str = "/v1/messages";
const COUNT: &str = "/v1/messages/count_tokens";
struct Fixture {
    dir: TempDir,
    app: Arc<App>,
}
impl Fixture {
    fn new() -> Self {
        let dir = tempfile::Builder::new().prefix("lr").tempdir().unwrap();
        let path = dir.path();
        fs::set_permissions(path, fs::Permissions::from_mode(0o700)).unwrap();
        let key = path.join("test-key");
        fs::write(&key, "synthetic").unwrap();
        fs::set_permissions(&key, fs::Permissions::from_mode(0o600)).unwrap();
        let config = SAMPLE
            .replace("/absolute/path/to/identity", key.to_str().unwrap())
            .replace("/absolute/path/to/known_hosts", key.to_str().unwrap());
        let file = path.join("config.toml");
        fs::write(&file, config).unwrap();
        fs::set_permissions(&file, fs::Permissions::from_mode(0o600)).unwrap();
        let mut cfg = Config::read(&file).unwrap();
        cfg.limits.first_seconds = 12;
        cfg.limits.idle_seconds = 1;
        cfg.limits.connect_seconds = 8;
        let ssh = path.join("ssh");
        let fixture = include_str!("../tests/fixtures/ssh.py");
        #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
        let fixture = if std::path::Path::new("/Library/Developer/CommandLineTools/usr/bin/python3")
            .exists()
        {
            fixture.replace(
                "#!/usr/bin/env python3",
                "#!/usr/bin/arch -arm64 /Library/Developer/CommandLineTools/usr/bin/python3",
            )
        } else {
            fixture.replace(
                "#!/usr/bin/env python3",
                "#!/usr/bin/arch -arm64 /usr/bin/python3",
            )
        };
        fs::write(&ssh, fixture).unwrap();
        fs::set_permissions(&ssh, fs::Permissions::from_mode(0o700)).unwrap();
        fs::write(path.join("events"), EVENTS).unwrap();
        fs::write(path.join("mode"), "ready").unwrap();
        let transport = Transport::new(cfg.clone(), path, &ssh).unwrap();
        Self {
            dir,
            app: App::new(cfg, transport, "local-token".into()),
        }
    }
    fn mode(&self, m: &str) {
        fs::write(self.dir.path().join("mode"), m).unwrap();
    }
    fn calls(&self) -> String {
        fs::read_to_string(self.dir.path().join("calls")).unwrap_or_default()
    }
    async fn post(&self, path: &str, v: Value) -> Response {
        let req = Request::post(path)
            .header("host", self.app.cfg.listen.to_string())
            .header("authorization", "Bearer local-token")
            .header("x-account-id", "private-marker")
            .header("content-type", "application/json")
            .body(Body::from(v.to_string()))
            .unwrap();
        handle(State(self.app.clone()), req).await
    }
    async fn close(self) {
        self.app.transport.stop().await;
        assert!(!self.dir.path().join("violation").exists());
    }
}

// This opt-in fixture imports an independently staged, hash-verified Strata tree.
// The production router cannot select this transport or import Python.
fn strata(mode: &str) -> Fixture {
    let f = Fixture::new();
    let root = f.dir.path();
    let source = std::env::var("LLM_ROUTER_STRATA_SOURCE").unwrap();
    let python = std::env::var("LLM_ROUTER_STRATA_PYTHON").unwrap();
    assert!(
        std::path::Path::new(&source)
            .join("serve/test_loaded_only.py")
            .is_file()
    );
    assert!(std::path::Path::new(&python).is_absolute());
    fs::write(root.join("source"), source).unwrap();
    fs::write(
        root.join("ssh"),
        format!(
            "#!{python} -B\n{}",
            include_str!("../tests/fixtures/strata.py")
        ),
    )
    .unwrap();
    f.mode(mode);
    f
}

#[tokio::test]
#[ignore = "requires staged Strata candidate and private Python environment"]
async fn candidate_rejects_replaced_identity() {
    for mode in ["new-service", "new-generation"] {
        let f = strata(mode);
        let result = f.post(PATH, message()).await;
        assert_eq!(result.status(), 503, "{mode}");
        assert!(!f.dir.path().join("writes").exists());
        assert_eq!(f.calls().lines().filter(|p| *p == PATH).count(), 1);
        assert_eq!(f.post(PATH, message()).await.status(), 503);
        assert_eq!(f.calls().lines().filter(|p| *p == PATH).count(), 1);
        f.close().await;
    }
}

#[tokio::test]
#[ignore = "requires staged Strata candidate and private Python environment"]
async fn candidate_three_slots() {
    let f = strata("batch");
    let mut v = message();
    v["max_tokens"] = json!(64);
    let response = f.post(PATH, v).await;
    assert_eq!(response.status(), 200);
    assert!(data(response).await.contains("ok, done."));
    assert_eq!(f.calls().lines().filter(|p| *p == PATH).count(), 1);
    assert!(f.app.probe().await.unwrap().idle);
    f.close().await;
}

#[tokio::test]
#[ignore = "requires staged Strata candidate and private Python environment"]
async fn candidate_disconnect() {
    let f = strata("slow");
    let mut payload = message();
    payload["stream"] = json!(true);
    payload["max_tokens"] = json!(128);
    let mut stream = f.post(PATH, payload).await.into_body().into_data_stream();
    assert!(stream.next().await.unwrap().is_ok());
    let until = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while !f.dir.path().join("writes").exists() {
        assert!(std::time::Instant::now() < until);
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    drop(stream);
    assert!(f.app.busy());
    while !f.dir.path().join("finished").exists() {
        assert!(std::time::Instant::now() < until);
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    assert!(f.app.probe().await.unwrap().idle);
    assert!(!f.app.busy());
    assert_eq!(f.calls().lines().filter(|p| *p == PATH).count(), 1);
    f.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires staged Strata candidate and private Python environment"]
async fn candidate_fake_cli() {
    let f = strata("tools");
    let mut cfg = f.app.cfg.clone();
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    cfg.listen = listener.local_addr().unwrap().to_string().parse().unwrap();
    drop(listener);
    let dir = f.dir.path();
    let ssh = dir.join("ssh");
    let task = tokio::spawn({
        let cfg = cfg.clone();
        let dir = dir.to_owned();
        async move { service::serve(cfg, &dir, &ssh, true).await }
    });
    let state = tokio::time::timeout(std::time::Duration::from_secs(15), async {
        loop {
            assert!(!task.is_finished(), "fixture service failed to start");
            if let Ok(state) = request(dir, &cfg, "launch").await {
                break state;
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
    })
    .await
    .unwrap();
    let home = launcher::profile(dir).unwrap();
    let exe = dir.join("fake-cli");
    let python = std::env::var("LLM_ROUTER_STRATA_PYTHON").unwrap();
    fs::write(
        &exe,
        format!(
            "#!{python} -B\n{}",
            include_str!("../tests/fixtures/client.py")
        ),
    )
    .unwrap();
    fs::set_permissions(&exe, fs::Permissions::from_mode(0o700)).unwrap();
    fs::write(dir.join("synthetic.txt"), "fixture-only").unwrap();
    let cmd = launcher::cli(&exe, &home, &cfg, state["token"].as_str().unwrap());
    #[cfg(target_os = "macos")]
    let mut cmd = launcher::sandbox(cmd, dir, &cfg).unwrap();
    #[cfg(not(target_os = "macos"))]
    let mut cmd = cmd;
    let result = cmd.current_dir(dir).output().unwrap();
    let status = request(dir, &cfg, "status").await.unwrap();
    request(dir, &cfg, "cancel").await.unwrap();
    task.await.unwrap().unwrap();
    assert!(
        result.status.success(),
        "fake client failed: {}",
        String::from_utf8_lossy(&result.stderr)
    );
    assert_eq!(status["generations"], 4);
    assert_eq!(f.calls().lines().filter(|p| *p == PATH).count(), 4);
    assert_eq!(
        fs::read_to_string(dir.join("writes")).unwrap(),
        "1\n1\n1\n1\n"
    );
    for marker in [
        "synthetic-prompt-marker",
        "fixture-only",
        "private-marker",
        state["token"].as_str().unwrap(),
    ] {
        assert!(!status.to_string().contains(marker));
        assert!(!String::from_utf8_lossy(&result.stdout).contains(marker));
        assert!(!String::from_utf8_lossy(&result.stderr).contains(marker));
    }
    f.close().await;
}

fn message() -> Value {
    json!({"model":config::ID,"max_tokens":8,"messages":[{"role":"user","content":"test"}]})
}
async fn data(r: Response) -> String {
    String::from_utf8(to_bytes(r.into_body(), 65536).await.unwrap().to_vec()).unwrap()
}
#[tokio::test]
async fn config_permissions_ranges_and_duplicates() {
    let f = Fixture::new();
    let path = f.dir.path().join("config.toml");
    let config = fs::read_to_string(&path).unwrap();
    for invalid in [
        config.replace("127.0.0.1", "0.0.0.0"),
        config.replace("strata-qwen.service", "bad;cmd.service"),
        config.replace("strata-qwen.service", "-bad.service"),
        config.replace("/etc/strata/model-lock", "/tmp/../lock"),
        config.replace("/etc/strata/model-lock", "/tmp/$(bad)"),
        config.replace("18085", "80"),
        config.replace("18082", "443"),
        config.replace("49152", "49153"),
        config.replace("in_flight = 1", "in_flight = 2"),
        config.replace("user@server.example", "user@bad;command"),
        format!("{config}\nunknown = 1"),
        format!("{config}\n[model]\nid = 'other'"),
    ] {
        fs::write(&path, invalid).unwrap();
        assert!(Config::read(&path).is_err());
    }
    fs::write(&path, config).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
    assert!(Config::read(&path).is_err());
}
#[test]
fn claude_code_default_effort_and_late_system() {
    let fixture = Fixture::new();
    let mut input = message();
    input["output_config"] = json!({"effort":"high"});
    input["metadata"] = json!({"user_id":"private-marker"});
    input["stream"] = json!(true);
    input["system"] = json!([{"type":"text","text":"initial instructions"}]);
    input["messages"] = json!([
        {"role":"user","content":[{"type":"text","text":"first turn"}]},
        {"role":"system","content":"late context"},
        {"role":"assistant","content":[{"type":"tool_use","id":"call_1","name":"read","input":{}}]},
        {"role":"user","content":[{"type":"tool_result","tool_use_id":"call_1","content":"result"}]}
    ]);
    let mut expected = input.clone();
    expected["messages"][1]["role"] = json!("user");
    expected["thinking"] = json!({"type":"adaptive"});
    let fields = expected.as_object_mut().unwrap();
    fields.remove("metadata");
    fields.remove("output_config");
    for count in [false, true] {
        let mut request = input.clone();
        protocol::validate(&mut request, &fixture.app.cfg.model, count).unwrap();
        assert_eq!(request, expected);
    }
    input["thinking"] = json!({"type":"disabled"});
    protocol::validate(&mut input, &fixture.app.cfg.model, false).unwrap();
    assert_eq!(input["thinking"], json!({"type":"disabled"}));
}

#[test]
fn unsupported_claude_options_stay_blocked() {
    let fixture = Fixture::new();
    let model = &fixture.app.cfg.model;
    for value in [
        json!(null),
        json!({"effort":"low"}),
        json!({"effort":"high","format":{"type":"json_schema"}}),
        json!({"effort":"high","extra":true}),
        json!("high"),
    ] {
        let mut input = message();
        input["output_config"] = value;
        assert!(protocol::validate(&mut input, model, false).is_err());
    }
    for late in [
        json!({"role":"system","content":[{"type":"tool_use","id":"a","name":"read","input":{}}]}),
        json!({"role":"system","content":"extra","name":"unknown"}),
        json!({"role":"developer","content":"extra"}),
    ] {
        let mut input = message();
        input["messages"].as_array_mut().unwrap().push(late);
        assert!(protocol::validate(&mut input, model, false).is_err());
    }
    let mut input = message();
    input["messages"][0]["role"] = json!("system");
    assert!(protocol::validate(&mut input, model, false).is_err());
}

#[tokio::test]
async fn local_auth_and_allowlist() {
    let f = Fixture::new();
    for (key, val) in [
        ("origin", "https://bad.example"),
        ("cookie", "private-marker"),
        ("x-api-key", "local-token"),
        ("authorization", "Bearer local-token"),
        ("host", "bad.example"),
    ] {
        let req = Request::get("/status")
            .header("host", "127.0.0.1:18085")
            .header("authorization", "Bearer local-token")
            .header(key, val)
            .body(Body::empty())
            .unwrap();
        assert_eq!(handle(State(f.app.clone()), req).await.status(), 401);
    }
    for token in ["", "wrong"] {
        let req = Request::get("/status")
            .header("host", "127.0.0.1:18085")
            .header("authorization", token)
            .body(Body::empty())
            .unwrap();
        assert_eq!(handle(State(f.app.clone()), req).await.status(), 401);
    }
    for path in [
        "/load",
        "/unload",
        "/metrics",
        "/v1/messages/",
        "/v1/%6dessages",
        "/v1/messages?beta=false",
        "/v1/messages?beta=true&admin=1",
    ] {
        assert!(f.post(path, message()).await.status().is_client_error());
    }
    for (field, bad) in [
        ("model", json!("claude")),
        ("max_tokens", json!(0)),
        ("max_tokens", json!(49153)),
        ("max_tokens", json!(1.5)),
        ("stream", json!("true")),
        (
            "messages",
            json!([{"role":"user","content":[{"type":"image"}]}]),
        ),
    ] {
        let mut v = message();
        v[field] = bad;
        assert_eq!(f.post(PATH, v).await.status(), 400);
    }
    for (method, path, body, code) in [
        ("POST", PATH, "{", 400),
        ("DELETE", PATH, "{}", 404),
        ("POST", "/v1/models", "{}", 404),
        ("GET", "/v1/models?x=1", "{}", 400),
    ] {
        let req = Request::builder()
            .method(method)
            .uri(path)
            .header("host", "127.0.0.1:18085")
            .header("authorization", "Bearer local-token")
            .header("content-type", "application/json")
            .body(Body::from(body))
            .unwrap();
        assert_eq!(handle(State(f.app.clone()), req).await.status(), code);
    }
    let mut v = message();
    v["system"] = json!("a".repeat(f.app.cfg.limits.body_bytes));
    assert_eq!(f.post(PATH, v).await.status(), 413);
    assert!(f.calls().is_empty());
    f.close().await;
}
#[tokio::test]
async fn worker_fail_closed() {
    for mode in [
        "refused",
        "sleep",
        "wrong",
        "unlocked",
        "unguarded",
        "legacy",
        "stale",
        "quarantined",
        "busy",
        "queued",
    ] {
        let f = Fixture::new();
        f.mode(mode);
        let status = f.post(PATH, message()).await.status();
        assert_eq!(
            status,
            if matches!(mode, "busy" | "queued") {
                429
            } else {
                503
            },
            "{mode}"
        );
        assert!(f.calls().is_empty());
        f.close().await;
    }
}
#[tokio::test]
async fn identity_change_is_sticky() {
    for change in ["changed", "restart", "unguarded", "replacement"] {
        let f = Fixture::new();
        f.app.transport.probe().await.unwrap();
        f.mode(change);
        assert_eq!(f.post(PATH, message()).await.status(), 503);
        f.mode("ready");
        assert_eq!(f.post(PATH, message()).await.status(), 503);
        assert!(f.calls().is_empty());
        f.close().await;
    }
}
#[tokio::test]
async fn transport_reconnects_only_for_subsequent_requests() {
    let f = Fixture::new();
    f.app.transport.probe().await.unwrap();
    f.app.transport.stop().await;
    assert!(f.app.probe().await.is_err());
    assert!(!f.dir.path().join("strata.sock").exists());
    f.mode("refused");
    assert_eq!(f.post(PATH, message()).await.status(), 503);
    assert!(f.calls().is_empty());
    f.mode("ready");
    assert_eq!(f.post(PATH, message()).await.status(), 200);
    assert_eq!(f.calls().lines().filter(|p| *p == PATH).count(), 1);
    f.close().await;
}

#[tokio::test]
async fn unguarded_worker_only_allows_discovery_and_count() {
    let f = Fixture::new();
    f.mode("unguarded");
    assert_eq!(f.post(PATH, message()).await.status(), 503);
    assert_eq!(f.post(COUNT, message()).await.status(), 200);
    assert_eq!(f.calls().trim(), COUNT);
    assert_eq!(f.app.status(f.app.probe().await)["ready"], false);
    f.close().await;
}

#[tokio::test]
async fn count_and_exact_context() {
    let f = Fixture::new();
    f.mode("boundary");
    let mut v = message();
    v.as_object_mut().unwrap().remove("max_tokens");
    assert_eq!(
        data(f.post(COUNT, v).await).await,
        r#"{"input_tokens":196600}"#
    );
    assert_eq!(
        f.post("/v1/messages?beta=true", message()).await.status(),
        200
    );
    let mut v = message();
    v["max_tokens"] = json!(9);
    assert_eq!(f.post(PATH, v).await.status(), 400);
    assert_eq!(f.calls().lines().filter(|p| *p == PATH).count(), 1);
    f.close().await;
}
#[tokio::test]
async fn tool_result_and_usage() {
    let f = Fixture::new();
    let mut v = message();
    v["metadata"] = json!({"user_id":"private-marker"});
    v["tools"] =
        json!([{"name":"read","input_schema":{"type":"object","description":"x".repeat(100000)}}]);
    v["messages"] = json!([{"role":"user","content":"go"},{"role":"assistant","content":[{"type":"tool_use","id":"t1","name":"read","input":{}}]},
        {"role":"user","content":[{"type":"tool_result","tool_use_id":"t1","content":"done"}]}]);
    let result: Value = serde_json::from_str(&data(f.post(PATH, v.clone()).await).await).unwrap();
    assert_eq!(result["content"], v["messages"][2]["content"]);
    let status = f.app.status(f.app.probe().await);
    assert_eq!(status["output_tokens"], 4);
    assert!(!status.to_string().contains("local-token"));
    f.close().await;
}
#[test]
fn split_events_at_every_byte() {
    let mut parser = protocol::Events::default();
    for b in EVENTS.as_bytes() {
        parser.accept(&[*b], 1024).unwrap();
    }
    assert!(parser.stopped && parser.first);
    assert_eq!(parser.output, Some(4));
}
#[tokio::test]
async fn stream_and_backpressure() {
    let f = Fixture::new();
    let mut v = message();
    v["stream"] = json!(true);
    let response = f.post(PATH, v.clone()).await;
    assert_eq!(f.post(PATH, v).await.status(), 429);
    assert_eq!(
        data(response).await,
        format!("event: ping\ndata: {{\"type\":\"ping\"}}\n\n{EVENTS}")
    );
    assert!(!f.app.busy());
    f.close().await;
}
#[tokio::test]
async fn disconnect_requires_idle_and_no_retry() {
    let f = Fixture::new();
    f.mode("stall");
    let mut v = message();
    v["stream"] = json!(true);
    let mut body = f.post(PATH, v).await.into_body().into_data_stream();
    assert!(body.next().await.unwrap().is_ok());
    drop(body);
    assert!(f.app.busy());
    f.mode("busy");
    assert_eq!(f.post(PATH, message()).await.status(), 429);
    assert!(f.app.busy());
    f.mode("ready");
    f.app.probe().await.unwrap();
    assert!(!f.app.busy());
    assert_eq!(f.calls().lines().filter(|p| *p == PATH).count(), 1);
    f.close().await;
}
#[tokio::test]
async fn stream_failure_and_idle_timeout() {
    let f = Fixture::new();
    for mode in ["truncated", "stall", "stream_error"] {
        f.mode(mode);
        let mut v = message();
        v["stream"] = json!(true);
        let response = f.post(PATH, v).await;
        assert!(to_bytes(response.into_body(), 65536).await.is_err());
    }
    assert_eq!(f.calls().lines().filter(|p| *p == PATH).count(), 3);
    f.close().await;
}
#[tokio::test]
async fn errors_redirect_and_timeout() {
    let f = Fixture::new();
    for (mode, status) in [("error", 429), ("redirect", 502), ("timeout", 504)] {
        f.mode(mode);
        let r = f.post(PATH, message()).await;
        assert_eq!(r.status(), status);
        assert!(!data(r).await.contains("private-marker"));
    }
    assert_eq!(f.calls().lines().filter(|p| *p == PATH).count(), 3);
    f.close().await;
}
#[tokio::test]
async fn fake_cli_isolated_profile() {
    let f = Fixture::new();
    let root = f.dir.path();
    let normal = root.join(".claude");
    fs::create_dir(&normal).unwrap();
    let old = normal.join("settings.json");
    fs::write(&old, "original").unwrap();
    let home = launcher::profile(root).unwrap();
    let fake = root.join("claude");
    fs::write(&fake,r#"#!/bin/sh
test "$CLAUDE_CONFIG_DIR" = "$HOME/.claude" &&
test "$ANTHROPIC_AUTH_TOKEN" = local-token &&
test "$ANTHROPIC_MODEL" = "$CLAUDE_CODE_SUBAGENT_MODEL" &&
test "$ANTHROPIC_MODEL" = "$ANTHROPIC_SMALL_FAST_MODEL" &&
test "$CLAUDE_CODE_MAX_CONTEXT_TOKENS" = 196608 &&
test "$CLAUDE_CODE_MAX_OUTPUT_TOKENS" = 32000 &&
test "$CLAUDE_CODE_AUTO_COMPACT_WINDOW" = 140000 &&
test -z "$ANTHROPIC_API_KEY$CLAUDE_CODE_OAUTH_TOKEN$HTTPS_PROXY$AWS_PROFILE$OTEL_EXPORTER_OTLP_ENDPOINT"
"#).unwrap();
    fs::set_permissions(&fake, fs::Permissions::from_mode(0o700)).unwrap();
    let command = launcher::cli(&fake, &home, &f.app.cfg, "local-token");
    #[cfg(target_os = "macos")]
    let mut command = launcher::sandbox(command, root, &f.app.cfg).unwrap();
    #[cfg(not(target_os = "macos"))]
    let mut command = command;
    assert!(command.status().unwrap().success());
    assert_eq!(fs::read_to_string(old).unwrap(), "original");
    let settings: Value =
        serde_json::from_str(&fs::read_to_string(home.join(".claude/settings.json")).unwrap())
            .unwrap();
    assert_eq!(settings["modelPicker"]["replaceBuiltInOptions"], true);
    assert_eq!(settings["modelPicker"]["options"][0]["model"], config::ID);
    fs::write(home.join(".claude/settings.json"), "{}").unwrap();
    assert!(launcher::profile(root).is_err());
}
#[tokio::test]
async fn service_lock_control_and_cleanup() {
    let f = Fixture::new();
    let mut cfg = f.app.cfg.clone();
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    cfg.listen = listener.local_addr().unwrap().to_string().parse().unwrap();
    let dir = f.dir.path();
    let ssh = dir.join("ssh");
    assert!(service::serve(cfg.clone(), dir, &ssh, false).await.is_err());
    drop(listener);
    drop(std::os::unix::net::UnixListener::bind(dir.join("control.sock")).unwrap());
    fs::write(dir.join("pid"), "1").unwrap();
    let task = tokio::spawn({
        let cfg = cfg.clone();
        let dir = dir.to_owned();
        async move { service::serve(cfg, &dir, &ssh, false).await }
    });
    let status = tokio::time::timeout(std::time::Duration::from_secs(12), async {
        loop {
            assert!(
                !task.is_finished(),
                "service exited before control readiness"
            );
            if let Ok(s) = request(dir, &cfg, "launch").await {
                break s;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
    assert!(status["ready"] == true);
    assert!(
        service::serve(cfg.clone(), dir, &dir.join("ssh"), false)
            .await
            .is_err()
    );
    let token = status["token"].as_str().unwrap();
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let url = format!("http://{}/v1/models", cfg.listen);
    assert_eq!(
        client.get(&url).send().await.unwrap().status(),
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        client
            .get(&url)
            .bearer_auth(token)
            .send()
            .await
            .unwrap()
            .status(),
        200
    );
    assert_eq!(request(dir, &cfg, "launch").await.unwrap()["token"], token);
    f.mode("stall");
    let mut payload = message();
    payload["stream"] = json!(true);
    let response = client
        .post(format!("http://{}{PATH}", cfg.listen))
        .bearer_auth(token)
        .header("content-type", "application/json")
        .body(payload.to_string())
        .send()
        .await
        .unwrap();
    let mut stream = response.bytes_stream();
    assert!(stream.next().await.unwrap().is_ok());
    assert_eq!(request(dir, &cfg, "stop").await.unwrap()["stopping"], false);
    assert_eq!(
        request(dir, &cfg, "cancel").await.unwrap()["stopping"],
        true
    );
    assert!(stream.next().await.is_none_or(|v| v.is_err()));
    task.await.unwrap().unwrap();
    assert!(!dir.join("control.sock").exists() && !dir.join("strata.sock").exists());
    assert_eq!(request(dir, &cfg, "status").await, Err(STOPPED));
    assert!(std::net::TcpListener::bind(cfg.listen).is_ok());
    f.close().await;
}

#[test]
fn gateway_config_is_exclusive_and_pinned() {
    let f = Fixture::new();
    let path = f.dir.path().join("config.toml");
    let direct = fs::read_to_string(&path).unwrap();
    let gateway = format!(
        "[gateway]\nservice_unit = \"strata-qwen.service\"\nqueue_seconds_header = \"X-Test-Queue-Seconds\"\nqueue_ms_header = \"X-Test-Queue-Ms\"\nip = \"192.0.2.1\"\nsource_commit = \"{}\"\nqueue_seconds = 30\n",
        "a".repeat(40)
    );
    let cfg = format!(
        "{}{}[limits]{}",
        direct.split("[ssh]").next().unwrap(),
        gateway,
        direct
            .split("[limits]")
            .nth(1)
            .unwrap()
            .replace("8388608", "2097152")
    );
    fs::write(&path, &cfg).unwrap();
    assert!(Config::read(&path).unwrap().gateway.is_some());
    for invalid in [
        format!("{direct}\n{gateway}"),
        cfg.replace("192.0.2.1", "0.0.0.0"),
        cfg.replace("192.0.2.1", "example.org"),
        cfg.replace("192.0.2.1", "192.0.2.1:443"),
        cfg.replace("192.0.2.1", "224.0.0.1"),
        cfg.replace("X-Test-Queue-Seconds", "Authorization"),
        cfg.replace("X-Test-Queue-Ms", "X-Test-Queue-Ms\n"),
        cfg.replace("X-Test-Queue-Ms", "X-Test-Queue-Seconds"),
        cfg.replace("30", "0"),
        cfg.replace(&"a".repeat(40), "short"),
        cfg.replace("30", "1801"),
        cfg.replace("2097152", "2097153"),
    ] {
        fs::write(&path, invalid).unwrap();
        assert!(Config::read(&path).is_err());
    }
}

#[tokio::test]
#[ignore = "requires the offline HTTPS gateway fixture"]
async fn gateway_mixed_streams_and_independent_count() {
    let f = gateway_fixture(12);
    let mut payload = message();
    payload["stream"] = json!(true);
    let first = f.post(PATH, payload.clone()).await;
    assert_eq!(first.status(), 200);
    assert!(f.app.busy());
    let second = f.post(PATH, payload.clone());
    let count = f.post(COUNT, payload);
    let (first, second, count) = tokio::join!(data(first), second, count);
    assert!(first.contains("message_stop"));
    assert_eq!(count.status(), 200);
    assert_eq!(second.status(), 200);
    assert!(data(second).await.contains("message_stop"));
    assert!(!f.app.busy());
    assert_eq!(f.app.status(f.app.probe().await)["generations"], 2);
    f.close().await;
}

fn gateway_config(root: &std::path::Path) -> Config {
    let file = root.join("config.toml");
    let cfg = format!(
        "{}[gateway]\nservice_unit = \"strata-qwen.service\"\nqueue_seconds_header = \"X-Test-Queue-Seconds\"\nqueue_ms_header = \"X-Test-Queue-Ms\"\nip = \"192.0.2.1\"\nsource_commit = \"{}\"\nqueue_seconds = 5\n[limits]{}",
        SAMPLE.split("[ssh]").next().unwrap(),
        "a".repeat(40),
        SAMPLE
            .split("[limits]")
            .nth(1)
            .unwrap()
            .replace("8388608", "2097152")
    );
    fs::write(&file, cfg).unwrap();
    fs::set_permissions(&file, fs::Permissions::from_mode(0o600)).unwrap();
    Config::read(&file).unwrap()
}

fn gateway_transport(
    first_seconds: u64,
    listen: Option<std::net::SocketAddrV4>,
) -> (TempDir, Config, Transport) {
    let root = TempDir::new().unwrap();
    let dir = root.path().join("run");
    fs::set_permissions(root.path(), fs::Permissions::from_mode(0o700)).unwrap();
    fs::create_dir(&dir).unwrap();
    let mut cfg = gateway_config(root.path());
    if let Some(listen) = listen {
        cfg.listen = listen;
    }
    cfg.limits.first_seconds = first_seconds;
    let port = std::env::var("LLM_ROUTER_FIXTURE_PORT")
        .unwrap()
        .parse()
        .unwrap();
    let source = std::path::PathBuf::from(std::env::var("LLM_ROUTER_FIXTURE_DIR").unwrap());
    for name in ["gateway.key", "gateway.crt"] {
        let path = root.path().join(name);
        fs::copy(source.join(name), &path).unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(0o600)).unwrap();
    }
    let mut transport = Transport::new(cfg.clone(), &dir, std::path::Path::new("/no-ssh")).unwrap();
    transport.use_loopback_fixture(port);
    (root, cfg, transport)
}

fn gateway_fixture(first_seconds: u64) -> Fixture {
    let (dir, cfg, transport) = gateway_transport(first_seconds, None);
    let app = App::new(cfg, transport, "local-token".into());
    Fixture { dir, app }
}

#[tokio::test]
#[ignore = "requires the offline HTTPS gateway fixture"]
async fn gateway_body_limit_and_deadlines() {
    let f = gateway_fixture(1);
    let mut body = message();
    body["tools"] = json!([{"name":"read","input_schema":{"type":"object","description":""}}]);
    let limit = f.app.cfg.limits.body_bytes;
    let overhead = body.to_string().len();
    body["tools"][0]["input_schema"]["description"] = json!("x".repeat(limit - overhead));
    assert_eq!(body.to_string().len(), limit);
    assert_eq!(
        f.post(COUNT, body.clone()).await.status(),
        200,
        "exact body limit"
    );
    body["tools"][0]["input_schema"]["description"] = json!("x".repeat(limit - overhead + 1));
    assert_eq!(f.post(COUNT, body).await.status(), 413);
    let mut body = message();
    body["messages"][0]["content"] = json!("slow-body");
    assert_eq!(
        f.post(PATH, body).await.status(),
        504,
        "body after headers must respect the adjusted deadline"
    );
    assert!(!f.app.busy());
    f.close().await;
}

#[tokio::test]
#[ignore = "requires the offline HTTPS gateway fixture"]
async fn gateway_disconnect_only_own_request() {
    use tokio::{
        io::AsyncWriteExt,
        net::{TcpListener, TcpStream},
        time::{Duration, sleep, timeout},
    };
    let f = gateway_fixture(12);
    let mut payload = message();
    payload["stream"] = json!(true);
    payload["messages"][0]["content"] = json!("hold");
    let first = f.post(PATH, payload.clone()).await;
    assert_eq!(first.status(), 200);
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mut conn = TcpStream::connect(listener.local_addr().unwrap())
        .await
        .unwrap();
    let (socket, _) = listener.accept().await.unwrap();
    let worker = tokio::spawn(service::serve_connection(socket, f.app.clone()));
    payload["messages"][0]["content"] = json!("cancelled");
    let body = payload.to_string();
    let req = format!(
        "POST {PATH} HTTP/1.1\r\nHost: 127.0.0.1:18085\r\nAuthorization: Bearer local-token\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    );
    conn.write_all(req.as_bytes()).await.unwrap();
    let root = std::path::PathBuf::from(std::env::var("LLM_ROUTER_FIXTURE_DIR").unwrap());
    let wait = |name: &'static str| {
        let path = root.join(name);
        async move {
            timeout(Duration::from_secs(4), async {
                while !path.exists() {
                    sleep(Duration::from_millis(10)).await;
                }
            })
            .await
            .unwrap();
        }
    };
    wait("queued").await;
    payload["messages"][0]["content"] = json!("survivor");
    let app = f.app.clone();
    let survivor = tokio::spawn(async move {
        let req = Request::post(PATH)
            .header("host", "127.0.0.1:18085")
            .header("authorization", "Bearer local-token")
            .header("content-type", "application/json")
            .body(Body::from(payload.to_string()))
            .unwrap();
        handle(State(app), req).await
    });
    wait("survivor").await;
    drop(conn);
    wait("removed").await;
    timeout(Duration::from_secs(2), worker)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(f.app.status(f.app.probe().await)["active"], 2);
    fs::write(root.join("release"), "").unwrap();
    assert!(data(first).await.contains("message_stop"));
    assert!(data(survivor.await.unwrap()).await.contains("message_stop"));
    assert!(!f.app.busy());
    f.close().await;
}
