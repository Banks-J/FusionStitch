// SPDX-License-Identifier: GPL-3.0-only
//! The web interface: serves the page, reads recordings from the browser and
//! sends finished videos back. Nothing is written to disk.

mod api;
mod session;

use axum::{
    extract::{ws::WebSocketUpgrade, Request, State},
    http::{header, HeaderMap, StatusCode},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{get, post},
    Router,
};
use session::Session;
use std::{
    collections::HashMap,
    net::SocketAddr,
    sync::{Arc, Mutex},
};
use tokio::sync::Semaphore;

/// Shared by all requests.
struct App {
    /// Port that FFmpeg uses to fetch recordings back from this program.
    port: u16,
    sessions: Mutex<HashMap<String, Arc<Session>>>,
    /// One export at a time; each already uses every processor core.
    exports: Arc<Semaphore>,
}

type Shared = Arc<App>;

impl App {
    fn session(&self, token: &str) -> Option<Arc<Session>> {
        self.sessions.lock().unwrap().get(token).cloned()
    }
}

/// Runs until interrupted.
pub fn serve(listen: SocketAddr) -> std::io::Result<()> {
    tokio::runtime::Runtime::new()?.block_on(async {
        let listener = tokio::net::TcpListener::bind(listen).await?;
        let port = listener.local_addr()?.port();
        println!("FusionStitch is ready at http://localhost:{port}");
        axum::serve(listener, router(port)).with_graceful_shutdown(stop_signal()).await
    })
}

async fn stop_signal() {
    let interrupt = tokio::signal::ctrl_c();
    #[cfg(unix)]
    {
        use tokio::signal::unix::{signal, SignalKind};
        // Sent by `docker stop`.
        if let Ok(mut terminate) = signal(SignalKind::terminate()) {
            tokio::select! { _ = interrupt => {}, _ = terminate.recv() => {} }
            // Open pages would otherwise keep the program alive.
            std::process::exit(0);
        }
    }
    let _ = interrupt.await;
    std::process::exit(0);
}

fn router(port: u16) -> Router {
    let app =
        Arc::new(App { port, sessions: Mutex::default(), exports: Arc::new(Semaphore::new(1)) });
    Router::new()
        .route("/", get(|| page("text/html; charset=utf-8", include_str!("../page/index.html"))))
        .route("/app.js", get(|| page("text/javascript", include_str!("../page/app.js"))))
        .route("/export.js", get(|| page("text/javascript", include_str!("../page/export.js"))))
        .route("/view.js", get(|| page("text/javascript", include_str!("../page/view.js"))))
        .route("/style.css", get(|| page("text/css", include_str!("../page/style.css"))))
        .route("/ws", get(connect))
        .route("/src/{token}/{file}", get(api::source))
        .route("/s/{token}/track", post(api::track))
        .route("/s/{token}/still", post(api::still))
        .route("/s/{token}/export", post(api::prepare_export))
        .route("/s/{token}/export/{name}", get(api::download))
        .route("/s/{token}/index/{file}/{kind}", get(api::index))
        .route("/s/{token}/assemble", post(api::prepare_assembly))
        .route("/s/{token}/assemble/{name}", get(api::assemble))
        .layer(middleware::from_fn(guard))
        .with_state(app)
}

async fn page(kind: &'static str, text: &'static str) -> impl IntoResponse {
    ([(header::CONTENT_TYPE, kind)], text)
}

/// Host part of an address like `localhost:8080` or `[::1]:8080`.
fn host_name(host: &str) -> &str {
    match host.rfind(':') {
        Some(i) if !host[i..].contains(']') => &host[..i],
        _ => host,
    }
}

/// There is no login yet, so only this machine may use the program. Checking
/// the name also stops other websites from reaching it through DNS tricks.
fn is_local(headers: &HeaderMap) -> bool {
    let host = headers.get(header::HOST).and_then(|h| h.to_str().ok()).unwrap_or("");
    if !matches!(host_name(host), "localhost" | "127.0.0.1" | "[::1]") {
        return false;
    }
    // Browsers name the page a request comes from; it has to be this one.
    match headers.get(header::ORIGIN) {
        None => true,
        Some(o) => o.to_str().is_ok_and(|o| o.strip_prefix("http://") == Some(host)),
    }
}

async fn guard(request: Request, next: Next) -> Response {
    if !is_local(request.headers()) {
        return (StatusCode::FORBIDDEN, "open this page through http://localhost").into_response();
    }
    let mut response = next.run(request).await;
    let policy = "default-src 'none'; script-src 'self'; style-src 'self'; \
                  img-src 'self' blob: data:; media-src blob:; connect-src 'self'; \
                  form-action 'none'; frame-ancestors 'none'; base-uri 'none'";
    for (name, value) in [
        (header::CONTENT_SECURITY_POLICY, policy),
        (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
        (header::REFERRER_POLICY, "no-referrer"),
        (header::CACHE_CONTROL, "no-store"),
    ] {
        response.headers_mut().insert(name, value.parse().expect("valid header"));
    }
    response
}

async fn connect(State(app): State<Shared>, socket: WebSocketUpgrade) -> Response {
    socket.max_message_size(8 << 20).on_upgrade(move |socket| session::run(app, socket))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_local_pages_get_in() {
        let check = |host: &str, origin: Option<&str>| {
            let mut h = HeaderMap::new();
            h.insert(header::HOST, host.parse().unwrap());
            if let Some(o) = origin {
                h.insert(header::ORIGIN, o.parse().unwrap());
            }
            is_local(&h)
        };
        assert!(check("localhost:8080", None));
        assert!(check("[::1]:8080", Some("http://[::1]:8080")));
        assert!(!check("evil.example:8080", None));
        assert!(!check("localhost:8080", Some("http://evil.example")));
        assert!(!check("localhost:8080", Some("http://localhost:9999")));
        assert!(!check("localhost.evil.example", None));
        assert!(!is_local(&HeaderMap::new()));
    }
}
