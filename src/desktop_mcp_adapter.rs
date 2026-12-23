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
    CrawlStatus, CrawlSummary, DesktopCommand, DesktopError, DesktopPayload, ErrorCode,
    EvidenceFact, ExportFormat, ExportStatus, FindingFilter, FindingSummary, IPC_PROTOCOL_VERSION,
    IpcRequest, IpcResponse, MAX_IPC_FRAME_BYTES, MAX_IPC_RESPONSE_BYTES, OverviewCounts,
    UrlEvidence,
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
            "instructions": "For technical SEO and AEO workflows, call get_seo_skill to discover and load Calm Toad's bundled guides, or browse the server's Markdown resources. Start with start_crawl, long-poll get_crawl_status with wait_seconds, then read get_crawl_summary, list_findings, get_finding_evidence, and get_audit_report. Tools return structuredContent matching each tool's outputSchema; argument errors are tool errors with error.field so you can fix and retry. The desktop app owns pairing, crawl execution, evidence, and file export.",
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
            "cancel_crawl" => self.cancel_crawl(args),
            "get_crawl_summary" => self.get_crawl_summary(args),
            "list_findings" => self.list_findings(args),
            "get_finding_evidence" => self.get_finding_evidence(args),
            "get_audit_report" => self.get_audit_report(args),
            "export_crawl" => self.export_crawl(args),
            "get_export_status" => self.get_export_status(args),
            "get_seo_skill" => seo_skills::get_skill(args),
            _ => Err(ToolFailure::Input {
                field: Some("name".into()),
                message: format!(
                    "unknown tool: {}. Available tools: start_crawl, get_crawl_status, cancel_crawl, get_crawl_summary, list_findings, get_finding_evidence, get_audit_report, export_crawl, get_export_status, get_seo_skill",
                    safe_text(name, 64)
                ),
            }),
        }
    }

    fn start_crawl(&mut self, args: &Map<String, Value>) -> Result<Value, ToolFailure> {
        let args = Args::new(args, &["seed_url", "page_limit", "request_key"])?;
        let seed_url = args.required_url("seed_url")?;
        let page_limit = args
            .optional_usize("page_limit", 1, MAX_PAGE_LIMIT)?
            .unwrap_or(DEFAULT_START_PAGE_LIMIT);
        let request_key = args.required_key("request_key")?;

        let payload = self.forward(DesktopCommand::StartCrawl {
            request_key,
            seed_url,
            page_limit,
        })?;
        match payload {
            DesktopPayload::CrawlRequest {
                request_id,
                status,
                replaces_run_id,
            } => Ok(json!({
                "request_id": safe_id(&request_id),
                "status": crawl_status_json(&status),
                "replaces_run_id": replaces_run_id.as_deref().map(safe_id),
            })),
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
        Ok(json!({
            "status": crawl_status_json(&status),
            "timed_out": timed_out,
        }))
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
        let args = Args::new(args, &["run_id", "filter", "cursor", "limit"])?;
        let run_id = args.required_id("run_id")?;
        let filter = args.optional_filter("filter")?;
        let cursor_raw = args.optional_cursor("cursor")?;
        let limit_arg = args.optional_usize("limit", 1, MAX_PAGE_ITEMS)?;
        let (limit, skip, desktop_cursor) = decode_page_request(cursor_raw, limit_arg, "findings")?;

        let payload = self.forward(DesktopCommand::ListFindings {
            run_id,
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
        let plan = PagePlan {
            kind: "findings",
            limit,
            skip,
            page_cursor: desktop_cursor,
            desktop_next: page.next_cursor,
            available,
        };
        let data = json!({
            "run_id": safe_id(&page.run_id),
            "items": items,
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
        let (limit, skip, desktop_cursor) = decode_page_request(cursor_raw, limit_arg, "evidence")?;

        let payload = self.forward(DesktopCommand::GetFindingEvidence {
            run_id,
            finding_id,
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
        let plan = PagePlan {
            kind: "evidence",
            limit,
            skip,
            page_cursor: desktop_cursor,
            desktop_next: page.next_cursor,
            available,
        };
        let data = json!({
            "run_id": safe_id(&page.run_id),
            "finding_id": safe_id(&page.finding_id),
            "evidence_mode": enum_json(&page.evidence_mode),
            "items": items,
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

    fn export_crawl(&mut self, args: &Map<String, Value>) -> Result<Value, ToolFailure> {
        let args = Args::new(args, &["run_id", "format"])?;
        let run_id = args.required_id("run_id")?;
        let format = args.required_export_format("format")?;
        let payload = self.forward(DesktopCommand::ExportCrawl { run_id, format })?;
        match payload {
            DesktopPayload::ExportRequest { request_id, status } => Ok(json!({
                "request_id": safe_id(&request_id),
                "status": export_status_json(&status),
            })),
            other => Err(payload_mismatch("export_crawl", &other)),
        }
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
        DesktopPayload::Cancellation { .. } => "a cancellation payload",
        DesktopPayload::CrawlSummary { .. } => "a crawl summary payload",
        DesktopPayload::Findings { .. } => "a findings payload",
        DesktopPayload::FindingEvidence { .. } => "an evidence payload",
        DesktopPayload::AuditReport { .. } => "an audit report payload",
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
        let trimmed = value.trim();
        if trimmed.is_empty() {
            return Err(ToolFailure::input(key, format!("{key} must not be empty")));
        }
        if trimmed.chars().any(|c| c.is_control() || c.is_whitespace()) {
            return Err(ToolFailure::input(
                key,
                format!("{key} must not contain whitespace or control characters"),
            ));
        }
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
                    ToolFailure::input(key, format!("{key} must be a non-negative integer"))
                })?;
                let number = usize::try_from(number)
                    .map_err(|_| ToolFailure::input(key, format!("{key} is too large")))?;
                if number < min || number > max {
                    return Err(ToolFailure::input(
                        key,
                        format!("{key} must be between {min} and {max}"),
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

#[derive(Serialize, Deserialize)]
struct CursorState {
    v: u8,
    k: String,
    l: usize,
    s: usize,
    c: Option<String>,
}

fn decode_page_request(
    cursor: Option<String>,
    limit: Option<usize>,
    kind: &str,
) -> Result<(usize, usize, Option<String>), ToolFailure> {
    let Some(cursor) = cursor else {
        return Ok((limit.unwrap_or(DEFAULT_PAGE_ITEMS), 0, None));
    };
    let bytes = URL_SAFE_NO_PAD
        .decode(cursor.as_bytes())
        .map_err(|_| ToolFailure::input("cursor", "cursor is invalid or expired"))?;
    let state: CursorState = serde_json::from_slice(&bytes)
        .map_err(|_| ToolFailure::input("cursor", "cursor is invalid or expired"))?;
    if state.v != CURSOR_VERSION || state.k != kind {
        return Err(ToolFailure::input("cursor", "cursor is invalid or expired"));
    }
    if state.l == 0 || state.l > MAX_PAGE_ITEMS || state.s > MAX_CURSOR_SKIP {
        return Err(ToolFailure::input("cursor", "cursor is invalid or expired"));
    }
    if let Some(desktop_cursor) = &state.c
        && (desktop_cursor.chars().count() > MAX_CURSOR_CHARS
            || desktop_cursor.chars().any(char::is_control))
    {
        return Err(ToolFailure::input("cursor", "cursor is invalid or expired"));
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
        })
    }
}

fn bounded_page_result(tool: &str, mut data: Value, plan: PagePlan) -> Result<Value, ToolFailure> {
    let mut kept = data
        .get("items")
        .and_then(Value::as_array)
        .map_or(0, Vec::len);
    loop {
        if let Some(object) = data.as_object_mut() {
            object.insert(
                "next_cursor".into(),
                plan.cursor_after(kept).map_or(Value::Null, Value::String),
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
        "stop_reason": status.stop_reason.as_deref().map(|value| safe_text(value, MAX_MESSAGE_CHARS)),
    })
}

fn crawl_summary_json(summary: &CrawlSummary) -> Value {
    json!({
        "run_id": safe_id(&summary.run_id),
        "site": safe_url_or_text(&summary.site),
        "page_limit": summary.page_limit,
        "outcome": safe_text(&summary.outcome, MAX_MESSAGE_CHARS),
        "counts": counts_json(&summary.counts),
        "coverage": {
            "incomplete": summary.coverage.incomplete,
            "notes": summary
                .coverage
                .notes
                .iter()
                .take(MAX_COVERAGE_NOTES)
                .map(|note| safe_text(note, MAX_MESSAGE_CHARS))
                .collect::<Vec<_>>(),
        },
        "findings": summary
            .findings
            .iter()
            .take(64)
            .map(|finding| json!({
                "key": safe_id(&finding.key),
                "category": enum_json(&finding.category),
                "title": safe_text(&finding.title, MAX_TITLE_CHARS),
                "affected_urls": finding.affected_urls,
                "priority": enum_json(&finding.priority),
            }))
            .collect::<Vec<_>>(),
    })
}

fn counts_json(counts: &OverviewCounts) -> Value {
    json!({
        "pages": counts.pages,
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

fn finding_json(finding: &FindingSummary) -> Value {
    json!({
        "id": safe_id(&finding.id),
        "category": enum_json(&finding.category),
        "url": safe_url(&finding.url),
        "title": finding.title.as_deref().map(|title| safe_text(title, MAX_TITLE_CHARS)),
        "summary": safe_text(&finding.summary, MAX_SUMMARY_CHARS),
        "affected_urls": finding.affected_urls,
        "priority": enum_json(&finding.priority),
        "fix_steps": finding
            .fix_steps
            .iter()
            .take(8)
            .map(|step| safe_text(step, MAX_FACT_VALUE_CHARS))
            .collect::<Vec<_>>(),
        "evidence_mode": enum_json(&finding.evidence_mode),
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
    let label = safe_text(&fact.label, MAX_FACT_LABEL_CHARS);
    let value = if label_is_sensitive(&fact.label) {
        "[redacted: credential]".to_string()
    } else {
        safe_text(&fact.value, MAX_FACT_VALUE_CHARS)
    };
    json!({ "label": label, "value": value })
}

fn export_status_json(status: &ExportStatus) -> Value {
    json!({
        "request_id": safe_id(&status.request_id),
        "run_id": safe_id(&status.run_id),
        "format": enum_json(&status.format),
        "state": enum_json(&status.state),
        "message": status.message.as_deref().map(|message| safe_text(message, MAX_MESSAGE_CHARS)),
    })
}

fn enum_json<T: Serialize>(value: &T) -> Value {
    serde_json::to_value(value).unwrap_or(Value::Null)
}

fn safe_id(value: &str) -> String {
    safe_text(value, MAX_ID_CHARS)
}

fn safe_url_or_text(value: &str) -> String {
    if value.contains("://") {
        safe_url(value)
    } else {
        safe_text(value, MAX_URL_CHARS)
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
        "token",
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

/// Output schema shared by every tool. Every result carries `structuredContent` matching this
/// envelope: `{ ok: true, data: {...} }` on success, or `{ ok: false, error: {...} }` with
/// `isError: true` on failure.
pub(crate) fn tool_output_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "ok": { "type": "boolean" },
            "data": { "type": "object" },
            "error": {
                "type": "object",
                "properties": {
                    "code": { "type": "string" },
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
    let output_schema = tool_output_schema();
    vec![
        json!({
            "name": "start_crawl",
            "title": "Start crawl",
            "description": "Start an HTML crawl of one host in Calm Toad. Reusing request_key for the same crawl lets the desktop deduplicate retries. A new crawl replaces the current run; the response reports replaces_run_id, and Calm Toad keeps the current run plus the three most recent replaced runs readable by run_id. Read any prior run before starting the next crawl.",
            "inputSchema": {
                "type": "object",
                "additionalProperties": false,
                "required": ["seed_url", "request_key"],
                "properties": {
                    "seed_url": {
                        "type": "string",
                        "format": "uri",
                        "maxLength": MAX_URL_CHARS,
                        "description": "Absolute http or https URL to crawl.",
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
                        "description": "Client-generated idempotency key for this crawl request.",
                    },
                },
            },
            "outputSchema": output_schema.clone(),
            "annotations": {
                "readOnlyHint": false,
                "openWorldHint": true,
                "idempotentHint": true,
            },
        }),
        json!({
            "name": "get_crawl_status",
            "title": "Get crawl status",
            "description": "Read the current state of a crawl request. Set wait_seconds above 0 to long-poll for up to 30 seconds until the crawl finishes instead of sleeping between calls.",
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
                        "description": "Long-poll for up to this many seconds while the crawl is running or waiting for approval.",
                    },
                },
            },
            "outputSchema": output_schema.clone(),
            "annotations": {
                "readOnlyHint": true,
            },
        }),
        json!({
            "name": "cancel_crawl",
            "title": "Cancel crawl",
            "description": "Ask the desktop app to stop a running crawl.",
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
            "outputSchema": output_schema.clone(),
            "annotations": {
                "readOnlyHint": false,
            },
        }),
        json!({
            "name": "get_crawl_summary",
            "title": "Get crawl summary",
            "description": "Read the crawl summary: affected-URL totals per category, a per-finding breakdown, and coverage notes. Counts are derived from the same findings as list_findings, so they reconcile. Works for the current run and the three most recent replaced runs.",
            "inputSchema": {
                "type": "object",
                "additionalProperties": false,
                "required": ["run_id"],
                "properties": {
                    "run_id": {
                        "type": "string",
                        "minLength": 1,
                        "maxLength": MAX_ID_CHARS,
                        "description": "Run id from a crawl status or summary.",
                    },
                },
            },
            "outputSchema": output_schema.clone(),
            "annotations": {
                "readOnlyHint": true,
            },
        }),
        json!({
            "name": "list_findings",
            "title": "List findings",
            "description": "List issue findings for a crawl run, one bounded page at a time. Each finding carries its priority group (fix_first, fix_next, polish), concrete fix_steps, and evidence_mode (urls or summary_only) so you know before fetching evidence.",
            "inputSchema": {
                "type": "object",
                "additionalProperties": false,
                "required": ["run_id"],
                "properties": {
                    "run_id": {
                        "type": "string",
                        "minLength": 1,
                        "maxLength": MAX_ID_CHARS,
                        "description": "Run id from a crawl status or summary.",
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
                        "description": "Optional finding category filter.",
                    },
                    "cursor": {
                        "type": "string",
                        "maxLength": MAX_CURSOR_CHARS,
                        "description": "Opaque cursor from a previous page.",
                    },
                    "limit": {
                        "type": "integer",
                        "minimum": 1,
                        "maximum": MAX_PAGE_ITEMS,
                        "default": DEFAULT_PAGE_ITEMS,
                        "description": "Page size. The adapter also enforces a byte limit.",
                    },
                },
            },
            "outputSchema": output_schema.clone(),
            "annotations": {
                "readOnlyHint": true,
            },
        }),
        json!({
            "name": "get_finding_evidence",
            "title": "Get finding evidence",
            "description": "Read the URL evidence for one finding, one bounded page at a time. evidence_mode is urls when items carry URL-level facts, or summary_only when the finding is a total without per-URL evidence.",
            "inputSchema": {
                "type": "object",
                "additionalProperties": false,
                "required": ["run_id", "finding_id"],
                "properties": {
                    "run_id": {
                        "type": "string",
                        "minLength": 1,
                        "maxLength": MAX_ID_CHARS,
                        "description": "Run id from a crawl status or summary.",
                    },
                    "finding_id": {
                        "type": "string",
                        "minLength": 1,
                        "maxLength": MAX_ID_CHARS,
                        "description": "Finding id from list_findings.",
                    },
                    "cursor": {
                        "type": "string",
                        "maxLength": MAX_CURSOR_CHARS,
                        "description": "Opaque cursor from a previous page.",
                    },
                    "limit": {
                        "type": "integer",
                        "minimum": 1,
                        "maximum": MAX_PAGE_ITEMS,
                        "default": DEFAULT_PAGE_ITEMS,
                        "description": "Page size. The adapter also enforces a byte limit.",
                    },
                },
            },
            "outputSchema": output_schema.clone(),
            "annotations": {
                "readOnlyHint": true,
            },
        }),
        json!({
            "name": "get_audit_report",
            "title": "Get audit report",
            "description": "Return a ready-to-share Markdown audit report for a run: scope and coverage, category counts, and findings grouped by priority with why it matters, concrete fix steps, and example URLs. Works for the current run and the three most recent replaced runs. Content is returned inline without a save dialog; use export_crawl only when the user asks for a saved CSV or HTML file.",
            "inputSchema": {
                "type": "object",
                "additionalProperties": false,
                "required": ["run_id"],
                "properties": {
                    "run_id": {
                        "type": "string",
                        "minLength": 1,
                        "maxLength": MAX_ID_CHARS,
                        "description": "Run id from a crawl status or summary.",
                    },
                },
            },
            "outputSchema": output_schema.clone(),
            "annotations": {
                "readOnlyHint": true,
            },
        }),
        json!({
            "name": "export_crawl",
            "title": "Export crawl",
            "description": "Ask the desktop app to write a CSV or HTML report for the current run. The app owns the save dialog and file destination. For inline Markdown without a dialog, use get_audit_report.",
            "inputSchema": {
                "type": "object",
                "additionalProperties": false,
                "required": ["run_id", "format"],
                "properties": {
                    "run_id": {
                        "type": "string",
                        "minLength": 1,
                        "maxLength": MAX_ID_CHARS,
                        "description": "Run id from a crawl status or summary.",
                    },
                    "format": {
                        "type": "string",
                        "enum": ["csv", "html"],
                        "description": "Report format. HTML is the self-contained shareable report.",
                    },
                },
            },
            "outputSchema": output_schema.clone(),
            "annotations": {
                "readOnlyHint": false,
            },
        }),
        json!({
            "name": "get_export_status",
            "title": "Get export status",
            "description": "Read the state of an export request.",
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
            "outputSchema": output_schema.clone(),
            "annotations": {
                "readOnlyHint": true,
            },
        }),
        seo_skills::tool_definition(),
    ]
}
