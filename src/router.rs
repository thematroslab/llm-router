use crate::{
    config::{Config, ID, LABEL},
    protocol::{self, Events},
    transport::{self, BLOCKED, HEADER, Ready, Transport, UNAVAILABLE},
};
use axum::{
    Json,
    body::{Body, to_bytes},
    extract::{Request, State},
    http::{Method, StatusCode, header},
    response::{IntoResponse, Response},
};
use futures_util::StreamExt;
use serde_json::{Value, json};
use std::{
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};
use subtle::ConstantTimeEq;
use tokio::{
    sync::{OwnedSemaphorePermit, Semaphore, watch},
    time::{timeout, timeout_at},
};

#[derive(Default)]
struct Stats {
    requests: u64,
    failures: u64,
    generations: u64,
    input: Option<u64>,
    output: Option<u64>,
    first_ms: Option<u128>,
    total_ms: Option<u128>,
}
pub struct App {
    pub cfg: Config,
    pub transport: Transport,
    pub token: String,
    work: Arc<Semaphore>,
    active: AtomicUsize,
    uncertain: AtomicBool,
    stats: Mutex<Stats>,
    pub cancel: watch::Sender<bool>,
}
impl App {
    pub fn new(cfg: Config, transport: Transport, token: String) -> Arc<Self> {
        Arc::new(Self {
            cfg,
            transport,
            token,
            work: Arc::new(Semaphore::new(1)),
            active: AtomicUsize::new(0),
            uncertain: AtomicBool::new(false),
            stats: Mutex::default(),
            cancel: watch::channel(false).0,
        })
    }
    pub fn busy(&self) -> bool {
        self.active.load(Ordering::Acquire) > 0 || self.uncertain.load(Ordering::Acquire)
    }
    pub fn status(&self, probe: Result<Ready, &'static str>) -> Value {
        let stats = self.stats.lock().unwrap();
        let ready = probe.ok();
        json!({"version":env!("CARGO_PKG_VERSION"),"model":ID,"listen":self.cfg.listen.to_string(),
            "transport":if ready.is_some(){"connected"}else{"unavailable"},
            "ready":ready.is_some_and(|r|r.instance.is_some()),"generation":ready.map(|r|r.generation),
            "worker_idle":ready.filter(|_|self.cfg.gateway.is_none()).map(|r|r.idle),"reason":probe.err().or_else(||ready.filter(|r|r.instance.is_none()).map(|_|BLOCKED)),
            "active":self.active.load(Ordering::Acquire),"awaiting_idle":self.uncertain.load(Ordering::Acquire),
            "requests":stats.requests,"errors":stats.failures,"generations":stats.generations,
            "counted_input_tokens":stats.input,"output_tokens":stats.output,
            "last_first_event_ms":stats.first_ms,"last_total_ms":stats.total_ms})
    }
    pub async fn probe(&self) -> Result<Ready, &'static str> {
        let ready = self.transport.status().await?;
        if ready.idle && self.work.available_permits() != 0 {
            self.uncertain.store(false, Ordering::Release);
        }
        Ok(ready)
    }
}
struct Lease {
    app: Arc<App>,
    _permit: Option<OwnedSemaphorePermit>,
    start: Instant,
    success: bool,
    dispatched: bool,
}
impl Drop for Lease {
    fn drop(&mut self) {
        self.app.active.fetch_sub(1, Ordering::AcqRel);
        let mut stats = self.app.stats.lock().unwrap();
        stats.total_ms = Some(self.start.elapsed().as_millis());
        if !self.success {
            stats.failures += 1;
            if self.dispatched && self.app.cfg.gateway.is_none() {
                self.app.uncertain.store(true, Ordering::Release);
            }
        }
    }
}
impl Lease {
    fn finish(&mut self, output: Option<u64>) {
        self.success = true;
        if let Some(n) = output {
            let mut s = self.app.stats.lock().unwrap();
            s.output = Some(s.output.unwrap_or(0).saturating_add(n));
        }
    }
}
fn error(code: u16, message: &'static str) -> Response {
    let kind = match code {
        401 => "authentication_error",
        404 => "not_found_error",
        429 => "rate_limit_error",
        413 => "request_too_large",
        503 => "overloaded_error",
        502 | 504 => "api_error",
        _ => "invalid_request_error",
    };
    (
        StatusCode::from_u16(code).unwrap(),
        Json(json!({"type":"error","error":{"type":kind,"message":message}})),
    )
        .into_response()
}
fn authorized(app: &App, req: &Request) -> bool {
    let h = req.headers();
    let unique = |name: &str| {
        if h.get_all(name).iter().count() == 1 {
            h.get(name).and_then(|v| v.to_str().ok())
        } else {
            None
        }
    };
    unique("host") == Some(app.cfg.listen.to_string().as_str())
        && ![
            "origin",
            "referer",
            "sec-fetch-site",
            "cookie",
            "proxy-authorization",
        ]
        .iter()
        .any(|k| h.contains_key(*k))
        && req.uri().authority().is_none()
        && match (unique("authorization"), unique("x-api-key")) {
            (Some(v), None) if !h.contains_key("x-api-key") => v.strip_prefix("Bearer "),
            (None, Some(v)) if !h.contains_key("authorization") => Some(v),
            _ => None,
        }
        .is_some_and(|v| bool::from(v.as_bytes().ct_eq(app.token.as_bytes())))
}
const COUNT: &str = "/v1/messages/count_tokens";
const MESSAGES: &str = "/v1/messages";
pub async fn handle(State(app): State<Arc<App>>, req: Request) -> Response {
    if *app.cancel.borrow() {
        return error(503, "router stopping");
    }
    if !authorized(&app, &req) {
        return error(401, "local authentication or host check failed");
    }
    let uri = req.uri();
    let path = uri.path();
    let get = req.method() == Method::GET;
    let post = req.method() == Method::POST;
    if uri.query().is_some()
        && !(post && matches!(path, COUNT | MESSAGES) && uri.query() == Some("beta=true"))
    {
        return error(400, "unexpected query");
    }
    if get && matches!(path, "/health" | "/status" | "/v1/models") {
        let probe = if path == "/status" {
            app.probe().await
        } else {
            app.transport.probe().await
        };
        if path == "/status" {
            return Json(app.status(probe)).into_response();
        }
        let ready = match probe {
            Ok(v) => v,
            Err(e) => return error(503, e),
        };
        if path == "/health" {
            return if ready.instance.is_some() {
                Json(json!({"status":"ok"})).into_response()
            } else {
                error(503, BLOCKED)
            };
        }
        return Json(json!({"data":[{"type":"model","id":ID,"display_name":LABEL,"created_at":"2026-01-01T00:00:00Z"}],"first_id":ID,"last_id":ID,"has_more":false})).into_response();
    }
    if !post || !matches!(path, COUNT | MESSAGES) {
        return error(404, "route unavailable");
    }
    if req.headers().contains_key("content-encoding")
        || !req
            .headers()
            .get(header::CONTENT_TYPE)
            .and_then(|h| h.to_str().ok())
            .is_some_and(|v| v.split(';').next() == Some("application/json"))
    {
        return error(400, "send uncompressed application/json");
    }
    let count = path == COUNT;
    let permit = if app.cfg.gateway.is_some() {
        None
    } else {
        match app.work.clone().try_acquire_owned() {
            Ok(p) => Some(p),
            Err(_) => return error(429, "one request already active"),
        }
    };
    if *app.cancel.borrow() {
        return error(503, "router stopping");
    }
    app.active.fetch_add(1, Ordering::AcqRel);
    app.stats.lock().unwrap().requests += 1;
    let mut cancel = app.cancel.subscribe();
    let lease = Lease {
        app: app.clone(),
        _permit: permit,
        start: Instant::now(),
        success: false,
        dispatched: false,
    };
    let queue = app
        .cfg
        .gateway
        .as_ref()
        .filter(|_| !count)
        .map_or(0, |g| g.queue_seconds);
    let deadline = Duration::from_secs(app.cfg.limits.first_seconds + queue);
    tokio::select! {
        _=cancel.changed()=>error(503,"router stopping"),
        result=timeout(deadline,dispatch(lease,req,count))=>result.unwrap_or_else(|_| error(504,"first response deadline exceeded"))
    }
}
async fn dispatch(mut lease: Lease, req: Request, count: bool) -> Response {
    let app = lease.app.clone();
    let limit = app.cfg.limits.body_bytes;
    let bytes = match to_bytes(req.into_body(), limit).await {
        Ok(b) => b,
        Err(_) => return error(413, "body too large or incomplete"),
    };
    let mut body: Value = match serde_json::from_slice(&bytes) {
        Ok(v) => v,
        Err(_) => return error(400, "invalid JSON"),
    };
    let (max, stream) = match protocol::validate(&mut body, &app.cfg.model, count) {
        Ok(v) => v,
        Err(e) => return error(400, e),
    };
    let ready = match app.transport.probe().await {
        Ok(v) => v,
        Err(e) => return error(503, e),
    };
    if !ready.idle && app.cfg.gateway.is_none() {
        return error(429, "worker busy or queued");
    }
    app.uncertain.store(false, Ordering::Release);
    if !count && ready.instance.is_none() {
        return error(503, BLOCKED);
    }
    let payload = body.to_string();
    if payload.len() > limit {
        return error(413, "normalized request too large");
    }
    let response = match send(&app, COUNT, payload.clone(), false, None).await {
        Ok(r) => r,
        Err(e) => return e,
    };
    let input = match transport::json(response, 65536)
        .await
        .ok()
        .and_then(|r| r["input_tokens"].as_u64())
    {
        Some(n) => n,
        None => return error(502, "invalid token count"),
    };
    {
        let mut s = app.stats.lock().unwrap();
        s.input = Some(s.input.unwrap_or(0).saturating_add(input));
    }
    if count {
        lease.finish(None);
        return Json(json!({"input_tokens":input})).into_response();
    }
    if input > app.cfg.model.context_tokens - max {
        return error(
            400,
            "prompt is too long: input plus max_tokens exceeds 196608",
        );
    }
    let identity = match app.transport.probe().await {
        Ok(r) if r.instance.is_some() && (r.idle || app.cfg.gateway.is_some()) => r,
        Ok(_) => return error(429, "worker busy or unavailable"),
        Err(e) => return error(503, e),
    };
    lease.dispatched = true;
    {
        let mut s = app.stats.lock().unwrap();
        s.generations += 1;
        s.first_ms = None;
    }
    let response = match send(&app, MESSAGES, payload, stream, Some(identity)).await {
        Ok(r) => r,
        Err(e) => return e,
    };
    if let Some(gateway) = &app.cfg.gateway {
        let headers = response.headers().get_all(gateway.queue_ms_header.as_str());
        let mut values = headers.iter();
        let Some(wait) = values
            .next()
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.parse::<u64>().ok())
            .filter(|ms| {
                *ms <= gateway.queue_seconds * 1000
                    && Duration::from_millis(*ms) <= lease.start.elapsed()
                    && values.next().is_none()
            })
        else {
            return error(502, "missing or invalid gateway admission timing");
        };
        lease.start += Duration::from_millis(wait);
        if lease.start.elapsed() > Duration::from_secs(app.cfg.limits.first_seconds) {
            return error(504, "first response deadline exceeded");
        }
    }
    if stream {
        if !response
            .headers()
            .get(header::CONTENT_TYPE)
            .is_some_and(|v| v.as_bytes().starts_with(b"text/event-stream"))
        {
            return error(502, "expected SSE");
        }
        return events(lease, response);
    }
    let first_deadline = tokio::time::Instant::from_std(lease.start)
        + Duration::from_secs(app.cfg.limits.first_seconds);
    let reply = match timeout_at(first_deadline, transport::json(response, limit)).await {
        Err(_) => return error(504, "first response deadline exceeded"),
        Ok(Ok(v)) if v["type"] == "message" && v["model"] == ID && v["content"].is_array() => v,
        _ => return error(502, "invalid upstream message or model"),
    };
    lease.finish(reply["usage"]["output_tokens"].as_u64());
    Json(reply).into_response()
}
async fn send(
    app: &App,
    path: &str,
    payload: String,
    stream: bool,
    identity: Option<Ready>,
) -> Result<reqwest::Response, Response> {
    let mut req = app
        .transport
        .post(path)
        .header("anthropic-version", "2023-06-01")
        .header("content-type", "application/json")
        .header(
            "accept",
            if stream {
                "text/event-stream"
            } else {
                "application/json"
            },
        )
        .body(payload);
    if let Some(ready) = identity {
        let instance = ready.instance.ok_or_else(|| error(503, BLOCKED))?;
        req = req.header(HEADER, format!("2:{instance:032x}:{}", ready.generation));
        if let Some(gateway) = &app.cfg.gateway {
            req = req.header(
                gateway.queue_seconds_header.as_str(),
                gateway.queue_seconds.to_string(),
            );
        }
    }
    let response = req.send().await.map_err(|_| error(502, UNAVAILABLE))?;
    match response.status().as_u16() {
        200 => Ok(response),
        code @ (400 | 404 | 413 | 429 | 503 | 504) => Err(error(
            code,
            "Strata rejected the request; check model, limits and capacity",
        )),
        _ => Err(error(502, "unexpected upstream response")),
    }
}
fn events(mut lease: Lease, response: reqwest::Response) -> Response {
    let mut upstream = response.bytes_stream();
    let app = lease.app.clone();
    let mut cancel = app.cancel.subscribe();
    let limits = app.cfg.limits.clone();
    let deadline =
        tokio::time::Instant::from_std(lease.start) + Duration::from_secs(limits.total_seconds);
    let body = async_stream::stream! {
        let mut events=Events::default();
        loop {
            let next=if events.first{tokio::time::Instant::now()+Duration::from_secs(limits.idle_seconds)}
                else{tokio::time::Instant::from_std(lease.start)+Duration::from_secs(limits.first_seconds)};
            let chunk=tokio::select!{
                _=cancel.changed()=>break,
                value=timeout_at(deadline.min(next),upstream.next())=>value
            };
            match chunk{
                Ok(Some(Ok(bytes)))=>{
                    let first=events.first;
                    if events.accept(&bytes,limits.body_bytes).is_err() || events.failed{break;}
                    if !first && events.first{app.stats.lock().unwrap().first_ms=Some(lease.start.elapsed().as_millis());}
                    yield Ok::<_,std::io::Error>(bytes);
                }
                Ok(None) if events.stopped=>{lease.finish(events.output);return;}
                _=>break
            }
        }
        yield Err(std::io::Error::other("incomplete upstream stream"));
    };
    (
        [
            (header::CONTENT_TYPE, "text/event-stream"),
            (header::CACHE_CONTROL, "no-store"),
        ],
        Body::from_stream(body),
    )
        .into_response()
}
