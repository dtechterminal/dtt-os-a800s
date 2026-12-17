//! HTTP/1.1 server: accept loop, per-request middleware (security headers,
//! optional Basic password, CSRF header) and dispatch to the router.

use std::convert::Infallible;
use std::sync::Arc;
use std::time::Duration;

use hyper::body::Incoming;
use hyper::header::{self, HeaderMap, HeaderName, HeaderValue};
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper::{Method, Request, StatusCode};
use hyper_util::rt::{TokioIo, TokioTimer};
use tokio::net::TcpListener;

use crate::httputil::{
    Body, Resp, basic_auth_password, constant_time_eq, http_error, http_error_with,
    read_body_limited, response, set,
};
use crate::logx::log;
use crate::router::{Handler, Match, Req, Router};
use crate::state::AppState;

pub const CSP: &str = "default-src 'self'; img-src 'self' blob: data:; media-src 'self' blob:; connect-src 'self'; \
style-src 'self' 'unsafe-inline'; script-src 'self'; object-src 'none'; base-uri 'none'; frame-ancestors 'none'; form-action 'self'";

const SECURITY_HEADERS: [(&str, &str); 5] = [
    ("content-security-policy", CSP),
    ("referrer-policy", "no-referrer"),
    ("x-content-type-options", "nosniff"),
    ("x-frame-options", "DENY"),
    (
        "permissions-policy",
        "geolocation=(), camera=(), microphone=(), interest-cohort=()",
    ),
];

/// JSON request bodies are read up to 1 MiB (the Go handlers' LimitReader).
const JSON_BODY_LIMIT: usize = 1 << 20;

pub struct App {
    pub state: Arc<AppState>,
    pub router: Router,
}

impl App {
    /// The app with today's (Go-compatible) routes.
    pub fn new(state: Arc<AppState>) -> Arc<App> {
        let mut router = Router::new();
        crate::api::routes(&state, &mut router);
        Arc::new(App { state, router })
    }
}

fn add_security_headers(h: &mut HeaderMap) {
    for (k, v) in SECURITY_HEADERS {
        let name = HeaderName::from_static(k);
        if !h.contains_key(&name) {
            h.insert(name, HeaderValue::from_static(v));
        }
    }
}

/// http.Redirect with 307, as the ServeMux sends for non-canonical paths.
fn redirect(method: &Method, loc: &str) -> Resp {
    let mut h = HeaderMap::new();
    set(&mut h, header::LOCATION, loc);
    let mut body = Vec::new();
    if *method == Method::GET || *method == Method::HEAD {
        set(&mut h, header::CONTENT_TYPE, "text/html; charset=utf-8");
    }
    if *method == Method::GET {
        let esc = loc
            .replace('&', "&amp;")
            .replace('<', "&lt;")
            .replace('>', "&gt;")
            .replace('"', "&#34;")
            .replace('\'', "&#39;");
        body = format!("<a href=\"{esc}\">Temporary Redirect</a>.\n\n").into_bytes();
    }
    response(StatusCode::TEMPORARY_REDIRECT, h, Body::from_vec(body))
}

async fn route(app: &App, req: Request<Incoming>) -> Resp {
    let s = &app.state;
    if !s.password.is_empty() {
        let ok = basic_auth_password(req.headers())
            .is_some_and(|p| constant_time_eq(p.as_bytes(), s.password.as_bytes()));
        if !ok {
            let mut h = HeaderMap::new();
            set(
                &mut h,
                header::WWW_AUTHENTICATE,
                "Basic realm=\"camweb\", charset=\"UTF-8\"",
            );
            return http_error_with(h, StatusCode::UNAUTHORIZED, "authentication required");
        }
    }
    // State-changing requests must carry a custom header, which a cross-site
    // page cannot send without a CORS preflight (never granted).
    let method = req.method().clone();
    if method != Method::GET
        && method != Method::HEAD
        && req.headers().get("x-camweb").map(|v| v.as_bytes()) != Some(b"1")
    {
        return http_error(StatusCode::FORBIDDEN, "missing X-Camweb header");
    }
    let path = req.uri().path().to_string();
    let query = req.uri().query().map(str::to_string);
    match app.router.lookup(&method, &path, query.as_deref()) {
        Match::Found(Handler::Async(f), params) => f(s.clone(), req, params).await,
        Match::Found(Handler::Blocking(f), params) => {
            let f = *f;
            let (parts, mut body) = req.into_parts();
            let body = read_body_limited(&mut body, JSON_BODY_LIMIT).await;
            let r = Req {
                method: parts.method,
                query: crate::httputil::Query::parse(query.as_deref().unwrap_or("")),
                headers: parts.headers,
                params,
                body,
            };
            let st = s.clone();
            match tokio::task::spawn_blocking(move || f(&st, &r)).await {
                Ok(resp) => resp,
                Err(e) => {
                    log(&format!("handler panicked: {e}"));
                    http_error(StatusCode::INTERNAL_SERVER_ERROR, "internal error")
                }
            }
        }
        Match::Redirect(loc) => redirect(&method, &loc),
        Match::NotAllowed(allow) => {
            let mut h = HeaderMap::new();
            set(&mut h, header::ALLOW, &allow);
            http_error_with(h, StatusCode::METHOD_NOT_ALLOWED, "Method Not Allowed")
        }
        Match::NotFound => http_error(StatusCode::NOT_FOUND, "404 page not found"),
    }
}

/// Handles one request: routing plus the security headers on every response.
pub async fn handle(app: Arc<App>, req: Request<Incoming>) -> Resp {
    let mut resp = route(&app, req).await;
    add_security_headers(resp.headers_mut());
    resp
}

/// Serves HTTP/1.1 on `listener` until the task is dropped.
pub async fn serve(listener: TcpListener, app: Arc<App>) {
    loop {
        let (stream, _) = match listener.accept().await {
            Ok(x) => x,
            Err(e) => {
                // e.g. EMFILE: back off like Go's Serve does.
                log(&format!("http: Accept error: {e}; retrying in 100ms"));
                tokio::time::sleep(Duration::from_millis(100)).await;
                continue;
            }
        };
        let _ = stream.set_nodelay(true);
        let app = app.clone();
        tokio::spawn(async move {
            let svc = service_fn(move |req| {
                let app = app.clone();
                async move { Ok::<_, Infallible>(handle(app, req).await) }
            });
            let _ = http1::Builder::new()
                .timer(TokioTimer::new())
                .header_read_timeout(Duration::from_secs(10))
                .title_case_headers(true)
                .serve_connection(TokioIo::new(stream), svc)
                .await;
        });
    }
}
