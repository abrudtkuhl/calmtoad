//! MCP stdio adapter for the desktop-owned Calm Toad MCP service.
//!
//! This module is the process boundary only. It speaks JSON-RPC over newline-delimited stdio,
//! serves bundled SEO guides, advertises the desktop tools, validates arguments, and forwards typed
//! [`IpcRequest`](crate::desktop_mcp::IpcRequest) values through a [`DesktopTransport`].
//! Pairing, crawling, evidence projection, export dialogs, and the local IPC listener
//! all belong to the desktop track. The transport implementation and the access token are
//! supplied by that track; this module never reads credentials from disk or the environment.
//!
//! Protocol output goes to the writer passed to [`serve`] (stdout in [`serve_stdio`]). Diagnostics
//! go only to the diagnostics writer (stderr in [`serve_stdio`]). Tool output is bounded and is
//! stripped of raw HTML, cookies, credentials, and credential-bearing URL parts.

use std::fmt;
use std::io::{self, BufRead, Read, Write};
use std::path::PathBuf;
use std::time::Duration;

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use interprocess::ConnectWaitMode;
use interprocess::local_socket::traits::Stream as LocalStream;
use interprocess::local_socket::{
    ConnectOptions, GenericNamespaced, Stream as LocalSocketStream, ToNsName,
};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use url::Url;

use crate::desktop_mcp::{
    AgentBriefFormat, CoverageGap, CrawlStatus, CrawlSummary, DesktopCommand, DesktopError,
    DesktopPayload, ErrorCode, EvidenceFact, ExportFormat, ExportStatus, FindingFilter,
    FindingSummary, IPC_PROTOCOL_VERSION, IpcRequest, IpcResponse, MAX_IPC_FRAME_BYTES,
    MAX_IPC_RESPONSE_BYTES, NextAction, OverviewCounts, UrlEvidence,
};

mod seo_skills;

/// Name reported in the MCP `initialize` response.
pub const MCP_SERVER_NAME: &str = "calmtoad-desktop-mcp";
/// Version reported in the MCP `initialize` response.
pub const MCP_SERVER_VERSION: &str = env!("CARGO_PKG_VERSION");
/// Newest MCP protocol version this adapter understands.
pub const DEFAULT_MCP_PROTOCOL_VERSION: &str = "2025-06-18";
/// MCP protocol versions this adapter can negotiate.
pub const SUPPORTED_MCP_PROTOCOL_VERSIONS: &[&str] = &["2025-06-18", "2025-03-26", "2024-11-05"];

/// Findings or evidence items returned when the caller does not ask for a page size.
pub const DEFAULT_PAGE_ITEMS: usize = 25;
/// Largest page a caller may request.
pub const MAX_PAGE_ITEMS: usize = crate::desktop_mcp::MAX_PAGE_SIZE;
/// Largest serialized tool result. Items are dropped, with a continuation cursor, to fit.
pub const MAX_TOOL_RESULT_BYTES: usize = 128 * 1024;
/// Default page limit for `start_crawl` when the caller omits it.
pub const DEFAULT_START_PAGE_LIMIT: usize = 100;
/// Longest `get_crawl_status` wait the adapter will block for.
pub const MAX_STATUS_WAIT_SECONDS: usize = 30;
/// Delay between status polls while a long-poll wait is active.
const STATUS_POLL_INTERVAL: Duration = Duration::from_millis(200);
/// Largest single request line accepted from the client.
pub const MAX_REQUEST_BYTES: usize = 1024 * 1024;
/// Largest session file accepted from the desktop app.
pub const MAX_SESSION_BYTES: usize = 16 * 1024;
/// Largest single IPC response line accepted from the desktop app.
/// Largest IPC request accepted by the desktop listener.
pub const MAX_IPC_REQUEST_BYTES: usize = MAX_IPC_FRAME_BYTES;
/// Default connect, read, and write timeout for one IPC exchange.
pub const DEFAULT_IPC_TIMEOUT: Duration = Duration::from_secs(30);
/// Session file name inside the desktop app directory.
pub const SESSION_FILE_NAME: &str = "desktop-mcp-session.json";

const MAX_ID_CHARS: usize = 128;
const MAX_SESSION_TOKEN_CHARS: usize = 4096;
const MAX_ENDPOINT_CHARS: usize = 4096;
const MAX_URL_CHARS: usize = 2048;
const MAX_TITLE_CHARS: usize = 512;
const MAX_SUMMARY_CHARS: usize = 1024;
const MAX_MESSAGE_CHARS: usize = 512;
const MAX_FACT_LABEL_CHARS: usize = 64;
const MAX_FACT_VALUE_CHARS: usize = 512;
const MAX_FACTS_PER_URL: usize = 32;
const MAX_COVERAGE_NOTES: usize = 32;
const MAX_CURSOR_CHARS: usize = 4096;
const MAX_CURSOR_SKIP: usize = 100_000;
const MAX_PAGE_LIMIT: usize = 100_000;
const MAX_ROBOTS_TXT_CHARS: usize = 16_000;
const MAX_BOT_PATHS: usize = 50;
const MAX_BOT_PATH_CHARS: usize = 512;
const MAX_BOT_PATHS_TOTAL_CHARS: usize = 1500;

const CURSOR_VERSION: u8 = 1;

/// Failure modes a desktop IPC client can report before a typed response exists.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TransportFailure {
    /// The desktop app is not running or not accepting connections.
    Unavailable,
    /// Calm Toad's saved settings show AI access is off, or the app was never opened.
    McpDisabled,
    /// The local connection closed during the exchange.
    Disconnected,
    /// The local connection produced a response the client could not decode.
    Protocol(String),
}

/// Typed request/response transport for the desktop IPC client.
///
/// The desktop track implements this over its authenticated local connection. The adapter calls
/// it once per tool call and never retries on its own; retries belong to the caller or the
/// desktop, keyed by `start_crawl.request_key`.
pub trait DesktopTransport {
    fn exchange(&mut self, request: IpcRequest) -> Result<IpcResponse, TransportFailure>;
}

/// Session file published by the desktop app beside its other small files.
///
/// The app writes this file with private permissions and removes it when the listener stops.
/// The adapter reads it fresh for each exchange so an app restart does not require an adapter
/// restart. `endpoint` is a Unix socket path on macOS/Linux and a `\\.\pipe\...` path on Windows.
#[derive(Deserialize)]
struct SessionFile {
    #[serde(alias = "socket", alias = "pipe", alias = "socket_name")]
    endpoint: String,
    #[serde(alias = "token")]
    access_token: String,
    #[serde(default)]
    protocol_version: Option<u16>,
}

/// Desktop IPC transport that discovers the current endpoint and token from the session file.
///
/// The adapter does not implement the listener. It only opens the OS-local socket or named pipe,
/// writes one newline-delimited [`IpcRequest`], and reads one [`IpcResponse`]. The session file
/// token replaces the adapter's placeholder token on every exchange.
pub struct SessionFileTransport {
    path: PathBuf,
    timeout: Duration,
}

impl SessionFileTransport {
    /// Use a specific session file. Tests point this at a temporary directory.
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self {
            path: path.into(),
            timeout: DEFAULT_IPC_TIMEOUT,
        }
    }

    /// Use `desktop-mcp-session.json` in the platform app directory.
    pub fn default_path() -> Self {
        Self::new(crate::update::app_dir().join(SESSION_FILE_NAME))
    }

    /// Override the read/write timeout for one exchange.
    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    fn read_session(&self) -> Result<SessionFile, TransportFailure> {
        let metadata = std::fs::symlink_metadata(&self.path).map_err(|error| {
            if error.kind() == io::ErrorKind::NotFound {
                self.missing_session_failure()
            } else {
                TransportFailure::Protocol("The desktop session file could not be read.".into())
            }
        })?;
        if metadata.file_type().is_symlink() || !metadata.is_file() {
            return Err(TransportFailure::Protocol(
                "The desktop session file must be a regular file.".into(),
            ));
        }
        if metadata.len() > MAX_SESSION_BYTES as u64 {
            return Err(TransportFailure::Protocol(
                "The desktop session file is too large.".into(),
            ));
        }
        check_session_permissions(&metadata)?;

        let file = std::fs::File::open(&self.path).map_err(|_| TransportFailure::Unavailable)?;
        let mut bytes = Vec::new();
        file.take(MAX_SESSION_BYTES as u64 + 1)
            .read_to_end(&mut bytes)
            .map_err(|_| {
                TransportFailure::Protocol("The desktop session file could not be read.".into())
            })?;
        if bytes.len() > MAX_SESSION_BYTES {
            return Err(TransportFailure::Protocol(
                "The desktop session file is too large.".into(),
            ));
        }
        let session: SessionFile = serde_json::from_slice(&bytes).map_err(|_| {
            TransportFailure::Protocol("The desktop session file is not valid.".into())
        })?;
        if session.access_token.is_empty()
            || session.access_token.chars().count() > MAX_SESSION_TOKEN_CHARS
            || session.access_token.chars().any(char::is_control)
        {
            return Err(TransportFailure::Protocol(
                "The desktop session token is not valid.".into(),
            ));
        }
        if session.endpoint.is_empty()
            || session.endpoint.chars().count() > MAX_ENDPOINT_CHARS
            || session.endpoint.chars().any(char::is_control)
        {
            return Err(TransportFailure::Protocol(
                "The desktop session endpoint is not valid.".into(),
            ));
        }
        Ok(session)
    }

    /// Explain why no session file exists. The desktop writes `updates/updates.json` beside the
    /// session file, so an explicit `desktop_mcp_enabled: false` (or no settings at all, meaning
    /// the app has never been opened) means AI access is off; `true` with no session means the
    /// app is simply not running.
    fn missing_session_failure(&self) -> TransportFailure {
        let settings_path = self
            .path
            .parent()
            .map(|dir| dir.join("updates").join("updates.json"));
        let Some(bytes) = settings_path.and_then(|path| std::fs::read(path).ok()) else {
            return TransportFailure::McpDisabled;
        };
        let enabled = serde_json::from_slice::<Value>(&bytes)
            .ok()
            .and_then(|settings| settings.get("desktop_mcp_enabled").and_then(Value::as_bool));
        match enabled {
            Some(true) => TransportFailure::Unavailable,
            _ => TransportFailure::McpDisabled,
        }
    }
}

impl DesktopTransport for SessionFileTransport {
    fn exchange(&mut self, mut request: IpcRequest) -> Result<IpcResponse, TransportFailure> {
        let session = self.read_session()?;
        if let Some(version) = session.protocol_version
            && version != request.protocol_version
        {
            return Err(TransportFailure::Protocol(
                "The desktop session protocol version does not match.".into(),
            ));
        }
        request.access_token = session.access_token;
        let line = exchange_endpoint(&session.endpoint, &request, self.timeout)?;
        let response: IpcResponse = serde_json::from_slice(&line).map_err(|_| {
            TransportFailure::Protocol("The desktop response was not a valid IPC response.".into())
        })?;
        let response_id = match &response {
            IpcResponse::Success { request_id, .. } | IpcResponse::Failure { request_id, .. } => {
                request_id
            }
        };
        if response_id != &request.request_id {
            return Err(TransportFailure::Protocol(
                "The desktop response did not match the request.".into(),
            ));
        }
        Ok(response)
    }
}

#[cfg(unix)]
fn check_session_permissions(metadata: &std::fs::Metadata) -> Result<(), TransportFailure> {
    use std::os::unix::fs::PermissionsExt;
    if metadata.permissions().mode() & 0o077 != 0 {
        return Err(TransportFailure::Protocol(
            "The desktop session file permissions are too open.".into(),
        ));
    }
    Ok(())
}

#[cfg(not(unix))]
fn check_session_permissions(_metadata: &std::fs::Metadata) -> Result<(), TransportFailure> {
    Ok(())
}

fn exchange_endpoint(
    endpoint: &str,
    request: &IpcRequest,
    timeout: Duration,
) -> Result<Vec<u8>, TransportFailure> {
    if endpoint.is_empty() || endpoint.len() > 256 || endpoint.chars().any(char::is_control) {
        return Err(TransportFailure::Protocol(
            "The desktop session endpoint is not valid.".into(),
        ));
    }
    let name = endpoint
        .to_owned()
        .to_ns_name::<GenericNamespaced>()
        .map_err(|_| {
            TransportFailure::Protocol("The desktop session endpoint is not valid.".into())
        })?;
    let mut stream = ConnectOptions::new()
        .name(name)
        .wait_mode(ConnectWaitMode::Timeout(timeout))
        .connect_sync_as::<LocalSocketStream>()
        .map_err(|_| TransportFailure::Unavailable)?;
    let _ = stream.set_recv_timeout(Some(timeout));
    let _ = stream.set_send_timeout(Some(timeout));
    write_frame(&mut stream, request)?;
    let mut reader = io::BufReader::new(stream);
    read_frame(&mut reader)
}

fn write_frame<W: Write>(writer: &mut W, request: &IpcRequest) -> Result<(), TransportFailure> {
    let mut frame = serde_json::to_vec(request)
        .map_err(|_| TransportFailure::Protocol("The request could not be encoded.".into()))?;
    if frame.len() + 1 > MAX_IPC_REQUEST_BYTES {
        return Err(TransportFailure::Protocol(
            "The desktop request exceeded the size limit.".into(),
        ));
    }
    frame.push(b'\n');
    writer
        .write_all(&frame)
        .and_then(|()| writer.flush())
        .map_err(|_| TransportFailure::Disconnected)
}

fn read_frame<R: BufRead>(reader: &mut R) -> Result<Vec<u8>, TransportFailure> {
    match read_line_bounded(reader, MAX_IPC_RESPONSE_BYTES)
        .map_err(|_| TransportFailure::Disconnected)?
    {
        ReadOutcome::Line(bytes) => Ok(trim_line_ending(bytes)),
        ReadOutcome::TooLong => Err(TransportFailure::Protocol(
            "The desktop response exceeded the size limit.".into(),
        )),
        ReadOutcome::Eof => Err(TransportFailure::Disconnected),
    }
}

/// Run the `calmtoad --mcp-stdio` capability. Returns the process exit code.
///
/// The installed app binary calls this before starting the window. All adapter logic stays in
/// this module; `main.rs` only dispatches the flag.
pub fn run_mcp_stdio() -> i32 {
    let mut transport = SessionFileTransport::default_path();
    let config = AdapterConfig::new("");
    match serve_stdio(&mut transport, config) {
        Ok(()) => 0,
        Err(error) => {
            eprintln!("calmtoad-mcp: {error}");
            1
        }
    }
}

/// Adapter settings supplied by the desktop process.
pub struct AdapterConfig {
    access_token: String,
    ipc_protocol_version: u16,
}

impl AdapterConfig {
    /// Build a config with the current IPC protocol version.
    pub fn new(access_token: impl Into<String>) -> Self {
        Self {
            access_token: access_token.into(),
            ipc_protocol_version: IPC_PROTOCOL_VERSION,
        }
    }

    /// Override the IPC protocol version. The desktop rejects unknown versions with a typed error.
    pub fn with_ipc_protocol_version(mut self, version: u16) -> Self {
        self.ipc_protocol_version = version;
        self
    }
}

impl fmt::Debug for AdapterConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AdapterConfig")
            .field("access_token", &"[redacted]")
            .field("ipc_protocol_version", &self.ipc_protocol_version)
            .finish()
    }
}

/// Run the MCP stdio loop against stdin/stdout, with diagnostics on stderr.
///
/// The desktop track supplies the transport implementation and a configured access token. This
/// function blocks until stdin closes.
pub fn serve_stdio(transport: &mut dyn DesktopTransport, config: AdapterConfig) -> io::Result<()> {
    let stdin = io::stdin();
    let stdout = io::stdout();
    let stderr = io::stderr();
    let mut reader = stdin.lock();
    let mut writer = stdout.lock();
    let mut diagnostics = stderr.lock();
    serve(
        &mut reader,
        &mut writer,
        &mut diagnostics,
        transport,
        config,
    )
}

/// Run the MCP loop against explicit streams. Tests use in-memory buffers.
pub fn serve<R, W, D, T>(
    reader: &mut R,
    writer: &mut W,
    diagnostics: &mut D,
    transport: &mut T,
    config: AdapterConfig,
) -> io::Result<()>
where
    R: BufRead,
    W: Write,
    D: Write,
    T: DesktopTransport + ?Sized,
{
    let mut session = Session {
        transport,
        config,
        next_request_id: 0,
        initialized: false,
    };

    loop {
        match read_line_bounded(reader, MAX_REQUEST_BYTES)? {
            ReadOutcome::Eof => {
                log(diagnostics, "stdin closed; exiting");
                return Ok(());
            }
            ReadOutcome::TooLong => {
                log(diagnostics, "request line exceeded the size limit");
                write_error(
                    writer,
                    Value::Null,
                    -32600,
                    "Invalid Request",
                    Some(json!({
                        "code": "invalid_request",
                        "message": "request exceeded the maximum size",
                    })),
                )?;
            }
            ReadOutcome::Line(bytes) => {
                let bytes = trim_line_ending(bytes);
                if bytes.is_empty() {
                    continue;
                }
                let Ok(text) = std::str::from_utf8(&bytes) else {
                    log(diagnostics, "request was not valid UTF-8");
                    write_error(
                        writer,
                        Value::Null,
                        -32700,
                        "Parse error",
                        Some(json!({
                            "code": "parse_error",
                            "message": "request was not valid UTF-8",
                        })),
                    )?;
                    continue;
                };
                let text = text.strip_prefix('\u{feff}').unwrap_or(text);
                if text.trim().is_empty() {
                    continue;
                }
                let message: Value = match serde_json::from_str(text) {
                    Ok(message) => message,
                    Err(_) => {
                        log(diagnostics, "request was not valid JSON");
                        write_error(
                            writer,
                            Value::Null,
                            -32700,
                            "Parse error",
                            Some(json!({
                                "code": "parse_error",
                                "message": "request was not valid JSON",
                            })),
                        )?;
                        continue;
                    }
                };
                session.handle_message(message, writer, diagnostics)?;
            }
        }
    }
}

struct Session<'a, T: DesktopTransport + ?Sized> {
    transport: &'a mut T,
    config: AdapterConfig,
    next_request_id: u64,
    initialized: bool,
}

impl<T: DesktopTransport + ?Sized> Session<'_, T> {
    fn handle_message<W: Write, D: Write>(
        &mut self,
        message: Value,
        writer: &mut W,
        diagnostics: &mut D,
    ) -> io::Result<()> {
        let Some(object) = message.as_object() else {
            log(diagnostics, "batch or non-object message rejected");
            return write_error(
                writer,
                Value::Null,
                -32600,
                "Invalid Request",
                Some(json!({
                    "code": "invalid_request",
                    "message": "expected one JSON-RPC object per line",
                })),
            );
        };

        if object.get("jsonrpc").and_then(Value::as_str) != Some("2.0") {
            log(diagnostics, "message did not declare jsonrpc 2.0");
            return write_error(
                writer,
                response_id(object),
                -32600,
                "Invalid Request",
                Some(json!({
                    "code": "invalid_request",
                    "message": "jsonrpc must be \"2.0\"",
                })),
            );
        }

        let id_present = object.contains_key("id");
        let id = object.get("id").cloned().unwrap_or(Value::Null);
        if id_present && !(id.is_null() || id.is_string() || id.is_number()) {
            return write_error(
                writer,
                Value::Null,
                -32600,
                "Invalid Request",
                Some(json!({
                    "code": "invalid_request",
                    "message": "id must be a string, number, or null",
                })),
            );
        }

        let Some(method) = object.get("method").and_then(Value::as_str) else {
            if id_present {
                return write_error(
                    writer,
                    id,
                    -32600,
                    "Invalid Request",
                    Some(json!({
                        "code": "invalid_request",
                        "message": "method is required",
                    })),
                );
            }
            log(diagnostics, "notification without a method ignored");
            return Ok(());
        };

        if !id_present {
            self.handle_notification(method, diagnostics);
            return Ok(());
        }

        let params = object.get("params").cloned().unwrap_or(Value::Null);
        match self.dispatch(method, params) {
            Ok(result) => write_result(writer, id, result),
            Err(error) => {
                log(
                    diagnostics,
                    &format!("{} failed: {}", safe_text(method, 64), error.message),
                );
                write_error(writer, id, error.code, error.message, error.data)
            }
        }
    }

    fn handle_notification<D: Write>(&mut self, method: &str, diagnostics: &mut D) {
        match method {
            "notifications/initialized" => self.initialized = true,
            "notifications/cancelled" => {}
            _ => log(
                diagnostics,
                &format!("ignored notification: {}", safe_text(method, 64)),
            ),
        }
    }

    fn dispatch(&mut self, method: &str, params: Value) -> Result<Value, RpcError> {
        match method {
            "initialize" => self.initialize(params),
            "ping" => Ok(json!({})),
            "tools/list" => {
                self.require_initialized()?;
                self.tools_list(params)
            }
            "tools/call" => {
                self.require_initialized()?;
                self.tools_call(params)
            }
            "resources/list" | "resources/templates/list" | "resources/read" => {
                self.require_initialized()?;
                match method {
                    "resources/read" => seo_skills::read_resource(params),
                    "resources/list" => {
                        validate_static_list_params(method, &params)?;
                        Ok(seo_skills::list_resources())
                    }
                    _ => {
                        validate_static_list_params(method, &params)?;
                        Ok(json!({ "resourceTemplates": [] }))
                    }
                }
            }
            _ => Err(RpcError {
                code: -32601,
                message: "Method not found",
                data: Some(json!({
                    "code": "method_not_found",
                    "method": safe_text(method, 64),
                })),
            }),
        }
    }

    fn require_initialized(&self) -> Result<(), RpcError> {
        if self.initialized {
            Ok(())
        } else {
            Err(RpcError {
                code: -32600,
                message: "Invalid Request",
                data: Some(json!({
                    "code": "not_initialized",
                    "message": "initialize must be called first",
                })),
            })
        }
    }

    fn initialize(&mut self, params: Value) -> Result<Value, RpcError> {
        let object = params
            .as_object()
            .ok_or_else(|| invalid_params("initialize params must be an object"))?;
        let requested = object
            .get("protocolVersion")
            .and_then(Value::as_str)
            .ok_or_else(|| invalid_params("initialize requires a protocolVersion string"))?;
        let negotiated = if SUPPORTED_MCP_PROTOCOL_VERSIONS.contains(&requested) {
            requested
        } else {
            DEFAULT_MCP_PROTOCOL_VERSION
        };
        self.initialized = true;
        Ok(json!({
            "protocolVersion": negotiated,
            "capabilities": {
                "tools": {
                    "listChanged": false,
                },
                "resources": {},
            },
            "serverInfo": {
                "name": MCP_SERVER_NAME,
                "version": MCP_SERVER_VERSION,
            },
            "instructions": "Calm Toad audits one website (or a submitted URL list) per crawl through the open desktop app. Call get_seo_skill to discover and load bundled SEO/AEO guides, or call list_runs to rediscover the current run and the three most recently replaced runs when you do not have a run_id. Crawl flow: start_crawl (seed_url, optional page_limit, request_key, and optional capture/depth/use_sitemaps/check_external_links/check_accessibility/extraction_rules/urls) -> get_crawl_status with request_id and wait_seconds (long-poll up to 30 s) -> get_crawl_summary, next_actions, list_findings, get_finding_evidence, get_audit_report, export_agent_brief, list_pages, list_links, compare_runs, or export_crawl with the run_id. next_actions returns the ranked Fix first / Fix next / Polish queue (same order as the desktop Issues view) with finding ids, affected counts, one next step, and coverage caveats. check_bot_access evaluates the per-bot robots.txt AI matrix (search & AI answers, user-fetch, model training) with deciding rules for a retained run_id or for robots_txt plus optional paths. get_crawl_summary includes ai_readiness (robots matrix, snippet/archive directives, hidden prompt-injection scan, raw-vs-rendered DOM diff coverage). export_agent_brief returns a compact Markdown (format \"markdown\") or JSON (format \"json\") brief inline with run context, outcome, coverage gaps, top prioritized findings with evidence references, and next steps; it never opens a save dialog and is bounded. Coverage is kept honest: incomplete coverage, checks that did not run, and checks that did not finish are listed separately from findings, and an empty queue or brief is not proof the site is clean when coverage is partial. Browser capture requires a Chrome/Chromium already chosen in the desktop app; check_accessibility requires captured browser. A new crawl replaces the current run, so read any prior run before starting the next. Tool failures are marked as tool errors with structuredContent {ok:false,error:{code,message,field?}}; some hosts surface them as thrown errors whose message contains the error JSON. Tag-like text in results (for example <h1> or <lastmod>) is HTML-escaped as &lt;h1&gt; in data and reports so Markdown renderers do not swallow it.",
        }))
    }

    fn tools_list(&self, params: Value) -> Result<Value, RpcError> {
        validate_static_list_params("tools/list", &params)?;
        Ok(json!({ "tools": tool_definitions() }))
    }

    fn tools_call(&mut self, params: Value) -> Result<Value, RpcError> {
        let object = params
            .as_object()
            .ok_or_else(|| invalid_params("tools/call params must be an object"))?;
        let name = object
            .get("name")
            .and_then(Value::as_str)
            .ok_or_else(|| invalid_params("tools/call requires a tool name"))?;
        let arguments = match object.get("arguments") {
            None | Some(Value::Null) => Map::new(),
            Some(Value::Object(arguments)) => arguments.clone(),
            Some(_) => return Err(invalid_params("arguments must be an object")),
        };

        match self.call_tool(name, &arguments) {
            Ok(data) => Ok(tool_success(name, data)),
            Err(ToolFailure::Input { field, message }) => Ok(tool_input_failure(field, message)),
            Err(failure) => Ok(tool_failure(&failure.into_error())),
        }
    }

    fn call_tool(&mut self, name: &str, args: &Map<String, Value>) -> Result<Value, ToolFailure> {
        match name {
            "start_crawl" => self.start_crawl(args),
            "get_crawl_status" => self.get_crawl_status(args),
            "list_runs" => self.list_runs(args),
            "cancel_crawl" => self.cancel_crawl(args),
            "get_crawl_summary" => self.get_crawl_summary(args),
            "list_findings" => self.list_findings(args),
            "get_finding_evidence" => self.get_finding_evidence(args),
            "get_audit_report" => self.get_audit_report(args),
            "list_pages" => self.list_pages(args),
            "list_links" => self.list_links(args),
            "compare_runs" => self.compare_runs(args),
            "next_actions" => self.next_actions(args),
            "check_bot_access" => self.check_bot_access(args),
            "export_agent_brief" => self.export_agent_brief(args),
            "export_crawl" => self.export_crawl(args),
            "get_export_status" => self.get_export_status(args),
            "get_seo_skill" => seo_skills::get_skill(args),
            _ => Err(ToolFailure::Input {
                field: Some("name".into()),
                message: format!(
                    "unknown tool: {}. Available tools: start_crawl, get_crawl_status, list_runs, cancel_crawl, get_crawl_summary, list_findings, get_finding_evidence, get_audit_report, list_pages, list_links, compare_runs, next_actions, check_bot_access, export_agent_brief, export_crawl, get_export_status, get_seo_skill",
                    safe_text(name, 64)
                ),
            }),
        }
    }

    fn start_crawl(&mut self, args: &Map<String, Value>) -> Result<Value, ToolFailure> {
        let args = Args::new(
            args,
            &[
                "seed_url",
                "page_limit",
                "request_key",
                "capture",
                "depth",
                "use_sitemaps",
                "check_external_links",
                "check_accessibility",
                "extraction_rules",
                "urls",
            ],
        )?;
        let seed_url = args.required_url("seed_url")?;
        let page_limit = args
            .optional_usize("page_limit", 1, MAX_PAGE_LIMIT)?
            .unwrap_or(DEFAULT_START_PAGE_LIMIT);
        let request_key = args.required_key("request_key")?;
        let capture = match args.optional_str("capture", 16)?.as_deref() {
            None => None,
            Some("html") => Some(crate::desktop_mcp::StartCrawlCapture::Html),
            Some("browser") => Some(crate::desktop_mcp::StartCrawlCapture::Browser),
            Some(_) => {
                return Err(ToolFailure::input(
                    "capture",
                    "capture must be one of: html, browser",
                ));
            }
        };
        let depth = args
            .optional_usize("depth", 0, 10)?
            .map(|value| value as u8);
        let use_sitemaps = args.optional_bool("use_sitemaps")?;
        let check_external_links = args.optional_bool("check_external_links")?;
        let check_accessibility = args.optional_bool("check_accessibility")?;
        if check_accessibility == Some(true)
            && capture != Some(crate::desktop_mcp::StartCrawlCapture::Browser)
        {
            return Err(ToolFailure::input(
                "check_accessibility",
                "check_accessibility requires capture \"browser\" (HTML crawls do not run the accessibility audit)",
            ));
        }
        let extraction_rules = args.optional_extraction_rules()?;
        let urls = args.optional_urls()?;

        let payload = self.forward(DesktopCommand::StartCrawl {
            request_key,
            seed_url,
            page_limit,
            capture,
            depth,
            use_sitemaps,
            check_external_links,
            check_accessibility,
            extraction_rules,
            urls,
        })?;
        match payload {
            DesktopPayload::CrawlRequest {
                request_id,
                status,
                replaces_run_id,
                deduplicated,
            } => {
                let status_json = crawl_status_json(&status);
                let run_id_text = status.run_id.clone().unwrap_or_default();
                let run_id = status_json.get("run_id").cloned().unwrap_or(Value::Null);
                let active = matches!(
                    status.state,
                    crate::desktop_mcp::CrawlState::Running
                        | crate::desktop_mcp::CrawlState::PendingApproval
                );
                let next_status = if active {
                    format!(
                        "Call get_crawl_status with request_id \"{}\" and wait_seconds (up to 30) until done is true.",
                        safe_id(&request_id)
                    )
                } else if deduplicated {
                    format!(
                        "No new crawl was started. Read the retained run with get_crawl_summary, list_findings, get_finding_evidence, or get_audit_report using run_id \"{}\".",
                        safe_id(&run_id_text)
                    )
                } else {
                    "This crawl is not active; read its results by run_id, or call list_runs to see retained runs.".to_string()
                };
                Ok(json!({
                    "request_id": safe_id(&request_id),
                    "run_id": run_id,
                    "status": status_json,
                    "replaces_run_id": replaces_run_id.as_deref().map(safe_id),
                    "deduplicated": deduplicated,
                    "next": {
                        "status": next_status,
                        "results": "Call get_crawl_summary, list_findings, get_finding_evidence, get_audit_report, list_pages, or compare_runs with the run_id. Call list_runs any time to rediscover retained runs.",
                    },
                }))
            }
            other => Err(payload_mismatch("start_crawl", &other)),
        }
    }

    fn get_crawl_status(&mut self, args: &Map<String, Value>) -> Result<Value, ToolFailure> {
        let args = Args::new(args, &["request_id", "wait_seconds"])?;
        let request_id = args.required_id("request_id")?;
        let wait_seconds = args
            .optional_usize("wait_seconds", 0, MAX_STATUS_WAIT_SECONDS)?
            .unwrap_or(0);
        let deadline = std::time::Instant::now() + Duration::from_secs(wait_seconds as u64);
        let (status, timed_out) = loop {
            let payload = self.forward(DesktopCommand::GetCrawlStatus {
                request_id: request_id.clone(),
            })?;
            let status = match payload {
                DesktopPayload::CrawlStatus { status } => status,
                other => return Err(payload_mismatch("get_crawl_status", &other)),
            };
            let active = matches!(
                status.state,
                crate::desktop_mcp::CrawlState::Running
                    | crate::desktop_mcp::CrawlState::PendingApproval
            );
            if !active || wait_seconds == 0 {
                break (status, false);
            }
            let now = std::time::Instant::now();
            if now >= deadline {
                break (status, true);
            }
            std::thread::sleep(STATUS_POLL_INTERVAL.min(deadline.saturating_duration_since(now)));
        };
        let done = !matches!(
            status.state,
            crate::desktop_mcp::CrawlState::Running
                | crate::desktop_mcp::CrawlState::PendingApproval
        );
        Ok(json!({
            "status": crawl_status_json(&status),
            "done": done,
            "timed_out": timed_out,
        }))
    }

    fn list_runs(&mut self, args: &Map<String, Value>) -> Result<Value, ToolFailure> {
        Args::new(args, &[])?;
        let payload = self.forward(DesktopCommand::ListRuns)?;
        match payload {
            DesktopPayload::Runs { runs } => {
                let current_run_id = runs
                    .iter()
                    .find(|run| run.is_current)
                    .map(|run| safe_id(&run.run_id))
                    .map_or(Value::Null, Value::String);
                let next = if runs.is_empty() {
                    "No runs are retained in this session yet. Call start_crawl to create one."
                } else {
                    "current_run_id is the newest, current run. Pass any run_id from runs to get_crawl_summary, list_findings, get_finding_evidence, or get_audit_report. Start a new crawl with start_crawl when the user wants fresh results."
                };
                Ok(json!({
                    "current_run_id": current_run_id,
                    "runs": runs
                        .iter()
                        .map(|run| json!({
                            "run_id": safe_id(&run.run_id),
                            "site": safe_url_or_text(&run.site),
                            "outcome": plain_text(&run.outcome, MAX_MESSAGE_CHARS),
                            "page_limit": run.page_limit,
                            "captured_pages": run.captured_pages,
                            "findings_count": run.findings_count,
                            "affected_urls": run.affected_urls,
                            "fix_first": run.fix_first,
                            "fix_next": run.fix_next,
                            "polish": run.polish,
                            "is_current": run.is_current,
                            "started_utc": run.started_utc.as_deref().map(|value| plain_text(value, 64)),
                            "finished_utc": run.finished_utc.as_deref().map(|value| plain_text(value, 64)),
                            "stop_reason": run.stop_reason.as_deref().map(|value| plain_text(value, MAX_MESSAGE_CHARS)),
                            "capture": plain_text(&run.capture, 16),
                            "accessibility_checked": run.accessibility_checked,
                            "external_links_checked": run.external_links_checked,
                        }))
                        .collect::<Vec<_>>(),
                    "counts_note": "affected_urls sums each finding's affected_urls across the run's findings, so a URL can be counted more than once; captured_pages is the number of captured pages.",
                    "next": next,
                }))
            }
            other => Err(payload_mismatch("list_runs", &other)),
        }
    }

    fn cancel_crawl(&mut self, args: &Map<String, Value>) -> Result<Value, ToolFailure> {
        let args = Args::new(args, &["request_id"])?;
        let request_id = args.required_id("request_id")?;
        let payload = self.forward(DesktopCommand::CancelCrawl { request_id })?;
        match payload {
            DesktopPayload::Cancellation { status } => Ok(json!({
                "status": crawl_status_json(&status),
            })),
            other => Err(payload_mismatch("cancel_crawl", &other)),
        }
    }

    fn get_crawl_summary(&mut self, args: &Map<String, Value>) -> Result<Value, ToolFailure> {
        let args = Args::new(args, &["run_id"])?;
        let run_id = args.required_id("run_id")?;
        let payload = self.forward(DesktopCommand::GetCrawlSummary { run_id })?;
        match payload {
            DesktopPayload::CrawlSummary { summary } => Ok(json!({
                "summary": crawl_summary_json(&summary),
            })),
            other => Err(payload_mismatch("get_crawl_summary", &other)),
        }
    }

    fn list_findings(&mut self, args: &Map<String, Value>) -> Result<Value, ToolFailure> {
        let args = Args::new(args, &["run_id", "filter", "category", "cursor", "limit"])?;
        let run_id = args.required_id("run_id")?;
        let filter = match (
            args.optional_filter("filter")?,
            args.optional_filter("category")?,
        ) {
            (Some(_), Some(_)) => {
                return Err(ToolFailure::input(
                    "category",
                    "pass either filter or category (alias), not both",
                ));
            }
            (Some(filter), None) | (None, Some(filter)) => Some(filter),
            (None, None) => None,
        };
        let cursor_raw = args.optional_cursor("cursor")?;
        let limit_arg = args.optional_usize("limit", 1, MAX_PAGE_ITEMS)?;
        let filter_scope = filter
            .as_ref()
            .and_then(|filter| serde_json::to_value(filter).ok())
            .and_then(|value| value.as_str().map(str::to_string))
            .unwrap_or_else(|| "all".to_string());
        let (limit, skip, desktop_cursor) =
            decode_page_request(cursor_raw, limit_arg, "findings", &run_id, &filter_scope)?;

        let payload = self.forward(DesktopCommand::ListFindings {
            run_id: run_id.clone(),
            filter,
            cursor: desktop_cursor.clone(),
        })?;
        let DesktopPayload::Findings { page } = payload else {
            return Err(payload_mismatch("list_findings", &payload));
        };

        let available = page.items.len();
        let items: Vec<Value> = page
            .items
            .iter()
            .skip(skip)
            .take(limit)
            .map(finding_json)
            .collect();
        let returned = items.len();
        let plan = PagePlan {
            kind: "findings",
            limit,
            skip,
            page_cursor: desktop_cursor,
            desktop_next: page.next_cursor,
            available,
            run_id: run_id.clone(),
            scope: filter_scope.clone(),
        };
        let data = json!({
            "run_id": safe_id(&page.run_id),
            "filter": filter_scope,
            "items": items,
            "limit": limit,
            "returned": returned,
            "has_more": false,
            "next_cursor": Value::Null,
        });
        bounded_page_result("list_findings", data, plan)
    }

    fn get_finding_evidence(&mut self, args: &Map<String, Value>) -> Result<Value, ToolFailure> {
        let args = Args::new(args, &["run_id", "finding_id", "cursor", "limit"])?;
        let run_id = args.required_id("run_id")?;
        let finding_id = args.required_id("finding_id")?;
        let cursor_raw = args.optional_cursor("cursor")?;
        let limit_arg = args.optional_usize("limit", 1, MAX_PAGE_ITEMS)?;
        let (limit, skip, desktop_cursor) =
            decode_page_request(cursor_raw, limit_arg, "evidence", &run_id, &finding_id)?;

        let payload = self.forward(DesktopCommand::GetFindingEvidence {
            run_id: run_id.clone(),
            finding_id: finding_id.clone(),
            cursor: desktop_cursor.clone(),
        })?;
        let DesktopPayload::FindingEvidence { page } = payload else {
            return Err(payload_mismatch("get_finding_evidence", &payload));
        };

        let available = page.items.len();
        let items: Vec<Value> = page
            .items
            .iter()
            .skip(skip)
            .take(limit)
            .map(evidence_json)
            .collect();
        let returned = items.len();
        let plan = PagePlan {
            kind: "evidence",
            limit,
            skip,
            page_cursor: desktop_cursor,
            desktop_next: page.next_cursor,
            available,
            run_id: run_id.clone(),
            scope: finding_id,
        };
        let data = json!({
            "run_id": safe_id(&page.run_id),
            "finding_id": safe_id(&page.finding_id),
            "evidence_mode": enum_json(&page.evidence_mode),
            "items": items,
            "limit": limit,
            "returned": returned,
            "has_more": false,
            "next_cursor": Value::Null,
        });
        bounded_page_result("get_finding_evidence", data, plan)
    }

    fn get_audit_report(&mut self, args: &Map<String, Value>) -> Result<Value, ToolFailure> {
        let args = Args::new(args, &["run_id"])?;
        let run_id = args.required_id("run_id")?;
        let payload = self.forward(DesktopCommand::GetAuditReport { run_id })?;
        match payload {
            DesktopPayload::AuditReport { report } => Ok(json!({
                "run_id": safe_id(&report.run_id),
                "markdown": report.markdown,
                "truncated": report.truncated,
            })),
            other => Err(payload_mismatch("get_audit_report", &other)),
        }
    }

    fn list_pages(&mut self, args: &Map<String, Value>) -> Result<Value, ToolFailure> {
        let args = Args::new(args, &["run_id", "cursor", "limit"])?;
        let run_id = args.required_id("run_id")?;
        let cursor_raw = args.optional_cursor("cursor")?;
        let limit_arg = args.optional_usize("limit", 1, MAX_PAGE_ITEMS)?;
        let (limit, skip, desktop_cursor) =
            decode_page_request(cursor_raw, limit_arg, "pages", &run_id, "pages")?;
        let payload = self.forward(DesktopCommand::ListPages {
            run_id: run_id.clone(),
            cursor: desktop_cursor.clone(),
        })?;
        let DesktopPayload::Pages { page } = payload else {
            return Err(payload_mismatch("list_pages", &payload));
        };
        let available = page.items.len();
        let items: Vec<Value> = page
            .items
            .iter()
            .skip(skip)
            .take(limit)
            .map(page_info_json)
            .collect();
        let returned = items.len();
        let plan = PagePlan {
            kind: "pages",
            limit,
            skip,
            page_cursor: desktop_cursor,
            desktop_next: page.next_cursor,
            available,
            run_id: run_id.clone(),
            scope: "pages".to_string(),
        };
        let data = json!({
            "run_id": safe_id(&page.run_id),
            "items": items,
            "limit": limit,
            "returned": returned,
            "has_more": false,
            "next_cursor": Value::Null,
        });
        bounded_page_result("list_pages", data, plan)
    }

    fn list_links(&mut self, args: &Map<String, Value>) -> Result<Value, ToolFailure> {
        let args = Args::new(args, &["run_id", "cursor", "findings_only", "limit"])?;
        let run_id = args.required_id("run_id")?;
        let cursor_raw = args.optional_cursor("cursor")?;
        let limit_arg = args.optional_usize("limit", 1, MAX_PAGE_ITEMS)?;
        let findings_only = args.optional_bool("findings_only")?.unwrap_or(false);
        let scope = if findings_only { "findings" } else { "all" };
        let (limit, skip, desktop_cursor) =
            decode_page_request(cursor_raw, limit_arg, "links", &run_id, scope)?;
        let payload = self.forward(DesktopCommand::ListLinks {
            run_id: run_id.clone(),
            cursor: desktop_cursor.clone(),
            findings_only,
        })?;
        let DesktopPayload::Links { page } = payload else {
            return Err(payload_mismatch("list_links", &payload));
        };
        let available = page.items.len();
        let items: Vec<Value> = page
            .items
            .iter()
            .skip(skip)
            .take(limit)
            .map(link_info_json)
            .collect();
        let returned = items.len();
        let plan = PagePlan {
            kind: "links",
            limit,
            skip,
            page_cursor: desktop_cursor,
            desktop_next: page.next_cursor,
            available,
            run_id: run_id.clone(),
            scope: scope.to_string(),
        };
        let data = json!({
            "run_id": safe_id(&page.run_id),
            "findings_only": page.findings_only,
            "total_occurrences": page.total_occurrences,
            "matched": page.matched,
            "items": items,
            "limit": limit,
            "returned": returned,
            "has_more": false,
            "next_cursor": Value::Null,
        });
        bounded_page_result("list_links", data, plan)
    }

    fn compare_runs(&mut self, args: &Map<String, Value>) -> Result<Value, ToolFailure> {
        let args = Args::new(args, &["baseline_run_id", "current_run_id"])?;
        let baseline_run_id = args.required_id("baseline_run_id")?;
        let current_run_id = args.required_id("current_run_id")?;
        let payload = self.forward(DesktopCommand::CompareRuns {
            baseline_run_id,
            current_run_id,
        })?;
        let DesktopPayload::Comparison { comparison } = payload else {
            return Err(payload_mismatch("compare_runs", &payload));
        };
        Ok(comparison_json(&comparison))
    }

    fn next_actions(&mut self, args: &Map<String, Value>) -> Result<Value, ToolFailure> {
        let args = Args::new(args, &["run_id", "cursor", "limit"])?;
        let run_id = args.required_id("run_id")?;
        let cursor_raw = args.optional_cursor("cursor")?;
        let limit_arg = args.optional_usize("limit", 1, MAX_PAGE_ITEMS)?;
        let (limit, skip, desktop_cursor) =
            decode_page_request(cursor_raw, limit_arg, "next_actions", &run_id, "queue")?;
        let payload = self.forward(DesktopCommand::NextActions {
            run_id: run_id.clone(),
            cursor: desktop_cursor.clone(),
        })?;
        let DesktopPayload::NextActions { page } = payload else {
            return Err(payload_mismatch("next_actions", &payload));
        };
        let available = page.items.len();
        let items: Vec<Value> = page
            .items
            .iter()
            .skip(skip)
            .take(limit)
            .map(next_action_json)
            .collect();
        let returned = items.len();
        let plan = PagePlan {
            kind: "next_actions",
            limit,
            skip,
            page_cursor: desktop_cursor,
            desktop_next: page.next_cursor,
            available,
            run_id: run_id.clone(),
            scope: "queue".to_string(),
        };
        let coverage = json!({
            "incomplete": page.coverage.incomplete,
            "status": if page.coverage.incomplete { "partial" } else { "complete" },
            "notes": page.coverage.notes.iter().take(MAX_COVERAGE_NOTES).map(|note| plain_text(note, MAX_MESSAGE_CHARS)).collect::<Vec<_>>(),
        });
        let coverage_gaps: Vec<Value> = page
            .gaps
            .iter()
            .take(MAX_COVERAGE_NOTES * 2)
            .map(coverage_gap_json)
            .collect();
        let mut caveats = Vec::new();
        if page.coverage.incomplete {
            caveats.push("Coverage is partial: the queue lists only findings observed in the pages reached and the checks that finished. Pages not reached and checks not run or not finished are not represented, and absence of a finding is not proof the site is clean.".to_string());
        }
        if !page.gaps.is_empty() {
            let labels: Vec<String> = page
                .gaps
                .iter()
                .take(8)
                .map(|gap| {
                    let state = serde_json::to_value(gap.state)
                        .ok()
                        .and_then(|value| value.as_str().map(str::to_string))
                        .unwrap_or_default();
                    format!("{} ({state})", plain_text(&gap.label, 80))
                })
                .collect();
            let more = if page.gaps.len() > 8 {
                format!(" and {} more", page.gaps.len() - 8)
            } else {
                String::new()
            };
            caveats.push(format!(
                "Not run or did not finish: {}{more}.",
                labels.join(", ")
            ));
        }
        if page.items.is_empty() && (page.coverage.incomplete || !page.gaps.is_empty()) {
            caveats.push("The queue has no observed findings in the covered scope, but coverage is incomplete; widen the crawl or run the missing checks before treating the site as clean.".to_string());
        } else if page.items.is_empty() {
            caveats.push("No findings were observed within the captured scope. Checks outside this crawl were not run.".to_string());
        }
        let data = json!({
            "run_id": safe_id(&page.run_id),
            "site": safe_url_or_text(&page.site),
            "outcome": plain_text(&page.outcome, MAX_MESSAGE_CHARS),
            "coverage": coverage,
            "coverage_gaps": coverage_gaps,
            "caveats": caveats,
            "counts": {
                "total": page.counts.total,
                "fix_first": page.counts.fix_first,
                "fix_next": page.counts.fix_next,
                "polish": page.counts.polish,
            },
            "items": items,
            "limit": limit,
            "returned": returned,
            "has_more": false,
            "next_cursor": Value::Null,
            "next": "Queue order matches the desktop Issues view: fix_first, fix_next, polish, with likely site-wide template findings first inside each group. Each item has one next_step and a finding_id for get_finding_evidence. Coverage gaps and caveats are not findings; re-crawl after fixes or widen scope when coverage is partial.",
        });
        bounded_page_result("next_actions", data, plan)
    }

    fn check_bot_access(&mut self, args: &Map<String, Value>) -> Result<Value, ToolFailure> {
        let args = Args::new(args, &["run_id", "robots_txt", "paths"])?;
        let run_id = match args.optional_str("run_id", MAX_ID_CHARS)? {
            Some(value) => {
                let trimmed = value.trim().to_string();
                if trimmed.is_empty() {
                    return Err(ToolFailure::input("run_id", "run_id must not be empty"));
                }
                if trimmed
                    .chars()
                    .any(|character| character.is_control() || character.is_whitespace())
                {
                    return Err(ToolFailure::input(
                        "run_id",
                        "run_id must not contain whitespace or control characters",
                    ));
                }
                Some(trimmed)
            }
            None => None,
        };
        let robots_txt = args.optional_str("robots_txt", MAX_ROBOTS_TXT_CHARS)?;
        if robots_txt
            .as_deref()
            .is_some_and(|text| text.trim().is_empty())
        {
            return Err(ToolFailure::input(
                "robots_txt",
                "robots_txt must not be empty; omit it and pass run_id instead",
            ));
        }
        let paths = args.optional_paths()?;
        match (&run_id, &robots_txt) {
            (None, None) => {
                return Err(ToolFailure::input(
                    "run_id",
                    "check_bot_access requires either run_id or robots_txt (with optional paths)",
                ));
            }
            (Some(_), Some(_)) => {
                return Err(ToolFailure::input(
                    "robots_txt",
                    "pass either run_id or robots_txt, not both",
                ));
            }
            _ => {}
        }
        let payload = self.forward(DesktopCommand::CheckBotAccess {
            run_id,
            robots_txt,
            paths,
        })?;
        match payload {
            DesktopPayload::BotAccess { report } => Ok(bot_access_report_json(&report)),
            other => Err(payload_mismatch("check_bot_access", &other)),
        }
    }

    fn export_agent_brief(&mut self, args: &Map<String, Value>) -> Result<Value, ToolFailure> {
        let args = Args::new(args, &["run_id", "format"])?;
        let run_id = args.required_id("run_id")?;
        let format = args.required_agent_brief_format("format")?;
        let payload = self.forward(DesktopCommand::ExportAgentBrief { run_id, format })?;
        match payload {
            DesktopPayload::AgentBrief { brief } => Ok(json!({
                "run_id": safe_id(&brief.run_id),
                "format": enum_json(&brief.format),
                "content": brief.content,
                "truncated": brief.truncated,
                "next": "The brief is returned inline (no file dialog). Pass a finding_id from the brief to get_finding_evidence for URL-level facts, call next_actions for the full prioritized queue, or get_audit_report for the full Markdown report.",
            })),
            other => Err(payload_mismatch("export_agent_brief", &other)),
        }
    }

    fn export_crawl(&mut self, args: &Map<String, Value>) -> Result<Value, ToolFailure> {
        let args = Args::new(args, &["run_id", "format", "destination"])?;
        let run_id = args.required_id("run_id")?;
        let format = args.required_export_format("format")?;
        let destination = args
            .optional_str("destination", 1024)?
            .map(|value| value.trim().to_string());
        if let Some(value) = &destination
            && (value.is_empty() || !std::path::Path::new(value).is_absolute())
        {
            return Err(ToolFailure::input(
                "destination",
                "destination must be an absolute file path (for example /tmp/calmtoad-report.html), or omit it to use the desktop save dialog",
            ));
        }
        let payload = self.forward(DesktopCommand::ExportCrawl {
            run_id,
            format,
            destination,
        })?;
        let status = match payload {
            DesktopPayload::ExportRequest { status, .. } => status,
            DesktopPayload::ExportStatus { status } => status,
            other => return Err(payload_mismatch("export_crawl", &other)),
        };
        let request_id = safe_id(&status.request_id);
        let state_label = serde_json::to_value(&status.state)
            .ok()
            .and_then(|value| value.as_str().map(str::to_string))
            .unwrap_or_else(|| "preparing".to_string());
        let next = if matches!(
            status.state,
            crate::desktop_mcp::ExportState::Completed | crate::desktop_mcp::ExportState::Failed
        ) {
            "The export already finished; read its status (state/message) for the outcome."
                .to_string()
        } else {
            format!(
                "Poll get_export_status with export_request_id \"{request_id}\" and report the actual outcome to the user. Without destination, awaiting_destination means the user must choose a save location in the desktop save dialog."
            )
        };
        Ok(json!({
            "request_id": request_id,
            "state": state_label,
            "status": export_status_json(&status),
            "next": next,
        }))
    }

    fn get_export_status(&mut self, args: &Map<String, Value>) -> Result<Value, ToolFailure> {
        let args = Args::new(args, &["export_request_id"])?;
        let export_request_id = args.required_id("export_request_id")?;
        let payload = self.forward(DesktopCommand::GetExportStatus { export_request_id })?;
        match payload {
            DesktopPayload::ExportStatus { status } => Ok(json!({
                "status": export_status_json(&status),
            })),
            other => Err(payload_mismatch("get_export_status", &other)),
        }
    }

    fn forward(&mut self, command: DesktopCommand) -> Result<DesktopPayload, ToolFailure> {
        let request_id = self.next_request_id();
        let request = IpcRequest {
            protocol_version: self.config.ipc_protocol_version,
            request_id: request_id.clone(),
            access_token: self.config.access_token.clone(),
            command,
        };
        match self.transport.exchange(request) {
            Ok(IpcResponse::Success {
                request_id: response_id,
                payload,
            }) => {
                if response_id == request_id {
                    Ok(payload)
                } else {
                    Err(ToolFailure::Internal(
                        "desktop response request_id did not match the forwarded request".into(),
                    ))
                }
            }
            Ok(IpcResponse::Failure {
                request_id: response_id,
                error,
            }) => {
                if response_id == request_id {
                    Err(ToolFailure::Desktop(error))
                } else {
                    Err(ToolFailure::Internal(
                        "desktop failure request_id did not match the forwarded request".into(),
                    ))
                }
            }
            Err(failure) => Err(ToolFailure::Transport(failure)),
        }
    }

    fn next_request_id(&mut self) -> String {
        self.next_request_id = self.next_request_id.wrapping_add(1);
        format!("mcp-{:016x}", self.next_request_id)
    }
}

enum ToolFailure {
    Input {
        field: Option<String>,
        message: String,
    },
    Desktop(DesktopError),
    Transport(TransportFailure),
    Internal(String),
}

impl ToolFailure {
    fn input(field: impl Into<String>, message: impl Into<String>) -> Self {
        Self::Input {
            field: Some(field.into()),
            message: message.into(),
        }
    }

    fn into_error(self) -> DesktopError {
        match self {
            Self::Input { message, .. } => DesktopError {
                code: ErrorCode::InvalidRequest,
                message,
            },
            Self::Desktop(error) => error,
            Self::Transport(failure) => match failure {
                TransportFailure::Unavailable => DesktopError {
                    code: ErrorCode::AppNotRunning,
                    message: "Calm Toad is not running or its MCP session is not reachable. Open the Calm Toad desktop app, enable AI access in Tools → AI Connections…, and retry.".into(),
                },
                TransportFailure::McpDisabled => DesktopError {
                    code: ErrorCode::McpDisabled,
                    message: "Calm Toad AI access is off. Open the Calm Toad desktop app, choose Tools → AI Connections…, and turn on Enable AI access.".into(),
                },
                TransportFailure::Disconnected => DesktopError {
                    code: ErrorCode::Disconnected,
                    message: "The Calm Toad desktop connection closed. Keep Calm Toad open and retry.".into(),
                },
                TransportFailure::Protocol(detail) => DesktopError {
                    code: ErrorCode::Internal,
                    message: if detail.is_empty() {
                        "The desktop response could not be read.".into()
                    } else {
                        detail
                    },
                },
            },
            Self::Internal(message) => DesktopError {
                code: ErrorCode::Internal,
                message,
            },
        }
    }
}

struct RpcError {
    code: i64,
    message: &'static str,
    data: Option<Value>,
}

fn invalid_params(message: impl Into<String>) -> RpcError {
    RpcError {
        code: -32602,
        message: "Invalid params",
        data: Some(json!({
            "code": "invalid_request",
            "message": safe_text(&message.into(), MAX_MESSAGE_CHARS),
        })),
    }
}

fn validate_static_list_params(method: &str, params: &Value) -> Result<(), RpcError> {
    if params.is_null() {
        return Ok(());
    }
    let object = params
        .as_object()
        .ok_or_else(|| invalid_params(format!("{method} params must be an object")))?;
    if object.get("cursor").is_some_and(|cursor| !cursor.is_null()) {
        return Err(invalid_params(format!(
            "{method} does not support a cursor"
        )));
    }
    Ok(())
}

fn payload_mismatch(tool: &str, payload: &DesktopPayload) -> ToolFailure {
    ToolFailure::Internal(format!(
        "desktop returned {} for {tool}",
        payload_kind(payload)
    ))
}

fn payload_kind(payload: &DesktopPayload) -> &'static str {
    match payload {
        DesktopPayload::Pairing { .. } => "a pairing payload",
        DesktopPayload::CrawlRequest { .. } => "a crawl request payload",
        DesktopPayload::CrawlStatus { .. } => "a crawl status payload",
        DesktopPayload::Runs { .. } => "a runs payload",
        DesktopPayload::Pages { .. } => "a pages payload",
        DesktopPayload::Links { .. } => "a links payload",
        DesktopPayload::Comparison { .. } => "a comparison payload",
        DesktopPayload::Cancellation { .. } => "a cancellation payload",
        DesktopPayload::CrawlSummary { .. } => "a crawl summary payload",
        DesktopPayload::Findings { .. } => "a findings payload",
        DesktopPayload::FindingEvidence { .. } => "an evidence payload",
        DesktopPayload::AuditReport { .. } => "an audit report payload",
        DesktopPayload::NextActions { .. } => "a next actions payload",
        DesktopPayload::BotAccess { .. } => "a bot access payload",
        DesktopPayload::AgentBrief { .. } => "an agent brief payload",
        DesktopPayload::ExportRequest { .. } => "an export request payload",
        DesktopPayload::ExportStatus { .. } => "an export status payload",
    }
}

struct Args<'a> {
    map: &'a Map<String, Value>,
}

impl<'a> Args<'a> {
    fn new(map: &'a Map<String, Value>, allowed: &[&str]) -> Result<Self, ToolFailure> {
        for key in map.keys() {
            if !allowed.contains(&key.as_str()) {
                return Err(ToolFailure::input(
                    key.clone(),
                    format!("unknown argument: {}", safe_text(key, 64)),
                ));
            }
        }
        Ok(Self { map })
    }

    fn required_id(&self, key: &str) -> Result<String, ToolFailure> {
        let value = self.required_str(key, MAX_ID_CHARS)?;
        if value.is_empty() {
            return Err(ToolFailure::input(key, format!("{key} must not be empty")));
        }
        if value.chars().any(|c| c.is_control() || c.is_whitespace()) {
            return Err(ToolFailure::input(
                key,
                format!("{key} must not contain whitespace or control characters"),
            ));
        }
        Ok(value)
    }

    fn required_key(&self, key: &str) -> Result<String, ToolFailure> {
        let value = self.required_str(key, MAX_ID_CHARS)?;
        if value.trim().is_empty() {
            return Err(ToolFailure::input(key, format!("{key} must not be empty")));
        }
        if value.chars().any(char::is_control) {
            return Err(ToolFailure::input(
                key,
                format!("{key} must not contain control characters"),
            ));
        }
        Ok(value)
    }

    fn required_url(&self, key: &str) -> Result<String, ToolFailure> {
        let value = self.required_str(key, MAX_URL_CHARS)?;
        if value.trim().is_empty() {
            return Err(ToolFailure::input(key, format!("{key} must not be empty")));
        }
        if value.chars().any(|c| c.is_control() || c.is_whitespace()) {
            return Err(ToolFailure::input(
                key,
                format!("{key} must not contain whitespace or control characters"),
            ));
        }
        let trimmed = value.as_str();
        let parsed = Url::parse(trimmed)
            .map_err(|_| ToolFailure::input(key, format!("{key} must be an absolute URL")))?;
        if !matches!(parsed.scheme(), "http" | "https") {
            return Err(ToolFailure::input(
                key,
                format!("{key} must use the http or https scheme"),
            ));
        }
        if parsed.host_str().is_none() {
            return Err(ToolFailure::input(
                key,
                format!("{key} must include a host"),
            ));
        }
        if !parsed.username().is_empty() || parsed.password().is_some() {
            return Err(ToolFailure::input(
                key,
                format!("{key} must not include credentials"),
            ));
        }
        Ok(trimmed.to_string())
    }

    fn optional_usize(
        &self,
        key: &str,
        min: usize,
        max: usize,
    ) -> Result<Option<usize>, ToolFailure> {
        match self.map.get(key) {
            None | Some(Value::Null) => Ok(None),
            Some(value) => {
                let number = value.as_u64().ok_or_else(|| {
                    ToolFailure::input(
                        key,
                        format!(
                            "{key} must be an integer between {min} and {max} (got {})",
                            json_kind(value)
                        ),
                    )
                })?;
                let number = usize::try_from(number)
                    .map_err(|_| ToolFailure::input(key, format!("{key} is too large")))?;
                if number < min || number > max {
                    return Err(ToolFailure::input(
                        key,
                        format!("{key} must be between {min} and {max} (got {number})"),
                    ));
                }
                Ok(Some(number))
            }
        }
    }

    fn optional_cursor(&self, key: &str) -> Result<Option<String>, ToolFailure> {
        match self.map.get(key) {
            None | Some(Value::Null) => Ok(None),
            Some(Value::String(value)) => {
                if value.is_empty() || value.chars().count() > MAX_CURSOR_CHARS {
                    return Err(ToolFailure::input(
                        key,
                        format!("{key} is invalid or expired"),
                    ));
                }
                if value.chars().any(char::is_control) {
                    return Err(ToolFailure::input(
                        key,
                        format!("{key} is invalid or expired"),
                    ));
                }
                Ok(Some(value.clone()))
            }
            Some(_) => Err(ToolFailure::input(key, format!("{key} must be a string"))),
        }
    }

    fn optional_filter(&self, key: &str) -> Result<Option<FindingFilter>, ToolFailure> {
        let Some(value) = self.optional_str(key, 32)? else {
            return Ok(None);
        };
        match value.as_str() {
            "all" => Ok(Some(FindingFilter::All)),
            "response" => Ok(Some(FindingFilter::Response)),
            "indexing" => Ok(Some(FindingFilter::Indexing)),
            "titles" => Ok(Some(FindingFilter::Titles)),
            "meta_descriptions" => Ok(Some(FindingFilter::MetaDescriptions)),
            "h1" => Ok(Some(FindingFilter::H1)),
            "canonicals" => Ok(Some(FindingFilter::Canonicals)),
            "images" => Ok(Some(FindingFilter::Images)),
            "links" => Ok(Some(FindingFilter::Links)),
            "accessibility" => Ok(Some(FindingFilter::Accessibility)),
            "structured_data" => Ok(Some(FindingFilter::StructuredData)),
            "content" => Ok(Some(FindingFilter::Content)),
            "sitemaps" => Ok(Some(FindingFilter::Sitemaps)),
            _ => Err(ToolFailure::input(
                key,
                format!(
                    "{key} must be one of: all, response, indexing, titles, meta_descriptions, h1, canonicals, images, links, accessibility, structured_data, content, sitemaps"
                ),
            )),
        }
    }

    fn required_export_format(&self, key: &str) -> Result<ExportFormat, ToolFailure> {
        let value = self.required_str(key, 16)?;
        match value.as_str() {
            "csv" => Ok(ExportFormat::Csv),
            "html" => Ok(ExportFormat::Html),
            _ => Err(ToolFailure::input(
                key,
                format!("{key} must be one of: csv, html"),
            )),
        }
    }

    fn required_agent_brief_format(&self, key: &str) -> Result<AgentBriefFormat, ToolFailure> {
        let value = self.required_str(key, 16)?;
        match value.as_str() {
            "markdown" => Ok(AgentBriefFormat::Markdown),
            "json" => Ok(AgentBriefFormat::Json),
            _ => Err(ToolFailure::input(
                key,
                format!("{key} must be one of: markdown, json"),
            )),
        }
    }

    fn optional_bool(&self, key: &str) -> Result<Option<bool>, ToolFailure> {
        match self.map.get(key) {
            None | Some(Value::Null) => Ok(None),
            Some(Value::Bool(value)) => Ok(Some(*value)),
            Some(_) => Err(ToolFailure::input(key, format!("{key} must be a boolean"))),
        }
    }

    fn optional_urls(&self) -> Result<Vec<String>, ToolFailure> {
        let Some(value) = self.map.get("urls") else {
            return Ok(Vec::new());
        };
        if value.is_null() {
            return Ok(Vec::new());
        }
        let Some(array) = value.as_array() else {
            return Err(ToolFailure::input(
                "urls",
                "urls must be an array of absolute http or https URL strings",
            ));
        };
        if array.len() > 5_000 {
            return Err(ToolFailure::input(
                "urls",
                format!("urls supports at most 5000 URLs (got {})", array.len()),
            ));
        }
        let mut urls = Vec::with_capacity(array.len());
        for (index, item) in array.iter().enumerate() {
            let Some(text) = item.as_str() else {
                return Err(ToolFailure::input(
                    "urls",
                    format!("urls[{index}] must be a string"),
                ));
            };
            if text.chars().count() > MAX_URL_CHARS {
                return Err(ToolFailure::input(
                    "urls",
                    format!("urls[{index}] must be at most {MAX_URL_CHARS} characters"),
                ));
            }
            urls.push(text.to_string());
        }
        Ok(urls)
    }

    fn optional_extraction_rules(
        &self,
    ) -> Result<Vec<crate::extract::ExtractionRule>, ToolFailure> {
        let Some(value) = self.map.get("extraction_rules") else {
            return Ok(Vec::new());
        };
        if value.is_null() {
            return Ok(Vec::new());
        }
        let mut rules: Vec<crate::extract::ExtractionRule> = serde_json::from_value(value.clone())
            .map_err(|error| {
                ToolFailure::input(
                    "extraction_rules",
                    format!(
                        "extraction_rules must be an array of rules with name, selector, output (text or attribute), optional attribute, and mode (first or all): {error}"
                    ),
                )
            })?;
        for (index, rule) in rules.iter_mut().enumerate() {
            if rule.id.trim().is_empty() {
                rule.id = format!("rule-{}", index + 1);
            }
        }
        if rules.len() > crate::extract::MAX_RULES {
            return Err(ToolFailure::input(
                "extraction_rules",
                format!(
                    "extraction_rules supports at most {} rules (got {})",
                    crate::extract::MAX_RULES,
                    rules.len()
                ),
            ));
        }
        if let Err(errors) = crate::extract::CompiledRules::compile(&rules) {
            let message = errors
                .iter()
                .take(3)
                .map(|error| {
                    format!(
                        "rule {} field {}: {}",
                        error.index + 1,
                        error.field,
                        error.message
                    )
                })
                .collect::<Vec<_>>()
                .join("; ");
            return Err(ToolFailure::input(
                "extraction_rules",
                format!("extraction_rules are invalid: {message}"),
            ));
        }
        Ok(rules)
    }

    fn required_str(&self, key: &str, max_chars: usize) -> Result<String, ToolFailure> {
        let value = self
            .map
            .get(key)
            .ok_or_else(|| ToolFailure::input(key, format!("missing required argument: {key}")))?;
        let value = value
            .as_str()
            .ok_or_else(|| ToolFailure::input(key, format!("{key} must be a string")))?;
        if value.chars().count() > max_chars {
            return Err(ToolFailure::input(
                key,
                format!("{key} must be at most {max_chars} characters"),
            ));
        }
        Ok(value.to_string())
    }

    fn optional_paths(&self) -> Result<Option<Vec<String>>, ToolFailure> {
        let Some(value) = self.map.get("paths") else {
            return Ok(None);
        };
        if value.is_null() {
            return Ok(None);
        }
        let Some(array) = value.as_array() else {
            return Err(ToolFailure::input(
                "paths",
                "paths must be an array of request paths such as \"/\" or \"/pricing\"",
            ));
        };
        if array.len() > MAX_BOT_PATHS {
            return Err(ToolFailure::input(
                "paths",
                format!(
                    "paths supports at most {MAX_BOT_PATHS} paths (got {})",
                    array.len()
                ),
            ));
        }
        let mut paths = Vec::with_capacity(array.len());
        let mut total_chars = 0usize;
        for (index, item) in array.iter().enumerate() {
            let Some(text) = item.as_str() else {
                return Err(ToolFailure::input(
                    "paths",
                    format!("paths[{index}] must be a string"),
                ));
            };
            let trimmed = text.trim();
            if trimmed.is_empty() {
                return Err(ToolFailure::input(
                    "paths",
                    format!("paths[{index}] must not be empty"),
                ));
            }
            if trimmed.chars().count() > MAX_BOT_PATH_CHARS {
                return Err(ToolFailure::input(
                    "paths",
                    format!("paths[{index}] must be at most {MAX_BOT_PATH_CHARS} characters"),
                ));
            }
            if trimmed.chars().any(char::is_control) {
                return Err(ToolFailure::input(
                    "paths",
                    format!("paths[{index}] must not contain control characters"),
                ));
            }
            total_chars += trimmed.chars().count();
            if total_chars > MAX_BOT_PATHS_TOTAL_CHARS {
                return Err(ToolFailure::input(
                    "paths",
                    format!(
                        "paths total length must be at most {MAX_BOT_PATHS_TOTAL_CHARS} characters"
                    ),
                ));
            }
            paths.push(trimmed.to_string());
        }
        if paths.is_empty() {
            return Ok(None);
        }
        Ok(Some(paths))
    }

    fn optional_str(&self, key: &str, max_chars: usize) -> Result<Option<String>, ToolFailure> {
        match self.map.get(key) {
            None | Some(Value::Null) => Ok(None),
            Some(Value::String(value)) => {
                if value.chars().count() > max_chars {
                    return Err(ToolFailure::input(
                        key,
                        format!("{key} must be at most {max_chars} characters"),
                    ));
                }
                Ok(Some(value.clone()))
            }
            Some(_) => Err(ToolFailure::input(key, format!("{key} must be a string"))),
        }
    }
}

fn json_kind(value: &Value) -> &'static str {
    match value {
        Value::Null => "null",
        Value::Bool(_) => "boolean",
        Value::Number(_) => "non-integer number",
        Value::String(_) => "string",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
    }
}

#[derive(Serialize, Deserialize)]
struct CursorState {
    v: u8,
    k: String,
    l: usize,
    s: usize,
    c: Option<String>,
    /// Run id the cursor belongs to; a cursor is rejected with any other `run_id`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    r: Option<String>,
    /// Filter (for `list_findings`) or finding id (for `get_finding_evidence`) the cursor
    /// belongs to; a cursor is rejected with any other query scope.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    f: Option<String>,
}

fn decode_page_request(
    cursor: Option<String>,
    limit: Option<usize>,
    kind: &str,
    run_id: &str,
    scope: &str,
) -> Result<(usize, usize, Option<String>), ToolFailure> {
    let invalid = || ToolFailure::input("cursor", "cursor is invalid or expired");
    let Some(cursor) = cursor else {
        return Ok((limit.unwrap_or(DEFAULT_PAGE_ITEMS), 0, None));
    };
    let bytes = URL_SAFE_NO_PAD
        .decode(cursor.as_bytes())
        .map_err(|_| invalid())?;
    let state: CursorState = serde_json::from_slice(&bytes).map_err(|_| invalid())?;
    if state.v != CURSOR_VERSION || state.k != kind {
        return Err(invalid());
    }
    if state.l == 0 || state.l > MAX_PAGE_ITEMS || state.s > MAX_CURSOR_SKIP {
        return Err(invalid());
    }
    if let Some(desktop_cursor) = &state.c
        && (desktop_cursor.chars().count() > MAX_CURSOR_CHARS
            || desktop_cursor.chars().any(char::is_control))
    {
        return Err(invalid());
    }
    if state.r.as_deref() != Some(run_id) || state.f.as_deref() != Some(scope) {
        let scope_hint = match kind {
            "findings" => Some("the filter"),
            "evidence" => Some("the finding_id"),
            "links" => Some("findings_only"),
            _ => None,
        };
        let message = match scope_hint {
            Some(hint) => format!(
                "cursor does not belong to this run_id or {hint}; omit cursor to restart from the first page"
            ),
            None => {
                "cursor does not belong to this run_id; omit cursor to restart from the first page"
                    .to_string()
            }
        };
        return Err(ToolFailure::input("cursor", message));
    }
    Ok((limit.unwrap_or(state.l), state.s, state.c))
}

fn encode_cursor(state: &CursorState) -> Option<String> {
    let bytes = serde_json::to_vec(state).ok()?;
    Some(URL_SAFE_NO_PAD.encode(bytes))
}

struct PagePlan {
    kind: &'static str,
    limit: usize,
    skip: usize,
    page_cursor: Option<String>,
    desktop_next: Option<String>,
    available: usize,
    run_id: String,
    scope: String,
}

impl PagePlan {
    fn cursor_after(&self, kept: usize) -> Option<String> {
        let consumed = self.skip.saturating_add(kept);
        let (skip, desktop_cursor) = if consumed < self.available {
            (consumed, self.page_cursor.clone())
        } else if let Some(next) = &self.desktop_next {
            (0, Some(next.clone()))
        } else {
            return None;
        };
        encode_cursor(&CursorState {
            v: CURSOR_VERSION,
            k: self.kind.to_string(),
            l: self.limit,
            s: skip,
            c: desktop_cursor,
            r: Some(self.run_id.clone()),
            f: Some(self.scope.clone()),
        })
    }
}

fn bounded_page_result(tool: &str, mut data: Value, plan: PagePlan) -> Result<Value, ToolFailure> {
    let mut kept = data
        .get("items")
        .and_then(Value::as_array)
        .map_or(0, Vec::len);
    loop {
        let next = plan.cursor_after(kept);
        if let Some(object) = data.as_object_mut() {
            object.insert("returned".into(), Value::from(kept));
            object.insert("has_more".into(), Value::Bool(next.is_some()));
            object.insert(
                "next_cursor".into(),
                next.map_or(Value::Null, Value::String),
            );
        }
        let result = tool_success(tool, data.clone());
        let size = serde_json::to_vec(&result).map_or(usize::MAX, |bytes| bytes.len());
        if size <= MAX_TOOL_RESULT_BYTES {
            return Ok(data);
        }
        if kept == 0 {
            return Err(ToolFailure::Internal(
                "The response exceeded the size limit.".into(),
            ));
        }
        if let Some(items) = data.get_mut("items").and_then(Value::as_array_mut) {
            items.pop();
        }
        kept -= 1;
    }
}

fn tool_success(tool: &str, data: Value) -> Value {
    // Structured content is authoritative. Keep one backwards-compatible text block for clients
    // that only surface text, using the guide or report itself where that is the real payload.
    let text = match tool {
        "get_seo_skill" => seo_skills::tool_text(&data),
        "get_audit_report" => data
            .get("markdown")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string(),
        "export_agent_brief" => data
            .get("content")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string(),
        _ => data.to_string(),
    };
    json!({
        "content": [{"type": "text", "text": text}],
        "structuredContent": {
            "ok": true,
            "data": data,
        },
        "isError": false,
    })
}

fn tool_failure(error: &DesktopError) -> Value {
    let code = enum_json(&error.code);
    let message = safe_text(&error.message, MAX_MESSAGE_CHARS);
    tool_failure_envelope(code, message, None)
}

fn tool_input_failure(field: Option<String>, message: String) -> Value {
    let message = safe_text(&message, MAX_MESSAGE_CHARS);
    tool_failure_envelope(
        json!("invalid_params"),
        message,
        field.map(|field| safe_text(&field, MAX_FACT_LABEL_CHARS)),
    )
}

fn tool_failure_envelope(code: Value, message: String, field: Option<String>) -> Value {
    let code_text = code.as_str().unwrap_or("internal").to_string();
    let mut text = format!("{code_text}: {message}");
    let mut error = json!({
        "code": code,
        "message": message,
    });
    if let Some(field) = field {
        text.push_str(&format!(" (field: {field})"));
        error["field"] = Value::String(field);
    }
    json!({
        "content": [{
            "type": "text",
            "text": text,
        }],
        "structuredContent": {
            "ok": false,
            "error": error,
        },
        "isError": true,
    })
}

fn crawl_status_json(status: &CrawlStatus) -> Value {
    json!({
        "request_id": safe_id(&status.request_id),
        "state": enum_json(&status.state),
        "run_id": status.run_id.as_deref().map(safe_id),
        "site": safe_url_or_text(&status.site),
        "page_limit": status.page_limit,
        "captured_pages": status.captured_pages,
        "stop_reason": status.stop_reason.as_deref().map(|value| plain_text(value, MAX_MESSAGE_CHARS)),
    })
}

fn crawl_summary_json(summary: &CrawlSummary) -> Value {
    json!({
        "run_id": safe_id(&summary.run_id),
        "site": safe_url_or_text(&summary.site),
        "page_limit": summary.page_limit,
        "captured_pages": summary.counts.pages,
        "outcome": plain_text(&summary.outcome, MAX_MESSAGE_CHARS),
        "counts": counts_json(&summary.counts),
        "unique_counts": unique_counts_json(&summary.counts),
        "counts_note": "counts sums each finding's affected_urls per category (an aggregate or bot finding counts the URLs it implicates once, not its bot/file tally); unique_counts is the distinct affected URL count per category (overlapping findings counted once). captured_pages is the number of pages that returned an HTTP response. See each finding's affected/unit for its own count.",
        "coverage": {
            "incomplete": summary.coverage.incomplete,
            "status": if summary.coverage.incomplete { "partial" } else { "complete" },
            "notes": summary
                .coverage
                .notes
                .iter()
                .take(MAX_COVERAGE_NOTES)
                .map(|note| plain_text(note, MAX_MESSAGE_CHARS))
                .collect::<Vec<_>>(),
        },
        "findings": summary
            .findings
            .iter()
            .take(64)
            .map(|finding| json!({
                "id": safe_id(&format!("{}:{}", summary.run_id, finding.key)),
                "key": safe_id(&finding.key),
                "category": enum_json(&finding.category),
                "title": plain_text(&finding.title, MAX_TITLE_CHARS),
                "affected": finding.affected,
                "unit": plain_text(&finding.unit, 32),
                "affected_urls": finding.affected_urls,
                "priority": enum_json(&finding.priority),
            }))
            .collect::<Vec<_>>(),
        "started_utc": summary.started_utc.as_deref().map(|value| plain_text(value, 64)),
        "finished_utc": summary.finished_utc.as_deref().map(|value| plain_text(value, 64)),
        "stop_reason": summary.stop_reason.as_deref().map(|value| plain_text(value, MAX_MESSAGE_CHARS)),
        "capture": plain_text(&summary.capture, 16),
        "accessibility_checked": summary.accessibility_checked,
        "external_links_checked": summary.external_links_checked,
        "depth": summary.depth,
        "use_sitemaps": summary.use_sitemaps,
        "url_list_mode": summary.url_list_mode,
        "submitted_urls": summary.submitted_urls,
        "extraction_rules": summary.extraction_rules.iter().take(20).map(|name| plain_text(name, 80)).collect::<Vec<_>>(),
        "ai_readiness": summary.ai_readiness.as_ref().map(ai_readiness_json),
    })
}

fn ai_readiness_json(summary: &crate::desktop_mcp::AiReadinessSummary) -> Value {
    json!({
        "robots_matrix": summary.robots_matrix.as_ref().map(|matrix| json!({
            "paths": matrix.paths.iter().take(MAX_BOT_PATHS).map(|path| plain_text(path, MAX_BOT_PATH_CHARS)).collect::<Vec<_>>(),
            "search_and_answers_blocked": matrix.search_and_answers_blocked.iter().take(32).map(|bot| plain_text(bot, 80)).collect::<Vec<_>>(),
            "user_fetch_blocked": matrix.user_fetch_blocked.iter().take(32).map(|bot| plain_text(bot, 80)).collect::<Vec<_>>(),
            "model_training_blocked": matrix.model_training_blocked.iter().take(32).map(|bot| plain_text(bot, 80)).collect::<Vec<_>>(),
            "truncated": matrix.truncated,
        })),
        "pages_scanned": summary.pages_scanned,
        "pages_partial": summary.pages_partial,
        "snippet_blocked_pages": summary.snippet_blocked_pages,
        "copilot_limited_pages": summary.copilot_limited_pages,
        "hidden_injection_pages": summary.hidden_injection_pages,
        "hidden_injection_findings": summary.hidden_injection_findings,
        "dom_diff_pages": summary.dom_diff_pages,
        "dom_diff_changed_pages": summary.dom_diff_changed_pages,
        "coverage_notes": summary
            .coverage_notes
            .iter()
            .take(MAX_COVERAGE_NOTES)
            .map(|note| plain_text(note, MAX_MESSAGE_CHARS))
            .collect::<Vec<_>>(),
    })
}

fn bot_access_report_json(report: &crate::desktop_mcp::BotAccessReport) -> Value {
    json!({
        "source": plain_text(&report.source, 32),
        "run_id": report.run_id.as_deref().map(safe_id),
        "site": report.site.as_deref().map(safe_url_or_text),
        "path_source": plain_text(&report.path_source, 32),
        "paths": report.paths.iter().take(MAX_BOT_PATHS).map(|path| plain_text(path, MAX_BOT_PATH_CHARS)).collect::<Vec<_>>(),
        "robots_bytes": report.robots_bytes,
        "truncated": report.truncated,
        "summary": {
            "total_bots": report.summary.total_bots,
            "blocked_bots": report.summary.blocked_bots,
            "fully_blocked_bots": report.summary.fully_blocked_bots,
            "search_and_answers_total": report.summary.search_and_answers_total,
            "search_and_answers_blocked": report.summary.search_and_answers_blocked,
            "user_fetch_total": report.summary.user_fetch_total,
            "user_fetch_blocked": report.summary.user_fetch_blocked,
            "model_training_total": report.summary.model_training_total,
            "model_training_blocked": report.summary.model_training_blocked,
        },
        "bots": report.bots.iter().take(64).map(bot_access_bot_json).collect::<Vec<_>>(),
        "snippets": report.snippets.iter().take(16).map(|snippet| json!({
            "id": safe_id(&snippet.id),
            "title": plain_text(&snippet.title, MAX_TITLE_CHARS),
            "already_in_place": snippet.already_in_place,
            "text": plain_text(&snippet.text, 2000),
            "note": plain_text(&snippet.note, MAX_MESSAGE_CHARS),
        })).collect::<Vec<_>>(),
        "caveats": report.caveats.iter().take(8).map(|caveat| plain_text(caveat, MAX_MESSAGE_CHARS)).collect::<Vec<_>>(),
        "next": "Each bot lists blocked_paths, allowed_paths, and the deciding robots.txt rule (kind, pattern, line, user-agent group, basis) that decided its tested paths. Blocking model-training or user-fetch bots is often intentional; only robots.txt rules on the tested paths are evaluated. Re-crawl after editing robots.txt to confirm.",
    })
}

fn bot_access_rule_json(rule: &crate::desktop_mcp::BotAccessRule) -> Value {
    json!({
        "kind": plain_text(&rule.kind, 32),
        "pattern": plain_text(&rule.pattern, 512),
        "rule_line": rule.rule_line,
        "user_agent": plain_text(&rule.user_agent, 80),
        "user_agent_line": rule.user_agent_line,
        "basis": plain_text(&rule.basis, 32),
        "paths": rule.paths.iter().take(MAX_BOT_PATHS).map(|path| plain_text(path, MAX_BOT_PATH_CHARS)).collect::<Vec<_>>(),
    })
}

fn bot_access_bot_json(bot: &crate::desktop_mcp::BotAccessBot) -> Value {
    json!({
        "agent": plain_text(&bot.agent, 80),
        "vendor": plain_text(&bot.vendor, 80),
        "group": plain_text(&bot.group, 32),
        "group_label": plain_text(&bot.group_label, 64),
        "summary": plain_text(&bot.summary, 320),
        "blocked_paths": bot.blocked_paths.iter().take(MAX_BOT_PATHS).map(|path| plain_text(path, MAX_BOT_PATH_CHARS)).collect::<Vec<_>>(),
        "allowed_paths": bot.allowed_paths.iter().take(MAX_BOT_PATHS).map(|path| plain_text(path, MAX_BOT_PATH_CHARS)).collect::<Vec<_>>(),
        "blocked_rules": bot.blocked_rules.iter().take(32).map(bot_access_rule_json).collect::<Vec<_>>(),
        "allow_rules": bot.allow_rules.iter().take(32).map(bot_access_rule_json).collect::<Vec<_>>(),
    })
}

fn counts_json(counts: &OverviewCounts) -> Value {
    json!({
        "response": counts.response,
        "indexing": counts.indexing,
        "titles": counts.titles,
        "meta_descriptions": counts.meta_descriptions,
        "h1": counts.h1,
        "canonicals": counts.canonicals,
        "images": counts.images,
        "links": counts.links,
        "sitemaps": counts.sitemaps,
        "accessibility": counts.accessibility,
        "structured_data": counts.structured_data,
        "content": counts.content,
    })
}

fn unique_counts_json(counts: &OverviewCounts) -> Value {
    json!({
        "response": counts.response_unique,
        "indexing": counts.indexing_unique,
        "titles": counts.titles_unique,
        "meta_descriptions": counts.meta_descriptions_unique,
        "h1": counts.h1_unique,
        "canonicals": counts.canonicals_unique,
        "images": counts.images_unique,
        "links": counts.links_unique,
        "sitemaps": counts.sitemaps_unique,
        "accessibility": counts.accessibility_unique,
        "structured_data": counts.structured_data_unique,
        "content": counts.content_unique,
    })
}

fn finding_json(finding: &FindingSummary) -> Value {
    json!({
        "id": safe_id(&finding.id),
        "category": enum_json(&finding.category),
        "url": safe_url(&finding.url),
        "title": finding.title.as_deref().map(|title| plain_text(title, MAX_TITLE_CHARS)),
        "summary": plain_text(&finding.summary, MAX_SUMMARY_CHARS),
        "affected": finding.affected,
        "unit": plain_text(&finding.unit, 32),
        "affected_urls": finding.affected_urls,
        "priority": enum_json(&finding.priority),
        "fix_steps": finding
            .fix_steps
            .iter()
            .take(8)
            .map(|step| plain_text(step, MAX_FACT_VALUE_CHARS))
            .collect::<Vec<_>>(),
        "evidence_mode": enum_json(&finding.evidence_mode),
    })
}

fn next_action_json(item: &NextAction) -> Value {
    json!({
        "rank": item.rank,
        "finding_id": safe_id(&item.finding_id),
        "key": safe_id(&item.key),
        "category": enum_json(&item.category),
        "title": plain_text(&item.title, MAX_TITLE_CHARS),
        "priority": enum_json(&item.priority),
        "affected": item.affected,
        "unit": plain_text(&item.unit, 32),
        "affected_urls": item.affected_urls,
        "affected_text": plain_text(&item.affected_text, 128),
        "evidence_mode": enum_json(&item.evidence_mode),
        "why": plain_text(&item.why, MAX_SUMMARY_CHARS),
        "next_step": plain_text(&item.next_step, MAX_FACT_VALUE_CHARS),
        "url": safe_url(&item.url),
        "site_wide": item.site_wide,
    })
}

fn coverage_gap_json(gap: &CoverageGap) -> Value {
    json!({
        "label": plain_text(&gap.label, 120),
        "state": enum_json(&gap.state),
        "detail": plain_text(&gap.detail, MAX_MESSAGE_CHARS),
    })
}

fn evidence_json(evidence: &UrlEvidence) -> Value {
    json!({
        "url": safe_url(&evidence.url),
        "facts": evidence
            .facts
            .iter()
            .take(MAX_FACTS_PER_URL)
            .map(fact_json)
            .collect::<Vec<_>>(),
    })
}

fn fact_json(fact: &EvidenceFact) -> Value {
    let label = plain_text(&fact.label, MAX_FACT_LABEL_CHARS);
    let value = if label_is_sensitive(&fact.label) {
        "[redacted: credential]".to_string()
    } else {
        plain_text(&fact.value, MAX_FACT_VALUE_CHARS)
    };
    json!({ "label": label, "value": value })
}

fn page_extraction_json(extraction: &crate::desktop_mcp::PageExtraction) -> Value {
    json!({
        "rule_id": safe_id(&extraction.rule_id),
        "name": plain_text(&extraction.name, MAX_FACT_LABEL_CHARS),
        "state": plain_text(&extraction.state, 64),
        "values": extraction.values.iter().take(100).map(|value| plain_text(value, MAX_FACT_VALUE_CHARS)).collect::<Vec<_>>(),
        "limited": extraction.limited,
    })
}

fn page_info_json(page: &crate::desktop_mcp::PageInfo) -> Value {
    json!({
        "url": safe_url(&page.url),
        "status": page.status,
        "content_type": plain_text(&page.content_type, 128),
        "title": plain_text(&page.title, MAX_TITLE_CHARS),
        "meta_description": plain_text(&page.meta_description, MAX_SUMMARY_CHARS),
        "h1s": page.h1s.iter().take(32).map(|h1| plain_text(h1, MAX_FACT_VALUE_CHARS)).collect::<Vec<_>>(),
        "h1_count": page.h1_count,
        "canonical": safe_url(&page.canonical),
        "words": page.words,
        "depth": page.depth,
        "indexability": plain_text(&page.indexability, 64),
        "og_title": plain_text(&page.og_title, MAX_TITLE_CHARS),
        "og_description": plain_text(&page.og_description, MAX_SUMMARY_CHARS),
        "og_image": safe_url(&page.og_image),
        "html_lang": plain_text(&page.html_lang, 64),
        "images": page.images,
        "images_missing_alt": page.images_missing_alt,
        "error": plain_text(&page.error, MAX_MESSAGE_CHARS),
        "in_sitemap": page.in_sitemap,
        "extraction": page.extraction.iter().take(20).map(page_extraction_json).collect::<Vec<_>>(),
        "accessibility_state": plain_text(&page.accessibility_state, 64),
        "accessibility_violations": page.accessibility_violations,
        "accessibility_needs_review": page.accessibility_needs_review,
        "ai_snippet_state": plain_text(&page.ai_snippet_state, 32),
        "ai_injection_state": plain_text(&page.ai_injection_state, 32),
        "ai_snippet_blocked": page.ai_snippet_blocked,
        "ai_copilot_limited": page.ai_copilot_limited,
        "ai_hidden_injection_findings": page.ai_hidden_injection_findings,
        "ai_dom_diff": plain_text(&page.ai_dom_diff, MAX_FACT_VALUE_CHARS),
    })
}

fn link_info_json(link: &crate::desktop_mcp::LinkInfo) -> Value {
    json!({
        "source_url": safe_url(&link.source_url),
        "raw_href": plain_text(&link.raw_href, MAX_URL_CHARS),
        "resolved_url": safe_url(&link.resolved_url),
        "anchor": plain_text(&link.anchor, MAX_TITLE_CHARS),
        "fragment": plain_text(&link.fragment, MAX_ID_CHARS),
        "stage": plain_text(&link.stage, 32),
        "state": plain_text(&link.state, 32),
        "reason": plain_text(&link.reason, MAX_MESSAGE_CHARS),
        "status": link.status,
        "final_url": safe_url(&link.final_url),
        "redirect_chain": link.redirect_chain.iter().take(10).map(|url| safe_url(url)).collect::<Vec<_>>(),
        "skip_reason": plain_text(&link.skip_reason, MAX_MESSAGE_CHARS),
        "is_finding": link.is_finding,
        "is_incomplete": link.is_incomplete,
    })
}

fn compare_finding_json(finding: &crate::desktop_mcp::CompareFinding) -> Value {
    json!({
        "key": safe_id(&finding.key),
        "category": enum_json(&finding.category),
        "title": plain_text(&finding.title, MAX_TITLE_CHARS),
        "priority": enum_json(&finding.priority),
        "affected": finding.affected,
        "unit": plain_text(&finding.unit, 32),
        "affected_urls": finding.affected_urls,
    })
}

fn comparison_json(comparison: &crate::desktop_mcp::RunComparison) -> Value {
    json!({
        "baseline_run_id": safe_id(&comparison.baseline_run_id),
        "current_run_id": safe_id(&comparison.current_run_id),
        "baseline_site": safe_url_or_text(&comparison.baseline_site),
        "current_site": safe_url_or_text(&comparison.current_site),
        "sites_match": comparison.sites_match,
        "baseline_outcome": plain_text(&comparison.baseline_outcome, MAX_MESSAGE_CHARS),
        "current_outcome": plain_text(&comparison.current_outcome, MAX_MESSAGE_CHARS),
        "baseline_captured_pages": comparison.baseline_captured_pages,
        "current_captured_pages": comparison.current_captured_pages,
        "page_delta": comparison.page_delta,
        "baseline_findings": comparison.baseline_findings,
        "current_findings": comparison.current_findings,
        "finding_delta": comparison.finding_delta,
        "coverage": {
            "baseline_incomplete": comparison.coverage.baseline_incomplete,
            "current_incomplete": comparison.coverage.current_incomplete,
            "baseline_notes": comparison.coverage.baseline_notes.iter().take(MAX_COVERAGE_NOTES).map(|note| plain_text(note, MAX_MESSAGE_CHARS)).collect::<Vec<_>>(),
            "current_notes": comparison.coverage.current_notes.iter().take(MAX_COVERAGE_NOTES).map(|note| plain_text(note, MAX_MESSAGE_CHARS)).collect::<Vec<_>>(),
            "baseline_page_limit": comparison.coverage.baseline_page_limit,
            "current_page_limit": comparison.coverage.current_page_limit,
        },
        "added": comparison.added.iter().map(compare_finding_json).collect::<Vec<_>>(),
        "removed": comparison.removed.iter().map(compare_finding_json).collect::<Vec<_>>(),
        "changed": comparison.changed.iter().map(|finding| json!({
            "key": safe_id(&finding.key),
            "category": enum_json(&finding.category),
            "title": plain_text(&finding.title, MAX_TITLE_CHARS),
            "priority": enum_json(&finding.priority),
            "baseline_affected": finding.baseline_affected,
            "current_affected": finding.current_affected,
            "baseline_affected_urls": finding.baseline_affected_urls,
            "current_affected_urls": finding.current_affected_urls,
            "added_urls": finding.added_urls.iter().map(|url| safe_url(url)).collect::<Vec<_>>(),
            "removed_urls": finding.removed_urls.iter().map(|url| safe_url(url)).collect::<Vec<_>>(),
            "added_urls_total": finding.added_urls_total,
            "removed_urls_total": finding.removed_urls_total,
        })).collect::<Vec<_>>(),
        "unchanged": comparison.unchanged,
        "warning": comparison.warning.as_deref().map(|value| plain_text(value, MAX_MESSAGE_CHARS)),
        "next": "Use unaffected findings as unchanged; added_urls/removed_urls list up to 25 each (see *_total for full counts) and are URL-set differences between the retained evidence for each finding key. Check warning and coverage: different sites, different options, or partial coverage can change findings without a site change.",
    })
}

fn export_status_json(status: &ExportStatus) -> Value {
    json!({
        "request_id": safe_id(&status.request_id),
        "run_id": safe_id(&status.run_id),
        "format": enum_json(&status.format),
        "state": enum_json(&status.state),
        "message": status.message.as_deref().map(|message| plain_text(message, MAX_MESSAGE_CHARS)),
    })
}

fn enum_json<T: Serialize>(value: &T) -> Value {
    serde_json::to_value(value).unwrap_or(Value::Null)
}

fn safe_id(value: &str) -> String {
    plain_text(value, MAX_ID_CHARS)
}

fn safe_url_or_text(value: &str) -> String {
    if value.contains("://") {
        safe_url(value)
    } else {
        plain_text(value, MAX_URL_CHARS)
    }
}

fn safe_url(value: &str) -> String {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    if contains_html_markup(trimmed) || looks_like_credential(trimmed) {
        return "[redacted]".into();
    }
    if trimmed.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return "[redacted: invalid url]".into();
    }
    let Some((scheme, rest)) = trimmed.split_once("://") else {
        return clean_text(trimmed, MAX_URL_CHARS);
    };
    let scheme_lower = scheme.to_ascii_lowercase();
    if scheme_lower != "http" && scheme_lower != "https" {
        return "[redacted: unsupported url]".into();
    }
    let (authority, suffix) = match rest.find(['/', '?', '#']) {
        Some(index) => (&rest[..index], &rest[index..]),
        None => (rest, ""),
    };
    let authority = match authority.rsplit_once('@') {
        Some((_, host)) => host,
        None => authority,
    };
    let suffix = redact_query(suffix);
    clean_text(&format!("{scheme}://{authority}{suffix}"), MAX_URL_CHARS)
}

fn redact_query(suffix: &str) -> String {
    let Some(query_start) = suffix.find('?') else {
        return suffix.to_string();
    };
    let (prefix, query_and_fragment) = suffix.split_at(query_start + 1);
    let (query, fragment) = match query_and_fragment.find('#') {
        Some(index) => (&query_and_fragment[..index], &query_and_fragment[index..]),
        None => (query_and_fragment, ""),
    };
    let query = query
        .split('&')
        .map(|pair| {
            let (key, _) = match pair.split_once('=') {
                Some(parts) => parts,
                None => (pair, ""),
            };
            if is_sensitive_query_key(key) {
                format!("{key}=[redacted]")
            } else {
                pair.to_string()
            }
        })
        .collect::<Vec<_>>()
        .join("&");
    format!("{prefix}{query}{fragment}")
}

fn is_sensitive_query_key(key: &str) -> bool {
    let key = key.to_ascii_lowercase();
    [
        "token",
        "access_token",
        "refresh_token",
        "api_key",
        "apikey",
        "secret",
        "client_secret",
        "password",
        "passwd",
        "sig",
        "signature",
        "auth",
        "session",
        "sessionid",
        "cookie",
        "key",
    ]
    .iter()
    .any(|marker| key.contains(marker))
}

fn label_is_sensitive(label: &str) -> bool {
    let label = label.to_ascii_lowercase();
    [
        "cookie",
        "authorization",
        "auth header",
        "credential",
        "password",
        "secret",
        "access token",
        "refresh token",
        "auth token",
        "session token",
        "api token",
        "bearer token",
        "csrf token",
        "id token",
        "token=",
        "api key",
        "apikey",
        "private key",
    ]
    .iter()
    .any(|marker| label.contains(marker))
}

fn looks_like_credential(value: &str) -> bool {
    let value = value.to_ascii_lowercase();
    [
        "set-cookie:",
        "cookie:",
        "authorization:",
        "proxy-authorization:",
        "bearer ",
        "password=",
        "passwd=",
        "secret=",
        "api_key=",
        "apikey=",
        "access_token=",
        "refresh_token=",
        "token=",
        "client_secret=",
        "-----begin ",
    ]
    .iter()
    .any(|marker| value.contains(marker))
}

fn contains_html_markup(value: &str) -> bool {
    let bytes = value.as_bytes();
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'<' {
            let mut next = index + 1;
            if next < bytes.len() && matches!(bytes[next], b'/' | b'!' | b'?') {
                next += 1;
            }
            if next < bytes.len() && bytes[next].is_ascii_alphabetic() {
                let tail = &value[next..];
                if tail.find('>').is_some() {
                    return true;
                }
            }
        }
        index += 1;
    }
    false
}

fn safe_text(value: &str, max_chars: usize) -> String {
    if contains_html_markup(value) {
        return "[redacted: html]".into();
    }
    if looks_like_credential(value) {
        return "[redacted: credential]".into();
    }
    clean_text(value, max_chars)
}

fn escape_html_markup(value: &str) -> String {
    let mut output = String::with_capacity(value.len() + 16);
    for character in value.chars() {
        match character {
            '<' => output.push_str("&lt;"),
            '>' => output.push_str("&gt;"),
            other => output.push(other),
        }
    }
    output
}

/// Plain text for structured tool data. Credentials are still redacted, but tag-like prose
/// such as `<h1>` or `<lastmod>` is escaped instead of replacing the whole string with
/// `[redacted: html]`, so advice, findings, and evidence stay readable to agents.
fn plain_text(value: &str, max_chars: usize) -> String {
    if looks_like_credential(value) {
        return "[redacted: credential]".into();
    }
    if contains_html_markup(value) {
        return clean_text(&escape_html_markup(value), max_chars);
    }
    clean_text(value, max_chars)
}

fn clean_text(value: &str, max_chars: usize) -> String {
    if max_chars == 0 {
        return String::new();
    }
    let truncated = value.chars().count() > max_chars;
    let limit = if truncated {
        max_chars.saturating_sub(1)
    } else {
        max_chars
    };
    let mut output = String::with_capacity(value.len().min(max_chars.saturating_mul(4)));
    for character in value.chars().take(limit) {
        if character.is_control() {
            output.push(' ');
        } else {
            output.push(character);
        }
    }
    if truncated {
        output.push('…');
    }
    output
}

fn response_id(object: &Map<String, Value>) -> Value {
    match object.get("id") {
        Some(Value::String(_) | Value::Number(_) | Value::Null) | None => {
            object.get("id").cloned().unwrap_or(Value::Null)
        }
        Some(_) => Value::Null,
    }
}

fn write_result<W: Write>(writer: &mut W, id: Value, result: Value) -> io::Result<()> {
    write_message(
        writer,
        json!({
            "jsonrpc": "2.0",
            "id": id,
            "result": result,
        }),
    )
}

fn write_error<W: Write>(
    writer: &mut W,
    id: Value,
    code: i64,
    message: &'static str,
    data: Option<Value>,
) -> io::Result<()> {
    let mut error = Map::new();
    error.insert("code".into(), Value::from(code));
    error.insert("message".into(), Value::String(message.into()));
    if let Some(data) = data {
        error.insert("data".into(), data);
    }
    write_message(
        writer,
        json!({
            "jsonrpc": "2.0",
            "id": id,
            "error": Value::Object(error),
        }),
    )
}

fn write_message<W: Write>(writer: &mut W, message: Value) -> io::Result<()> {
    let bytes = serde_json::to_vec(&message)
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
    writer.write_all(&bytes)?;
    writer.write_all(b"\n")?;
    writer.flush()
}

fn log<W: Write>(diagnostics: &mut W, message: &str) {
    let _ = writeln!(diagnostics, "calmtoad-mcp: {message}");
}

enum ReadOutcome {
    Eof,
    TooLong,
    Line(Vec<u8>),
}

fn read_line_bounded<R: BufRead>(reader: &mut R, max: usize) -> io::Result<ReadOutcome> {
    let mut output = Vec::new();
    let mut too_long = false;
    loop {
        let mut consumed = 0;
        let mut saw_newline = false;
        let mut saw_eof = false;
        {
            let available = reader.fill_buf()?;
            if available.is_empty() {
                saw_eof = true;
            } else if let Some(position) = available.iter().position(|byte| *byte == b'\n') {
                if !too_long {
                    if output.len() + position > max {
                        too_long = true;
                        output.clear();
                    } else {
                        output.extend_from_slice(&available[..position]);
                    }
                }
                consumed = position + 1;
                saw_newline = true;
            } else {
                if !too_long {
                    if output.len() + available.len() > max {
                        too_long = true;
                        output.clear();
                    } else {
                        output.extend_from_slice(available);
                    }
                }
                consumed = available.len();
            }
        }
        if saw_eof {
            return if too_long {
                Ok(ReadOutcome::TooLong)
            } else if output.is_empty() {
                Ok(ReadOutcome::Eof)
            } else {
                Ok(ReadOutcome::Line(output))
            };
        }
        if consumed > 0 {
            reader.consume(consumed);
        }
        if saw_newline {
            return if too_long {
                Ok(ReadOutcome::TooLong)
            } else {
                Ok(ReadOutcome::Line(output))
            };
        }
    }
}

fn trim_line_ending(mut bytes: Vec<u8>) -> Vec<u8> {
    while bytes.last().is_some_and(|byte| *byte == b'\r') {
        bytes.pop();
    }
    bytes
}

fn schema_str() -> Value {
    json!({ "type": "string" })
}

fn schema_nullable_str() -> Value {
    json!({ "type": ["string", "null"] })
}

fn schema_uint() -> Value {
    json!({ "type": "integer", "minimum": 0 })
}

fn schema_bool() -> Value {
    json!({ "type": "boolean" })
}

fn schema_object(properties: Value, required: &[&str]) -> Value {
    json!({
        "type": "object",
        "properties": properties,
        "required": required,
    })
}

fn schema_array(items: Value) -> Value {
    json!({ "type": "array", "items": items })
}

fn schema_finding_count() -> Value {
    schema_object(
        json!({
            "id": schema_str(),
            "key": schema_str(),
            "category": schema_str(),
            "title": schema_str(),
            "affected": schema_uint(),
            "unit": schema_str(),
            "affected_urls": schema_uint(),
            "priority": { "type": "string", "enum": ["fix_first", "fix_next", "polish"] },
        }),
        &[
            "id",
            "key",
            "category",
            "title",
            "affected",
            "unit",
            "affected_urls",
            "priority",
        ],
    )
}

fn schema_finding() -> Value {
    schema_object(
        json!({
            "id": schema_str(),
            "category": schema_str(),
            "url": schema_str(),
            "title": schema_nullable_str(),
            "summary": schema_str(),
            "affected": schema_uint(),
            "unit": schema_str(),
            "affected_urls": schema_uint(),
            "priority": { "type": "string", "enum": ["fix_first", "fix_next", "polish"] },
            "fix_steps": schema_array(schema_str()),
            "evidence_mode": { "type": "string", "enum": ["urls", "summary_only"] },
        }),
        &[
            "id",
            "category",
            "url",
            "summary",
            "affected",
            "unit",
            "affected_urls",
            "priority",
            "fix_steps",
            "evidence_mode",
        ],
    )
}

fn schema_next_action() -> Value {
    schema_object(
        json!({
            "rank": schema_uint(),
            "finding_id": schema_str(),
            "key": schema_str(),
            "category": schema_str(),
            "title": schema_str(),
            "priority": { "type": "string", "enum": ["fix_first", "fix_next", "polish"] },
            "affected": schema_uint(),
            "unit": schema_str(),
            "affected_urls": schema_uint(),
            "affected_text": schema_str(),
            "evidence_mode": { "type": "string", "enum": ["urls", "summary_only"] },
            "why": schema_str(),
            "next_step": schema_str(),
            "url": schema_str(),
            "site_wide": schema_bool(),
        }),
        &[
            "rank",
            "finding_id",
            "key",
            "category",
            "title",
            "priority",
            "affected",
            "unit",
            "affected_urls",
            "affected_text",
            "evidence_mode",
            "why",
            "next_step",
            "url",
            "site_wide",
        ],
    )
}

fn schema_coverage_gap() -> Value {
    schema_object(
        json!({
            "label": schema_str(),
            "state": { "type": "string", "enum": ["not_run", "incomplete"] },
            "detail": schema_str(),
        }),
        &["label", "state", "detail"],
    )
}

fn schema_fact() -> Value {
    schema_object(
        json!({ "label": schema_str(), "value": schema_str() }),
        &["label", "value"],
    )
}

fn schema_evidence_item() -> Value {
    schema_object(
        json!({ "url": schema_str(), "facts": schema_array(schema_fact()) }),
        &["url", "facts"],
    )
}

fn schema_status() -> Value {
    schema_object(
        json!({
            "request_id": schema_str(),
            "state": { "type": "string", "enum": ["pending_approval", "declined", "expired", "running", "completed", "stopped", "failed"] },
            "run_id": schema_nullable_str(),
            "site": schema_str(),
            "page_limit": schema_uint(),
            "captured_pages": schema_uint(),
            "stop_reason": schema_nullable_str(),
        }),
        &[
            "request_id",
            "state",
            "site",
            "page_limit",
            "captured_pages",
        ],
    )
}

fn schema_run_info() -> Value {
    schema_object(
        json!({
            "run_id": schema_str(),
            "site": schema_str(),
            "outcome": schema_str(),
            "page_limit": schema_uint(),
            "captured_pages": schema_uint(),
            "findings_count": schema_uint(),
            "affected_urls": schema_uint(),
            "fix_first": schema_uint(),
            "fix_next": schema_uint(),
            "polish": schema_uint(),
            "is_current": schema_bool(),
            "started_utc": schema_nullable_str(),
            "finished_utc": schema_nullable_str(),
            "stop_reason": schema_nullable_str(),
            "capture": schema_str(),
            "accessibility_checked": schema_bool(),
            "external_links_checked": schema_bool(),
        }),
        &[
            "run_id",
            "site",
            "outcome",
            "page_limit",
            "captured_pages",
            "findings_count",
            "is_current",
        ],
    )
}

fn schema_export_status() -> Value {
    schema_object(
        json!({
            "request_id": schema_str(),
            "run_id": schema_str(),
            "format": { "type": "string", "enum": ["csv", "html"] },
            "state": { "type": "string", "enum": ["preparing", "awaiting_destination", "writing", "completed", "cancelled", "failed"] },
            "message": schema_nullable_str(),
        }),
        &["request_id", "run_id", "format", "state"],
    )
}

fn schema_page_info() -> Value {
    schema_object(
        json!({
            "url": schema_str(),
            "status": schema_uint(),
            "content_type": schema_str(),
            "title": schema_str(),
            "meta_description": schema_str(),
            "h1s": schema_array(schema_str()),
            "h1_count": schema_uint(),
            "canonical": schema_str(),
            "words": schema_uint(),
            "depth": schema_uint(),
            "indexability": schema_str(),
            "og_title": schema_str(),
            "og_description": schema_str(),
            "og_image": schema_str(),
            "html_lang": schema_str(),
            "images": schema_uint(),
            "images_missing_alt": schema_uint(),
            "error": schema_str(),
            "in_sitemap": schema_bool(),
            "extraction": schema_array(schema_object(
                json!({
                    "rule_id": schema_str(),
                    "name": schema_str(),
                    "state": schema_str(),
                    "values": schema_array(schema_str()),
                    "limited": schema_bool(),
                }),
                &["rule_id", "state", "values"],
            )),
            "accessibility_state": schema_str(),
            "accessibility_violations": schema_uint(),
            "accessibility_needs_review": schema_uint(),
            "ai_snippet_state": schema_str(),
            "ai_injection_state": schema_str(),
            "ai_snippet_blocked": schema_bool(),
            "ai_copilot_limited": schema_bool(),
            "ai_hidden_injection_findings": schema_uint(),
            "ai_dom_diff": schema_str(),
        }),
        &[
            "url",
            "status",
            "content_type",
            "title",
            "canonical",
            "words",
            "depth",
            "indexability",
        ],
    )
}

fn schema_link_info() -> Value {
    schema_object(
        json!({
            "source_url": schema_str(),
            "raw_href": schema_str(),
            "resolved_url": schema_str(),
            "anchor": schema_str(),
            "fragment": schema_str(),
            "stage": schema_str(),
            "state": schema_str(),
            "reason": schema_str(),
            "status": { "type": ["integer", "null"] },
            "final_url": schema_str(),
            "redirect_chain": schema_array(schema_str()),
            "skip_reason": schema_str(),
            "is_finding": schema_bool(),
            "is_incomplete": schema_bool(),
        }),
        &[
            "source_url",
            "raw_href",
            "resolved_url",
            "anchor",
            "state",
            "is_finding",
            "is_incomplete",
        ],
    )
}

fn schema_compare_finding() -> Value {
    schema_object(
        json!({
            "key": schema_str(),
            "category": schema_str(),
            "title": schema_str(),
            "priority": schema_str(),
            "affected": schema_uint(),
            "unit": schema_str(),
            "affected_urls": schema_uint(),
        }),
        &[
            "key",
            "category",
            "title",
            "priority",
            "affected",
            "unit",
            "affected_urls",
        ],
    )
}

fn schema_comparison() -> Value {
    schema_object(
        json!({
            "baseline_run_id": schema_str(),
            "current_run_id": schema_str(),
            "baseline_site": schema_str(),
            "current_site": schema_str(),
            "sites_match": schema_bool(),
            "baseline_outcome": schema_str(),
            "current_outcome": schema_str(),
            "baseline_captured_pages": schema_uint(),
            "current_captured_pages": schema_uint(),
            "page_delta": { "type": "integer" },
            "baseline_findings": schema_uint(),
            "current_findings": schema_uint(),
            "finding_delta": { "type": "integer" },
            "coverage": schema_object(
                json!({
                    "baseline_incomplete": schema_bool(),
                    "current_incomplete": schema_bool(),
                    "baseline_notes": schema_array(schema_str()),
                    "current_notes": schema_array(schema_str()),
                    "baseline_page_limit": schema_uint(),
                    "current_page_limit": schema_uint(),
                }),
                &["baseline_incomplete", "current_incomplete"],
            ),
            "added": schema_array(schema_compare_finding()),
            "removed": schema_array(schema_compare_finding()),
            "changed": schema_array(schema_object(
                json!({
                    "key": schema_str(),
                    "category": schema_str(),
                    "title": schema_str(),
                    "priority": schema_str(),
                    "baseline_affected": schema_uint(),
                    "current_affected": schema_uint(),
                    "baseline_affected_urls": schema_uint(),
                    "current_affected_urls": schema_uint(),
                    "added_urls": schema_array(schema_str()),
                    "removed_urls": schema_array(schema_str()),
                    "added_urls_total": schema_uint(),
                    "removed_urls_total": schema_uint(),
                }),
                &["key", "baseline_affected", "current_affected", "added_urls_total", "removed_urls_total"],
            )),
            "unchanged": schema_uint(),
            "warning": schema_nullable_str(),
            "next": schema_str(),
        }),
        &[
            "baseline_run_id",
            "current_run_id",
            "sites_match",
            "page_delta",
            "finding_delta",
            "added",
            "removed",
            "changed",
            "unchanged",
        ],
    )
}

pub(super) fn tool_output_schema_for(data: Value) -> Value {
    json!({
        "type": "object",
        "properties": {
            "ok": { "type": "boolean" },
            "data": data,
            "error": {
                "type": "object",
                "properties": {
                    "code": {
                        "type": "string",
                        "enum": [
                            "invalid_params",
                            "invalid_request",
                            "unsupported_version",
                            "unauthenticated",
                            "disconnected",
                            "app_unavailable",
                            "app_not_running",
                            "mcp_disabled",
                            "busy",
                            "declined",
                            "expired",
                            "stale_run",
                            "not_found",
                            "unsupported",
                            "internal",
                        ],
                    },
                    "message": { "type": "string" },
                    "field": { "type": "string" },
                },
                "required": ["code", "message"],
            },
        },
        "required": ["ok"],
        "additionalProperties": false,
    })
}

fn tool_definitions() -> Vec<Value> {
    let summary_data = schema_object(
        json!({
            "summary": schema_object(
                json!({
                    "run_id": schema_str(),
                    "site": schema_str(),
                    "page_limit": schema_uint(),
                    "captured_pages": schema_uint(),
                    "outcome": schema_str(),
                    "counts": schema_object(
                        json!({
                            "response": schema_uint(), "indexing": schema_uint(), "titles": schema_uint(),
                            "meta_descriptions": schema_uint(), "h1": schema_uint(), "canonicals": schema_uint(),
                            "images": schema_uint(), "links": schema_uint(), "sitemaps": schema_uint(),
                            "accessibility": schema_uint(), "structured_data": schema_uint(), "content": schema_uint(),
                        }),
                        &[],
                    ),
                    "unique_counts": schema_object(
                        json!({
                            "response": schema_uint(), "indexing": schema_uint(), "titles": schema_uint(),
                            "meta_descriptions": schema_uint(), "h1": schema_uint(), "canonicals": schema_uint(),
                            "images": schema_uint(), "links": schema_uint(), "sitemaps": schema_uint(),
                            "accessibility": schema_uint(), "structured_data": schema_uint(), "content": schema_uint(),
                        }),
                        &[],
                    ),
                    "counts_note": schema_str(),
                    "coverage": schema_object(
                        json!({
                            "incomplete": schema_bool(),
                            "status": { "type": "string", "enum": ["complete", "partial"] },
                            "notes": schema_array(schema_str()),
                        }),
                        &["incomplete", "status", "notes"],
                    ),
                    "findings": schema_array(schema_finding_count()),
                    "started_utc": schema_nullable_str(),
                    "finished_utc": schema_nullable_str(),
                    "stop_reason": schema_nullable_str(),
                    "capture": schema_str(),
                    "accessibility_checked": schema_bool(),
                    "external_links_checked": schema_bool(),
                    "depth": schema_uint(),
                    "use_sitemaps": schema_bool(),
                    "url_list_mode": schema_bool(),
                    "submitted_urls": schema_uint(),
                    "extraction_rules": schema_array(schema_str()),
                    "ai_readiness": {
                        "type": ["object", "null"],
                        "properties": {
                            "robots_matrix": {
                                "type": ["object", "null"],
                                "properties": {
                                    "paths": schema_array(schema_str()),
                                    "search_and_answers_blocked": schema_array(schema_str()),
                                    "user_fetch_blocked": schema_array(schema_str()),
                                    "model_training_blocked": schema_array(schema_str()),
                                    "truncated": schema_bool(),
                                },
                                "required": ["paths", "search_and_answers_blocked", "user_fetch_blocked", "model_training_blocked", "truncated"],
                            },
                            "pages_scanned": schema_uint(),
                            "pages_partial": schema_uint(),
                            "snippet_blocked_pages": schema_uint(),
                            "copilot_limited_pages": schema_uint(),
                            "hidden_injection_pages": schema_uint(),
                            "hidden_injection_findings": schema_uint(),
                            "dom_diff_pages": schema_uint(),
                            "dom_diff_changed_pages": schema_uint(),
                            "coverage_notes": schema_array(schema_str()),
                        },
                        "required": ["pages_scanned", "pages_partial", "snippet_blocked_pages", "copilot_limited_pages", "hidden_injection_pages", "hidden_injection_findings", "dom_diff_pages", "dom_diff_changed_pages", "coverage_notes"],
                    },
                }),
                &["run_id", "site", "page_limit", "captured_pages", "outcome", "counts", "unique_counts", "coverage", "findings"],
            ),
        }),
        &["summary"],
    );
    let listing_data = |extra: Value, required: &[&str]| {
        let mut properties = json!({
            "run_id": schema_str(),
            "items": schema_array(schema_finding()),
            "limit": schema_uint(),
            "returned": schema_uint(),
            "has_more": schema_bool(),
            "next_cursor": schema_nullable_str(),
        });
        if let (Some(object), Some(add)) = (properties.as_object_mut(), extra.as_object()) {
            for (key, value) in add {
                object.insert(key.clone(), value.clone());
            }
        }
        schema_object(properties, required)
    };
    let evidence_data = schema_object(
        json!({
            "run_id": schema_str(),
            "finding_id": schema_str(),
            "evidence_mode": { "type": "string", "enum": ["urls", "summary_only"] },
            "items": schema_array(schema_evidence_item()),
            "limit": schema_uint(),
            "returned": schema_uint(),
            "has_more": schema_bool(),
            "next_cursor": schema_nullable_str(),
        }),
        &[
            "run_id",
            "finding_id",
            "evidence_mode",
            "items",
            "limit",
            "returned",
            "has_more",
            "next_cursor",
        ],
    );
    let pages_data = schema_object(
        json!({
            "run_id": schema_str(),
            "items": schema_array(schema_page_info()),
            "limit": schema_uint(),
            "returned": schema_uint(),
            "has_more": schema_bool(),
            "next_cursor": schema_nullable_str(),
        }),
        &[
            "run_id",
            "items",
            "limit",
            "returned",
            "has_more",
            "next_cursor",
        ],
    );
    let links_data = schema_object(
        json!({
            "run_id": schema_str(),
            "findings_only": schema_bool(),
            "total_occurrences": schema_uint(),
            "matched": schema_uint(),
            "items": schema_array(schema_link_info()),
            "limit": schema_uint(),
            "returned": schema_uint(),
            "has_more": schema_bool(),
            "next_cursor": schema_nullable_str(),
        }),
        &[
            "run_id",
            "findings_only",
            "total_occurrences",
            "matched",
            "items",
            "limit",
            "returned",
            "has_more",
            "next_cursor",
        ],
    );
    let next_actions_data = schema_object(
        json!({
            "run_id": schema_str(),
            "site": schema_str(),
            "outcome": schema_str(),
            "coverage": schema_object(
                json!({
                    "incomplete": schema_bool(),
                    "status": { "type": "string", "enum": ["complete", "partial"] },
                    "notes": schema_array(schema_str()),
                }),
                &["incomplete", "status", "notes"],
            ),
            "coverage_gaps": schema_array(schema_coverage_gap()),
            "caveats": schema_array(schema_str()),
            "counts": schema_object(
                json!({
                    "total": schema_uint(),
                    "fix_first": schema_uint(),
                    "fix_next": schema_uint(),
                    "polish": schema_uint(),
                }),
                &["total", "fix_first", "fix_next", "polish"],
            ),
            "items": schema_array(schema_next_action()),
            "limit": schema_uint(),
            "returned": schema_uint(),
            "has_more": schema_bool(),
            "next_cursor": schema_nullable_str(),
            "next": schema_str(),
        }),
        &[
            "run_id",
            "site",
            "outcome",
            "coverage",
            "coverage_gaps",
            "caveats",
            "counts",
            "items",
            "limit",
            "returned",
            "has_more",
            "next_cursor",
            "next",
        ],
    );
    let brief_data = schema_object(
        json!({
            "run_id": schema_str(),
            "format": { "type": "string", "enum": ["markdown", "json"] },
            "content": schema_str(),
            "truncated": schema_bool(),
            "next": schema_str(),
        }),
        &["run_id", "format", "content", "truncated", "next"],
    );
    let bot_access_data = schema_object(
        json!({
            "source": { "type": "string", "enum": ["run", "robots_txt"] },
            "run_id": schema_nullable_str(),
            "site": schema_nullable_str(),
            "path_source": { "type": "string", "enum": ["provided", "key_paths", "key_and_crawled_paths"] },
            "paths": schema_array(schema_str()),
            "robots_bytes": schema_uint(),
            "truncated": schema_bool(),
            "summary": schema_object(
                json!({
                    "total_bots": schema_uint(),
                    "blocked_bots": schema_uint(),
                    "fully_blocked_bots": schema_uint(),
                    "search_and_answers_total": schema_uint(),
                    "search_and_answers_blocked": schema_uint(),
                    "user_fetch_total": schema_uint(),
                    "user_fetch_blocked": schema_uint(),
                    "model_training_total": schema_uint(),
                    "model_training_blocked": schema_uint(),
                }),
                &["total_bots", "blocked_bots", "fully_blocked_bots", "search_and_answers_total", "search_and_answers_blocked", "user_fetch_total", "user_fetch_blocked", "model_training_total", "model_training_blocked"],
            ),
            "bots": schema_array(schema_object(
                json!({
                    "agent": schema_str(),
                    "vendor": schema_str(),
                    "group": { "type": "string", "enum": ["search_and_answers", "user_fetch", "model_training"] },
                    "group_label": schema_str(),
                    "summary": schema_str(),
                    "blocked_paths": schema_array(schema_str()),
                    "allowed_paths": schema_array(schema_str()),
                    "blocked_rules": schema_array(schema_object(
                        json!({
                            "kind": schema_str(),
                            "pattern": schema_str(),
                            "rule_line": schema_uint(),
                            "user_agent": schema_str(),
                            "user_agent_line": schema_uint(),
                            "basis": schema_str(),
                            "paths": schema_array(schema_str()),
                        }),
                        &["kind", "pattern", "rule_line", "user_agent", "user_agent_line", "basis", "paths"],
                    )),
                    "allow_rules": schema_array(schema_object(
                        json!({
                            "kind": schema_str(),
                            "pattern": schema_str(),
                            "rule_line": schema_uint(),
                            "user_agent": schema_str(),
                            "user_agent_line": schema_uint(),
                            "basis": schema_str(),
                            "paths": schema_array(schema_str()),
                        }),
                        &["kind", "pattern", "rule_line", "user_agent", "user_agent_line", "basis", "paths"],
                    )),
                }),
                &["agent", "vendor", "group", "blocked_paths", "allowed_paths", "blocked_rules", "allow_rules"],
            )),
            "snippets": schema_array(schema_object(
                json!({
                    "id": schema_str(),
                    "title": schema_str(),
                    "already_in_place": schema_bool(),
                    "text": schema_str(),
                    "note": schema_str(),
                }),
                &["id", "title", "already_in_place", "text", "note"],
            )),
            "caveats": schema_array(schema_str()),
            "next": schema_str(),
        }),
        &[
            "source",
            "run_id",
            "site",
            "path_source",
            "paths",
            "robots_bytes",
            "truncated",
            "summary",
            "bots",
            "snippets",
            "caveats",
            "next",
        ],
    );
    let run_id_description = "Run id from start_crawl, get_crawl_status, or list_runs.";
    vec![
        json!({
            "name": "start_crawl",
            "title": "Start crawl",
            "description": "Start a crawl of one host in the open Calm Toad desktop app. Defaults to HTML capture with depth 3, sitemap URLs on, external link checks off, accessibility off, and no extraction rules. Optional fields override those per run: capture (\"html\" or \"browser\"), depth (0-10), use_sitemaps, check_external_links, check_accessibility (requires capture \"browser\"; runs the axe WCAG audit after each Browser render), and extraction_rules (up to 20 CSS extraction rules), or urls (audit a submitted URL list inside the seed host scope instead of following links). Browser capture needs a Chrome or Chromium already chosen in the desktop app. Reusing request_key with the same seed_url, page_limit, and options returns the original crawl request (deduplicated: true) while its run is retained; reusing it with different parameters is an error. Use a fresh request_key for a new crawl. A new crawl replaces the current run: replaces_run_id names the run that just became archived, and Calm Toad keeps the current run plus the three most recent replaced runs readable by run_id (see list_runs). Read any prior run's results before starting the next crawl. A seed fetch can fail; inspect status, summary, and coverage before treating a run as an audit.",
            "inputSchema": {
                "type": "object",
                "additionalProperties": false,
                "required": ["seed_url", "request_key"],
                "properties": {
                    "seed_url": {
                        "type": "string",
                        "format": "uri",
                        "maxLength": MAX_URL_CHARS,
                        "description": "Absolute http or https URL to crawl. No surrounding whitespace.",
                    },
                    "page_limit": {
                        "type": "integer",
                        "minimum": 1,
                        "maximum": MAX_PAGE_LIMIT,
                        "default": DEFAULT_START_PAGE_LIMIT,
                        "description": "Maximum pages the crawl may capture. Defaults to 100.",
                    },
                    "request_key": {
                        "type": "string",
                        "minLength": 1,
                        "maxLength": MAX_ID_CHARS,
                        "description": "Client-generated idempotency key for this crawl (for example a UUID or short label). Retrying with the same key, seed_url, page_limit, and options returns the original request while its run is retained; different parameters with the same key are an error.",
                    },
                    "capture": {
                        "type": "string",
                        "enum": ["html", "browser"],
                        "default": "html",
                        "description": "Capture mode. \"html\" reads the server response. \"browser\" renders each page in the locally chosen Chrome/Chromium first and can run the accessibility audit.",
                    },
                    "depth": {
                        "type": "integer",
                        "minimum": 0,
                        "maximum": 10,
                        "default": 3,
                        "description": "Maximum link depth from the seed URL (0 crawls only the seed). Defaults to 3.",
                    },
                    "use_sitemaps": {
                        "type": "boolean",
                        "default": true,
                        "description": "Schedule URLs from the site's sitemaps as entry points. Defaults to true.",
                    },
                    "check_external_links": {
                        "type": "boolean",
                        "default": false,
                        "description": "After the page crawl, check observed external anchors and document downloads (bounded). Defaults to false.",
                    },
                    "check_accessibility": {
                        "type": "boolean",
                        "default": false,
                        "description": "Run the bundled axe WCAG audit after each Browser capture. Requires capture \"browser\"; defaults to false.",
                    },
                    "urls": {
                        "type": "array",
                        "maxItems": 5000,
                        "items": { "type": "string", "maxLength": MAX_URL_CHARS },
                        "description": "Audit this submitted URL list instead of discovering links: each URL must stay inside the seed_url host/scheme/port scope. URLs are checked in order under page_limit; blocked, invalid, duplicate, and unchecked rows are reported by the desktop Coverage tab, while checked rows produce the usual pages, findings, evidence, and reports.",
                    },
                    "extraction_rules": {
                        "type": "array",
                        "maxItems": 20,
                        "description": "Custom CSS extraction rules evaluated on each captured page. Each rule has name, selector, output (\"text\" or \"attribute\"), optional attribute, and mode (\"first\" or \"all\"). Names must be unique and must not collide with reserved CSV column names (case-insensitive), including URL, Status, Error, Content type, Capture, Title, Meta description, H1, H1s, Words, Depth, Inbound, Outbound, Canonical, Html lang, OG title/description/image, Indexability, Reasons, finding columns, EXTRACT, and RUN.",
                        "items": {
                            "type": "object",
                            "additionalProperties": false,
                            "required": ["name", "selector", "output", "mode"],
                            "properties": {
                                "id": { "type": "string" },
                                "name": { "type": "string" },
                                "selector": { "type": "string" },
                                "output": { "type": "string", "enum": ["text", "attribute"] },
                                "attribute": { "type": "string" },
                                "mode": { "type": "string", "enum": ["first", "all"] },
                            },
                        },
                    },
                },
            },
            "outputSchema": tool_output_schema_for(schema_object(
                json!({
                    "request_id": schema_str(),
                    "run_id": schema_nullable_str(),
                    "status": schema_status(),
                    "replaces_run_id": schema_nullable_str(),
                    "deduplicated": schema_bool(),
                    "next": schema_object(json!({ "status": schema_str(), "results": schema_str() }), &["status", "results"]),
                }),
                &["request_id", "run_id", "status", "replaces_run_id", "deduplicated", "next"],
            )),
            "annotations": {
                "readOnlyHint": false,
                "openWorldHint": true,
                "idempotentHint": true,
            },
        }),
        json!({
            "name": "get_crawl_status",
            "title": "Get crawl status",
            "description": "Read the state of a crawl request. Takes the request_id returned by start_crawl; only the latest crawl request can be polled or cancelled. States: pending_approval, declined, expired, running, completed, stopped, failed. Set wait_seconds above 0 (max 30) to long-poll; it returns as soon as the crawl is terminal. Branch on status.state or done; timed_out is true only when wait_seconds elapsed while the crawl was still running. Use status.run_id with the result tools.",
            "inputSchema": {
                "type": "object",
                "additionalProperties": false,
                "required": ["request_id"],
                "properties": {
                    "request_id": {
                        "type": "string",
                        "minLength": 1,
                        "maxLength": MAX_ID_CHARS,
                        "description": "Crawl request id returned by start_crawl.",
                    },
                    "wait_seconds": {
                        "type": "integer",
                        "minimum": 0,
                        "maximum": MAX_STATUS_WAIT_SECONDS,
                        "default": 0,
                        "description": "Long-poll for up to this many seconds while the crawl is running or waiting for approval. Returns early when the crawl becomes terminal.",
                    },
                },
            },
            "outputSchema": tool_output_schema_for(schema_object(
                json!({
                    "status": schema_status(),
                    "done": schema_bool(),
                    "timed_out": schema_bool(),
                }),
                &["status", "done", "timed_out"],
            )),
            "annotations": {
                "readOnlyHint": true,
                "openWorldHint": false,
            },
        }),
        json!({
            "name": "list_runs",
            "title": "List runs",
            "description": "List the crawl runs this Calm Toad session still holds, newest first: the current run plus up to three most recent replaced runs. Use it to rediscover the current run_id in a new agent session, or to pick an older retained run to read or compare. Each run reports outcome (completed, stopped, failed, running), captured_pages, finding counts, affected_urls (sum of per-finding affected URLs, so a URL can be counted more than once; see counts_note), timestamps, stop_reason, and the capture options used. Every result tool (get_crawl_summary, list_findings, get_finding_evidence, get_audit_report, list_pages, list_links, compare_runs) takes a run_id from here; export_crawl takes the current run_id only.",
            "inputSchema": {
                "type": "object",
                "additionalProperties": false,
                "required": [],
                "properties": {},
            },
            "outputSchema": tool_output_schema_for(schema_object(
                json!({
                    "current_run_id": schema_nullable_str(),
                    "runs": schema_array(schema_run_info()),
                    "counts_note": schema_str(),
                    "next": schema_str(),
                }),
                &["current_run_id", "runs", "counts_note", "next"],
            )),
            "annotations": {
                "readOnlyHint": true,
                "openWorldHint": false,
            },
        }),
        json!({
            "name": "cancel_crawl",
            "title": "Cancel crawl",
            "description": "Request that Calm Toad stop a running crawl. Returns immediately with the request status; the crawl then settles to state stopped, so poll get_crawl_status until done. Takes the request_id from start_crawl. Calling it on a completed, stopped, or failed request is a no-op.",
            "inputSchema": {
                "type": "object",
                "additionalProperties": false,
                "required": ["request_id"],
                "properties": {
                    "request_id": {
                        "type": "string",
                        "minLength": 1,
                        "maxLength": MAX_ID_CHARS,
                        "description": "Crawl request id returned by start_crawl.",
                    },
                },
            },
            "outputSchema": tool_output_schema_for(schema_object(json!({ "status": schema_status() }), &["status"])),
            "annotations": {
                "readOnlyHint": false,
                "openWorldHint": false,
            },
        }),
        json!({
            "name": "get_crawl_summary",
            "title": "Get crawl summary",
            "description": "Read the crawl summary for a run: outcome (CrawlState name: completed, stopped, failed, or running), captured_pages, counts, unique_counts, a per-finding breakdown with finding ids and affected/unit counts, coverage, timestamps, stop_reason, and the capture options used. counts sums each finding's affected_urls per category (an aggregate or bot finding counts the URLs it implicates, not its bot or file tally); unique_counts is the distinct affected URL count per category. coverage.status is partial when coverage.incomplete is true, for example when the page limit was reached or content checks were limited. Works for the current run and the most recent replaced runs; call list_runs if you do not have a run_id.",
            "inputSchema": {
                "type": "object",
                "additionalProperties": false,
                "required": ["run_id"],
                "properties": {
                    "run_id": {
                        "type": "string",
                        "minLength": 1,
                        "maxLength": MAX_ID_CHARS,
                        "description": run_id_description,
                    },
                },
            },
            "outputSchema": tool_output_schema_for(summary_data),
            "annotations": {
                "readOnlyHint": true,
                "openWorldHint": false,
            },
        }),
        json!({
            "name": "list_findings",
            "title": "List findings",
            "description": "List issue findings for a crawl run, one bounded page at a time. Each finding carries its id, title, representative url (one URL, not every affected URL), affected count and unit (pages, files, URLs, bots, occurrences), affected_urls (URLs implicated), priority group (fix_first, fix_next, polish), concrete fix_steps, and evidence_mode (urls or summary_only) so you know before fetching evidence. Pass cursor back with the same run_id and filter: cursors are bound to both and another query is rejected. Responses echo filter and include limit, returned, has_more, and next_cursor. Tag-like text (for example <h1>) is HTML-escaped (&lt;h1&gt;) in returned strings.",
            "inputSchema": {
                "type": "object",
                "additionalProperties": false,
                "required": ["run_id"],
                "properties": {
                    "run_id": {
                        "type": "string",
                        "minLength": 1,
                        "maxLength": MAX_ID_CHARS,
                        "description": run_id_description,
                    },
                    "filter": {
                        "type": "string",
                        "enum": [
                            "all",
                            "response",
                            "indexing",
                            "titles",
                            "meta_descriptions",
                            "h1",
                            "canonicals",
                            "images",
                            "links",
                            "accessibility",
                            "structured_data",
                            "content",
                            "sitemaps",
                        ],
                        "description": "Optional finding category filter (category names only, not priorities). Defaults to all.",
                    },
                    "category": {
                        "type": "string",
                        "enum": [
                            "all",
                            "response",
                            "indexing",
                            "titles",
                            "meta_descriptions",
                            "h1",
                            "canonicals",
                            "images",
                            "links",
                            "accessibility",
                            "structured_data",
                            "content",
                            "sitemaps",
                        ],
                        "description": "Alias for filter. Pass only one of filter or category.",
                    },
                    "cursor": {
                        "type": "string",
                        "maxLength": MAX_CURSOR_CHARS,
                        "description": "Opaque cursor from a previous page for the same run_id and filter. Omit it to start from the first page.",
                    },
                    "limit": {
                        "type": "integer",
                        "minimum": 1,
                        "maximum": MAX_PAGE_ITEMS,
                        "default": DEFAULT_PAGE_ITEMS,
                        "description": "Page size (1-50). The adapter also enforces a byte limit, so returned can be smaller than limit while has_more stays true.",
                    },
                },
            },
            "outputSchema": tool_output_schema_for(listing_data(
                json!({ "filter": schema_str() }),
                &["run_id", "filter", "items", "limit", "returned", "has_more", "next_cursor"],
            )),
            "annotations": {
                "readOnlyHint": true,
                "openWorldHint": false,
            },
        }),
        json!({
            "name": "get_finding_evidence",
            "title": "Get finding evidence",
            "description": "Read URL evidence for one finding, one bounded page at a time. Pass the finding id from list_findings as finding_id. evidence_mode is urls when items carry URL-level facts, or summary_only when the finding is a total without per-URL evidence. Facts are finding-specific where available: title/meta lengths and limits, every retained H1, tag-by-tag Open Graph presence, canonical declarations and target status, redirect chain/hop/final URL/final status/loop, sitemap lastmod values, content-similarity score and excerpt, JSON-LD block diagnostics, axe rules, blocked bot paths and robots.txt lines, broken link targets, and link-check anchor evidence. Affected counts can exceed returned items (some findings are aggregate or sampled); pass next_cursor back with the same run_id and finding_id because cursors are bound to both. Responses include limit, returned, and has_more.",
            "inputSchema": {
                "type": "object",
                "additionalProperties": false,
                "required": ["run_id", "finding_id"],
                "properties": {
                    "run_id": {
                        "type": "string",
                        "minLength": 1,
                        "maxLength": MAX_ID_CHARS,
                        "description": run_id_description,
                    },
                    "finding_id": {
                        "type": "string",
                        "minLength": 1,
                        "maxLength": MAX_ID_CHARS,
                        "description": "Finding id from list_findings for the same run (a run_id, a colon, then the finding key).",
                    },
                    "cursor": {
                        "type": "string",
                        "maxLength": MAX_CURSOR_CHARS,
                        "description": "Opaque cursor from a previous page for the same run_id and finding_id. Omit it to start from the first page.",
                    },
                    "limit": {
                        "type": "integer",
                        "minimum": 1,
                        "maximum": MAX_PAGE_ITEMS,
                        "default": DEFAULT_PAGE_ITEMS,
                        "description": "Page size (1-50). The adapter also enforces a byte limit, so returned can be smaller than limit while has_more stays true.",
                    },
                },
            },
            "outputSchema": tool_output_schema_for(evidence_data),
            "annotations": {
                "readOnlyHint": true,
                "openWorldHint": false,
            },
        }),
        json!({
            "name": "get_audit_report",
            "title": "Get audit report",
            "description": "Return a ready-to-share Markdown audit report for a run: scope, timestamps, stop reason and coverage, distinct and summed category counts, and findings grouped by priority with why it matters, finding IDs, affected counts in each finding's unit, concrete fix steps, and up to three example evidence items per finding. Tag-like text is escaped (&lt;h1&gt;) so Markdown renders it. Content is returned inline without a save dialog; use export_crawl only when the user asks for a saved CSV or HTML file. truncated: true means the size limit cut the report; use list_findings and get_finding_evidence for the omitted detail. Works for the current run and the most recent replaced runs.",
            "inputSchema": {
                "type": "object",
                "additionalProperties": false,
                "required": ["run_id"],
                "properties": {
                    "run_id": {
                        "type": "string",
                        "minLength": 1,
                        "maxLength": MAX_ID_CHARS,
                        "description": run_id_description,
                    },
                },
            },
            "outputSchema": tool_output_schema_for(schema_object(
                json!({ "run_id": schema_str(), "markdown": schema_str(), "truncated": schema_bool() }),
                &["run_id", "markdown", "truncated"],
            )),
            "annotations": {
                "readOnlyHint": true,
                "openWorldHint": false,
            },
        }),
        json!({
            "name": "list_pages",
            "title": "List pages",
            "description": "List the captured pages of a run, sorted by URL, one bounded page at a time: HTTP status, content type, title, meta description, H1s and count, canonical, word count, depth, indexability label, Open Graph tags, html lang, image counts, fetch error, sitemap membership, custom extraction outcomes, and accessibility summary. Works for the current run and the most recent replaced runs. Responses include limit, returned, has_more, and next_cursor; cursors are bound to run_id. Use this to inspect clean pages, confirm what was crawled, or verify a finding disappeared.",
            "inputSchema": {
                "type": "object",
                "additionalProperties": false,
                "required": ["run_id"],
                "properties": {
                    "run_id": {
                        "type": "string",
                        "minLength": 1,
                        "maxLength": MAX_ID_CHARS,
                        "description": run_id_description,
                    },
                    "cursor": {
                        "type": "string",
                        "maxLength": MAX_CURSOR_CHARS,
                        "description": "Opaque cursor from a previous page for the same run_id. Omit it to start from the first page.",
                    },
                    "limit": {
                        "type": "integer",
                        "minimum": 1,
                        "maximum": MAX_PAGE_ITEMS,
                        "default": DEFAULT_PAGE_ITEMS,
                        "description": "Page size (1-50). The adapter also enforces a byte limit, so returned can be smaller than limit while has_more stays true.",
                    },
                },
            },
            "outputSchema": tool_output_schema_for(pages_data),
            "annotations": {
                "readOnlyHint": true,
                "openWorldHint": false,
            },
        }),
        json!({
            "name": "list_links",
            "title": "List links",
            "description": "List observed anchor occurrences for a run, sorted by source URL and document order: source URL, raw href, resolved URL, anchor text, fragment, capture stage, check state, reason, HTTP status, final URL, redirect chain, skip reason, and finding/incomplete flags. Set findings_only true to see only occurrences that returned a link-check finding. Live runs list every retained occurrence (up to the run cap); replaced runs keep a bounded snapshot (up to 5000 occurrences; total_occurrences reports the full original count). Responses include limit, returned, has_more, and next_cursor; cursors are bound to run_id and findings_only.",
            "inputSchema": {
                "type": "object",
                "additionalProperties": false,
                "required": ["run_id"],
                "properties": {
                    "run_id": {
                        "type": "string",
                        "minLength": 1,
                        "maxLength": MAX_ID_CHARS,
                        "description": run_id_description,
                    },
                    "findings_only": {
                        "type": "boolean",
                        "default": false,
                        "description": "Only return occurrences whose optional link check found a problem. Defaults to false.",
                    },
                    "cursor": {
                        "type": "string",
                        "maxLength": MAX_CURSOR_CHARS,
                        "description": "Opaque cursor from a previous page for the same run_id and findings_only value. Omit it to start from the first page.",
                    },
                    "limit": {
                        "type": "integer",
                        "minimum": 1,
                        "maximum": MAX_PAGE_ITEMS,
                        "default": DEFAULT_PAGE_ITEMS,
                        "description": "Page size (1-50). The adapter also enforces a byte limit, so returned can be smaller than limit while has_more stays true.",
                    },
                },
            },
            "outputSchema": tool_output_schema_for(links_data),
            "annotations": {
                "readOnlyHint": true,
                "openWorldHint": false,
            },
        }),
        json!({
            "name": "compare_runs",
            "title": "Compare runs",
            "description": "Compare two retained runs of this session (baseline and current): captured-page and finding deltas, coverage differences, findings added or removed by key, and changed findings with affected counts and URL-set differences (added_urls/removed_urls, up to 25 each with *_total counts). Finding keys (the part after <run_id>: in finding ids) are stable across crawls while finding ids embed the run id. Use it to verify fixes or compare re-crawls; coverage differences (page limit, stopped runs, crawl options) can change findings without a site change.",
            "inputSchema": {
                "type": "object",
                "additionalProperties": false,
                "required": ["baseline_run_id", "current_run_id"],
                "properties": {
                    "baseline_run_id": {
                        "type": "string",
                        "minLength": 1,
                        "maxLength": MAX_ID_CHARS,
                        "description": "Earlier run_id (the baseline), from start_crawl, get_crawl_status, or list_runs.",
                    },
                    "current_run_id": {
                        "type": "string",
                        "minLength": 1,
                        "maxLength": MAX_ID_CHARS,
                        "description": "Later run_id (the current run) to compare against the baseline.",
                    },
                },
            },
            "outputSchema": tool_output_schema_for(schema_comparison()),
            "annotations": {
                "readOnlyHint": true,
                "openWorldHint": false,
            },
        }),
        json!({
            "name": "export_crawl",
            "title": "Export crawl",
            "description": "Start an asynchronous export for the current run: csv writes the captured page inventory and html writes the shareable audit report. Returns request_id, state, status, and next immediately. Pass destination (an absolute file path) to write directly without a save dialog (HTML starts as writing; CSV starts as preparing and then writes); omit it to use the desktop save dialog (HTML opens it right away as awaiting_destination; CSV prepares in the background first as preparing). Poll get_export_status with export_request_id (the returned request_id) and report the actual outcome: preparing, awaiting_destination, writing, completed, cancelled, or failed. Only the current run can be exported; use get_audit_report for inline Markdown of any retained run.",
            "inputSchema": {
                "type": "object",
                "additionalProperties": false,
                "required": ["run_id", "format"],
                "properties": {
                    "run_id": {
                        "type": "string",
                        "minLength": 1,
                        "maxLength": MAX_ID_CHARS,
                        "description": "Run id of the current run from start_crawl, get_crawl_status, or list_runs. Replaced runs cannot be exported.",
                    },
                    "format": {
                        "type": "string",
                        "enum": ["csv", "html"],
                        "description": "Report format. csv is the captured page inventory; html is the self-contained shareable report.",
                    },
                    "destination": {
                        "type": "string",
                        "maxLength": 1024,
                        "description": "Optional absolute file path to write without a desktop save dialog (for example /tmp/calmtoad-report.html). The format's extension is appended when missing. Omit to let the desktop app open its save dialog.",
                    },
                },
            },
            "outputSchema": tool_output_schema_for(schema_object(
                json!({
                    "request_id": schema_str(),
                    "state": schema_str(),
                    "status": schema_export_status(),
                    "next": schema_str(),
                }),
                &["request_id", "state", "status", "next"],
            )),
            "annotations": {
                "readOnlyHint": false,
                "openWorldHint": false,
            },
        }),
        json!({
            "name": "next_actions",
            "title": "Next actions",
            "description": "Return the ranked action queue for a run, one bounded page at a time: Fix first, Fix next, then Polish, with likely site-wide template findings first inside each group, in the same order as the desktop Issues view. Each item is derived from one observed finding and carries rank (1-based across the whole queue), finding_id (pass it to get_finding_evidence), key, category, title, priority, affected count and unit, affected_urls, affected_text (for example \"3 of 12 pages\"), evidence_mode, why it matters, one concrete next_step, representative url, and site_wide. Responses include run context (site, outcome), coverage (incomplete, status, notes), coverage_gaps (checks that did not run or did not finish), caveats that spell out partial coverage, queue counts (total, fix_first, fix_next, polish), and pagination fields (limit, returned, has_more, next_cursor bound to run_id). The queue never invents findings and never hides incomplete coverage: an empty or short queue with partial coverage is not proof the site is clean. Works for the current run and the most recent replaced runs; call list_runs if you do not have a run_id.",
            "inputSchema": {
                "type": "object",
                "additionalProperties": false,
                "required": ["run_id"],
                "properties": {
                    "run_id": {
                        "type": "string",
                        "minLength": 1,
                        "maxLength": MAX_ID_CHARS,
                        "description": run_id_description,
                    },
                    "cursor": {
                        "type": "string",
                        "maxLength": MAX_CURSOR_CHARS,
                        "description": "Opaque cursor from a previous page for the same run_id. Omit it to start from the first page.",
                    },
                    "limit": {
                        "type": "integer",
                        "minimum": 1,
                        "maximum": MAX_PAGE_ITEMS,
                        "default": DEFAULT_PAGE_ITEMS,
                        "description": "Page size (1-50). The adapter also enforces a byte limit, so returned can be smaller than limit while has_more stays true.",
                    },
                },
            },
            "outputSchema": tool_output_schema_for(next_actions_data),
            "annotations": {
                "readOnlyHint": true,
                "openWorldHint": false,
            },
        }),
        json!({
            "name": "check_bot_access",
            "title": "Check bot access",
            "description": "Evaluate the per-bot robots.txt AI access matrix for a retained run (pass run_id) or for provided robots.txt text (pass robots_txt and optional paths, but not both run_id and robots_txt). Covers search & AI-answer crawlers, user-triggered fetchers, and model-training crawlers. Returns paths tested, per-group counts, every bot with blocked_paths and allowed_paths, the deciding rules (Allow/Disallow pattern, robots.txt line number, user-agent group and basis, or no_matching_rule when allowed by default), copy-ready vendor 'out of training, in answers' robots.txt snippets with already_in_place flags, and caveats. With run_id only, uses the run's captured /robots.txt and tests key paths plus up to 16 crawled top-level paths; a run without a captured robots.txt returns a tool error (not a clean result). With robots_txt, tests '/' '/blog/' '/docs/' '/pricing' unless paths (up to 50 request paths) are given. Only robots.txt rules for the tested paths are evaluated; blocking training or user-fetch bots is often intentional. truncated: true means robots.txt parsing or the path cap was reached and the matrix is partial.",
            "inputSchema": {
                "type": "object",
                "additionalProperties": false,
                "required": [],
                "properties": {
                    "run_id": {
                        "type": "string",
                        "minLength": 1,
                        "maxLength": MAX_ID_CHARS,
                        "description": run_id_description,
                    },
                    "robots_txt": {
                        "type": "string",
                        "minLength": 1,
                        "maxLength": MAX_ROBOTS_TXT_CHARS,
                        "description": "Raw robots.txt text to evaluate when no run is involved. Pass either run_id or robots_txt, not both. Must not be empty.",
                    },
                    "paths": {
                        "type": "array",
                        "maxItems": MAX_BOT_PATHS,
                        "items": { "type": "string", "minLength": 1, "maxLength": MAX_BOT_PATH_CHARS },
                        "description": "Request paths to test, for example [\"/\", \"/pricing\", \"/docs/\"]. A missing leading slash is added. Up to 50 paths, each at most 512 characters and at most 1500 characters in total. Defaults to the run's key and crawled top-level paths, or the four key paths for robots_txt.",
                    },
                },
            },
            "outputSchema": tool_output_schema_for(bot_access_data),
            "annotations": {
                "readOnlyHint": true,
                "openWorldHint": false,
            },
        }),
        json!({
            "name": "export_agent_brief",
            "title": "Export agent brief",
            "description": "Return a compact agent-ready brief inline (no file dialog) in the requested format: \"markdown\" or \"json\". The brief contains run context (site, outcome, captured pages, page limit, capture options, timestamps, stop reason), outcome, coverage gaps (incomplete coverage notes plus checks that did not run or did not finish), top prioritized findings with finding ids and evidence references (evidence mode, representative URL, example evidence URLs, and the finding_id to pass to get_finding_evidence), and ordered next steps. Content is deterministic from existing run data and bounded; truncated: true means the size limit cut the brief. Works for the current run and the most recent replaced runs; it never opens a save dialog (use export_crawl for CSV or HTML files).",
            "inputSchema": {
                "type": "object",
                "additionalProperties": false,
                "required": ["run_id", "format"],
                "properties": {
                    "run_id": {
                        "type": "string",
                        "minLength": 1,
                        "maxLength": MAX_ID_CHARS,
                        "description": run_id_description,
                    },
                    "format": {
                        "type": "string",
                        "enum": ["markdown", "json"],
                        "description": "Brief format. \"markdown\" is a compact report; \"json\" is a machine-readable JSON document with the same run context, coverage gaps, findings, and next steps.",
                    },
                },
            },
            "outputSchema": tool_output_schema_for(brief_data),
            "annotations": {
                "readOnlyHint": true,
                "openWorldHint": false,
            },
        }),
        json!({
            "name": "get_export_status",
            "title": "Get export status",
            "description": "Read the state of an export request: preparing, awaiting_destination (the save dialog is open and the user must choose a location), writing, completed, cancelled, or failed (see message, which includes the file path once saved). Takes export_request_id, the request_id returned by export_crawl.",
            "inputSchema": {
                "type": "object",
                "additionalProperties": false,
                "required": ["export_request_id"],
                "properties": {
                    "export_request_id": {
                        "type": "string",
                        "minLength": 1,
                        "maxLength": MAX_ID_CHARS,
                        "description": "Export request id returned by export_crawl.",
                    },
                },
            },
            "outputSchema": tool_output_schema_for(schema_object(json!({ "status": schema_export_status() }), &["status"])),
            "annotations": {
                "readOnlyHint": true,
                "openWorldHint": false,
            },
        }),
        seo_skills::tool_definition(),
    ]
}
