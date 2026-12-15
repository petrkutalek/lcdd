//! MCP (Model Context Protocol) dispatcher of the bridge `lcdd-mcp`: JSON-RPC 2.0
//! messages -> `Lcd` calls. Stateless: tools only, no sessions, no server-initiated
//! messages. The daemon itself contains no MCP code.

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::base64;
use lcdd::constants::DISPLAY;
use lcdd::service::{DrawResult, Error, Status, parse_rgb};

/// Supported protocol revisions, newest first. The tool subset used here is identical in all.
pub const PROTOCOL_VERSIONS: [&str; 3] = ["2025-11-25", "2025-06-18", "2025-03-26"];

/// JSON-RPC 2.0 error codes.
pub const PARSE_ERROR: i64 = -32700;
pub const INVALID_REQUEST: i64 = -32600;
pub const METHOD_NOT_FOUND: i64 = -32601;
pub const INVALID_PARAMS: i64 = -32602;

/// `instructions` of the `initialize` result: usage hints for the model.
const INSTRUCTIONS: &str = "Controls a 320x480 pixel USB LCD in portrait orientation, origin top-left. \
Use get_screenshot to see the current content. Images must have exactly the size given by w and h; \
transparent PNG pixels keep the existing content. Only changed pixels are sent to the device; \
a full-screen update takes about 1.25 s.";

/// Display operations used by the tools; implemented over the REST API by
/// `client::HttpLcd` and by a mock in the tests below.
pub trait Lcd: Send + Sync {
    fn status(&self) -> Result<Status, Error>;
    fn set_power(&self, on: bool) -> Result<Status, Error>;
    fn set_brightness(&self, level: u8) -> Result<Status, Error>;
    fn draw_image(&self, x: u16, y: u16, w: u16, h: u16, data: &[u8], wait: bool) -> Result<DrawResult, Error>;
    fn fill_rect(&self, x: u16, y: u16, w: u16, h: u16, rgb: (u8, u8, u8), wait: bool) -> Result<DrawResult, Error>;
    fn refresh(&self, wait: bool) -> Result<DrawResult, Error>;
    fn screenshot_png(&self) -> Result<Vec<u8>, Error>;
}

/// Handles one message given as JSON text (UTF-8). Returns the response, or `None` for
/// notifications and client responses.
pub fn handle_bytes(lcd: &dyn Lcd, text: &[u8]) -> Option<Value> {
    match serde_json::from_slice::<Value>(text) {
        Ok(v) => handle(lcd, v),
        Err(e) => Some(error_response(Value::Null, PARSE_ERROR, &format!("parse error: {e}"))),
    }
}

/// Handles one parsed message. Returns the response, or `None` for notifications and
/// client responses.
pub fn handle(lcd: &dyn Lcd, msg: Value) -> Option<Value> {
    if msg.is_array() {
        return Some(error_response(Value::Null, INVALID_REQUEST, "JSON-RPC batches are not supported"));
    }
    let Some(obj) = msg.as_object() else {
        return Some(error_response(Value::Null, INVALID_REQUEST, "message must be a JSON object"));
    };
    let id = obj.get("id").cloned();
    if obj.get("jsonrpc").and_then(Value::as_str) != Some("2.0") {
        return Some(error_response(id.unwrap_or(Value::Null), INVALID_REQUEST, "jsonrpc must be \"2.0\""));
    }
    let Some(method) = obj.get("method").and_then(Value::as_str) else {
        // a response from the client (we never send requests): nothing to answer
        if obj.contains_key("result") || obj.contains_key("error") {
            return None;
        }
        return Some(error_response(id.unwrap_or(Value::Null), INVALID_REQUEST, "missing method"));
    };
    // notifications (initialized, cancelled, ...) need no action from a stateless server
    let id = id?;
    if !(id.is_string() || id.is_i64() || id.is_u64()) {
        return Some(error_response(Value::Null, INVALID_REQUEST, "id must be a string or an integer"));
    }
    let params = obj.get("params").cloned().unwrap_or_else(|| json!({}));

    let result = match method {
        "initialize" => Ok(initialize(&params)),
        "ping" => Ok(json!({})),
        "tools/list" => Ok(json!({ "tools": tool_definitions() })),
        "tools/call" => tools_call(lcd, &params),
        _ => Err((METHOD_NOT_FOUND, format!("method not found: {method}"))),
    };
    Some(match result {
        Ok(r) => json!({ "jsonrpc": "2.0", "id": id, "result": r }),
        Err((code, m)) => error_response(id, code, &m),
    })
}

/// JSON-RPC error response.
fn error_response(id: Value, code: i64, message: &str) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "error": { "code": code, "message": message } })
}

/// Result of `initialize`: the negotiated protocol revision and the server's capabilities.
fn initialize(params: &Value) -> Value {
    let requested = params["protocolVersion"].as_str().unwrap_or("");
    let version = if PROTOCOL_VERSIONS.contains(&requested) { requested } else { PROTOCOL_VERSIONS[0] };
    json!({
        "protocolVersion": version,
        "capabilities": { "tools": { "listChanged": false } },
        "serverInfo": {
            "name": "lcdd",
            "title": "USB LCD display",
            "version": env!("CARGO_PKG_VERSION"),
        },
        "instructions": INSTRUCTIONS,
    })
}

/// Schema properties `x`, `y`, `w`, `h` of a rectangle on the display.
fn rect_props() -> Value {
    let (w, h) = DISPLAY;
    json!({
        "x": { "type": "integer", "minimum": 0, "maximum": w - 1, "description": "left edge, pixels" },
        "y": { "type": "integer", "minimum": 0, "maximum": h - 1, "description": "top edge, pixels" },
        "w": {
            "type": "integer", "minimum": 1, "maximum": w,
            "description": "width, pixels; x + w <= display width",
        },
        "h": {
            "type": "integer", "minimum": 1, "maximum": h,
            "description": "height, pixels; y + h <= display height",
        },
    })
}

/// Schema property `wait`.
fn wait_prop() -> Value {
    json!({
        "type": "boolean",
        "default": true,
        "description": "wait until the data has been sent to the device (default true)",
    })
}

/// Input schema: an object with exactly `props`, of which `required` must be given.
fn object_schema(props: Value, required: &[&str]) -> Value {
    json!({ "type": "object", "properties": props, "required": required, "additionalProperties": false })
}

/// Result of `tools/list`.
fn tool_definitions() -> Value {
    let (w, h) = DISPLAY;
    let read_only = json!({ "readOnlyHint": true });
    let setting = json!({ "readOnlyHint": false, "destructiveHint": false, "idempotentHint": true });
    let drawing = json!({ "readOnlyHint": false, "destructiveHint": true, "idempotentHint": true });

    let mut image_props = rect_props();
    image_props["data"] = json!({
        "type": "string",
        "contentEncoding": "base64",
        "description": "PNG or JPEG file, base64-encoded; exactly w x h pixels",
    });
    image_props["wait"] = wait_prop();
    let mut fill_props = rect_props();
    fill_props["color"] = json!({ "type": "string", "pattern": "^[0-9A-Fa-f]{6}$", "description": "RRGGBB" });
    fill_props["wait"] = wait_prop();
    let level_props = json!({ "level": { "type": "integer", "minimum": 0, "maximum": 100 } });

    json!([
        {
            "name": "get_status",
            "title": "Display status",
            "description": "Display state: connected, power (on / off / off-until-image), brightness, size, \
                            orientation, transfer statistics, and whether the daemon's serial worker is \
                            stalled because the display stopped taking data (a re-plug or `lcdd usb-reset` ends it).",
            "inputSchema": object_schema(json!({}), &[]),
            "annotations": read_only,
        },
        {
            "name": "get_screenshot",
            "title": "Display content",
            "description": "Current display content (what the daemon holds for the display) as a PNG image.",
            "inputSchema": object_schema(json!({}), &[]),
            "annotations": read_only,
        },
        {
            "name": "set_power",
            "title": "Display on/off",
            "description": "Switch the display on or off. Drawing still works while off; \
                            the content appears when switched on.",
            "inputSchema": object_schema(json!({ "on": { "type": "boolean" } }), &["on"]),
            "annotations": setting,
        },
        {
            "name": "set_brightness",
            "title": "Display brightness",
            "description": "Set the backlight brightness in percent. 0 is dark.",
            "inputSchema": object_schema(level_props, &["level"]),
            "annotations": setting,
        },
        {
            "name": "draw_image",
            "title": "Draw image",
            "description": format!(
                "Draw a PNG or JPEG image into the rectangle x, y, w, h of the {w}x{h} display. \
                 The image must be exactly w x h pixels (no scaling); \
                 transparent PNG pixels keep the existing content."
            ),
            "inputSchema": object_schema(image_props, &["x", "y", "w", "h", "data"]),
            "annotations": drawing,
        },
        {
            "name": "fill_rect",
            "title": "Fill rectangle",
            "description": format!("Fill the rectangle x, y, w, h of the {w}x{h} display with one color."),
            "inputSchema": object_schema(fill_props, &["x", "y", "w", "h", "color"]),
            "annotations": drawing,
        },
        {
            "name": "refresh",
            "title": "Redraw display",
            "description": "Send the whole content to the device again (takes about 1.25 s).",
            "inputSchema": object_schema(json!({ "wait": wait_prop() }), &[]),
            "annotations": setting,
        },
    ])
}

/// Arguments of `get_status` and `get_screenshot`.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct NoArgs {}

/// Arguments of `set_power`.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PowerArgs {
    on: bool,
}

/// Arguments of `set_brightness`.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct BrightnessArgs {
    level: u8,
}

/// Default of the `wait` argument.
fn default_wait() -> bool {
    true
}

/// Arguments of `draw_image`.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ImageArgs {
    x: u16,
    y: u16,
    w: u16,
    h: u16,
    data: String,
    #[serde(default = "default_wait")]
    wait: bool,
}

/// Arguments of `fill_rect`.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct FillArgs {
    x: u16,
    y: u16,
    w: u16,
    h: u16,
    color: String,
    #[serde(default = "default_wait")]
    wait: bool,
}

/// Arguments of `refresh`.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RefreshArgs {
    #[serde(default = "default_wait")]
    wait: bool,
}

/// Runs a `tools/call`. Only an unknown or missing tool name is a JSON-RPC error.
fn tools_call(lcd: &dyn Lcd, params: &Value) -> Result<Value, (i64, String)> {
    let name = params["name"].as_str().ok_or((INVALID_PARAMS, "missing tool name".to_owned()))?;
    let args = match params.get("arguments") {
        None | Some(Value::Null) => json!({}),
        Some(a) => a.clone(),
    };
    // input and execution errors are tool results (isError), so the model can correct itself
    let result = match name {
        "get_status" => parse::<NoArgs>(args).and_then(|_| as_text(lcd.status())),
        "get_screenshot" => parse::<NoArgs>(args).and_then(|_| {
            lcd.screenshot_png().map_err(|e| e.to_string()).map(|png| {
                json!({ "content": [{ "type": "image", "data": base64::encode(&png), "mimeType": "image/png" }] })
            })
        }),
        "set_power" => parse::<PowerArgs>(args).and_then(|a| as_text(lcd.set_power(a.on))),
        "set_brightness" => parse::<BrightnessArgs>(args).and_then(|a| as_text(lcd.set_brightness(a.level))),
        "draw_image" => parse::<ImageArgs>(args).and_then(|a| {
            let data = base64::decode(&a.data)?;
            as_text(lcd.draw_image(a.x, a.y, a.w, a.h, &data, a.wait))
        }),
        "fill_rect" => parse::<FillArgs>(args).and_then(|a| {
            let rgb = parse_rgb(&a.color).ok_or_else(|| format!("color must be RRGGBB, got '{}'", a.color))?;
            as_text(lcd.fill_rect(a.x, a.y, a.w, a.h, rgb, a.wait))
        }),
        "refresh" => parse::<RefreshArgs>(args).and_then(|a| as_text(lcd.refresh(a.wait))),
        _ => return Err((INVALID_PARAMS, format!("unknown tool: {name}"))),
    };
    Ok(match result {
        Ok(r) => r,
        Err(msg) => json!({ "content": [{ "type": "text", "text": msg }], "isError": true }),
    })
}

/// Tool arguments as `T`; the error is a message for the model.
fn parse<T: DeserializeOwned>(args: Value) -> Result<T, String> {
    serde_json::from_value(args).map_err(|e| format!("invalid arguments: {e}"))
}

/// Tool result with `r` as JSON text, or the error message.
fn as_text<T: Serialize>(r: Result<T, Error>) -> Result<Value, String> {
    let v = r.map_err(|e| e.to_string())?;
    // serializing our own plain structs cannot fail
    let text = serde_json::to_string(&v).expect("JSON serialization");
    Ok(json!({ "content": [{ "type": "text", "text": text }] }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use lcdd::worker::{Power, Stats};
    use std::sync::Mutex;

    #[derive(Default)]
    struct Mock {
        calls: Mutex<Vec<String>>,
    }

    impl Mock {
        fn status_value() -> Status {
            Status {
                connected: true,
                sub_revision: Some("USBMONITOR_3_5".into()),
                width: 320,
                height: 480,
                orientation: "portrait".into(),
                power: Power::On,
                brightness: 50,
                stats: Stats::default(),
                worker: Default::default(),
            }
        }
        fn log(&self, s: String) {
            self.calls.lock().unwrap().push(s);
        }
    }

    impl Lcd for Mock {
        fn status(&self) -> Result<Status, Error> {
            Ok(Mock::status_value())
        }
        fn set_power(&self, on: bool) -> Result<Status, Error> {
            self.log(format!("power {on}"));
            Ok(Mock::status_value())
        }
        fn set_brightness(&self, level: u8) -> Result<Status, Error> {
            if level > 100 {
                return Err(Error::BadRequest("brightness must be 0..100".into()));
            }
            self.log(format!("brightness {level}"));
            Ok(Mock::status_value())
        }
        fn draw_image(&self, x: u16, y: u16, w: u16, h: u16, data: &[u8], wait: bool) -> Result<DrawResult, Error> {
            self.log(format!("image {x} {y} {w} {h} {} {wait}", data.len()));
            Ok(DrawResult { flushed: wait, flush: None })
        }
        fn fill_rect(
            &self,
            x: u16,
            y: u16,
            w: u16,
            h: u16,
            rgb: (u8, u8, u8),
            wait: bool,
        ) -> Result<DrawResult, Error> {
            self.log(format!("fill {x} {y} {w} {h} {rgb:?} {wait}"));
            Ok(DrawResult { flushed: wait, flush: None })
        }
        fn refresh(&self, wait: bool) -> Result<DrawResult, Error> {
            self.log(format!("refresh {wait}"));
            Ok(DrawResult { flushed: wait, flush: None })
        }
        fn screenshot_png(&self) -> Result<Vec<u8>, Error> {
            Ok(vec![1, 2, 3])
        }
    }

    fn call(m: &Mock, msg: Value) -> Option<Value> {
        handle(m, msg)
    }

    fn tool(m: &Mock, name: &str, args: Value) -> Value {
        call(m, json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":name,"arguments":args}})).unwrap()
            ["result"]
            .clone()
    }

    #[test]
    fn initialize_negotiates_version() {
        let m = Mock::default();
        for (asked, got) in [("2025-06-18", "2025-06-18"), ("2025-03-26", "2025-03-26"), ("2099-01-01", "2025-11-25")] {
            let params =
                json!({"protocolVersion": asked, "capabilities": {}, "clientInfo": {"name": "t", "version": "1"}});
            let r = call(&m, json!({"jsonrpc": "2.0", "id": "a", "method": "initialize", "params": params})).unwrap();
            assert_eq!(r["id"], "a");
            assert_eq!(r["result"]["protocolVersion"], got);
            assert!(r["result"]["capabilities"]["tools"].is_object());
            assert_eq!(r["result"]["serverInfo"]["name"], "lcdd");
        }
    }

    #[test]
    fn notifications_and_responses_get_no_answer() {
        let m = Mock::default();
        assert!(call(&m, json!({"jsonrpc":"2.0","method":"notifications/initialized"})).is_none());
        assert!(call(&m, json!({"jsonrpc":"2.0","id":5,"result":{}})).is_none());
    }

    #[test]
    fn malformed_messages() {
        let m = Mock::default();
        let code = |r: Option<Value>| r.unwrap()["error"]["code"].as_i64();
        assert_eq!(code(handle_bytes(&m, b"{nope")), Some(PARSE_ERROR));
        assert_eq!(code(call(&m, json!([{"jsonrpc":"2.0","id":1,"method":"ping"}]))), Some(INVALID_REQUEST));
        assert_eq!(code(call(&m, json!({"jsonrpc":"1.0","id":1,"method":"ping"}))), Some(INVALID_REQUEST));
        assert_eq!(code(call(&m, json!({"jsonrpc":"2.0","id":null,"method":"ping"}))), Some(INVALID_REQUEST));
        assert_eq!(code(call(&m, json!({"jsonrpc":"2.0","id":1,"method":"resources/list"}))), Some(METHOD_NOT_FOUND));
    }

    #[test]
    fn tool_list_is_well_formed() {
        let m = Mock::default();
        let r = call(&m, json!({"jsonrpc":"2.0","id":1,"method":"tools/list"})).unwrap();
        let tools = r["result"]["tools"].as_array().unwrap();
        assert_eq!(tools.len(), 7);
        for t in tools {
            let name = t["name"].as_str().unwrap();
            assert!(name.len() <= 128 && name.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_'));
            assert_eq!(t["inputSchema"]["type"], "object");
            assert!(t["description"].as_str().is_some_and(|d| !d.is_empty()));
        }
    }

    #[test]
    fn tool_calls_reach_the_display() {
        let m = Mock::default();
        assert!(tool(&m, "set_power", json!({"on": false}))["isError"].is_null());
        tool(&m, "set_brightness", json!({"level": 30}));
        tool(&m, "draw_image", json!({"x":1,"y":2,"w":3,"h":4,"data":"Zm9v"}));
        tool(&m, "fill_rect", json!({"x":0,"y":0,"w":10,"h":10,"color":"FF8000","wait":false}));
        tool(&m, "refresh", json!({}));
        assert_eq!(
            *m.calls.lock().unwrap(),
            vec![
                "power false",
                "brightness 30",
                "image 1 2 3 4 3 true",
                "fill 0 0 10 10 (255, 128, 0) false",
                "refresh true"
            ]
        );
        let s = tool(&m, "get_status", json!({}));
        let status: Value = serde_json::from_str(s["content"][0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(status["power"], "on");
        let shot = tool(&m, "get_screenshot", Value::Null);
        assert_eq!(shot["content"][0]["type"], "image");
        assert_eq!(shot["content"][0]["data"], "AQID");
    }

    #[test]
    fn bad_arguments_are_tool_errors() {
        let m = Mock::default();
        for (name, args) in [
            ("set_power", json!({})),
            ("set_power", json!({"on": true, "x": 1})),
            ("set_brightness", json!({"level": 101})),
            ("set_brightness", json!({"level": -1})),
            ("draw_image", json!({"x":0,"y":0,"w":1,"h":1,"data":"!!"})),
            ("fill_rect", json!({"x":0,"y":0,"w":1,"h":1,"color":"red"})),
            ("get_status", json!({"verbose": true})),
        ] {
            let r = tool(&m, name, args.clone());
            assert_eq!(r["isError"], true, "{name} {args}");
        }
        assert!(m.calls.lock().unwrap().is_empty());
        let r = call(&m, json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"nope"}})).unwrap();
        assert_eq!(r["error"]["code"], INVALID_PARAMS);
    }
}
