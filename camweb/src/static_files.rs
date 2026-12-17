//! The web UI, embedded at build time from `web/` (see build.rs) and served
//! like Go's http.FileServerFS: `/` serves index.html, `/index.html`
//! redirects to `./`, a trailing slash on a file redirects to the file.

use hyper::header::HeaderMap;
use hyper::{Method, StatusCode};

use crate::httputil::{Body, Resp, http_error, path_clean, response, set_static};
use crate::serve_content::{Source, serve_content};

mod embedded {
    include!(concat!(env!("OUT_DIR"), "/web_files.rs"));
}

/// Embedded file by path relative to `web/` ("" is the root directory).
fn file(rel: &str) -> Option<&'static [u8]> {
    embedded::WEB_FILES
        .iter()
        .find(|(n, _)| *n == rel)
        .map(|(_, b)| *b)
}

fn is_dir(rel: &str) -> bool {
    rel.is_empty()
        || embedded::WEB_FILES
            .iter()
            .any(|(n, _)| n.starts_with(&format!("{rel}/")))
}

/// All embedded file names (for tests and the README).
pub fn names() -> Vec<&'static str> {
    embedded::WEB_FILES.iter().map(|(n, _)| *n).collect()
}

/// Go's localRedirect: 301 with a relative Location, no body.
fn local_redirect(target: &str, raw_query: Option<&str>) -> Resp {
    let mut loc = target.to_string();
    if let Some(q) = raw_query.filter(|q| !q.is_empty()) {
        loc.push('?');
        loc.push_str(q);
    }
    let mut h = HeaderMap::new();
    crate::httputil::set(&mut h, hyper::header::LOCATION, &loc);
    response(StatusCode::MOVED_PERMANENTLY, h, Body::empty())
}

fn base(p: &str) -> &str {
    let p = p.trim_end_matches('/');
    match p.rfind('/') {
        Some(i) => &p[i + 1..],
        None if p.is_empty() => "/",
        None => p,
    }
}

fn html_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&#34;")
        .replace('\'', "&#39;")
}

fn dir_list(rel: &str) -> Resp {
    let prefix = if rel.is_empty() {
        String::new()
    } else {
        format!("{rel}/")
    };
    let mut names: Vec<String> = embedded::WEB_FILES
        .iter()
        .filter_map(|(n, _)| n.strip_prefix(prefix.as_str()))
        .map(|r| match r.split_once('/') {
            Some((d, _)) => format!("{d}/"),
            None => r.to_string(),
        })
        .collect();
    names.sort();
    names.dedup();
    let mut s = String::from(
        "<!doctype html>\n<meta name=\"viewport\" content=\"width=device-width\">\n<pre>\n",
    );
    for n in names {
        s.push_str(&format!(
            "<a href=\"{}\">{}</a>\n",
            html_escape(&n),
            html_escape(&n)
        ));
    }
    s.push_str("</pre>\n");
    let mut h = HeaderMap::new();
    set_static(&mut h, "content-type", "text/html; charset=utf-8");
    response(StatusCode::OK, h, Body::from_vec(s.into_bytes()))
}

/// Serves `url_path` (the decoded request path).
pub async fn serve(
    method: &Method,
    req: &HeaderMap,
    url_path: &str,
    raw_query: Option<&str>,
) -> Resp {
    let upath = if url_path.starts_with('/') {
        url_path.to_string()
    } else {
        format!("/{url_path}")
    };
    if url_path.ends_with("/index.html") {
        return local_redirect("./", raw_query);
    }
    let name = path_clean(&upath);
    let rel = name.trim_start_matches('/');
    let (data, dir) = match file(rel) {
        Some(d) => (Some(d), false),
        None if is_dir(rel) => (None, true),
        None => return http_error(StatusCode::NOT_FOUND, "404 page not found"),
    };
    if dir && !url_path.ends_with('/') {
        return local_redirect(&format!("{}/", base(url_path)), raw_query);
    }
    if !dir && url_path.ends_with('/') {
        let b = base(url_path);
        let b = if b == "/" || b == "." { "" } else { b };
        return local_redirect(&format!("../{b}"), raw_query);
    }
    let (data, fname) = match data {
        Some(d) => (d, base(rel).to_string()),
        None => {
            let index = if rel.is_empty() {
                "index.html".to_string()
            } else {
                format!("{rel}/index.html")
            };
            match file(&index) {
                Some(d) => (d, "index.html".to_string()),
                None => return dir_list(rel),
            }
        }
    };
    // Embedded files have no modification time, so no Last-Modified.
    serve_content(
        method,
        req,
        HeaderMap::new(),
        &fname,
        None,
        data.len() as u64,
        Source::Mem(data),
    )
    .await
}
