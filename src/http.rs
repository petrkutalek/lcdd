//! REST adapter over the service layer: HTTP/1.1 with hyper on a tokio runtime.
//!
//! Connection limits (docs/DESIGN.md §6.2): at most `MAX_CONNECTIONS` open connections,
//! request heads of at most `MAX_HEADER_BYTES` that arrive within `HEADER_READ_TIMEOUT`
//! (which also closes idle keep-alive connections), and bodies that are refused by their
//! announced length before anything is buffered.

use std::convert::Infallible;
use std::error::Error as StdError;
use std::future::poll_fn;
use std::io;
use std::net::{IpAddr, SocketAddr};
use std::pin::pin;
use std::sync::Arc;
use std::task::Poll;
use std::time::Duration;

use http_body_util::{BodyExt, Full, LengthLimitError, Limited};
use hyper::body::{Body, Bytes};
use hyper::header::{ALLOW, CONTENT_TYPE, HOST, HeaderMap, HeaderValue, ORIGIN};
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper::{Method, Request, Response, StatusCode};
use hyper_util::rt::{TokioIo, TokioTimer};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use tokio::net::TcpListener;
use tokio::sync::Semaphore;

use crate::constants::{
    BODY_READ_TIMEOUT, HEADER_READ_TIMEOUT, HTTP_BLOCKING_THREADS, HTTP_STOP_TIMEOUT, HTTP_WORKER_THREADS,
    MAX_CONNECTIONS, MAX_HEADER_BYTES, MAX_IMAGE_BODY, MAX_JSON_BODY,
};
use crate::service::{Error, Service, parse_rgb};

type Reply = Response<Full<Bytes>>;

/// Pause after a failed accept() (e.g. out of file descriptors), so the loop does not spin.
const ACCEPT_RETRY: Duration = Duration::from_millis(100);

/// Body of `POST /power`.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PowerBody {
    on: bool,
}

/// Body of `POST /brightness`.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct BrightnessBody {
    level: u8,
}

/// Body of `POST /fill`.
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

/// Serves the REST API on `listen` until `stop` completes, then ends all connections and
/// requests in progress and returns what `stop` returned. `stop` runs inside the runtime
/// (e.g. `signal::stop_requested`) and is first polled before the address is bound.
/// `ready` is called inside the runtime once the address is bound, e.g. to notify systemd
/// and to spawn further tasks; an error from it ends `serve`.
pub fn serve<T>(
    service: Arc<Service>,
    listen: SocketAddr,
    stop: impl Future<Output = io::Result<T>>,
    ready: impl FnOnce() -> io::Result<()>,
) -> io::Result<T> {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(HTTP_WORKER_THREADS)
        .max_blocking_threads(HTTP_BLOCKING_THREADS)
        .thread_name("http")
        .enable_io()
        .enable_time()
        .build()?;
    let result = runtime.block_on(async {
        let mut stop = pin!(stop);
        // set up the stop condition (signal handlers) before serving
        if let Poll::Ready(r) = poll_fn(|cx| Poll::Ready(stop.as_mut().poll(cx))).await {
            return r;
        }
        let listener = TcpListener::bind(listen)
            .await
            .map_err(|e| io::Error::new(e.kind(), format!("cannot listen on {listen}: {e}")))?;
        eprintln!("lcdd: listening on http://{listen}");
        tokio::spawn(accept_loop(service, listener));
        ready()?;
        stop.await
    });
    // drops the accept loop and every connection; a decode in progress may finish first
    runtime.shutdown_timeout(HTTP_STOP_TIMEOUT);
    result
}

/// Accepts connections and serves each in its own task, at most `MAX_CONNECTIONS` at a time.
async fn accept_loop(service: Arc<Service>, listener: TcpListener) {
    let slots = Arc::new(Semaphore::new(MAX_CONNECTIONS));
    // the limit is logged once each time it is reached, not for every refused connection
    let mut at_limit = false;
    loop {
        let (stream, _peer) = match listener.accept().await {
            Ok(c) => c,
            Err(e) => {
                eprintln!("lcdd: http: cannot accept a connection: {e}");
                tokio::time::sleep(ACCEPT_RETRY).await;
                continue;
            }
        };
        let Ok(slot) = Arc::clone(&slots).try_acquire_owned() else {
            if !at_limit {
                eprintln!("lcdd: http: {MAX_CONNECTIONS} connections open; closing new ones until one ends");
                at_limit = true;
            }
            drop(stream);
            continue;
        };
        at_limit = false;
        // responses are small and written at once; Nagle's algorithm would only delay them
        if let Err(e) = stream.set_nodelay(true) {
            eprintln!("lcdd: http: cannot set TCP_NODELAY: {e}");
        }

        let service = Arc::clone(&service);
        tokio::spawn(async move {
            let connection = http1::Builder::new()
                .timer(TokioTimer::new())
                .header_read_timeout(HEADER_READ_TIMEOUT)
                .max_buf_size(MAX_HEADER_BYTES)
                .serve_connection(TokioIo::new(stream), service_fn(move |rq| handle(Arc::clone(&service), rq)));
            // errors here are client behavior (timeouts, resets, malformed requests): not logged
            let _ = connection.await;
            drop(slot);
        });
    }
}

/// Runs the request in its own task, so that a panic fails only this request (500).
async fn handle<B>(service: Arc<Service>, rq: Request<B>) -> Result<Reply, Infallible>
where
    B: Body<Data = Bytes> + Send + 'static,
    B::Error: Into<Box<dyn StdError + Send + Sync>>,
{
    // the panic message has already been printed by the default hook
    let reply = tokio::spawn(route(service, rq))
        .await
        .unwrap_or_else(|_| error(StatusCode::INTERNAL_SERVER_ERROR, "internal error"));
    Ok(reply)
}

/// Answers one request; an error of any check becomes its reply.
async fn route<B>(service: Arc<Service>, rq: Request<B>) -> Reply
where
    B: Body<Data = Bytes> + Send + 'static,
    B::Error: Into<Box<dyn StdError + Send + Sync>>,
{
    dispatch(&service, rq).await.unwrap_or_else(|e| e)
}

/// `Err` carries an error reply, so that every check can use `?`.
async fn dispatch<B>(service: &Service, rq: Request<B>) -> Result<Reply, Reply>
where
    B: Body<Data = Bytes>,
    B::Error: Into<Box<dyn StdError + Send + Sync>>,
{
    let (parts, body) = rq.into_parts();
    // browser protection: requests from web pages carry Origin; DNS rebinding carries a foreign Host
    if parts.headers.contains_key(ORIGIN) {
        return Err(error(StatusCode::FORBIDDEN, "requests with an Origin header are not accepted"));
    }
    if !host_is_local(parts.headers.get(HOST).and_then(|v| v.to_str().ok())) {
        return Err(error(StatusCode::FORBIDDEN, "Host header must be an IP address or localhost"));
    }

    let path = parts.uri.path();
    let query = parts.uri.query().unwrap_or("");
    let Some((method, allow)) = allowed_method(path) else {
        return Err(error(StatusCode::NOT_FOUND, "not found"));
    };
    if parts.method != method {
        let mut reply = error(StatusCode::METHOD_NOT_ALLOWED, "method not allowed");
        reply.headers_mut().insert(ALLOW, HeaderValue::from_static(allow));
        return Err(reply);
    }

    match path {
        "/status" => {
            Query::parse(query, &[])?;
            Ok(json(StatusCode::OK, &service.status()))
        }
        "/framebuffer" => {
            Query::parse(query, &[])?;
            Ok(reply(StatusCode::OK, "image/png", service.screenshot_png().await))
        }
        "/power" => {
            Query::parse(query, &[])?;
            let b: PowerBody = json_body(&parts.headers, body).await?;
            result(service.set_power(b.on).await)
        }
        "/brightness" => {
            Query::parse(query, &[])?;
            let b: BrightnessBody = json_body(&parts.headers, body).await?;
            result(service.set_brightness(b.level).await)
        }
        "/image" => {
            let q = Query::parse(query, &["x", "y", "w", "h", "wait"])?;
            let (x, y, w, h, wait) = (q.num("x")?, q.num("y")?, q.num("w")?, q.num("h")?, q.wait()?);
            if !matches!(content_type(&parts.headers).as_deref(), Some("image/png" | "image/jpeg")) {
                return Err(error(StatusCode::UNSUPPORTED_MEDIA_TYPE, "Content-Type must be image/png or image/jpeg"));
            }
            let data = read_body(body, MAX_IMAGE_BODY).await?;
            accepted(service.draw_image(x, y, w, h, data, wait).await, wait)
        }
        "/fill" => {
            let wait = Query::parse(query, &["wait"])?.wait()?;
            let b: FillBody = json_body(&parts.headers, body).await?;
            let rgb = parse_rgb(&b.color).ok_or_else(|| error(StatusCode::BAD_REQUEST, "color must be RRGGBB"))?;
            accepted(service.fill_rect(b.x, b.y, b.w, b.h, rgb, wait).await, wait)
        }
        "/refresh" => {
            let wait = Query::parse(query, &["wait"])?.wait()?;
            accepted(service.refresh(wait).await, wait)
        }
        "/reset" => {
            let wait = Query::parse(query, &["wait"])?.wait()?;
            accepted(service.reset(wait).await, wait)
        }
        _ => unreachable!("allowed_method covers every path"),
    }
}

/// The one method a known path accepts, with its name for the `Allow` header; `None` for
/// unknown paths.
fn allowed_method(path: &str) -> Option<(Method, &'static str)> {
    match path {
        "/status" | "/framebuffer" => Some((Method::GET, "GET")),
        "/power" | "/brightness" | "/image" | "/fill" | "/refresh" | "/reset" => Some((Method::POST, "POST")),
        _ => None,
    }
}

/// Media type of the request body, lower case and without parameters.
fn content_type(headers: &HeaderMap) -> Option<String> {
    let value = headers.get(CONTENT_TYPE)?.to_str().ok()?;
    Some(value.split(';').next().unwrap_or("").trim().to_ascii_lowercase())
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

/// Reads the whole body, at most `limit` bytes within `BODY_READ_TIMEOUT`. A body whose
/// announced length is too large is refused before any of it is read.
async fn read_body<B>(body: B, limit: usize) -> Result<Bytes, Reply>
where
    B: Body<Data = Bytes>,
    B::Error: Into<Box<dyn StdError + Send + Sync>>,
{
    let too_large = || error(StatusCode::PAYLOAD_TOO_LARGE, &format!("request body larger than {limit} bytes"));
    if body.size_hint().lower() > limit as u64 {
        return Err(too_large());
    }
    match tokio::time::timeout(BODY_READ_TIMEOUT, Limited::new(body, limit).collect()).await {
        Ok(Ok(collected)) => Ok(collected.to_bytes()),
        Ok(Err(e)) if e.is::<LengthLimitError>() => Err(too_large()),
        Ok(Err(e)) => Err(error(StatusCode::BAD_REQUEST, &format!("cannot read body: {e}"))),
        Err(_) => Err(error(StatusCode::REQUEST_TIMEOUT, "request body not received in time")),
    }
}

/// Reads a JSON body of at most `MAX_JSON_BODY` bytes; requires `Content-Type: application/json`.
async fn json_body<T, B>(headers: &HeaderMap, body: B) -> Result<T, Reply>
where
    T: DeserializeOwned,
    B: Body<Data = Bytes>,
    B::Error: Into<Box<dyn StdError + Send + Sync>>,
{
    if content_type(headers).as_deref() != Some("application/json") {
        return Err(error(StatusCode::UNSUPPORTED_MEDIA_TYPE, "Content-Type must be application/json"));
    }
    let data = read_body(body, MAX_JSON_BODY).await?;
    serde_json::from_slice(&data).map_err(|e| error(StatusCode::BAD_REQUEST, &format!("invalid JSON body: {e}")))
}

/// Query string with strict rules: only `allowed` parameters, each at most once.
struct Query<'a> {
    pairs: Vec<(&'a str, &'a str)>,
}

impl<'a> Query<'a> {
    fn parse(q: &'a str, allowed: &[&str]) -> Result<Query<'a>, Reply> {
        let mut pairs: Vec<(&str, &str)> = Vec::new();
        for part in q.split('&').filter(|p| !p.is_empty()) {
            let (k, v) = part.split_once('=').unwrap_or((part, ""));
            if !allowed.contains(&k) {
                return Err(bad_request(format!("unknown query parameter '{k}'")));
            }
            if pairs.iter().any(|(pk, _)| *pk == k) {
                return Err(bad_request(format!("query parameter '{k}' given more than once")));
            }
            pairs.push((k, v));
        }
        Ok(Query { pairs })
    }

    fn get(&self, k: &str) -> Option<&'a str> {
        self.pairs.iter().find(|(pk, _)| *pk == k).map(|(_, v)| *v)
    }

    fn num(&self, k: &str) -> Result<u16, Reply> {
        let v = self.get(k).ok_or_else(|| bad_request(format!("missing query parameter '{k}'")))?;
        v.parse().map_err(|_| bad_request(format!("query parameter '{k}' must be 0..65535, got '{v}'")))
    }

    /// `wait` defaults to 1.
    fn wait(&self) -> Result<bool, Reply> {
        match self.get("wait") {
            None | Some("1") => Ok(true),
            Some("0") => Ok(false),
            Some(v) => Err(bad_request(format!("query parameter 'wait' must be 0 or 1, got '{v}'"))),
        }
    }
}

/// Response with `body` of the media type `content_type`.
fn reply(status: StatusCode, content_type: &'static str, body: impl Into<Bytes>) -> Reply {
    let mut r = Response::new(Full::new(body.into()));
    *r.status_mut() = status;
    r.headers_mut().insert(CONTENT_TYPE, HeaderValue::from_static(content_type));
    r
}

/// Response with `v` as JSON.
fn json<T: Serialize>(status: StatusCode, v: &T) -> Reply {
    // serializing our own plain structs cannot fail
    reply(status, "application/json", serde_json::to_vec(v).expect("JSON serialization"))
}

/// Error response: `{"error": msg}`.
fn error(status: StatusCode, msg: &str) -> Reply {
    json(status, &serde_json::json!({ "error": msg }))
}

/// Error response with status 400.
fn bad_request(msg: String) -> Reply {
    error(StatusCode::BAD_REQUEST, &msg)
}

/// Error reply with the status that `e` maps to.
fn service_error(e: Error) -> Reply {
    match e {
        Error::BadRequest(m) => error(StatusCode::BAD_REQUEST, &m),
        Error::UnsupportedMedia(m) => error(StatusCode::UNSUPPORTED_MEDIA_TYPE, &m),
        Error::Unprocessable(m) => error(StatusCode::UNPROCESSABLE_ENTITY, &m),
        Error::Timeout => error(StatusCode::SERVICE_UNAVAILABLE, &e.to_string()),
        // only produced by the MCP bridge's client, never by `Service`
        Error::Unavailable(m) => error(StatusCode::BAD_GATEWAY, &m),
    }
}

/// 200 with `v` as JSON, or the error reply.
fn result<T: Serialize>(r: Result<T, Error>) -> Result<Reply, Reply> {
    r.map(|v| json(StatusCode::OK, &v)).map_err(service_error)
}

/// 200 after a flush (`wait=1`), 202 when only accepted (`wait=0`).
fn accepted<T: Serialize>(r: Result<T, Error>, wait: bool) -> Result<Reply, Reply> {
    let status = if wait { StatusCode::OK } else { StatusCode::ACCEPTED };
    r.map(|v| json(status, &v)).map_err(service_error)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::constants::DISPLAY;
    use crate::fb::Framebuffer;
    use crate::worker::{Power, Shared, State};

    fn service() -> Arc<Service> {
        let desired = Framebuffer::new(DISPLAY.0, DISPLAY.1, 0);
        Arc::new(Service::new(Arc::new(Shared::new(State::new(desired, Power::Off, 50)))))
    }

    async fn call(method: Method, uri: &str, headers: &[(&str, &str)], body: Vec<u8>) -> Reply {
        let mut rq = Request::builder().method(method).uri(uri).header("Host", "127.0.0.1:8523");
        for (k, v) in headers {
            rq = rq.header(*k, *v);
        }
        handle(service(), rq.body(Full::new(Bytes::from(body))).unwrap()).await.unwrap()
    }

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
        assert_eq!(q.num("x").unwrap(), 1);
        assert!(q.wait().unwrap());
        assert!(q.num("missing").is_err());
        assert!(Query::parse("x=1&x=2", &["x"]).is_err());
        assert!(Query::parse("z=1", &["x"]).is_err());
        assert!(Query::parse("x=-1", &["x"]).unwrap().num("x").is_err());
        assert!(Query::parse("x=70000", &["x"]).unwrap().num("x").is_err());
        assert!(!Query::parse("wait=0", &["wait"]).unwrap().wait().unwrap());
        assert!(Query::parse("wait=yes", &["wait"]).unwrap().wait().is_err());
        assert!(Query::parse("t=1", &[]).is_err());
    }

    #[tokio::test]
    async fn routing_and_request_rules() {
        let json_ct = [("Content-Type", "application/json")];
        let cases = [
            (call(Method::GET, "/status", &[], vec![]).await, StatusCode::OK),
            (call(Method::GET, "/status?t=1", &[], vec![]).await, StatusCode::BAD_REQUEST),
            (call(Method::GET, "/status", &[("Origin", "http://a.example")], vec![]).await, StatusCode::FORBIDDEN),
            (call(Method::GET, "/nope", &[], vec![]).await, StatusCode::NOT_FOUND),
            (call(Method::POST, "/power", &[], b"{\"on\":true}".to_vec()).await, StatusCode::UNSUPPORTED_MEDIA_TYPE),
            (call(Method::POST, "/power", &json_ct, b"{\"on\":1}".to_vec()).await, StatusCode::BAD_REQUEST),
            (
                call(Method::POST, "/power", &json_ct, vec![b' '; MAX_JSON_BODY + 1]).await,
                StatusCode::PAYLOAD_TOO_LARGE,
            ),
            (
                call(
                    Method::POST,
                    "/image?x=0&y=0&w=1&h=1",
                    &[("Content-Type", "image/png")],
                    vec![0; MAX_IMAGE_BODY + 1],
                )
                .await,
                StatusCode::PAYLOAD_TOO_LARGE,
            ),
            (
                call(
                    Method::POST,
                    "/fill?wait=0",
                    &json_ct,
                    b"{\"x\":0,\"y\":0,\"w\":1,\"h\":1,\"color\":\"ff0000\"}".to_vec(),
                )
                .await,
                StatusCode::ACCEPTED,
            ),
        ];
        for (i, (reply, want)) in cases.iter().enumerate() {
            assert_eq!(reply.status(), *want, "case {i}");
            assert_eq!(reply.headers()[CONTENT_TYPE], "application/json", "case {i}");
        }
    }

    #[tokio::test]
    async fn wrong_method_names_the_allowed_one() {
        let r = call(Method::GET, "/power", &[], vec![]).await;
        assert_eq!(r.status(), StatusCode::METHOD_NOT_ALLOWED);
        assert_eq!(r.headers()[ALLOW], "POST");
        let r = call(Method::POST, "/framebuffer", &[], vec![]).await;
        assert_eq!(r.headers()[ALLOW], "GET");
    }

    #[tokio::test]
    async fn framebuffer_is_png() {
        let r = call(Method::GET, "/framebuffer", &[], vec![]).await;
        assert_eq!(r.status(), StatusCode::OK);
        assert_eq!(r.headers()[CONTENT_TYPE], "image/png");
    }
}
