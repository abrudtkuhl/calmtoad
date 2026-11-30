//! Typed, versioned protocol shared by the desktop-owned MCP service and its stdio adapter.
//!
//! The adapter forwards one JSON request per line over the authenticated local connection. The
//! app is authoritative for pairing, approval, crawling, evidence projection, and file export.

use serde::{Deserialize, Serialize};

pub const IPC_PROTOCOL_VERSION: u16 = 1;
pub const CONNECTION_FILE_NAME: &str = "desktop-mcp-session.json";
pub const MAX_IPC_FRAME_BYTES: usize = 256 * 1024;
pub const MAX_PAGE_SIZE: usize = 50;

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

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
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
    },
    GetCrawlStatus {
        request_id: String,
    },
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
    ExportCrawl {
        run_id: String,
        format: ExportFormat,
    },
    GetExportStatus {
        export_request_id: String,
    },
    Disconnect,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(tag = "result", rename_all = "snake_case")]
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
pub enum DesktopPayload {
    Pairing {
        connected: bool,
    },
    CrawlRequest {
        request_id: String,
        status: CrawlStatus,
    },
    CrawlStatus {
        status: CrawlStatus,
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

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct CrawlSummary {
    pub run_id: String,
    pub site: String,
    pub page_limit: usize,
    pub outcome: String,
    pub counts: OverviewCounts,
    pub coverage: CoverageSummary,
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
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct FindingPage {
    pub run_id: String,
    pub items: Vec<FindingSummary>,
    pub next_cursor: Option<String>,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct FindingSummary {
    pub id: String,
    pub category: FindingFilter,
    pub url: String,
    pub title: Option<String>,
    pub summary: String,
    pub affected_urls: usize,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct EvidencePage {
    pub run_id: String,
    pub finding_id: String,
    pub items: Vec<UrlEvidence>,
    pub next_cursor: Option<String>,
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

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ExportFormat {
    Csv,
    Html,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ExportState {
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
