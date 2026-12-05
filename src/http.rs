//! REST adapter over the service layer (tiny_http, a fixed pool of threads).

use std::io::{self, Read};
use std::net::{IpAddr, SocketAddr};
use std::panic::{self, AssertUnwindSafe};
use std::sync::Arc;
use std::thread;

use serde::{Deserialize, Serialize};
use tiny_http::{Header, Method, Request, Response, Server};

use crate::constants::HTTP_THREADS;
use crate::service::{Error, Service, parse_rgb};

type Reply = (u16, &'static str, Vec<u8>);

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PowerBody {
    on: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct BrightnessBody {
    level: u8,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct FillBody {
    x: u16,
    y: u16,
    w: u16,
    h: u16,
    /// RRGGBB
    color: String,
}

pub fn serve(service: Arc<Service>, listen: SocketAddr, max_body: usize) -> io::Result<()> {
    let server =
        Arc::new(Server::http(listen).map_err(|e| io::Error::other(format!("cannot listen on {listen}: {e}")))?);
    eprintln!("lcdd: listening on http://{listen}");

    let workers: Vec<_> = (0..HTTP_THREADS)
        .map(|i| {
            let server = Arc::clone(&server);
            let service = Arc::clone(&service);
            thread::Builder::new()
                .name(format!("http-{i}"))
                .spawn(move || {
                    loop {
                        match server.recv() {
                            Ok(rq) => handle(&service, rq, max_body),
                            Err(e) => eprintln!("lcdd: http: {e}"),
                        }
                    }
                })
                .expect("spawn http thread")
        })
        .collect();
    // the threads loop forever and catch panics per request (see `handle`)
    for w in workers {
        if w.join().is_err() {
            return Err(io::Error::other("http thread ended unexpectedly"));
        }
    }
    Ok(())
}

fn handle(service: &Service, mut rq: Request, max_body: usize) {
    // a panic fails this request only; the thread keeps serving (the message is
    // printed by the default hook)
    let (code, content_type, body) = panic::catch_unwind(AssertUnwindSafe(|| route(service, &mut rq, max_body)))
        .unwrap_or_else(|_| error(500, "internal error"));
    let mut resp = Response::from_data(body).with_status_code(code);
    if let Ok(h) = Header::from_bytes(&b"Content-Type"[..], content_type.as_bytes()) {
        resp = resp.with_header(h);
    }
    if code == 405 {
        let allow = if matches!(rq.url().split('?').next(), Some("/status" | "/framebuffer")) { "GET" } else { "POST" };
        if let Ok(h) = Header::from_bytes(&b"Allow"[..], allow.as_bytes()) {
            resp = resp.with_header(h);
        }
    }
    if let Err(e) = rq.respond(resp) {
        eprintln!("lcdd: http: cannot send response: {e}");
    }
}

fn route(service: &Service, rq: &mut Request, max_body: usize) -> Reply {
    // browser protection: requests from web pages carry Origin; DNS rebinding carries a foreign Host
    if header(rq, "Origin").is_some() {
        return error(403, "requests with an Origin header are not accepted");
    }
    if !host_is_local(header(rq, "Host")) {
        return error(403, "Host header must be an IP address or localhost");
    }

    let url = rq.url().to_string();
    let (path, query) = url.split_once('?').unwrap_or((&url, ""));
    let method = rq.method().clone();

    match (path, method) {
        ("/status", Method::Get) => json(200, &service.status()),
        ("/framebuffer", Method::Get) => (200, "image/png", service.screenshot_png()),
        ("/power", Method::Post) => {
            let b: PowerBody = match json_body(rq, max_body) {
                Ok(b) => b,
                Err(r) => return r,
            };
            result(service.set_power(b.on))
        }
        ("/brightness", Method::Post) => {
            let b: BrightnessBody = match json_body(rq, max_body) {
                Ok(b) => b,
                Err(r) => return r,
            };
            result(service.set_brightness(b.level))
        }
        ("/image", Method::Post) => {
            let q = match Query::parse(query, &["x", "y", "w", "h", "wait"]) {
                Ok(q) => q,
                Err(e) => return error(400, &e),
            };
            let (x, y, w, h, wait) = match (q.num("x"), q.num("y"), q.num("w"), q.num("h"), q.wait()) {
                (Ok(x), Ok(y), Ok(w), Ok(h), Ok(wait)) => (x, y, w, h, wait),
                (Err(e), ..) | (_, Err(e), ..) | (_, _, Err(e), ..) | (_, _, _, Err(e), _) | (.., Err(e)) => {
                    return error(400, &e);
                }
            };
            if !matches!(content_type(rq).as_deref(), Some("image/png" | "image/jpeg")) {
                return error(415, "Content-Type must be image/png or image/jpeg");
            }
            let data = match read_body(rq, max_body) {
                Ok(d) => d,
                Err(r) => return r,
            };
            accepted(service.draw_image(x, y, w, h, &data, wait), wait)
        }
        ("/fill", Method::Post) => {
            let wait = match Query::parse(query, &["wait"]).and_then(|q| q.wait()) {
                Ok(w) => w,
                Err(e) => return error(400, &e),
            };
            let b: FillBody = match json_body(rq, max_body) {
                Ok(b) => b,
                Err(r) => return r,
            };
            let Some(rgb) = parse_rgb(&b.color) else {
                return error(400, "color must be RRGGBB");
            };
            accepted(service.fill_rect(b.x, b.y, b.w, b.h, rgb, wait), wait)
        }
        ("/refresh", Method::Post) => {
            let wait = match Query::parse(query, &["wait"]).and_then(|q| q.wait()) {
                Ok(w) => w,
                Err(e) => return error(400, &e),
            };
            accepted(service.refresh(wait), wait)
        }
        ("/status" | "/framebuffer" | "/power" | "/brightness" | "/image" | "/fill" | "/refresh", _) => {
            error(405, "method not allowed")
        }
        _ => error(404, "not found"),
    }
}

fn header<'a>(rq: &'a Request, name: &'static str) -> Option<&'a str> {
    rq.headers().iter().find(|h| h.field.equiv(name)).map(|h| h.value.as_str())
}

fn content_type(rq: &Request) -> Option<String> {
    header(rq, "Content-Type").map(|v| v.split(';').next().unwrap_or("").trim().to_ascii_lowercase())
}

/// Accepts `localhost`, IPv4 and bracketed IPv6 literals, each with an optional port.
fn host_is_local(host: Option<&str>) -> bool {
    let Some(host) = host else { return false };
    let name = if let Some(rest) = host.strip_prefix('[') {
        match rest.split_once(']') {
            Some((v6, _)) => v6,
            None => return false,
        }
    } else {
        host.rsplit_once(':').map_or(host, |(h, _)| h)
    };
    name.eq_ignore_ascii_case("localhost") || name.parse::<IpAddr>().is_ok()
}

fn read_body(rq: &mut Request, max_body: usize) -> Result<Vec<u8>, Reply> {
    if rq.body_length().is_some_and(|n| n > max_body) {
        return Err(error(413, "request body too large"));
    }
    let mut data = Vec::new();
    // one byte more than allowed tells "too large" apart from "exactly at the limit"
    if let Err(e) = rq.as_reader().take(max_body as u64 + 1).read_to_end(&mut data) {
        return Err(error(400, &format!("cannot read body: {e}")));
    }
    if data.len() > max_body {
        return Err(error(413, "request body too large"));
    }
    Ok(data)
}

fn json_body<T: for<'de> Deserialize<'de>>(rq: &mut Request, max_body: usize) -> Result<T, Reply> {
    if content_type(rq).as_deref() != Some("application/json") {
        return Err(error(415, "Content-Type must be application/json"));
    }
    let data = read_body(rq, max_body)?;
    serde_json::from_slice(&data).map_err(|e| error(400, &format!("invalid JSON body: {e}")))
}

struct Query<'a> {
    pairs: Vec<(&'a str, &'a str)>,
}

impl<'a> Query<'a> {
    fn parse(q: &'a str, allowed: &[&str]) -> Result<Query<'a>, String> {
        let mut pairs: Vec<(&str, &str)> = Vec::new();
        for part in q.split('&').filter(|p| !p.is_empty()) {
            let (k, v) = part.split_once('=').unwrap_or((part, ""));
            if !allowed.contains(&k) {
                return Err(format!("unknown query parameter '{k}'"));
            }
            if pairs.iter().any(|(pk, _)| *pk == k) {
                return Err(format!("query parameter '{k}' given more than once"));
            }
            pairs.push((k, v));
        }
        Ok(Query { pairs })
    }

    fn get(&self, k: &str) -> Option<&'a str> {
        self.pairs.iter().find(|(pk, _)| *pk == k).map(|(_, v)| *v)
    }

    fn num(&self, k: &str) -> Result<u16, String> {
        let v = self.get(k).ok_or_else(|| format!("missing query parameter '{k}'"))?;
        v.parse().map_err(|_| format!("query parameter '{k}' must be 0..65535, got '{v}'"))
    }

    /// `wait` defaults to 1.
    fn wait(&self) -> Result<bool, String> {
        match self.get("wait") {
            None | Some("1") => Ok(true),
            Some("0") => Ok(false),
            Some(v) => Err(format!("query parameter 'wait' must be 0 or 1, got '{v}'")),
        }
    }
}

fn json<T: Serialize>(code: u16, v: &T) -> Reply {
    // serializing our own plain structs cannot fail
    (code, "application/json", serde_json::to_vec(v).expect("JSON serialization"))
}

fn error(code: u16, msg: &str) -> Reply {
    json(code, &serde_json::json!({ "error": msg }))
}

fn service_error(e: Error) -> Reply {
    match e {
        Error::BadRequest(m) => error(400, &m),
        Error::UnsupportedMedia(m) => error(415, &m),
        Error::Unprocessable(m) => error(422, &m),
        Error::Timeout => error(503, &e.to_string()),
        // only produced by the MCP bridge's client, never by `Service`
        Error::Unavailable(m) => error(502, &m),
    }
}

fn result<T: Serialize>(r: Result<T, Error>) -> Reply {
    match r {
        Ok(v) => json(200, &v),
        Err(e) => service_error(e),
    }
}

/// 200 after a flush (`wait=1`), 202 when only accepted (`wait=0`).
fn accepted<T: Serialize>(r: Result<T, Error>, wait: bool) -> Reply {
    match r {
        Ok(v) => json(if wait { 200 } else { 202 }, &v),
        Err(e) => service_error(e),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn host_check() {
        assert!(host_is_local(Some("127.0.0.1:8523")));
        assert!(host_is_local(Some("localhost:8523")));
        assert!(host_is_local(Some("LOCALHOST")));
        assert!(host_is_local(Some("[::1]:8523")));
        assert!(host_is_local(Some("192.168.1.5")));
        assert!(!host_is_local(Some("evil.example:8523")));
        assert!(!host_is_local(Some("[::1")));
        assert!(!host_is_local(None));
    }

    #[test]
    fn query_parsing() {
        let q = Query::parse("x=1&y=2&w=3&h=4", &["x", "y", "w", "h", "wait"]).unwrap();
        assert_eq!(q.num("x"), Ok(1));
        assert_eq!(q.wait(), Ok(true));
        assert!(q.num("missing").is_err());
        assert!(Query::parse("x=1&x=2", &["x"]).is_err());
        assert!(Query::parse("z=1", &["x"]).is_err());
        assert!(Query::parse("x=-1", &["x"]).unwrap().num("x").is_err());
        assert!(Query::parse("x=70000", &["x"]).unwrap().num("x").is_err());
        assert_eq!(Query::parse("wait=0", &["wait"]).unwrap().wait(), Ok(false));
        assert!(Query::parse("wait=yes", &["wait"]).unwrap().wait().is_err());
    }
}
