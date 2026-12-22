//! HTTP/1.1 server: accept loop, the checks every request gets (API.md §2.5: `Host`
//! allowlist, `Origin`, `X-Camweb`, security headers) and dispatch to the v1 API or the
//! static web UI.

use std::convert::Infallible;
use std::net::IpAddr;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use hyper::body::Incoming;
use hyper::header::{self, HeaderMap, HeaderName, HeaderValue};
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper::{Method, Request, StatusCode};
use hyper_util::rt::{TokioIo, TokioTimer};
use tokio::net::TcpListener;

use crate::httputil::{Body, Resp, http_error, http_error_with, response, set, unescape};
use crate::logx::log;
use crate::router::{Match, Router};
use crate::state::AppState;
use crate::v1::http::ApiError;
use crate::v1::{self, ConnInfo, MDNS_HOST, canonical_ip};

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

pub struct App {
    pub state: Arc<AppState>,
    pub v1_router: Router,
    static_router: Router<()>,
}

impl App {
    pub fn new(state: Arc<AppState>) -> Arc<App> {
        let mut v1_router = Router::new();
        v1::routes(&state, &mut v1_router);
        let mut static_router = Router::new();
        static_router.route(Method::GET, "/", ());
        Arc::new(App {
            state,
            v1_router,
            static_router,
        })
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

/// Splits a `Host` header into host and optional port (IPv6 literals in brackets).
fn split_host(h: &str) -> Option<(&str, Option<&str>)> {
    if let Some(rest) = h.strip_prefix('[') {
        let (ip, after) = rest.split_once(']')?;
        return match after {
            "" => Some((ip, None)),
            p => Some((ip, Some(p.strip_prefix(':')?))),
        };
    }
    match h.rsplit_once(':') {
        Some((host, port)) if !host.contains(':') => Some((host, Some(port))),
        Some(_) => None,
        None => Some((h, None)),
    }
}

/// API.md §2.5: the hotspot address, `dashcam.local` and the address the connection came in
/// on (the home-Wi-Fi IPv4 address), each with or without the port. Mock mode also allows
/// `localhost` for development.
pub fn host_allowed(state: &AppState, host: &str, conn: Option<&ConnInfo>) -> bool {
    let Some((name, port)) = split_host(host) else {
        return false;
    };
    let local_port = conn.map_or(8080, |c| c.local.port());
    if port.is_some_and(|p| p != local_port.to_string() && p != "8080") {
        return false;
    }
    let name = name.to_ascii_lowercase();
    if name == MDNS_HOST || (state.mock.is_some() && name == "localhost") {
        return true;
    }
    let Ok(ip) = name.parse::<IpAddr>() else {
        return false;
    };
    let ip = canonical_ip(ip);
    ip == state.v1.cfg.hotspot_ip || conn.is_some_and(|c| canonical_ip(c.local.ip()) == ip)
}

/// Host, Origin and CSRF checks for every request.
fn gate(
    state: &AppState,
    req: &Request<Incoming>,
    conn: Option<&ConnInfo>,
) -> Result<(), ApiError> {
    let h = req.headers();
    if h.get_all(header::HOST).iter().count() > 1 {
        return Err(ApiError::new(
            400,
            "bad_request",
            "more than one Host header",
        ));
    }
    let host = h
        .get(header::HOST)
        .and_then(|v| v.to_str().ok())
        .or_else(|| req.uri().authority().map(|a| a.as_str()))
        .unwrap_or("");
    if !host_allowed(state, host, conn) {
        return Err(ApiError::new(
            403,
            "host_not_allowed",
            format!("Host {host:?} is not served"),
        ));
    }
    if let Some(origin) = h.get(header::ORIGIN)
        && origin.as_bytes() != format!("http://{host}").as_bytes()
    {
        return Err(ApiError::new(
            403,
            "origin_mismatch",
            "Origin does not match Host",
        ));
    }
    let m = req.method();
    if *m != Method::GET
        && *m != Method::HEAD
        && h.get("x-camweb").map(|v| v.as_bytes()) != Some(b"1")
    {
        return Err(ApiError::new(
            403,
            "csrf_header_missing",
            "missing X-Camweb: 1",
        ));
    }
    Ok(())
}

async fn route(app: &App, req: Request<Incoming>, conn: Option<ConnInfo>) -> Resp {
    let path = req.uri().path().to_string();
    let is_api = path == "/api" || path.starts_with("/api/");
    if let Err(e) = gate(&app.state, &req, conn.as_ref()) {
        if path.starts_with("/api/v1/") || path == "/api/v1" {
            let mut r = e.into_resp();
            let (t, epoch) = app.state.v1.time_and_epoch();
            crate::v1::http::put(
                r.headers_mut(),
                HeaderName::from_static("dtt-time"),
                &t.to_string(),
            );
            crate::v1::http::put(
                r.headers_mut(),
                HeaderName::from_static("dtt-epoch"),
                &epoch,
            );
            return r;
        }
        return e.into_resp();
    }
    if path.starts_with("/api/v1/") {
        return v1::dispatch(app, req, conn).await;
    }
    if is_api {
        // The Go camweb's routes are gone (API.md §13).
        return crate::v1::http::not_found("no such endpoint; the API is under /api/v1")
            .into_resp();
    }
    let method = req.method().clone();
    let query = req.uri().query().map(str::to_string);
    match app.static_router.lookup(&method, &path, query.as_deref()) {
        Match::Found(..) => {
            let Some(p) = unescape(&path, false) else {
                return http_error(StatusCode::BAD_REQUEST, "400 Bad Request");
            };
            crate::static_files::serve(req.method(), req.headers(), &p, req.uri().query()).await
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
pub async fn handle(app: Arc<App>, req: Request<Incoming>, conn: Option<ConnInfo>) -> Resp {
    let mut resp = route(&app, req, conn).await;
    add_security_headers(resp.headers_mut());
    resp
}

/// Connections one peer address may hold open, and all of them together. The app needs under
/// ten, a browser six; the hotspot takes eight stations. The first keeps a single device from
/// locking the owner out, the second bounds camweb's memory and descriptors.
pub const MAX_CONNS_PER_PEER: usize = 24;
pub const MAX_CONNS: usize = 64;

/// The peer address of every open connection.
#[derive(Default)]
struct Conns(Mutex<Vec<IpAddr>>);

/// One counted connection; dropping it frees its place.
struct Conn(Arc<Conns>, IpAddr);

impl Conns {
    fn lock(&self) -> MutexGuard<'_, Vec<IpAddr>> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn admit(self: &Arc<Self>, ip: IpAddr) -> Option<Conn> {
        let mut g = self.lock();
        if g.len() >= MAX_CONNS || g.iter().filter(|x| **x == ip).count() >= MAX_CONNS_PER_PEER {
            return None;
        }
        g.push(ip);
        Some(Conn(self.clone(), ip))
    }
}

impl Drop for Conn {
    fn drop(&mut self) {
        let mut g = self.0.lock();
        if let Some(i) = g.iter().position(|x| *x == self.1) {
            g.swap_remove(i);
        }
    }
}

/// The kernel gives a connection up after 60 s of data the peer does not acknowledge. By
/// default it keeps trying for about 15 minutes, and the streams of a phone that lost the
/// hotspot a few times would use up its [`MAX_CONNS_PER_PEER`]. camweb's own write limits (30 s
/// for downloads) end a client that merely does not read first.
#[cfg(target_os = "linux")]
fn give_up_on_dead_peers(s: &tokio::net::TcpStream) {
    use std::os::fd::AsRawFd as _;
    let ms: libc::c_uint = 60_000;
    // SAFETY: the descriptor is open for the call, and the option is one c_uint.
    let _ = unsafe {
        libc::setsockopt(
            s.as_raw_fd(),
            libc::IPPROTO_TCP,
            libc::TCP_USER_TIMEOUT,
            std::ptr::from_ref(&ms).cast(),
            size_of::<libc::c_uint>() as libc::socklen_t,
        )
    };
}

/// Serves HTTP/1.1 on `listener` until the task is dropped.
pub async fn serve(listener: TcpListener, app: Arc<App>) {
    let conns = Arc::new(Conns::default());
    let mut full = false;
    loop {
        let (stream, peer) = match listener.accept().await {
            Ok(x) => x,
            Err(e) => {
                // e.g. EMFILE: back off like Go's Serve does.
                log(&format!("http: Accept error: {e}; retrying in 100ms"));
                tokio::time::sleep(Duration::from_millis(100)).await;
                continue;
            }
        };
        let ip = canonical_ip(peer.ip());
        let Some(place) = conns.admit(ip) else {
            if !std::mem::replace(&mut full, true) {
                log(&format!("http: too many connections, refusing {ip}"));
            }
            continue;
        };
        full = false;
        #[cfg(target_os = "linux")]
        give_up_on_dead_peers(&stream);
        let _ = stream.set_nodelay(true);
        let conn = stream
            .local_addr()
            .ok()
            .map(|local| ConnInfo { local, peer });
        let app = app.clone();
        tokio::spawn(async move {
            // Until the connection ends (an events WebSocket: until its upgrade; those are
            // authenticated and limited by the hub).
            let _place = place;
            let svc = service_fn(move |req| {
                let app = app.clone();
                async move { Ok::<_, Infallible>(handle(app, req, conn).await) }
            });
            let _ = http1::Builder::new()
                .timer(TokioTimer::new())
                .header_read_timeout(Duration::from_secs(10))
                .title_case_headers(true)
                .serve_connection(TokioIo::new(stream), svc)
                .with_upgrades()
                .await;
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_peer_cannot_take_every_connection() {
        let c = Arc::new(Conns::default());
        let ip = |n: u8| IpAddr::from([192, 168, 1, n]);
        let mut held: Vec<Conn> = (0..MAX_CONNS_PER_PEER)
            .map(|_| c.admit(ip(20)).expect("below the limit"))
            .collect();
        assert!(c.admit(ip(20)).is_none(), "one more of the same peer");
        assert!(c.admit(ip(21)).is_some(), "the owner's phone still gets in");
        // A closed connection frees its place.
        held.pop();
        held.push(c.admit(ip(20)).expect("freed"));
        // All together.
        for n in 30.. {
            match c.admit(ip(n)) {
                Some(x) => held.push(x),
                None => break,
            }
        }
        assert_eq!(held.len(), MAX_CONNS);
        drop(held);
        assert!(c.lock().is_empty());
    }
}
