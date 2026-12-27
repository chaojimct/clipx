//! 对外 MCP（Model Context Protocol）服务。
//!
//! 两种接入：
//! - Streamable HTTP：GUI 进程内监听 `127.0.0.1:<port>`（默认 52888），端点 `POST /mcp`，
//!   Bearer 令牌认证，只读暴露本机剪贴板历史；
//! - stdio：`clipx.exe --mcp-stdio`，直接打开同一 `clipx.db`，按行读写 JSON-RPC，
//!   给 Claude Desktop 等只支持 stdio 的客户端使用；不启动 GUI、不抢单实例锁。
//!
//! 工具全部只读（不写剪贴板、不改数据库）：`list_recent_clipboard`、`search_clipboard`、
//! `get_clipboard_item`、`get_clipboard_stats`、`list_clipboard_sources`。
//!
//! 同时提供各 Agent 客户端的一键配置写入/合并（保留已有其他 MCP 服务；配置目录不存在或
//! 现有 JSON 无法安全合并时只生成配置片段，由调用方复制到剪贴板，不覆盖原文件）。

use anyhow::Result;
use clipx_core::{now_ms, EntryKind, EntryMeta};
use clipx_store::Store;
use serde_json::{json, Map, Value};
use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::thread::JoinHandle;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

pub const DEFAULT_PORT: u16 = 52888;
pub const MIN_PORT: u16 = 1024;
pub const MAX_PORT: u16 = 65535;
pub const DEFAULT_PROTOCOL: &str = "2025-06-18";
pub const PROTOCOL_VERSIONS: &[&str] = &["2025-06-18", "2025-03-26", "2024-11-05"];
pub const TOOL_NAMES: &[&str] = &[
    "list_recent_clipboard",
    "search_clipboard",
    "get_clipboard_item",
    "get_clipboard_stats",
    "list_clipboard_sources",
];

const MAX_BODY: usize = 2 * 1024 * 1024;
const DEFAULT_MAX_CHARS: i64 = 8000;
const HARD_MAX_CHARS: i64 = 50_000;

/// 生成 32 位十六进制随机访问令牌（OS 随机种子 RandomState + 时间/进程/原子序号做 SHA-256）。
pub fn generate_token() -> String {
    use sha2::{Digest, Sha256};
    use std::hash::{BuildHasher, Hasher};
    static SEQ: AtomicU64 = AtomicU64::new(1);
    let mut h = std::collections::hash_map::RandomState::new().build_hasher();
    h.write_u64(SEQ.fetch_add(1, Ordering::Relaxed));
    let rnd = h.finish();
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let mut sha = Sha256::new();
    sha.update(rnd.to_le_bytes());
    sha.update(nanos.to_le_bytes());
    sha.update(std::process::id().to_le_bytes());
    sha.update((&nanos as *const u128 as usize as u64).to_le_bytes());
    let digest = sha.finalize();
    digest.iter().take(16).map(|b| format!("{b:02x}")).collect()
}

/// `http://127.0.0.1:<port>/mcp`。
pub fn http_url(port: u16) -> String {
    format!("http://127.0.0.1:{port}/mcp")
}

// ===== 运行态与指标 =====

#[derive(Default)]
struct Metrics {
    requests: AtomicU64,
    tool_calls: AtomicU64,
    sessions: AtomicU64,
    last_request_ms: AtomicI64,
}

fn metrics() -> &'static Metrics {
    static M: OnceLock<Metrics> = OnceLock::new();
    M.get_or_init(Metrics::default)
}

struct Runtime {
    /// 当前生效的配置（enabled 时 Some((port, token))）。
    config: Option<(u16, String)>,
    running: bool,
    port: u16,
    error: Option<String>,
    started_ms: i64,
    stop: Option<Arc<AtomicBool>>,
    join: Option<JoinHandle<()>>,
}

impl Default for Runtime {
    fn default() -> Self {
        Self {
            config: None,
            running: false,
            port: DEFAULT_PORT,
            error: None,
            started_ms: 0,
            stop: None,
            join: None,
        }
    }
}

fn runtime() -> MutexGuard<'static, Runtime> {
    static RT: OnceLock<Mutex<Runtime>> = OnceLock::new();
    RT.get_or_init(|| Mutex::new(Runtime::default()))
        .lock()
        .unwrap_or_else(|e| e.into_inner())
}

/// 供设置页展示的运行态快照。
#[derive(Clone, Debug, Default)]
pub struct Status {
    pub running: bool,
    pub port: u16,
    pub error: Option<String>,
    pub started_ms: i64,
    pub requests: u64,
    pub tool_calls: u64,
    pub sessions: u64,
    pub last_request_ms: i64,
}

pub fn status() -> Status {
    let rt = runtime();
    let m = metrics();
    Status {
        running: rt.running,
        port: rt.port,
        error: rt.error.clone(),
        started_ms: rt.started_ms,
        requests: m.requests.load(Ordering::Relaxed),
        tool_calls: m.tool_calls.load(Ordering::Relaxed),
        sessions: m.sessions.load(Ordering::Relaxed),
        last_request_ms: m.last_request_ms.load(Ordering::Relaxed),
    }
}

fn stop_locked(rt: &mut Runtime) {
    if let Some(stop) = rt.stop.take() {
        stop.store(true, Ordering::SeqCst);
    }
    if let Some(join) = rt.join.take() {
        let _ = join.join();
    }
    rt.running = false;
}

/// 按当前设置启停 HTTP 服务。相同配置且已在运行时为空操作；返回 Some(err) = 启动失败原因。
pub fn apply_settings(store: Store, enabled: bool, port: u16, token: &str) -> Option<String> {
    apply_inner(store, enabled, port, token, false)
}

/// 强制重启 HTTP 服务（设置页「重启服务」/ 端口保存后立即生效）。
pub fn restart_settings(store: Store, enabled: bool, port: u16, token: &str) -> Option<String> {
    apply_inner(store, enabled, port, token, true)
}

fn apply_inner(
    store: Store,
    enabled: bool,
    port: u16,
    token: &str,
    force: bool,
) -> Option<String> {
    let mut rt = runtime();
    if !enabled {
        stop_locked(&mut rt);
        rt.config = None;
        rt.error = None;
        rt.started_ms = 0;
        rt.port = port;
        return None;
    }
    let desired = (port, token.trim().to_string());
    if !force && rt.running && rt.config.as_ref() == Some(&desired) {
        return None;
    }
    stop_locked(&mut rt);
    rt.config = Some(desired.clone());
    rt.running = false;
    rt.error = None;
    rt.port = desired.0;
    rt.started_ms = 0;

    let addr = format!("127.0.0.1:{}", desired.0);
    let listener = match TcpListener::bind(&addr) {
        Ok(l) => l,
        Err(e) => {
            let msg = format!("端口 {} 无法监听：{e}", desired.0);
            rt.error = Some(msg.clone());
            return Some(msg);
        }
    };
    let _ = listener.set_nonblocking(true);
    let actual_port = listener
        .local_addr()
        .map(|a| a.port())
        .unwrap_or(desired.0);
    let stop = Arc::new(AtomicBool::new(false));
    let stop_thread = stop.clone();
    let token_thread = desired.1.clone();
    let spawned = std::thread::Builder::new()
        .name("clipx-mcp-http".into())
        .spawn(move || serve_loop(listener, store, token_thread, stop_thread));
    match spawned {
        Ok(join) => {
            rt.stop = Some(stop);
            rt.join = Some(join);
            rt.running = true;
            rt.port = actual_port;
            rt.started_ms = now_ms();
            rt.error = None;
            None
        }
        Err(e) => {
            let msg = format!("MCP 服务线程启动失败：{e}");
            rt.error = Some(msg.clone());
            Some(msg)
        }
    }
}

fn serve_loop(listener: TcpListener, store: Store, token: String, stop: Arc<AtomicBool>) {
    while !stop.load(Ordering::Relaxed) {
        match listener.accept() {
            Ok((stream, _peer)) => {
                if stop.load(Ordering::Relaxed) {
                    break;
                }
                let store = store.clone();
                let token = token.clone();
                let _ = std::thread::Builder::new()
                    .name("clipx-mcp-conn".into())
                    .spawn(move || handle_connection(stream, store, &token));
            }
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                std::thread::sleep(Duration::from_millis(15));
            }
            Err(_) => std::thread::sleep(Duration::from_millis(40)),
        }
    }
}

// ===== HTTP =====

struct HttpRequest {
    method: String,
    path: String,
    headers: HashMap<String, String>,
    body: Vec<u8>,
}

fn find_subsequence(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack.windows(needle.len()).position(|w| w == needle)
}

fn read_http_request(stream: &mut TcpStream) -> Result<HttpRequest, (u16, String)> {
    let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
    let mut buf = Vec::with_capacity(4096);
    let mut tmp = [0u8; 4096];
    let header_end = loop {
        let n = stream
            .read(&mut tmp)
            .map_err(|e| (400, format!("读取请求失败：{e}")))?;
        if n == 0 {
            return Err((400, "连接在请求头完成前关闭".into()));
        }
        buf.extend_from_slice(&tmp[..n]);
        if buf.len() > 64 * 1024 {
            return Err((431, "请求头过大".into()));
        }
        if let Some(pos) = find_subsequence(&buf, b"\r\n\r\n") {
            break pos;
        }
    };
    let head = String::from_utf8_lossy(&buf[..header_end]).to_string();
    let mut lines = head.split("\r\n");
    let req_line = lines.next().unwrap_or("");
    let mut parts = req_line.split_whitespace();
    let method = parts.next().unwrap_or("").to_ascii_uppercase();
    let target = parts.next().unwrap_or("/");
    let path = target.split('?').next().unwrap_or("/").to_string();
    let mut headers = HashMap::new();
    for line in lines {
        if let Some((k, v)) = line.split_once(':') {
            headers.insert(k.trim().to_ascii_lowercase(), v.trim().to_string());
        }
    }
    if headers
        .get("transfer-encoding")
        .map(|v| v.to_ascii_lowercase().contains("chunked"))
        .unwrap_or(false)
    {
        return Err((400, "不支持 chunked 请求体，请使用 Content-Length".into()));
    }
    let cl = match headers.get("content-length") {
        Some(v) => v
            .trim()
            .parse::<usize>()
            .map_err(|_| (400, "无效的 Content-Length".into()))?,
        None => 0,
    };
    if cl > MAX_BODY {
        return Err((413, "请求体超过 2 MiB 上限".into()));
    }
    let body_start = header_end + 4;
    let mut body = buf[body_start..].to_vec();
    while body.len() < cl {
        let n = stream
            .read(&mut tmp)
            .map_err(|e| (400, format!("读取请求体失败：{e}")))?;
        if n == 0 {
            return Err((400, "请求体不完整".into()));
        }
        body.extend_from_slice(&tmp[..n]);
        if body.len() > MAX_BODY {
            return Err((413, "请求体超过 2 MiB 上限".into()));
        }
    }
    body.truncate(cl);
    Ok(HttpRequest {
        method,
        path,
        headers,
        body,
    })
}

fn reason_phrase(status: u16) -> &'static str {
    match status {
        200 => "OK",
        202 => "Accepted",
        204 => "No Content",
        400 => "Bad Request",
        401 => "Unauthorized",
        404 => "Not Found",
        405 => "Method Not Allowed",
        411 => "Length Required",
        413 => "Payload Too Large",
        431 => "Request Header Fields Too Large",
        _ => "Error",
    }
}

fn write_http(
    stream: &mut TcpStream,
    status: u16,
    headers: &[(&str, String)],
    body: &[u8],
) {
    let mut out = Vec::with_capacity(body.len() + 256);
    let _ = write!(
        out,
        "HTTP/1.1 {status} {}\r\n",
        reason_phrase(status)
    );
    for (k, v) in headers {
        let _ = write!(out, "{k}: {v}\r\n");
    }
    let _ = write!(
        out,
        "Content-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    out.extend_from_slice(body);
    let _ = stream.write_all(&out);
    let _ = stream.flush();
}

fn local_origin(origin: &str) -> bool {
    let rest = origin
        .strip_prefix("http://")
        .or_else(|| origin.strip_prefix("https://"));
    let Some(rest) = rest else { return false };
    let host_port = rest.split('/').next().unwrap_or("");
    let host = host_port.split(':').next().unwrap_or("");
    host == "localhost" || host == "127.0.0.1" || host == "[::1]"
}

fn cors_headers(req: &HttpRequest) -> Vec<(&'static str, String)> {
    match req.headers.get("origin") {
        Some(origin) if local_origin(origin) => vec![
            ("Access-Control-Allow-Origin", origin.clone()),
            (
                "Access-Control-Allow-Headers",
                "Authorization, Content-Type, Mcp-Session-Id, MCP-Protocol-Version".to_string(),
            ),
            (
                "Access-Control-Allow-Methods",
                "POST, GET, DELETE, OPTIONS".to_string(),
            ),
            ("Vary", "Origin".to_string()),
        ],
        _ => Vec::new(),
    }
}

fn authorized(req: &HttpRequest, token: &str) -> bool {
    if token.is_empty() {
        return true;
    }
    let Some(h) = req.headers.get("authorization") else {
        return false;
    };
    let h = h.trim();
    let Some(rest) = h.strip_prefix("Bearer ").or_else(|| h.strip_prefix("bearer ")) else {
        return false;
    };
    rest.trim() == token
}

fn json_headers(req: &HttpRequest, extra: Vec<(&'static str, String)>) -> Vec<(&'static str, String)> {
    let mut out = vec![
        ("Content-Type", "application/json; charset=utf-8".to_string()),
        ("Cache-Control", "no-store".to_string()),
    ];
    out.extend(cors_headers(req));
    out.extend(extra);
    out
}

fn handle_connection(mut stream: TcpStream, store: Store, token: &str) {
    let _ = stream.set_write_timeout(Some(Duration::from_secs(5)));
    let req = match read_http_request(&mut stream) {
        Ok(r) => r,
        Err((status, msg)) => {
            let body = json!({"error": msg}).to_string();
            write_http(
                &mut stream,
                status,
                &[("Content-Type", "application/json; charset=utf-8".to_string())],
                body.as_bytes(),
            );
            return;
        }
    };
    match (req.method.as_str(), req.path.as_str()) {
        ("OPTIONS", "/mcp") | ("OPTIONS", "/") => {
            let mut h = cors_headers(&req);
            h.push(("Allow", "POST, GET, DELETE, OPTIONS".to_string()));
            write_http(&mut stream, 204, &h, b"");
        }
        ("GET", "/") | ("GET", "/health") => {
            let body = json!({
                "name": "clipx-mcp",
                "version": env!("CARGO_PKG_VERSION"),
                "ok": true,
                "endpoint": "/mcp",
                "auth": if token.is_empty() { "none" } else { "bearer" },
                "tools": TOOL_NAMES,
            })
            .to_string();
            write_http(
                &mut stream,
                200,
                &json_headers(&req, vec![]),
                body.as_bytes(),
            );
        }
        ("GET", "/mcp") => {
            let body = json!({
                "error": "GET SSE stream is not supported; use POST /mcp (Streamable HTTP)."
            })
            .to_string();
            write_http(
                &mut stream,
                405,
                &json_headers(
                    &req,
                    vec![("Allow", "POST, DELETE, OPTIONS".to_string())],
                ),
                body.as_bytes(),
            );
        }
        ("POST", "/mcp") => handle_post(&mut stream, &req, &store, token),
        ("DELETE", "/mcp") => {
            if !authorized(&req, token) {
                let body = json!({"error": "unauthorized"}).to_string();
                write_http(
                    &mut stream,
                    401,
                    &json_headers(
                        &req,
                        vec![("WWW-Authenticate", "Bearer realm=\"clipx-mcp\"".to_string())],
                    ),
                    body.as_bytes(),
                );
                return;
            }
            write_http(&mut stream, 204, &cors_headers(&req), b"");
        }
        _ => {
            let body = json!({"error": "not found"}).to_string();
            write_http(
                &mut stream,
                404,
                &json_headers(&req, vec![]),
                body.as_bytes(),
            );
        }
    }
}

fn payload_is_initialize(payload: &Value) -> bool {
    match payload {
        Value::Array(items) => items.iter().any(payload_is_initialize),
        Value::Object(o) => o.get("method").and_then(Value::as_str) == Some("initialize"),
        _ => false,
    }
}

fn next_session_id() -> String {
    static SEQ: AtomicU64 = AtomicU64::new(1);
    let n = SEQ.fetch_add(1, Ordering::Relaxed);
    format!("clipx-{}-{n}", std::process::id())
}

fn handle_post(
    stream: &mut TcpStream,
    req: &HttpRequest,
    store: &Store,
    token: &str,
) {
    if !authorized(req, token) {
        let body = json!({
            "error": "unauthorized",
            "message": "Missing or invalid Bearer token. Copy the full config from Clipx Settings → MCP."
        })
        .to_string();
        write_http(
            stream,
            401,
            &json_headers(
                req,
                vec![("WWW-Authenticate", "Bearer realm=\"clipx-mcp\"".to_string())],
            ),
            body.as_bytes(),
        );
        return;
    }
    if !req.headers.contains_key("content-length") {
        let body = json!({"error": "Content-Length required"}).to_string();
        write_http(
            stream,
            411,
            &json_headers(req, vec![]),
            body.as_bytes(),
        );
        return;
    }
    let parsed: Result<Value, _> = serde_json::from_slice(&req.body);
    let payload = match parsed {
        Ok(v) => v,
        Err(e) => {
            let resp = error_response(Value::Null, -32700, format!("Parse error: {e}"));
            let body = resp.to_string();
            write_http(
                stream,
                400,
                &json_headers(req, vec![]),
                body.as_bytes(),
            );
            return;
        }
    };
    let m = metrics();
    m.requests.fetch_add(1, Ordering::Relaxed);
    m.last_request_ms.store(now_ms(), Ordering::Relaxed);
    let is_init = payload_is_initialize(&payload);
    let response = dispatch_payload(store, payload);
    let mut extra = Vec::new();
    if is_init {
        extra.push(("Mcp-Session-Id", next_session_id()));
    }
    match response {
        None => {
            write_http(stream, 202, &json_headers(req, extra), b"");
        }
        Some(resp) => {
            let body = resp.to_string();
            write_http(
                stream,
                200,
                &json_headers(req, extra),
                body.as_bytes(),
            );
        }
    }
}

// ===== JSON-RPC / MCP 协议 =====

fn ok_response(id: Value, result: Value) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "result": result})
}

fn error_response(id: Value, code: i64, message: impl Into<String>) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "error": {"code": code, "message": message.into()}
    })
}

fn negotiate_version(params: &Value) -> &'static str {
    let asked = params.get("protocolVersion").and_then(Value::as_str);
    if let Some(v) = asked {
        if let Some(found) = PROTOCOL_VERSIONS.iter().find(|p| **p == v) {
            return found;
        }
    }
    DEFAULT_PROTOCOL
}

/// 处理一个 JSON-RPC payload（单条或 batch）；全部为通知/空 batch 无响应时返回 None。
fn dispatch_payload(store: &Store, payload: Value) -> Option<Value> {
    let m = metrics();
    match payload {
        Value::Array(items) => {
            if items.is_empty() {
                return Some(error_response(
                    Value::Null,
                    -32600,
                    "Invalid Request: empty batch",
                ));
            }
            let mut out = Vec::new();
            for it in items {
                if let Some(r) = dispatch_message(store, it, m) {
                    out.push(r);
                }
            }
            if out.is_empty() {
                None
            } else {
                Some(Value::Array(out))
            }
        }
        other => dispatch_message(store, other, m),
    }
}

fn dispatch_message(store: &Store, value: Value, m: &Metrics) -> Option<Value> {
    let Value::Object(obj) = value else {
        return Some(error_response(
            Value::Null,
            -32600,
            "Invalid Request: expected a JSON object",
        ));
    };
    let id = obj.get("id").cloned();
    let Some(method) = obj.get("method").and_then(Value::as_str) else {
        return match id {
            Some(id) => Some(error_response(id, -32600, "Invalid Request: missing method")),
            None => None,
        };
    };
    // 通知没有 id：initialized / cancelled 等静默接受；不产生响应。
    let Some(id) = id else {
        return None;
    };
    let params = obj.get("params").cloned().unwrap_or(Value::Null);
    match method {
        "initialize" => {
            m.sessions.fetch_add(1, Ordering::Relaxed);
            let version = negotiate_version(&params);
            Some(ok_response(
                id,
                json!({
                    "protocolVersion": version,
                    "capabilities": {"tools": {"listChanged": false}},
                    "serverInfo": {
                        "name": "clipx",
                        "title": "Clipx Clipboard",
                        "version": env!("CARGO_PKG_VERSION")
                    },
                    "instructions": "Read-only access to the local Clipx clipboard history: recent entries, full-text/OCR search, item details (text, files, image metadata + OCR text), stats and source apps. Nothing here modifies the clipboard or database."
                }),
            ))
        }
        "ping" => Some(ok_response(id, json!({}))),
        "tools/list" => Some(ok_response(id, json!({"tools": tool_schemas()}))),
        "tools/call" => {
            let name = params.get("name").and_then(Value::as_str).unwrap_or("");
            if name.is_empty() {
                return Some(error_response(
                    id,
                    -32602,
                    "Invalid params: missing tool name",
                ));
            }
            if !TOOL_NAMES.contains(&name) {
                return Some(error_response(
                    id,
                    -32602,
                    format!("Unknown tool: {name}"),
                ));
            }
            m.tool_calls.fetch_add(1, Ordering::Relaxed);
            let args = params
                .get("arguments")
                .cloned()
                .unwrap_or_else(|| json!({}));
            match call_tool(store, name, &args) {
                Ok(v) => {
                    let text = serde_json::to_string_pretty(&v).unwrap_or_else(|_| "{}".into());
                    Some(ok_response(
                        id,
                        json!({
                            "content": [{"type": "text", "text": text}],
                            "structuredContent": v,
                            "isError": false
                        }),
                    ))
                }
                Err(ToolError::Invalid(msg)) => Some(error_response(
                    id,
                    -32602,
                    format!("Invalid params: {msg}"),
                )),
                Err(ToolError::Runtime(msg)) => Some(ok_response(
                    id,
                    json!({
                        "content": [{"type": "text", "text": msg}],
                        "isError": true
                    }),
                )),
            }
        }
        "resources/list" => Some(ok_response(id, json!({"resources": []}))),
        "resources/templates/list" => Some(ok_response(id, json!({"resourceTemplates": []}))),
        "prompts/list" => Some(ok_response(id, json!({"prompts": []}))),
        "logging/setLevel" => Some(ok_response(id, json!({}))),
        _ => Some(error_response(
            id,
            -32601,
            format!("Method not found: {method}"),
        )),
    }
}

/// `clipx.exe --mcp-stdio`：stdin/stdout 逐行 JSON-RPC；stdout 只写协议 JSON。
pub fn run_stdio(store: Store) -> Result<()> {
    let stdin = std::io::stdin();
    let stdout = std::io::stdout();
    let mut reader = BufReader::new(stdin.lock());
    let mut out = stdout.lock();
    let m = metrics();
    let mut line = String::new();
    loop {
        line.clear();
        let n = reader.read_line(&mut line)?;
        if n == 0 {
            break;
        }
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        m.requests.fetch_add(1, Ordering::Relaxed);
        m.last_request_ms.store(now_ms(), Ordering::Relaxed);
        let response = match serde_json::from_str::<Value>(trimmed) {
            Ok(v) => dispatch_payload(&store, v),
            Err(e) => Some(error_response(
                Value::Null,
                -32700,
                format!("Parse error: {e}"),
            )),
        };
        if let Some(resp) = response {
            serde_json::to_writer(&mut out, &resp)?;
            out.write_all(b"\n")?;
            out.flush()?;
        }
    }
    Ok(())
}

// ===== 只读工具 =====

#[derive(Debug)]
enum ToolError {
    Invalid(String),
    Runtime(String),
}

fn kind_schema() -> Value {
    json!({
        "type": "string",
        "enum": ["text", "image", "files", "rich_text"],
        "description": "Filter by entry kind. 'text' follows Clipx list semantics and includes rich_text; use 'rich_text' for rich-text entries only."
    })
}

fn annotations(title: &str) -> Value {
    json!({
        "title": title,
        "readOnlyHint": true,
        "destructiveHint": false,
        "idempotentHint": true,
        "openWorldHint": false
    })
}

fn tool_schemas() -> Vec<Value> {
    vec![
        json!({
            "name": "list_recent_clipboard",
            "title": "List recent clipboard items",
            "description": "List recent entries from the local Clipx clipboard history, newest first. Returns metadata only (id, kind, preview, pinned, source app, timestamps). Use get_clipboard_item to read full content.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "limit": {"type": "integer", "minimum": 1, "maximum": 100, "default": 20, "description": "Maximum number of items to return."},
                    "kind": kind_schema(),
                    "pinned_only": {"type": "boolean", "default": false, "description": "Only return pinned entries (filtered within each page)."},
                    "cursor": {"type": "string", "description": "Opaque next_cursor from a previous list_recent_clipboard response."}
                },
                "additionalProperties": false
            },
            "annotations": annotations("List recent clipboard items")
        }),
        json!({
            "name": "search_clipboard",
            "title": "Search clipboard history",
            "description": "Search local clipboard history across text, rich text, file names, full text and OCR-extracted image text (deep search). Returns metadata hits ranked by Clipx.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "query": {"type": "string", "minLength": 1, "description": "Search query (CJK substring, English words, pinyin prefixes may match)."},
                    "kind": kind_schema(),
                    "limit": {"type": "integer", "minimum": 1, "maximum": 50, "default": 10, "description": "Maximum hits to return."},
                    "pinned_only": {"type": "boolean", "default": false, "description": "Only return pinned hits."},
                    "source_app": {"type": "string", "description": "Optional source process basename filter (for example 'chrome' or 'code')."}
                },
                "required": ["query"],
                "additionalProperties": false
            },
            "annotations": annotations("Search clipboard history")
        }),
        json!({
            "name": "get_clipboard_item",
            "title": "Read a clipboard item",
            "description": "Read one clipboard history item by id: full text or rich-text (plain text + HTML), file path list, image dimensions/mime/byte size plus OCR text when available. Text fields are truncated to max_chars (default 8000, max 50000). Image bytes are not returned; OCR text is included.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "id": {"type": "integer", "description": "Clipboard entry id from list_recent_clipboard or search_clipboard."},
                    "max_chars": {"type": "integer", "minimum": 1, "maximum": HARD_MAX_CHARS, "default": DEFAULT_MAX_CHARS, "description": "Per-field character budget before truncation."}
                },
                "required": ["id"],
                "additionalProperties": false
            },
            "annotations": annotations("Read a clipboard item")
        }),
        json!({
            "name": "get_clipboard_stats",
            "title": "Clipboard history stats",
            "description": "Return total and pinned entry counts, counts by entry kind (text, image, files, rich_text), and number of distinct source apps in the local Clipx history.",
            "inputSchema": {"type": "object", "properties": {}, "additionalProperties": false},
            "annotations": annotations("Clipboard history stats")
        }),
        json!({
            "name": "list_clipboard_sources",
            "title": "List clipboard source apps",
            "description": "List distinct source application names recorded in the local Clipx clipboard history.",
            "inputSchema": {"type": "object", "properties": {}, "additionalProperties": false},
            "annotations": annotations("List clipboard source apps")
        }),
    ]
}

fn parse_kind_arg(args: &Value, key: &str) -> Result<Option<EntryKind>, ToolError> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => match s.as_str() {
            "text" => Ok(Some(EntryKind::Text)),
            "image" => Ok(Some(EntryKind::Image)),
            "files" => Ok(Some(EntryKind::Files)),
            "rich_text" => Ok(Some(EntryKind::RichText)),
            _ => Err(ToolError::Invalid(
                "kind must be one of: text, image, files, rich_text".into(),
            )),
        },
        _ => Err(ToolError::Invalid(
            "kind must be one of: text, image, files, rich_text".into(),
        )),
    }
}

fn get_limit(
    args: &Value,
    key: &str,
    default: i64,
    min: i64,
    max: i64,
) -> Result<i64, ToolError> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(default),
        Some(v) => {
            let n = if let Some(i) = v.as_i64() {
                i
            } else if let Some(f) = v.as_f64() {
                if !f.is_finite() {
                    return Err(ToolError::Invalid(format!("{key} must be an integer")));
                }
                f.trunc() as i64
            } else {
                return Err(ToolError::Invalid(format!("{key} must be an integer")));
            };
            if !(min..=max).contains(&n) {
                return Err(ToolError::Invalid(format!(
                    "{key} must be between {min} and {max}"
                )));
            }
            Ok(n)
        }
    }
}

fn get_bool(args: &Value, key: &str, default: bool) -> Result<bool, ToolError> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(default),
        Some(Value::Bool(b)) => Ok(*b),
        _ => Err(ToolError::Invalid(format!("{key} must be a boolean"))),
    }
}

fn kind_name(k: EntryKind) -> &'static str {
    match k {
        EntryKind::Text => "text",
        EntryKind::Image => "image",
        EntryKind::Files => "files",
        EntryKind::RichText => "rich_text",
    }
}

/// 毫秒时间戳 → UTC ISO-8601（`YYYY-MM-DDTHH:MM:SSZ`），不引入额外依赖。
fn iso_utc(ms: i64) -> String {
    let secs = ms.div_euclid(1000);
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400);
    let (y, m, d) = civil_from_days(days);
    format!(
        "{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}Z",
        rem / 3600,
        (rem % 3600) / 60,
        rem % 60
    )
}

/// Howard Hinnant civil_from_days：Unix 天数 → (年, 月, 日)。
fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = (if mp < 10 { mp + 3 } else { mp - 9 }) as u32;
    let y = if m <= 2 { y + 1 } else { y };
    (y, m, d)
}

fn truncate_chars(text: &str, max_chars: usize) -> (String, bool, usize) {
    let total = text.chars().count();
    if total <= max_chars {
        (text.to_string(), false, total)
    } else {
        (text.chars().take(max_chars).collect(), true, total)
    }
}

fn meta_json(m: &EntryMeta) -> Value {
    json!({
        "id": m.id,
        "kind": kind_name(m.kind),
        "preview": m.preview,
        "pinned": m.pinned,
        "source_app": m.source_app,
        "created_ms": m.created_ms,
        "created_at": iso_utc(m.created_ms),
        "use_count": m.use_count,
        "last_used_ms": m.last_used_ms,
        "last_used_at": if m.last_used_ms > 0 { Some(iso_utc(m.last_used_ms)) } else { None },
    })
}

fn call_tool(store: &Store, name: &str, raw_args: &Value) -> Result<Value, ToolError> {
    let empty = json!({});
    let args: &Value = match raw_args {
        Value::Object(_) => raw_args,
        Value::Null => &empty,
        _ => return Err(ToolError::Invalid("arguments must be an object".into())),
    };
    match name {
        "list_recent_clipboard" => tool_list_recent(store, args),
        "search_clipboard" => tool_search(store, args),
        "get_clipboard_item" => tool_get_item(store, args),
        "get_clipboard_stats" => tool_stats(store),
        "list_clipboard_sources" => tool_sources(store),
        _ => Err(ToolError::Invalid(format!("unknown tool: {name}"))),
    }
}

fn tool_list_recent(store: &Store, args: &Value) -> Result<Value, ToolError> {
    let limit = get_limit(args, "limit", 20, 1, 100)?;
    let kind = parse_kind_arg(args, "kind")?;
    let pinned_only = get_bool(args, "pinned_only", false)?;
    let cursor = match args.get("cursor") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) if !s.trim().is_empty() => Some(s.trim().to_string()),
        Some(Value::String(_)) => None,
        _ => return Err(ToolError::Invalid("cursor must be a string".into())),
    };
    let page = store.list_page(limit, kind, None, cursor.as_deref());
    let items: Vec<Value> = page
        .items
        .iter()
        .filter(|m| !pinned_only || m.pinned)
        .map(meta_json)
        .collect();
    Ok(json!({
        "count": items.len(),
        "items": items,
        "has_more": page.has_more,
        "next_cursor": page.next_cursor,
    }))
}

fn tool_search(store: &Store, args: &Value) -> Result<Value, ToolError> {
    let query = args
        .get("query")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|q| !q.is_empty())
        .ok_or_else(|| ToolError::Invalid("query must be a non-empty string".into()))?;
    let limit = get_limit(args, "limit", 10, 1, 50)?;
    let kind = parse_kind_arg(args, "kind")?;
    let pinned_only = get_bool(args, "pinned_only", false)?;
    let source = match args.get("source_app") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) if !s.trim().is_empty() => Some(s.trim()),
        Some(Value::String(_)) => None,
        _ => return Err(ToolError::Invalid("source_app must be a string".into())),
    };
    let scan_limit = if pinned_only {
        (limit * 4).clamp(1, 200)
    } else {
        limit
    };
    let mut hits = store.search_ex(query, kind, source, true, scan_limit);
    if pinned_only {
        hits.retain(|m| m.pinned);
    }
    hits.truncate(limit as usize);
    let items: Vec<Value> = hits.iter().map(meta_json).collect();
    Ok(json!({
        "query": query,
        "count": items.len(),
        "items": items,
        "deep": true,
    }))
}

fn tool_get_item(store: &Store, args: &Value) -> Result<Value, ToolError> {
    let id = args
        .get("id")
        .and_then(Value::as_i64)
        .ok_or_else(|| ToolError::Invalid("id must be an integer".into()))?;
    let max_chars = get_limit(args, "max_chars", DEFAULT_MAX_CHARS, 1, HARD_MAX_CHARS)? as usize;
    let meta = store
        .get_meta(id)
        .ok_or_else(|| ToolError::Runtime(format!("clipboard item not found: id={id}")))?;
    let mut obj = Map::new();
    obj.insert("item".into(), meta_json(&meta));
    match meta.kind {
        EntryKind::Text => {
            if let Some(text) = store.get_text(id) {
                let (t, truncated, total) = truncate_chars(&text, max_chars);
                obj.insert("text".into(), json!(t));
                obj.insert("truncated".into(), json!(truncated));
                obj.insert("total_chars".into(), json!(total));
            }
            obj.insert(
                "has_html".into(),
                json!(store.get_html(id).map(|h| !h.is_empty()).unwrap_or(false)),
            );
        }
        EntryKind::RichText => {
            if let Some(text) = store.get_text(id) {
                let (t, truncated, total) = truncate_chars(&text, max_chars);
                obj.insert("text".into(), json!(t));
                obj.insert("truncated".into(), json!(truncated));
                obj.insert("total_chars".into(), json!(total));
            }
            if let Some(html) = store.get_html(id) {
                let (h, truncated, total) = truncate_chars(&html, max_chars);
                obj.insert("html".into(), json!(h));
                obj.insert("html_truncated".into(), json!(truncated));
                obj.insert("html_total_chars".into(), json!(total));
            }
        }
        EntryKind::Files => {
            if let Some(files) = store.get_files(id) {
                let joined = files.join("\n");
                let (t, truncated, total) = truncate_chars(&joined, max_chars);
                obj.insert("files".into(), json!(files));
                obj.insert("text".into(), json!(t));
                obj.insert("truncated".into(), json!(truncated));
                obj.insert("total_chars".into(), json!(total));
            }
        }
        EntryKind::Image => {
            if let Some(img) = store.get_image(id) {
                obj.insert(
                    "image".into(),
                    json!({
                        "width": img.w,
                        "height": img.h,
                        "mime": img.mime,
                        "bytes": img.blob.len(),
                    }),
                );
            }
        }
    }
    if let Some(ocr) = store.get_ocr_text(id).filter(|s| !s.is_empty()) {
        let (t, truncated, total) = truncate_chars(&ocr, max_chars);
        obj.insert("ocr_text".into(), json!(t));
        obj.insert("ocr_truncated".into(), json!(truncated));
        obj.insert("ocr_total_chars".into(), json!(total));
    }
    Ok(Value::Object(obj))
}

fn tool_stats(store: &Store) -> Result<Value, ToolError> {
    let all = store.list_count(None, None);
    let text_with_rich = store.list_count(Some(EntryKind::Text), None).total;
    let rich = store.list_count(Some(EntryKind::RichText), None).total;
    let text = (text_with_rich - rich).max(0);
    let image = store.list_count(Some(EntryKind::Image), None).total;
    let files = store.list_count(Some(EntryKind::Files), None).total;
    let sources = store.list_sources();
    Ok(json!({
        "total": all.total,
        "pinned": all.pinned,
        "by_kind": {
            "text": text,
            "image": image,
            "files": files,
            "rich_text": rich,
        },
        "sources_count": sources.len(),
    }))
}

fn tool_sources(store: &Store) -> Result<Value, ToolError> {
    let sources = store.list_sources();
    Ok(json!({
        "count": sources.len(),
        "sources": sources,
    }))
}

// ===== Agent 客户端一键接入 =====

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ClientId {
    ClaudeDesktop,
    Cursor,
    VsCode,
    Windsurf,
    ClaudeCode,
    CopyHttp,
    CopyStdio,
}

impl ClientId {
    pub fn from_action_key(key: &str) -> Option<Self> {
        match key {
            "mcp-claude" => Some(Self::ClaudeDesktop),
            "mcp-cursor" => Some(Self::Cursor),
            "mcp-vscode" => Some(Self::VsCode),
            "mcp-windsurf" => Some(Self::Windsurf),
            "mcp-claude-code" => Some(Self::ClaudeCode),
            "mcp-copy-http" => Some(Self::CopyHttp),
            "mcp-copy-stdio" => Some(Self::CopyStdio),
            _ => None,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::ClaudeDesktop => "Claude Desktop",
            Self::Cursor => "Cursor",
            Self::VsCode => "VS Code",
            Self::Windsurf => "Windsurf",
            Self::ClaudeCode => "Claude Code",
            Self::CopyHttp => "HTTP 配置",
            Self::CopyStdio => "stdio 配置",
        }
    }
}

#[derive(Clone, Debug)]
pub struct ClientEnv {
    pub home: PathBuf,
    pub appdata: Option<PathBuf>,
}

impl ClientEnv {
    fn current() -> Option<Self> {
        let home = std::env::var_os("USERPROFILE")
            .or_else(|| std::env::var_os("HOME"))
            .map(PathBuf::from)?;
        let appdata = std::env::var_os("APPDATA")
            .map(PathBuf::from)
            .or_else(|| {
                if cfg!(windows) {
                    Some(home.join("AppData").join("Roaming"))
                } else {
                    None
                }
            });
        Some(Self { home, appdata })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CopyReason {
    /// 本身就是复制型动作（Claude Code 命令 / 通用 HTTP、stdio 配置）。
    CopyOnly,
    /// 客户端配置目录不存在（多半未安装）。
    ClientDirMissing(PathBuf),
    /// 现有配置无法安全合并（解析失败或结构不符），原文件未改动。
    ConfigInvalid(PathBuf),
    /// 找不到用户主目录。
    NoHome,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ApplyOutcome {
    Written { path: PathBuf, created: bool },
    Copied { text: String, reason: CopyReason },
}

fn pretty(v: Value) -> String {
    let mut s = serde_json::to_string_pretty(&v).unwrap_or_else(|_| "{}".into());
    s.push('\n');
    s
}

fn client_path(client: ClientId, env: &ClientEnv) -> Option<PathBuf> {
    match client {
        ClientId::ClaudeDesktop => {
            if cfg!(windows) {
                Some(
                    env.appdata
                        .clone()
                        .unwrap_or_else(|| env.home.join("AppData").join("Roaming"))
                        .join("Claude")
                        .join("claude_desktop_config.json"),
                )
            } else if cfg!(target_os = "macos") {
                Some(
                    env.home
                        .join("Library")
                        .join("Application Support")
                        .join("Claude")
                        .join("claude_desktop_config.json"),
                )
            } else {
                Some(
                    env.home
                        .join(".config")
                        .join("Claude")
                        .join("claude_desktop_config.json"),
                )
            }
        }
        ClientId::Cursor => Some(env.home.join(".cursor").join("mcp.json")),
        ClientId::VsCode => {
            if cfg!(windows) {
                Some(
                    env.appdata
                        .clone()
                        .unwrap_or_else(|| env.home.join("AppData").join("Roaming"))
                        .join("Code")
                        .join("User")
                        .join("mcp.json"),
                )
            } else if cfg!(target_os = "macos") {
                Some(
                    env.home
                        .join("Library")
                        .join("Application Support")
                        .join("Code")
                        .join("User")
                        .join("mcp.json"),
                )
            } else {
                Some(
                    env.home
                        .join(".config")
                        .join("Code")
                        .join("User")
                        .join("mcp.json"),
                )
            }
        }
        ClientId::Windsurf => Some(
            env.home
                .join(".codeium")
                .join("windsurf")
                .join("mcp_config.json"),
        ),
        ClientId::ClaudeCode | ClientId::CopyHttp | ClientId::CopyStdio => None,
    }
}

fn bearer_header(token: &str) -> Value {
    json!({"Authorization": format!("Bearer {}", token.trim())})
}

/// (配置文件顶层容器键, clicpx 条目)。
fn client_entry(client: ClientId, exe: &Path, port: u16, token: &str) -> (&'static str, Value) {
    let url = http_url(port);
    let exe_str = exe.to_string_lossy().replace('/', "\\");
    let exe_str = if cfg!(windows) {
        exe_str
    } else {
        exe.to_string_lossy().to_string()
    };
    match client {
        ClientId::ClaudeDesktop => (
            "mcpServers",
            json!({"command": exe_str, "args": ["--mcp-stdio"]}),
        ),
        ClientId::Cursor => (
            "mcpServers",
            json!({"url": url, "headers": bearer_header(token)}),
        ),
        ClientId::VsCode => (
            "servers",
            json!({"type": "http", "url": url, "headers": bearer_header(token)}),
        ),
        ClientId::Windsurf => (
            "mcpServers",
            json!({"serverUrl": url, "headers": bearer_header(token)}),
        ),
        ClientId::ClaudeCode | ClientId::CopyHttp | ClientId::CopyStdio => (
            "mcpServers",
            json!({"url": url, "headers": bearer_header(token)}),
        ),
    }
}

fn snippet_for(container: &str, entry: Value) -> String {
    let mut root = Map::new();
    let mut inner = Map::new();
    inner.insert("clipx".into(), entry);
    root.insert(container.into(), Value::Object(inner));
    pretty(Value::Object(root))
}

fn http_snippet(port: u16, token: &str) -> String {
    let (container, entry) = client_entry(ClientId::CopyHttp, Path::new(""), port, token);
    snippet_for(container, entry)
}

fn stdio_snippet(exe: &Path) -> String {
    let (container, entry) = client_entry(ClientId::ClaudeDesktop, exe, DEFAULT_PORT, "");
    snippet_for(container, entry)
}

fn claude_code_command(port: u16, token: &str) -> String {
    format!(
        "claude mcp add --transport http clipx {} --header \"Authorization: Bearer {}\"",
        http_url(port),
        token.trim()
    )
}

/// 把配置合并到 `path`：保留其他 MCP 服务与原有顶层字段；新建容器；
/// 配置目录不存在或现有 JSON 无法安全合并时返回 Copied（绝不覆盖原文件）。
pub fn apply_config_at(
    path: &Path,
    container: &str,
    entry: Value,
    snippet: &str,
) -> Result<ApplyOutcome, String> {
    let Some(parent) = path.parent() else {
        return Err("配置路径缺少父目录".into());
    };
    if !path.exists() && !parent.exists() {
        return Ok(ApplyOutcome::Copied {
            text: snippet.to_string(),
            reason: CopyReason::ClientDirMissing(parent.to_path_buf()),
        });
    }
    let (mut root, created) = if path.exists() {
        let raw = std::fs::read_to_string(path)
            .map_err(|e| format!("读取 {} 失败：{e}", path.display()))?;
        let trimmed = raw.trim_start_matches('\u{feff}').trim();
        if trimmed.is_empty() {
            (json!({}), false)
        } else {
            match serde_json::from_str::<Value>(trimmed) {
                Ok(Value::Object(map)) => (Value::Object(map), false),
                _ => {
                    return Ok(ApplyOutcome::Copied {
                        text: snippet.to_string(),
                        reason: CopyReason::ConfigInvalid(path.to_path_buf()),
                    })
                }
            }
        }
    } else {
        (json!({}), true)
    };
    let Some(root_obj) = root.as_object_mut() else {
        return Ok(ApplyOutcome::Copied {
            text: snippet.to_string(),
            reason: CopyReason::ConfigInvalid(path.to_path_buf()),
        });
    };
    let container_val = root_obj
        .entry(container.to_string())
        .or_insert_with(|| json!({}));
    let Some(container_obj) = container_val.as_object_mut() else {
        return Ok(ApplyOutcome::Copied {
            text: snippet.to_string(),
            reason: CopyReason::ConfigInvalid(path.to_path_buf()),
        });
    };
    container_obj.insert("clipx".into(), entry);
    std::fs::create_dir_all(parent)
        .map_err(|e| format!("创建 {} 失败：{e}", parent.display()))?;
    let text = pretty(root);
    std::fs::write(path, text).map_err(|e| format!("写入 {} 失败：{e}", path.display()))?;
    Ok(ApplyOutcome::Written {
        path: path.to_path_buf(),
        created,
    })
}

/// 执行一键接入：已安装/已有配置目录的客户端直接写入或合并配置；复制型动作返回待复制文本。
pub fn apply_client(
    client: ClientId,
    exe: &Path,
    port: u16,
    token: &str,
) -> Result<ApplyOutcome, String> {
    match client {
        ClientId::ClaudeCode => Ok(ApplyOutcome::Copied {
            text: claude_code_command(port, token),
            reason: CopyReason::CopyOnly,
        }),
        ClientId::CopyHttp => Ok(ApplyOutcome::Copied {
            text: http_snippet(port, token),
            reason: CopyReason::CopyOnly,
        }),
        ClientId::CopyStdio => Ok(ApplyOutcome::Copied {
            text: stdio_snippet(exe),
            reason: CopyReason::CopyOnly,
        }),
        _ => {
            let (container, entry) = client_entry(client, exe, port, token);
            let snippet = snippet_for(container, entry.clone());
            let Some(env) = ClientEnv::current() else {
                return Ok(ApplyOutcome::Copied {
                    text: snippet,
                    reason: CopyReason::NoHome,
                });
            };
            let Some(path) = client_path(client, &env) else {
                return Ok(ApplyOutcome::Copied {
                    text: snippet,
                    reason: CopyReason::NoHome,
                });
            };
            apply_config_at(&path, container, entry, &snippet)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use clipx_core::NewEntry;
    use clipx_store::StoreLimits;
    use std::io::Write as _;

    fn temp_dir(tag: &str) -> PathBuf {
        static SEQ: AtomicU64 = AtomicU64::new(1);
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let dir = std::env::temp_dir().join(format!(
            "clipx-mcp-test-{tag}-{}-{nanos}-{}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn temp_store(tag: &str) -> (Store, PathBuf) {
        let dir = temp_dir(tag);
        let store = Store::open(&dir.join("clipx.db"), StoreLimits::default()).unwrap();
        (store, dir)
    }

    fn insert_text(store: &Store, text: &str) -> i64 {
        match store.insert(NewEntry::from_text(text.to_string())).unwrap() {
            clipx_store::InsertOutcome::Inserted(id) => id,
            clipx_store::InsertOutcome::Bumped(id) => id,
        }
    }

    fn wait_ocr(store: &Store, id: i64) -> Option<String> {
        for _ in 0..50 {
            if let Some(t) = store.get_ocr_text(id) {
                if !t.is_empty() {
                    return Some(t);
                }
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        None
    }

    #[test]
    fn token_is_32_hex_and_unique() {
        let a = generate_token();
        let b = generate_token();
        assert_eq!(a.len(), 32);
        assert!(a.chars().all(|c| c.is_ascii_hexdigit()));
        assert_ne!(a, b);
    }

    #[test]
    fn protocol_tools_are_exactly_five_read_only() {
        let tools = tool_schemas();
        assert_eq!(tools.len(), 5);
        let names: Vec<&str> = tools
            .iter()
            .map(|t| t["name"].as_str().unwrap())
            .collect();
        assert_eq!(names, TOOL_NAMES);
        for t in &tools {
            assert_eq!(t["annotations"]["readOnlyHint"], true);
            assert_eq!(t["annotations"]["destructiveHint"], false);
            assert_eq!(t["inputSchema"]["type"], "object");
        }
    }

    #[test]
    fn initialize_negotiates_version_and_lists_tools() {
        let (store, dir) = temp_store("proto");
        let init = json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {"protocolVersion": "2024-11-05", "capabilities": {}, "clientInfo": {"name": "t", "version": "1"}}
        });
        let resp = dispatch_payload(&store, init).unwrap();
        assert_eq!(resp["result"]["protocolVersion"], "2024-11-05");
        assert_eq!(resp["result"]["serverInfo"]["name"], "clipx");
        assert_eq!(
            resp["result"]["capabilities"]["tools"]["listChanged"],
            false
        );
        // 未知版本 → 回落服务端最新协议。
        let init2 = json!({"jsonrpc":"2.0","id":2,"method":"initialize","params":{"protocolVersion":"1999-01-01"}});
        let resp2 = dispatch_payload(&store, init2).unwrap();
        assert_eq!(resp2["result"]["protocolVersion"], DEFAULT_PROTOCOL);
        // initialized 通知不产生响应。
        let notif = json!({"jsonrpc":"2.0","method":"notifications/initialized"});
        assert!(dispatch_payload(&store, notif).is_none());
        // tools/list
        let list = dispatch_payload(
            &store,
            json!({"jsonrpc":"2.0","id":3,"method":"tools/list"}),
        )
        .unwrap();
        assert_eq!(list["result"]["tools"].as_array().unwrap().len(), 5);
        // 未知方法 → -32601。
        let unknown = dispatch_payload(
            &store,
            json!({"jsonrpc":"2.0","id":4,"method":"nope"}),
        )
        .unwrap();
        assert_eq!(unknown["error"]["code"], -32601);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn tools_read_history_and_do_not_modify_store() {
        let (store, dir) = temp_store("tools");
        let id1 = insert_text(&store, "hello mcp world");
        let id2 = insert_text(
            &store,
            "a very long text for truncation testing 0123456789",
        );
        // 图片条目（OCR 文本只存在于图片/文件条目）。
        let img = NewEntry::from_image_with_thumb(
            vec![1, 2, 3, 4],
            12,
            8,
            "image/png".into(),
            vec![9, 9],
            2,
            2,
        );
        let id3 = match store.insert(img).unwrap() {
            clipx_store::InsertOutcome::Inserted(id) => id,
            clipx_store::InsertOutcome::Bumped(id) => id,
        };
        // 置顶第一条，便于过滤测试。
        store.toggle_pin(id1);
        // 给图片条目挂 OCR 文本（deep search 应能命中，get_clipboard_item 应返回）。
        store.set_ocr_text(id3, "识别文字 alpha-ocr".to_string());
        assert_eq!(wait_ocr(&store, id3).as_deref(), Some("识别文字 alpha-ocr"));
        let before = tool_stats(&store).unwrap();

        // list_recent
        let recent = call_tool(&store, "list_recent_clipboard", &json!({"limit": 10})).unwrap();
        assert_eq!(recent["count"], 3);
        // 置顶条目排在前面。
        assert_eq!(recent["items"][0]["id"], id1);
        let ids: Vec<i64> = recent["items"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|v| v["id"].as_i64())
            .collect();
        assert!(ids.contains(&id2) && ids.contains(&id3), "recent ids: {ids:?}");
        let pinned =
            call_tool(&store, "list_recent_clipboard", &json!({"pinned_only": true})).unwrap();
        assert_eq!(pinned["count"], 1);
        assert_eq!(pinned["items"][0]["id"], id1);

        // search deep 命中正文与 OCR 文本
        let hit = call_tool(&store, "search_clipboard", &json!({"query": "mcp"})).unwrap();
        assert_eq!(hit["count"], 1);
        assert_eq!(hit["items"][0]["id"], id1);
        let hit_ocr =
            call_tool(&store, "search_clipboard", &json!({"query": "alpha-ocr"})).unwrap();
        assert_eq!(hit_ocr["count"], 1, "deep search 应命中 OCR 文本: {hit_ocr}");
        assert_eq!(hit_ocr["items"][0]["id"], id3);
        let bad_q = call_tool(&store, "search_clipboard", &json!({"query": "  "}));
        assert!(matches!(bad_q, Err(ToolError::Invalid(_))));

        // get_clipboard_item 正文 + 截断 + 图片 OCR
        let item =
            call_tool(&store, "get_clipboard_item", &json!({"id": id2, "max_chars": 10})).unwrap();
        assert_eq!(item["item"]["id"], id2);
        assert_eq!(item["text"], "a very lon");
        assert_eq!(item["truncated"], true);
        assert_eq!(item["total_chars"], 50);
        let first = call_tool(&store, "get_clipboard_item", &json!({"id": id1})).unwrap();
        assert_eq!(first["text"], "hello mcp world");
        assert!(first.get("ocr_text").is_none());
        let image = call_tool(&store, "get_clipboard_item", &json!({"id": id3})).unwrap();
        assert_eq!(image["item"]["kind"], "image");
        assert_eq!(image["image"]["width"], 12);
        assert_eq!(image["image"]["height"], 8);
        assert_eq!(image["image"]["mime"], "image/png");
        assert_eq!(image["image"]["bytes"], 4);
        assert_eq!(image["ocr_text"], "识别文字 alpha-ocr");
        let missing = call_tool(&store, "get_clipboard_item", &json!({"id": 999_999}));
        assert!(matches!(missing, Err(ToolError::Runtime(_))));
        let bad_id = call_tool(&store, "get_clipboard_item", &json!({"id": "x"}));
        assert!(matches!(bad_id, Err(ToolError::Invalid(_))));

        // stats + sources
        let stats = call_tool(&store, "get_clipboard_stats", &json!({})).unwrap();
        assert_eq!(stats["total"], 3);
        assert_eq!(stats["pinned"], 1);
        assert_eq!(stats["by_kind"]["text"], 2);
        assert_eq!(stats["by_kind"]["image"], 1);
        assert_eq!(stats["by_kind"]["rich_text"], 0);
        let sources = call_tool(&store, "list_clipboard_sources", &json!({})).unwrap();
        assert!(sources["sources"].is_array());

        // 只读保证：调用一圈工具后库里条目数/置顶数不变。
        let after = tool_stats(&store).unwrap();
        assert_eq!(before, after);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn rich_text_and_files_item_shapes() {
        let (store, dir) = temp_store("richfiles");
        let rich = NewEntry {
            kind: EntryKind::RichText,
            preview: "rich preview".into(),
            content_hash: "rich-test-hash".into(),
            payload: clipx_core::Payload::RichText {
                full: "rich text body".into(),
                html: "<b>rich text body</b>".into(),
            },
            source_app: "tester".into(),
        };
        let rid = match store.insert(rich).unwrap() {
            clipx_store::InsertOutcome::Inserted(id) => id,
            clipx_store::InsertOutcome::Bumped(id) => id,
        };
        let item = call_tool(&store, "get_clipboard_item", &json!({"id": rid})).unwrap();
        assert_eq!(item["item"]["kind"], "rich_text");
        assert_eq!(item["text"], "rich text body");
        assert!(item["html"].as_str().unwrap().contains("<b>"));
        let stats = call_tool(&store, "get_clipboard_stats", &json!({})).unwrap();
        assert_eq!(stats["by_kind"]["text"], 0);
        assert_eq!(stats["by_kind"]["rich_text"], 1);

        let files = NewEntry {
            kind: EntryKind::Files,
            preview: "files".into(),
            content_hash: "files-test-hash".into(),
            payload: clipx_core::Payload::Files {
                paths: vec!["C:\\a.txt".into(), "C:\\b.txt".into()],
            },
            source_app: "explorer".into(),
        };
        let fid = match store.insert(files).unwrap() {
            clipx_store::InsertOutcome::Inserted(id) => id,
            clipx_store::InsertOutcome::Bumped(id) => id,
        };
        let fitem = call_tool(&store, "get_clipboard_item", &json!({"id": fid})).unwrap();
        assert_eq!(fitem["item"]["kind"], "files");
        assert_eq!(fitem["files"].as_array().unwrap().len(), 2);
        let _ = std::fs::remove_dir_all(dir);
    }

    fn http_roundtrip(
        stream: &mut TcpStream,
        method: &str,
        path: &str,
        headers: &[(&str, &str)],
        body: &str,
    ) -> (u16, HashMap<String, String>, String) {
        let mut req = format!("{method} {path} HTTP/1.1\r\nHost: 127.0.0.1\r\n");
        for (k, v) in headers {
            req.push_str(&format!("{k}: {v}\r\n"));
        }
        if !body.is_empty() {
            req.push_str(&format!("Content-Length: {}\r\n", body.len()));
        }
        req.push_str("\r\n");
        req.push_str(body);
        stream.write_all(req.as_bytes()).unwrap();
        stream.flush().unwrap();
        let mut raw = Vec::new();
        stream.read_to_end(&mut raw).unwrap();
        let text = String::from_utf8_lossy(&raw).to_string();
        let (head, b) = text.split_once("\r\n\r\n").unwrap_or((&text, ""));
        let mut lines = head.split("\r\n");
        let status: u16 = lines
            .next()
            .unwrap_or("")
            .split_whitespace()
            .nth(1)
            .and_then(|s| s.parse().ok())
            .unwrap_or(0);
        let mut h = HashMap::new();
        for line in lines {
            if let Some((k, v)) = line.split_once(':') {
                h.insert(k.trim().to_ascii_lowercase(), v.trim().to_string());
            }
        }
        (status, h, b.to_string())
    }

    #[test]
    fn http_auth_initialize_and_tool_call_work() {
        let (store, dir) = temp_store("http");
        let id = insert_text(&store, "http search target");
        let token = "test-token-123";
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        listener.set_nonblocking(true).unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let stop_thread = stop.clone();
        let store_thread = store.clone();
        let token_thread = token.to_string();
        let join = std::thread::spawn(move || {
            serve_loop(listener, store_thread, token_thread, stop_thread)
        });

        // 无令牌 → 401
        let mut s = TcpStream::connect(("127.0.0.1", port)).unwrap();
        let (status, _, _) =
            http_roundtrip(&mut s, "POST", "/mcp", &[], r#"{"jsonrpc":"2.0","id":1,"method":"ping"}"#);
        assert_eq!(status, 401);

        // 带令牌 initialize → 200 + Mcp-Session-Id
        let mut s = TcpStream::connect(("127.0.0.1", port)).unwrap();
        let auth = format!("Bearer {token}");
        let (status, headers, body) = http_roundtrip(
            &mut s,
            "POST",
            "/mcp",
            &[("Authorization", auth.as_str()), ("Content-Type", "application/json")],
            r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-03-26"}}"#,
        );
        assert_eq!(status, 200);
        assert!(headers.contains_key("mcp-session-id"));
        let v: Value = serde_json::from_str(&body).unwrap();
        assert_eq!(v["result"]["protocolVersion"], "2025-03-26");

        // notification → 202 空响应
        let mut s = TcpStream::connect(("127.0.0.1", port)).unwrap();
        let (status, _, body) = http_roundtrip(
            &mut s,
            "POST",
            "/mcp",
            &[("Authorization", auth.as_str()), ("Content-Type", "application/json")],
            r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#,
        );
        assert_eq!(status, 202);
        assert!(body.is_empty());

        // tools/call 搜索命中并保持只读
        let mut s = TcpStream::connect(("127.0.0.1", port)).unwrap();
        let req = json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "tools/call",
            "params": {"name": "search_clipboard", "arguments": {"query": "target"}}
        })
        .to_string();
        let (status, _, body) = http_roundtrip(
            &mut s,
            "POST",
            "/mcp",
            &[("Authorization", auth.as_str()), ("Content-Type", "application/json")],
            &req,
        );
        assert_eq!(status, 200);
        let v: Value = serde_json::from_str(&body).unwrap();
        assert_eq!(v["result"]["isError"], false);
        assert_eq!(v["result"]["structuredContent"]["items"][0]["id"], id);

        // 未知工具 → -32602
        let mut s = TcpStream::connect(("127.0.0.1", port)).unwrap();
        let req = json!({
            "jsonrpc": "2.0", "id": 3, "method": "tools/call",
            "params": {"name": "delete_everything", "arguments": {}}
        })
        .to_string();
        let (status, _, body) = http_roundtrip(
            &mut s,
            "POST",
            "/mcp",
            &[("Authorization", auth.as_str()), ("Content-Type", "application/json")],
            &req,
        );
        assert_eq!(status, 200);
        let v: Value = serde_json::from_str(&body).unwrap();
        assert_eq!(v["error"]["code"], -32602);

        // GET /mcp → 405（不支持 SSE）
        let mut s = TcpStream::connect(("127.0.0.1", port)).unwrap();
        let (status, headers, _) = http_roundtrip(&mut s, "GET", "/mcp", &[], "");
        assert_eq!(status, 405);
        assert!(headers.get("allow").unwrap().contains("POST"));

        // 健康检查不需要令牌
        let mut s = TcpStream::connect(("127.0.0.1", port)).unwrap();
        let (status, _, body) = http_roundtrip(&mut s, "GET", "/health", &[], "");
        assert_eq!(status, 200);
        let v: Value = serde_json::from_str(&body).unwrap();
        assert_eq!(v["name"], "clipx-mcp");

        stop.store(true, Ordering::SeqCst);
        let _ = join.join();
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn client_config_merge_creates_and_preserves_other_servers() {
        let dir = temp_dir("config");
        let exe = PathBuf::from(r"C:\Apps\clipx\clipx.exe");
        let (container, entry) = client_entry(ClientId::Cursor, &exe, 52888, "tok123");
        let snippet = snippet_for(container, entry.clone());
        let path = dir.join("cursor").join("mcp.json");
        // 目录不存在 → 只复制片段，不创建目录/文件。
        let out = apply_config_at(&path, container, entry.clone(), &snippet).unwrap();
        assert!(matches!(
            out,
            ApplyOutcome::Copied { ref reason, .. } if matches!(reason, CopyReason::ClientDirMissing(_))
        ));
        assert!(!dir.join("cursor").exists());

        // 目录存在、配置不存在 → 创建并写入。
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let out = apply_config_at(&path, container, entry.clone(), &snippet).unwrap();
        assert!(matches!(out, ApplyOutcome::Written { created: true, .. }));
        let v: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(v["mcpServers"]["clipx"]["url"], "http://127.0.0.1:52888/mcp");
        assert_eq!(
            v["mcpServers"]["clipx"]["headers"]["Authorization"],
            "Bearer tok123"
        );

        // 已有其他服务/其他顶层字段 → 合并保留。
        std::fs::write(
            &path,
            r#"{"theme":"dark","mcpServers":{"other":{"url":"http://x"}}}"#,
        )
        .unwrap();
        let out = apply_config_at(&path, container, entry.clone(), &snippet).unwrap();
        assert!(matches!(out, ApplyOutcome::Written { created: false, .. }));
        let v: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(v["theme"], "dark");
        assert_eq!(v["mcpServers"]["other"]["url"], "http://x");
        assert_eq!(v["mcpServers"]["clipx"]["url"], "http://127.0.0.1:52888/mcp");

        // 非法 JSON → 不覆盖，原文件逐字节不变，改为复制片段。
        let broken = "{ not json";
        std::fs::write(&path, broken).unwrap();
        let out = apply_config_at(&path, container, entry, &snippet).unwrap();
        assert!(matches!(
            out,
            ApplyOutcome::Copied { ref reason, .. } if matches!(reason, CopyReason::ConfigInvalid(_))
        ));
        assert_eq!(std::fs::read_to_string(&path).unwrap(), broken);

        // 容器已存在但不是对象 → 同样不覆盖。
        std::fs::write(&path, r#"{"mcpServers":"oops"}"#).unwrap();
        let (_, entry2) = client_entry(ClientId::Cursor, &exe, 52888, "tok123");
        let out = apply_config_at(&path, "mcpServers", entry2, &snippet).unwrap();
        assert!(matches!(out, ApplyOutcome::Copied { .. }));
        assert_eq!(std::fs::read_to_string(&path).unwrap(), r#"{"mcpServers":"oops"}"#);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn client_entries_match_agent_formats() {
        let exe = PathBuf::from(r"C:\Apps\clipx\clipx.exe");
        let (c, e) = client_entry(ClientId::ClaudeDesktop, &exe, 52888, "tok");
        assert_eq!(c, "mcpServers");
        if cfg!(windows) {
            assert_eq!(e["command"], r"C:\Apps\clipx\clipx.exe");
        }
        assert_eq!(e["args"], json!(["--mcp-stdio"]));

        let (c, e) = client_entry(ClientId::Cursor, &exe, 52888, "tok");
        assert_eq!(c, "mcpServers");
        assert_eq!(e["url"], "http://127.0.0.1:52888/mcp");
        assert_eq!(e["headers"]["Authorization"], "Bearer tok");

        let (c, e) = client_entry(ClientId::VsCode, &exe, 52888, "tok");
        assert_eq!(c, "servers");
        assert_eq!(e["type"], "http");
        assert_eq!(e["url"], "http://127.0.0.1:52888/mcp");

        let (c, e) = client_entry(ClientId::Windsurf, &exe, 52888, "tok");
        assert_eq!(c, "mcpServers");
        assert_eq!(e["serverUrl"], "http://127.0.0.1:52888/mcp");

        assert!(claude_code_command(52888, "tok").contains("claude mcp add --transport http clipx http://127.0.0.1:52888/mcp"));
        assert!(http_snippet(52888, "tok").contains("Bearer tok"));
        assert!(stdio_snippet(&exe).contains("--mcp-stdio"));
    }

    #[test]
    fn client_paths_follow_platform_conventions() {
        let env = ClientEnv {
            home: PathBuf::from("/home/tester"),
            appdata: Some(PathBuf::from("/home/tester/AppData/Roaming")),
        };
        if cfg!(windows) {
            assert_eq!(
                client_path(ClientId::Cursor, &env).unwrap(),
                PathBuf::from("/home/tester/.cursor/mcp.json")
            );
            assert_eq!(
                client_path(ClientId::VsCode, &env).unwrap(),
                PathBuf::from("/home/tester/AppData/Roaming/Code/User/mcp.json")
            );
            assert_eq!(
                client_path(ClientId::ClaudeDesktop, &env).unwrap(),
                PathBuf::from("/home/tester/AppData/Roaming/Claude/claude_desktop_config.json")
            );
        }
        assert_eq!(
            client_path(ClientId::Windsurf, &env).unwrap(),
            PathBuf::from("/home/tester/.codeium/windsurf/mcp_config.json")
        );
    }

    #[test]
    fn iso_time_formats_utc_correctly() {
        assert_eq!(iso_utc(0), "1970-01-01T00:00:00Z");
        assert_eq!(iso_utc(1_700_000_000_000), "2023-11-14T22:13:20Z");
    }
}