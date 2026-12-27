//! Typed, versioned protocol shared by the desktop-owned MCP service and its stdio adapter.
//!
//! The adapter forwards one JSON request per line over the authenticated local connection. The
//! app is authoritative for pairing, crawling, evidence projection, and file export.

use serde::{Deserialize, Serialize};
use std::fs::{self, OpenOptions};
use std::io;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, SyncSender};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use interprocess::ConnectWaitMode;
use interprocess::local_socket::Stream as LocalSocketStream;
use interprocess::local_socket::tokio::prelude::*;
use interprocess::local_socket::tokio::{Listener as TokioListener, Stream as TokioStream};
use interprocess::local_socket::{ConnectOptions, GenericNamespaced, ListenerOptions, ToNsName};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::sync::{Semaphore, oneshot, watch};

pub const IPC_PROTOCOL_VERSION: u16 = 1;
pub const CONNECTION_FILE_NAME: &str = "desktop-mcp-session.json";
pub const MAX_IPC_FRAME_BYTES: usize = 256 * 1024;
pub const MAX_IPC_RESPONSE_BYTES: usize = 1024 * 1024;
pub const MAX_PAGE_SIZE: usize = 50;
const MAX_IPC_CONNECTIONS: usize = 8;
const IPC_READ_TIMEOUT: Duration = Duration::from_secs(5);
const IPC_RESPONSE_TIMEOUT: Duration = Duration::from_secs(120);

/// Session-scoped endpoint file written only while pairing is enabled. It lives under
/// [`crate::update::app_dir`] and must be owner-readable only on Unix; on Windows, inherit the
/// user-private application-data directory ACL. Deleting this file and stopping the listener
/// invalidates access when the user disconnects or the app exits.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct IpcEndpoint {
    pub protocol_version: u16,
    pub socket_name: String,
    pub access_token: String,
}

/// A validated IPC call awaiting the UI thread's typed projection or lifecycle action.
pub struct IpcCall {
    pub request: IpcRequest,
    pub reply: oneshot::Sender<IpcResponse>,
}

/// Owns the app-side local socket. Dropping it revokes the session file and stops the listener.
pub struct ServiceHandle {
    stop: watch::Sender<bool>,
    thread: Option<JoinHandle<()>>,
    endpoint_path: PathBuf,
    stopped: AtomicBool,
}

impl ServiceHandle {
    pub fn start() -> io::Result<(Self, Receiver<IpcCall>)> {
        Self::start_at(endpoint_file_path())
    }

    fn start_at(endpoint_path: PathBuf) -> io::Result<(Self, Receiver<IpcCall>)> {
        let socket_name = format!("calmtoad-mcp-{}", uuid::Uuid::new_v4().simple());
        let name = socket_name
            .clone()
            .to_ns_name::<GenericNamespaced>()
            .map_err(io::Error::other)?;
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?;
        let listener =
            runtime.block_on(async { ListenerOptions::new().name(name).create_tokio() })?;

        let access_token = uuid::Uuid::new_v4().simple().to_string();
        let endpoint = IpcEndpoint {
            protocol_version: IPC_PROTOCOL_VERSION,
            socket_name,
            access_token: access_token.clone(),
        };
        write_endpoint(&endpoint_path, &endpoint)?;

        let (request_tx, request_rx) = mpsc::sync_channel(16);
        let (stop, stop_rx) = watch::channel(false);
        let thread = thread::Builder::new()
            .name("calmtoad-desktop-mcp".into())
            .spawn(move || {
                runtime.block_on(serve(listener, access_token, request_tx, stop_rx));
            });
        let thread = match thread {
            Ok(thread) => thread,
            Err(error) => {
                let _ = fs::remove_file(&endpoint_path);
                return Err(error);
            }
        };

        Ok((
            Self {
                stop,
                thread: Some(thread),
                endpoint_path,
                stopped: AtomicBool::new(false),
            },
            request_rx,
        ))
    }

    pub fn disconnect(&mut self) {
        if self.stopped.swap(true, Ordering::AcqRel) {
            return;
        }
        let _ = self.stop.send(true);
        let _ = fs::remove_file(&self.endpoint_path);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

impl Drop for ServiceHandle {
    fn drop(&mut self) {
        self.disconnect();
    }
}

pub fn endpoint_file_path() -> PathBuf {
    crate::update::app_dir().join(CONNECTION_FILE_NAME)
}

fn write_endpoint(path: &std::path::Path, endpoint: &IpcEndpoint) -> io::Result<()> {
    let parent = path
        .parent()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "endpoint has no directory"))?;
    fs::create_dir_all(parent)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(parent, fs::Permissions::from_mode(0o700))?;
    }
    if path.exists() {
        if existing_session_is_live(path) {
            return Err(io::Error::new(
                io::ErrorKind::AddrInUse,
                "another Calm Toad MCP session is already paired",
            ));
        }
        // The app may have been force-quit while paired. Recover only when the stored endpoint
        // no longer accepts local connections; a reachable endpoint belongs to a live instance.
        fs::remove_file(path)?;
    }
    let temporary = path.with_extension(format!("{}.tmp", uuid::Uuid::new_v4().simple()));
    let result = (|| {
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let bytes = serde_json::to_vec(endpoint).map_err(io::Error::other)?;
        use std::io::Write as _;
        options.open(&temporary)?.write_all(&bytes)?;
        fs::rename(&temporary, path)?;
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    result
}

fn existing_session_is_live(path: &std::path::Path) -> bool {
    let Ok(contents) = fs::read(path) else {
        return false;
    };
    let Ok(endpoint) = serde_json::from_slice::<IpcEndpoint>(&contents) else {
        return false;
    };
    if endpoint.protocol_version != IPC_PROTOCOL_VERSION
        || endpoint.socket_name.is_empty()
        || endpoint.socket_name.len() > 256
        || endpoint.socket_name.chars().any(char::is_control)
    {
        return false;
    }
    let Ok(name) = endpoint.socket_name.to_ns_name::<GenericNamespaced>() else {
        return false;
    };
    ConnectOptions::new()
        .name(name)
        .wait_mode(ConnectWaitMode::Timeout(Duration::from_millis(100)))
        .connect_sync_as::<LocalSocketStream>()
        .is_ok()
}

async fn serve(
    listener: TokioListener,
    access_token: String,
    requests: SyncSender<IpcCall>,
    mut stop: watch::Receiver<bool>,
) {
    let token = Arc::new(access_token);
    let slots = Arc::new(Semaphore::new(MAX_IPC_CONNECTIONS));
    loop {
        tokio::select! {
            changed = stop.changed() => {
                if changed.is_err() || *stop.borrow() {
                    break;
                }
            }
            accepted = listener.accept() => {
                let Ok(stream) = accepted else { continue; };
                let Ok(slot) = slots.clone().try_acquire_owned() else { continue; };
                let token = token.clone();
                let requests = requests.clone();
                tokio::spawn(async move {
                    let _slot = slot;
                    handle_connection(stream, token, requests).await;
                });
            }
        }
    }
}

async fn handle_connection(
    stream: TokioStream,
    access_token: Arc<String>,
    requests: SyncSender<IpcCall>,
) {
    let mut reader = BufReader::new(stream);
    let mut frame = Vec::new();
    let read = {
        let mut limited = (&mut reader).take((MAX_IPC_FRAME_BYTES + 1) as u64);
        tokio::time::timeout(IPC_READ_TIMEOUT, limited.read_until(b'\n', &mut frame)).await
    };
    let Ok(Ok(_)) = read else {
        return;
    };
    if frame.len() > MAX_IPC_FRAME_BYTES || !frame.ends_with(b"\n") {
        return;
    }
    let mut request: IpcRequest = match serde_json::from_slice(&frame[..frame.len() - 1]) {
        Ok(request) => request,
        Err(_) => return,
    };
    let request_id = request.request_id.clone();
    let failure = if request.protocol_version != IPC_PROTOCOL_VERSION {
        Some(DesktopError {
            code: ErrorCode::UnsupportedVersion,
            message: "This desktop MCP protocol version is not supported.".into(),
        })
    } else if request.access_token.as_bytes() != access_token.as_bytes() {
        Some(DesktopError {
            code: ErrorCode::Unauthenticated,
            message: "Calm Toad MCP is not paired with this client.".into(),
        })
    } else {
        None
    };
    request.access_token.clear();
    let response = if let Some(error) = failure {
        IpcResponse::Failure { request_id, error }
    } else {
        let (reply, result) = oneshot::channel();
        match requests.try_send(IpcCall { request, reply }) {
            Ok(()) => match tokio::time::timeout(IPC_RESPONSE_TIMEOUT, result).await {
                Ok(Ok(response)) => response,
                _ => IpcResponse::Failure {
                    request_id,
                    error: DesktopError {
                        code: ErrorCode::AppUnavailable,
                        message: "Calm Toad did not answer the request.".into(),
                    },
                },
            },
            Err(_) => IpcResponse::Failure {
                request_id,
                error: DesktopError {
                    code: ErrorCode::Busy,
                    message: "Calm Toad is busy. Try again shortly.".into(),
                },
            },
        }
    };
    let Ok(mut bytes) = serde_json::to_vec(&response) else {
        return;
    };
    if bytes.len() >= MAX_IPC_RESPONSE_BYTES {
        return;
    }
    bytes.push(b'\n');
    let stream = reader.get_mut();
    let _ = tokio::time::timeout(Duration::from_secs(5), stream.write_all(&bytes)).await;
}

#[derive(Clone, Deserialize, Serialize, PartialEq, Eq)]
pub struct IpcRequest {
    pub protocol_version: u16,
    pub request_id: String,
    pub access_token: String,
    pub command: DesktopCommand,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(tag = "command", rename_all = "snake_case")]
pub enum DesktopCommand {
    StartCrawl {
        request_key: String,
        seed_url: String,
        page_limit: usize,
        #[serde(default)]
        capture: Option<StartCrawlCapture>,
        #[serde(default)]
        depth: Option<u8>,
        #[serde(default)]
        use_sitemaps: Option<bool>,
        #[serde(default)]
        check_external_links: Option<bool>,
        #[serde(default)]
        check_accessibility: Option<bool>,
        #[serde(default)]
        extraction_rules: Vec<crate::extract::ExtractionRule>,
        /// Submitted URLs for a URL-list run instead of link discovery. Empty means a site crawl.
        #[serde(default)]
        urls: Vec<String>,
    },
    GetCrawlStatus {
        request_id: String,
    },
    ListRuns,
    CancelCrawl {
        request_id: String,
    },
    GetCrawlSummary {
        run_id: String,
    },
    ListFindings {
        run_id: String,
        filter: Option<FindingFilter>,
        cursor: Option<String>,
    },
    GetFindingEvidence {
        run_id: String,
        finding_id: String,
        cursor: Option<String>,
    },
    GetAuditReport {
        run_id: String,
    },
    ListPages {
        run_id: String,
        cursor: Option<String>,
    },
    ListLinks {
        run_id: String,
        cursor: Option<String>,
        findings_only: bool,
    },
    CompareRuns {
        baseline_run_id: String,
        current_run_id: String,
    },
    NextActions {
        run_id: String,
        cursor: Option<String>,
    },
    /// Evaluate the per-bot robots.txt AI matrix for a retained run or for provided robots.txt
    /// text on a bounded path list.
    CheckBotAccess {
        #[serde(default)]
        run_id: Option<String>,
        #[serde(default)]
        robots_txt: Option<String>,
        #[serde(default)]
        paths: Option<Vec<String>>,
    },
    ExportAgentBrief {
        run_id: String,
        format: AgentBriefFormat,
    },
    ExportCrawl {
        run_id: String,
        format: ExportFormat,
        #[serde(default)]
        destination: Option<String>,
    },
    GetExportStatus {
        export_request_id: String,
    },
    Disconnect,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(tag = "result", rename_all = "snake_case")]
#[allow(clippy::large_enum_variant)]
pub enum IpcResponse {
    Success {
        request_id: String,
        payload: DesktopPayload,
    },
    Failure {
        request_id: String,
        error: DesktopError,
    },
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(tag = "type", rename_all = "snake_case")]
#[allow(clippy::large_enum_variant)]
pub enum DesktopPayload {
    Pairing {
        connected: bool,
    },
    CrawlRequest {
        request_id: String,
        status: CrawlStatus,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        replaces_run_id: Option<String>,
        /// True when the request was an idempotent retry of a retained crawl made with the
        /// same `request_key`, `seed_url`, and `page_limit`.
        #[serde(default)]
        deduplicated: bool,
    },
    CrawlStatus {
        status: CrawlStatus,
    },
    Runs {
        runs: Vec<RunInfo>,
    },
    Pages {
        page: PagePage,
    },
    Links {
        page: LinkPage,
    },
    Comparison {
        comparison: RunComparison,
    },
    Cancellation {
        status: CrawlStatus,
    },
    CrawlSummary {
        summary: CrawlSummary,
    },
    Findings {
        page: FindingPage,
    },
    FindingEvidence {
        page: EvidencePage,
    },
    AuditReport {
        report: AuditReport,
    },
    NextActions {
        page: NextActionPage,
    },
    BotAccess {
        report: Box<BotAccessReport>,
    },
    AgentBrief {
        brief: AgentBrief,
    },
    ExportRequest {
        request_id: String,
        status: ExportStatus,
    },
    ExportStatus {
        status: ExportStatus,
    },
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ErrorCode {
    InvalidRequest,
    UnsupportedVersion,
    Unauthenticated,
    Disconnected,
    AppUnavailable,
    AppNotRunning,
    McpDisabled,
    Busy,
    Declined,
    Expired,
    StaleRun,
    NotFound,
    Unsupported,
    Internal,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct DesktopError {
    pub code: ErrorCode,
    pub message: String,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum StartCrawlCapture {
    Html,
    Browser,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum CrawlState {
    PendingApproval,
    Declined,
    Expired,
    Running,
    Completed,
    Stopped,
    Failed,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct CrawlStatus {
    pub request_id: String,
    pub state: CrawlState,
    pub run_id: Option<String>,
    pub site: String,
    pub page_limit: usize,
    pub captured_pages: usize,
    pub stop_reason: Option<String>,
}

/// One retained crawl run, newest first in `list_runs`. The current run plus the three most
/// recent replaced runs stay readable by `run_id`.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct RunInfo {
    pub run_id: String,
    pub site: String,
    pub outcome: String,
    pub page_limit: usize,
    pub captured_pages: usize,
    pub findings_count: usize,
    pub affected_urls: usize,
    pub fix_first: usize,
    pub fix_next: usize,
    pub polish: usize,
    pub is_current: bool,
    #[serde(default)]
    pub started_utc: Option<String>,
    #[serde(default)]
    pub finished_utc: Option<String>,
    #[serde(default)]
    pub stop_reason: Option<String>,
    #[serde(default)]
    pub capture: String,
    #[serde(default)]
    pub accessibility_checked: bool,
    #[serde(default)]
    pub external_links_checked: bool,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct CrawlSummary {
    pub run_id: String,
    pub site: String,
    pub page_limit: usize,
    pub outcome: String,
    /// Per-category URL counts derived from the same findings as `list_findings`.
    pub counts: OverviewCounts,
    pub coverage: CoverageSummary,
    /// One entry per finding with its affected count and priority, derived from the same
    /// review list as `list_findings`.
    #[serde(default)]
    pub findings: Vec<FindingCount>,
    #[serde(default)]
    pub started_utc: Option<String>,
    #[serde(default)]
    pub finished_utc: Option<String>,
    #[serde(default)]
    pub stop_reason: Option<String>,
    #[serde(default)]
    pub capture: String,
    #[serde(default)]
    pub accessibility_checked: bool,
    #[serde(default)]
    pub external_links_checked: bool,
    #[serde(default)]
    pub depth: u8,
    #[serde(default)]
    pub use_sitemaps: bool,
    #[serde(default)]
    pub url_list_mode: bool,
    #[serde(default)]
    pub submitted_urls: usize,
    /// Names of the custom extraction rules frozen into this run.
    #[serde(default)]
    pub extraction_rules: Vec<String>,
    /// AI & agent-readiness summary derived from the same run data as findings (robots AI
    /// matrix, snippet/archive directives, hidden prompt-injection scan, raw-vs-rendered diff).
    #[serde(default)]
    pub ai_readiness: Option<AiReadinessSummary>,
}

/// Compact AI-readiness summary for one run, derived from the same evidence as findings.
/// Counts cover only what was actually inspected; partial coverage is stated, never clean.
#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
pub struct AiReadinessSummary {
    /// Per-bot AI matrix from the captured robots.txt, when one was fetched.
    #[serde(default)]
    pub robots_matrix: Option<RobotsMatrixSummary>,
    /// Pages where the snippet/archive or hidden-text checks ran (complete or partial).
    pub pages_scanned: usize,
    /// Pages where an AI page check is partial or unavailable; no clean result is claimed.
    pub pages_partial: usize,
    pub snippet_blocked_pages: usize,
    pub copilot_limited_pages: usize,
    pub hidden_injection_pages: usize,
    pub hidden_injection_findings: usize,
    /// Pages where both raw source HTML and the rendered DOM were captured for comparison.
    pub dom_diff_pages: usize,
    pub dom_diff_changed_pages: usize,
    pub coverage_notes: Vec<String>,
}

/// Blocked bot agents per purpose group from the captured robots.txt.
#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
pub struct RobotsMatrixSummary {
    pub paths: Vec<String>,
    pub search_and_answers_blocked: Vec<String>,
    pub user_fetch_blocked: Vec<String>,
    pub model_training_blocked: Vec<String>,
    pub truncated: bool,
}

/// Outcome of `check_bot_access`: the per-bot AI matrix for tested paths with deciding rules.
#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
pub struct BotAccessReport {
    /// "run" when evaluated from a retained run's robots.txt, "robots_txt" for provided text.
    pub source: String,
    #[serde(default)]
    pub run_id: Option<String>,
    #[serde(default)]
    pub site: Option<String>,
    /// "provided", "key_paths" or "key_and_crawled_paths".
    pub path_source: String,
    pub paths: Vec<String>,
    pub robots_bytes: usize,
    /// True when robots.txt parsing or the path cap was hit; some rules or paths were not
    /// evaluated and the matrix is partial.
    pub truncated: bool,
    pub summary: BotAccessSummary,
    pub bots: Vec<BotAccessBot>,
    pub snippets: Vec<BotAccessSnippet>,
    pub caveats: Vec<String>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
pub struct BotAccessSummary {
    pub total_bots: usize,
    pub blocked_bots: usize,
    pub fully_blocked_bots: usize,
    pub search_and_answers_total: usize,
    pub search_and_answers_blocked: usize,
    pub user_fetch_total: usize,
    pub user_fetch_blocked: usize,
    pub model_training_total: usize,
    pub model_training_blocked: usize,
}

/// One deciding robots.txt rule shared by the tested paths it decided for a bot.
#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
pub struct BotAccessRule {
    /// "allow", "disallow" or "no_matching_rule".
    pub kind: String,
    pub pattern: String,
    pub rule_line: usize,
    pub user_agent: String,
    pub user_agent_line: usize,
    /// "specific_rule", "fallback_rule", "wildcard_rule" or "no_matching_rule".
    pub basis: String,
    /// Tested paths this rule decided.
    pub paths: Vec<String>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
pub struct BotAccessBot {
    pub agent: String,
    pub vendor: String,
    /// "search_and_answers", "user_fetch" or "model_training".
    pub group: String,
    pub group_label: String,
    pub summary: String,
    pub blocked_paths: Vec<String>,
    pub allowed_paths: Vec<String>,
    /// Deciding rules for the blocked paths.
    pub blocked_rules: Vec<BotAccessRule>,
    /// Deciding rules for allowed paths, including paths allowed by default (no matching rule).
    pub allow_rules: Vec<BotAccessRule>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
pub struct BotAccessSnippet {
    pub id: String,
    pub title: String,
    pub already_in_place: bool,
    pub text: String,
    pub note: String,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
pub struct OverviewCounts {
    pub pages: usize,
    pub response: usize,
    pub indexing: usize,
    pub titles: usize,
    pub meta_descriptions: usize,
    pub h1: usize,
    pub canonicals: usize,
    pub images: usize,
    pub links: usize,
    pub sitemaps: usize,
    pub accessibility: usize,
    pub structured_data: usize,
    pub content: usize,
    /// Distinct affected URLs per category (overlapping findings counted once).
    #[serde(default)]
    pub response_unique: usize,
    #[serde(default)]
    pub indexing_unique: usize,
    #[serde(default)]
    pub titles_unique: usize,
    #[serde(default)]
    pub meta_descriptions_unique: usize,
    #[serde(default)]
    pub h1_unique: usize,
    #[serde(default)]
    pub canonicals_unique: usize,
    #[serde(default)]
    pub images_unique: usize,
    #[serde(default)]
    pub links_unique: usize,
    #[serde(default)]
    pub sitemaps_unique: usize,
    #[serde(default)]
    pub accessibility_unique: usize,
    #[serde(default)]
    pub structured_data_unique: usize,
    #[serde(default)]
    pub content_unique: usize,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct FindingCount {
    pub key: String,
    pub category: FindingCategory,
    pub title: String,
    /// Distinct URL evidence count implicated by this finding.
    pub affected_urls: usize,
    /// Count in the finding's own unit (pages, files, URLs, bots, occurrences).
    #[serde(default)]
    pub affected: usize,
    #[serde(default)]
    pub unit: String,
    pub priority: FindingPriority,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
pub struct CoverageSummary {
    pub incomplete: bool,
    pub notes: Vec<String>,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum FindingFilter {
    All,
    Response,
    Indexing,
    Titles,
    MetaDescriptions,
    H1,
    Canonicals,
    Images,
    Links,
    Accessibility,
    StructuredData,
    Content,
    Sitemaps,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum FindingCategory {
    Response,
    Indexing,
    Titles,
    MetaDescriptions,
    H1,
    Canonicals,
    Images,
    Links,
    Accessibility,
    StructuredData,
    Content,
    Sitemaps,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct FindingPage {
    pub run_id: String,
    pub items: Vec<FindingSummary>,
    pub next_cursor: Option<String>,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum FindingPriority {
    FixFirst,
    FixNext,
    Polish,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum EvidenceMode {
    /// The finding has URL evidence items.
    Urls,
    /// The finding is a summary-only tally with no URL-level evidence.
    SummaryOnly,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct FindingSummary {
    pub id: String,
    pub category: FindingCategory,
    pub url: String,
    pub title: Option<String>,
    pub summary: String,
    /// Distinct URL evidence count implicated by this finding.
    pub affected_urls: usize,
    /// Count in the finding's own unit (pages, files, URLs, bots, occurrences).
    #[serde(default)]
    pub affected: usize,
    #[serde(default)]
    pub unit: String,
    pub priority: FindingPriority,
    pub fix_steps: Vec<String>,
    pub evidence_mode: EvidenceMode,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct EvidencePage {
    pub run_id: String,
    pub finding_id: String,
    pub items: Vec<UrlEvidence>,
    pub next_cursor: Option<String>,
    pub evidence_mode: EvidenceMode,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct AuditReport {
    pub run_id: String,
    pub markdown: String,
    pub truncated: bool,
}

/// One check that did not run or did not finish for a crawl, kept separate from findings.
#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum CoverageGapState {
    /// The check was not run in this crawl.
    NotRun,
    /// The check started but did not finish, or coverage was incomplete.
    Incomplete,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct CoverageGap {
    pub label: String,
    pub state: CoverageGapState,
    pub detail: String,
}

/// One ranked finding in the `next_actions` queue, derived from the same Overview/Issues
/// priority order and finding ids as `list_findings`.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct NextAction {
    /// 1-based rank across the whole queue, stable across pages.
    pub rank: usize,
    pub finding_id: String,
    pub key: String,
    pub category: FindingCategory,
    pub title: String,
    pub priority: FindingPriority,
    /// Count in the finding's own unit (pages, files, URLs, bots, occurrences).
    pub affected: usize,
    pub unit: String,
    /// Distinct URL evidence count implicated by this finding.
    pub affected_urls: usize,
    /// Count text from Overview (for example "3 of 12 pages").
    pub affected_text: String,
    pub evidence_mode: EvidenceMode,
    /// Plain-language reason from Overview why the finding matters.
    pub why: String,
    /// The single next step to start with.
    pub next_step: String,
    /// Representative URL from the finding.
    pub url: String,
    /// True when one shared template likely produces the finding.
    pub site_wide: bool,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
pub struct NextActionCounts {
    pub total: usize,
    pub fix_first: usize,
    pub fix_next: usize,
    pub polish: usize,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct NextActionPage {
    pub run_id: String,
    pub site: String,
    pub outcome: String,
    pub coverage: CoverageSummary,
    /// Checks that were not run or did not finish, in addition to `coverage.notes`.
    #[serde(default)]
    pub gaps: Vec<CoverageGap>,
    pub counts: NextActionCounts,
    pub items: Vec<NextAction>,
    pub next_cursor: Option<String>,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum AgentBriefFormat {
    Markdown,
    Json,
}

/// Inline agent-ready brief returned directly (no save dialog), bounded by the desktop.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct AgentBrief {
    pub run_id: String,
    pub format: AgentBriefFormat,
    pub content: String,
    pub truncated: bool,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct UrlEvidence {
    pub url: String,
    pub facts: Vec<EvidenceFact>,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct EvidenceFact {
    pub label: String,
    pub value: String,
}

/// One captured page's compact inventory and diagnostics for `list_pages`.
#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
pub struct PageInfo {
    pub url: String,
    pub status: u16,
    pub content_type: String,
    pub title: String,
    pub meta_description: String,
    pub h1s: Vec<String>,
    pub h1_count: usize,
    pub canonical: String,
    pub words: usize,
    pub depth: u8,
    pub indexability: String,
    pub og_title: String,
    pub og_description: String,
    pub og_image: String,
    pub html_lang: String,
    pub images: usize,
    pub images_missing_alt: usize,
    pub error: String,
    pub in_sitemap: bool,
    #[serde(default)]
    pub extraction: Vec<PageExtraction>,
    #[serde(default)]
    pub accessibility_state: String,
    #[serde(default)]
    pub accessibility_violations: usize,
    #[serde(default)]
    pub accessibility_needs_review: usize,
    /// Coverage of the snippet/archive directive audit on this page (Complete, Partial,
    /// Not applicable, Unavailable). A partial or unavailable state is never a clean result.
    #[serde(default)]
    pub ai_snippet_state: String,
    /// Coverage of the hidden prompt-injection scan on this page.
    #[serde(default)]
    pub ai_injection_state: String,
    #[serde(default)]
    pub ai_snippet_blocked: bool,
    #[serde(default)]
    pub ai_copilot_limited: bool,
    #[serde(default)]
    pub ai_hidden_injection_findings: usize,
    /// Raw HTML vs browser-rendered DOM comparison when both documents were captured.
    #[serde(default)]
    pub ai_dom_diff: String,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
pub struct PageExtraction {
    pub rule_id: String,
    pub name: String,
    pub state: String,
    pub values: Vec<String>,
    pub limited: bool,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct PagePage {
    pub run_id: String,
    pub items: Vec<PageInfo>,
    pub next_cursor: Option<String>,
}

/// One observed anchor occurrence for `list_links`.
#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
pub struct LinkInfo {
    pub source_url: String,
    pub raw_href: String,
    pub resolved_url: String,
    pub anchor: String,
    pub fragment: String,
    pub stage: String,
    pub state: String,
    pub reason: String,
    pub status: Option<u16>,
    pub final_url: String,
    pub redirect_chain: Vec<String>,
    pub skip_reason: String,
    pub is_finding: bool,
    pub is_incomplete: bool,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct LinkPage {
    pub run_id: String,
    pub findings_only: bool,
    pub total_occurrences: usize,
    pub matched: usize,
    pub items: Vec<LinkInfo>,
    pub next_cursor: Option<String>,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct ComparisonCoverage {
    pub baseline_incomplete: bool,
    pub current_incomplete: bool,
    pub baseline_notes: Vec<String>,
    pub current_notes: Vec<String>,
    pub baseline_page_limit: usize,
    pub current_page_limit: usize,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct CompareFinding {
    pub key: String,
    pub category: FindingCategory,
    pub title: String,
    pub priority: FindingPriority,
    pub affected: usize,
    pub unit: String,
    pub affected_urls: usize,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct ChangedFinding {
    pub key: String,
    pub category: FindingCategory,
    pub title: String,
    pub priority: FindingPriority,
    pub baseline_affected: usize,
    pub current_affected: usize,
    pub baseline_affected_urls: usize,
    pub current_affected_urls: usize,
    pub added_urls: Vec<String>,
    pub removed_urls: Vec<String>,
    pub added_urls_total: usize,
    pub removed_urls_total: usize,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct RunComparison {
    pub baseline_run_id: String,
    pub current_run_id: String,
    pub baseline_site: String,
    pub current_site: String,
    pub sites_match: bool,
    pub baseline_outcome: String,
    pub current_outcome: String,
    pub baseline_captured_pages: usize,
    pub current_captured_pages: usize,
    pub page_delta: i64,
    pub baseline_findings: usize,
    pub current_findings: usize,
    pub finding_delta: i64,
    pub coverage: ComparisonCoverage,
    pub added: Vec<CompareFinding>,
    pub removed: Vec<CompareFinding>,
    pub changed: Vec<ChangedFinding>,
    pub unchanged: usize,
    /// Set when sites differ, coverage is partial, or crawl options differ, so differences may
    /// not be site changes.
    #[serde(default)]
    pub warning: Option<String>,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ExportFormat {
    Csv,
    Html,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ExportState {
    Preparing,
    AwaitingDestination,
    Writing,
    Completed,
    Cancelled,
    Failed,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct ExportStatus {
    pub request_id: String,
    pub run_id: String,
    pub format: ExportFormat,
    pub state: ExportState,
    pub message: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::desktop_mcp_adapter::{DesktopTransport, SessionFileTransport};

    #[test]
    fn corrupt_or_stale_session_file_does_not_block_pairing() {
        let dir = tempfile::tempdir().expect("temp dir");
        let path = dir.path().join(CONNECTION_FILE_NAME);
        fs::write(&path, b"not an endpoint").expect("stale file");
        let endpoint = IpcEndpoint {
            protocol_version: IPC_PROTOCOL_VERSION,
            socket_name: format!("calmtoad-test-{}", uuid::Uuid::new_v4().simple()),
            access_token: "secret".into(),
        };

        write_endpoint(&path, &endpoint).expect("replace stale session");

        let stored: IpcEndpoint = serde_json::from_slice(&fs::read(path).expect("read endpoint"))
            .expect("valid endpoint");
        assert_eq!(stored, endpoint);
    }

    #[test]
    fn a_live_session_file_is_never_replaced() {
        let dir = tempfile::tempdir().expect("temp dir");
        let path = dir.path().join(CONNECTION_FILE_NAME);
        let (mut service, _calls) =
            ServiceHandle::start_at(path.clone()).expect("start live service");
        let endpoint: IpcEndpoint =
            serde_json::from_slice(&fs::read(&path).expect("read endpoint"))
                .expect("valid endpoint");

        assert!(existing_session_is_live(&path));
        let replacement = IpcEndpoint {
            access_token: "replacement".into(),
            ..endpoint.clone()
        };
        assert_eq!(
            write_endpoint(&path, &replacement)
                .expect_err("active owner must be preserved")
                .kind(),
            io::ErrorKind::AddrInUse
        );
        let stored: IpcEndpoint = serde_json::from_slice(&fs::read(&path).expect("read endpoint"))
            .expect("valid endpoint");
        assert_eq!(stored, endpoint);
        service.disconnect();
    }

    #[test]
    fn running_service_authenticates_the_adapter_and_revokes_on_disconnect() {
        let dir = tempfile::tempdir().expect("temp dir");
        let path = dir.path().join(CONNECTION_FILE_NAME);
        let (mut service, calls) = ServiceHandle::start_at(path.clone()).expect("start service");
        let request = IpcRequest {
            protocol_version: IPC_PROTOCOL_VERSION,
            request_id: "request-1".into(),
            access_token: "placeholder".into(),
            command: DesktopCommand::GetCrawlStatus {
                request_id: "crawl-1".into(),
            },
        };
        let exchange = thread::spawn(move || {
            SessionFileTransport::new(path)
                .exchange(request)
                .expect("authenticated exchange")
        });

        let call = calls
            .recv_timeout(Duration::from_secs(2))
            .expect("request delivered to app thread");
        assert_eq!(call.request.request_id, "request-1");
        assert!(
            call.request.access_token.is_empty(),
            "token must not reach UI state"
        );
        call.reply
            .send(IpcResponse::Success {
                request_id: "request-1".into(),
                payload: DesktopPayload::CrawlStatus {
                    status: CrawlStatus {
                        request_id: "crawl-1".into(),
                        state: CrawlState::Running,
                        run_id: Some("run-1".into()),
                        site: "https://example.com/".into(),
                        page_limit: 40,
                        captured_pages: 3,
                        stop_reason: None,
                    },
                },
            })
            .expect("send app response");
        assert!(matches!(
            exchange.join().expect("transport response"),
            IpcResponse::Success { .. }
        ));

        service.disconnect();
        assert!(!dir.path().join(CONNECTION_FILE_NAME).exists());
    }
}
