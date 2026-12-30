// SPDX-License-Identifier: GPL-3.0-only
//! The web interface: serves the page, reads recordings from the browser and
//! sends finished videos back. Nothing is written to disk.

mod api;
mod login;
mod session;

use axum::{
    extract::{ws::WebSocketUpgrade, Request, State},
    http::{header, HeaderMap, StatusCode},
    middleware::{self, Next},
    response::{IntoResponse, Redirect, Response},
    routing::{get, post},
    Router,
};
use login::Login;
use session::Session;
use std::{
    collections::HashMap,
    net::SocketAddr,
    sync::{Arc, Mutex},
};
use tokio::sync::Semaphore;

/// Shared by all requests.
struct App {
    /// Port of the inside address where FFmpeg fetches recordings.
    port: u16,
    sessions: Mutex<HashMap<String, Arc<Session>>>,
    /// One export at a time; each already uses every processor core.
    exports: Arc<Semaphore>,
    login: Option<Login>,
}

type Shared = Arc<App>;

impl App {
    fn session(&self, token: &str) -> Option<Arc<Session>> {
        self.sessions.lock().unwrap().get(token).cloned()
    }
}

/// How to run the web interface.
pub struct Options {
    pub listen: SocketAddr,
    /// Allows other computers after logging in, and switches to HTTPS. Without
    /// it, only this computer gets in.
    pub password: Option<String>,
}

fn new_token() -> String {
    let mut bytes = [0u8; 16];
    getrandom::fill(&mut bytes).expect("the system provides random numbers");
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// Runs until interrupted.
pub fn serve(options: Options) -> std::io::Result<()> {
    if options.password.as_ref().is_some_and(|p| p.chars().count() < 8) {
        return Err(std::io::Error::other("the password needs at least 8 characters"));
    }
    tokio::runtime::Runtime::new()?.block_on(async {
        // FFmpeg fetches recordings from this program through a separate address
        // that only this computer can reach.
        let inside = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let app = Arc::new(App {
            port: inside.local_addr()?.port(),
            sessions: Mutex::default(),
            exports: Arc::new(Semaphore::new(1)),
            login: options.password.map(Login::new),
        });
        let source =
            Router::new().route("/src/{token}/{file}", get(api::source)).with_state(app.clone());
        tokio::spawn(async move { axum::serve(inside, source).await });
        tokio::spawn(async {
            stop_signal().await;
            // Open pages would otherwise keep the program alive.
            std::process::exit(0);
        });
        let port = options.listen.port();
        if app.login.is_none() {
            let listener = tokio::net::TcpListener::bind(options.listen).await?;
            println!("FusionStitch is ready at http://localhost:{port}");
            return axum::serve(listener, router(app)).await;
        }
        println!(
            "FusionStitch is ready at https://localhost:{port}, and on this computer's network"
        );
        println!(
            "address. Your browser will warn about the certificate, which is made at every start."
        );
        axum_server::bind_rustls(options.listen, encryption()?)
            .serve(router(app).into_make_service())
            .await
    })
}

/// HTTPS with a certificate made on the spot. It encrypts the connection, but
/// browsers can't tell who made it.
fn encryption() -> std::io::Result<axum_server::tls_rustls::RustlsConfig> {
    let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
    let made = rcgen::generate_simple_self_signed(["localhost".to_string()])
        .map_err(std::io::Error::other)?;
    let key = rustls::pki_types::PrivatePkcs8KeyDer::from(made.key_pair.serialize_der());
    let mut config = rustls::ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .and_then(|c| {
            c.with_no_client_auth().with_single_cert(vec![made.cert.der().clone()], key.into())
        })
        .map_err(std::io::Error::other)?;
    // HTTP/2 has no Host header, which the checks below rely on.
    config.alpn_protocols = vec![b"http/1.1".to_vec()];
    Ok(axum_server::tls_rustls::RustlsConfig::from_config(Arc::new(config)))
}

async fn stop_signal() {
    let interrupt = tokio::signal::ctrl_c();
    #[cfg(unix)]
    {
        use tokio::signal::unix::{signal, SignalKind};
        // Sent by `docker stop`.
        if let Ok(mut terminate) = signal(SignalKind::terminate()) {
            tokio::select! { _ = interrupt => {}, _ = terminate.recv() => {} }
            return;
        }
    }
    let _ = interrupt.await;
}

fn router(app: Shared) -> Router {
    Router::new()
        .route("/", get(|| page("text/html; charset=utf-8", include_str!("../page/index.html"))))
        .route("/app.js", get(|| page("text/javascript", include_str!("../page/app.js"))))
        .route("/export.js", get(|| page("text/javascript", include_str!("../page/export.js"))))
        .route("/view.js", get(|| page("text/javascript", include_str!("../page/view.js"))))
        .route("/style.css", get(|| page("text/css", include_str!("../page/style.css"))))
        .route("/ws", get(connect))
        .route(
            "/login.html",
            get(|| page("text/html; charset=utf-8", include_str!("../page/login.html"))),
        )
        .route("/login.js", get(|| page("text/javascript", include_str!("../page/login.js"))))
        .route("/login", post(login::log_in))
        .route("/s/{token}/track", post(api::track))
        .route("/s/{token}/still", post(api::still))
        .route("/s/{token}/export", post(api::prepare_export))
        .route("/s/{token}/export/{name}", get(api::download))
        .route("/s/{token}/index/{file}/{kind}", get(api::index))
        .route("/s/{token}/assemble", post(api::prepare_assembly))
        .route("/s/{token}/assemble/{name}", get(api::assemble))
        .layer(middleware::from_fn_with_state(app.clone(), guard))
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

/// Without a login, only this machine may use the program. Checking the name also
/// stops other websites from reaching it through DNS tricks.
fn is_local(headers: &HeaderMap) -> bool {
    matches!(host_name(host(headers)), "localhost" | "127.0.0.1" | "[::1]")
}

fn host(headers: &HeaderMap) -> &str {
    headers.get(header::HOST).and_then(|h| h.to_str().ok()).unwrap_or("")
}

/// Whether a request comes from this program's own page.
fn is_own_page(headers: &HeaderMap) -> bool {
    // Browsers name the page a request comes from; it has to be this one.
    match headers.get(header::ORIGIN) {
        None => true,
        Some(o) => o.to_str().is_ok_and(|o| {
            o.strip_prefix("https://").or(o.strip_prefix("http://")) == Some(host(headers))
        }),
    }
}

async fn guard(State(app): State<Shared>, request: Request, next: Next) -> Response {
    let headers = request.headers();
    if !is_own_page(headers) {
        return (StatusCode::FORBIDDEN, "request from another website").into_response();
    }
    if let Some(login) = &app.login {
        let path = request.uri().path();
        let open = matches!(path, "/login" | "/login.html" | "/login.js" | "/style.css");
        if !open && !login.is_known(headers) {
            return match path {
                "/" => Redirect::to("/login.html").into_response(),
                _ => (StatusCode::UNAUTHORIZED, "log in first").into_response(),
            };
        }
    } else if !is_local(headers) {
        let text =
            "Open this page through http://localhost on the computer that runs FusionStitch.\n\
                    To use it from other computers, set a password. See the README.";
        return (StatusCode::FORBIDDEN, text).into_response();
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
            is_local(&h) && is_own_page(&h)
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
