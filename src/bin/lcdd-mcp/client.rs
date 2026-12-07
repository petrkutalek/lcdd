//! `mcp::Lcd` implemented as a client of the daemon's REST API (used by `lcdd-mcp`).
//! Minimal HTTP/1.1 over `std::net::TcpStream`, one connection per call.

use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::time::Duration;

use serde::de::DeserializeOwned;
use serde_json::{Value, json};

use crate::mcp::Lcd;
use lcdd::service::{DrawResult, Error, Status, sniff};

/// Time to open the TCP connection to the daemon.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(2);

/// Longer than the daemon's wait timeout (5 s) plus a full-frame transfer.
const IO_TIMEOUT: Duration = Duration::from_secs(15);

/// Largest accepted response (a 320x480 PNG screenshot is below 1 MiB).
const MAX_RESPONSE: u64 = 16 * 1024 * 1024;

/// Client of the daemon at `addr`.
pub struct HttpLcd {
    addr: SocketAddr,
}

impl HttpLcd {
    pub fn new(addr: SocketAddr) -> HttpLcd {
        HttpLcd { addr }
    }

    /// Sends one request and returns the body of a 200 or 202 response; any other status
    /// becomes the matching `Error`.
    fn request(&self, method: &str, path: &str, content_type: Option<&str>, body: &[u8]) -> Result<Vec<u8>, Error> {
        let unavailable = |e: std::io::Error| Error::Unavailable(format!("{}: {e}", self.addr));
        let mut s = TcpStream::connect_timeout(&self.addr, CONNECT_TIMEOUT).map_err(unavailable)?;
        s.set_read_timeout(Some(IO_TIMEOUT)).map_err(unavailable)?;
        s.set_write_timeout(Some(IO_TIMEOUT)).map_err(unavailable)?;

        let content_type = content_type.map(|ct| format!("Content-Type: {ct}\r\n")).unwrap_or_default();
        let head = format!(
            "{method} {path} HTTP/1.1\r\nHost: {}\r\nConnection: close\r\n{content_type}Content-Length: {}\r\n\r\n",
            self.addr,
            body.len()
        );
        s.write_all(head.as_bytes()).map_err(unavailable)?;
        s.write_all(body).map_err(unavailable)?;

        let mut raw = Vec::new();
        s.take(MAX_RESPONSE).read_to_end(&mut raw).map_err(unavailable)?;
        let (code, body) = parse_response(&raw).map_err(Error::Unavailable)?;
        if code == 200 || code == 202 {
            return Ok(body);
        }
        let msg = serde_json::from_slice::<Value>(&body)
            .ok()
            .and_then(|v| v["error"].as_str().map(str::to_owned))
            .unwrap_or_else(|| format!("HTTP {code}"));
        Err(match code {
            400 => Error::BadRequest(msg),
            415 => Error::UnsupportedMedia(msg),
            422 => Error::Unprocessable(msg),
            503 => Error::Timeout,
            _ => Error::Unavailable(format!("HTTP {code}: {msg}")),
        })
    }

    /// Sends `body` as JSON, if any, and decodes the JSON response.
    fn json<T: DeserializeOwned>(&self, method: &str, path: &str, body: Option<&Value>) -> Result<T, Error> {
        let (content_type, data) = match body {
            // serializing a `Value` cannot fail
            Some(b) => (Some("application/json"), serde_json::to_vec(b).expect("JSON serialization")),
            None => (None, Vec::new()),
        };
        decode(&self.request(method, path, content_type, &data)?)
    }
}

/// Decodes a JSON response of the daemon.
fn decode<T: DeserializeOwned>(body: &[u8]) -> Result<T, Error> {
    serde_json::from_slice(body).map_err(|e| Error::Unavailable(format!("unexpected response: {e}")))
}

/// Value of the `wait` query parameter.
fn wait_q(wait: bool) -> &'static str {
    if wait { "1" } else { "0" }
}

impl Lcd for HttpLcd {
    fn status(&self) -> Result<Status, Error> {
        self.json("GET", "/status", None)
    }
    fn set_power(&self, on: bool) -> Result<Status, Error> {
        self.json("POST", "/power", Some(&json!({ "on": on })))
    }
    fn set_brightness(&self, level: u8) -> Result<Status, Error> {
        self.json("POST", "/brightness", Some(&json!({ "level": level })))
    }
    fn draw_image(&self, x: u16, y: u16, w: u16, h: u16, data: &[u8], wait: bool) -> Result<DrawResult, Error> {
        let ct = match sniff(data) {
            Some(image::ImageFormat::Png) => "image/png",
            Some(_) => "image/jpeg",
            None => return Err(Error::UnsupportedMedia("data is neither PNG nor JPEG".into())),
        };
        let path = format!("/image?x={x}&y={y}&w={w}&h={h}&wait={}", wait_q(wait));
        decode(&self.request("POST", &path, Some(ct), data)?)
    }
    fn fill_rect(&self, x: u16, y: u16, w: u16, h: u16, rgb: (u8, u8, u8), wait: bool) -> Result<DrawResult, Error> {
        let color = format!("{:02x}{:02x}{:02x}", rgb.0, rgb.1, rgb.2);
        let path = format!("/fill?wait={}", wait_q(wait));
        self.json("POST", &path, Some(&json!({ "x": x, "y": y, "w": w, "h": h, "color": color })))
    }
    fn refresh(&self, wait: bool) -> Result<DrawResult, Error> {
        self.json("POST", &format!("/refresh?wait={}", wait_q(wait)), None)
    }
    fn screenshot_png(&self) -> Result<Vec<u8>, Error> {
        self.request("GET", "/framebuffer", None, &[])
    }
}

/// Splits a raw HTTP/1.1 response into status code and body (Content-Length or chunked).
fn parse_response(raw: &[u8]) -> Result<(u16, Vec<u8>), String> {
    let split = raw.windows(4).position(|w| w == b"\r\n\r\n").ok_or("incomplete HTTP response")?;
    let head = std::str::from_utf8(&raw[..split]).map_err(|_| "non-UTF-8 HTTP header")?;
    let body = &raw[split + 4..];
    let mut lines = head.split("\r\n");
    let status = lines.next().unwrap_or("");
    let code: u16 = status
        .split_whitespace()
        .nth(1)
        .and_then(|c| c.parse().ok())
        .ok_or_else(|| format!("bad status line '{status}'"))?;

    let mut length: Option<usize> = None;
    let mut chunked = false;
    for line in lines {
        let Some((k, v)) = line.split_once(':') else { continue };
        let (k, v) = (k.trim(), v.trim());
        if k.eq_ignore_ascii_case("content-length") {
            length = Some(v.parse().map_err(|_| "bad Content-Length")?);
        } else if k.eq_ignore_ascii_case("transfer-encoding") && v.eq_ignore_ascii_case("chunked") {
            chunked = true;
        }
    }
    if chunked {
        return Ok((code, dechunk(body)?));
    }
    match length {
        Some(n) if n <= body.len() => Ok((code, body[..n].to_vec())),
        Some(_) => Err("truncated HTTP body".into()),
        None => Ok((code, body.to_vec())),
    }
}

/// Body of a chunked response; trailers are ignored.
fn dechunk(mut data: &[u8]) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    loop {
        let eol = data.windows(2).position(|w| w == b"\r\n").ok_or("bad chunk header")?;
        let size_txt = std::str::from_utf8(&data[..eol]).map_err(|_| "bad chunk header")?;
        let size_txt = size_txt.split(';').next().unwrap_or("").trim();
        let size = usize::from_str_radix(size_txt, 16).map_err(|_| "bad chunk size")?;
        data = &data[eol + 2..];
        if size == 0 {
            return Ok(out);
        }
        if data.len() < size + 2 {
            return Err("truncated chunk".into());
        }
        out.extend_from_slice(&data[..size]);
        data = &data[size + 2..];
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn content_length_body() {
        let r = b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nContent-Type: x\r\n\r\nhiXX";
        assert_eq!(parse_response(r).unwrap(), (200, b"hi".to_vec()));
    }

    #[test]
    fn chunked_body() {
        let r = b"HTTP/1.1 422 Unprocessable\r\nTransfer-Encoding: chunked\r\n\r\n3\r\nabc\r\n2;x=y\r\nde\r\n0\r\n\r\n";
        assert_eq!(parse_response(r).unwrap(), (422, b"abcde".to_vec()));
    }

    #[test]
    fn broken_responses() {
        assert!(parse_response(b"HTTP/1.1 200 OK\r\n").is_err());
        assert!(parse_response(b"garbage\r\n\r\n").is_err());
        assert!(parse_response(b"HTTP/1.1 200 OK\r\nContent-Length: 9\r\n\r\nshort").is_err());
    }

    #[test]
    fn unreachable_daemon_is_unavailable() {
        // port 1 on loopback: nothing listens there
        let lcd = HttpLcd::new("127.0.0.1:1".parse().unwrap());
        assert!(matches!(lcd.status(), Err(Error::Unavailable(_))));
    }
}
