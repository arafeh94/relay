//! HTTP service: MCP (streamable HTTP) on /mcp, /health, bearer-key auth.

use crate::app::App;
use anyhow::{Context, Result};
use axum::{
    Router,
    body::Body,
    extract::{Request, State},
    http::StatusCode,
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::get,
};
use futures::StreamExt;
use rmcp::transport::streamable_http_server::{
    StreamableHttpServerConfig, StreamableHttpService, session::local::LocalSessionManager,
};
use std::net::SocketAddr;
use std::sync::Arc;
use tokio_util::sync::CancellationToken;

/// Who is calling, from the bearer key.
#[derive(Debug, Clone)]
pub struct Caller {
    pub name: String,
    pub kind: String, // client | answer | task
    pub task_id: Option<String>,
}

/// The most one request may hold: room for the pictures an ask can carry.
pub const MAX_BODY: usize = 16 * 1024 * 1024;

/// The kind of a key made with `relay key add --answer-only`: `ask` in mode "answer", nothing else.
pub const ANSWER_KEY: &str = "answer";

impl Caller {
    pub fn only_answers(&self) -> bool {
        self.kind == ANSWER_KEY
    }
}

/// Cancelled when nobody waits for this request's reply any more: the connection is gone, or the reply was read to its end.
#[derive(Clone)]
pub struct CallerGone(pub CancellationToken);

/// In a session rmcp lets a call go on when its connection drops (the client may come back for the reply). A call that
/// shouldn't can look at [`CallerGone`].
async fn watch_caller(mut req: Request, next: Next) -> Response {
    let gone = CancellationToken::new();
    req.extensions_mut().insert(CallerGone(gone.clone()));
    // Dropped with this future while there is no reply yet, and after that with the reply's body.
    let guard = gone.drop_guard();
    let (head, body) = next.run(req).await.into_parts();
    let streams = head.headers.get("content-type").is_some_and(|t| t.as_bytes().starts_with(b"text/event-stream"));
    if !streams {
        return Response::from_parts(head, body);
    }
    let body = body.into_data_stream().inspect(move |_| {
        let _ = &guard;
    });
    Response::from_parts(head, Body::from_stream(body))
}

fn bearer(req: &Request) -> Option<String> {
    let h = req.headers().get("authorization")?.to_str().ok()?;
    let k = h.strip_prefix("Bearer ").or_else(|| h.strip_prefix("bearer "))?;
    Some(k.trim().to_string())
}

/// Hosts that are only for task callbacks (relay_url addresses).
#[derive(Clone, Default)]
pub struct CallbackHosts(pub Arc<Vec<String>>);

async fn auth(State((app, cb)): State<(Arc<App>, CallbackHosts)>, mut req: Request, next: Next) -> Response {
    let Some(key) = bearer(&req) else {
        return (StatusCode::UNAUTHORIZED, "missing bearer key (relay key add <name>)").into_response();
    };
    let row = match app.db.lookup_key(&key) {
        Ok(Some(r)) => r,
        _ => return (StatusCode::UNAUTHORIZED, "unknown or revoked key").into_response(),
    };
    let host = req
        .headers()
        .get("host")
        .and_then(|h| h.to_str().ok())
        .unwrap_or("")
        .to_ascii_lowercase();
    let host_only = host.rsplit_once(':').map(|(h, _)| h.to_string()).unwrap_or(host.clone());
    if cb.0.iter().any(|h| *h == host_only || *h == host) && row.kind != "task" {
        return (StatusCode::FORBIDDEN, "only per-task keys are accepted on a relay_url address").into_response();
    }
    // Named, not the ones left out: a new address is closed to these keys too.
    if row.kind == ANSWER_KEY && req.uri().path().trim_end_matches('/') != "/mcp" {
        return (StatusCode::FORBIDDEN, "this key may only ask (mode \"answer\")").into_response();
    }
    req.extensions_mut().insert(Caller { name: row.name, kind: row.kind, task_id: row.task_id });
    next.run(req).await
}

pub fn router(app: Arc<App>, extra_hosts: Vec<String>) -> Router {
    let mut hosts = vec!["localhost".to_string(), "127.0.0.1".to_string(), "::1".to_string()];
    hosts.extend(extra_hosts.iter().cloned());
    let cfg = StreamableHttpServerConfig::default()
        .with_allowed_hosts(hosts)
        .with_max_request_body_bytes(MAX_BODY)
        .with_sse_keep_alive(Some(std::time::Duration::from_secs(15)))
        .with_cancellation_token(app.shutdown.child_token());
    let app2 = app.clone();
    // Idle sessions live a day (rmcp's default is 5 minutes); clients reconnect anyway.
    let mut sessions = LocalSessionManager::default();
    sessions.session_config.keep_alive = Some(std::time::Duration::from_secs(24 * 3600));
    let service: StreamableHttpService<crate::tools::RelayServer, LocalSessionManager> =
        StreamableHttpService::new(move || Ok(crate::tools::RelayServer::new(app2.clone())), Arc::new(sessions), cfg);
    let cb = CallbackHosts(Arc::new(extra_hosts));
    let mcp = Router::new().nest_service("/mcp", service).layer(middleware::from_fn(delete_no_content)).layer(middleware::from_fn(watch_caller));
    let protected = Router::new()
        .merge(mcp)
        .merge(crate::events::routes(app.clone()))
        .layer(middleware::from_fn_with_state((app.clone(), cb), auth));
    Router::new()
        .route("/health", get(|| async { axum::Json(serde_json::json!({"name": "relay", "version": env!("CARGO_PKG_VERSION")})) }))
        .merge(protected)
}

/// rmcp answers a session DELETE with 202 (empty body); the Python MCP SDK accepts only 200/204
/// and logs "Session termination failed: 202". The session is closed either way.
async fn delete_no_content(req: Request, next: Next) -> Response {
    let delete = req.method() == axum::http::Method::DELETE;
    let mut res = next.run(req).await;
    if delete && res.status() == StatusCode::ACCEPTED {
        *res.status_mut() = StatusCode::NO_CONTENT;
    }
    res
}

/// Hosts from providers' `relay_url` (non-loopback) that Relay also listens on.
pub fn relay_url_addrs(app: &App, port: u16) -> Vec<(String, SocketAddr)> {
    let cfg = app.config();
    let mut out = Vec::new();
    for p in cfg.providers.values() {
        let Some(u) = &p.relay_url else { continue };
        let rest = u.trim_start_matches("http://").trim_start_matches("https://");
        let hostport = rest.split('/').next().unwrap_or("");
        let (host, port_s) = match hostport.rsplit_once(':') {
            Some((h, p)) => (h.trim_matches(['[', ']']).to_string(), p.parse().unwrap_or(port)),
            None => (hostport.to_string(), port),
        };
        if matches!(host.as_str(), "127.0.0.1" | "localhost" | "::1" | "0.0.0.0" | "") {
            continue;
        }
        if let Ok(ip) = host.parse::<std::net::IpAddr>() {
            let addr = SocketAddr::new(ip, port_s);
            if !out.iter().any(|(_, a)| *a == addr) {
                out.push((host, addr));
            }
        }
    }
    out
}

/// Bind and serve. Returns the loopback address once listening.
pub async fn start(app: Arc<App>, port: u16) -> Result<(SocketAddr, tokio::task::JoinHandle<()>)> {
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", port))
        .await
        .with_context(|| format!("can't listen on 127.0.0.1:{port} (is Relay already running?)"))?;
    let addr = listener.local_addr()?;
    *app.port.lock().unwrap() = addr.port();
    let extras = relay_url_addrs(&app, addr.port());
    let hosts: Vec<String> = extras.iter().map(|(h, _)| h.clone()).collect();
    let router = router(app.clone(), hosts);
    let shutdown = app.shutdown.clone();
    for (host, a) in extras {
        let router = router.clone();
        let shutdown = shutdown.clone();
        // The interface may not exist yet (e.g. WSL not started): keep retrying.
        tokio::spawn(async move {
            loop {
                match tokio::net::TcpListener::bind(a).await {
                    Ok(l) => {
                        tracing::info!("also listening on {a} (relay_url {host})");
                        let _ = axum::serve(l, router.clone()).with_graceful_shutdown(shutdown.clone().cancelled_owned()).await;
                        break;
                    }
                    Err(e) => {
                        tracing::debug!("can't bind {a} yet: {e}");
                        tokio::select! {
                            _ = tokio::time::sleep(std::time::Duration::from_secs(30)) => {}
                            _ = shutdown.cancelled() => break,
                        }
                    }
                }
            }
        });
    }
    // A CLI installed while Relay runs is a provider within a minute (and at once when the models are refreshed).
    let (scanning, stop) = (app.clone(), app.shutdown.clone());
    tokio::spawn(async move {
        loop {
            tokio::select! {
                _ = tokio::time::sleep(std::time::Duration::from_secs(60)) => scanning.scan().await,
                _ = stop.cancelled() => break,
            }
        }
    });
    let handle = tokio::spawn(async move {
        let _ = axum::serve(listener, router).with_graceful_shutdown(shutdown.cancelled_owned()).await;
    });
    Ok((addr, handle))
}
