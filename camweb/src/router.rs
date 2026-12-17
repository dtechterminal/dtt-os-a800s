//! Route table with the matching rules of Go's ServeMux (Go 1.22+), which
//! the web UI and the API tests rely on:
//!
//! - patterns are `METHOD /literal/{name}/{rest...}`; a GET route also
//!   serves HEAD; the most specific pattern wins;
//! - non-canonical paths (`//`, `.`, `..`) get a 307 to the cleaned path;
//! - `/x` gets a 307 to `/x/` when only `/x/` matches exactly;
//! - a path that matches another method's pattern gets 405 with `Allow`.
//!
//! The table is generic over the handler type: the v1 API (`v1::routes`) and the static UI
//! each have their own.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use hyper::body::Incoming;
use hyper::{HeaderMap, Method, Request};

use crate::httputil::{Query, mux_clean_path, unescape};
use crate::state::AppState;
use crate::v1::Ctx;
use crate::v1::http::HResult;

pub type BoxFut = Pin<Box<dyn Future<Output = HResult> + Send>>;

/// Values of the pattern's wildcards, unescaped.
#[derive(Default, Debug, Clone)]
pub struct Params(Vec<(String, String)>);

impl Params {
    pub fn get(&self, name: &str) -> &str {
        self.0
            .iter()
            .find(|(k, _)| k == name)
            .map(|(_, v)| v.as_str())
            .unwrap_or("")
    }
}

/// A request for a blocking handler: the body (at most 64 KiB, API.md §2.1) has already been
/// read, hashed and authenticated.
pub struct Req {
    pub method: Method,
    pub query: Query,
    pub raw_query: String,
    pub headers: HeaderMap,
    pub params: Params,
    pub body: Vec<u8>,
    pub ctx: Ctx,
}

pub enum Handler {
    /// Runs on the blocking pool (SD card, nvconf, FIFO work).
    Blocking(fn(&AppState, &Req) -> HResult),
    /// Streams or awaits; gets the whole request (its `Ctx` is in the extensions).
    Async(fn(Arc<AppState>, Request<Incoming>, Params) -> BoxFut),
}

#[derive(Debug)]
enum Seg {
    Lit(String),
    Wild(String),
    Rest(String),
}

struct Route<H> {
    method: Method,
    segs: Vec<Seg>,
    handler: H,
}

pub enum Match<'a, H> {
    Found(&'a H, Params),
    /// 307 to this URL (path and query).
    Redirect(String),
    /// 405; the value is the Allow header.
    NotAllowed(String),
    NotFound,
}

pub struct Router<H = Handler> {
    routes: Vec<Route<H>>,
}

impl<H> Default for Router<H> {
    fn default() -> Self {
        Router { routes: Vec::new() }
    }
}

fn parse_pattern(p: &str) -> Vec<Seg> {
    let p = p.strip_prefix('/').expect("pattern starts with /");
    p.split('/')
        .map(|s| {
            if let Some(w) = s.strip_prefix('{').and_then(|s| s.strip_suffix('}')) {
                match w.strip_suffix("...") {
                    Some(r) => Seg::Rest(r.to_string()),
                    None => Seg::Wild(w.to_string()),
                }
            } else if s.is_empty() {
                Seg::Rest(String::new()) // trailing slash: anonymous rest
            } else {
                Seg::Lit(s.to_string())
            }
        })
        .collect()
}

impl<H> Route<H> {
    /// Specificity rank: literal segments first, then fewer wildcards.
    fn rank(&self) -> (usize, usize, usize) {
        let lits = self
            .segs
            .iter()
            .filter(|s| matches!(s, Seg::Lit(_)))
            .count();
        let rest = self
            .segs
            .iter()
            .filter(|s| matches!(s, Seg::Rest(_)))
            .count();
        (usize::MAX - lits, rest, self.segs.len())
    }

    fn method_ok(&self, m: &Method) -> bool {
        self.method == *m || (self.method == Method::GET && *m == Method::HEAD)
    }

    /// Matches an escaped, cleaned path.
    fn match_path(&self, path: &str) -> Option<Params> {
        let rest = path.strip_prefix('/')?;
        let segs: Vec<&str> = rest.split('/').collect();
        let mut params = Params::default();
        for (i, seg) in self.segs.iter().enumerate() {
            match seg {
                Seg::Rest(name) => {
                    if i >= segs.len() {
                        return None; // "/media" does not match "/media/{path...}"
                    }
                    let remainder = segs[i..].join("/");
                    if !name.is_empty() {
                        params.0.push((name.clone(), unescape(&remainder, false)?));
                    }
                    return Some(params);
                }
                Seg::Lit(l) => {
                    if unescape(segs.get(i)?, false)? != *l {
                        return None;
                    }
                }
                Seg::Wild(name) => {
                    let s = segs.get(i)?;
                    if s.is_empty() {
                        return None;
                    }
                    params.0.push((name.clone(), unescape(s, false)?));
                }
            }
        }
        (segs.len() == self.segs.len()).then_some(params)
    }

    /// Go's exactMatch: a pattern ending in a multi-segment wildcard matches
    /// exactly only the path with as many slashes as it has segments.
    fn exact(&self, path: &str) -> bool {
        if !matches!(self.segs.last(), Some(Seg::Rest(_))) {
            return true;
        }
        if !path.ends_with('/') {
            return false;
        }
        self.segs.len() == path.matches('/').count()
    }
}

impl<H> Router<H> {
    pub fn new() -> Router<H> {
        Router::default()
    }

    /// Adds `METHOD /pattern` (Go ServeMux pattern syntax).
    pub fn route(&mut self, method: Method, pattern: &str, handler: H) {
        self.routes.push(Route {
            method,
            segs: parse_pattern(pattern),
            handler,
        });
        self.routes.sort_by_key(Route::rank);
    }

    fn find(&self, method: &Method, path: &str) -> Option<(&Route<H>, Params)> {
        self.routes
            .iter()
            .filter(|r| r.method_ok(method))
            .find_map(|r| r.match_path(path).map(|p| (r, p)))
    }

    fn allowed(&self, path: &str) -> String {
        let mut ms: Vec<String> = Vec::new();
        for p in [path.to_string(), format!("{path}/")] {
            if p != path && path.ends_with('/') {
                continue;
            }
            for r in &self.routes {
                if r.match_path(&p).is_some() {
                    ms.push(r.method.to_string());
                    if r.method == Method::GET {
                        ms.push("HEAD".into());
                    }
                }
            }
        }
        ms.sort();
        ms.dedup();
        ms.join(", ")
    }

    /// Finds the handler for an escaped request path.
    pub fn lookup(&self, method: &Method, escaped: &str, raw_query: Option<&str>) -> Match<'_, H> {
        let with_query = |p: &str| match raw_query {
            Some(q) if !q.is_empty() => format!("{p}?{q}"),
            _ => p.to_string(),
        };
        let path = mux_clean_path(escaped);
        let found = self.find(method, &path);
        if !found.as_ref().is_some_and(|(r, _)| r.exact(&path))
            && !path.ends_with('/')
            && !path.is_empty()
        {
            let slashed = format!("{path}/");
            if self
                .find(method, &slashed)
                .is_some_and(|(r, _)| r.exact(&slashed))
            {
                return Match::Redirect(with_query(&slashed));
            }
        }
        if path != escaped {
            return Match::Redirect(with_query(&path));
        }
        match found {
            Some((r, params)) => Match::Found(&r.handler, params),
            None => {
                let allow = self.allowed(&path);
                if allow.is_empty() {
                    Match::NotFound
                } else {
                    Match::NotAllowed(allow)
                }
            }
        }
    }
}
