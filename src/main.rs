//! A desktop SEO spider: crawl one host, then open the views people use first.
//!
//! Internal URLs, titles, meta descriptions, H1s, response codes, canonicals, image alt text,
//! internal links, and the URLs a site's sitemaps list. `cargo run` opens the window. `cargo run -- --snap shots/sample.png --scene sample --size 1180x740`
//! renders it headless.

use std::borrow::Cow;
use std::cell::{Ref, RefCell};
use std::collections::{HashMap, HashSet};
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, mpsc};
use std::time::{Duration, Instant};

use calmtoad::accessibility;
use calmtoad::content::{self, ContentAnalysis, ContentEvidence, ContentInput};
use calmtoad::crawl;
use calmtoad::crawl::{
    Audit, ContentCheck, Counts, CrawlOutcome, DEFAULT_MAX_PAGES, FieldIssueKind, H1IssueKind,
    Limits, MAX_DEPTH, Page, auditable, canonical_issue, content_issue, counts_with, h1_issue,
    h1_issue_kind, image_issue, links_issue, meta_issue, meta_issue_kind, redirect_issue,
    response_issue, title_issue, title_issue_kind,
};
use calmtoad::extract::{self, ExtractionRule};
use calmtoad::indexability::{
    Assessment, CaptureInfo, CaptureMode, EvidenceStage, FindingCode, Label, ReadState,
    RenderSummary, Severity,
};
use calmtoad::inventory;
use calmtoad::links::{LinkCheckResult, LinkOccurrence};
use calmtoad::render::{self, RenderMode, RenderState, SourceState};
use calmtoad::sitemap::{FileState, SitemapFile, SitemapKind, SitemapReport, SitemapUrl, UrlState};
use calmtoad::structured_data;
use calmtoad::update;
use calmtoad::url_list::{
    self, InputFormat, ListCheck, Outcome as ListOutcome, Preview as ListPreview,
};
use rune::tooling::AppSpec;
use rune::{
    Align, Color, Cx, El, FileDialogOptions, Icon, Key, KeyEvent, MenuItem, ScrollSpec, Shortcut,
    TextCase, TextEdit, TextStyle, Tx, Waker, col, el, icon, row, text,
};
use rune_kit::{
    Button, ButtonVariant, Cell, Checkbox, ControlSize, IconButton, IconButtonVariant, Kit, Menu,
    SegmentedControl, SortDir, Table, TableColumn, TableState, TableStyle, root,
};
use scraper::Html;

mod issues;
mod overview;
mod report;
mod theme;

use overview::{
    CheckRow, CheckStatus, CoverageRow, OptionalRow, OverviewCounts, OverviewGroup, OverviewModel,
    ReviewCandidate, ReviewTarget, Signal,
};

static TOAD_MARK: Icon = Icon {
    name: "toad-mark",
    view: 16.0,
    body: r##"<path fill="#173821" d="M4 0h2v1h4V0h2v2h2v2h1v6h-1v2h-2v2h-2v1H6v-1H4v-2H2v-2H1V4h1V2h2z"/><path fill="#32c768" d="M4 2h2v2h4V2h2v2h2v6h-2v2h-2v1H6v-1H4v-2H2V4h2z"/><path fill="#a4f18c" d="M4 2h2v2H4zm6 0h2v2h-2zM3 5h2v1H3zM11 5h2v1h-2z"/><path fill="#f0f2ef" d="M4 2h2v3H4zm6 0h2v3h-2z"/><path fill="#102317" d="M5 3h1v2H5zm6 0h1v2h-1zM7 6h1v1H7zm2 0h1v1H9zM5 8h6v1h1v1h-2v1H6v-1H4V9h1z"/><path fill="#228c47" d="M3 9h2v1H3zm8 0h2v1h-2zM4 11h2v1H4zm6 0h2v1h-2z"/>"##,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Tab {
    Overview,
    /// Every ranked finding with why it matters, how to fix it and the affected URLs.
    Issues,
    Internal,
    Titles,
    Meta,
    H1,
    Response,
    Canonical,
    Images,
    Links,
    Sitemaps,
    /// Source-row coverage for a URL-list run. Hidden during ordinary site crawls.
    Coverage,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SitemapView {
    Urls,
    Files,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum LinksView {
    Pages,
    Evidence,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum InternalView {
    Urls,
    DuplicateContent,
    StructuredData,
    Accessibility,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum StructuredView {
    Pages,
    Blocks,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AccessibilityView {
    Pages,
    Rules,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DuplicateSubview {
    SameText,
    Similar,
    NotCompared,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ContentPhase {
    Idle,
    Preparing,
    Running,
    Ready,
    Cancelled,
    Failed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum InventoryScope {
    All,
    VisibleInternal,
}

/// What the results toolbar is asking to see.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CheckFilter {
    All,
    Findings,
    Incomplete,
}

impl CheckFilter {
    fn label(self) -> &'static str {
        match self {
            Self::All => "All",
            Self::Findings => "Findings",
            Self::Incomplete => "Incomplete",
        }
    }

    fn help(self) -> &'static str {
        match self {
            Self::All => "Every URL in this view",
            Self::Findings => "URLs with a known finding or confirmed state in this view",
            Self::Incomplete => "URLs whose capture or check did not finish",
        }
    }
}

/// Search, filter, sort and selection for one tab or sitemap view.
struct ViewState {
    query: TextEdit,
    filter: CheckFilter,
    sort: (String, SortDir),
    /// The URL or sitemap-file URL the inspector is following, when still visible.
    selected: Option<String>,
}

impl ViewState {
    fn new(sort_column: &str) -> Self {
        Self {
            query: TextEdit::new(""),
            filter: CheckFilter::All,
            sort: (sort_column.to_string(), SortDir::Ascending),
            selected: None,
        }
    }
}

/// Concise field-adjacent setup errors, kept until the next valid start.
#[derive(Default)]
struct FieldErrors {
    url: String,
    pages: String,
    depth: String,
    setup: String,
}

impl FieldErrors {
    fn any(&self) -> bool {
        !self.url.is_empty()
            || !self.pages.is_empty()
            || !self.depth.is_empty()
            || !self.setup.is_empty()
    }

    fn summary(&self) -> String {
        [&self.url, &self.pages, &self.depth, &self.setup]
            .into_iter()
            .filter(|message| !message.is_empty())
            .cloned()
            .collect::<Vec<_>>()
            .join(" · ")
    }

    fn clear(&mut self) {
        self.url.clear();
        self.pages.clear();
        self.depth.clear();
        self.setup.clear();
    }
}

/// The settings and seed one crawl actually used, kept apart from the next-run controls.
#[derive(Clone, Debug)]
struct RunContext {
    seed: String,
    host: String,
    limits: Limits,
    rendering: RenderMode,
    sitemaps: bool,
    check_links: bool,
    accessibility: bool,
    started_utc: String,
    extraction_rules: Vec<ExtractionRule>,
    /// Submitted input rows for a URL-list run; zero for an ordinary site crawl.
    list_total: usize,
}

/// The workflow state of the current crawl.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum RunPhase {
    #[default]
    Ready,
    Preparing,
    Crawling,
    Stopping,
    Completed,
    Stopped,
    Limited,
    Failed,
    Blocked,
}

impl RunPhase {
    fn active(self) -> bool {
        matches!(self, Self::Preparing | Self::Crawling | Self::Stopping)
    }

    fn label(self) -> &'static str {
        match self {
            Self::Ready => "Ready",
            Self::Preparing => "Preparing",
            Self::Crawling => "Crawling",
            Self::Stopping => "Stopping",
            Self::Completed => "Completed",
            Self::Stopped => "Stopped",
            Self::Limited => "Page limit",
            Self::Failed => "Failed",
            Self::Blocked => "Blocked",
        }
    }
}

/// The zero-based window each inspector relation list is showing. Only one bounded window is
/// mounted at a time; these values never accumulate rows.
#[derive(Clone, Copy, Debug, Default)]
struct RelationPages {
    peers: usize,
    h1: usize,
    inbound: usize,
    outbound: usize,
    structured_types: usize,
    structured_duplicates: usize,
    accessibility_pages: usize,
}

const RELATION_PAGE: usize = 25;

fn relation_window(page: usize, total: usize) -> (usize, usize) {
    let last_page = total.saturating_sub(1) / RELATION_PAGE;
    let start = page.min(last_page).saturating_mul(RELATION_PAGE);
    let end = start.saturating_add(RELATION_PAGE).min(total);
    (start, end)
}

/// Retained rows are append-only during a crawl. Every replacement or evidence/audit update
/// bumps the revision, so cached indices can never refer to a previous dataset.
#[derive(Default)]
struct PagePositions {
    revision: u64,
    len: usize,
    by_url: HashMap<String, usize>,
}

#[derive(Default)]
struct InspectorRelations {
    key: Option<(u64, usize, Tab, String)>,
    peers: Vec<usize>,
    inbound: Vec<usize>,
    /// Indices into the selected page's links, deduplicated and stably broken-first.
    outbound: Vec<usize>,
    has_broken: bool,
    #[cfg(test)]
    builds: usize,
}

#[derive(Clone, Copy)]
enum RelationCopy {
    Peers(Tab),
    Incoming,
    Outgoing,
    H1,
}

fn invalidate_inspector(state: &mut State) {
    state.pages_revision = state.pages_revision.wrapping_add(1);
    state.page_positions.get_mut().by_url.clear();
    state.inspector_relations.get_mut().key = None;
}

fn reset_inspector_dataset(state: &mut State) {
    invalidate_inspector(state);
    state.relation_pages = RelationPages::default();
    state.relation_identity = None;
    state.selection_epoch = state.selection_epoch.wrapping_add(1);
}

fn page_positions(state: &State) -> Ref<'_, HashMap<String, usize>> {
    {
        let mut cache = state.page_positions.borrow_mut();
        if cache.revision != state.pages_revision || cache.len != state.pages.len() {
            cache.by_url.clear();
            for (index, page) in state.pages.iter().enumerate() {
                // Preserve the old first-match URL lookup even for repeated input rows.
                cache.by_url.entry(page.url.clone()).or_insert(index);
            }
            cache.revision = state.pages_revision;
            cache.len = state.pages.len();
        }
    }
    Ref::map(state.page_positions.borrow(), |cache| &cache.by_url)
}

fn inspector_relations<'a>(state: &'a State, page: &Page, tab: Tab) -> Ref<'a, InspectorRelations> {
    let matches = state.inspector_relations.borrow().key.as_ref().is_some_and(
        |(revision, len, cached_tab, url)| {
            *revision == state.pages_revision
                && *len == state.pages.len()
                && *cached_tab == tab
                && *url == page.url
        },
    );
    if !matches {
        let positions = page_positions(state);
        let peers = match tab {
            Tab::Titles => state.audit.title_duplicate_peers(&state.pages, page),
            Tab::Meta => state.audit.meta_duplicate_peers(&state.pages, page),
            Tab::H1 => state.audit.h1_duplicate_peers(&state.pages, page),
            _ => Vec::new(),
        }
        .into_iter()
        .filter_map(|peer| positions.get(&peer.url).copied())
        .collect();
        let mut inbound = Vec::new();
        let mut outbound = Vec::new();
        let mut has_broken = false;
        if tab == Tab::Links {
            inbound = state
                .audit
                .inbound_sources(&state.pages, page)
                .into_iter()
                .filter_map(|source| positions.get(&source.url).copied())
                .collect();
            let mut seen = HashSet::new();
            outbound = page
                .links
                .iter()
                .enumerate()
                .filter_map(|(index, link)| seen.insert(link.as_str()).then_some(index))
                .collect();
            let broken = |index: &usize| {
                positions
                    .get(&page.links[*index])
                    .and_then(|index| state.pages.get(*index))
                    .is_some_and(|page| page.status == 0 || page.status >= 400)
            };
            has_broken = outbound.iter().any(broken);
            outbound.sort_by_key(|index| !broken(index));
        }
        let mut cache = state.inspector_relations.borrow_mut();
        cache.key = Some((
            state.pages_revision,
            state.pages.len(),
            tab,
            page.url.clone(),
        ));
        cache.peers = peers;
        cache.inbound = inbound;
        cache.outbound = outbound;
        cache.has_broken = has_broken;
        #[cfg(test)]
        {
            cache.builds += 1;
        }
    }
    state.inspector_relations.borrow()
}

/// Full relation text is only materialized when Copy is pressed, never while painting a row.
fn relation_copy(state: &State, source_url: &str, kind: RelationCopy) -> String {
    let Some(page) = page_by_url(state, source_url) else {
        return String::new();
    };
    if matches!(kind, RelationCopy::H1) {
        return page.h1s.join("\n");
    }
    let tab = match kind {
        RelationCopy::Peers(tab) => tab,
        _ => Tab::Links,
    };
    let relations = inspector_relations(state, page, tab);
    match kind {
        RelationCopy::Peers(_) => relations
            .peers
            .iter()
            .map(|index| state.pages[*index].url.as_str())
            .collect::<Vec<_>>()
            .join("\n"),
        RelationCopy::Incoming => relations
            .inbound
            .iter()
            .map(|index| state.pages[*index].url.as_str())
            .collect::<Vec<_>>()
            .join("\n"),
        RelationCopy::Outgoing => relations
            .outbound
            .iter()
            .map(|index| page.links[*index].as_str())
            .collect::<Vec<_>>()
            .join("\n"),
        RelationCopy::H1 => unreachable!(),
    }
}

fn sync_relation_selection(state: &mut State, selected: Option<&str>) {
    let slot = view_slot(state.tab, state.sitemap_view);
    let changed = match (&state.relation_identity, selected) {
        (Some((previous_slot, previous)), Some(selected)) => {
            *previous_slot != slot || previous != selected
        }
        (None, None) => false,
        _ => true,
    };
    if changed {
        state.relation_pages = RelationPages::default();
        state.selection_epoch = state.selection_epoch.wrapping_add(1);
        state.relation_identity = selected.map(|url| (slot, url.to_string()));
    }
}

/// Counts for the active view, independent of the search query.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct ViewCounts {
    total: usize,
    findings: usize,
    incomplete: usize,
}

/// The same set the Sitemaps URLs Incomplete filter shows.
fn sitemap_incomplete(report: &SitemapReport) -> usize {
    report
        .urls
        .iter()
        .filter(|entry| sitemap_url_incomplete(entry))
        .count()
}

/// Known file findings, excluding guessed absence and pending discovery.
fn sitemap_file_findings(report: &SitemapReport) -> usize {
    report
        .files
        .iter()
        .filter(|file| sitemap_file_has_finding(file))
        .count()
}

static OPEN_LINK: Icon = Icon {
    name: "open-link",
    view: 16.0,
    body: r#"<path d="M9 3h4v4M13 3L7 9M12 9v4H3V4h4" fill="none" stroke="currentColor" stroke-linecap="round" stroke-linejoin="round"/>"#,
};
static DETAILS_PANEL: Icon = Icon {
    name: "details-panel",
    view: 16.0,
    body: r#"<rect x="1.5" y="2" width="13" height="12" rx="1" fill="none" stroke="currentColor"/><path d="M10 2v12" stroke="currentColor"/>"#,
};

enum CrawlEvent {
    Page(Box<Page>),
    SitemapFile(SitemapFile),
    SitemapUrl(SitemapUrl),
    SitemapPartial(String),
    SitemapDone,
    LinkCheckStarted(usize),
    LinkCheck(String, LinkCheckResult),
    ListCheck(ListCheck),
    /// The controlled browser process failed to start. This is setup, not a page/domain
    /// failure, so the Browser strip can offer Retry, Choose browser…, and Use HTML.
    BrowserSetupFailed(String),
    Done(String, Box<SitemapReport>, CrawlOutcome),
}

struct CrawlJob {
    rx: mpsc::Receiver<CrawlEvent>,
    cancel: Arc<AtomicBool>,
    /// A Stop has been requested; the worker may still be finishing.
    stopping: bool,
}

/// One page's structured-data facts, shared into background filters/sorts without cloning
/// report evidence. URLs are `Arc<str>` so a worker snapshot copies pointers, not strings.
#[derive(Clone, Debug)]
struct StructuredPageFact {
    url: Arc<str>,
    report: Arc<structured_data::PageReport>,
}

/// A queued or running Structured pages/blocks refresh. The page snapshot is built in bounded
/// poll steps; filtering and sorting then run on a worker with an owned pointer-only snapshot.
struct StructuredRefreshJob {
    generation: u64,
    epoch: u64,
    view: StructuredView,
    query: String,
    filter: CheckFilter,
    sort: (String, SortDir),
    pages_len: usize,
    cancel: Arc<AtomicBool>,
    /// Test-only gate that holds a spawned worker before it touches its snapshot, proving the
    /// snapshot lease is owned by the allocation rather than the UI job.
    pause: Option<Arc<WorkerGate>>,
    rx: Option<mpsc::Receiver<StructuredRefreshOutcome>>,
}

struct WorkerGate {
    open: Mutex<bool>,
    ready: Condvar,
    entered: AtomicBool,
}

impl WorkerGate {
    #[cfg(test)]
    fn closed() -> Self {
        Self {
            open: Mutex::new(false),
            ready: Condvar::new(),
            entered: AtomicBool::new(false),
        }
    }

    fn wait(&self) {
        self.entered.store(true, Ordering::Relaxed);
        let mut open = self.open.lock().unwrap();
        while !*open {
            open = self.ready.wait(open).unwrap();
        }
    }

    #[cfg(test)]
    fn has_entered(&self) -> bool {
        self.entered.load(Ordering::Relaxed)
    }

    #[cfg(test)]
    fn open(&self) {
        *self.open.lock().unwrap() = true;
        self.ready.notify_all();
    }
}

/// One rule/result-kind group across the visible pages. Occurrences remain page-local and
/// distinct; the group stores unique affected page indices separately.
#[derive(Clone, Debug)]
struct AccessibilityRuleRow {
    key: String,
    rule_id: String,
    kind: accessibility::ResultKind,
    title: String,
    description: String,
    impact: accessibility::Impact,
    tags: Vec<String>,
    help_url: String,
    nodes_reported: usize,
    nodes_truncated: bool,
    fields_truncated: bool,
    tags_truncated: bool,
    affected: Vec<usize>,
    occurrences: Vec<(usize, usize, usize)>,
}

struct AccessibilityOutcome {
    view: AccessibilityView,
    generation: u64,
    epoch: u64,
    pages_len: usize,
    pages_visible: Vec<usize>,
    rule_rows: Vec<AccessibilityRuleRow>,
    rule_visible: Vec<usize>,
    counts: ViewCounts,
    limited: Option<Arc<str>>,
}

struct AccessibilityRefreshJob {
    rx: mpsc::Receiver<AccessibilityOutcome>,
    cancel: Arc<AtomicBool>,
    generation: u64,
    epoch: u64,
    pages_len: usize,
    view: AccessibilityView,
    query: String,
    filter: CheckFilter,
    sort: (String, SortDir),
    /// Owned pointer-only snapshot plus result vectors. Shared with the worker so a cancelled
    /// UI job cannot release bytes that the worker still holds.
    _lease: AccessibilityLease,
}

/// Groups are bounded by the engine's rule inventory, not by page count. This cap is a final
/// guard on corrupt or future oversized inventories and is always reported when reached.
const MAX_ACCESSIBILITY_RULE_GROUPS: usize = 1_024;

struct StructuredRefreshOutcome {
    view: StructuredView,
    generation: u64,
    epoch: u64,
    pages_len: usize,
    visible: Vec<usize>,
    blocks: Vec<StructuredBlockRef>,
    keys: Vec<String>,
    counts: ViewCounts,
    /// Bytes reserved for `visible`/`blocks`/`keys`; transferred to the view caches on apply.
    reserved: usize,
    limited: Option<Arc<str>>,
    block_table_limited: bool,
    /// Releases the result reservation if this outcome is dropped without being applied.
    budget: Option<Arc<structured_data::StructuredBudget>>,
}

impl Drop for StructuredRefreshOutcome {
    fn drop(&mut self) {
        if let Some(budget) = self.budget.take() {
            budget.release(self.reserved);
        }
    }
}

/// What the update strip is showing.
enum UpdateUi {
    Idle,
    Checking,
    Available(update::AvailableUpdate),
    Downloading {
        version: String,
        received: u64,
        total: Option<u64>,
    },
    Ready(update::DownloadedUpdate),
    Installing,
    Failed(String),
    UpToDate,
}

struct UpdateJob {
    rx: mpsc::Receiver<UpdateEvent>,
    cancel: Arc<AtomicBool>,
    /// A person asked for this check, so its errors deserve a banner.
    manual: bool,
}

enum UpdateEvent {
    Checked(Result<Option<update::AvailableUpdate>, String>),
    Progress { received: u64, total: Option<u64> },
    Downloaded(Result<update::DownloadedUpdate, String>),
}

/// What this machine can offer Browser mode right now.
enum BrowserStatus {
    Checking,
    Ready {
        path: PathBuf,
        application: Option<PathBuf>,
        version: String,
        label: String,
    },
    Unavailable {
        summary: String,
        detail: String,
    },
}

impl BrowserStatus {
    fn is_ready(&self) -> bool {
        matches!(self, Self::Ready { .. })
    }
}

struct BrowserChoice {
    /// A person's explicit executable choice, kept even when it cannot run so the reason stays
    /// attached to the file they picked.
    path: Option<PathBuf>,
    status: BrowserStatus,
}

fn detect_browser(path: Option<PathBuf>) -> BrowserChoice {
    let chosen = path.is_some();
    let status = match render::discover_browser(path.as_deref()) {
        Ok(info) => {
            let label = info.label();
            BrowserStatus::Ready {
                path: info.path,
                application: info.application,
                version: info.version,
                label,
            }
        }
        Err(detail) => BrowserStatus::Unavailable {
            summary: if chosen {
                "Couldn't use the chosen browser.".to_string()
            } else {
                "No Chrome or Chromium installation was found.".to_string()
            },
            detail,
        },
    };
    BrowserChoice { path, status }
}

/// Detect a browser off the UI thread. Discovery only checks application/executable presence;
/// capability is proven by the controlled CDP launch, so a slow `--version` cannot block it.
fn probe_browser(path: Option<PathBuf>) -> mpsc::Receiver<BrowserChoice> {
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let _ = tx.send(detect_browser(path));
    });
    rx
}

struct ExtractionDraft {
    id: String,
    name: TextEdit,
    selector: TextEdit,
    attribute: TextEdit,
    output: extract::ExtractionOutput,
    mode: extract::MatchMode,
}

impl ExtractionDraft {
    fn from_rule(rule: &ExtractionRule) -> Self {
        Self {
            id: rule.id.clone(),
            name: TextEdit::new(&rule.name),
            selector: TextEdit::new(&rule.selector),
            attribute: TextEdit::new(&rule.attribute),
            output: rule.output,
            mode: rule.mode,
        }
    }

    fn blank() -> Self {
        Self {
            id: new_extraction_id(),
            name: TextEdit::new(""),
            selector: TextEdit::new(""),
            attribute: TextEdit::new(""),
            output: extract::ExtractionOutput::Text,
            mode: extract::MatchMode::First,
        }
    }

    fn rule(&self) -> ExtractionRule {
        ExtractionRule {
            id: self.id.clone(),
            name: self.name.text.trim().to_string(),
            selector: self.selector.text.trim().to_string(),
            output: self.output,
            attribute: self.attribute.text.trim().to_string(),
            mode: self.mode,
        }
    }
}

fn new_extraction_id() -> String {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or_default();
    format!("rule-{nanos}")
}

fn draft_rules(drafts: &[ExtractionDraft]) -> Vec<ExtractionRule> {
    drafts.iter().map(ExtractionDraft::rule).collect()
}

#[derive(Debug)]
enum ExtractionPreviewUi {
    Idle,
    Running,
    Done {
        url: String,
        message: String,
        outcomes: Vec<extract::ExtractionOutcome>,
        /// Actual capture mode at preview time, frozen with the result.
        mode: RenderMode,
        /// Rule definitions at preview time, frozen with the result.
        rules: Vec<ExtractionRule>,
    },
    Failed(String),
}

struct ExtractionPreviewJob {
    rx: mpsc::Receiver<ExtractionPreviewResult>,
    cancel: Arc<AtomicBool>,
}

struct ExtractionPreviewResult {
    url: String,
    message: String,
    outcomes: Vec<extract::ExtractionOutcome>,
    mode: RenderMode,
    rules: Vec<ExtractionRule>,
}

/// Bounded URL-list parsing runs off the UI thread. A stale result is ignored by generation.
struct ListPreviewJob {
    rx: mpsc::Receiver<Result<ListPreview, String>>,
    generation: u64,
    scope_seed: String,
    label: String,
}

enum ListSource {
    Paste(String),
    File(PathBuf, InputFormat),
}

/// The large per-run coverage table snapshot, built entirely on a worker.
struct ListPrepared {
    coverage: Vec<url_list::Entry>,
    index: HashMap<u64, usize>,
    search_index: Vec<String>,
    row_keys: Vec<String>,
    visible: Vec<usize>,
    counts: ViewCounts,
}

struct ListPrepareJob {
    rx: mpsc::Receiver<ListPrepared>,
    generation: u64,
}

fn list_snapshot(
    preview: &ListPreview,
    query: &str,
    filter: CheckFilter,
    sort: &(String, SortDir),
) -> ListPrepared {
    let coverage = preview.coverage_rows();
    let search_index = coverage.iter().map(list_search_text).collect::<Vec<_>>();
    let row_keys = coverage
        .iter()
        .map(|entry| entry.source_row.to_string())
        .collect::<Vec<_>>();
    let index = coverage
        .iter()
        .enumerate()
        .map(|(position, entry)| (entry.source_row, position))
        .collect::<HashMap<_, _>>();
    let needle = normalized_query(query);
    let mut findings = 0;
    let mut incomplete = 0;
    let mut visible = Vec::new();
    for (position, entry) in coverage.iter().enumerate() {
        let is_incomplete = entry.outcome.is_incomplete();
        let is_finding = entry.outcome.is_finding();
        incomplete += usize::from(is_incomplete);
        findings += usize::from(is_finding);
        let keep = match filter {
            CheckFilter::All => true,
            CheckFilter::Findings => is_finding,
            CheckFilter::Incomplete => is_incomplete,
        };
        if !keep {
            continue;
        }
        if !needle.is_empty()
            && !search_index
                .get(position)
                .is_some_and(|text| text.contains(&needle))
        {
            continue;
        }
        visible.push(position);
    }
    let counts = ViewCounts {
        total: coverage.len(),
        findings,
        incomplete,
    };
    visible.sort_by(|left, right| {
        sort.1.apply(compare_list_entries(
            &coverage[*left],
            &coverage[*right],
            &sort.0,
        ))
    });
    ListPrepared {
        coverage,
        index,
        search_index,
        row_keys,
        visible,
        counts,
    }
}

fn start_list_prepare(state: &mut State, preview: Arc<ListPreview>) {
    let generation = state.list_prepare_generation.wrapping_add(1);
    state.list_prepare_generation = generation;
    state.list_prepare_error = None;
    let query = state.list_view.query.text.clone();
    let filter = state.list_view.filter;
    let sort = state.list_view.sort.clone();
    let (tx, rx) = mpsc::channel();
    let waker = state.waker.clone();
    state.list_prepare = Some(ListPrepareJob { rx, generation });
    std::thread::spawn(move || {
        let prepared = list_snapshot(&preview, &query, filter, &sort);
        let _ = tx.send(prepared);
        if let Some(wake) = &waker {
            wake();
        }
    });
}

fn install_list_prepared(state: &mut State, prepared: ListPrepared) {
    state.list_coverage = prepared.coverage;
    state.list_index = prepared.index;
    state.list_search_index = prepared.search_index;
    state.list_row_keys = prepared.row_keys;
    state.list_visible = prepared.visible;
    state.view_counts = prepared.counts;
    state.list_prepare = None;
    state.list_prepare_error = None;
    let pending = std::mem::take(&mut state.list_pending_checks);
    let had_pending = !pending.is_empty();
    for check in pending {
        apply_list_check_ready(state, &check);
    }
    if had_pending {
        refresh_list_visible_forced(state);
    } else if state.tab == Tab::Coverage {
        sync_list_selection(state);
    }
}

fn poll_list_prepare(state: &mut State) -> bool {
    let Some(job) = state.list_prepare.take() else {
        return false;
    };
    match job.rx.try_recv() {
        Ok(prepared) => {
            if job.generation != state.list_prepare_generation {
                return false;
            }
            install_list_prepared(state, prepared);
            true
        }
        Err(mpsc::TryRecvError::Empty) => {
            state.list_prepare = Some(job);
            false
        }
        Err(mpsc::TryRecvError::Disconnected) => {
            if job.generation == state.list_prepare_generation {
                state.list_prepare_error =
                    Some("Coverage preparation stopped without a result".into());
            }
            true
        }
    }
}

fn clear_list_prepare(state: &mut State) {
    state.list_prepare = None;
    state.list_prepare_generation = state.list_prepare_generation.wrapping_add(1);
    state.list_prepare_error = None;
    state.list_pending_checks.clear();
}

fn start_list_paste_preview(state: &mut State) {
    if state.phase.active() {
        return;
    }
    let scope_seed = state.url.text.trim().to_string();
    if scope_seed.is_empty() {
        state.list_preview_error = Some("Enter a site scope before previewing a list.".into());
        return;
    }
    spawn_list_preview(
        state,
        scope_seed,
        String::new(),
        ListSource::Paste(state.list_input.text.clone()),
    );
}

fn choose_list_file(state: &mut State, tx: &mut Tx) {
    if state.phase.active() {
        return;
    }
    let options = FileDialogOptions {
        title: "Load URL list".into(),
        ..Default::default()
    }
    .filter("URL lists", &["txt", "csv"])
    .filter("Text files", &["txt"])
    .filter("CSV files", &["csv"]);
    tx.open_file(options, |state: &mut State, result, _tx| {
        handle_list_file_choice(state, result)
    });
}

/// The dialog result seam. Keeping this separate lets the regression exercise the same state
/// mutation as the native file picker.
fn handle_list_file_choice(
    state: &mut State,
    result: Result<Option<PathBuf>, rune::FileDialogError>,
) {
    match result {
        Ok(Some(path)) => begin_list_file_preview(state, path),
        Ok(None) => {}
        Err(error) => {
            state.list_preview_error = Some(format!("Could not open the file chooser: {error}"));
        }
    }
}

fn begin_list_file_preview(state: &mut State, path: PathBuf) {
    if state.phase.active() {
        return;
    }
    let format = path
        .extension()
        .and_then(|extension| extension.to_str())
        .filter(|extension| extension.eq_ignore_ascii_case("csv"))
        .map_or(InputFormat::Txt, |_| InputFormat::Csv);
    let label = path.display().to_string();
    // Stage the candidate only. The pasted draft and source label stay untouched until the
    // worker successfully parses and replaces the prior preview.
    let scope_seed = state.url.text.trim().to_string();
    if scope_seed.is_empty() {
        state.list_preview_error = Some("Enter a site scope before loading a URL list.".into());
        return;
    }
    spawn_list_preview(state, scope_seed, label, ListSource::File(path, format));
}

fn spawn_list_preview(state: &mut State, scope_seed: String, label: String, source: ListSource) {
    // A new request supersedes an older one. The old worker may still finish; its generation
    // no longer matches and its result is dropped.
    let generation = state.list_preview_generation.wrapping_add(1);
    state.list_preview_generation = generation;
    state.list_preview_error = None;
    let (tx, rx) = mpsc::channel();
    let waker = state.waker.clone();
    let worker_scope = scope_seed.clone();
    state.list_preview_job = Some(ListPreviewJob {
        rx,
        generation,
        scope_seed,
        label,
    });
    std::thread::spawn(move || {
        let result = (|| -> Result<ListPreview, String> {
            let scope = url_list::Scope::from_seed(&worker_scope)?;
            match source {
                ListSource::Paste(text) => {
                    url_list::parse_paste(&text, &scope).map_err(|error| error.message())
                }
                ListSource::File(path, format) => {
                    let bytes = url_list::read_file(&path).map_err(|error| error.message())?;
                    match format {
                        InputFormat::Csv => {
                            url_list::parse_csv(&bytes, &scope).map_err(|error| error.message())
                        }
                        _ => url_list::parse_txt(&bytes, &scope).map_err(|error| error.message()),
                    }
                }
            }
        })();
        let _ = tx.send(result);
        if let Some(wake) = &waker {
            wake();
        }
    });
}

fn poll_list_preview(state: &mut State) -> bool {
    let Some(job) = state.list_preview_job.take() else {
        return false;
    };
    match job.rx.try_recv() {
        Ok(result) => {
            if job.generation != state.list_preview_generation {
                return false;
            }
            match result {
                Ok(preview) => {
                    state.list_preview = Some(Arc::new(preview));
                    state.list_preview_scope = job.scope_seed;
                    state.list_file_label = job.label;
                    state.list_preview_dirty = false;
                    state.list_preview_error = None;
                    state.list_coverage.clear();
                    state.list_index.clear();
                    state.list_visible.clear();
                    state.list_search_index.clear();
                    state.list_row_keys.clear();
                    state.view_counts = ViewCounts::default();
                    clear_list_prepare(state);
                    if !state.list_file_label.is_empty() {
                        // The file became the draft; a failed import never reaches this path,
                        // so the pasted text survives an error.
                        state.list_input.replace_text("");
                    }
                    true
                }
                Err(error) => {
                    // Keep the prior draft on failure; only the error changes.
                    state.list_preview_error = Some(error);
                    true
                }
            }
        }
        Err(mpsc::TryRecvError::Empty) => {
            state.list_preview_job = Some(job);
            false
        }
        Err(mpsc::TryRecvError::Disconnected) => {
            if job.generation == state.list_preview_generation {
                state.list_preview_error =
                    Some("The URL-list reader stopped without a result.".into());
            }
            true
        }
    }
}

struct InventorySnapshot {
    pages: Vec<Page>,
    audit: Audit,
    indices: Vec<usize>,
    run: inventory::InventoryRun,
    link_checks: HashMap<String, LinkCheckResult>,
    scope: InventoryScope,
    visible_sort: Option<(String, SortDir)>,
}

struct InventoryPrepareJob {
    scope: InventoryScope,
    next: usize,
    page_count: usize,
    pages: Vec<Page>,
    run: inventory::InventoryRun,
    audit: Option<Arc<Audit>>,
    link_checks: Option<Arc<HashMap<String, LinkCheckResult>>>,
    query: String,
    filter: CheckFilter,
    sort: Option<(String, SortDir)>,
    snapshot_rx: Option<mpsc::Receiver<InventorySnapshot>>,
    snapshot_cancel: Arc<AtomicBool>,
    link_evidence_limited: bool,
    epoch: u64,
}

struct InventoryExportJob {
    rx: mpsc::Receiver<InventoryExportResult>,
    cancel: Arc<AtomicBool>,
}

struct InventoryExportResult {
    csv: String,
    row_count: usize,
    scope_text: String,
}

#[derive(Debug)]
enum InventoryWriteOutcome {
    Complete(String),
    Cancelled,
    Failed(String),
}

struct InventoryWriteJob {
    rx: mpsc::Receiver<InventoryWriteOutcome>,
    cancel: Arc<AtomicBool>,
    temp_path: PathBuf,
}

struct ContentPrepareJob {
    source_indices: Vec<usize>,
    next: usize,
    items: Vec<ContentInput>,
    epoch: u64,
    generation: u64,
}

struct ContentJob {
    rx: mpsc::Receiver<ContentAnalysis>,
    cancel: Arc<AtomicBool>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ContentRowRef {
    Group(usize),
    Pair(usize),
    NotCompared(usize),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct StructuredBlockRef {
    page: usize,
    block: usize,
}

struct StructuredExportJob {
    rx: mpsc::Receiver<Result<PreparedStructuredExport, String>>,
    cancel: Arc<AtomicBool>,
    epoch: u64,
    /// Snapshot plus projection/encoded-output reservation. Moves into the save dialog/writer
    /// so the prepared CSV stays charged until it is actually dropped.
    lease: LedgerLease,
}

struct PreparedStructuredExport {
    csv: String,
    row_count: usize,
    scope: String,
    slug: &'static str,
}

/// Owns a shared-ledger reservation until the allocation it pays for is actually dropped.
/// Clones share one reservation, so a worker, a UI job and a save/write owner can each keep the
/// bytes charged; the last owner to drop releases them.
#[derive(Clone)]
struct LedgerLease {
    inner: Arc<LedgerLeaseInner>,
}

struct LedgerLeaseInner {
    budget: Arc<structured_data::StructuredBudget>,
    bytes: usize,
}

impl Drop for LedgerLeaseInner {
    fn drop(&mut self) {
        self.budget.release(self.bytes);
    }
}

impl LedgerLease {
    fn new(budget: Arc<structured_data::StructuredBudget>, bytes: usize) -> Self {
        Self {
            inner: Arc::new(LedgerLeaseInner { budget, bytes }),
        }
    }

    /// Extend before the lease is shared. All export reservations are added while the UI job is
    /// still the only owner.
    fn add(&mut self, bytes: usize) {
        let inner =
            Arc::get_mut(&mut self.inner).expect("extend the export lease before it is shared");
        inner.bytes = inner.bytes.saturating_add(bytes);
    }
}

/// Accessibility export reservation. Clones share one charge through the worker, dialog and
/// writer, so cancellation cannot release bytes that projected rows still own.
#[derive(Clone)]
#[allow(dead_code)]
struct AccessibilityLease {
    inner: Arc<AccessibilityLeaseInner>,
}

struct AccessibilityLeaseInner {
    budget: Arc<accessibility::Budget>,
    bytes: usize,
}

impl Drop for AccessibilityLeaseInner {
    fn drop(&mut self) {
        self.budget.release(self.bytes, 0);
    }
}

impl AccessibilityLease {
    fn new(budget: Arc<accessibility::Budget>, bytes: usize) -> Self {
        Self {
            inner: Arc::new(AccessibilityLeaseInner { budget, bytes }),
        }
    }
}

/// One save/write owner can carry either feature's reservation.
#[derive(Clone)]
#[allow(dead_code)]
enum ExportLease {
    Structured(LedgerLease),
    Accessibility(AccessibilityLease),
}

struct AccessibilityExportJob {
    rx: mpsc::Receiver<Result<PreparedAccessibilityExport, String>>,
    cancel: Arc<AtomicBool>,
    epoch: u64,
    lease: AccessibilityLease,
}

struct PreparedAccessibilityExport {
    csv: String,
    row_count: usize,
    scope: String,
    slug: &'static str,
}

struct AccessibilityExportSource {
    view: AccessibilityView,
    pages: Vec<(String, Arc<accessibility::Report>)>,
    pages_visible: Vec<usize>,
    rules: Vec<AccessibilityRuleRow>,
    context: Vec<String>,
    slug: &'static str,
}

struct State {
    url: TextEdit,
    rendering: RenderMode,
    browser: BrowserChoice,
    browser_probe: Option<mpsc::Receiver<BrowserChoice>>,
    browser_details_open: bool,
    pages_limit: TextEdit,
    depth_limit: TextEdit,
    use_sitemaps: bool,
    check_links: bool,
    extraction_rules: Vec<ExtractionRule>,
    extraction_drafts: Vec<ExtractionDraft>,
    extraction_editor_open: bool,
    extraction_errors: Vec<extract::RuleError>,
    extraction_message: Option<String>,
    extraction_open: bool,
    extraction_preview_url: TextEdit,
    extraction_preview: ExtractionPreviewUi,
    extraction_preview_job: Option<ExtractionPreviewJob>,
    crawl_options_open: bool,
    inventory_scope_open: bool,
    /// The next run audits an explicit URL list instead of discovering links.
    list_mode: bool,
    /// Pasted newline-separated URLs. File input is read without copying into this field.
    list_input: TextEdit,
    list_file_label: String,
    list_preview: Option<Arc<ListPreview>>,
    /// The scope seed the preview was parsed against; editing the seed makes it stale.
    list_preview_scope: String,
    list_preview_error: Option<String>,
    list_preview_dirty: bool,
    list_preview_job: Option<ListPreviewJob>,
    list_preview_generation: u64,
    /// Coverage rows, search text, row keys and the initial visible order are built off the UI
    /// thread when a run starts.
    list_prepare: Option<ListPrepareJob>,
    list_prepare_generation: u64,
    list_prepare_error: Option<String>,
    /// One coverage row per parsed input row, kept across stop and completion.
    list_coverage: Vec<url_list::Entry>,
    list_index: HashMap<u64, usize>,
    list_pending_checks: Vec<ListCheck>,
    list_view: ViewState,
    list_visible: Vec<usize>,
    list_search_index: Vec<String>,
    list_row_keys: Vec<String>,
    tab: Tab,
    /// One search/filter/sort/selection state per tab and per sitemap view.
    views: Vec<ViewState>,
    details_open: bool,
    evidence_open: bool,
    capture_open: bool,
    run_details_open: bool,
    relation_pages: RelationPages,
    /// Bumped whenever the inspected row or tab changes, so a new inspector starts at the top
    /// instead of inheriting another result's scroll position.
    selection_epoch: u64,
    relation_identity: Option<(usize, String)>,
    pages_revision: u64,
    page_positions: RefCell<PagePositions>,
    inspector_relations: RefCell<InspectorRelations>,
    table: TableState,
    pages: Vec<Page>,
    /// Lowercased URL/title/meta/H1/canonical/content-type text, parallel to `pages`.
    search_index: Vec<String>,
    /// Indices into `pages` after the current tab's query and check filter, in display order.
    visible: Vec<usize>,
    audit: Arc<Audit>,
    counts: Counts,
    counts_dirty: bool,
    counts_deferred: bool,
    counts_at: Option<Instant>,
    view_counts: ViewCounts,
    overview: OverviewCounts,
    /// Ranked review, check status and coverage facts, rebuilt with the throttled count refresh.
    overview_model: OverviewModel,
    /// The finding shown in the Issues detail pane; falls back to the top-ranked one.
    issue_selected: Option<overview::ReviewKind>,
    /// How many affected URLs the Issues detail lists before "Show more".
    issue_url_limit: usize,
    overview_all_checks_open: bool,
    overview_optional_open: bool,
    export_menu_open: bool,
    sitemap: SitemapReport,
    sitemap_view: SitemapView,
    links_view: LinksView,
    link_view: ViewState,
    /// Rows into (page index, occurrence index), appended as pages arrive.
    link_rows: Vec<(usize, usize)>,
    link_row_keys: Vec<String>,
    link_visible: Vec<usize>,
    link_search_index: Vec<String>,
    /// Optional destination results keyed by normalized URL. Page occurrences read this map.
    link_checks: Arc<HashMap<String, LinkCheckResult>>,
    link_check_search: HashMap<String, String>,
    link_check_total: usize,
    link_check_done: usize,
    sitemap_visible: Vec<usize>,
    sitemap_file_visible: Vec<usize>,
    sitemap_discovering: bool,
    message: String,
    phase: RunPhase,
    /// The seed, limits and options the current results came from.
    run: Option<RunContext>,
    /// The terminal reason of the current results, kept apart from next-run validation notices.
    run_outcome: Option<String>,
    field_errors: FieldErrors,
    crawl_more: bool,
    crawl_started: Option<Instant>,
    crawl_elapsed: Option<Duration>,
    export_notice: Option<Result<String, String>>,
    inventory_export_job: Option<InventoryExportJob>,
    inventory_prepare: Option<InventoryPrepareJob>,
    inventory_write: Option<InventoryWriteJob>,
    pages_epoch: u64,
    inventory_dialog_open: bool,
    internal_view: InternalView,
    duplicate_subview: DuplicateSubview,
    duplicate_view: ViewState,
    structured_subview: StructuredView,
    structured_pages_view: ViewState,
    structured_blocks_view: ViewState,
    /// Page indices after the Structured pages view's query and filter, in display order.
    structured_pages_visible: Vec<usize>,
    /// Pointer-only page snapshot shared into background filters/sorts.
    structured_facts: Vec<StructuredPageFact>,
    structured_facts_epoch: u64,
    /// Reserved bytes held by `structured_facts`.
    structured_facts_bytes: usize,
    structured_blocks: Vec<StructuredBlockRef>,
    structured_block_keys: Vec<String>,
    structured_block_visible: Vec<usize>,
    /// True when the Blocks view stopped materializing rows at its bounded row cap.
    structured_blocks_limited: bool,
    /// Number of `pages` already materialized into `structured_blocks` for streaming append.
    structured_block_pages: usize,
    /// Nonempty when an index/snapshot reservation failed or a documented cap applies.
    structured_index_limited: Option<Arc<str>>,
    structured_refresh: Option<StructuredRefreshJob>,
    structured_refresh_generation: u64,
    /// Pages already appended to the visible list during a streaming crawl.
    structured_pages_streamed: usize,
    /// Reserved bytes held by each view's result cache. Pages and Blocks keep independent
    /// visible/sort state, so their reservations coexist in the shared ledger.
    structured_pages_cache_bytes: usize,
    structured_blocks_cache_bytes: usize,
    /// The run's retained structured evidence plus derived index/snapshot ledger.
    structured_budget: Arc<structured_data::StructuredBudget>,
    /// Opt-in accessibility checks for the next Browser crawl.
    accessibility_checked: bool,
    /// Retained accessibility evidence for the current run, separate from structured data.
    accessibility_budget: Arc<accessibility::Budget>,
    structured_export_job: Option<StructuredExportJob>,
    accessibility_export_job: Option<AccessibilityExportJob>,
    accessibility_view: AccessibilityView,
    accessibility_pages_view: ViewState,
    accessibility_rules_view: ViewState,
    /// Page indices after the Accessibility Pages query/filter, in display order.
    accessibility_pages_visible: Vec<usize>,
    accessibility_rule_rows: Vec<AccessibilityRuleRow>,
    accessibility_rule_visible: Vec<usize>,
    accessibility_refresh: Option<AccessibilityRefreshJob>,
    accessibility_generation: u64,
    accessibility_index_limited: Option<Arc<str>>,
    content_phase: ContentPhase,
    content_analysis: Option<Arc<ContentAnalysis>>,
    content_prepare: Option<ContentPrepareJob>,
    content_job: Option<ContentJob>,
    content_export_job: Option<ContentExportJob>,
    content_message: String,
    content_generation: u64,
    content_members_page: usize,
    content_pair_left_open: bool,
    content_pair_right_open: bool,
    content_rows: Vec<ContentRowRef>,
    content_row_keys: Vec<String>,
    content_visible: Vec<usize>,
    content_search: Vec<String>,
    /// A short notice from search, selection or clipboard actions.
    action_notice: Option<String>,
    max_pages: usize,
    job: Option<CrawlJob>,
    waker: Option<Waker>,
    update: UpdateUi,
    update_job: Option<UpdateJob>,
    settings: update::Settings,
    next_update_check: Option<Instant>,
    /// The first frame has been laid out, so a pending update can keep its new copy.
    update_confirmed: bool,
}

fn init() -> State {
    let mut table = TableState::new().key("grid");
    table.set_sort("indexability", SortDir::Ascending);
    let settings = update::Settings::load();
    let remembered = settings.browser_path.as_ref().map(PathBuf::from);
    let (extraction_rules, extraction_message) = extract::load();
    let extraction_drafts = extraction_rules
        .iter()
        .map(ExtractionDraft::from_rule)
        .collect::<Vec<_>>();
    State {
        url: TextEdit::new(""),
        rendering: RenderMode::Html,
        browser: BrowserChoice {
            path: remembered.clone(),
            status: BrowserStatus::Checking,
        },
        browser_probe: Some(probe_browser(remembered)),
        browser_details_open: false,
        pages_limit: TextEdit::new(DEFAULT_MAX_PAGES.to_string()),
        depth_limit: TextEdit::new(MAX_DEPTH.to_string()),
        use_sitemaps: true,
        check_links: false,
        extraction_rules,
        extraction_drafts,
        extraction_editor_open: false,
        extraction_errors: Vec::new(),
        extraction_message,
        extraction_open: false,
        extraction_preview_url: TextEdit::new("https://example.com/"),
        extraction_preview: ExtractionPreviewUi::Idle,
        extraction_preview_job: None,
        crawl_options_open: false,
        inventory_scope_open: false,
        list_mode: false,
        list_input: TextEdit::new(""),
        list_file_label: String::new(),
        list_preview: None,
        list_preview_scope: String::new(),
        list_preview_error: None,
        list_preview_dirty: false,
        list_preview_job: None,
        list_preview_generation: 0,
        list_prepare: None,
        list_prepare_generation: 0,
        list_prepare_error: None,
        list_coverage: Vec::new(),
        list_index: HashMap::new(),
        list_pending_checks: Vec::new(),
        list_view: ViewState::new("source"),
        list_visible: Vec::new(),
        list_search_index: Vec::new(),
        list_row_keys: Vec::new(),
        tab: Tab::Overview,
        views: vec![
            ViewState::new("indexability"),
            ViewState::new("indexability"),
            ViewState::new("issue"),
            ViewState::new("issue"),
            ViewState::new("issue"),
            ViewState::new("issue"),
            ViewState::new("issue"),
            ViewState::new("issue"),
            ViewState::new("issue"),
            ViewState::new("issue"),
            ViewState::new("issue"),
            ViewState::new("source"),
        ],
        details_open: false,
        evidence_open: false,
        capture_open: false,
        run_details_open: false,
        relation_pages: RelationPages::default(),
        selection_epoch: 0,
        relation_identity: None,
        pages_revision: 1,
        page_positions: RefCell::new(PagePositions::default()),
        inspector_relations: RefCell::new(InspectorRelations::default()),
        table,
        pages: Vec::new(),
        search_index: Vec::new(),
        visible: Vec::new(),
        audit: Arc::new(Audit::default()),
        counts: Counts::default(),
        counts_dirty: false,
        counts_deferred: false,
        counts_at: None,
        view_counts: ViewCounts::default(),
        overview: OverviewCounts::default(),
        overview_model: OverviewModel::default(),
        issue_selected: None,
        issue_url_limit: issues::ISSUES_URL_STEP,
        overview_all_checks_open: true,
        overview_optional_open: false,
        export_menu_open: false,
        sitemap: SitemapReport::default(),
        sitemap_view: SitemapView::Urls,
        links_view: LinksView::Pages,
        link_view: ViewState::new("state"),
        link_rows: Vec::new(),
        link_row_keys: Vec::new(),
        link_visible: Vec::new(),
        link_search_index: Vec::new(),
        link_checks: Arc::new(HashMap::new()),
        link_check_search: HashMap::new(),
        link_check_total: 0,
        link_check_done: 0,
        sitemap_visible: Vec::new(),
        sitemap_file_visible: Vec::new(),
        sitemap_discovering: false,
        message: "Ready · enter a site URL to begin. Up to 40 pages and 3 levels deep.".into(),
        phase: RunPhase::Ready,
        run: None,
        run_outcome: None,
        field_errors: FieldErrors::default(),
        crawl_more: false,
        crawl_started: None,
        crawl_elapsed: None,
        export_notice: None,
        inventory_export_job: None,
        inventory_prepare: None,
        inventory_write: None,
        pages_epoch: 0,
        inventory_dialog_open: false,
        internal_view: InternalView::Urls,
        duplicate_subview: DuplicateSubview::SameText,
        duplicate_view: ViewState::new("url"),
        structured_subview: StructuredView::Pages,
        structured_pages_view: ViewState::new("url"),
        structured_blocks_view: ViewState::new("url"),
        accessibility_view: AccessibilityView::Pages,
        accessibility_pages_view: ViewState::new("url"),
        accessibility_rules_view: ViewState::new("rule"),
        structured_pages_visible: Vec::new(),
        structured_facts: Vec::new(),
        structured_facts_epoch: 0,
        structured_facts_bytes: 0,
        structured_blocks: Vec::new(),
        structured_block_keys: Vec::new(),
        structured_block_visible: Vec::new(),
        structured_blocks_limited: false,
        structured_block_pages: 0,
        structured_index_limited: None,
        structured_refresh: None,
        structured_refresh_generation: 0,
        structured_pages_streamed: 0,
        structured_pages_cache_bytes: 0,
        structured_blocks_cache_bytes: 0,
        structured_budget: Arc::new(structured_data::StructuredBudget::default()),
        accessibility_checked: false,
        accessibility_budget: Arc::new(accessibility::Budget::default()),
        structured_export_job: None,
        accessibility_export_job: None,
        accessibility_pages_visible: Vec::new(),
        accessibility_rule_rows: Vec::new(),
        accessibility_rule_visible: Vec::new(),
        accessibility_refresh: None,
        accessibility_generation: 0,
        accessibility_index_limited: None,
        content_phase: ContentPhase::Idle,
        content_analysis: None,
        content_prepare: None,
        content_job: None,
        content_export_job: None,
        content_message: String::new(),
        content_generation: 0,
        content_members_page: 0,
        content_pair_left_open: false,
        content_pair_right_open: false,
        content_rows: Vec::new(),
        content_row_keys: Vec::new(),
        content_visible: Vec::new(),
        content_search: Vec::new(),
        action_notice: None,
        max_pages: DEFAULT_MAX_PAGES,
        job: None,
        waker: None,
        update: UpdateUi::Idle,
        update_job: None,
        settings,
        next_update_check: None,
        update_confirmed: false,
    }
}

fn setup(state: &mut State, waker: Waker) {
    state.waker = Some(waker);
    update::install::cleanup_stale();
}

/// The per-check URL tables opened from Issues. They are not in the tab strip.
fn check_table_tab(tab: Tab) -> bool {
    matches!(
        tab,
        Tab::Titles | Tab::Meta | Tab::H1 | Tab::Response | Tab::Canonical | Tab::Images
    )
}

/// The six per-check tables, in their old strip order.
const CHECK_TABLES: [Tab; 6] = [
    Tab::Titles,
    Tab::Meta,
    Tab::H1,
    Tab::Response,
    Tab::Canonical,
    Tab::Images,
];

/// Small buttons that open each per-check table, so every table stays one click away even
/// when it has no finding to link from. The active table takes the neutral fill.
fn check_table_links(k: &Kit, state: &State, key_prefix: &'static str) -> El {
    let mut links = row().gap(2.0).center_y();
    for tab in CHECK_TABLES {
        let selected = state.tab == tab;
        links = links.child(
            Button::new(tab_short(tab))
                .variant(if selected {
                    ButtonVariant::Neutral
                } else {
                    ButtonVariant::Ghost
                })
                .control_size(ControlSize::Small)
                .help(tab_title(tab))
                .on_press(move |state: &mut State| select_tab(state, tab))
                .build(k)
                .key(format!("{key_prefix}-{}", tab_slug(tab))),
        );
    }
    links
}

/// The way back from a per-check table to the guided Issues list, with its sibling tables.
fn check_table_breadcrumb(k: &Kit, state: &State) -> El {
    let muted = k.c.text_muted;
    let glyph = k.glyph.triangle_right;
    row()
        .w_full()
        .px(GUTTER - 8.0)
        .pt(6.0)
        .gap(6.0)
        .center_y()
        .child(
            Button::new("All issues")
                .variant(ButtonVariant::Ghost)
                .control_size(ControlSize::Small)
                .help("Back to every finding with why it matters and how to fix it")
                .on_press(|state: &mut State| issues::open_issue(state, None))
                .build(k)
                .key("breadcrumb-issues"),
        )
        .child(icon(glyph, 10.0).color(muted))
        .child(
            text(tab_title(state.tab))
                .font(k.ty.text_small_medium)
                .color(k.c.text_base)
                .grow(1.0)
                .min_w(0.0)
                .truncate()
                .key("breadcrumb-current"),
        )
        .child(check_table_links(k, state, "breadcrumb-table"))
}

/// Overview and Issues summarize the crawl; neither is a URL table with its own search or rows.
fn summary_tab(tab: Tab) -> bool {
    matches!(tab, Tab::Overview | Tab::Issues)
}

fn view_slot(tab: Tab, sitemap_view: SitemapView) -> usize {
    match tab {
        Tab::Overview | Tab::Issues => 0,
        Tab::Internal => 1,
        Tab::Titles => 2,
        Tab::Meta => 3,
        Tab::H1 => 4,
        Tab::Response => 5,
        Tab::Canonical => 6,
        Tab::Images => 7,
        Tab::Links => 8,
        Tab::Sitemaps => match sitemap_view {
            SitemapView::Urls => 9,
            SitemapView::Files => 10,
        },
        Tab::Coverage => 11,
    }
}

impl State {
    fn view(&self) -> &ViewState {
        if self.tab == Tab::Coverage {
            return &self.list_view;
        }
        if self.tab == Tab::Links && self.links_view == LinksView::Evidence {
            return &self.link_view;
        }
        if self.tab == Tab::Internal {
            match self.internal_view {
                InternalView::DuplicateContent => return &self.duplicate_view,
                InternalView::StructuredData => {
                    return match self.structured_subview {
                        StructuredView::Pages => &self.structured_pages_view,
                        StructuredView::Blocks => &self.structured_blocks_view,
                    };
                }
                InternalView::Accessibility => {
                    return match self.accessibility_view {
                        AccessibilityView::Pages => &self.accessibility_pages_view,
                        AccessibilityView::Rules => &self.accessibility_rules_view,
                    };
                }
                InternalView::Urls => {}
            }
        }
        &self.views[view_slot(self.tab, self.sitemap_view)]
    }

    fn view_mut(&mut self) -> &mut ViewState {
        if self.tab == Tab::Coverage {
            return &mut self.list_view;
        }
        if self.tab == Tab::Links && self.links_view == LinksView::Evidence {
            return &mut self.link_view;
        }
        if self.tab == Tab::Internal {
            match self.internal_view {
                InternalView::DuplicateContent => return &mut self.duplicate_view,
                InternalView::StructuredData => {
                    return match self.structured_subview {
                        StructuredView::Pages => &mut self.structured_pages_view,
                        StructuredView::Blocks => &mut self.structured_blocks_view,
                    };
                }
                InternalView::Accessibility => {
                    return match self.accessibility_view {
                        AccessibilityView::Pages => &mut self.accessibility_pages_view,
                        AccessibilityView::Rules => &mut self.accessibility_rules_view,
                    };
                }
                InternalView::Urls => {}
            }
        }
        let slot = view_slot(self.tab, self.sitemap_view);
        &mut self.views[slot]
    }
}

fn structured_view_active(state: &State) -> bool {
    state.tab == Tab::Internal && state.internal_view == InternalView::StructuredData
}

fn structured_pages_active(state: &State) -> bool {
    structured_view_active(state) && state.structured_subview == StructuredView::Pages
}

fn structured_blocks_active(state: &State) -> bool {
    structured_view_active(state) && state.structured_subview == StructuredView::Blocks
}

fn accessibility_view_active(state: &State) -> bool {
    state.tab == Tab::Internal && state.internal_view == InternalView::Accessibility
}

fn accessibility_pages_active(state: &State) -> bool {
    accessibility_view_active(state) && state.accessibility_view == AccessibilityView::Pages
}

fn accessibility_rules_active(state: &State) -> bool {
    accessibility_view_active(state) && state.accessibility_view == AccessibilityView::Rules
}

fn poll(state: &mut State, _t: f64, tx: &mut Tx) -> bool {
    if !state.update_confirmed {
        // The window has laid out a frame. Now the new copy is known to start, so the
        // previous version can be removed.
        state.update_confirmed = true;
        update::install::confirm_pending();
    }
    let browser_changed = poll_browser(state);
    let update_changed = poll_updates(state, tx);
    // Keep the captured page/audit/check facts stable while the export snapshots them in
    // bounded chunks. The network worker may continue producing events; they are drained as
    // soon as the immutable snapshot has been handed off.
    let crawl_changed = poll_crawl_when_inventory_snapshot_is_idle(state);
    let preview_changed = poll_extraction_preview(state);
    let list_preview_changed = poll_list_preview(state);
    let list_prepare_changed = poll_list_prepare(state);
    let inventory_changed = poll_inventory_prepare(state)
        | poll_inventory_export(state, tx)
        | poll_inventory_write(state);
    let content_changed = poll_content_analysis(state) | poll_content_export(state, tx);
    let structured_changed = poll_structured_export(state, tx);
    let structured_view_changed = poll_structured_view(state);
    let accessibility_view_changed =
        poll_accessibility_view(state) | poll_accessibility_export(state, tx);
    if state.inventory_prepare.is_some() || state.content_prepare.is_some() {
        tx.wake_after(Duration::from_millis(1));
    }
    if state.structured_refresh.is_some() || state.accessibility_refresh.is_some() {
        tx.wake_after(Duration::from_millis(1));
    }
    if state.list_prepare.is_some() {
        tx.wake_after(Duration::from_millis(1));
    }
    if state.crawl_more {
        state.crawl_more = false;
        tx.wake_after(Duration::from_millis(1));
    } else if let Some(wait) = deferred_counts_wait(state) {
        tx.wake_after(wait);
    }
    browser_changed
        || update_changed
        || crawl_changed
        || preview_changed
        || list_preview_changed
        || list_prepare_changed
        || inventory_changed
        || content_changed
        || structured_changed
        || structured_view_changed
        || accessibility_view_changed
}

fn cancel_content_analysis(state: &mut State, keep_worker: bool) {
    if keep_worker {
        if let Some(job) = &state.content_job {
            job.cancel.store(true, Ordering::Relaxed);
            state.content_phase = ContentPhase::Running;
            state.content_message = "Stopping content comparison…".into();
        } else if state.content_prepare.is_some() {
            state.content_prepare = None;
            state.content_phase = ContentPhase::Idle;
            state.content_message = "Content comparison cancelled.".into();
        }
        return;
    }
    state.content_generation = state.content_generation.wrapping_add(1);
    state.content_prepare = None;
    if let Some(job) = state.content_job.take() {
        job.cancel.store(true, Ordering::Relaxed);
    }
}

fn start_content_analysis(state: &mut State) {
    if state.pages.is_empty() {
        state.content_phase = ContentPhase::Idle;
        state.content_analysis = None;
        state.content_message = String::new();
        return;
    }
    cancel_content_analysis(state, false);
    state.content_generation = state.content_generation.wrapping_add(1);
    let generation = state.content_generation;
    state.content_analysis = None;
    state.overview.content_same_urls = 0;
    state.overview.content_similar_urls = 0;
    state.counts_dirty = true;
    state.content_phase = ContentPhase::Preparing;
    state.content_message = "Preparing content comparison…".into();
    state.content_prepare = Some(ContentPrepareJob {
        source_indices: (0..state.pages.len()).collect(),
        next: 0,
        items: Vec::with_capacity(state.pages.len()),
        epoch: state.pages_epoch,
        generation,
    });
}

fn analyze_content_now(state: &mut State) {
    cancel_content_analysis(state, false);
    let generation = state.content_generation;
    let inputs = state
        .pages
        .iter()
        .map(|page| ContentInput {
            url: page.url.clone(),
            content: page.content.clone(),
        })
        .collect::<Vec<_>>();
    let initial = inputs
        .iter()
        .map(|input| input.content.retained_bytes())
        .sum::<usize>();
    let analysis = content::analyze_with_budget(
        inputs,
        generation,
        &AtomicBool::new(false),
        &content::ContentBudget::with_used(initial),
    );
    state.content_message = content_coverage_message(&analysis);
    state.overview.content_same_urls = analysis.same_text_affected();
    state.overview.content_similar_urls = analysis.similar_affected();
    state.content_analysis = Some(Arc::new(analysis));
    state.content_phase = ContentPhase::Ready;
    state.counts_dirty = true;
    let _ = refresh_counts(state, true);
}

fn content_coverage_message(analysis: &ContentAnalysis) -> String {
    let coverage = &analysis.coverage;
    let mut text = format!(
        "Compared {} of {} captured URLs · {} same-text groups · {} similar pairs",
        coverage.exact_eligible, coverage.captured, coverage.exact_groups, coverage.retained_pairs
    );
    if coverage.near_too_short > 0
        || coverage.near_too_large > 0
        || coverage.near_resource_limited > 0
    {
        text.push_str(&format!(
            " · near skipped: {} short, {} large, {} resource",
            coverage.near_too_short, coverage.near_too_large, coverage.near_resource_limited
        ));
    }
    if coverage.near_search_limited > 0 {
        text.push_str(&format!(
            " · {} near searches limited",
            coverage.near_search_limited
        ));
    }
    if coverage.cancelled {
        text.push_str(" · stopped before near comparison finished");
    } else if !coverage.limited_reasons.is_empty() {
        text.push_str(" · comparison limited");
    }
    text
}

fn content_status_detail(state: &State) -> String {
    let mut text = state.content_message.clone();
    if let Some(analysis) = state.content_analysis.as_deref()
        && !analysis.coverage.limited_reasons.is_empty()
    {
        text.push_str(" · ");
        text.push_str(&analysis.coverage.limited_reasons.join("; "));
    }
    text
}

fn poll_content_analysis(state: &mut State) -> bool {
    if let Some(mut job) = state.content_prepare.take() {
        if job.epoch != state.pages_epoch {
            state.content_phase = ContentPhase::Failed;
            state.content_message =
                "Crawl results changed while preparing content comparison. Start again.".into();
            return true;
        }
        let mut remaining = 512_usize;
        while remaining > 0 && job.next < job.source_indices.len() {
            let Some(page) = state.pages.get(job.source_indices[job.next]) else {
                state.content_phase = ContentPhase::Failed;
                state.content_message =
                    "Crawl results changed while preparing content comparison. Start again.".into();
                return true;
            };
            job.items.push(ContentInput {
                url: page.url.clone(),
                content: page.content.clone(),
            });
            job.next += 1;
            remaining -= 1;
        }
        if job.next < job.source_indices.len() {
            state.content_prepare = Some(job);
            return false;
        }
        let generation = job.generation;
        let cancel = Arc::new(AtomicBool::new(false));
        let worker_cancel = cancel.clone();
        let (tx, rx) = mpsc::channel();
        let waker = state.waker.clone();
        state.content_job = Some(ContentJob { rx, cancel });
        state.content_phase = ContentPhase::Running;
        state.content_message = "Comparing content…".into();
        std::thread::spawn(move || {
            let initial = job
                .items
                .iter()
                .map(|input| input.content.retained_bytes())
                .sum::<usize>();
            let analysis = content::analyze_with_budget(
                job.items,
                generation,
                &worker_cancel,
                &content::ContentBudget::with_used(initial),
            );
            let _ = tx.send(analysis);
            if let Some(wake) = &waker {
                wake();
            }
        });
        return true;
    }
    if let Some(job) = state.content_job.take() {
        match job.rx.try_recv() {
            Ok(analysis) if analysis.generation == state.content_generation => {
                state.content_message = content_coverage_message(&analysis);
                state.content_phase = if analysis.coverage.cancelled {
                    ContentPhase::Cancelled
                } else {
                    ContentPhase::Ready
                };
                state.overview.content_same_urls = analysis.same_text_affected();
                state.overview.content_similar_urls = analysis.similar_affected();
                state.content_analysis = Some(Arc::new(analysis));
                state.counts_dirty = true;
                let _ = refresh_counts(state, true);
                if state.tab == Tab::Internal
                    && state.internal_view == InternalView::DuplicateContent
                {
                    refresh_visible_forced(state);
                }
                return true;
            }
            Ok(_) => return false,
            Err(mpsc::TryRecvError::Empty) => {
                state.content_job = Some(job);
                return false;
            }
            Err(mpsc::TryRecvError::Disconnected) => {
                state.content_phase = ContentPhase::Failed;
                state.content_message = "Content comparison stopped without a result.".into();
                return true;
            }
        }
    }
    false
}

fn poll_crawl_when_inventory_snapshot_is_idle(state: &mut State) -> bool {
    if state.inventory_prepare.is_some() {
        false
    } else {
        poll_crawl(state)
    }
}

fn poll_inventory_write(state: &mut State) -> bool {
    let Some(job) = state.inventory_write.take() else {
        return false;
    };
    match job.rx.try_recv() {
        Ok(InventoryWriteOutcome::Complete(message)) => {
            state.export_notice = Some(Ok(message));
            true
        }
        Ok(InventoryWriteOutcome::Cancelled) => {
            state.export_notice = Some(Ok(
                "Export cancelled; the destination was left unchanged.".into()
            ));
            true
        }
        Ok(InventoryWriteOutcome::Failed(error)) => {
            state.export_notice = Some(Err(error));
            true
        }
        Err(mpsc::TryRecvError::Empty) => {
            state.inventory_write = Some(job);
            false
        }
        Err(mpsc::TryRecvError::Disconnected) => {
            state.export_notice = Some(Err(
                "The inventory file writer stopped without a result.".into()
            ));
            true
        }
    }
}

fn poll_inventory_export(state: &mut State, tx: &mut Tx) -> bool {
    let Some(job) = state.inventory_export_job.take() else {
        return false;
    };
    match job.rx.try_recv() {
        Ok(result) => {
            save_prepared_csv(
                state,
                tx,
                result.csv,
                result.row_count,
                result.scope_text,
                "content-inventory",
                true,
                "inventory",
                None,
            );
            true
        }
        Err(mpsc::TryRecvError::Empty) => {
            state.inventory_export_job = Some(job);
            false
        }
        Err(mpsc::TryRecvError::Disconnected) => {
            state.export_notice = Some(Err(
                "The inventory worker stopped without producing a CSV.".into(),
            ));
            true
        }
    }
}

fn poll_extraction_preview(state: &mut State) -> bool {
    let Some(job) = &state.extraction_preview_job else {
        return false;
    };
    match job.rx.try_recv() {
        Ok(result) => {
            state.extraction_preview = ExtractionPreviewUi::Done {
                url: result.url,
                message: result.message,
                outcomes: result.outcomes,
                mode: result.mode,
                rules: result.rules,
            };
            state.extraction_preview_job = None;
            true
        }
        Err(mpsc::TryRecvError::Empty) => false,
        Err(mpsc::TryRecvError::Disconnected) => {
            state.extraction_preview =
                ExtractionPreviewUi::Failed("The preview worker stopped without a result.".into());
            state.extraction_preview_job = None;
            true
        }
    }
}

fn start_extraction_preview(state: &mut State) {
    if state.phase.active() || state.extraction_preview_job.is_some() {
        return;
    }
    let rules = draft_rules(&state.extraction_drafts);
    if let Err(errors) = extract::CompiledRules::compile(&rules) {
        state.extraction_errors = errors;
        state.extraction_preview =
            ExtractionPreviewUi::Failed("Fix the rule errors before previewing.".into());
        return;
    }
    let url = match crawl::normalize_seed(state.extraction_preview_url.text.trim()) {
        Ok(url) => url,
        Err(error) => {
            state.extraction_preview = ExtractionPreviewUi::Failed(error);
            return;
        }
    };
    state.extraction_errors.clear();
    state.extraction_preview = ExtractionPreviewUi::Running;
    let rendering = state.rendering;
    let browser_path = state.browser.path.clone();
    let cancel = Arc::new(AtomicBool::new(false));
    let (tx, rx) = mpsc::channel();
    let waker = state.waker.clone();
    let worker_cancel = cancel.clone();
    state.extraction_preview_job = Some(ExtractionPreviewJob { rx, cancel });
    std::thread::spawn(move || {
        let result = crawl::crawl_site_with(
            &url,
            Limits {
                max_pages: 1,
                max_depth: 0,
            },
            crawl::CrawlOptions {
                sitemaps: false,
                rendering,
                browser_path,
                check_links: false,
                extraction_rules: rules.clone(),
                structured_budget: None,
                accessibility: false,
                accessibility_budget: None,
            },
            worker_cancel,
            |_| {},
        );
        let outcomes = result
            .pages
            .first()
            .map(|page| page.extraction.as_ref().clone())
            .unwrap_or_default();
        let _ = tx.send(ExtractionPreviewResult {
            url,
            message: result.message,
            outcomes,
            mode: rendering,
            rules,
        });
        if let Some(wake) = &waker {
            wake();
        }
    });
}

fn poll_browser(state: &mut State) -> bool {
    let Some(probe) = &state.browser_probe else {
        return false;
    };
    match probe.try_recv() {
        Ok(choice) => {
            state.browser = choice;
            state.browser_probe = None;
            true
        }
        Err(mpsc::TryRecvError::Empty) => false,
        Err(mpsc::TryRecvError::Disconnected) => {
            state.browser_probe = None;
            false
        }
    }
}

fn poll_updates(state: &mut State, tx: &mut Tx) -> bool {
    let mut changed = false;
    let mut finished = false;
    if let Some(job) = &state.update_job {
        loop {
            match job.rx.try_recv() {
                Ok(UpdateEvent::Checked(result)) => {
                    finished = true;
                    state.settings.mark_checked();
                    let _ = state.settings.save();
                    match result {
                        Ok(Some(update)) => {
                            state.update = if state.settings.skip_matches(&update.version) {
                                UpdateUi::Idle
                            } else {
                                UpdateUi::Available(update)
                            };
                        }
                        Ok(None) => state.update = UpdateUi::UpToDate,
                        // An automatic check that could not reach GitHub stays quiet;
                        // the next one is a day away and the footer still shows the
                        // version. A check the person asked for reports the reason.
                        Err(error) => {
                            state.update = if job.manual {
                                UpdateUi::Failed(error)
                            } else {
                                UpdateUi::Idle
                            };
                        }
                    }
                    changed = true;
                }
                Ok(UpdateEvent::Progress { received, total }) => {
                    if let UpdateUi::Downloading {
                        received: current,
                        total: current_total,
                        ..
                    } = &mut state.update
                    {
                        *current = received;
                        *current_total = total;
                        changed = true;
                    }
                }
                Ok(UpdateEvent::Downloaded(result)) => {
                    finished = true;
                    // A cancel the person asked for is not a failure to report.
                    let cancelled = job.cancel.load(Ordering::Relaxed);
                    state.update = match result {
                        Ok(downloaded) => UpdateUi::Ready(downloaded),
                        Err(_) if cancelled => UpdateUi::Idle,
                        Err(error) => UpdateUi::Failed(error),
                    };
                    changed = true;
                }
                Err(mpsc::TryRecvError::Empty) => break,
                Err(mpsc::TryRecvError::Disconnected) => {
                    finished = true;
                    break;
                }
            }
        }
    }
    if finished {
        state.update_job = None;
    }

    let busy = matches!(
        state.update,
        UpdateUi::Checking
            | UpdateUi::Downloading { .. }
            | UpdateUi::Ready(_)
            | UpdateUi::Installing
    );
    if state.update_job.is_none() && !busy {
        let now = Instant::now();
        match state.next_update_check {
            None => {
                let due = now + Duration::from_secs(3);
                state.next_update_check = Some(due);
                tx.wake_after(Duration::from_secs(3));
            }
            Some(due) if now >= due => {
                if state.settings.is_due() {
                    start_check(state, false);
                }
                let next = now + Duration::from_secs(24 * 60 * 60);
                state.next_update_check = Some(next);
                tx.wake_after(Duration::from_secs(24 * 60 * 60));
            }
            Some(_) => {}
        }
    }
    changed
}

const CRAWL_EVENTS_PER_POLL: usize = 512;
const CRAWL_POLL_BUDGET: Duration = Duration::from_millis(8);

fn list_search_text(entry: &url_list::Entry) -> String {
    format!(
        "{} {} {} {} {} {} {} {}",
        entry.source_row,
        entry.original,
        entry.normalized,
        entry.outcome.label(),
        entry.reason,
        entry.status,
        entry.final_url,
        entry
            .duplicate_of
            .map(|row| row.to_string())
            .unwrap_or_default()
    )
    .to_lowercase()
}

fn apply_list_check_ready(state: &mut State, check: &ListCheck) -> bool {
    let Some(index) = state.list_index.get(&check.source_row).copied() else {
        return false;
    };
    let Some(entry) = state.list_coverage.get_mut(index) else {
        return false;
    };
    entry.outcome = check.outcome;
    entry.reason = check.reason.clone();
    entry.status = check.status;
    entry.final_url = check.final_url.clone();
    let search = list_search_text(entry);
    if let Some(slot) = state.list_search_index.get_mut(index) {
        *slot = search;
    }
    true
}

fn apply_list_check(state: &mut State, check: &ListCheck) -> bool {
    if state.list_prepare.is_some() || state.list_index.is_empty() {
        // Coverage is still being built on its worker. Keep the typed result until the
        // indexed snapshot installs, then apply it there.
        state.list_pending_checks.push(check.clone());
        return true;
    }
    apply_list_check_ready(state, check)
}

fn poll_crawl(state: &mut State) -> bool {
    let Some(job) = state.job.take() else {
        return false;
    };
    let start_len = state.pages.len();
    let mut changed = false;
    let mut sitemap_changed = false;
    let mut finished = None;
    let started = Instant::now();
    let mut processed = 0_usize;
    let mut more = false;
    loop {
        if processed >= CRAWL_EVENTS_PER_POLL || started.elapsed() >= CRAWL_POLL_BUDGET {
            more = true;
            break;
        }
        match job.rx.try_recv() {
            Ok(CrawlEvent::Page(page)) => {
                state.sitemap.observe_page(&page);
                state.search_index.push(page_search_text(&page));
                let page_check = page_link_result(&page);
                let page_url = page.url.clone();
                state.pages.push(*page);
                record_link_check(state, page_url, page_check);
                append_link_rows(state, state.pages.len() - 1);
                changed = true;
                sitemap_changed = true;
                if state.phase == RunPhase::Preparing {
                    state.phase = RunPhase::Crawling;
                }
            }
            Ok(CrawlEvent::SitemapFile(file)) => {
                state.sitemap.insert_file(file);
                sitemap_changed = true;
            }
            Ok(CrawlEvent::SitemapUrl(url)) => {
                state.sitemap.insert_url(url);
                sitemap_changed = true;
            }
            Ok(CrawlEvent::SitemapPartial(reason)) => {
                state.sitemap.note_partial(reason);
                sitemap_changed = true;
            }
            Ok(CrawlEvent::SitemapDone) => {
                state.sitemap.discovery_done = true;
                state.sitemap_discovering = false;
                sitemap_changed = true;
            }
            Ok(CrawlEvent::LinkCheckStarted(total)) => {
                state.link_check_total = total;
                state.link_check_done = 0;
                state.message = format!("Checking {total} link destinations…");
                changed = true;
            }
            Ok(CrawlEvent::LinkCheck(key, result)) => {
                state.link_check_done += 1;
                state.link_check_search.insert(
                    key.clone(),
                    format!(
                        "{} {} {}",
                        result.state.label(),
                        result.reason,
                        result.status
                    )
                    .to_lowercase(),
                );
                Arc::make_mut(&mut state.link_checks).insert(key, result);
                state.message = format!(
                    "Checking links · {} of {} destinations…",
                    state.link_check_done, state.link_check_total
                );
                changed = true;
            }
            Ok(CrawlEvent::ListCheck(check)) => {
                if apply_list_check(state, &check) {
                    changed = true;
                }
            }
            Ok(CrawlEvent::BrowserSetupFailed(detail)) => {
                apply_browser_setup_failure(state, detail);
                changed = true;
            }
            Ok(CrawlEvent::Done(message, report, outcome)) => {
                finished = Some((message, report, outcome));
                break;
            }
            Err(mpsc::TryRecvError::Empty) => break,
            Err(mpsc::TryRecvError::Disconnected) => {
                finished = Some((
                    format!("{} pages on the site", state.pages.len()),
                    Box::new(std::mem::take(&mut state.sitemap)),
                    CrawlOutcome::Completed,
                ));
                break;
            }
        }
        processed += 1;
    }
    if changed {
        invalidate_inspector(state);
        let mut broken_added = false;
        for page in &state.pages[start_len..] {
            Arc::make_mut(&mut state.audit).push(page);
            broken_added |= page.status == 0 || page.status >= 400;
        }
        if broken_added {
            Arc::make_mut(&mut state.audit).rebuild_broken_links(&state.pages);
        }
        state.counts_dirty = true;
        state.message = format!("{} pages so far…", state.pages.len());
        refresh_visible(state);
    } else if sitemap_changed && state.tab == Tab::Sitemaps {
        refresh_sitemap_visible(state);
    }
    if sitemap_changed {
        // Keep Overview's coverage and its ranked model honest while sitemap discovery streams.
        // The same throttled refresh rebuilds both from retained facts.
        state.counts_dirty = true;
    }
    let counts_changed = refresh_counts(state, false);
    let did_finish = finished.is_some();
    match finished {
        Some((message, report, outcome)) => {
            state.phase = match outcome {
                CrawlOutcome::Completed => RunPhase::Completed,
                CrawlOutcome::Stopped => RunPhase::Stopped,
                CrawlOutcome::Limited => RunPhase::Limited,
                CrawlOutcome::Failed => RunPhase::Failed,
                CrawlOutcome::Blocked => RunPhase::Blocked,
            };
            state.crawl_elapsed = state.crawl_started.take().map(|started| started.elapsed());
            state.run_outcome = Some(message.clone());
            state.message = message;
            state.audit = Arc::new(Audit::from_pages(&state.pages));
            invalidate_inspector(state);
            state.sitemap = *report;
            state.sitemap_discovering = false;
            state.counts_dirty = true;
            let _ = refresh_counts(state, true);
            sort_pages(state);
            if state.tab == Tab::Sitemaps {
                sort_sitemap(state);
            }
            if structured_view_active(state) {
                refresh_visible_forced(state);
            }
            // Keep a still-valid selection; otherwise the first visible row is chosen by
            // `sync_selection`. Never jump to a Page URL while Sitemap Files is showing.
            sync_selection(state);
            if !state.pages.is_empty() {
                start_content_analysis(state);
            }
        }
        None => {
            state.job = Some(job);
            state.crawl_more = more;
        }
    }
    if did_finish {
        state.crawl_more = false;
    }
    changed || sitemap_changed || did_finish || counts_changed || state.counts_deferred
}

fn start_check(state: &mut State, manual: bool) {
    if state.update_job.is_some() {
        return;
    }
    if manual {
        state.update = UpdateUi::Checking;
    }
    let (tx, rx) = mpsc::channel();
    let waker = state.waker.clone();
    std::thread::spawn(move || {
        let result = update::check().map_err(|error| error.to_string());
        let _ = tx.send(UpdateEvent::Checked(result));
        if let Some(wake) = &waker {
            wake();
        }
    });
    state.update_job = Some(UpdateJob {
        rx,
        cancel: Arc::new(AtomicBool::new(false)),
        manual,
    });
}

fn start_download(state: &mut State) {
    if state.update_job.is_some() {
        return;
    }
    let UpdateUi::Available(offered) = std::mem::replace(&mut state.update, UpdateUi::Idle) else {
        state.update = UpdateUi::Idle;
        return;
    };
    let version = offered.version.clone();
    let total = Some(offered.asset.size);
    let (tx, rx) = mpsc::channel();
    let cancel = Arc::new(AtomicBool::new(false));
    let thread_cancel = cancel.clone();
    let waker = state.waker.clone();
    std::thread::spawn(move || {
        let progress_tx = tx.clone();
        let progress_wake = waker.clone();
        let result = update::download(&offered, &thread_cancel, move |received, total| {
            let _ = progress_tx.send(UpdateEvent::Progress { received, total });
            if let Some(wake) = &progress_wake {
                wake();
            }
        })
        .map_err(|error| error.to_string());
        let _ = tx.send(UpdateEvent::Downloaded(result));
        if let Some(wake) = &waker {
            wake();
        }
    });
    state.update = UpdateUi::Downloading {
        version,
        received: 0,
        total,
    };
    state.update_job = Some(UpdateJob {
        rx,
        cancel,
        manual: true,
    });
}

fn cancel_download(state: &mut State) {
    if let Some(job) = &state.update_job {
        job.cancel.store(true, Ordering::Relaxed);
    }
}

fn dismiss_update(state: &mut State) {
    cancel_download(state);
    state.update = UpdateUi::Idle;
}

fn skip_update(state: &mut State) {
    let version = match &state.update {
        UpdateUi::Available(offered) => Some(offered.version.clone()),
        _ => None,
    };
    if let Some(version) = version {
        let _ = state.settings.skip(&version);
    }
    state.update = UpdateUi::Idle;
}

fn can_install(state: &State) -> bool {
    !state.phase.active()
        && state.extraction_preview_job.is_none()
        && state.inventory_export_job.is_none()
        && state.inventory_prepare.is_none()
        && state.inventory_write.is_none()
        && !state.inventory_dialog_open
        && state.content_prepare.is_none()
        && state.content_job.is_none()
        && state.content_export_job.is_none()
        && state.structured_export_job.is_none()
        && state.structured_refresh.is_none()
        && matches!(state.update, UpdateUi::Ready(_))
}

fn export_writer_slot_available(state: &State) -> bool {
    state.inventory_write.is_none() && !state.inventory_dialog_open
}

fn export_lifecycle_busy(state: &State) -> bool {
    state.inventory_prepare.is_some()
        || state.inventory_export_job.is_some()
        || state.inventory_write.is_some()
        || state.inventory_dialog_open
        || state.content_export_job.is_some()
        || state.structured_export_job.is_some()
        || state.accessibility_export_job.is_some()
}

fn start_install(state: &mut State, tx: &mut Tx) {
    // Starting the helper swaps the running binary. Never begin that while a crawl is
    // feeding results into this process; the user can stop the crawl first.
    if !can_install(state) {
        return;
    }
    let UpdateUi::Ready(downloaded) = std::mem::replace(&mut state.update, UpdateUi::Installing)
    else {
        return;
    };
    match update::install::prepare(&downloaded) {
        Ok(prepared) => match update::install::start_helper(&prepared) {
            Ok(()) => {
                // Keep the lock until this process really exits. The helper polls it
                // and would otherwise be free to swap files during shutdown.
                std::mem::forget(prepared);
                tx.quit();
            }
            Err(error) => state.update = UpdateUi::Failed(error.to_string()),
        },
        Err(error) => state.update = UpdateUi::Failed(error.to_string()),
    }
}

fn check_for_updates_menu(state: &mut State, _tx: &mut Tx) {
    state.settings.clear_skip().ok();
    start_check(state, true);
}

fn retry_update(state: &mut State) {
    state.settings.clear_skip().ok();
    start_check(state, true);
}

fn validate_start(state: &State) -> Result<(String, Limits), FieldErrors> {
    let mut errors = FieldErrors::default();
    let seed = match crawl::normalize_seed(&state.url.text) {
        Ok(seed) => Some(seed),
        Err(message) => {
            errors.url = message;
            None
        }
    };
    if state.list_mode
        && let Err(message) = url_list::Scope::from_seed(&state.url.text)
    {
        errors.url = message;
    }
    let max_pages = match state.pages_limit.text.trim().parse::<usize>() {
        Ok(pages) if pages > 0 => Some(pages),
        _ => {
            errors.pages = "Enter a whole number of pages greater than 0.".into();
            None
        }
    };
    let max_depth = if state.list_mode {
        // Depth is inapplicable: only the submitted rows are scheduled.
        Some(MAX_DEPTH)
    } else {
        match state.depth_limit.text.trim().parse::<u8>() {
            Ok(depth) if depth <= 10 => Some(depth),
            _ => {
                errors.depth = "Enter a whole depth from 0 to 10.".into();
                None
            }
        }
    };
    if state.list_mode {
        match list_preview_current(state) {
            Some(preview) if preview.has_eligible() => {}
            Some(_) => {
                errors.setup = "No eligible URLs are in the preview.".into();
            }
            None => {
                errors.setup = "Preview the URL list before starting.".into();
            }
        }
    }
    if state.rendering == RenderMode::Browser && !state.browser.status.is_ready() {
        errors.setup = "Choose a usable Chrome or Chromium before starting.".into();
    }
    match (seed, max_pages, max_depth) {
        (Some(seed), Some(max_pages), Some(max_depth)) if !errors.any() => Ok((
            seed,
            Limits {
                max_pages,
                max_depth,
            },
        )),
        _ => Err(errors),
    }
}

fn focus_first_error(state: &mut State) {
    state.url.focused = false;
    state.pages_limit.focused = false;
    state.depth_limit.focused = false;
    state.view_mut().query.focused = false;
    if !state.field_errors.url.is_empty() {
        state.url.focused = true;
    } else if !state.field_errors.pages.is_empty() {
        state.pages_limit.focused = true;
    } else if !state.field_errors.depth.is_empty() {
        state.depth_limit.focused = true;
    }
    // Depth lives in the Options panel; open it whenever depth is invalid so the error is
    // visible even when another field takes focus first.
    if !state.field_errors.depth.is_empty() {
        state.crawl_options_open = true;
    }
}

fn start_crawl(state: &mut State) {
    if state.phase.active() {
        return;
    }
    if state.extraction_preview_job.is_some() {
        state.message = "Stop the extraction preview before starting a crawl.".into();
        return;
    }
    if state.inventory_prepare.is_some()
        || state.inventory_export_job.is_some()
        || state.inventory_write.is_some()
        || state.inventory_dialog_open
        || state.content_export_job.is_some()
        || state.structured_export_job.is_some()
    {
        state.message = "Finish the export before starting a crawl.".into();
        return;
    }
    let (seed, limits) = match validate_start(state) {
        Ok(plan) => plan,
        Err(errors) => {
            state.field_errors = errors;
            state.message = state.field_errors.summary();
            focus_first_error(state);
            return;
        }
    };
    let host = url::Url::parse(&seed)
        .ok()
        .and_then(|url| url.host_str().map(str::to_string))
        .unwrap_or_else(|| seed.clone());
    let list_preview = if state.list_mode {
        list_preview_current_arc(state)
    } else {
        None
    };
    let extraction_rules = draft_rules(&state.extraction_drafts);
    if let Err(errors) = extract::CompiledRules::compile(&extraction_rules) {
        state.extraction_errors = errors;
        state.extraction_editor_open = true;
        state.message = "Fix the custom extraction rule errors before crawling.".into();
        return;
    }
    cancel_content_analysis(state, false);
    state.content_analysis = None;
    state.content_phase = ContentPhase::Idle;
    state.content_message = String::new();
    state.overview.content_same_urls = 0;
    state.overview.content_similar_urls = 0;
    state.extraction_rules = extraction_rules;
    // The editor has done its job once the rules are frozen into this run. Collapse it; the
    // drafts stay intact for the next run.
    collapse_extraction_editor(state);
    state.field_errors.clear();
    state.run_outcome = None;
    // A valid new crawl starts on Overview. A URL-list run starts on its coverage table.
    // Later streaming, completion and manual tab changes never pull the person back here.
    state.tab = if state.list_mode {
        Tab::Coverage
    } else {
        Tab::Overview
    };
    // A new run starts Issues fresh: the old selection may not exist in it.
    state.issue_selected = None;
    state.issue_url_limit = issues::ISSUES_URL_STEP;
    let run_sitemaps = state.use_sitemaps && !state.list_mode;
    let run_check_links = state.check_links && !state.list_mode;
    state.run = Some(RunContext {
        seed: seed.clone(),
        host,
        limits,
        rendering: state.rendering,
        sitemaps: run_sitemaps,
        check_links: run_check_links,
        accessibility: state.accessibility_checked,
        started_utc: inventory::utc_now(),
        extraction_rules: state.extraction_rules.clone(),
        list_total: list_preview.as_ref().map_or(0, |preview| preview.eligible),
    });
    state.max_pages = limits.max_pages;
    state.phase = RunPhase::Preparing;
    state.crawl_started = Some(Instant::now());
    state.crawl_elapsed = None;
    state.export_notice = None;
    state.action_notice = None;
    state.inventory_scope_open = false;
    state.pages_epoch = state.pages_epoch.wrapping_add(1);
    state.pages.clear();
    reset_inspector_dataset(state);
    state.search_index.clear();
    if let Some(job) = state.structured_export_job.take() {
        job.cancel.store(true, Ordering::Relaxed);
    }
    reset_structured_view_cache(state);
    reset_accessibility_view_cache(state);
    state.structured_budget = Arc::new(structured_data::StructuredBudget::default());
    state.accessibility_budget = Arc::new(accessibility::Budget::default());
    state.visible.clear();
    state.audit = Arc::new(Audit::default());
    state.counts = Counts::default();
    state.counts_dirty = false;
    state.counts_deferred = false;
    state.counts_at = None;
    state.view_counts = ViewCounts::default();
    state.overview = OverviewCounts::default();
    state.overview_model = OverviewModel::default();
    state.overview_all_checks_open = true;
    state.overview_optional_open = false;
    state.export_menu_open = false;
    state.sitemap = SitemapReport::default();
    state.list_coverage.clear();
    state.list_index.clear();
    state.list_pending_checks.clear();
    state.list_visible.clear();
    state.list_search_index.clear();
    state.list_row_keys.clear();
    state.list_view.query.replace_text("");
    state.list_view.filter = CheckFilter::All;
    state.list_view.sort = ("source".into(), SortDir::Ascending);
    state.list_view.selected = None;
    clear_list_prepare(state);
    Arc::make_mut(&mut state.link_checks).clear();
    state.link_check_search.clear();
    state.link_rows.clear();
    state.link_row_keys.clear();
    state.link_search_index.clear();
    state.link_visible.clear();
    state.link_check_total = 0;
    state.link_check_done = 0;
    state.sitemap.discovery_done = !run_sitemaps;
    state.sitemap_discovering = run_sitemaps;
    state.sitemap_visible.clear();
    state.sitemap_file_visible.clear();
    state.table.clear_selection();
    reset_view_searches(state);
    state.message = match &list_preview {
        Some(preview) => format!("Preparing {} submitted URLs…", preview.eligible),
        None => format!("Preparing {seed}…"),
    };
    state.counts_dirty = true;
    let _ = refresh_counts(state, true);

    let (tx, rx) = mpsc::channel();
    let cancel = Arc::new(AtomicBool::new(false));
    let waker = state.waker.clone();
    let options = crawl::CrawlOptions {
        sitemaps: run_sitemaps,
        rendering: state.rendering,
        browser_path: state.browser.path.clone(),
        check_links: run_check_links,
        extraction_rules: state.extraction_rules.clone(),
        structured_budget: Some(state.structured_budget.clone()),
        accessibility: state.accessibility_checked,
        accessibility_budget: Some(state.accessibility_budget.clone()),
    };
    state.job = Some(CrawlJob {
        rx,
        cancel: cancel.clone(),
        stopping: false,
    });
    if let Some(preview) = list_preview.as_ref() {
        start_list_prepare(state, preview.clone());
    }
    std::thread::spawn(move || {
        let event_tx = tx.clone();
        let wake = waker.clone();
        let mut send_event = |event: crawl::CrawlEvent| {
            let event = match event {
                crawl::CrawlEvent::Page(page) => CrawlEvent::Page(page),
                crawl::CrawlEvent::SitemapFile(file) => CrawlEvent::SitemapFile(file),
                crawl::CrawlEvent::SitemapUrl(url) => CrawlEvent::SitemapUrl(url),
                crawl::CrawlEvent::SitemapPartial(reason) => CrawlEvent::SitemapPartial(reason),
                crawl::CrawlEvent::SitemapDone => CrawlEvent::SitemapDone,
                crawl::CrawlEvent::LinkCheckStarted(total) => CrawlEvent::LinkCheckStarted(total),
                crawl::CrawlEvent::LinkCheck(key, result) => CrawlEvent::LinkCheck(key, result),
                crawl::CrawlEvent::ListCheck(check) => CrawlEvent::ListCheck(check),
            };
            let _ = event_tx.send(event);
            if let Some(wake) = &wake {
                wake();
            }
        };
        let outcome = if let Some(preview) = list_preview {
            crawl::crawl_list_preview_with(
                &seed,
                limits,
                options,
                preview,
                cancel.clone(),
                &mut send_event,
            )
        } else {
            crawl::crawl_site_with(&seed, limits, options, cancel.clone(), &mut send_event)
        };
        if let Some(detail) = outcome.setup_failure {
            let _ = tx.send(CrawlEvent::BrowserSetupFailed(detail));
        }
        let _ = tx.send(CrawlEvent::Done(
            outcome.message,
            Box::new(outcome.sitemap),
            outcome.outcome,
        ));
        if let Some(wake) = &waker {
            wake();
        }
    });
}

fn collapse_extraction_editor(state: &mut State) {
    // The editor is the command-bar disclosure; `extraction_open` belongs to the Internal
    // inspector and must keep its own state when a crawl starts.
    state.extraction_editor_open = false;
}

fn reset_view_searches(state: &mut State) {
    for view in &mut state.views {
        view.query.replace_text("");
        view.filter = CheckFilter::All;
        view.selected = None;
    }
    for view in [
        &mut state.duplicate_view,
        &mut state.structured_pages_view,
        &mut state.structured_blocks_view,
    ] {
        view.query.replace_text("");
        view.filter = CheckFilter::All;
        view.selected = None;
    }
}

fn stop_crawl(state: &mut State) {
    if let Some(job) = &mut state.job {
        if !job.stopping {
            job.cancel.store(true, Ordering::Relaxed);
            job.stopping = true;
        }
        state.phase = RunPhase::Stopping;
        state.message = "Stopping…".into();
    }
}

/// Stop the crawl and kill every browser this process still owns.
///
/// `on_close` runs on the normal window-close path, which otherwise leaves the detached crawl
/// thread and its browser running. `main` calls the same cleanup after `run()` returns so the
/// quit path cannot leak either.
fn app_close(state: &mut State, _tx: &mut Tx) {
    stop_owned_work(state);
    render::kill_owned_browsers();
}

/// The state part of app close, kept separate so it can be tested without a window.
fn stop_owned_work(state: &mut State) {
    if let Some(job) = &state.job {
        job.cancel.store(true, Ordering::Relaxed);
    }
    if let Some(job) = &state.extraction_preview_job {
        job.cancel.store(true, Ordering::Relaxed);
    }
    if let Some(job) = &state.inventory_prepare {
        job.snapshot_cancel.store(true, Ordering::Relaxed);
    }
    state.inventory_prepare = None;
    if let Some(job) = &state.inventory_export_job {
        job.cancel.store(true, Ordering::Relaxed);
    }
    if let Some(job) = &state.inventory_write {
        job.cancel.store(true, Ordering::Relaxed);
        let _ = std::fs::remove_file(&job.temp_path);
    }
    state.content_prepare = None;
    if let Some(job) = &state.content_job {
        job.cancel.store(true, Ordering::Relaxed);
    }
    if let Some(job) = &state.content_export_job {
        job.cancel.store(true, Ordering::Relaxed);
    }
    if let Some(job) = state.structured_export_job.take() {
        job.cancel.store(true, Ordering::Relaxed);
    }
    cancel_structured_refresh(state);
}

fn read_is_incomplete(status: u16, content_type: &str, read: ReadState) -> bool {
    match read {
        // A transport failure is a known failed response, not a body that was cut short.
        ReadState::Failed => false,
        ReadState::Truncated => true,
        // No body is expected for an error, redirect or non-HTML response; those are known
        // states, not incomplete checks. A 200 HTML body that was never read is incomplete.
        ReadState::NotRead => status == 200 && content_type.to_ascii_lowercase().contains("html"),
        ReadState::Complete => false,
    }
}

fn page_incomplete(page: &Page) -> bool {
    !page.indexability.capture.is_complete()
        || read_is_incomplete(
            page.status,
            &page.content_type,
            page.indexability.evidence.read,
        )
}

/// Findings in an assessment that are observations, not just "this capture did not finish".
fn assessment_has_known_finding(assessment: &Assessment) -> bool {
    assessment.findings.iter().any(|finding| {
        finding.severity != Severity::Info
            && !matches!(
                finding.code,
                FindingCode::CaptureIncomplete
                    | FindingCode::BodyTruncated
                    | FindingCode::EvidenceTruncated
                    | FindingCode::BodyNotRead
            )
    })
}

/// A known finding at the current view's semantics. Incompleteness and a confirmed observation
/// can coexist: a retained noindex or observed error is still a finding when the capture is
/// incomplete. Completed content claims remain gated by `content_issue`.
fn page_has_finding(tab: Tab, page: &Page, audit: &Audit) -> bool {
    match tab {
        Tab::Overview | Tab::Issues => false,
        Tab::Internal => assessment_has_known_finding(&page.indexability),
        Tab::Titles => content_issue(page, audit, ContentCheck::Title),
        Tab::Meta => content_issue(page, audit, ContentCheck::Meta),
        Tab::H1 => content_issue(page, audit, ContentCheck::H1),
        Tab::Canonical => content_issue(page, audit, ContentCheck::Canonical),
        Tab::Images => content_issue(page, audit, ContentCheck::Images),
        Tab::Response => !(200..=299).contains(&page.status),
        Tab::Links => audit.has_broken_links(page),
        Tab::Sitemaps | Tab::Coverage => false,
    }
}

/// Lowercased facts the result search reads, built once per page.
fn page_search_text(page: &Page) -> String {
    let mut text = String::with_capacity(
        page.url.len()
            + page.title.len()
            + page.meta_description.len()
            + page.canonical.len()
            + page.content_type.len()
            + 56,
    );
    text.push_str(&page.url);
    text.push(' ');
    text.push_str(&page.title);
    text.push(' ');
    text.push_str(&page.meta_description);
    for h1 in &page.h1s {
        text.push(' ');
        text.push_str(h1);
    }
    text.push(' ');
    text.push_str(&page.canonical);
    text.push(' ');
    text.push_str(&page.content_type);
    text.to_lowercase()
}

fn normalized_query(query: &str) -> String {
    query.trim().to_lowercase()
}

fn page_matches_query(state: &State, index: usize, tab: Tab, needle: &str) -> bool {
    if state
        .search_index
        .get(index)
        .is_some_and(|text| text.contains(needle))
    {
        return true;
    }
    let Some(page) = state.pages.get(index) else {
        return false;
    };
    issue_for(tab, page, &state.audit)
        .to_lowercase()
        .contains(needle)
}

fn sitemap_url_incomplete(entry: &SitemapUrl) -> bool {
    entry.state != UrlState::Checked
        || !entry.assessment.capture.is_complete()
        || read_is_incomplete(
            entry.status,
            &entry.content_type,
            entry.assessment.evidence.read,
        )
}

fn sitemap_url_has_finding(entry: &SitemapUrl) -> bool {
    match entry.state {
        UrlState::Checked => assessment_has_known_finding(&entry.assessment),
        // Blocked, skipped and not-checked are known coverage states that need attention, not
        // completed clean checks. They may also appear under Incomplete.
        UrlState::Blocked | UrlState::Skipped | UrlState::NotChecked => true,
        UrlState::Pending => false,
    }
}

fn sitemap_file_incomplete(file: &SitemapFile) -> bool {
    matches!(file.state, FileState::Pending | FileState::Skipped)
}

fn sitemap_file_has_finding(file: &SitemapFile) -> bool {
    match file.state {
        FileState::Error | FileState::Skipped => true,
        // A successful read can still carry a document-level issue; guessed absence and
        // pending discovery are informational rather than findings.
        FileState::Ok => file.needs_attention(),
        FileState::Absent | FileState::Pending => false,
    }
}

fn visible_id_ref(state: &State, row: usize) -> Option<&str> {
    if state.tab == Tab::Coverage {
        return list_visible_id_ref(state, row);
    }
    if state.tab == Tab::Internal && state.internal_view == InternalView::DuplicateContent {
        let row = *state.content_visible.get(row)?;
        return state.content_row_keys.get(row).map(String::as_str);
    }
    if structured_pages_active(state) {
        return state
            .structured_pages_visible
            .get(row)
            .and_then(|index| state.pages.get(*index))
            .map(|page| page.url.as_str());
    }
    if structured_blocks_active(state) {
        let row = *state.structured_block_visible.get(row)?;
        return state.structured_block_keys.get(row).map(String::as_str);
    }
    if accessibility_pages_active(state) {
        return state
            .accessibility_pages_visible
            .get(row)
            .and_then(|index| state.pages.get(*index))
            .map(|page| page.url.as_str());
    }
    if accessibility_rules_active(state) {
        let row = *state.accessibility_rule_visible.get(row)?;
        return state
            .accessibility_rule_rows
            .get(row)
            .map(|rule| rule.key.as_str());
    }
    if state.tab == Tab::Links && state.links_view == LinksView::Evidence {
        let row = *state.link_visible.get(row)?;
        return state.link_row_keys.get(row).map(String::as_str);
    }
    if state.tab == Tab::Sitemaps {
        return match state.sitemap_view {
            SitemapView::Urls => state
                .sitemap_visible
                .get(row)
                .and_then(|index| state.sitemap.urls.get(*index))
                .map(|entry| entry.url.as_str()),
            SitemapView::Files => state
                .sitemap_file_visible
                .get(row)
                .and_then(|index| state.sitemap.files.get(*index))
                .map(|file| file.url.as_str()),
        };
    }
    state
        .visible
        .get(row)
        .and_then(|index| state.pages.get(*index))
        .map(|page| page.url.as_str())
}

fn visible_id(state: &State, row: usize) -> Option<String> {
    visible_id_ref(state, row).map(str::to_string)
}

/// Keep the selected row inside the visible set, choosing the first visible row when the old
/// selection was filtered out and clearing it when nothing is visible.
fn sync_selection(state: &mut State) {
    if summary_tab(state.tab) {
        return;
    }
    if state.tab == Tab::Coverage {
        sync_list_selection(state);
        return;
    }
    if state.tab == Tab::Internal && state.internal_view == InternalView::DuplicateContent {
        let count = visible_len(state);
        let chosen = state
            .duplicate_view
            .selected
            .clone()
            .filter(|id| (0..count).any(|row| visible_id_ref(state, row) == Some(id.as_str())))
            .or_else(|| visible_id(state, 0));
        match chosen {
            Some(id) => {
                state.duplicate_view.selected = Some(id.clone());
                state.table.select(id);
            }
            None => {
                state.duplicate_view.selected = None;
                state.table.clear_selection();
            }
        }
        return;
    }
    if accessibility_view_active(state) {
        let count = visible_len(state);
        let current = state.view().selected.clone();
        let chosen = current
            .filter(|id| (0..count).any(|row| visible_id_ref(state, row) == Some(id.as_str())))
            .or_else(|| visible_id(state, 0));
        match chosen {
            Some(id) => {
                state.view_mut().selected = Some(id.clone());
                state.table.select(id);
            }
            None => {
                state.view_mut().selected = None;
                state.table.clear_selection();
            }
        }
        return;
    }
    if structured_view_active(state) {
        let count = visible_len(state);
        let current = state.view().selected.clone();
        let chosen = current
            .filter(|id| (0..count).any(|row| visible_id_ref(state, row) == Some(id.as_str())))
            .or_else(|| visible_id(state, 0));
        match chosen {
            Some(id) => {
                state.view_mut().selected = Some(id.clone());
                state.table.select(id);
            }
            None => {
                state.view_mut().selected = None;
                state.table.clear_selection();
            }
        }
        return;
    }
    if state.tab == Tab::Links && state.links_view == LinksView::Evidence {
        let count = visible_len(state);
        let chosen = state
            .link_view
            .selected
            .clone()
            .filter(|id| (0..count).any(|row| visible_id_ref(state, row) == Some(id.as_str())))
            .or_else(|| visible_id(state, 0));
        match chosen {
            Some(id) => {
                state.link_view.selected = Some(id.clone());
                state.table.select(id);
            }
            None => {
                state.link_view.selected = None;
                state.table.clear_selection();
            }
        }
        return;
    }
    let count = visible_len(state);
    let desired = state.view().selected.as_deref();
    let chosen = desired
        .filter(|id| (0..count).any(|row| visible_id_ref(state, row) == Some(*id)))
        .map(str::to_string)
        .or_else(|| visible_id(state, 0));
    sync_relation_selection(state, chosen.as_deref());
    match chosen {
        Some(id) => {
            state.table.select(id.clone());
            state.view_mut().selected = Some(id);
        }
        None => {
            state.table.clear_selection();
            state.view_mut().selected = None;
        }
    }
}

fn apply_page_sort(state: &mut State, force: bool) {
    // While a crawl streams, new rows append instead of re-sorting the list under the
    // pointer. The run finishes with a deliberate sort, and user actions force one.
    if !force && state.phase.active() {
        return;
    }
    let (column, dir) = state.view().sort.clone();
    let tab = state.tab;
    let State { pages, audit, .. } = state;
    state.visible.sort_by(|left, right| {
        dir.apply(compare(&pages[*left], &pages[*right], tab, &column, audit))
    });
}

fn refresh_visible(state: &mut State) {
    refresh_visible_inner(state, false);
}

fn refresh_visible_forced(state: &mut State) {
    refresh_visible_inner(state, true);
}

fn list_outcome_rank(outcome: ListOutcome) -> u8 {
    match outcome {
        ListOutcome::Failed => 0,
        ListOutcome::Blocked => 1,
        ListOutcome::Invalid => 2,
        ListOutcome::OutOfScope => 3,
        ListOutcome::Unchecked => 4,
        ListOutcome::Checked => 5,
        ListOutcome::Duplicate => 6,
        ListOutcome::Eligible => 7,
    }
}

fn compare_list_entries(
    left: &url_list::Entry,
    right: &url_list::Entry,
    column: &str,
) -> std::cmp::Ordering {
    match column {
        "original" => left.original.cmp(&right.original),
        "normalized" => left.normalized.cmp(&right.normalized),
        "outcome" => list_outcome_rank(left.outcome).cmp(&list_outcome_rank(right.outcome)),
        "reason" => left.reason.cmp(&right.reason),
        "status" => left.status.cmp(&right.status),
        "final" => left.final_url.cmp(&right.final_url),
        "duplicate" => left.duplicate_of.cmp(&right.duplicate_of),
        _ => left.source_row.cmp(&right.source_row),
    }
}

fn refresh_list_visible_inner(state: &mut State, force: bool) {
    let filter = state.list_view.filter;
    let needle = normalized_query(&state.list_view.query.text);
    let mut findings = 0;
    let mut incomplete = 0;
    let mut matching = Vec::new();
    for (index, entry) in state.list_coverage.iter().enumerate() {
        let is_incomplete = entry.outcome.is_incomplete();
        let is_finding = entry.outcome.is_finding();
        incomplete += usize::from(is_incomplete);
        findings += usize::from(is_finding);
        let keep = match filter {
            CheckFilter::All => true,
            CheckFilter::Findings => is_finding,
            CheckFilter::Incomplete => is_incomplete,
        };
        if !keep {
            continue;
        }
        if !needle.is_empty()
            && !state
                .list_search_index
                .get(index)
                .is_some_and(|text| text.contains(&needle))
        {
            continue;
        }
        matching.push(index);
    }
    state.view_counts = ViewCounts {
        total: state.list_coverage.len(),
        findings,
        incomplete,
    };
    state.list_visible = matching;
    if force || !state.phase.active() {
        let (column, dir) = state.list_view.sort.clone();
        state.list_visible.sort_by(|left, right| {
            dir.apply(compare_list_entries(
                &state.list_coverage[*left],
                &state.list_coverage[*right],
                &column,
            ))
        });
    }
    sync_list_selection(state);
}

fn refresh_list_visible_forced(state: &mut State) {
    refresh_list_visible_inner(state, true);
}

fn sync_list_selection(state: &mut State) {
    let count = state.list_visible.len();
    let chosen = state
        .list_view
        .selected
        .clone()
        .filter(|id| (0..count).any(|row| list_visible_id_ref(state, row) == Some(id.as_str())))
        .or_else(|| list_visible_id(state, 0));
    match chosen {
        Some(id) => {
            state.list_view.selected = Some(id.clone());
            state.table.select(id);
        }
        None => {
            state.list_view.selected = None;
            state.table.clear_selection();
        }
    }
}

fn list_visible_id_ref(state: &State, row: usize) -> Option<&str> {
    let index = *state.list_visible.get(row)?;
    state.list_row_keys.get(index).map(String::as_str)
}

fn list_visible_id(state: &State, row: usize) -> Option<String> {
    list_visible_id_ref(state, row).map(str::to_string)
}

fn refresh_visible_inner(state: &mut State, force: bool) {
    if state.tab == Tab::Coverage {
        refresh_list_visible_inner(state, force);
        return;
    }
    if state.tab == Tab::Internal && state.internal_view == InternalView::DuplicateContent {
        refresh_content_visible_inner(state, force);
        return;
    }
    if accessibility_view_active(state) {
        refresh_accessibility_visible_inner(state, force);
        return;
    }
    if structured_view_active(state) {
        refresh_structured_visible_inner(state, force);
        return;
    }
    if state.tab == Tab::Links && state.links_view == LinksView::Evidence {
        refresh_link_visible_inner(state, force);
        return;
    }
    if summary_tab(state.tab) {
        // Overview and Issues are summaries, not URL tables. The dedicated tables keep their own filters,
        // searches and selections until a person explicitly opens one.
        return;
    }
    if state.tab == Tab::Sitemaps {
        refresh_sitemap_visible_inner(state, force);
        return;
    }
    let tab = state.tab;
    let filter = state.view().filter;
    let needle = normalized_query(&state.view().query.text);
    let mut findings = 0;
    let mut incomplete = 0;
    let mut matching = Vec::new();
    for (index, page) in state.pages.iter().enumerate() {
        let is_incomplete = page_incomplete(page);
        let is_finding = page_has_finding(tab, page, &state.audit);
        incomplete += usize::from(is_incomplete);
        findings += usize::from(is_finding);
        let keep = match filter {
            CheckFilter::All => true,
            CheckFilter::Findings => is_finding,
            CheckFilter::Incomplete => is_incomplete,
        };
        if !keep {
            continue;
        }
        if !needle.is_empty() && !page_matches_query(state, index, tab, &needle) {
            continue;
        }
        matching.push(index);
    }
    state.view_counts = ViewCounts {
        total: state.pages.len(),
        findings,
        incomplete,
    };
    if !force && state.phase.active() {
        // Incoming rows append; existing rows keep the order the person already chose and is
        // reading, even while new crawl events arrive.
        state.visible = merge_streaming_order(&state.visible, &matching);
    } else {
        state.visible = matching;
        apply_page_sort(state, force);
    }
    sync_selection(state);
}

fn content_row_search(analysis: &ContentAnalysis, row: ContentRowRef) -> String {
    match row {
        ContentRowRef::Group(index) => {
            analysis
                .groups
                .get(index)
                .map_or_else(String::new, |group| {
                    let text = format!(
                        "{} same normalized text {} {} {}",
                        group.representative,
                        group.stage.label(),
                        group.scope.map_or("", content::ContentScope::label),
                        group.hash_hex
                    );
                    text.to_lowercase()
                })
        }
        ContentRowRef::Pair(index) => analysis.pairs.get(index).map_or_else(String::new, |pair| {
            format!(
                "{} {} {} {} {} {} {} {}",
                pair.left,
                pair.right,
                pair.left_group,
                pair.right_group,
                pair.left_stage.label(),
                pair.right_stage.label(),
                pair.left_scope.map_or("", content::ContentScope::label),
                pair.right_scope.map_or("", content::ContentScope::label)
            )
            .to_lowercase()
        }),
        ContentRowRef::NotCompared(index) => {
            analysis
                .not_compared
                .get(index)
                .map_or_else(String::new, |item| {
                    format!(
                        "{} {} {} {}",
                        item.url,
                        item.stage.label(),
                        item.analysis_state.label(),
                        item.reason
                    )
                    .to_lowercase()
                })
        }
    }
}

fn matching_member_groups(
    analysis: &ContentAnalysis,
    needle: &str,
) -> std::collections::BTreeSet<String> {
    analysis
        .member_groups
        .iter()
        .filter(|(url, _)| needle.is_empty() || url.contains(needle))
        .flat_map(|(_, groups)| groups.iter().cloned())
        .collect()
}

fn content_row_matches(
    analysis: &ContentAnalysis,
    row: ContentRowRef,
    needle: &str,
    member_groups: &std::collections::BTreeSet<String>,
) -> bool {
    if needle.is_empty() || content_row_search(analysis, row).contains(needle) {
        return true;
    }
    match row {
        ContentRowRef::Group(index) => analysis
            .groups
            .get(index)
            .is_some_and(|group| member_groups.contains(&group.id)),
        ContentRowRef::Pair(index) => analysis.pairs.get(index).is_some_and(|pair| {
            member_groups.contains(&pair.left_group) || member_groups.contains(&pair.right_group)
        }),
        ContentRowRef::NotCompared(_) => false,
    }
}

fn rebuild_content_rows(state: &mut State) {
    state.content_rows.clear();
    state.content_row_keys.clear();
    state.content_search.clear();
    let Some(analysis) = state.content_analysis.clone() else {
        return;
    };
    let rows = match state.duplicate_subview {
        DuplicateSubview::SameText => (0..analysis.groups.len())
            .map(ContentRowRef::Group)
            .collect::<Vec<_>>(),
        DuplicateSubview::Similar => (0..analysis.pairs.len())
            .map(ContentRowRef::Pair)
            .collect::<Vec<_>>(),
        DuplicateSubview::NotCompared => (0..analysis.not_compared.len())
            .map(ContentRowRef::NotCompared)
            .collect::<Vec<_>>(),
    };
    let (column, direction) = state.duplicate_view.sort.clone();
    let query_active = !state.duplicate_view.query.text.trim().is_empty();
    let mut keyed = rows
        .into_iter()
        .map(|row| {
            let key = match row {
                ContentRowRef::Group(index) => analysis
                    .groups
                    .get(index)
                    .map(|group| group.id.clone())
                    .unwrap_or_default(),
                ContentRowRef::Pair(index) => analysis
                    .pairs
                    .get(index)
                    .map(|pair| pair.id.clone())
                    .unwrap_or_default(),
                ContentRowRef::NotCompared(index) => analysis
                    .not_compared
                    .get(index)
                    .map(|item| format!("not-{}", item.url))
                    .unwrap_or_default(),
            };
            let search = if query_active {
                content_row_search(&analysis, row)
            } else {
                String::new()
            };
            (row, key, search)
        })
        .collect::<Vec<_>>();
    keyed.sort_by(|left, right| {
        direction.apply(compare_content_rows(&analysis, left.0, right.0, &column))
    });
    for (row, key, search) in keyed {
        state.content_rows.push(row);
        state.content_row_keys.push(key);
        state.content_search.push(search);
    }
}

fn compare_content_rows(
    analysis: &ContentAnalysis,
    left: ContentRowRef,
    right: ContentRowRef,
    column: &str,
) -> std::cmp::Ordering {
    match (left, right) {
        (ContentRowRef::Group(left), ContentRowRef::Group(right)) => {
            let (Some(left), Some(right)) = (analysis.groups.get(left), analysis.groups.get(right))
            else {
                return std::cmp::Ordering::Equal;
            };
            match column {
                "matches" => left.members.len().cmp(&right.members.len()),
                "chars" => left.normalized_chars.cmp(&right.normalized_chars),
                "stage" => left.stage.label().cmp(right.stage.label()),
                _ => left.representative.cmp(&right.representative),
            }
        }
        (ContentRowRef::Pair(left), ContentRowRef::Pair(right)) => {
            let (Some(left), Some(right)) = (analysis.pairs.get(left), analysis.pairs.get(right))
            else {
                return std::cmp::Ordering::Equal;
            };
            match column {
                "overlap" => left
                    .score
                    .partial_cmp(&right.score)
                    .unwrap_or(std::cmp::Ordering::Equal),
                "members" => (left.left_members + left.right_members)
                    .cmp(&(right.left_members + right.right_members)),
                "stage" => left.left_stage.label().cmp(right.left_stage.label()),
                _ => left
                    .left
                    .cmp(&right.left)
                    .then_with(|| left.right.cmp(&right.right)),
            }
        }
        (ContentRowRef::NotCompared(left), ContentRowRef::NotCompared(right)) => {
            let (Some(left), Some(right)) = (
                analysis.not_compared.get(left),
                analysis.not_compared.get(right),
            ) else {
                return std::cmp::Ordering::Equal;
            };
            match column {
                "reason" => left.reason.cmp(&right.reason),
                "stage" => left.stage.label().cmp(right.stage.label()),
                _ => left.url.cmp(&right.url),
            }
        }
        _ => std::cmp::Ordering::Equal,
    }
}

fn refresh_content_visible_inner(state: &mut State, _force: bool) {
    rebuild_content_rows(state);
    let needle = normalized_query(&state.duplicate_view.query.text);
    let Some(analysis) = state.content_analysis.clone() else {
        state.content_visible.clear();
        return;
    };
    let member_groups = if needle.is_empty() {
        std::collections::BTreeSet::new()
    } else {
        matching_member_groups(&analysis, &needle)
    };
    let mut matching = Vec::new();
    for (index, row) in state.content_rows.iter().enumerate() {
        if content_row_matches(&analysis, *row, &needle, &member_groups) {
            matching.push(index);
        }
    }
    state.content_visible = matching;
    let total = state.content_rows.len();
    state.view_counts = ViewCounts {
        total,
        findings: if state.duplicate_subview == DuplicateSubview::NotCompared {
            0
        } else {
            total
        },
        incomplete: if state.duplicate_subview == DuplicateSubview::NotCompared {
            total
        } else {
            0
        },
    };
    sync_selection(state);
}

fn set_content_sort(state: &mut State, column: &str, direction: SortDir) {
    state.duplicate_view.sort = (column.to_string(), direction);
    state.table.set_sort(column, direction);
    refresh_visible_forced(state);
}

const MAX_STRUCTURED_SEARCH_BYTES: usize = 8 * 1024;
const MAX_STRUCTURED_BLOCK_ROWS: usize = 100_000;
/// Small fixtures keep the original immediate projection. Above these row counts the same
/// pure projection runs on a worker so no single UI step indexes or sorts the whole corpus.
const STRUCTURED_SYNC_PAGES: usize = 256;
const STRUCTURED_SYNC_BLOCKS: usize = 2_048;
/// Pointer-only page facts added per poll while a large snapshot is being prepared.
const STRUCTURED_FACT_BATCH: usize = 2_048;
/// Conservative slot estimates include allocator/growth headroom; the budget is a retained
/// data ledger, not an exact allocator account.
const STRUCTURED_VISIBLE_SLOT: usize = 2 * std::mem::size_of::<usize>();
const STRUCTURED_BLOCK_SLOT: usize = 2 * std::mem::size_of::<StructuredBlockRef>();
const STRUCTURED_KEY_OVERHEAD: usize = 2 * std::mem::size_of::<usize>() + 32;

fn structured_search_field(field: &str, needle: &str) -> bool {
    field.to_lowercase().contains(needle)
}

/// Match every retained supported field independently. There is no concatenated 8 KiB
/// prefix, so a marker in the last retained type/ID/path or a later script ID still matches.
fn structured_page_matches(url: &str, report: &structured_data::PageReport, needle: &str) -> bool {
    if needle.is_empty() {
        return true;
    }
    macro_rules! hit {
        ($value:expr) => {
            if structured_search_field($value, needle) {
                return true;
            }
        };
    }
    hit!(url);
    hit!(report.stage.label());
    hit!(report.capture.label());
    hit!(report.inspection.label());
    hit!(&report.capture_reason);
    hit!(&report.inspection_reason);
    for limitation in &report.limitations {
        hit!(limitation);
    }
    for block in &report.blocks {
        hit!(&block.script_id);
        hit!(&block.declared_type);
        hit!(block.syntax.label());
        hit!(block.root.label());
        hit!(block.inventory.label());
        if let Some(error) = &block.error {
            hit!(&error.message);
            hit!(error.category.label());
        }
        for item in &block.types {
            hit!(&item.value);
            hit!(&item.path);
        }
        for item in &block.ids {
            hit!(&item.value);
            hit!(&item.path);
        }
        for item in &block.duplicates {
            hit!(&item.key);
            hit!(&item.path);
        }
        for limitation in &block.limitations {
            hit!(limitation);
        }
    }
    false
}

fn structured_block_matches(url: &str, block: &structured_data::Block, needle: &str) -> bool {
    if needle.is_empty() {
        return true;
    }
    macro_rules! hit {
        ($value:expr) => {
            if structured_search_field($value, needle) {
                return true;
            }
        };
    }
    let ordinal = block.ordinal.to_string();
    hit!(url);
    hit!(&ordinal);
    hit!(&block.script_id);
    hit!(&block.declared_type);
    hit!(&block.src);
    hit!(block.syntax.label());
    hit!(block.root.label());
    hit!(block.inventory.label());
    if let Some(error) = &block.error {
        hit!(&error.message);
        hit!(error.category.label());
    }
    for item in &block.types {
        hit!(&item.value);
        hit!(&item.path);
    }
    for item in &block.ids {
        hit!(&item.value);
        hit!(&item.path);
    }
    for item in &block.duplicates {
        hit!(&item.key);
        hit!(&item.path);
    }
    for limitation in &block.limitations {
        hit!(limitation);
    }
    false
}

fn structured_block_finding(page: &Page, block: &structured_data::Block) -> bool {
    page.structured.capture == structured_data::CaptureCompleteness::Complete
        && (block.is_parse_finding() || block.has_duplicate_finding())
}

fn structured_block_incomplete(page: &Page, block: &structured_data::Block) -> bool {
    page.structured.capture != structured_data::CaptureCompleteness::Complete
        || page.structured.inspection != structured_data::InspectionCoverage::Complete
        || matches!(
            block.syntax,
            structured_data::SyntaxOutcome::ParserLimit
                | structured_data::SyntaxOutcome::NotInspected
                | structured_data::SyntaxOutcome::Cancelled
        )
}

fn reset_structured_caches(state: &mut State) {
    state
        .structured_budget
        .release(state.structured_facts_bytes);
    state
        .structured_budget
        .release(state.structured_pages_cache_bytes);
    state
        .structured_budget
        .release(state.structured_blocks_cache_bytes);
    state.structured_facts.clear();
    state.structured_facts_epoch = state.pages_epoch;
    state.structured_facts_bytes = 0;
    state.structured_pages_cache_bytes = 0;
    state.structured_blocks_cache_bytes = 0;
    state.structured_pages_visible.clear();
    state.structured_pages_streamed = 0;
    state.structured_blocks.clear();
    state.structured_block_keys.clear();
    state.structured_block_visible.clear();
    state.structured_blocks_limited = false;
    state.structured_block_pages = 0;
    state.structured_index_limited = None;
    state.view_counts = ViewCounts::default();
}

fn reset_structured_view_cache(state: &mut State) {
    cancel_structured_refresh(state);
    reset_structured_caches(state);
}

fn cancel_accessibility_refresh(state: &mut State) {
    state.accessibility_generation = state.accessibility_generation.wrapping_add(1);
    if let Some(job) = state.accessibility_refresh.take() {
        job.cancel.store(true, Ordering::Relaxed);
    }
}

fn reset_accessibility_view_cache(state: &mut State) {
    cancel_accessibility_refresh(state);
    state.accessibility_pages_visible.clear();
    state.accessibility_rule_rows.clear();
    state.accessibility_rule_visible.clear();
    state.accessibility_index_limited = None;
}

fn accessibility_job_matches(
    state: &State,
    view: AccessibilityView,
    query: &str,
    filter: CheckFilter,
    sort: &(String, SortDir),
) -> bool {
    state.accessibility_refresh.as_ref().is_some_and(|job| {
        job.view == view
            && job.epoch == state.pages_epoch
            && job.query == query
            && job.filter == filter
            && &job.sort == sort
    })
}

/// One bounded pass over the retained reports. The ledger estimate comes from the coverage
/// counters already kept on each report, so a 50k-page refresh does not walk every rule/node
/// again on the UI thread before the worker starts.
fn accessibility_snapshot(
    pages: &[Page],
    query_len: usize,
) -> (Vec<(usize, Arc<accessibility::Report>)>, usize) {
    let mut facts = Vec::with_capacity(pages.len());
    let mut occurrences = 0usize;
    let mut rules = 0usize;
    for (index, page) in pages.iter().enumerate() {
        let report = &page.accessibility;
        occurrences = occurrences.saturating_add(report.scan.coverage.occurrences_retained);
        rules = rules.saturating_add(report.scan.coverage.rules_retained);
        facts.push((index, report.clone()));
    }
    let snapshot_bytes = facts
        .len()
        .saturating_mul(32)
        .saturating_add(occurrences.saturating_mul(24))
        .saturating_add(rules.min(MAX_ACCESSIBILITY_RULE_GROUPS).saturating_mul(256))
        .saturating_add(query_len)
        .saturating_add(4096);
    (facts, snapshot_bytes)
}

fn refresh_accessibility_visible_inner(state: &mut State, force: bool) {
    let view = state.accessibility_view;
    let query = normalized_query(&state.view().query.text);
    let filter = state.view().filter;
    let sort = state.view().sort.clone();
    if !force && accessibility_job_matches(state, view, &query, filter, &sort) {
        return;
    }
    let epoch = state.pages_epoch;
    let pages_len = state.pages.len();
    cancel_accessibility_refresh(state);
    if pages_len == 0 {
        state.accessibility_pages_visible.clear();
        state.accessibility_rule_rows.clear();
        state.accessibility_rule_visible.clear();
        state.accessibility_index_limited = None;
        state.view_counts = ViewCounts::default();
        sync_selection(state);
        return;
    }
    let generation = state.accessibility_generation;
    let (facts, snapshot_bytes) = accessibility_snapshot(&state.pages, query.len());
    if !state.accessibility_budget.try_reserve(snapshot_bytes, 0) {
        state.accessibility_index_limited = Some(Arc::from(
            "The accessibility view snapshot could not fit the 64 MiB run ledger",
        ));
        return;
    }
    let lease = AccessibilityLease::new(state.accessibility_budget.clone(), snapshot_bytes);
    let worker_lease = lease.clone();
    let cancel = Arc::new(AtomicBool::new(false));
    let worker_cancel = cancel.clone();
    let (tx, rx) = mpsc::channel();
    let waker = state.waker.clone();
    state.accessibility_refresh = Some(AccessibilityRefreshJob {
        rx,
        cancel,
        generation,
        epoch,
        pages_len,
        view,
        query: query.clone(),
        filter,
        sort: sort.clone(),
        _lease: lease,
    });
    std::thread::spawn(move || {
        let _worker_lease = worker_lease;
        let outcome = compute_accessibility_outcome(
            view,
            generation,
            epoch,
            pages_len,
            facts,
            &query,
            filter,
            &sort,
            &worker_cancel,
        );
        if let Some(outcome) = outcome
            && tx.send(outcome).is_ok()
            && let Some(wake) = &waker
        {
            wake();
        }
    });
}

fn poll_accessibility_view(state: &mut State) -> bool {
    let Some(job) = state.accessibility_refresh.take() else {
        return false;
    };
    if job.generation != state.accessibility_generation {
        return false;
    }
    match job.rx.try_recv() {
        Ok(outcome) => {
            if outcome.generation != state.accessibility_generation
                || outcome.view != state.accessibility_view
                || outcome.epoch != state.pages_epoch
            {
                return false;
            }
            if outcome.pages_len != state.pages.len() {
                refresh_visible_forced(state);
                return true;
            }
            state.accessibility_pages_visible = outcome.pages_visible;
            state.accessibility_rule_rows = outcome.rule_rows;
            state.accessibility_rule_visible = outcome.rule_visible;
            state.accessibility_index_limited = outcome.limited;
            state.view_counts = outcome.counts;
            sync_selection(state);
            true
        }
        Err(mpsc::TryRecvError::Empty) => {
            if job.pages_len != state.pages.len() {
                refresh_visible_forced(state);
                return true;
            }
            state.accessibility_refresh = Some(job);
            false
        }
        Err(mpsc::TryRecvError::Disconnected) => {
            if job.view == state.accessibility_view {
                state.accessibility_index_limited = Some(Arc::from(
                    "The accessibility view worker stopped without a result",
                ));
            }
            true
        }
    }
}

fn accessibility_page_order(
    left: &(usize, Arc<accessibility::Report>),
    right: &(usize, Arc<accessibility::Report>),
    column: &str,
) -> std::cmp::Ordering {
    match column {
        "url" => left.1.scan.requested_url.cmp(&right.1.scan.requested_url),
        "state" => left
            .1
            .state()
            .label()
            .cmp(right.1.state().label())
            .then_with(|| left.1.scan.requested_url.cmp(&right.1.scan.requested_url)),
        "violations" => left
            .1
            .violation_occurrences()
            .cmp(&right.1.violation_occurrences())
            .then_with(|| left.1.scan.requested_url.cmp(&right.1.scan.requested_url)),
        "review" => left
            .1
            .needs_review_occurrences()
            .cmp(&right.1.needs_review_occurrences())
            .then_with(|| left.1.scan.requested_url.cmp(&right.1.scan.requested_url)),
        "impact" => left
            .1
            .max_impact()
            .cmp(&right.1.max_impact())
            .then_with(|| left.1.scan.requested_url.cmp(&right.1.scan.requested_url)),
        "coverage" => left
            .1
            .coverage_label()
            .cmp(&right.1.coverage_label())
            .then_with(|| left.1.scan.requested_url.cmp(&right.1.scan.requested_url)),
        _ => left.1.scan.requested_url.cmp(&right.1.scan.requested_url),
    }
}

/// Retained occurrence rows, or the known reported total when the ledger kept only a rule
/// summary. This keeps a budget-limited group from reading as zero affected occurrences.
fn accessibility_rule_occurrence_count(rule: &AccessibilityRuleRow) -> usize {
    if rule.occurrences.is_empty() && rule.nodes_truncated {
        rule.nodes_reported
    } else {
        rule.occurrences.len()
    }
}

fn accessibility_rule_order(
    left: &AccessibilityRuleRow,
    right: &AccessibilityRuleRow,
    column: &str,
) -> std::cmp::Ordering {
    match column {
        "rule" => left
            .rule_id
            .cmp(&right.rule_id)
            .then_with(|| left.kind.cmp(&right.kind)),
        "kind" => left
            .kind
            .cmp(&right.kind)
            .then_with(|| left.rule_id.cmp(&right.rule_id)),
        "impact" => left
            .impact
            .cmp(&right.impact)
            .then_with(|| left.rule_id.cmp(&right.rule_id)),
        "urls" => left
            .affected
            .len()
            .cmp(&right.affected.len())
            .then_with(|| left.rule_id.cmp(&right.rule_id)),
        "occurrences" => accessibility_rule_occurrence_count(left)
            .cmp(&accessibility_rule_occurrence_count(right))
            .then_with(|| left.rule_id.cmp(&right.rule_id)),
        "title" => left.title.cmp(&right.title),
        _ => left.rule_id.cmp(&right.rule_id),
    }
}

fn accessibility_rule_matches(
    row: &AccessibilityRuleRow,
    facts: &[(usize, Arc<accessibility::Report>)],
    needle: &str,
) -> bool {
    if row.rule_id.to_lowercase().contains(needle)
        || row.title.to_lowercase().contains(needle)
        || row.description.to_lowercase().contains(needle)
        || row
            .tags
            .iter()
            .any(|tag| tag.to_lowercase().contains(needle))
        || row.help_url.to_lowercase().contains(needle)
        || row.impact.label().to_lowercase().contains(needle)
        || row.kind.label().to_lowercase().contains(needle)
    {
        return true;
    }
    for page in &row.affected {
        if let Some((_, report)) = facts.get(*page)
            && (report.scan.requested_url.to_lowercase().contains(needle)
                || report.scan.observed_url.to_lowercase().contains(needle))
        {
            return true;
        }
    }
    row.occurrences.iter().any(|(page, rule, node)| {
        facts
            .get(*page)
            .and_then(|(_, report)| report.scan.rules.get(*rule))
            .and_then(|rule| rule.nodes.get(*node))
            .is_some_and(|node| {
                node.html.to_lowercase().contains(needle)
                    || node.failure.to_lowercase().contains(needle)
                    || node
                        .target
                        .iter()
                        .flatten()
                        .any(|part| part.to_lowercase().contains(needle))
            })
    })
}

#[allow(clippy::too_many_arguments)]
fn compute_accessibility_outcome(
    view: AccessibilityView,
    generation: u64,
    epoch: u64,
    pages_len: usize,
    facts: Vec<(usize, Arc<accessibility::Report>)>,
    query: &str,
    filter: CheckFilter,
    sort: &(String, SortDir),
    cancel: &AtomicBool,
) -> Option<AccessibilityOutcome> {
    let (column, direction) = sort;
    match view {
        AccessibilityView::Pages => {
            let mut findings = 0usize;
            let mut incomplete = 0usize;
            let mut matching = Vec::new();
            for (index, report) in &facts {
                if cancel.load(Ordering::Relaxed) {
                    return None;
                }
                let is_finding = report.is_finding();
                let is_incomplete = report.is_incomplete();
                findings += usize::from(is_finding);
                incomplete += usize::from(is_incomplete);
                let keep = match filter {
                    CheckFilter::All => true,
                    CheckFilter::Findings => is_finding,
                    CheckFilter::Incomplete => is_incomplete,
                };
                if !keep {
                    continue;
                }
                if !query.is_empty()
                    && !report.scan.requested_url.to_lowercase().contains(query)
                    && !report.scan.observed_url.to_lowercase().contains(query)
                    && !report.matches(query)
                {
                    continue;
                }
                matching.push(*index);
            }
            matching.sort_by(|left, right| {
                direction.apply(accessibility_page_order(
                    &facts[*left],
                    &facts[*right],
                    column,
                ))
            });
            Some(AccessibilityOutcome {
                view,
                generation,
                epoch,
                pages_len,
                pages_visible: matching,
                rule_rows: Vec::new(),
                rule_visible: Vec::new(),
                counts: ViewCounts {
                    total: facts.len(),
                    findings,
                    incomplete,
                },
                limited: None,
            })
        }
        AccessibilityView::Rules => {
            let mut groups: std::collections::BTreeMap<(String, u8), AccessibilityRuleRow> =
                std::collections::BTreeMap::new();
            let dropped_details = facts.iter().any(|(_, report)| {
                report.scan.coverage.budget_limited
                    && report.scan.rules.is_empty()
                    && report.scan.coverage.rules_reported.unwrap_or(0) > 0
            });
            let mut limited = dropped_details.then(|| {
                Arc::from(
                    "Rule detail was dropped at the run evidence cap; page-level outcome counts remain",
                )
            });
            'pages: for (page, report) in &facts {
                if cancel.load(Ordering::Relaxed) {
                    return None;
                }
                for (rule_index, rule) in report.scan.rules.iter().enumerate() {
                    let rank = match rule.kind {
                        accessibility::ResultKind::Violation => 0,
                        accessibility::ResultKind::NeedsReview => 1,
                    };
                    let key = (rule.rule_id.clone(), rank);
                    if !groups.contains_key(&key) && groups.len() >= MAX_ACCESSIBILITY_RULE_GROUPS {
                        limited = Some(Arc::from(format!(
                            "Rule grouping stopped at {MAX_ACCESSIBILITY_RULE_GROUPS} distinct rule/result groups"
                        )));
                        break 'pages;
                    }
                    let row = groups
                        .entry(key.clone())
                        .or_insert_with(|| AccessibilityRuleRow {
                            key: format!("{}|{}", rule.rule_id, rule.kind.label()),
                            rule_id: rule.rule_id.clone(),
                            kind: rule.kind,
                            title: rule.title.clone(),
                            description: rule.description.clone(),
                            impact: rule.impact,
                            tags: rule.tags.clone(),
                            help_url: rule.help_url.clone(),
                            nodes_reported: 0,
                            nodes_truncated: false,
                            fields_truncated: false,
                            tags_truncated: false,
                            affected: Vec::new(),
                            occurrences: Vec::new(),
                        });
                    row.nodes_reported = row.nodes_reported.saturating_add(rule.nodes_reported);
                    row.nodes_truncated |= rule.nodes_truncated;
                    row.fields_truncated |= rule.fields_truncated;
                    row.tags_truncated |= rule.tags_truncated;
                    let known_affected = !rule.nodes.is_empty()
                        || (report.scan.coverage.budget_limited && rule.nodes_reported > 0);
                    if known_affected && row.affected.last() != Some(page) {
                        row.affected.push(*page);
                    }
                    for node_index in 0..rule.nodes.len() {
                        row.occurrences.push((*page, rule_index, node_index));
                    }
                }
            }
            let groups_len = groups.len();
            let rows = groups.into_values().collect::<Vec<_>>();
            let mut findings = 0usize;
            let mut incomplete = 0usize;
            let mut visible = Vec::new();
            for (index, row) in rows.iter().enumerate() {
                let is_finding = row.kind == accessibility::ResultKind::Violation;
                let is_incomplete = row.kind == accessibility::ResultKind::NeedsReview;
                findings += usize::from(is_finding);
                incomplete += usize::from(is_incomplete);
                let keep = match filter {
                    CheckFilter::All => true,
                    CheckFilter::Findings => is_finding,
                    CheckFilter::Incomplete => is_incomplete,
                };
                if !keep {
                    continue;
                }
                if !query.is_empty() && !accessibility_rule_matches(row, &facts, query) {
                    continue;
                }
                visible.push(index);
            }
            visible.sort_by(|left, right| {
                direction.apply(accessibility_rule_order(
                    &rows[*left],
                    &rows[*right],
                    column,
                ))
            });
            Some(AccessibilityOutcome {
                view,
                generation,
                epoch,
                pages_len,
                pages_visible: Vec::new(),
                rule_rows: rows,
                rule_visible: visible,
                counts: ViewCounts {
                    total: groups_len,
                    findings,
                    incomplete,
                },
                limited,
            })
        }
    }
}
fn cancel_structured_refresh(state: &mut State) {
    state.structured_refresh_generation = state.structured_refresh_generation.wrapping_add(1);
    if let Some(job) = state.structured_refresh.take() {
        job.cancel.store(true, Ordering::Relaxed);
    }
}

/// Add pointer-only page facts in bounded batches. Returns true when the target is reached or
/// the aggregate ledger cannot retain another fact.
fn append_structured_facts(state: &mut State, until: usize) -> bool {
    if state.structured_facts_epoch != state.pages_epoch
        || state.structured_facts.len() > state.pages.len()
    {
        reset_structured_caches(state);
    }
    let target = until.min(state.pages.len());
    let end = state
        .structured_facts
        .len()
        .saturating_add(STRUCTURED_FACT_BATCH)
        .min(target);
    while state.structured_facts.len() < end {
        let index = state.structured_facts.len();
        let page = &state.pages[index];
        let url = Arc::<str>::from(page.url.as_str());
        let report = page.structured.clone();
        let cost = std::mem::size_of::<StructuredPageFact>()
            .saturating_add(url.len())
            .saturating_add(2 * std::mem::size_of::<usize>());
        if !state.structured_budget.try_reserve(cost) {
            state.structured_index_limited = Some(Arc::from(
                "The 128 MiB structured-data ledger could not retain more page index facts; affected rows are omitted",
            ));
            return true;
        }
        state.structured_facts_bytes = state.structured_facts_bytes.saturating_add(cost);
        state
            .structured_facts
            .push(StructuredPageFact { url, report });
    }
    state.structured_facts.len() >= target || state.structured_index_limited.is_some()
}

fn structured_page_facts_match(
    fact: &StructuredPageFact,
    filter: CheckFilter,
    needle: &str,
) -> bool {
    let is_finding = fact.report.has_confirmed_finding();
    let is_incomplete = fact.report.is_incomplete();
    let keep = match filter {
        CheckFilter::All => true,
        CheckFilter::Findings => is_finding,
        CheckFilter::Incomplete => is_incomplete,
    };
    keep && structured_page_matches(&fact.url, &fact.report, needle)
}

fn compare_page_facts(
    left: &StructuredPageFact,
    right: &StructuredPageFact,
    column: &str,
) -> std::cmp::Ordering {
    let order = match column {
        "blocks" => left
            .report
            .blocks_observed
            .cmp(&right.report.blocks_observed),
        "types" => left
            .report
            .literal_types_retained
            .cmp(&right.report.literal_types_retained),
        "syntax" => left
            .report
            .confirmed_findings()
            .cmp(&right.report.confirmed_findings()),
        "coverage" => left
            .report
            .inspection
            .label()
            .cmp(right.report.inspection.label()),
        "capture" => left
            .report
            .capture_label()
            .cmp(&right.report.capture_label()),
        _ => left.url.cmp(&right.url),
    };
    order.then_with(|| left.url.cmp(&right.url))
}

fn structured_refresh_cancelled(cancel: Option<&AtomicBool>) -> bool {
    cancel.is_some_and(|cancel| cancel.load(Ordering::Relaxed))
}

fn compute_structured_pages(
    facts: &[StructuredPageFact],
    needle: &str,
    filter: CheckFilter,
    sort: (&str, SortDir),
    budget: &Arc<structured_data::StructuredBudget>,
    cancel: Option<&AtomicBool>,
) -> StructuredRefreshOutcome {
    let mut findings = 0;
    let mut incomplete = 0;
    for fact in facts {
        findings += usize::from(fact.report.has_confirmed_finding());
        incomplete += usize::from(fact.report.is_incomplete());
    }
    let search_reserved = if needle.is_empty() {
        0
    } else if budget.try_reserve(MAX_STRUCTURED_SEARCH_BYTES) {
        MAX_STRUCTURED_SEARCH_BYTES
    } else {
        0
    };
    let search_available = needle.is_empty() || search_reserved > 0;
    let affordable = budget.remaining() / STRUCTURED_VISIBLE_SLOT;
    let mut cap = facts.len().min(affordable);
    let mut reserved = cap.saturating_mul(STRUCTURED_VISIBLE_SLOT);
    let mut limited = None;
    let mut visible = Vec::new();
    if cap > 0 && !budget.try_reserve(reserved) {
        cap = 0;
        reserved = 0;
        limited = Some(Arc::from(
            "The 128 MiB structured-data ledger could not retain the visible page index",
        ));
    } else if cap > 0 {
        visible.reserve_exact(cap);
    }
    {
        if !search_available {
            limited = Some(Arc::from(
                "The 128 MiB structured-data ledger could not reserve the transient search text",
            ));
        }
        for (index, fact) in facts.iter().enumerate() {
            if !search_available {
                break;
            }
            if index % 1024 == 0 && structured_refresh_cancelled(cancel) {
                limited = Some(Arc::from("Structured-data view refresh was cancelled"));
                break;
            }
            if !structured_page_facts_match(fact, filter, needle) {
                continue;
            }
            if visible.len() >= cap {
                limited = Some(Arc::from(
                    "The 128 MiB structured-data ledger reached its visible page index bound; later matches are omitted",
                ));
                break;
            }
            visible.push(index);
        }
        let (column, direction) = sort;
        visible.sort_by(|left, right| {
            direction.apply(compare_page_facts(&facts[*left], &facts[*right], column))
        });
    }
    let reserved = if limited.is_some() && visible.is_empty() {
        budget.release(reserved);
        0
    } else {
        reserved
    };
    budget.release(search_reserved);
    StructuredRefreshOutcome {
        view: StructuredView::Pages,
        generation: 0,
        epoch: 0,
        pages_len: facts.len(),
        visible,
        blocks: Vec::new(),
        keys: Vec::new(),
        counts: ViewCounts {
            total: facts.len(),
            findings,
            incomplete,
        },
        reserved,
        limited,
        block_table_limited: false,
        budget: if reserved > 0 {
            Some(budget.clone())
        } else {
            None
        },
    }
}

fn compare_block_facts(
    facts: &[StructuredPageFact],
    left: StructuredBlockRef,
    right: StructuredBlockRef,
    column: &str,
) -> std::cmp::Ordering {
    let (Some(left_page), Some(right_page)) = (facts.get(left.page), facts.get(right.page)) else {
        return std::cmp::Ordering::Equal;
    };
    let (Some(left_block), Some(right_block)) = (
        left_page.report.blocks.get(left.block),
        right_page.report.blocks.get(right.block),
    ) else {
        return std::cmp::Ordering::Equal;
    };
    let order = match column {
        "ordinal" => left_block.ordinal.cmp(&right_block.ordinal),
        "syntax" => left_block.syntax.label().cmp(right_block.syntax.label()),
        "root" => left_block.root.label().cmp(right_block.root.label()),
        "types" => left_block.types.len().cmp(&right_block.types.len()),
        "duplicates" => left_block.duplicate_count.cmp(&right_block.duplicate_count),
        "coverage" => left_page
            .report
            .inspection
            .label()
            .cmp(right_page.report.inspection.label()),
        _ => left_page.url.cmp(&right_page.url),
    };
    order
        .then_with(|| left_page.url.cmp(&right_page.url))
        .then_with(|| left_block.ordinal.cmp(&right_block.ordinal))
}

fn compute_structured_blocks(
    facts: &[StructuredPageFact],
    needle: &str,
    filter: CheckFilter,
    sort: (&str, SortDir),
    budget: &Arc<structured_data::StructuredBudget>,
    cancel: Option<&AtomicBool>,
) -> StructuredRefreshOutcome {
    let mut blocks = Vec::new();
    let mut keys = Vec::new();
    let mut reserved = 0_usize;
    let mut findings = 0;
    let mut incomplete = 0;
    let mut limited = None;
    let mut block_table_limited = false;
    'pages: for (page_index, fact) in facts.iter().enumerate() {
        if page_index % 256 == 0 && structured_refresh_cancelled(cancel) {
            limited = Some(Arc::from("Structured-data view refresh was cancelled"));
            break 'pages;
        }
        for (block_index, block) in fact.report.blocks.iter().enumerate() {
            if blocks.len() >= MAX_STRUCTURED_BLOCK_ROWS {
                block_table_limited = true;
                limited = Some(Arc::from(
                    "The Blocks view is limited to the first 100,000 retained rows",
                ));
                break 'pages;
            }
            let key = format!("{}#{}", fact.url, block.ordinal);
            let cost = STRUCTURED_BLOCK_SLOT
                .saturating_add(key.len())
                .saturating_add(STRUCTURED_KEY_OVERHEAD);
            if !budget.try_reserve(cost) {
                limited = Some(Arc::from(
                    "The 128 MiB structured-data ledger could not retain more block rows or keys; later blocks are omitted",
                ));
                break 'pages;
            }
            reserved = reserved.saturating_add(cost);
            findings += usize::from(structured_block_finding_fact(fact, block));
            incomplete += usize::from(structured_block_incomplete_fact(fact, block));
            blocks.push(StructuredBlockRef {
                page: page_index,
                block: block_index,
            });
            keys.push(key);
        }
    }
    let search_reserved = if needle.is_empty() {
        0
    } else if budget.try_reserve(MAX_STRUCTURED_SEARCH_BYTES) {
        MAX_STRUCTURED_SEARCH_BYTES
    } else {
        0
    };
    let search_available = needle.is_empty() || search_reserved > 0;
    if !search_available {
        limited = Some(Arc::from(
            "The 128 MiB structured-data ledger could not reserve the transient search text",
        ));
    }
    let mut visible = Vec::new();
    for (index, row) in blocks.iter().enumerate() {
        if !search_available {
            break;
        }
        let Some(fact) = facts.get(row.page) else {
            continue;
        };
        let Some(block) = fact.report.blocks.get(row.block) else {
            continue;
        };
        let keep = match filter {
            CheckFilter::All => true,
            CheckFilter::Findings => structured_block_finding_fact(fact, block),
            CheckFilter::Incomplete => structured_block_incomplete_fact(fact, block),
        } && structured_block_matches(&fact.url, block, needle);
        if !keep {
            continue;
        }
        if !budget.try_reserve(STRUCTURED_VISIBLE_SLOT) {
            limited = Some(Arc::from(
                "The 128 MiB structured-data ledger reached its visible block index bound; later matches are omitted",
            ));
            break;
        }
        reserved = reserved.saturating_add(STRUCTURED_VISIBLE_SLOT);
        visible.push(index);
    }
    let (column, direction) = sort;
    visible.sort_by(|left, right| {
        direction.apply(compare_block_facts(
            facts,
            blocks[*left],
            blocks[*right],
            column,
        ))
    });
    let total = blocks.len();
    budget.release(search_reserved);
    StructuredRefreshOutcome {
        view: StructuredView::Blocks,
        generation: 0,
        epoch: 0,
        pages_len: facts.len(),
        visible,
        blocks,
        keys,
        counts: ViewCounts {
            total,
            findings,
            incomplete,
        },
        reserved,
        limited,
        block_table_limited,
        budget: if reserved > 0 {
            Some(budget.clone())
        } else {
            None
        },
    }
}

fn structured_block_finding_fact(
    fact: &StructuredPageFact,
    block: &structured_data::Block,
) -> bool {
    fact.report.capture == structured_data::CaptureCompleteness::Complete
        && (block.is_parse_finding() || block.has_duplicate_finding())
}

fn structured_block_incomplete_fact(
    fact: &StructuredPageFact,
    block: &structured_data::Block,
) -> bool {
    fact.report.capture != structured_data::CaptureCompleteness::Complete
        || fact.report.inspection != structured_data::InspectionCoverage::Complete
        || matches!(
            block.syntax,
            structured_data::SyntaxOutcome::ParserLimit
                | structured_data::SyntaxOutcome::NotInspected
                | structured_data::SyntaxOutcome::Cancelled
        )
}

fn apply_structured_outcome(state: &mut State, mut outcome: StructuredRefreshOutcome) {
    // The view cache now owns this reservation; the outcome must not release it on drop.
    outcome.budget = None;
    state.view_counts = outcome.counts;
    let limited = outcome.limited.take();
    state.structured_index_limited =
        match (limited, state.structured_facts.len() < state.pages.len()) {
            (Some(reason), _) => Some(reason),
            // Facts could not all be retained; keep the earlier fact/index limitation instead of
            // letting a successful projection of the available prefix imply complete coverage.
            (None, true) => state.structured_index_limited.take(),
            (None, false) => None,
        };
    match outcome.view {
        StructuredView::Pages => {
            state
                .structured_budget
                .release(state.structured_pages_cache_bytes);
            state.structured_pages_cache_bytes = outcome.reserved;
            state.structured_pages_visible = std::mem::take(&mut outcome.visible);
            state.structured_pages_streamed = outcome.pages_len;
        }
        StructuredView::Blocks => {
            state
                .structured_budget
                .release(state.structured_blocks_cache_bytes);
            state.structured_blocks_cache_bytes = outcome.reserved;
            state.structured_blocks = std::mem::take(&mut outcome.blocks);
            state.structured_block_keys = std::mem::take(&mut outcome.keys);
            state.structured_block_visible = std::mem::take(&mut outcome.visible);
            state.structured_block_pages = outcome.pages_len;
            state.structured_blocks_limited = outcome.block_table_limited;
        }
    }
    sync_selection(state);
}

fn structured_sync_eligible(state: &State, view: StructuredView, needle: &str) -> bool {
    let blocks = || {
        state
            .pages
            .iter()
            .map(|page| page.structured.blocks.len())
            .sum::<usize>()
    };
    if !needle.is_empty() {
        // Field-by-field search scans every retained supported field. Keep even one dense page
        // out of the UI step unless it is genuinely tiny; everything else uses the worker.
        return match view {
            StructuredView::Pages => state.pages.len() <= 1 && blocks() <= 8,
            StructuredView::Blocks => state.pages.len() <= 1 && blocks() <= 8,
        };
    }
    match view {
        StructuredView::Pages => state.pages.len() <= STRUCTURED_SYNC_PAGES,
        StructuredView::Blocks => {
            state.pages.len() <= STRUCTURED_SYNC_PAGES && blocks() <= STRUCTURED_SYNC_BLOCKS
        }
    }
}

fn current_structured_request(
    state: &State,
    view: StructuredView,
) -> (String, CheckFilter, (String, SortDir)) {
    match view {
        StructuredView::Pages => (
            normalized_query(&state.structured_pages_view.query.text),
            state.structured_pages_view.filter,
            state.structured_pages_view.sort.clone(),
        ),
        StructuredView::Blocks => (
            normalized_query(&state.structured_blocks_view.query.text),
            state.structured_blocks_view.filter,
            state.structured_blocks_view.sort.clone(),
        ),
    }
}

fn start_structured_refresh(state: &mut State, view: StructuredView) {
    let (query, filter, sort) = current_structured_request(state, view);
    cancel_structured_refresh(state);
    let generation = state.structured_refresh_generation;
    state.structured_refresh = Some(StructuredRefreshJob {
        generation,
        epoch: state.pages_epoch,
        view,
        query,
        filter,
        sort,
        pages_len: state.pages.len(),
        cancel: Arc::new(AtomicBool::new(false)),
        pause: None,
        rx: None,
    });
}

fn structured_job_matches(
    state: &State,
    view: StructuredView,
    query: &str,
    filter: CheckFilter,
    sort: &(String, SortDir),
) -> bool {
    state.structured_refresh.as_ref().is_some_and(|job| {
        job.view == view
            && job.epoch == state.pages_epoch
            && job.query == query
            && job.filter == filter
            && &job.sort == sort
    })
}

fn refresh_structured_pages(state: &mut State, force: bool) {
    if state
        .structured_refresh
        .as_ref()
        .is_some_and(|job| job.view != StructuredView::Pages)
    {
        cancel_structured_refresh(state);
    }
    let (needle, filter, sort) = current_structured_request(state, StructuredView::Pages);
    if !force && state.phase.active() {
        if filter == CheckFilter::All
            && needle.is_empty()
            && !state
                .structured_refresh
                .as_ref()
                .is_some_and(|job| job.view == StructuredView::Pages)
        {
            let target = state.pages.len();
            append_structured_facts(state, target);
            let start = state.structured_pages_streamed;
            let end = state.structured_facts.len();
            for index in start..end {
                let fact = &state.structured_facts[index];
                state.view_counts.findings += usize::from(fact.report.has_confirmed_finding());
                state.view_counts.incomplete += usize::from(fact.report.is_incomplete());
                if !state.structured_budget.try_reserve(STRUCTURED_VISIBLE_SLOT) {
                    state.structured_index_limited = Some(Arc::from(
                        "The 128 MiB structured-data ledger reached its visible page index bound; later captured URLs are omitted",
                    ));
                    break;
                }
                state.structured_pages_cache_bytes += STRUCTURED_VISIBLE_SLOT;
                state.structured_pages_visible.push(index);
            }
            state.structured_pages_streamed = end;
            state.view_counts.total = state.structured_facts.len();
            sync_selection(state);
            return;
        }
        if state.structured_refresh.is_none() && state.structured_pages_streamed < state.pages.len()
        {
            start_structured_refresh(state, StructuredView::Pages);
        }
        return;
    }
    if structured_job_matches(state, StructuredView::Pages, &needle, filter, &sort) {
        return;
    }
    if structured_sync_eligible(state, StructuredView::Pages, &needle) {
        append_structured_facts(state, state.pages.len());
        let mut outcome = compute_structured_pages(
            &state.structured_facts,
            &needle,
            filter,
            (&sort.0, sort.1),
            &state.structured_budget,
            None,
        );
        outcome.epoch = state.pages_epoch;
        apply_structured_outcome(state, outcome);
        return;
    }
    start_structured_refresh(state, StructuredView::Pages);
}

fn append_structured_blocks(state: &mut State, from: usize, to: usize) {
    let target = to.min(state.structured_facts.len());
    let first_new = state.structured_blocks.len();
    let mut findings = 0_usize;
    let mut incomplete = 0_usize;
    'pages: for page_index in from..target {
        let fact = &state.structured_facts[page_index];
        for (block_index, block) in fact.report.blocks.iter().enumerate() {
            if state.structured_blocks.len() >= MAX_STRUCTURED_BLOCK_ROWS {
                state.structured_blocks_limited = true;
                state.structured_index_limited = Some(Arc::from(
                    "The Blocks view is limited to the first 100,000 retained rows",
                ));
                break 'pages;
            }
            let key = format!("{}#{}", fact.url, block.ordinal);
            let cost = STRUCTURED_BLOCK_SLOT
                .saturating_add(key.len())
                .saturating_add(STRUCTURED_KEY_OVERHEAD);
            if !state.structured_budget.try_reserve(cost) {
                state.structured_index_limited = Some(Arc::from(
                    "The 128 MiB structured-data ledger could not retain more block rows or keys; later blocks are omitted",
                ));
                break 'pages;
            }
            state.structured_blocks_cache_bytes += cost;
            findings += usize::from(structured_block_finding_fact(fact, block));
            incomplete += usize::from(structured_block_incomplete_fact(fact, block));
            state.structured_blocks.push(StructuredBlockRef {
                page: page_index,
                block: block_index,
            });
            state.structured_block_keys.push(key);
        }
    }
    if state.structured_blocks_view.filter == CheckFilter::All
        && state.structured_blocks_view.query.text.trim().is_empty()
    {
        for index in first_new..state.structured_blocks.len() {
            if !state.structured_budget.try_reserve(STRUCTURED_VISIBLE_SLOT) {
                state.structured_index_limited = Some(Arc::from(
                    "The 128 MiB structured-data ledger reached its visible block index bound; later matches are omitted",
                ));
                break;
            }
            state.structured_blocks_cache_bytes += STRUCTURED_VISIBLE_SLOT;
            state.structured_block_visible.push(index);
        }
    }
    state.view_counts.findings += findings;
    state.view_counts.incomplete += incomplete;
    state.structured_block_pages = target;
}

fn refresh_structured_blocks(state: &mut State, force: bool) {
    if state
        .structured_refresh
        .as_ref()
        .is_some_and(|job| job.view != StructuredView::Blocks)
    {
        cancel_structured_refresh(state);
    }
    let (needle, filter, sort) = current_structured_request(state, StructuredView::Blocks);
    if !force && state.phase.active() {
        if filter == CheckFilter::All
            && needle.is_empty()
            && !state
                .structured_refresh
                .as_ref()
                .is_some_and(|job| job.view == StructuredView::Blocks)
        {
            let target = state.pages.len();
            append_structured_facts(state, target);
            let from = state
                .structured_block_pages
                .min(state.structured_facts.len());
            append_structured_blocks(state, from, state.structured_facts.len());
            state.view_counts.total = state.structured_blocks.len();
            sync_selection(state);
            return;
        }
        if state.structured_refresh.is_none() && state.structured_block_pages < state.pages.len() {
            start_structured_refresh(state, StructuredView::Blocks);
        }
        return;
    }
    if structured_job_matches(state, StructuredView::Blocks, &needle, filter, &sort) {
        return;
    }
    if structured_sync_eligible(state, StructuredView::Blocks, &needle) {
        append_structured_facts(state, state.pages.len());
        let mut outcome = compute_structured_blocks(
            &state.structured_facts,
            &needle,
            filter,
            (&sort.0, sort.1),
            &state.structured_budget,
            None,
        );
        outcome.epoch = state.pages_epoch;
        apply_structured_outcome(state, outcome);
        return;
    }
    start_structured_refresh(state, StructuredView::Blocks);
}

fn refresh_structured_visible_inner(state: &mut State, force: bool) {
    match state.structured_subview {
        StructuredView::Pages => refresh_structured_pages(state, force),
        StructuredView::Blocks => refresh_structured_blocks(state, force),
    }
}

fn poll_structured_view(state: &mut State) -> bool {
    let Some(mut job) = state.structured_refresh.take() else {
        return false;
    };
    if job.epoch != state.pages_epoch || job.generation != state.structured_refresh_generation {
        return true;
    }
    let Some(rx) = job.rx.as_mut() else {
        // Facts are built in bounded poll steps so the UI never indexes a large corpus in one
        // frame. A failed reservation is a reported limitation, not an unbounded allocation.
        append_structured_facts(state, job.pages_len);
        let target = job.pages_len.min(state.structured_facts.len());
        let ready = state.structured_facts.len() >= job.pages_len
            || state.structured_index_limited.is_some();
        if !ready {
            state.structured_refresh = Some(job);
            return false;
        }
        let snapshot_bytes = target
            .saturating_mul(std::mem::size_of::<StructuredPageFact>())
            .saturating_add(64);
        let minimum = match job.view {
            StructuredView::Pages => 16 * 1024,
            StructuredView::Blocks => 64 * 1024,
        };
        if state.structured_budget.remaining() < snapshot_bytes.saturating_add(minimum)
            || !state.structured_budget.try_reserve(snapshot_bytes)
        {
            state.structured_index_limited = Some(Arc::from(
                "The 128 MiB structured-data ledger could not retain a background page snapshot; the view keeps its previous rows and reports limited coverage",
            ));
            return true;
        }
        // The reservation is now already held; only then clone the pointer snapshot. The lease
        // travels into the worker so cancellation cannot free bytes until the clone drops.
        let snapshot_lease = LedgerLease::new(state.structured_budget.clone(), snapshot_bytes);
        let snapshot = state.structured_facts[..target].to_vec();
        let (worker_tx, worker_rx) = mpsc::channel();
        let budget = state.structured_budget.clone();
        let waker = state.waker.clone();
        let cancel = job.cancel.clone();
        let view = job.view;
        let query = job.query.clone();
        let filter = job.filter;
        let sort = job.sort.clone();
        let generation = job.generation;
        let epoch = job.epoch;
        let pause = job.pause.clone();
        std::thread::spawn(move || {
            let _snapshot_lease = snapshot_lease;
            let facts = Arc::new(snapshot);
            if let Some(gate) = pause {
                gate.wait();
            }
            let mut outcome = match view {
                StructuredView::Pages => compute_structured_pages(
                    &facts,
                    &query,
                    filter,
                    (&sort.0, sort.1),
                    &budget,
                    Some(&cancel),
                ),
                StructuredView::Blocks => compute_structured_blocks(
                    &facts,
                    &query,
                    filter,
                    (&sort.0, sort.1),
                    &budget,
                    Some(&cancel),
                ),
            };
            outcome.generation = generation;
            outcome.epoch = epoch;
            outcome.pages_len = facts.len();
            if !cancel.load(Ordering::Relaxed) {
                let _ = worker_tx.send(outcome);
            }
            if let Some(wake) = &waker {
                wake();
            }
        });
        job.rx = Some(worker_rx);
        state.structured_refresh = Some(job);
        return false;
    };
    match rx.try_recv() {
        Ok(outcome) => {
            if outcome.generation == state.structured_refresh_generation
                && outcome.epoch == state.pages_epoch
                && structured_view_active(state)
                && outcome.view == state.structured_subview
            {
                apply_structured_outcome(state, outcome);
            }
            true
        }
        Err(mpsc::TryRecvError::Empty) => {
            state.structured_refresh = Some(job);
            false
        }
        Err(mpsc::TryRecvError::Disconnected) => {
            state.structured_index_limited = Some(Arc::from(
                "The structured-data view worker stopped without a result; showing the previous rows",
            ));
            true
        }
    }
}

fn set_structured_sort(state: &mut State, column: &str, direction: SortDir) {
    state.view_mut().sort = (column.to_string(), direction);
    state.table.set_sort(column, direction);
    refresh_visible_forced(state);
}

fn refresh_link_visible_inner(state: &mut State, force: bool) {
    let filter = state.view().filter;
    let needle = normalized_query(&state.view().query.text);
    let mut findings = 0;
    let mut incomplete = 0;
    let mut matching = Vec::new();
    for row in 0..state.link_rows.len() {
        let Some(occurrence) = link_occurrence_by_row(state, row) else {
            continue;
        };
        let is_finding = link_is_finding(state, occurrence);
        let is_incomplete = link_is_incomplete(state, occurrence);
        findings += usize::from(is_finding);
        incomplete += usize::from(is_incomplete);
        let keep = match filter {
            CheckFilter::All => true,
            CheckFilter::Findings => is_finding,
            CheckFilter::Incomplete => is_incomplete,
        };
        if !keep {
            continue;
        }
        if !needle.is_empty() {
            let check_text = state
                .link_check_search
                .get(&occurrence.key)
                .map(String::as_str)
                .unwrap_or("");
            if !state.link_search_index[row].contains(&needle) && !check_text.contains(&needle) {
                continue;
            }
        }
        matching.push(row);
    }
    state.view_counts = ViewCounts {
        total: state.link_rows.len(),
        findings,
        incomplete,
    };
    if !force && state.phase.active() {
        state.link_visible = merge_streaming_order(&state.link_visible, &matching);
    } else {
        state.link_visible = matching;
        sort_link_evidence(state);
    }
    sync_selection(state);
}

fn compare_link(state: &State, left: usize, right: usize, column: &str) -> std::cmp::Ordering {
    let (Some(left), Some(right)) = (
        link_occurrence_by_row(state, left),
        link_occurrence_by_row(state, right),
    ) else {
        return std::cmp::Ordering::Equal;
    };
    match column {
        "destination" => left.resolved.cmp(&right.resolved),
        "anchor" => left.anchor.cmp(&right.anchor),
        "state" => link_state_label(state, left).cmp(link_state_label(state, right)),
        "status" => link_status(state, left).cmp(&link_status(state, right)),
        _ => left
            .source
            .cmp(&right.source)
            .then_with(|| left.order.cmp(&right.order)),
    }
}

fn sort_link_evidence(state: &mut State) {
    if !state.phase.active() || state.view().sort.0 == "source" {
        let (column, dir) = state.view().sort.clone();
        let visible = std::mem::take(&mut state.link_visible);
        state.link_visible = {
            let mut visible = visible;
            visible.sort_by(|left, right| dir.apply(compare_link(state, *left, *right, &column)));
            visible
        };
    }
}

fn set_link_sort(state: &mut State, column: &str, dir: SortDir) {
    state.link_view.sort = (column.to_string(), dir);
    state.table.set_sort(column, dir);
    refresh_visible_forced(state);
}

fn merge_streaming_order(previous: &[usize], matching: &[usize]) -> Vec<usize> {
    let matching_set: std::collections::HashSet<usize> = matching.iter().copied().collect();
    let mut seen: std::collections::HashSet<usize> = std::collections::HashSet::new();
    let mut ordered = Vec::with_capacity(matching.len());
    for index in previous {
        if matching_set.contains(index) && seen.insert(*index) {
            ordered.push(*index);
        }
    }
    for index in matching {
        if seen.insert(*index) {
            ordered.push(*index);
        }
    }
    ordered
}

fn refresh_sitemap_visible(state: &mut State) {
    refresh_sitemap_visible_inner(state, false);
}

fn refresh_sitemap_visible_inner(state: &mut State, force: bool) {
    let view = state.sitemap_view;
    let filter = state.view().filter;
    let needle = normalized_query(&state.view().query.text);
    let (mut findings, mut incomplete) = (0, 0);
    match view {
        SitemapView::Urls => {
            let mut visible = Vec::new();
            for (index, entry) in state.sitemap.urls.iter().enumerate() {
                let is_incomplete = sitemap_url_incomplete(entry);
                let is_finding = sitemap_url_has_finding(entry);
                incomplete += usize::from(is_incomplete);
                findings += usize::from(is_finding);
                let keep = match filter {
                    CheckFilter::All => true,
                    CheckFilter::Findings => is_finding,
                    CheckFilter::Incomplete => is_incomplete,
                };
                if !keep {
                    continue;
                }
                if !needle.is_empty() {
                    let mut text = format!(
                        "{} {} {} {}",
                        entry.url,
                        entry.state.label(),
                        entry.issue,
                        entry.sources.join(" ")
                    );
                    if entry.state == UrlState::Checked {
                        text.push(' ');
                        text.push_str(entry.assessment.reason_text().as_str());
                    }
                    if !text.to_lowercase().contains(&needle) {
                        continue;
                    }
                }
                visible.push(index);
            }
            if state.tab == Tab::Sitemaps {
                state.view_counts = ViewCounts {
                    total: state.sitemap.urls.len(),
                    findings,
                    incomplete,
                };
            }
            if !force && state.phase.active() {
                state.sitemap_visible = merge_streaming_order(&state.sitemap_visible, &visible);
            } else {
                state.sitemap_visible = visible.clone();
            }
        }
        SitemapView::Files => {
            let mut visible = Vec::new();
            for (index, file) in state.sitemap.files.iter().enumerate() {
                let is_incomplete = sitemap_file_incomplete(file);
                let is_finding = sitemap_file_has_finding(file);
                incomplete += usize::from(is_incomplete);
                findings += usize::from(is_finding);
                let keep = match filter {
                    CheckFilter::All => true,
                    CheckFilter::Findings => is_finding,
                    CheckFilter::Incomplete => is_incomplete,
                };
                if !keep {
                    continue;
                }
                if !needle.is_empty() {
                    let text = format!(
                        "{} {} {} {} {}",
                        file.url,
                        file.state.label(),
                        file.origin.label(),
                        file.issue,
                        sitemap_kind_label(file.kind)
                    )
                    .to_lowercase();
                    if !text.contains(&needle) {
                        continue;
                    }
                }
                visible.push(index);
            }
            if state.tab == Tab::Sitemaps {
                state.view_counts = ViewCounts {
                    total: state.sitemap.files.len(),
                    findings,
                    incomplete,
                };
            }
            if !force && state.phase.active() {
                state.sitemap_file_visible =
                    merge_streaming_order(&state.sitemap_file_visible, &visible);
            } else {
                state.sitemap_file_visible = visible.clone();
            }
        }
    }
    apply_sitemap_sort(state, force);
    sync_selection(state);
}

fn apply_sitemap_sort(state: &mut State, force: bool) {
    if !force && state.phase.active() {
        return;
    }
    let (column, dir) = state.view().sort.clone();
    match state.sitemap_view {
        SitemapView::Urls => {
            let State {
                sitemap,
                sitemap_visible,
                ..
            } = state;
            sitemap_visible.sort_by(|left, right| {
                dir.apply(compare_sitemap_url(
                    &sitemap.urls[*left],
                    &sitemap.urls[*right],
                    &column,
                ))
            });
        }
        SitemapView::Files => {
            let State {
                sitemap,
                sitemap_file_visible,
                ..
            } = state;
            sitemap_file_visible.sort_by(|left, right| {
                dir.apply(compare_sitemap_file(
                    &sitemap.files[*left],
                    &sitemap.files[*right],
                    &column,
                ))
            });
        }
    }
}

fn sort_sitemap(state: &mut State) {
    refresh_sitemap_visible_inner(state, true);
}

fn compare_sitemap_url(a: &SitemapUrl, b: &SitemapUrl, column: &str) -> std::cmp::Ordering {
    match column {
        "state" => a.state.label().cmp(b.state.label()),
        "status" => a.status.cmp(&b.status),
        "issue" => b
            .needs_attention()
            .cmp(&a.needs_attention())
            .then_with(|| a.issue.cmp(&b.issue))
            .then_with(|| a.url.cmp(&b.url)),
        "source" => a.sources.first().cmp(&b.sources.first()),
        _ => a.url.cmp(&b.url),
    }
}

fn compare_sitemap_file(a: &SitemapFile, b: &SitemapFile, column: &str) -> std::cmp::Ordering {
    match column {
        "state" => a.state.label().cmp(b.state.label()),
        "status" => a.status.cmp(&b.status),
        "urls" => a.urls.cmp(&b.urls),
        "issue" => b
            .needs_attention()
            .cmp(&a.needs_attention())
            .then_with(|| a.issue.cmp(&b.issue))
            .then_with(|| a.url.cmp(&b.url)),
        _ => a.url.cmp(&b.url),
    }
}

fn refresh_counts(state: &mut State, force: bool) -> bool {
    if !state.counts_dirty {
        return false;
    }
    if !force
        && state.phase.active()
        && state
            .counts_at
            .is_some_and(|at| at.elapsed() < Duration::from_millis(100))
    {
        state.counts_deferred = true;
        return false;
    }
    // The default and HTML/off paths must not walk every page's accessibility report just to
    // discover that the feature was not requested. The run context is the authoritative fact.
    let accessibility_enabled = state.run.as_ref().is_some_and(|run| run.accessibility);
    let (counts, overview, model) = overview::build(state, accessibility_enabled);
    state.counts = counts;
    state.overview = overview;
    state.overview_model = model;
    state.counts_at = Some(Instant::now());
    state.counts_dirty = false;
    state.counts_deferred = false;
    true
}

fn deferred_counts_wait(state: &State) -> Option<Duration> {
    if !state.counts_deferred {
        return None;
    }
    let elapsed = state.counts_at.map(|at| at.elapsed()).unwrap_or_default();
    Some(
        Duration::from_millis(100)
            .saturating_sub(elapsed)
            .max(Duration::from_millis(1)),
    )
}

fn set_pages(state: &mut State, pages: Vec<Page>, message: String) {
    cancel_content_analysis(state, false);
    if let Some(job) = state.content_export_job.take() {
        job.cancel.store(true, Ordering::Relaxed);
    }
    state.content_analysis = None;
    state.content_phase = ContentPhase::Idle;
    state.content_rows.clear();
    state.content_row_keys.clear();
    state.content_visible.clear();
    state.content_search.clear();
    if let Some(job) = state.structured_export_job.take() {
        job.cancel.store(true, Ordering::Relaxed);
    }
    if let Some(job) = state.accessibility_export_job.take() {
        job.cancel.store(true, Ordering::Relaxed);
    }
    state.overview.content_same_urls = 0;
    state.overview.content_similar_urls = 0;
    state.pages_epoch = state.pages_epoch.wrapping_add(1);
    reset_structured_view_cache(state);
    reset_accessibility_view_cache(state);
    state.structured_budget = Arc::new(structured_data::StructuredBudget::default());
    state.accessibility_budget = Arc::new(accessibility::Budget::default());
    let seed = pages
        .first()
        .map(|page| page.url.clone())
        .unwrap_or_else(|| state.url.text.clone());
    let host = url::Url::parse(&seed)
        .ok()
        .and_then(|url| url.host_str().map(str::to_string))
        .unwrap_or_else(|| seed.clone());
    state.run = Some(RunContext {
        seed,
        host,
        limits: Limits {
            max_pages: pages.len().max(1),
            max_depth: state.depth_limit.text.trim().parse().unwrap_or(MAX_DEPTH),
        },
        rendering: state.rendering,
        sitemaps: state.use_sitemaps,
        check_links: state.check_links,
        accessibility: state.accessibility_checked,
        started_utc: inventory::utc_now(),
        extraction_rules: state.extraction_rules.clone(),
        list_total: 0,
    });
    state.run_outcome = Some(message.clone());
    state.pages = pages;
    reset_inspector_dataset(state);
    state.search_index = state.pages.iter().map(page_search_text).collect();
    state.audit = Arc::new(Audit::from_pages(&state.pages));
    let page_checks = state
        .pages
        .iter()
        .map(|page| (page.url.clone(), page_link_result(page)))
        .collect::<Vec<_>>();
    for (key, result) in page_checks {
        record_link_check(state, key, result);
    }
    rebuild_link_rows(state);
    state.message = message;
    // Build the Overview model with the terminal phase it will render under; coverage and the
    // all-clear state read the phase, so refreshing before this assignment leaves stale copy.
    state.phase = RunPhase::Completed;
    state.counts_dirty = true;
    let _ = refresh_counts(state, true);
    for tab in [
        Tab::Internal,
        Tab::Titles,
        Tab::Meta,
        Tab::H1,
        Tab::Response,
        Tab::Canonical,
        Tab::Images,
        Tab::Links,
    ] {
        let slot = view_slot(tab, state.sitemap_view);
        state.views[slot].selected = None;
    }
    sort_pages(state);
}

fn sample_content(text: &str) -> Arc<ContentEvidence> {
    Arc::new(content::extract(
        &Html::parse_document(text),
        EvidenceStage::Document,
        true,
        &content::ContentBudget::default(),
    ))
}

fn install_sample_content(pages: &mut [Page]) {
    for page in pages {
        if page.status == 200 && page.content_type.contains("html") {
            let text = format!(
                "<main><h1>{}</h1><p>{}</p><p>{}</p></main>",
                page.h1s.join(" "),
                page.meta_description,
                page.title
            );
            page.content = sample_content(&text);
        }
    }
}

fn load_sample(state: &mut State) {
    state.url.replace_text("https://example.com/");
    state.phase = RunPhase::Completed;
    state.view_mut().filter = CheckFilter::All;
    state.tab = Tab::Internal;
    state.sitemap_view = SitemapView::Urls;
    state.sitemap_discovering = false;
    state.sitemap = calmtoad::sitemap::sample_report();
    let mut pages = crawl::sample_pages();
    install_sample_content(&mut pages);
    set_pages(state, pages, "9 pages on example.com".into());
    analyze_content_now(state);
    refresh_sitemap_visible(state);
}

fn load_indexability_sample(state: &mut State) {
    state.url.replace_text("https://example.com/");
    state.phase = RunPhase::Completed;
    state.view_mut().filter = CheckFilter::All;
    state.tab = Tab::Internal;
    state.sitemap_view = SitemapView::Urls;
    state.sitemap_discovering = false;
    state.sitemap = calmtoad::sitemap::sample_report();
    let mut pages = crawl::indexability_sample_pages();
    install_sample_content(&mut pages);
    let message = format!("{} pages on example.com", pages.len());
    set_pages(state, pages, message);
    analyze_content_now(state);
    state.table.set_sort("indexability", SortDir::Ascending);
    sort_pages(state);
    refresh_sitemap_visible(state);
}

/// One seam for a header sort: the table indicator and the effective view order always move
/// together, whichever widget requested the change.
fn set_page_sort(state: &mut State, column: &str, dir: SortDir) {
    state.view_mut().sort = (column.to_string(), dir);
    state.table.set_sort(column, dir);
    refresh_visible_forced(state);
}

fn set_sitemap_sort(state: &mut State, column: &str, dir: SortDir) {
    state.view_mut().sort = (column.to_string(), dir);
    state.table.set_sort(column, dir);
    sort_sitemap(state);
}

fn set_list_sort(state: &mut State, column: &str, dir: SortDir) {
    state.list_view.sort = (column.to_string(), dir);
    state.table.set_sort(column, dir);
    refresh_list_visible_forced(state);
}

fn sort_pages(state: &mut State) {
    if state.tab == Tab::Coverage {
        refresh_list_visible_forced(state);
        return;
    }
    if matches!(state.tab, Tab::Overview | Tab::Issues | Tab::Sitemaps)
        || (state.tab == Tab::Links && state.links_view == LinksView::Evidence)
    {
        sort_sitemap(state);
        return;
    }
    refresh_visible_forced(state);
}

/// Hard blockers first, then advisories, then unknowns, then clean pages.
fn label_rank(label: Label) -> u8 {
    match label {
        Label::FetchFailed => 0,
        Label::HttpError => 1,
        Label::Noindex => 2,
        Label::Redirect => 3,
        Label::ReviewCanonical => 4,
        Label::CanonicalElsewhere => 5,
        Label::NotAssessed => 6,
        Label::NoBlockFound => 7,
    }
}

fn compare(a: &Page, b: &Page, tab: Tab, column: &str, audit: &Audit) -> std::cmp::Ordering {
    match (tab, column) {
        (_, "url") => a.url.cmp(&b.url),
        (Tab::Internal | Tab::Response, "status") => a.status.cmp(&b.status),
        (Tab::Internal, "indexability") => label_rank(a.indexability.label)
            .cmp(&label_rank(b.indexability.label))
            .then_with(|| a.indexability.label.text().cmp(b.indexability.label.text())),
        (Tab::Internal, "words") => a.words.cmp(&b.words),
        (Tab::Titles, "title") => a.title.cmp(&b.title),
        (Tab::Titles, "len") => a.title.chars().count().cmp(&b.title.chars().count()),
        (Tab::Titles, "issue") => compare_issue_rows(a, b, tab, audit),
        (Tab::Meta, "meta") => a.meta_description.cmp(&b.meta_description),
        (Tab::Meta, "len") => a
            .meta_description
            .chars()
            .count()
            .cmp(&b.meta_description.chars().count()),
        (Tab::Meta, "issue") => compare_issue_rows(a, b, tab, audit),
        (Tab::H1, "h1") => a.h1().cmp(&b.h1()),
        (Tab::H1, "count") => a.h1s.len().cmp(&b.h1s.len()),
        (Tab::H1, "issue") => compare_issue_rows(a, b, tab, audit),
        (Tab::Response, "type") => a.content_type.cmp(&b.content_type),
        (Tab::Response, "issue") => compare_issue_rows(a, b, tab, audit),
        (Tab::Canonical, "canonical") => a.canonical.cmp(&b.canonical),
        (Tab::Canonical, "issue") => compare_issue_rows(a, b, tab, audit),
        (Tab::Images, "images") => a.images.cmp(&b.images),
        (Tab::Images, "missing_alt") => a.images_missing_alt.cmp(&b.images_missing_alt),
        (Tab::Images, "issue") => compare_issue_rows(a, b, tab, audit),
        (Tab::Links, "inbound") => audit.inbound(a).cmp(&audit.inbound(b)),
        (Tab::Links, "outbound") => a.links.len().cmp(&b.links.len()),
        (Tab::Links, "issue") => compare_issue_rows(a, b, tab, audit),
        _ => a.url.cmp(&b.url),
    }
}

/// Put rows with findings first, incomplete checks after them, and clean rows last.
fn compare_issue_rows(a: &Page, b: &Page, tab: Tab, audit: &Audit) -> std::cmp::Ordering {
    let (a_issue, b_issue) = (issue_for(tab, a, audit), issue_for(tab, b, audit));
    let row_rank = |page: &Page, issue: &str| {
        if !issue.is_empty() {
            0
        } else if matches!(
            tab,
            Tab::Titles | Tab::Meta | Tab::H1 | Tab::Canonical | Tab::Images
        ) && !auditable(page)
        {
            1
        } else {
            2
        }
    };
    row_rank(a, &a_issue)
        .cmp(&row_rank(b, &b_issue))
        .then_with(|| a_issue.cmp(&b_issue))
        .then_with(|| a.url.cmp(&b.url))
}

fn visible_index(state: &State, row: usize) -> usize {
    state.visible.get(row).copied().unwrap_or(0)
}

fn link_row_index(state: &State, row: usize) -> Option<usize> {
    state.link_visible.get(row).copied()
}

fn link_occurrence_by_row(state: &State, row: usize) -> Option<&LinkOccurrence> {
    let (page_index, occurrence_index) = *state.link_rows.get(row)?;
    state
        .pages
        .get(page_index)?
        .link_evidence
        .get(occurrence_index)
}

fn link_occurrence_at(state: &State, row: usize) -> Option<&LinkOccurrence> {
    link_occurrence_by_row(state, link_row_index(state, row)?)
}

fn visible_len(state: &State) -> usize {
    if state.tab == Tab::Coverage {
        return state.list_visible.len();
    }
    if state.tab == Tab::Internal && state.internal_view == InternalView::DuplicateContent {
        return state.content_visible.len();
    }
    if structured_pages_active(state) {
        return state.structured_pages_visible.len();
    }
    if structured_blocks_active(state) {
        return state.structured_block_visible.len();
    }
    if accessibility_pages_active(state) {
        return state.accessibility_pages_visible.len();
    }
    if accessibility_rules_active(state) {
        return state.accessibility_rule_visible.len();
    }
    if state.tab == Tab::Links && state.links_view == LinksView::Evidence {
        return state.link_visible.len();
    }
    if state.tab == Tab::Sitemaps {
        return match state.sitemap_view {
            SitemapView::Urls => state.sitemap_visible.len(),
            SitemapView::Files => state.sitemap_file_visible.len(),
        };
    }
    state.visible.len()
}

fn effective_link_check<'a>(
    state: &'a State,
    occurrence: &'a LinkOccurrence,
) -> Option<&'a LinkCheckResult> {
    state
        .link_checks
        .get(&occurrence.key)
        .or(occurrence.check.as_deref())
}

fn link_is_finding(state: &State, occurrence: &LinkOccurrence) -> bool {
    effective_link_check(state, occurrence).is_some_and(LinkCheckResult::is_finding)
}

fn link_is_incomplete(state: &State, occurrence: &LinkOccurrence) -> bool {
    effective_link_check(state, occurrence).is_none_or(|check| check.state.is_incomplete())
}

fn link_state_label<'a>(state: &'a State, occurrence: &'a LinkOccurrence) -> &'a str {
    effective_link_check(state, occurrence)
        .map(|check| check.state.label())
        .unwrap_or("Not checked")
}

fn link_state_reason<'a>(state: &'a State, occurrence: &'a LinkOccurrence) -> &'a str {
    effective_link_check(state, occurrence)
        .map(|check| check.reason.as_str())
        .filter(|reason| !reason.is_empty())
        .unwrap_or(occurrence.skip_reason.as_str())
}

fn link_status(state: &State, occurrence: &LinkOccurrence) -> Option<u16> {
    effective_link_check(state, occurrence)
        .and_then(|check| (check.status != 0).then_some(check.status))
}

fn link_final_url<'a>(state: &'a State, occurrence: &'a LinkOccurrence) -> &'a str {
    effective_link_check(state, occurrence)
        .map(|check| check.final_url.as_str())
        .filter(|url| !url.is_empty())
        .unwrap_or(occurrence.resolved.as_str())
}

fn link_chain<'a>(state: &'a State, occurrence: &'a LinkOccurrence) -> &'a [String] {
    effective_link_check(state, occurrence)
        .map(|check| check.redirect_chain.as_slice())
        .unwrap_or(&[])
}

fn link_search_text(occurrence: &LinkOccurrence) -> String {
    format!(
        "{} {} {} {} {} {} {}",
        occurrence.source,
        occurrence.raw_href,
        occurrence.resolved,
        occurrence.anchor,
        occurrence.fragment,
        occurrence.stage.label(),
        occurrence.skip_reason
    )
    .to_lowercase()
}

fn page_link_result(page: &Page) -> LinkCheckResult {
    if page.status == 0 {
        LinkCheckResult::unavailable(if page.error.is_empty() {
            "Page crawl could not fetch this URL".to_string()
        } else {
            page.error.clone()
        })
    } else {
        LinkCheckResult::checked(page.status, page.url.clone(), Vec::new())
    }
}

fn record_link_check(state: &mut State, key: String, result: LinkCheckResult) {
    state.link_check_search.insert(
        key.clone(),
        format!(
            "{} {} {}",
            result.state.label(),
            result.reason,
            result.status
        )
        .to_lowercase(),
    );
    Arc::make_mut(&mut state.link_checks).insert(key, result);
}

fn rebuild_link_rows(state: &mut State) {
    state.link_rows.clear();
    state.link_row_keys.clear();
    state.link_search_index.clear();
    for (page_index, page) in state.pages.iter().enumerate() {
        for occurrence_index in 0..page.link_evidence.len() {
            let occurrence = &page.link_evidence[occurrence_index];
            state.link_rows.push((page_index, occurrence_index));
            state.link_row_keys.push(occurrence.row_key());
            state.link_search_index.push(link_search_text(occurrence));
        }
    }
    state.link_visible.clear();
}

fn append_link_rows(state: &mut State, page_index: usize) {
    let Some(page) = state.pages.get(page_index) else {
        return;
    };
    for occurrence_index in 0..page.link_evidence.len() {
        let occurrence = &page.link_evidence[occurrence_index];
        state.link_rows.push((page_index, occurrence_index));
        state.link_row_keys.push(occurrence.row_key());
        state.link_search_index.push(link_search_text(occurrence));
    }
}

fn selected_link(state: &State) -> Option<&LinkOccurrence> {
    let id = state.link_view.selected.as_deref()?;
    state.link_rows.iter().find_map(|(page, occurrence)| {
        let found = state.pages.get(*page)?.link_evidence.get(*occurrence)?;
        (found.row_key() == id).then_some(found)
    })
}

fn issue_for(tab: Tab, page: &Page, audit: &Audit) -> String {
    match tab {
        Tab::Overview | Tab::Issues => String::new(),
        Tab::Internal => page.indexability.reason_text(),
        Tab::Titles => title_issue(page, audit),
        Tab::Meta => meta_issue(page, audit),
        Tab::H1 => h1_issue(page, audit),
        Tab::Response => {
            let mut issue = response_issue(page);
            let chain = redirect_issue(page, audit);
            if !chain.is_empty() {
                if !issue.is_empty() {
                    issue.push_str(" · ");
                }
                issue.push_str(&chain);
            }
            issue
        }
        Tab::Canonical => canonical_issue(page),
        Tab::Images => image_issue(page),
        Tab::Links => links_issue(page, audit),
        Tab::Sitemaps | Tab::Coverage => String::new(),
    }
}

fn tab_key(tab: Tab) -> &'static str {
    match tab {
        Tab::Overview => "tab-overview",
        Tab::Issues => "tab-issues",
        Tab::Internal => "tab-internal",
        Tab::Titles => "tab-titles",
        Tab::Meta => "tab-meta",
        Tab::H1 => "tab-h1",
        Tab::Response => "tab-response",
        Tab::Canonical => "tab-canonical",
        Tab::Images => "tab-images",
        Tab::Links => "tab-links",
        Tab::Sitemaps => "tab-sitemaps",
        Tab::Coverage => "tab-coverage",
    }
}

fn tab_help(tab: Tab, counts: &Counts, sitemap: &SitemapReport) -> String {
    match tab {
        Tab::Overview => "Ranked findings and coverage for this crawl".into(),
        Tab::Issues => "Every finding, with why it matters and how to fix it".into(),
        Tab::Internal => format!("{} crawled URLs", counts.pages),
        Tab::Titles => format!(
            "{} URLs with a title finding · {} crawled URLs",
            counts.title, counts.pages
        ),
        Tab::Meta => format!(
            "{} URLs with a meta description finding · {} crawled URLs",
            counts.meta, counts.pages
        ),
        Tab::H1 => format!(
            "{} URLs with an H1 finding · {} crawled URLs",
            counts.h1, counts.pages
        ),
        Tab::Response => format!(
            "{} URLs with a response finding · {} crawled URLs",
            counts.response, counts.pages
        ),
        Tab::Canonical => format!(
            "{} URLs with a canonical finding · {} crawled URLs",
            counts.canonical, counts.pages
        ),
        Tab::Images => format!(
            "{} URLs with an image-alt finding · {} crawled URLs",
            counts.images, counts.pages
        ),
        Tab::Links => format!(
            "{} URLs with a broken-link finding · {} crawled URLs",
            counts.links, counts.pages
        ),
        Tab::Sitemaps => format!(
            "{} URLs listed by sitemaps · {} sitemap files",
            sitemap.urls.len(),
            sitemap.files.len()
        ),
        Tab::Coverage => "Source-row outcomes for the submitted URL list".into(),
    }
}

fn tab_short(tab: Tab) -> &'static str {
    match tab {
        Tab::Overview => "Overview",
        Tab::Issues => "Issues",
        Tab::Internal => "Internal",
        Tab::Titles => "Titles",
        Tab::Meta => "Meta",
        Tab::H1 => "H1",
        Tab::Response => "Response",
        Tab::Canonical => "Canonical",
        Tab::Images => "Images",
        Tab::Links => "Links",
        Tab::Sitemaps => "Sitemaps",
        Tab::Coverage => "Coverage",
    }
}

fn tab_title(tab: Tab) -> &'static str {
    match tab {
        Tab::Overview => "Overview",
        Tab::Issues => "Issues",
        Tab::Internal => "Internal URLs",
        Tab::Titles => "Page titles",
        Tab::Meta => "Meta descriptions",
        Tab::H1 => "H1",
        Tab::Response => "Response codes",
        Tab::Canonical => "Canonicals",
        Tab::Images => "Image alt text",
        Tab::Links => "Internal links",
        Tab::Sitemaps => "Sitemaps",
        Tab::Coverage => "URL list coverage",
    }
}

fn active_title(state: &State) -> &'static str {
    if state.tab == Tab::Internal && state.internal_view == InternalView::DuplicateContent {
        return match state.duplicate_subview {
            DuplicateSubview::SameText => "Duplicate content · same text",
            DuplicateSubview::Similar => "Duplicate content · similar",
            DuplicateSubview::NotCompared => "Duplicate content · not compared",
        };
    }
    if structured_view_active(state) {
        return match state.structured_subview {
            StructuredView::Pages => "Structured data · pages",
            StructuredView::Blocks => "Structured data · blocks",
        };
    }
    if accessibility_view_active(state) {
        return match state.accessibility_view {
            AccessibilityView::Pages => "Accessibility · pages",
            AccessibilityView::Rules => "Accessibility · rules",
        };
    }
    match (state.tab, state.sitemap_view) {
        (Tab::Links, _) if state.links_view == LinksView::Evidence => "Link evidence",
        (Tab::Sitemaps, SitemapView::Urls) => "Sitemap URLs",
        (Tab::Sitemaps, SitemapView::Files) => "Sitemap files",
        _ => tab_title(state.tab),
    }
}

fn search_scope_label(state: &State) -> &'static str {
    if state.tab == Tab::Coverage {
        return "source row, original value, normalized URL, outcome, reason, HTTP status, final URL and duplicate row";
    }
    if structured_view_active(state) {
        return "URL, literal type or @id, JSON Pointer path, diagnostic text, script ID and declared type";
    }
    if accessibility_view_active(state) {
        return "URL, state, rule, kind, impact, selector, HTML, failure summary and coverage text";
    }
    "URL, title, meta description, H1, canonical, content type and finding text"
}

const GUTTER: f32 = 20.0;

fn view(state: &State, cx: &mut Cx<State>) -> El {
    let k = theme::app(cx.system_dark());
    let inset = cx.titlebar_inset();
    let counts = &state.counts;
    let mut app = col()
        .key("app")
        .w_full()
        .h_full()
        .fill(k.c.page)
        .child(topbar(&k, state, counts, inset));
    if state.phase.active() {
        app = app.child(progress_line(&k, state));
    }
    app = app.child(command_bar(&k, state));
    if state.crawl_options_open && !state.list_mode {
        app = app.child(crawl_options_note(&k, state));
    }
    if state.extraction_editor_open {
        app = app.child(extraction_editor_panel(&k, state));
    }
    if state.rendering == RenderMode::Browser {
        app = app.child(browser_strip(&k, state));
    }
    if let Some(banner) = update_banner(&k, state) {
        app = app.child(banner);
    }
    let mut layer = Vec::new();
    if state.tab == Tab::Issues {
        app = app.child(issues::issues_view(&k, state));
    } else if state.tab == Tab::Overview {
        app = app.child(overview_view(&k, state, &mut layer));
        if state.inventory_scope_open {
            app = app.child(inventory_scope_bar(&k, state));
        }
    } else {
        if check_table_tab(state.tab) {
            app = app.child(check_table_breadcrumb(&k, state));
        }
        if state.tab == Tab::Coverage {
            app = app.child(coverage_summary(&k, state));
        }
        if !state.pages.is_empty() || state.tab == Tab::Sitemaps || state.tab == Tab::Coverage {
            app = app.child(section_header(&k, state));
        }
        if state.inventory_scope_open {
            app = app.child(inventory_scope_bar(&k, state));
        }
        if state.run_details_open {
            app = app.child(run_details_panel(&k, state));
        }
        app = app.child(results(&k, state));
    }
    root(
        app.child(status_line(&k, state)).on_key(handle_app_key),
        layer,
    )
}

fn handle_app_key(state: &mut State, event: &KeyEvent, _tx: &mut Tx) -> bool {
    matches!(event.key, Key::Escape) && close_context_state(state)
}

fn close_context(state: &mut State, _tx: &mut Tx) {
    close_context_state(state);
}

fn close_context_state(state: &mut State) -> bool {
    if state.details_open {
        state.details_open = false;
        return true;
    }
    if state.run_details_open {
        state.run_details_open = false;
        return true;
    }
    if state.evidence_open {
        state.evidence_open = false;
        return true;
    }
    if state.capture_open {
        state.capture_open = false;
        return true;
    }
    false
}

fn focus_search_results(state: &mut State, tx: &mut Tx) {
    // Drop the current field first; a model-only focus change would otherwise stay with the
    // previously focused field for a frame.
    tx.blur();
    focus_search_state(state);
}

fn focus_site_url(state: &mut State, tx: &mut Tx) {
    tx.blur();
    focus_url_state(state);
}

fn focus_search_state(state: &mut State) -> bool {
    if summary_tab(state.tab) {
        if state.pages.is_empty() {
            return false;
        }
        // Overview has no search field of its own. Find in Results goes to the Internal URL
        // table, whose search covers the same crawled pages.
        state.tab = Tab::Internal;
        state.relation_pages = RelationPages::default();
        state.selection_epoch = state.selection_epoch.wrapping_add(1);
        let (column, dir) = state.view().sort.clone();
        state.table.set_sort(column, dir);
        refresh_visible_forced(state);
    }
    let has_data =
        if state.tab == Tab::Internal && state.internal_view == InternalView::DuplicateContent {
            !state.content_rows.is_empty()
        } else if structured_pages_active(state) {
            !state.pages.is_empty()
        } else if structured_blocks_active(state) {
            !state.structured_blocks.is_empty()
        } else if accessibility_pages_active(state) {
            !state.pages.is_empty()
        } else if accessibility_rules_active(state) {
            !state.accessibility_rule_rows.is_empty()
        } else if state.tab == Tab::Links && state.links_view == LinksView::Evidence {
            !state.link_rows.is_empty()
        } else if state.tab == Tab::Sitemaps {
            match state.sitemap_view {
                SitemapView::Urls => !state.sitemap.urls.is_empty(),
                SitemapView::Files => !state.sitemap.files.is_empty(),
            }
        } else if state.tab == Tab::Coverage {
            !state.list_coverage.is_empty()
        } else {
            !state.pages.is_empty()
        };
    if !has_data {
        return false;
    }
    state.url.focused = false;
    state.pages_limit.focused = false;
    state.depth_limit.focused = false;
    state.view_mut().query.focused = true;
    true
}

fn focus_url_state(state: &mut State) -> bool {
    state.url.focused = true;
    state.pages_limit.focused = false;
    state.depth_limit.focused = false;
    state.view_mut().query.focused = false;
    true
}

fn run_details_panel(k: &Kit, state: &State) -> El {
    let mut lines: Vec<String> = Vec::new();
    if let Some(run) = &state.run {
        lines.push(format!("Seed {}", run.seed));
        if run.list_total > 0 {
            lines.push(format!(
                "URL list · {} submitted rows · {} page limit · {} · Accessibility {}",
                run.list_total,
                run.limits.max_pages,
                run.rendering.label(),
                if run.accessibility { "on" } else { "off" }
            ));
        } else {
            lines.push(format!(
                "{} pages · depth {} · {} · Sitemaps {} · Link checks {} · Accessibility {}",
                run.limits.max_pages,
                run.limits.max_depth,
                run.rendering.label(),
                if run.sitemaps { "on" } else { "off" },
                if run.check_links { "on" } else { "off" },
                if run.accessibility { "on" } else { "off" }
            ));
        }
        if !run.extraction_rules.is_empty() {
            lines.push(format!(
                "Custom extraction: {} rules · {}",
                run.extraction_rules.len(),
                run.extraction_rules
                    .iter()
                    .map(|rule| rule.name.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            ));
        }
    } else {
        lines.push("No run details yet.".into());
    }
    lines.push(format!(
        "{} · {}",
        state.phase.label(),
        run_report_reason(state)
    ));
    let noun = run_view_noun(state);
    lines.push(format!(
        "View {} of {} {} · {} filter{}",
        visible_len(state),
        state.view_counts.total,
        noun,
        state.view().filter.label(),
        if state.view().query.text.trim().is_empty() {
            String::new()
        } else {
            " · search active".to_string()
        }
    ));
    lines.push(sitemap_coverage_line(state));
    if state.run.as_ref().is_some_and(|run| run.list_total > 0) {
        lines.pop();
        lines.push("Sitemaps and optional link checks are off in URL list mode".into());
    }
    if state.link_check_total > 0 {
        lines.push(format!(
            "Link checks {} of {} destinations",
            state.link_check_done, state.link_check_total
        ));
    }
    col()
        .key("run-details-panel")
        .w_full()
        .gap(3.0)
        .px(GUTTER)
        .pb(8.0)
        .child(
            text(lines.join("\n"))
                .font(k.ty.text_xsmall)
                .color(k.c.text_muted)
                .wrap()
                .w_full(),
        )
        .border_sides([0.0, 0.0, 1.0, 0.0], k.c.border_weak)
}

fn micro(k: &Kit, value: impl Into<String>) -> El {
    text(value)
        .font(k.ty.small)
        .color(k.c.text_muted)
        .text_case(TextCase::Uppercase)
}

fn dot(color: Color) -> El {
    el().w(5.0).h(5.0).radius(2.5).fill(color).a11y_hidden()
}

fn vrule(k: &Kit) -> El {
    el().w(1.0).h_full().fill(k.c.border_weak).a11y_hidden()
}

fn topbar(k: &Kit, state: &State, counts: &Counts, inset: f32) -> El {
    let tabs = row().gap(2.0).center_y().children(
        // The per-check tables (Titles, Meta, H1, Response, Canonical, Images) are reached from
        // Issues and Overview, not from the strip; while one is open, Issues stays selected.
        [
            Tab::Overview,
            Tab::Issues,
            Tab::Internal,
            Tab::Links,
            Tab::Sitemaps,
            Tab::Coverage,
        ]
        .into_iter()
        .filter(|tab| *tab != Tab::Coverage || state.list_mode)
        .map(|tab| tab_button(k, state, tab, counts)),
    );
    let bar = row()
        .w_full()
        .h(44.0)
        .pl(GUTTER + inset)
        .pr(GUTTER)
        .center_y()
        .gap(4.0)
        .child(icon(&TOAD_MARK, 20.0).key("toad-mark").label("Calm Toad"))
        .child(tabs)
        .child(el().grow(1.0));
    bar.border_sides([0.0, 0.0, 1.0, 0.0], k.c.border_weak)
}

fn update_banner(k: &Kit, state: &State) -> Option<El> {
    match &state.update {
        UpdateUi::Available(offered) => {
            let mut actions = vec![
                Button::new("Download")
                    .variant(ButtonVariant::Neutral)
                    .control_size(ControlSize::Regular)
                    .on_press(start_download)
                    .build(k),
                Button::new("Later")
                    .variant(ButtonVariant::Ghost)
                    .control_size(ControlSize::Regular)
                    .on_press(dismiss_update)
                    .build(k),
                Button::new("Skip version")
                    .variant(ButtonVariant::GhostMuted)
                    .control_size(ControlSize::Regular)
                    .help(format!("Do not remind me about {}", offered.version))
                    .on_press(skip_update)
                    .build(k),
            ];
            if let Some(url) = offered.release_url.clone() {
                actions.insert(
                    1,
                    Button::new("Release notes")
                        .variant(ButtonVariant::Ghost)
                        .control_size(ControlSize::Regular)
                        .on_press_tx(move |_: &mut State, tx: &mut Tx| {
                            let _ = tx.open_url(&url);
                        })
                        .build(k),
                );
            }
            Some(banner(
                k,
                format!("Calm Toad {} is available", offered.version),
                if offered.notes.trim().is_empty() {
                    format!("You are running {}.", update::CURRENT_VERSION)
                } else {
                    short_notes(&offered.notes)
                },
                actions,
                None,
            ))
        }
        UpdateUi::Downloading {
            version,
            received,
            total,
        } => {
            let fraction = total
                .filter(|total| *total > 0)
                .map(|total| *received as f32 / total as f32)
                .unwrap_or(0.0)
                .clamp(0.0, 1.0);
            Some(banner(
                k,
                format!("Downloading Calm Toad {version}"),
                format!(
                    "{} of {}",
                    format_bytes(*received),
                    total.map(format_bytes).unwrap_or_else(|| "…".into())
                ),
                vec![
                    Button::new("Cancel")
                        .variant(ButtonVariant::Ghost)
                        .control_size(ControlSize::Regular)
                        .on_press(cancel_download)
                        .build(k),
                ],
                Some(fraction),
            ))
        }
        UpdateUi::Ready(downloaded) => Some(banner(
            k,
            format!("Calm Toad {} is ready", downloaded.version),
            if state.phase.active() {
                "Stop the crawl before restarting to install.".into()
            } else {
                "Restarting will clear the current crawl results.".into()
            },
            vec![
                Button::new("Restart and install")
                    .variant(ButtonVariant::Neutral)
                    .control_size(ControlSize::Regular)
                    .disabled(state.phase.active())
                    .on_press_tx(start_install)
                    .build(k),
            ],
            None,
        )),
        UpdateUi::Failed(error) => Some(banner(
            k,
            "Update did not finish".into(),
            error.clone(),
            vec![
                Button::new("Check again")
                    .variant(ButtonVariant::Ghost)
                    .control_size(ControlSize::Regular)
                    .on_press(retry_update)
                    .build(k),
                Button::new("Dismiss")
                    .variant(ButtonVariant::GhostMuted)
                    .control_size(ControlSize::Regular)
                    .on_press(dismiss_update)
                    .build(k),
            ],
            None,
        )),
        _ => None,
    }
}

fn banner(k: &Kit, title: String, detail: String, actions: Vec<El>, progress: Option<f32>) -> El {
    let mut body = col().w_full().gap(7.0).child(
        row().w_full().child(
            col()
                .gap(3.0)
                .grow(1.0)
                .min_w(0.0)
                .child(text(title).font(k.ty.text_small).color(k.c.text_base))
                .child(
                    text(detail)
                        .font(k.ty.small)
                        .color(k.c.text_muted)
                        .wrap()
                        .w_full(),
                ),
        ),
    );
    if !actions.is_empty() {
        body = body.child(
            row()
                .w_full()
                .gap(8.0)
                .flex_wrap()
                .justify_end()
                .children(actions),
        );
    }
    if let Some(fraction) = progress {
        body = body.child(
            row()
                .w_full()
                .h(3.0)
                .fill(k.c.border_weak)
                .child(el().h_full().w_frac(fraction).fill(k.c.text_base))
                .child(el().grow(1.0)),
        );
    }
    col().w_full().px(GUTTER).pb(8.0).child(
        body.py(8.0)
            .border_sides([0.0, 0.0, 1.0, 0.0], k.c.border_weak),
    )
}

fn short_notes(notes: &str) -> String {
    let line = notes
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or_default();
    let summary: String = line.chars().take(140).collect();
    if line.chars().count() > 140 {
        format!("{summary}…")
    } else {
        summary
    }
}

fn format_bytes(bytes: u64) -> String {
    const MB: f64 = 1024.0 * 1024.0;
    if bytes as f64 >= MB {
        format!("{:.1} MB", bytes as f64 / MB)
    } else {
        format!("{} KB", bytes.div_ceil(1024))
    }
}

fn failed(state: &State) -> bool {
    state.pages.is_empty()
        && matches!(
            state.phase,
            RunPhase::Failed | RunPhase::Blocked | RunPhase::Stopped
        )
}

fn command_bar(k: &Kit, state: &State) -> El {
    let mut bar = row()
        .w_full()
        .h(40.0)
        .radius(k.radius.lg)
        .fill(k.c.bg_base)
        .border(1.0, k.c.border_base)
        .clip_rounded(k.radius.lg)
        .focus_within_ring(1.0, 0.0, k.c.border_strong)
        .child(mode_picker(k, state))
        .child(vrule(k))
        .child(url_field(k, state))
        .child(vrule(k))
        .child(pages_field(k, state));
    bar = bar.child(vrule(k)).child(rendering_picker(k, state));
    if !state.list_mode {
        // Depth, sitemaps and the optional checks wait behind one Options disclosure; a first
        // crawl needs only a URL and the Crawl button.
        bar = bar.child(vrule(k)).child(options_button(k, state));
    }
    bar = bar.child(crawl_button(k, state));
    let mut block = col().w_full().px(GUTTER).pt(12.0).pb(8.0).child(bar);
    if state.list_mode {
        block = block.child(list_panel(k, state));
    }
    if state.field_errors.any() {
        block = block.child(
            text(state.field_errors.summary())
                .key("setup-error")
                .font(k.ty.text_xsmall)
                .color(k.c.danger.fg)
                .wrap()
                .w_full()
                .pt(4.0)
                .live_region(rune::LiveRegion::Assertive),
        );
    }
    block
}

fn mode_picker(k: &Kit, state: &State) -> El {
    let disabled = state.phase.active();
    let switch = |list_mode: bool| {
        move |state: &mut State| {
            if state.list_mode == list_mode {
                return;
            }
            state.list_mode = list_mode;
            state.field_errors.clear();
            if !list_mode && state.tab == Tab::Coverage {
                state.tab = Tab::Overview;
            }
            state.message = if list_mode {
                "Paste URLs or load a TXT/CSV list, then preview it.".into()
            } else {
                "Site crawl mode. Enter a site URL to begin.".into()
            };
        }
    };
    row()
        .h_full()
        .px(4.0)
        .gap(1.0)
        .center_y()
        .child(
            Button::new("Site")
                .variant(if state.list_mode {
                    ButtonVariant::Ghost
                } else {
                    ButtonVariant::Neutral
                })
                .control_size(ControlSize::Small)
                .disabled(disabled)
                .help("Follow links from the site URL")
                .on_press(switch(false))
                .build(k)
                .key("mode-site"),
        )
        .child(
            Button::new("URL list")
                .variant(if state.list_mode {
                    ButtonVariant::Neutral
                } else {
                    ButtonVariant::Ghost
                })
                .control_size(ControlSize::Small)
                .disabled(disabled)
                .help("Check exactly the URLs in a submitted list")
                .on_press(switch(true))
                .build(k)
                .key("mode-list"),
        )
}

fn list_can_start(state: &State) -> bool {
    list_preview_current(state).is_some_and(ListPreview::has_eligible)
}

fn list_preview_current(state: &State) -> Option<&ListPreview> {
    let preview = state.list_preview.as_deref()?;
    (state.list_preview_job.is_none()
        && !state.list_preview_dirty
        && state.list_preview_scope == state.url.text.trim())
    .then_some(preview)
}

fn list_preview_current_arc(state: &State) -> Option<Arc<ListPreview>> {
    let preview = state.list_preview.as_ref()?;
    (state.list_preview_job.is_none()
        && !state.list_preview_dirty
        && state.list_preview_scope == state.url.text.trim())
    .then(|| preview.clone())
}

fn list_panel(k: &Kit, state: &State) -> El {
    let disabled = state.phase.active();
    let mut actions = row()
        .gap(6.0)
        .center_y()
        .child(
            Button::new("Load TXT or CSV…")
                .variant(ButtonVariant::Ghost)
                .control_size(ControlSize::Small)
                .disabled(disabled)
                .on_press_tx(choose_list_file)
                .build(k)
                .key("list-load"),
        )
        .child(
            Button::new("Preview list")
                .variant(ButtonVariant::Neutral)
                .control_size(ControlSize::Small)
                .disabled(disabled)
                .on_press(start_list_paste_preview)
                .build(k)
                .key("list-preview"),
        )
        .child(
            Button::new("Clear")
                .variant(ButtonVariant::GhostMuted)
                .control_size(ControlSize::Small)
                .disabled(disabled)
                .on_press(|state: &mut State| {
                    state.list_input.replace_text("");
                    state.list_file_label.clear();
                    state.list_preview = None;
                    state.list_preview_error = None;
                    state.list_preview_dirty = false;
                    state.list_preview_generation = state.list_preview_generation.wrapping_add(1);
                    state.list_preview_job = None;
                    state.list_coverage.clear();
                    state.list_index.clear();
                    state.list_visible.clear();
                    state.list_search_index.clear();
                    state.list_row_keys.clear();
                    state.view_counts = ViewCounts::default();
                    clear_list_prepare(state);
                })
                .build(k)
                .key("list-clear"),
        );
    let source = if state.list_file_label.is_empty() {
        "Pasted list".to_string()
    } else {
        state.list_file_label.clone()
    };
    actions = actions.child(
        text(source)
            .font(k.ty.text_xsmall)
            .color(k.c.text_muted)
            .grow(1.0)
            .min_w(0.0)
            .truncate(),
    );

    let mut body = col().w_full().gap(6.0).pt(6.0).child(actions).child(
        rune_kit::TextArea::new(&state.list_input)
            .label("URLs, one per line")
            .placeholder("https://example.com/page\nhttps://example.com/another?x=1")
            .width(None)
            .rows(3)
            .max_height(104.0)
            .disabled(disabled)
            .on_edit(|state: &mut State| &mut state.list_input)
            .on_change(|state: &mut State, _| {
                state.field_errors.clear();
                state.list_file_label.clear();
                state.list_preview_dirty = true;
                state.list_preview_generation = state.list_preview_generation.wrapping_add(1);
                state.list_preview_job = None;
            })
            .build(k)
            .key("list-input"),
    );

    let summary = if state.list_preview_job.is_some() {
        text("Reading and validating the list…")
            .font(k.ty.text_xsmall)
            .color(k.c.text_muted)
    } else if let Some(preview) = state.list_preview.as_ref() {
        let current =
            !state.list_preview_dirty && state.list_preview_scope == state.url.text.trim();
        let mut copy = format!(
            "{} records · {} eligible · {} duplicate · {} invalid · {} out of scope",
            preview.total(),
            preview.eligible,
            preview.duplicate,
            preview.invalid,
            preview.out_of_scope
        );
        if !current {
            copy.push_str(" · preview is out of date");
        }
        text(copy)
            .font(k.ty.text_xsmall)
            .color(if current && preview.has_eligible() {
                k.c.text_muted
            } else {
                k.c.warning.fg
            })
            .wrap()
            .w_full()
            .key("list-summary")
    } else {
        text("Paste URLs or load a TXT/CSV file, then choose Preview list.")
            .font(k.ty.text_xsmall)
            .color(k.c.text_muted)
            .w_full()
    };
    body = body.child(summary);
    if !list_can_start(state) && !disabled && state.list_preview_job.is_none() {
        body = body.child(
            text(if state.list_preview.is_some() {
                "No eligible URLs are ready. Refresh the preview after editing, or check the error above."
            } else {
                "Start is available after a preview has at least one eligible URL."
            })
            .font(k.ty.text_xsmall)
            .color(k.c.text_muted)
            .wrap()
            .w_full()
            .key("list-start-hint"),
        );
    }
    if let Some(error) = &state.list_preview_error {
        body = body.child(
            text(error.clone())
                .font(k.ty.text_small)
                .color(k.c.danger.fg)
                .wrap()
                .w_full()
                .key("list-error")
                .live_region(rune::LiveRegion::Assertive),
        );
    }
    body
}

fn url_field(k: &Kit, state: &State) -> El {
    rune_kit::TextInput::new(&state.url)
        .plain()
        .height(38.0)
        .text_style(TextStyle::new(12.5, 400.0).lh(18.0))
        // The hint steps aside as soon as the field is focused.
        .placeholder(if state.url.focused {
            ""
        } else if state.list_mode {
            "Site scope, like yoursite.com"
        } else {
            "Enter a website, like yoursite.com"
        })
        .label(if state.list_mode {
            "Site scope"
        } else {
            "Site URL"
        })
        .width(None)
        .on_edit(|state: &mut State| &mut state.url)
        .on_change(|state: &mut State, _| {
            state.field_errors.clear();
            // A changed scope invalidates a preview parsed against the old host/ports.
            state.list_preview_dirty = true;
            state.list_preview_generation = state.list_preview_generation.wrapping_add(1);
            state.list_preview_job = None;
        })
        .on_submit(|state: &mut State, _| start_crawl(state))
        .invalid(!state.field_errors.url.is_empty())
        .disabled(state.phase.active())
        .build(k)
        .grow(1.0)
        .min_w(0.0)
        .key("url")
}

fn pages_field(k: &Kit, state: &State) -> El {
    row()
        .h_full()
        .px(8.0)
        .gap(4.0)
        .center_y()
        .child(micro(k, "Pages"))
        .child(
            rune_kit::TextInput::new(&state.pages_limit)
                .plain()
                .height(38.0)
                .width(Some(58.0))
                .text_style(k.ty.mono)
                .label("Page limit")
                .on_edit(|state: &mut State| &mut state.pages_limit)
                .on_change(|state: &mut State, _| state.field_errors.clear())
                .on_submit(|state: &mut State, _| start_crawl(state))
                .invalid(!state.field_errors.pages.is_empty())
                .disabled(state.phase.active())
                .build(k)
                .key("pages-limit"),
        )
}

fn depth_field(k: &Kit, state: &State) -> El {
    row()
        .h_full()
        .px(8.0)
        .gap(4.0)
        .center_y()
        .child(micro(k, "Depth"))
        .child(
            rune_kit::TextInput::new(&state.depth_limit)
                .plain()
                .height(30.0)
                .width(Some(36.0))
                .text_style(k.ty.mono)
                .label("Depth limit")
                .on_edit(|state: &mut State| &mut state.depth_limit)
                .on_change(|state: &mut State, _| state.field_errors.clear())
                .on_submit(|state: &mut State, _| start_crawl(state))
                .invalid(!state.field_errors.depth.is_empty())
                .disabled(state.phase.active())
                .build(k)
                .key("depth-limit"),
        )
}

fn rendering_picker(k: &Kit, state: &State) -> El {
    let mut picker = SegmentedControl::new(
        &["HTML", "Browser"],
        Some(match state.rendering {
            RenderMode::Html => 0,
            RenderMode::Browser => 1,
        }),
    )
    .label("Page rendering")
    .fit();
    if state.phase.active() {
        // The running crawl's capture mode was fixed when it started.
        picker = picker
            .segment_state(0, rune_kit::State::Disabled)
            .segment_state(1, rune_kit::State::Disabled);
    }
    row().h_full().px(4.0).center_y().child(
        picker
            .on_pick(|state: &mut State, index, _tx| {
                state.rendering = match index {
                    1 => RenderMode::Browser,
                    _ => RenderMode::Html,
                };
            })
            .build(k)
            .key("rendering"),
    )
    .help("HTML reads the server response. Browser executes scripts in a local Chrome or Chromium before the content checks.")
}

fn browser_strip(k: &Kit, state: &State) -> El {
    let (color, summary, can_retry) = match &state.browser.status {
        BrowserStatus::Checking => (k.c.text_muted, "Finding a browser…".to_string(), false),
        BrowserStatus::Ready { label, .. } => (k.c.text_muted, label.clone(), false),
        BrowserStatus::Unavailable { summary, .. } => (k.c.warning.fg, summary.clone(), true),
    };
    let mut actions = row().gap(4.0);
    if can_retry {
        actions = actions
            .child(
                Button::new("Retry")
                    .variant(ButtonVariant::GhostMuted)
                    .control_size(ControlSize::Small)
                    .disabled(state.phase.active())
                    .on_press(retry_browser)
                    .build(k)
                    .key("retry-browser"),
            )
            .child(
                Button::new("Use HTML")
                    .variant(ButtonVariant::GhostMuted)
                    .control_size(ControlSize::Small)
                    .on_press(|state: &mut State| {
                        state.rendering = RenderMode::Html;
                        state.message = "HTML capture selected for the next crawl.".into();
                    })
                    .build(k)
                    .key("use-html"),
            );
    }
    actions = actions
        .child(
            Button::new("Choose browser…")
                .variant(ButtonVariant::GhostMuted)
                .control_size(ControlSize::Small)
                .disabled(state.phase.active())
                .help("Choose a browser application")
                .on_press_tx(choose_browser)
                .build(k)
                .key("choose-browser"),
        )
        .child(
            Button::new("Details")
                .variant(ButtonVariant::GhostMuted)
                .control_size(ControlSize::Small)
                .expanded(state.browser_details_open)
                .on_press(|state: &mut State| {
                    state.browser_details_open = !state.browser_details_open
                })
                .build(k)
                .key("browser-details"),
        );
    let mut block = col().w_full().gap(3.0).child(
        row()
            .key("browser-strip")
            .w_full()
            .px(GUTTER)
            .pb(4.0)
            .gap(8.0)
            .center_y()
            .child(dot(color))
            .child(text(summary).font(k.ty.text_xsmall).color(color))
            .child(el().grow(1.0))
            .children([actions]),
    );
    if state.browser_details_open {
        let (path, detail) = match &state.browser.status {
            BrowserStatus::Checking => (
                state
                    .browser
                    .path
                    .as_ref()
                    .map(|path| path.display().to_string())
                    .unwrap_or_default(),
                "Looking for an installed browser application.".to_string(),
            ),
            BrowserStatus::Ready {
                path,
                application,
                version,
                ..
            } => (
                application.as_ref().unwrap_or(path).display().to_string(),
                if version.is_empty() {
                    format!("Browser executable: {}", path.display())
                } else {
                    format!("{version}\nBrowser executable: {}", path.display())
                },
            ),
            BrowserStatus::Unavailable { detail, .. } => (
                state
                    .browser
                    .path
                    .as_ref()
                    .map(|path| path.display().to_string())
                    .unwrap_or_default(),
                detail.clone(),
            ),
        };
        let mut body = col().w_full().gap(2.0).px(GUTTER).pb(5.0);
        if !path.is_empty() {
            body = body.child(
                row()
                    .w_full()
                    .gap(6.0)
                    .child(
                        text(path.clone())
                            .font(k.ty.text_xsmall)
                            .color(k.c.text_muted)
                            .truncate()
                            .grow(1.0)
                            .min_w(0.0)
                            .help(path.clone()),
                    )
                    .child(copy_icon(k, "Copy browser path", path)),
            );
        }
        body = body.child(
            row()
                .w_full()
                .gap(6.0)
                .center_y()
                .child(
                    copy_icon(k, "Copy browser diagnostics", detail.clone())
                        .key("copy-browser-diagnostics"),
                )
                .child(
                    text(detail.clone())
                        .font(k.ty.text_xsmall)
                        .color(k.c.text_muted)
                        .wrap()
                        .grow(1.0)
                        .min_w(0.0)
                        .key("browser-detail"),
                ),
        );
        block = block.child(body);
    }
    block
}

/// A failed controlled launch is a browser setup failure. Keep the raw diagnostic behind the
/// Details disclosure and expose the same recovery actions as a missing browser.
fn apply_browser_setup_failure(state: &mut State, detail: String) {
    let label = match &state.browser.status {
        BrowserStatus::Ready { label, .. } if !label.is_empty() => Some(label.clone()),
        _ => state
            .browser
            .path
            .as_deref()
            .and_then(std::path::Path::file_stem)
            .and_then(|name| name.to_str())
            .map(str::to_string),
    };
    state.browser.status = BrowserStatus::Unavailable {
        summary: label
            .map(|label| format!("Couldn't start {label}."))
            .unwrap_or_else(|| "Couldn't start the browser.".into()),
        detail,
    };
    state.browser_details_open = false;
}

fn retry_browser(state: &mut State) {
    if state.phase.active() {
        return;
    }
    state.browser.status = BrowserStatus::Checking;
    state.browser_details_open = false;
    state.browser_probe = Some(probe_browser(state.browser.path.clone()));
    state.message = "Checking the browser…".into();
}

fn browser_dialog_options() -> FileDialogOptions {
    #[cfg(target_os = "macos")]
    {
        // A normal Open panel in /Applications; .app bundles are selectable by name.
        FileDialogOptions {
            title: "Choose browser application".into(),
            directory: Some(PathBuf::from("/Applications")),
            ..Default::default()
        }
    }
    #[cfg(target_os = "windows")]
    {
        FileDialogOptions {
            title: "Choose browser application".into(),
            filters: vec![("Applications".into(), vec!["exe".into()])],
            ..Default::default()
        }
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        FileDialogOptions {
            title: "Choose browser executable".into(),
            ..Default::default()
        }
    }
}

fn choose_browser(state: &mut State, tx: &mut Tx) {
    // The running crawl owns its browser configuration; changing it mid-run would not affect
    // that crawl and would leave the strip describing a different setup.
    if state.phase.active() {
        return;
    }
    tx.open_file(
        browser_dialog_options(),
        |state: &mut State, result, _tx| match result {
            Ok(Some(path)) => {
                if state.phase.active() {
                    return;
                }
                if let Err(error) = state.settings.remember_browser(&path) {
                    state.message = format!("Could not remember the browser choice: {error}");
                }
                state.browser = BrowserChoice {
                    path: Some(path.clone()),
                    status: BrowserStatus::Checking,
                };
                state.browser_probe = Some(probe_browser(Some(path)));
                state.rendering = RenderMode::Browser;
                state.browser_details_open = false;
                state.message = "Checking the chosen browser…".into();
            }
            Ok(None) => {}
            Err(error) => {
                state.message = format!("Could not open the file chooser: {error}");
            }
        },
    );
}

fn crawl_option_note_text(on: bool) -> &'static str {
    if on {
        "Also crawls URLs listed in the site's sitemaps. Shares the same page limit."
    } else {
        "Following page links only. Sitemaps are not read for this crawl."
    }
}

fn preview_matches_current_drafts(
    state: &State,
    mode: RenderMode,
    rules: &[ExtractionRule],
) -> bool {
    mode == state.rendering && rules == draft_rules(&state.extraction_drafts)
}

fn extraction_editor_panel(k: &Kit, state: &State) -> El {
    let mut rows = col().w_full().gap(8.0);
    for (index, draft) in state.extraction_drafts.iter().enumerate() {
        let mut row = col()
            .w_full()
            .gap(4.0)
            .pb(6.0)
            .border_sides([0.0, 0.0, 1.0, 0.0], k.c.border_weak)
            .child(
                row()
                    .w_full()
                    .gap(6.0)
                    .center_y()
                    .child(
                        rune_kit::TextInput::new(&draft.name)
                            .plain()
                            .height(26.0)
                            .width(Some(150.0))
                            .text_style(TextStyle::new(11.5, 400.0).lh(16.0))
                            .placeholder("Rule name")
                            .label("Rule name")
                            .on_edit(move |state: &mut State| {
                                &mut state.extraction_drafts[index].name
                            })
                            .on_change(|state: &mut State, _| state.extraction_errors.clear())
                            .build(k)
                            .key(format!("extract-name-{index}")),
                    )
                    .child(
                        rune_kit::TextInput::new(&draft.selector)
                            .plain()
                            .height(26.0)
                            .text_style(TextStyle::new(11.5, 400.0).lh(16.0))
                            .placeholder("CSS selector")
                            .label("CSS selector")
                            .on_edit(move |state: &mut State| {
                                &mut state.extraction_drafts[index].selector
                            })
                            .on_change(|state: &mut State, _| state.extraction_errors.clear())
                            .build(k)
                            .grow(1.0)
                            .min_w(120.0)
                            .key(format!("extract-selector-{index}")),
                    )
                    .child(
                        SegmentedControl::new(
                            &["Text", "Attribute"],
                            Some(if draft.output == extract::ExtractionOutput::Text {
                                0
                            } else {
                                1
                            }),
                        )
                        .label("Extraction output")
                        .fit()
                        .on_pick(move |state: &mut State, picked, _tx| {
                            state.extraction_drafts[index].output = if picked == 0 {
                                extract::ExtractionOutput::Text
                            } else {
                                extract::ExtractionOutput::Attribute
                            };
                        })
                        .build(k)
                        .key(format!("extract-output-{index}")),
                    )
                    .child(
                        SegmentedControl::new(
                            &["First", "All"],
                            Some(if draft.mode == extract::MatchMode::First {
                                0
                            } else {
                                1
                            }),
                        )
                        .label("Match mode")
                        .fit()
                        .on_pick(move |state: &mut State, picked, _tx| {
                            state.extraction_drafts[index].mode = if picked == 0 {
                                extract::MatchMode::First
                            } else {
                                extract::MatchMode::All
                            };
                        })
                        .build(k)
                        .key(format!("extract-mode-{index}")),
                    )
                    .child(
                        IconButton::new(k.glyph.close)
                            .variant(IconButtonVariant::GhostMuted)
                            .label("Remove rule")
                            .on_press(move |state: &mut State| {
                                if index < state.extraction_drafts.len() {
                                    state.extraction_drafts.remove(index);
                                    state.extraction_errors.clear();
                                }
                            })
                            .build(k)
                            .key(format!("extract-remove-{index}")),
                    ),
            );
        if state.extraction_drafts.len() > 1 {
            row = row.child(
                col()
                    .gap(2.0)
                    .child(
                        Button::new("Move up")
                            .variant(ButtonVariant::GhostMuted)
                            .control_size(ControlSize::Mini)
                            .disabled(index == 0)
                            .on_press(move |state: &mut State| {
                                if index > 0 && index < state.extraction_drafts.len() {
                                    state.extraction_drafts.swap(index - 1, index);
                                }
                            })
                            .build(k)
                            .key(format!("extract-up-{index}")),
                    )
                    .child(
                        Button::new("Move down")
                            .variant(ButtonVariant::GhostMuted)
                            .control_size(ControlSize::Mini)
                            .disabled(index + 1 >= state.extraction_drafts.len())
                            .on_press(move |state: &mut State| {
                                if index + 1 < state.extraction_drafts.len() {
                                    state.extraction_drafts.swap(index, index + 1);
                                }
                            })
                            .build(k)
                            .key(format!("extract-down-{index}")),
                    ),
            );
        }
        if draft.output == extract::ExtractionOutput::Attribute {
            row = row.child(
                rune_kit::TextInput::new(&draft.attribute)
                    .plain()
                    .height(26.0)
                    .width(Some(160.0))
                    .text_style(TextStyle::new(11.5, 400.0).lh(16.0))
                    .placeholder("Attribute name")
                    .label("Attribute name")
                    .on_edit(move |state: &mut State| &mut state.extraction_drafts[index].attribute)
                    .on_change(|state: &mut State, _| state.extraction_errors.clear())
                    .build(k)
                    .key(format!("extract-attribute-{index}")),
            );
        }
        for error in state
            .extraction_errors
            .iter()
            .filter(|error| error.index == index)
        {
            row = row.child(
                text(format!("{}: {}", error.field, error.message))
                    .font(k.ty.text_xsmall)
                    .color(k.c.danger.fg)
                    .wrap()
                    .w_full(),
            );
        }
        rows = rows.child(row);
    }
    let mut preview = col().w_full().gap(4.0);
    preview = preview.child(
        row()
            .w_full()
            .gap(8.0)
            .center_y()
            .child(
                rune_kit::TextInput::new(&state.extraction_preview_url)
                    .plain()
                    .height(26.0)
                    .text_style(TextStyle::new(11.5, 400.0).lh(16.0))
                    .placeholder("https://example.com/page")
                    .label("Preview URL")
                    .on_edit(|state: &mut State| &mut state.extraction_preview_url)
                    .build(k)
                    .grow(1.0)
                    .min_w(160.0)
                    .key("extract-preview-url"),
            )
            .child(
                Button::new(if state.extraction_preview_job.is_some() {
                    "Stop preview"
                } else {
                    "Test on URL"
                })
                .variant(ButtonVariant::Ghost)
                .control_size(ControlSize::Small)
                .disabled(
                    state.phase.active()
                        || (state.extraction_preview_job.is_none()
                            && state.extraction_drafts.is_empty()),
                )
                .on_press_tx(|state: &mut State, _tx: &mut Tx| {
                    if let Some(job) = &state.extraction_preview_job {
                        job.cancel.store(true, Ordering::Relaxed);
                    } else {
                        start_extraction_preview(state);
                    }
                })
                .build(k)
                .key("extract-preview"),
            ),
    );
    match &state.extraction_preview {
        ExtractionPreviewUi::Idle => {}
        ExtractionPreviewUi::Running => {
            preview = preview.child(
                text("Capturing one page with the current mode and rules…")
                    .font(k.ty.text_xsmall)
                    .color(k.c.text_muted),
            );
        }
        ExtractionPreviewUi::Failed(error) => {
            preview = preview.child(
                text(error.clone())
                    .font(k.ty.text_xsmall)
                    .color(k.c.danger.fg)
                    .wrap()
                    .w_full()
                    .key("extract-preview-error"),
            );
        }
        ExtractionPreviewUi::Done {
            url,
            message,
            outcomes,
            mode,
            rules,
        } => {
            preview = preview.child(
                text(format!("{url} · {message} · {}", mode.label()))
                    .font(k.ty.text_xsmall)
                    .color(k.c.text_muted)
                    .wrap()
                    .w_full()
                    .key("extract-preview-status"),
            );
            if !preview_matches_current_drafts(state, *mode, rules) {
                preview = preview.child(
                    text("Current mode or drafts differ from this capture. Test again to refresh; these values keep their captured definitions.")
                        .font(k.ty.text_xsmall)
                        .color(k.c.warning.fg)
                        .wrap()
                        .w_full()
                        .key("extract-preview-stale"),
                );
            }
            for outcome in outcomes.iter() {
                let name = rules
                    .iter()
                    .find(|rule| rule.id == outcome.rule_id)
                    .map(|rule| rule.name.clone())
                    .unwrap_or_else(|| outcome.rule_id.clone());
                preview = preview.child(
                    text(format!(
                        "{} · {} · {}",
                        name,
                        outcome.state.label(),
                        if outcome.values.is_empty() {
                            outcome.reason.clone()
                        } else {
                            outcome.values.join(" · ")
                        }
                    ))
                    .font(k.ty.text_xsmall)
                    .color(if outcome.state == extract::ExtractionState::Matched {
                        k.c.text_muted
                    } else {
                        k.c.warning.fg
                    })
                    .wrap()
                    .w_full(),
                );
            }
        }
    }
    let mut header_actions = row().gap(6.0).center_y();
    header_actions = header_actions.child(
        Button::new("Add rule")
            .variant(ButtonVariant::Ghost)
            .control_size(ControlSize::Small)
            .disabled(state.extraction_drafts.len() >= extract::MAX_RULES)
            .on_press(|state: &mut State| {
                state.extraction_drafts.push(ExtractionDraft::blank());
                state.extraction_errors.clear();
            })
            .build(k)
            .key("extract-add"),
    );
    header_actions = header_actions
        .child(
            Button::new("Save")
                .variant(ButtonVariant::Ghost)
                .control_size(ControlSize::Small)
                .on_press(save_extraction_drafts)
                .build(k)
                .key("extract-save"),
        )
        .child(
            Button::new("Close")
                .variant(ButtonVariant::GhostMuted)
                .control_size(ControlSize::Small)
                .on_press(|state: &mut State| {
                    save_extraction_drafts(state);
                    if state.extraction_errors.is_empty() {
                        state.extraction_editor_open = false;
                    }
                })
                .build(k)
                .key("extract-close"),
        );
    let mut panel = col()
        .w_full()
        .gap(6.0)
        .px(GUTTER)
        .pb(8.0)
        .child(
            row()
                .w_full()
                .center_y()
                .gap(8.0)
                .child(micro(k, "Custom extraction"))
                .child(
                    text(format!(
                        "{} of {} rules",
                        state.extraction_drafts.len(),
                        extract::MAX_RULES
                    ))
                    .font(k.ty.text_xsmall)
                    .color(k.c.text_muted),
                )
                .child(el().grow(1.0))
                .child(header_actions),
        )
        .child(
            text("Text or literal attribute values from the selected HTML/DOM snapshot. Rules are not SEO findings by default.")
                .font(k.ty.text_xsmall)
                .color(k.c.text_muted)
                .wrap()
                .w_full(),
        );
    if let Some(message) = &state.extraction_message {
        panel = panel.child(
            text(message.clone())
                .font(k.ty.text_xsmall)
                .color(k.c.warning.fg)
                .wrap()
                .w_full(),
        );
    }
    panel
        .child(
            col()
                .w_full()
                .max_h(300.0)
                .scroll(ScrollSpec {
                    stick_bottom: false,
                })
                .gap(6.0)
                .child(rows),
        )
        .child(preview)
        .border_sides([0.0, 0.0, 1.0, 0.0], k.c.border_weak)
}

fn save_extraction_drafts(state: &mut State) {
    let rules = draft_rules(&state.extraction_drafts);
    match extract::CompiledRules::compile(&rules) {
        Ok(_) => {
            state.extraction_errors.clear();
            state.extraction_rules = rules;
            state.extraction_message = extract::save(&state.extraction_rules).err().map(|error| {
                format!("Rules are active for this session but could not be saved: {error}")
            });
        }
        Err(errors) => state.extraction_errors = errors,
    }
}

fn crawl_options_note(k: &Kit, state: &State) -> El {
    let detail = if state.use_sitemaps {
        "Listed URLs enter at depth 0 and robots.txt still applies. This does not create or submit a sitemap."
    } else {
        "Only links found on crawled pages are followed. robots.txt still applies."
    };
    let depth = row()
        .h(32.0)
        .radius(k.radius.lg)
        .fill(k.c.bg_base)
        .border(
            1.0,
            if state.field_errors.depth.is_empty() {
                k.c.border_base
            } else {
                k.c.danger.fg
            },
        )
        .clip_rounded(k.radius.lg)
        .child(depth_field(k, state))
        .help("How many links away from the start URL to follow (0–10). The start URL is depth 0.");
    col()
        .w_full()
        .px(GUTTER)
        .pb(8.0)
        .gap(4.0)
        .key("crawl-options-note")
        .child(
            row()
                .w_full()
                .gap(16.0)
                .pb(4.0)
                .center_y()
                .child(depth)
                .child(sitemaps_checkbox(k, state)),
        )
        .child(
            text(crawl_option_note_text(state.use_sitemaps))
                .font(k.ty.text_xsmall)
                .color(k.c.text_muted)
                .wrap()
                .w_full(),
        )
        .child(
            text(detail)
                .font(k.ty.text_xsmall)
                .color(k.c.text_muted)
                .wrap()
                .w_full(),
        )
        .child(
            row()
                .w_full()
                .gap(8.0)
                .center_y()
                .child(
                    Checkbox::new(state.check_links)
                        .label("Check external links and documents")
                        .disabled(state.phase.active())
                        .on_toggle(|state: &mut State| state.check_links ^= true)
                        .build(k)
                        .key("check-links"),
                )
                .child(
                    text("Optional bounded status checks after the page crawl. Document contents are not downloaded or audited.")
                        .font(k.ty.text_xsmall)
                        .color(k.c.text_muted)
                        .grow(1.0)
                        .min_w(0.0)
                        .truncate(),
                ),
        )
        .child(
            row()
                .w_full()
                .gap(8.0)
                .center_y()
                .child(
                    Checkbox::new(state.accessibility_checked)
                        .label("Check accessibility")
                        .disabled(
                            state.phase.active()
                                || state.rendering != RenderMode::Browser,
                        )
                        .on_toggle(|state: &mut State| {
                            state.accessibility_checked ^= true;
                        })
                        .build(k)
                        .key("check-accessibility"),
                )
                .child(
                    text(if state.rendering == RenderMode::Browser {
                        "Optional local axe-core audit after the rendered capture. Main document and open shadow roots only; no frames, CDN or extra navigation."
                    } else {
                        "Requires Browser mode"
                    })
                    .font(k.ty.text_xsmall)
                    .color(k.c.text_muted)
                    .grow(1.0)
                    .min_w(0.0)
                    .truncate()
                    .help(format!(
                        "axe-core {} ({}) · {} · notices ship with the app",
                        accessibility::ENGINE_VERSION,
                        accessibility::ENGINE_LICENSE,
                        accessibility::ENGINE_SOURCE_URL
                    )),
                ),
        )
        .child(
            row()
                .w_full()
                .gap(8.0)
                .center_y()
                .child(
                    Button::new("Custom extraction…")
                        .variant(ButtonVariant::Ghost)
                        .control_size(ControlSize::Small)
                        .disabled(state.phase.active())
                        .on_press(|state: &mut State| {
                            state.extraction_editor_open = true;
                            state.crawl_options_open = false;
                            state.extraction_errors.clear();
                        })
                        .build(k)
                        .key("open-extraction"),
                )
                .child(
                    text(format!(
                        "{} of {} rules",
                        state.extraction_drafts.len(),
                        extract::MAX_RULES
                    ))
                    .font(k.ty.text_xsmall)
                    .color(k.c.text_muted),
                ),
        )
}

/// One-line summary of the next run's hidden options, shown on the Options button.
fn options_summary(state: &State) -> String {
    let mut parts = vec![
        if state.use_sitemaps {
            "Sitemaps".to_string()
        } else {
            "Links only".to_string()
        },
        format!("depth {}", state.depth_limit.text.trim()),
    ];
    if state.check_links {
        parts.push("link checks".into());
    }
    if state.accessibility_checked && state.rendering == RenderMode::Browser {
        parts.push("accessibility".into());
    }
    parts.join(" · ")
}

fn options_button(k: &Kit, state: &State) -> El {
    let glyph = if state.crawl_options_open {
        k.glyph.triangle_down
    } else {
        k.glyph.triangle_right
    };
    let summary = options_summary(state);
    let muted = k.c.text_muted;
    let label_font = k.ty.ui_medium;
    let mono = k.ty.mono;
    let invalid = !state.field_errors.depth.is_empty();
    let danger = k.c.danger.fg;
    row().h_full().px(4.0).center_y().child(
        Button::new(format!("Options: {summary}"))
            .variant(ButtonVariant::Ghost)
            .control_size(ControlSize::Regular)
            .label_with(move |_, ink| {
                row()
                    .gap(8.0)
                    .center_y()
                    .child(text("Options").font(label_font).color(ink))
                    .child(
                        text(summary.clone())
                            .font(mono)
                            .color(if invalid { danger } else { muted })
                            .truncate()
                            .max_w(190.0),
                    )
                    .child(icon(glyph, 10.0).color(muted))
            })
            .help(if state.crawl_options_open {
                "Hide crawl options"
            } else {
                "Depth, sitemap URLs, link checks, accessibility and custom extraction"
            })
            .on_press(|state: &mut State| state.crawl_options_open ^= true)
            .build(k)
            .key("sitemap-options"),
    )
}

fn sitemaps_checkbox(k: &Kit, state: &State) -> El {
    Checkbox::new(state.use_sitemaps)
        .label("Use sitemap URLs")
        .disabled(state.phase.active())
        .on_toggle(|state: &mut State| state.use_sitemaps ^= true)
        .build(k)
        .help("Listed URLs enter at depth 0 and share the page limit; robots.txt still applies.")
        .key("use-sitemaps")
}

fn crawl_button(k: &Kit, state: &State) -> El {
    let font = TextStyle::new(10.5, 500.0).mono().lh(14.0).tracking(1.2);
    if state.phase == RunPhase::Stopping {
        return Button::new("Stopping")
            .variant(ButtonVariant::Danger)
            .disabled(true)
            .control_size(ControlSize::ExtraLarge)
            .label_with(move |_, ink| {
                text("STOPPING")
                    .font(font)
                    .color(ink)
                    .text_case(TextCase::Uppercase)
            })
            .build(k)
            .h_full()
            .key("crawl");
    }
    if state.phase.active() {
        Button::new("Stop")
            .variant(ButtonVariant::Danger)
            .control_size(ControlSize::ExtraLarge)
            .label_with(move |_, ink| {
                text("STOP")
                    .font(font)
                    .color(ink)
                    .text_case(TextCase::Uppercase)
            })
            .on_press(stop_crawl)
            .build(k)
            .h_full()
            .key("crawl")
    } else {
        let blocked = (state.rendering == RenderMode::Browser && !state.browser.status.is_ready())
            || (state.list_mode && !list_can_start(state));
        let label = if state.list_mode {
            "CHECK LIST"
        } else {
            "CRAWL"
        };
        Button::new(if state.list_mode {
            "Check list"
        } else {
            "Crawl"
        })
        .variant(ButtonVariant::Submit)
        .disabled(blocked)
        .control_size(ControlSize::ExtraLarge)
        .label_with(move |_, ink| {
            text(label)
                .font(font)
                .color(ink)
                .text_case(TextCase::Uppercase)
        })
        .on_press(start_crawl)
        .build(k)
        .h_full()
        .key("crawl")
    }
}

/// A person choosing a tab: restore that view's own sort and refresh its visible rows.
fn select_tab(state: &mut State, tab: Tab) {
    let was_structured = structured_view_active(state);
    state.tab = tab;
    if was_structured && !structured_view_active(state) {
        cancel_structured_refresh(state);
    }
    state.relation_pages = RelationPages::default();
    state.selection_epoch = state.selection_epoch.wrapping_add(1);
    let (column, dir) = state.view().sort.clone();
    state.table.set_sort(column, dir);
    refresh_visible_forced(state);
}

fn tab_button(k: &Kit, state: &State, tab: Tab, counts: &Counts) -> El {
    let selected = state.tab == tab || (tab == Tab::Issues && check_table_tab(state.tab));
    let label_ink = if selected {
        k.c.text_base
    } else {
        k.c.text_muted
    };
    let small = k.ty.small;
    // Tab labels stay bare: the old numeric suffixes mixed crawled URLs, findings and listed
    // URLs under one unlabeled style. Explicit counts live in Overview and view summaries.
    Button::new(tab_short(tab))
        .control_size(ControlSize::Small)
        .variant(if selected {
            ButtonVariant::Neutral
        } else {
            ButtonVariant::Ghost
        })
        .label_with(move |_, _| {
            text(tab_short(tab))
                .font(small)
                .color(label_ink)
                .text_case(TextCase::Uppercase)
        })
        .on_press(move |state: &mut State| select_tab(state, tab))
        .help(tab_help(tab, counts, &state.sitemap))
        .build(k)
        .key(tab_key(tab))
}

/// Finished and total units for the running crawl: submitted rows in URL-list mode, pages
/// against the page limit otherwise.
fn crawl_progress(state: &State) -> (usize, usize) {
    if state.list_mode && !state.list_coverage.is_empty() {
        let finished = state
            .list_coverage
            .iter()
            .filter(|entry| {
                matches!(
                    entry.outcome,
                    ListOutcome::Checked
                        | ListOutcome::Failed
                        | ListOutcome::Blocked
                        | ListOutcome::Duplicate
                        | ListOutcome::Invalid
                        | ListOutcome::OutOfScope
                )
            })
            .count();
        (finished, state.list_coverage.len())
    } else {
        (state.pages.len(), state.max_pages.max(1))
    }
}

fn progress_line(k: &Kit, state: &State) -> El {
    let (done, total) = crawl_progress(state);
    let fraction = (done as f32 / total.max(1) as f32).clamp(0.0, 1.0);
    row()
        .w_full()
        .h(2.0)
        .fill(k.c.border_weak)
        .child(el().h_full().w_frac(fraction).fill(k.c.text_base))
        .child(el().grow(1.0))
        .key("progress")
}

const OVERVIEW_WIDTH: f32 = 820.0;

fn overview_title_style() -> TextStyle {
    TextStyle::new(23.0, 600.0).lh(29.0)
}

fn overview_section_style() -> TextStyle {
    TextStyle::new(13.5, 600.0).lh(19.0)
}

fn overview_item_style() -> TextStyle {
    TextStyle::new(13.0, 500.0).lh(18.0)
}

fn overview_width() -> f32 {
    OVERVIEW_WIDTH
}

fn overview_hairline(k: &Kit) -> El {
    el().w_full().h(1.0).fill(k.c.border_weak).a11y_hidden()
}

fn overview_view(k: &Kit, state: &State, layer: &mut Vec<El>) -> El {
    let mut composition = col()
        .w_full()
        .min_w(0.0)
        .max_w(overview_width())
        .gap(0.0)
        .child(overview_heading(k, state));
    if state.run.is_none() && !overview_setup_failed(state) {
        composition = composition.child(overview_welcome(k, state));
    }
    if state.run.is_some() && state.phase.active() {
        composition = composition.child(overview_live(k, state));
    }
    if state.run.is_some() {
        if !state.pages.is_empty() {
            composition = composition.child(overview_actions(k, state, layer));
        }
        // Until the first page lands, the live panel says everything there is to say.
        let preparing = state.phase.active() && state.pages.is_empty();
        if !preparing {
            composition = composition
                .child(overview_hairline(k))
                .child(overview_review(k, state))
                .child(overview_hairline(k))
                .child(overview_coverage(k, state))
                .child(overview_hairline(k))
                .child(overview_all_checks(k, state));
        }
    }
    let body = col()
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .px(GUTTER)
        .py(20.0)
        .scroll(ScrollSpec {
            stick_bottom: false,
        })
        .child(composition);
    col()
        .key("overview")
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .child(body)
        .child(el().w_full().h(1.0).fill(k.c.border_weak).a11y_hidden())
}

/// A setup failure before any run (for example, no usable browser) replaces the welcome.
fn overview_setup_failed(state: &State) -> bool {
    matches!(state.phase, RunPhase::Failed | RunPhase::Blocked)
        && !state.message.starts_with("Ready")
}

/// What a first-time person needs before their first crawl: three steps from address to fix
/// list, what gets checked, and how the crawl behaves. One readable column, hairlines only.
fn overview_welcome(k: &Kit, state: &State) -> El {
    let pages = state.pages_limit.text.trim().to_string();
    let steps: [(&str, String); 3] = [
        (
            if state.list_mode {
                "Paste your URLs"
            } else {
                "Enter a website"
            },
            if state.list_mode {
                "Paste a list or load a TXT or CSV file above, then preview it.".to_string()
            } else {
                "Type or paste any address you can open in a browser, like yoursite.com. No account needed.".to_string()
            },
        ),
        (
            "Press Crawl",
            format!(
                "Calm Toad reads up to {pages} pages, usually in a few seconds. Raise Pages to go further."
            ),
        ),
        (
            "Fix what matters first",
            "Every issue is ranked with why it matters and how to fix it. Share report turns it into one file anyone can open.".to_string(),
        ),
    ];
    let mut step_row = row().w_full().gap(24.0).pt(4.0);
    for (index, (title, detail)) in steps.into_iter().enumerate() {
        step_row = step_row.child(
            col()
                .w(250.0)
                .min_w(0.0)
                .gap(4.0)
                .child(
                    text(format!("{}", index + 1))
                        .font(k.ty.mono)
                        .color(k.c.text_faint),
                )
                .child(text(title).font(overview_item_style()).color(k.c.text_base))
                .child(
                    text(detail)
                        .font(k.ty.text_small)
                        .color(k.c.text_muted)
                        .wrap()
                        .w_full(),
                )
                .key(format!("overview-welcome-step-{}", index + 1)),
        );
    }

    const CHECKS: [(&str, &str); 8] = [
        (
            "Broken pages",
            "Server and client errors, failed fetches, redirects",
        ),
        ("Titles", "Missing, duplicate, too long or too short"),
        (
            "Meta descriptions",
            "Missing, duplicate, too long or too short",
        ),
        ("Headings", "Missing, multiple or duplicate H1s"),
        ("Indexing", "noindex and canonical tags"),
        ("Links", "Broken internal links and inbound counts"),
        ("Images", "Missing alt text"),
        ("Sitemaps", "Listed URLs the crawl did or did not reach"),
    ];
    let mut grid = col().w_full().gap(8.0).pt(4.0);
    for pair in CHECKS.chunks(2) {
        let mut line = row().w_full().gap(24.0);
        for (name, detail) in pair {
            line = line.child(
                col()
                    .w(380.0)
                    .min_w(0.0)
                    .gap(1.0)
                    .child(
                        text(*name)
                            .font(k.ty.text_small_medium)
                            .color(k.c.text_base),
                    )
                    .child(
                        text(*detail)
                            .font(k.ty.text_xsmall)
                            .color(k.c.text_muted)
                            .truncate()
                            .w_full(),
                    ),
            );
        }
        grid = grid.child(line);
    }
    col()
        .w_full()
        .gap(14.0)
        .pt(6.0)
        .key("overview-welcome")
        .child(
            text("Find what's broken on a site and what to fix first.")
                .font(k.ty.body)
                .color(k.c.text_muted)
                .wrap()
                .w_full()
                .max_w(620.0),
        )
        .child(step_row)
        .child(overview_hairline(k))
        .child(micro(k, "What gets checked"))
        .child(grid)
        .child(overview_hairline(k))
        .child(
            text("Crawls run on this computer, stay on the site you enter and follow its robots.txt. Depth, sitemap URLs, link checks, accessibility and custom extraction are under Options.")
                .font(k.ty.text_xsmall)
                .color(k.c.text_faint)
                .wrap()
                .w_full()
                .key("overview-welcome-trust"),
        )
}

/// Live progress while a crawl runs. The facts line above already counts pages and time and
/// the 2px progress line shows the fraction, so this adds only what they do not: the limit or
/// row total, the pace, the page just checked and the issues found so far.
fn overview_live(k: &Kit, state: &State) -> El {
    let (done, total) = crawl_progress(state);
    let elapsed = state.crawl_started.map(|started| started.elapsed());
    let rate = elapsed
        .map(|elapsed| elapsed.as_secs_f32())
        .filter(|secs| *secs >= 0.5 && done > 0)
        .map(|secs| done as f32 / secs);
    let mut facts = if state.list_mode {
        format!("{done} of {total} submitted rows finished")
    } else {
        format!(
            "{} remaining under the {total}-page limit",
            total.saturating_sub(done)
        )
    };
    if let Some(rate) = rate {
        facts.push_str(&format!(" · {rate:.1} pages/s"));
    }
    let issues = state.overview_model.review.len();
    let latest = state.pages.last().map(|page| page.url.clone());
    let mut panel = col()
        .w_full()
        .gap(6.0)
        .pt(4.0)
        .pb(12.0)
        .key("overview-live")
        .child(
            row()
                .w_full()
                .gap(12.0)
                .center_y()
                .child(
                    text(if state.phase == RunPhase::Stopping {
                        "Stopping…"
                    } else {
                        "Crawling"
                    })
                    .font(overview_section_style())
                    .color(k.c.text_base),
                )
                .child(
                    text(facts)
                        .font(k.ty.mono)
                        .color(k.c.text_muted)
                        .grow(1.0)
                        .min_w(0.0)
                        .truncate()
                        .key("overview-live-facts"),
                ),
        )
        .child(
            // The page just checked is the site's own address: sans, not mono.
            text(latest.unwrap_or_else(|| {
                if state.list_mode {
                    "Checking the first submitted URL…".into()
                } else {
                    "Reading robots.txt and sitemaps…".into()
                }
            }))
            .font(k.ty.text_small)
            .color(k.c.text_faint)
            .truncate()
            .w_full()
            .min_w(0.0)
            .key("overview-live-latest"),
        );
    if issues > 0 {
        panel = panel.child(
            row().child(
                Button::new(format!(
                    "{issues} {} so far · See them",
                    if issues == 1 { "issue" } else { "issues" }
                ))
                .variant(ButtonVariant::Ghost)
                .control_size(ControlSize::Small)
                .on_press(|state: &mut State| issues::open_issue(state, None))
                .build(k)
                .key("overview-live-issues"),
            ),
        );
    }
    panel
}

fn overview_heading(k: &Kit, state: &State) -> El {
    let Some(run) = &state.run else {
        let failed_setup = overview_setup_failed(state);
        let mut heading = col().w_full().gap(6.0).pb(8.0).child(
            text(if failed_setup {
                "Couldn’t start a crawl"
            } else {
                "Check a website"
            })
            .font(overview_title_style())
            .color(k.c.text_base)
            .key("overview-title"),
        );
        // Before a first run the welcome below explains what to do; a setup failure says why.
        if failed_setup {
            heading = heading.child(
                text(state.message.clone())
                    .font(k.ty.text_small)
                    .color(k.c.warning.fg)
                    .wrap()
                    .w_full()
                    .max_w(620.0),
            );
        }
        return heading;
    };
    col()
        .w_full()
        .min_w(0.0)
        .gap(6.0)
        .pb(8.0)
        .child(
            text(run.host.clone())
                .font(overview_title_style())
                .color(k.c.text_base)
                .truncate()
                .w_full()
                .min_w(0.0)
                .help(run.seed.clone())
                .key("overview-host"),
        )
        .child(
            text(overview_run_facts(state))
                .font(k.ty.mono)
                .color(k.c.text_muted)
                .truncate()
                .w_full()
                .min_w(0.0)
                .key("overview-run-facts"),
        )
        .children(overview_verdict(state).map(|verdict| {
            text(verdict)
                .font(TextStyle::new(15.0, 400.0).lh(22.0))
                .color(k.c.text_base)
                .wrap()
                .w_full()
                .max_w(680.0)
                .pt(8.0)
                .key("overview-verdict")
        }))
}

/// One plain sentence that answers "how is this site doing?" from the same cached review the
/// rest of Overview reads. It never claims more than the crawl observed: a running, stopped or
/// limited crawl, or an unfinished check, is named as such.
fn overview_verdict(state: &State) -> Option<String> {
    if state.pages.is_empty() || state.phase.active() {
        return None;
    }
    let review = &state.overview_model.review;
    let count =
        |tier: overview::IssueTier| review.iter().filter(|item| item.tier() == tier).count();
    let first = count(overview::IssueTier::FixFirst);
    let next = count(overview::IssueTier::FixNext);
    let polish = count(overview::IssueTier::Polish);
    let plural = |n: usize, one: &str, many: &str| {
        if n == 1 {
            format!("1 {one}")
        } else {
            format!("{n} {many}")
        }
    };
    let mut sentence = if first > 0 {
        let lead = issues::tier_items(review, overview::IssueTier::FixFirst)
            .first()
            .map(|item| item.title.to_lowercase())
            .unwrap_or_default();
        let mut text = format!(
            "{} to fix first, starting with: {lead}.",
            plural(first, "problem", "problems")
        );
        if next + polish > 0 {
            text.push_str(&format!(
                " Then {} more to fix and {} to polish.",
                next,
                plural(polish, "item", "items")
            ));
        }
        text
    } else if next > 0 {
        format!(
            "No errors or indexing blocks found. {} to fix next and {} to polish.",
            plural(next, "issue", "issues"),
            plural(polish, "item", "items")
        )
    } else if polish > 0 {
        format!(
            "No errors or missing page signals found. {} to polish.",
            plural(polish, "item", "items")
        )
    } else {
        "No confirmed findings in the checks that completed.".to_string()
    };
    let site_wide = review.iter().filter(|item| item.site_wide()).count();
    if site_wide > 0 {
        sentence.push_str(&format!(
            " {} {} site-wide, so one template change could clear most of it.",
            site_wide,
            if site_wide == 1 { "looks" } else { "look" }
        ));
    }
    if !state.overview_model.coverage.is_empty() {
        sentence.push_str(&format!(
            " This covers the {} pages checked; Coverage lists what was not.",
            state.counts.pages
        ));
    }
    Some(sentence)
}

fn overview_run_facts(state: &State) -> String {
    let pages = state.counts.pages;
    let page_word = if pages == 1 { "page" } else { "pages" };
    let mut facts = if state.phase.active() {
        format!("{pages} {page_word} so far")
    } else {
        format!("{pages} {page_word}")
    };
    facts.push_str(&format!(" · {} capture", run_capture_label(state)));
    let elapsed = if state.phase.active() {
        state.crawl_started.map(|started| started.elapsed())
    } else {
        state.crawl_elapsed
    };
    if let Some(elapsed) = elapsed.filter(|elapsed| !elapsed.is_zero()) {
        facts.push_str(&format!(" · {}", format_duration(elapsed)));
    }
    facts
}

fn overview_section_header(k: &Kit, title: &'static str, meta: Option<String>) -> El {
    let mut row = row().w_full().center_y().gap(12.0).child(
        text(title)
            .font(overview_section_style())
            .color(k.c.text_base)
            .grow(1.0),
    );
    if let Some(meta) = meta {
        row = row.child(
            text(meta.clone())
                .font(k.ty.mono)
                .color(k.c.text_muted)
                .truncate()
                .help(meta),
        );
    }
    row
}

fn overview_review(k: &Kit, state: &State) -> El {
    let model = &state.overview_model;
    let mut section = col()
        .w_full()
        .min_w(0.0)
        .gap(10.0)
        .pt(16.0)
        .pb(16.0)
        .child(overview_section_header(k, "Start here", None));
    if state.pages.is_empty() {
        section = section.child(
            text(if state.phase.active() {
                "Results appear as pages are checked."
            } else {
                "No pages completed, so there is nothing to review."
            })
            .font(k.ty.text_small)
            .color(k.c.text_muted)
            .wrap()
            .w_full()
            .key("overview-no-findings"),
        );
        return section;
    }
    if model.review.is_empty() {
        let mut note = if matches!(
            state.content_phase,
            ContentPhase::Preparing | ContentPhase::Running
        ) {
            "No confirmed findings yet. Content comparison is still running.".to_string()
        } else {
            "No confirmed findings in the checks that completed.".to_string()
        };
        if !model.coverage.is_empty() {
            note.push_str(" Some checks did not finish; coverage is below.");
        }
        if state.overview.accessibility_review_urls > 0 {
            note.push_str(" Some accessibility results need review in All checks.");
        }
        section = section.child(
            text(note)
                .font(k.ty.text_small)
                .color(k.c.text_muted)
                .wrap()
                .w_full()
                .key("overview-no-findings"),
        );
    } else {
        // Same order as Issues: groups first, site-wide findings first within a group.
        let ordered = issues::display_order(&model.review);
        for (index, item) in ordered.iter().take(3).enumerate() {
            section = section.child(overview_review_item(k, item, index));
        }
        if ordered.len() > 3 {
            let rest = &ordered[3..];
            let mut parts = Vec::new();
            for tier in overview::IssueTier::ALL {
                let n = rest.iter().filter(|item| item.tier() == tier).count();
                if n > 0 {
                    parts.push(format!("{n} {}", tier.label().to_lowercase()));
                }
            }
            section = section.child(
                row().pl(6.0).child(
                    Button::new(format!("+{} more · {}", rest.len(), parts.join(" · ")))
                        .variant(ButtonVariant::Ghost)
                        .control_size(ControlSize::Small)
                        .help("Open Issues: every finding with why it matters, how to fix it and the affected URLs")
                        .on_press(|state: &mut State| issues::open_issue(state, None))
                        .build(k)
                        .key("overview-more-findings"),
                ),
            );
        }
    }
    section
}

fn overview_review_item(k: &Kit, item: &ReviewCandidate, index: usize) -> El {
    let title = item.title.clone();
    let count = item.count_text();
    let why = item.why;
    let sample = item.sample.clone();
    let kind = item.kind;
    let label = format!("{title} · {count}");
    let signal = signal_color(k, item.signal);
    let glyph = k.glyph.triangle_right;
    let muted = k.c.text_muted;
    let item_font = overview_item_style();
    let mono = k.ty.mono;
    let count_for_label = count.clone();
    let help = sample
        .as_ref()
        .map_or_else(|| why.to_string(), |sample| format!("{why}\n{sample}"));
    let mut item_block = col().w_full().min_w(0.0).gap(3.0);
    item_block = item_block.child(
        Button::new(label)
            .variant(ButtonVariant::Ghost)
            .control_size(ControlSize::Regular)
            .label_with(move |_, ink| {
                row()
                    .w_full()
                    .min_w(0.0)
                    .gap(9.0)
                    .center_y()
                    .child(dot(signal))
                    .child(
                        text(title.clone())
                            .font(item_font)
                            .color(ink)
                            .grow(1.0)
                            .min_w(0.0)
                            .truncate(),
                    )
                    .child(
                        text(count_for_label.clone())
                            .font(mono)
                            .color(muted)
                            .w(150.0)
                            .align(Align::End),
                    )
                    .child(icon(glyph, 12.0).color(muted))
            })
            .help(help)
            .on_press(move |state: &mut State| issues::open_issue(state, Some(kind)))
            .build(k)
            .w_full()
            .key(format!("overview-review-{index}")),
    );
    item_block = item_block.child(
        text(why)
            .font(k.ty.text_small)
            .color(k.c.text_muted)
            .wrap()
            .w_full()
            .max_w(620.0)
            .pl(14.0),
    );
    let first_step = if item.site_wide() {
        Some(format!(
            "Site-wide: {} of {} pages, so check the shared template first.",
            item.affected,
            item.eligible.unwrap_or(item.affected)
        ))
    } else {
        item.kind
            .fix()
            .first()
            .map(|step| format!("First step: {step}"))
    };
    if let Some(step) = first_step {
        item_block = item_block.child(
            text(step)
                .font(k.ty.text_small)
                .color(k.c.text_base)
                .wrap()
                .w_full()
                .max_w(620.0)
                .pl(14.0)
                .key(format!("overview-review-step-{index}")),
        );
    }
    item_block
}

fn overview_coverage(k: &Kit, state: &State) -> El {
    let model = &state.overview_model;
    let mut section = col()
        .w_full()
        .min_w(0.0)
        .gap(8.0)
        .pt(16.0)
        .pb(16.0)
        .child(overview_section_header(k, "Coverage", None));
    if !model.coverage.is_empty() {
        for row in &model.coverage {
            section = section.child(overview_coverage_row(k, row));
        }
    } else if model.coverage_complete {
        section = section.child(
            text("Every captured page finished its checks. This covers this crawl only, not the whole site.")
                .font(k.ty.text_small)
                .color(k.c.text_muted)
                .wrap()
                .w_full()
                .key("overview-coverage-complete"),
        );
    } else {
        section = section.child(
            text("Coverage appears as pages are checked.")
                .font(k.ty.text_small)
                .color(k.c.text_muted)
                .wrap()
                .w_full()
                .key("overview-coverage-pending"),
        );
    }
    section
}

fn overview_coverage_row(k: &Kit, coverage: &CoverageRow) -> El {
    let mut actions = row().gap(8.0).center_y();
    if let Some(target) = coverage.target {
        let key = format!("{}-view", coverage.key);
        actions = actions.child(
            Button::new("View")
                .variant(ButtonVariant::Ghost)
                .control_size(ControlSize::Small)
                .on_press(move |state: &mut State| open_review_target(state, target, None, None))
                .build(k)
                .key(key),
        );
    }
    if coverage.adjust_limit {
        let key = format!("{}-adjust", coverage.key);
        actions = actions.child(
            Button::new("Adjust page limit")
                .variant(ButtonVariant::Ghost)
                .control_size(ControlSize::Small)
                .help("Set a higher page limit without starting a crawl")
                .on_press(|state: &mut State| adjust_page_limit(state))
                .build(k)
                .key(key),
        );
    }
    col()
        .w_full()
        .min_w(0.0)
        .gap(2.0)
        .py(4.0)
        .child(
            row()
                .w_full()
                .min_w(0.0)
                .gap(8.0)
                .center_y()
                .child(
                    text(coverage.label.clone())
                        .font(overview_item_style())
                        .color(k.c.text_base)
                        .grow(1.0)
                        .min_w(0.0)
                        .truncate()
                        .help(coverage.label.clone()),
                )
                .child(actions),
        )
        .child(
            text(coverage.reason.clone())
                .font(k.ty.mono)
                .color(k.c.text_muted)
                .truncate()
                .w_full()
                .min_w(0.0)
                .help(coverage.reason.clone()),
        )
        .key(coverage.key)
}

fn adjust_page_limit(state: &mut State) {
    let current = state
        .run
        .as_ref()
        .map(|run| run.limits.max_pages)
        .unwrap_or(state.max_pages);
    let not_reached = state.overview.sitemap_not_reached;
    let next = if not_reached > 0 {
        current.saturating_add(not_reached)
    } else {
        current.saturating_mul(2).max(current.saturating_add(1))
    };
    state.pages_limit.replace_text(next.to_string());
    let length = state.pages_limit.text.len();
    state.pages_limit.set_selection(0, length);
    state.url.focused = false;
    state.depth_limit.focused = false;
    state.view_mut().query.focused = false;
    state.pages_limit.focused = true;
    state.field_errors.pages.clear();
    state.action_notice = Some(format!(
        "Page limit set to {next}. Start a crawl when ready."
    ));
}

fn overview_all_checks(k: &Kit, state: &State) -> El {
    let model = &state.overview_model;
    let open = state.overview_all_checks_open;
    let mut summary = Vec::new();
    if model.finding_checks > 0 {
        summary.push(format!("{} with findings", model.finding_checks));
    }
    if model.clean_checks > 0 {
        summary.push(format!("{} clean", model.clean_checks));
    }
    if model.partial_checks > 0 {
        summary.push(format!("{} partial", model.partial_checks));
    }
    if model.not_run_checks > 0 {
        summary.push(format!("{} not run", model.not_run_checks));
    }
    let summary = summary.join(" · ");
    let glyph = if open {
        k.glyph.triangle_down
    } else {
        k.glyph.triangle_right
    };
    let summary_for_label = summary.clone();
    let muted = k.c.text_muted;
    let section_font = overview_section_style();
    let mut section = col().w_full().min_w(0.0).gap(4.0).pt(12.0).pb(12.0).child(
        Button::new(format!("All checks · {summary}"))
            .variant(ButtonVariant::Ghost)
            .control_size(ControlSize::Regular)
            .expanded(open)
            .label_with(move |_, ink| {
                row()
                    .w_full()
                    .min_w(0.0)
                    .gap(10.0)
                    .center_y()
                    .child(icon(glyph, 12.0).color(ink))
                    .child(text("All checks").font(section_font).color(ink).grow(1.0))
                    .child(
                        text(summary_for_label.clone())
                            .font(mono_style())
                            .color(muted)
                            .truncate(),
                    )
            })
            .help("The seven core checks, with optional checks below")
            .on_press(|state: &mut State| state.overview_all_checks_open ^= true)
            .build(k)
            .w_full()
            .key("overview-all-checks"),
    );
    if open {
        let mut body = col()
            .w_full()
            .min_w(0.0)
            .gap(1.0)
            .pt(4.0)
            .key("overview-all-checks-body");
        for row in &model.checks {
            body = body.child(overview_check_row(k, row));
        }
        if !model.optional.is_empty() {
            let optional_open = state.overview_optional_open;
            let opt_findings = model
                .optional
                .iter()
                .filter(|row| row.status == CheckStatus::Findings)
                .count();
            let opt_clean = model
                .optional
                .iter()
                .filter(|row| row.status == CheckStatus::Clean)
                .count();
            let opt_partial = model
                .optional
                .iter()
                .filter(|row| row.status == CheckStatus::Partial)
                .count();
            let opt_not_run = model
                .optional
                .iter()
                .filter(|row| row.status == CheckStatus::NotRun)
                .count();
            let mut opt_summary = Vec::new();
            if opt_findings > 0 {
                opt_summary.push(format!("{opt_findings} with findings"));
            }
            if opt_clean > 0 {
                opt_summary.push(format!("{opt_clean} clean"));
            }
            if opt_partial > 0 {
                opt_summary.push(format!("{opt_partial} partial"));
            }
            if opt_not_run > 0 {
                opt_summary.push(format!("{opt_not_run} not run"));
            }
            let opt_summary = opt_summary.join(" · ");
            let opt_glyph = if optional_open {
                k.glyph.triangle_down
            } else {
                k.glyph.triangle_right
            };
            let opt_summary_for_label = opt_summary.clone();
            let opt_font = k.ty.text_small_medium;
            let mono = k.ty.mono;
            let muted = k.c.text_muted;
            body = body.child(
                col().w_full().pt(8.0).child(
                    Button::new(format!("Optional checks · {opt_summary}"))
                        .variant(ButtonVariant::Ghost)
                        .control_size(ControlSize::Small)
                        .expanded(optional_open)
                        .label_with(move |_, ink| {
                            row()
                                .w_full()
                                .min_w(0.0)
                                .gap(8.0)
                                .center_y()
                                .child(icon(opt_glyph, 11.0).color(ink))
                                .child(text("Optional checks").font(opt_font).color(ink).grow(1.0))
                                .child(
                                    text(opt_summary_for_label.clone())
                                        .font(mono)
                                        .color(muted)
                                        .truncate(),
                                )
                        })
                        .on_press(|state: &mut State| state.overview_optional_open ^= true)
                        .build(k)
                        .w_full()
                        .key("overview-optional-checks"),
                ),
            );
            if optional_open {
                let mut optional_body = col()
                    .w_full()
                    .min_w(0.0)
                    .gap(1.0)
                    .key("overview-optional-checks-body");
                for row in &model.optional {
                    optional_body = optional_body.child(overview_optional_row(k, row));
                }
                body = body.child(optional_body);
            }
        }
        section = section.child(body);
    }
    section
}

fn mono_style() -> TextStyle {
    TextStyle::new(11.5, 400.0)
        .mono()
        .lh(16.0)
        .features("'tnum' 1")
}

fn overview_check_row(k: &Kit, row: &CheckRow) -> El {
    let label = row.group.label();
    let note = row.note.clone();
    let count = row.count_text();
    let status = check_status_label(row.status);
    let status_color = check_status_color(k, row.status);
    let count_color = if row.affected > 0 {
        k.c.text_base
    } else {
        k.c.text_muted
    };
    let group = row.group;
    let label_for_button = format!("{label}: {status}");
    let mono = k.ty.mono;
    let muted = k.c.text_muted;
    let item_font = k.ty.text_small;
    let fraction = (row.affected > 0 && row.eligible >= row.affected)
        .then(|| row.affected as f32 / row.eligible as f32);
    let track = k.c.border_weak;
    let fill = k.c.warning.fg;
    Button::new(label_for_button)
        .variant(ButtonVariant::GhostMuted)
        .control_size(ControlSize::Small)
        .label_with(move |_, ink| {
            overview_check_line(
                item_font,
                ink,
                label,
                &note,
                &count,
                status,
                status_color,
                count_color,
                mono,
                muted,
                Some(check_meter(fraction, track, fill)),
            )
        })
        .help(row.group.help())
        .on_press(move |state: &mut State| open_overview_group(state, group))
        .build(k)
        .w_full()
        .key(row.group.key())
}

fn overview_optional_row(k: &Kit, optional: &OptionalRow) -> El {
    let key = optional.key;
    let label = optional.label;
    let note = optional.note.clone();
    let count = optional.count_text();
    let status = check_status_label(optional.status);
    let status_color = check_status_color(k, optional.status);
    let count_color = if optional.affected > 0 {
        k.c.text_base
    } else {
        k.c.text_muted
    };
    let target = optional.target;
    let mono = k.ty.mono;
    let muted = k.c.text_muted;
    let item_font = k.ty.text_small;
    let fraction = (optional.affected > 0 && optional.eligible >= optional.affected)
        .then(|| optional.affected as f32 / optional.eligible as f32);
    let track = k.c.border_weak;
    let fill = k.c.warning.fg;
    let line = move |ink: Color| {
        overview_check_line(
            item_font,
            ink,
            label,
            &note,
            &count,
            status,
            status_color,
            count_color,
            mono,
            muted,
            Some(check_meter(fraction, track, fill)),
        )
    };
    match target {
        Some(target) => Button::new(format!("{label}: {status}"))
            .variant(ButtonVariant::GhostMuted)
            .control_size(ControlSize::Small)
            .label_with(move |_, ink| line(ink))
            .on_press(move |state: &mut State| open_review_target(state, target, None, None))
            .build(k)
            .w_full()
            .key(key),
        None => row()
            .w_full()
            .h(20.0)
            .px(10.0)
            .child(line(k.c.text_muted))
            .key(key),
    }
}

#[allow(clippy::too_many_arguments)]
/// A 64px hairline meter for one check: the affected share of its eligible pages. It shows a
/// measured proportion, never a score, and stays empty when nothing is affected.
fn check_meter(fraction: Option<f32>, track: Color, fill: Color) -> El {
    let Some(fraction) = fraction.filter(|fraction| *fraction > 0.0) else {
        // Nothing affected: keep the column aligned but draw no track.
        return el().w(64.0).h(3.0).a11y_hidden();
    };
    let fraction = fraction.clamp(0.0, 1.0);
    // A tiny share still shows a visible sliver.
    let shown = if fraction > 0.0 {
        fraction.max(0.04)
    } else {
        0.0
    };
    row()
        .w(64.0)
        .h(3.0)
        .fill(track)
        .child(el().h_full().w_frac(shown).fill(fill))
        .child(el().grow(1.0))
        .a11y_hidden()
}

#[allow(clippy::too_many_arguments)]
fn overview_check_line(
    font: TextStyle,
    ink: Color,
    label: &'static str,
    note: &str,
    count: &str,
    status: &str,
    status_color: Color,
    count_color: Color,
    mono: TextStyle,
    muted: Color,
    meter: Option<El>,
) -> El {
    row()
        .w_full()
        .min_w(0.0)
        .gap(10.0)
        .center_y()
        .child(
            text(label)
                .font(font)
                .color(ink)
                .grow(1.0)
                .min_w(0.0)
                .truncate(),
        )
        .child(
            text(note.to_string())
                .font(mono)
                .color(muted)
                .w(150.0)
                .align(Align::End)
                .truncate(),
        )
        .child(
            text(count.to_string())
                .font(mono)
                .color(count_color)
                .w(140.0)
                .align(Align::End),
        )
        .children(meter)
        .child(
            text(status.to_string())
                .font(mono)
                .color(status_color)
                .w(64.0)
                .align(Align::End),
        )
}

fn check_status_label(status: CheckStatus) -> &'static str {
    match status {
        CheckStatus::Findings => "Findings",
        CheckStatus::Clean => "Clean",
        CheckStatus::Partial => "Partial",
        CheckStatus::NotRun => "Not run",
    }
}

fn check_status_color(k: &Kit, status: CheckStatus) -> Color {
    match status {
        CheckStatus::Findings | CheckStatus::Partial => k.c.warning.fg,
        CheckStatus::Clean => k.c.text_muted,
        CheckStatus::NotRun => k.c.text_faint,
    }
}

fn signal_color(k: &Kit, signal: Signal) -> Color {
    match signal {
        Signal::Red => k.c.danger.fg,
        Signal::Amber => k.c.warning.fg,
        Signal::Muted => k.c.text_muted,
    }
}

fn overview_actions(k: &Kit, state: &State, layer: &mut Vec<El>) -> El {
    let has_pages = !state.pages.is_empty();
    let export_busy = state.inventory_export_job.is_some()
        || state.inventory_prepare.is_some()
        || state.inventory_write.is_some()
        || state.inventory_dialog_open
        || state.content_export_job.is_some()
        || state.structured_export_job.is_some();
    let glyph = k.glyph.triangle_down;
    let muted = k.c.text_muted;
    let export_trigger = Button::new("Export")
        .variant(ButtonVariant::Ghost)
        .control_size(ControlSize::Regular)
        .expanded(state.export_menu_open)
        .help("Save a shareable HTML report, the URL table or a full inventory")
        .label_with(move |font, ink| {
            row()
                .gap(4.0)
                .center_y()
                .child(text("Export").font(font).color(ink))
                .child(icon(glyph, 10.0).color(muted))
        })
        .on_press(|state: &mut State| state.export_menu_open ^= true)
        .build(k);
    let menu = Menu::new("overview-export")
        .trigger(export_trigger)
        .open(state.export_menu_open)
        .on_close(|state: &mut State| state.export_menu_open = false)
        .item(
            rune_kit::MenuItem::new("Shareable report (HTML)…")
                .description("Issues, fixes and coverage in one file anyone can open")
                .disabled(export_busy || !report::report_available(state))
                .on_select_tx(|state: &mut State, tx: &mut Tx| {
                    state.export_menu_open = false;
                    report::export_report(state, tx);
                }),
        )
        .item(
            rune_kit::MenuItem::new("URL table CSV…")
                .description("Every captured URL with the Internal columns")
                .disabled(state.phase.active() || !has_pages)
                .on_select_tx(|state: &mut State, tx: &mut Tx| {
                    state.export_menu_open = false;
                    export_overview_csv(state, tx);
                }),
        )
        .item(
            rune_kit::MenuItem::new("Inventory CSV…")
                .description("All captured URLs or the visible Internal set")
                .disabled(export_busy)
                .on_select(|state: &mut State| {
                    state.export_menu_open = false;
                    state.inventory_scope_open = true;
                }),
        )
        .build(k, layer);
    let issue_count = state.overview_model.review.len();
    row()
        .w_full()
        .gap(8.0)
        .center_y()
        .pt(4.0)
        .pb(12.0)
        .children((issue_count > 0).then(|| {
            Button::new(format!(
                "See {} {}",
                if issue_count == 1 { "the" } else { "all" },
                if issue_count == 1 {
                    "issue".to_string()
                } else {
                    format!("{issue_count} issues")
                }
            ))
            .variant(ButtonVariant::Neutral)
            .control_size(ControlSize::Regular)
            .help("Every finding with why it matters, how to fix it and the affected URLs")
            .on_press(|state: &mut State| issues::open_issue(state, None))
            .build(k)
            .key("overview-see-issues")
        }))
        .child(
            Button::new("Share report")
                .variant(ButtonVariant::Ghost)
                .control_size(ControlSize::Regular)
                .disabled(export_busy || !report::report_available(state))
                .help("Save issues, fixes and coverage as one HTML file anyone can open")
                .on_press_tx(report::export_report)
                .build(k)
                .key("overview-share-report"),
        )
        .child(
            Button::new("Open URL table")
                .variant(ButtonVariant::Ghost)
                .control_size(ControlSize::Regular)
                .disabled(!has_pages)
                .help("Show every crawled URL with its indexability evidence")
                .on_press(|state: &mut State| {
                    open_overview_target(state, Tab::Internal, CheckFilter::All)
                })
                .build(k)
                .key("overview-open-urls"),
        )
        .child(menu)
}

fn open_overview_group(state: &mut State, group: OverviewGroup) {
    let (tab, filter) = group.target();
    open_overview_target(state, tab, filter);
}

fn open_overview_target(state: &mut State, tab: Tab, filter: CheckFilter) {
    let was_structured = structured_view_active(state);
    state.tab = tab;
    if was_structured && !structured_view_active(state) {
        cancel_structured_refresh(state);
    }
    state.relation_pages = RelationPages::default();
    state.selection_epoch = state.selection_epoch.wrapping_add(1);
    // A group count must not open onto an empty hidden query left in another visit.
    state.view_mut().query.replace_text("");
    state.view_mut().filter = filter;
    let (column, dir) = state.view().sort.clone();
    state.table.set_sort(column, dir);
    refresh_visible_forced(state);
}

fn open_review_target(
    state: &mut State,
    target: ReviewTarget,
    query: Option<&'static str>,
    sample: Option<&str>,
) {
    match target {
        ReviewTarget::Response => open_overview_target(state, Tab::Response, CheckFilter::Findings),
        ReviewTarget::InternalFindings => {
            state.internal_view = InternalView::Urls;
            open_overview_target(state, Tab::Internal, CheckFilter::Findings);
        }
        ReviewTarget::InternalIncomplete => {
            state.internal_view = InternalView::Urls;
            open_overview_target(state, Tab::Internal, CheckFilter::Incomplete);
        }
        ReviewTarget::Titles => open_overview_target(state, Tab::Titles, CheckFilter::Findings),
        ReviewTarget::Meta => open_overview_target(state, Tab::Meta, CheckFilter::Findings),
        ReviewTarget::H1 => open_overview_target(state, Tab::H1, CheckFilter::Findings),
        ReviewTarget::Images => open_overview_target(state, Tab::Images, CheckFilter::Findings),
        ReviewTarget::Links => open_overview_target(state, Tab::Links, CheckFilter::Findings),
        ReviewTarget::SitemapFilesFindings => {
            state.sitemap_view = SitemapView::Files;
            open_overview_target(state, Tab::Sitemaps, CheckFilter::Findings);
        }
        ReviewTarget::SitemapUrlsIncomplete => {
            state.sitemap_view = SitemapView::Urls;
            open_overview_target(state, Tab::Sitemaps, CheckFilter::Incomplete);
        }
        ReviewTarget::SitemapUrlsFindings => {
            state.sitemap_view = SitemapView::Urls;
            open_overview_target(state, Tab::Sitemaps, CheckFilter::Findings);
        }
        ReviewTarget::SitemapUrlsAll => {
            state.sitemap_view = SitemapView::Urls;
            open_overview_target(state, Tab::Sitemaps, CheckFilter::All);
        }
        ReviewTarget::StructuredFindings => {
            state.internal_view = InternalView::StructuredData;
            state.structured_subview = StructuredView::Pages;
            state.structured_pages_view.query.replace_text("");
            open_overview_target(state, Tab::Internal, CheckFilter::Findings);
        }
        ReviewTarget::StructuredIncomplete => {
            state.internal_view = InternalView::StructuredData;
            state.structured_subview = StructuredView::Pages;
            state.structured_pages_view.query.replace_text("");
            open_overview_target(state, Tab::Internal, CheckFilter::Incomplete);
        }
        ReviewTarget::AccessibilityFindings => {
            state.internal_view = InternalView::Accessibility;
            state.accessibility_view = AccessibilityView::Pages;
            state.accessibility_pages_view.query.replace_text("");
            open_overview_target(state, Tab::Internal, CheckFilter::Findings);
        }
        ReviewTarget::AccessibilityIncomplete => {
            state.internal_view = InternalView::Accessibility;
            state.accessibility_view = AccessibilityView::Pages;
            state.accessibility_pages_view.query.replace_text("");
            open_overview_target(state, Tab::Internal, CheckFilter::Incomplete);
        }
        ReviewTarget::DuplicateSame => {
            state.internal_view = InternalView::DuplicateContent;
            state.duplicate_subview = DuplicateSubview::SameText;
            state.duplicate_view.query.replace_text("");
            open_overview_target(state, Tab::Internal, CheckFilter::All);
        }
        ReviewTarget::DuplicateSimilar => {
            state.internal_view = InternalView::DuplicateContent;
            state.duplicate_subview = DuplicateSubview::Similar;
            state.duplicate_view.query.replace_text("");
            open_overview_target(state, Tab::Internal, CheckFilter::All);
        }
        ReviewTarget::DuplicateNotCompared => {
            state.internal_view = InternalView::DuplicateContent;
            state.duplicate_subview = DuplicateSubview::NotCompared;
            state.duplicate_view.query.replace_text("");
            open_overview_target(state, Tab::Internal, CheckFilter::All);
        }
        ReviewTarget::LinkEvidenceFindings => {
            state.links_view = LinksView::Evidence;
            open_overview_target(state, Tab::Links, CheckFilter::Findings);
        }
        ReviewTarget::LinkEvidenceIncomplete => {
            state.links_view = LinksView::Evidence;
            open_overview_target(state, Tab::Links, CheckFilter::Incomplete);
        }
    }
    if let Some(query) = query {
        state.view_mut().query.replace_text(query);
        refresh_visible_forced(state);
    }
    focus_review_selection(state, sample);
}

fn focus_review_selection(state: &mut State, sample: Option<&str>) {
    let chosen = sample
        .filter(|sample| {
            (0..visible_len(state)).any(|row| visible_id_ref(state, row) == Some(sample))
        })
        .map(str::to_string)
        .or_else(|| visible_id(state, 0));
    if let Some(id) = chosen {
        state.view_mut().selected = Some(id.clone());
        state.table.select(id);
        state.details_open = true;
    }
}

fn inventory_scope_bar(k: &Kit, state: &State) -> El {
    let scope = |label: &'static str, scope: InventoryScope, key: &'static str| {
        Button::new(label)
            .variant(ButtonVariant::Ghost)
            .control_size(ControlSize::Small)
            .disabled(
                state.inventory_export_job.is_some()
                    || state.inventory_prepare.is_some()
                    || state.inventory_write.is_some()
                    || state.inventory_dialog_open
                    || state.content_export_job.is_some()
                    || state.structured_export_job.is_some(),
            )
            .on_press_tx(move |state: &mut State, tx: &mut Tx| {
                state.inventory_scope_open = false;
                export_inventory_csv(state, tx, scope);
            })
            .build(k)
            .key(key)
    };
    row()
        .w_full()
        .px(GUTTER)
        .pb(6.0)
        .gap(8.0)
        .center_y()
        .child(micro(k, "Inventory scope"))
        .child(scope(
            "All captured URLs",
            InventoryScope::All,
            "inventory-all",
        ))
        .child(scope(
            "Visible Internal URLs",
            InventoryScope::VisibleInternal,
            "inventory-visible",
        ))
        .child(
            Button::new("Cancel")
                .variant(ButtonVariant::GhostMuted)
                .control_size(ControlSize::Small)
                .on_press(|state: &mut State| state.inventory_scope_open = false)
                .build(k)
                .key("inventory-cancel"),
        )
        .child(el().grow(1.0))
        .child(
            text(if state.tab == Tab::Internal {
                "Visible uses this table's saved search, filter and sort."
            } else {
                "Visible uses the Internal table's saved search, filter and sort."
            })
            .font(k.ty.text_xsmall)
            .color(k.c.text_muted),
        )
}

fn internal_inventory_indices(state: &State) -> Vec<usize> {
    let view = &state.views[view_slot(Tab::Internal, SitemapView::Urls)];
    let needle = normalized_query(&view.query.text);
    let mut indices = Vec::new();
    for (index, page) in state.pages.iter().enumerate() {
        let is_incomplete = page_incomplete(page);
        let is_finding = page_has_finding(Tab::Internal, page, &state.audit);
        let keep = match view.filter {
            CheckFilter::All => true,
            CheckFilter::Findings => is_finding,
            CheckFilter::Incomplete => is_incomplete,
        };
        if !keep {
            continue;
        }
        if !needle.is_empty() && !page_matches_query(state, index, Tab::Internal, &needle) {
            continue;
        }
        indices.push(index);
    }
    let (column, dir) = view.sort.clone();
    indices.sort_by(|left, right| {
        dir.apply(compare(
            &state.pages[*left],
            &state.pages[*right],
            Tab::Internal,
            &column,
            &state.audit,
        ))
    });
    indices
}

#[cfg_attr(not(test), allow(dead_code))]
fn inventory_indices(state: &State, scope: InventoryScope) -> Vec<usize> {
    match scope {
        InventoryScope::VisibleInternal => internal_inventory_indices(state),
        InventoryScope::All => {
            let mut indices = (0..state.pages.len()).collect::<Vec<_>>();
            indices.sort_by(|left, right| state.pages[*left].url.cmp(&state.pages[*right].url));
            indices
        }
    }
}

fn inventory_run(state: &State) -> inventory::InventoryRun {
    inventory_run_with_limit(
        state,
        state
            .pages
            .iter()
            .any(|page| page.link_evidence_limit.contains("Run")),
    )
}

fn inventory_run_with_limit(state: &State, link_evidence_limited: bool) -> inventory::InventoryRun {
    let run = state.run.as_ref();
    inventory::InventoryRun {
        seed: run.map(|run| run.seed.clone()).unwrap_or_default(),
        started_utc: run.map(|run| run.started_utc.clone()).unwrap_or_default(),
        page_limit: run.map(|run| run.limits.max_pages).unwrap_or(0),
        depth_limit: run.map(|run| run.limits.max_depth).unwrap_or(0),
        sitemaps: run.is_some_and(|run| run.sitemaps),
        check_links: run.is_some_and(|run| run.check_links),
        outcome: run_report_reason(state),
        captured_urls: state.pages.len(),
        incomplete: state.overview.incomplete,
        sitemap_incomplete: state.overview.sitemap_incomplete,
        sitemap_file_findings: state.overview.sitemap_file_findings,
        link_evidence_limited,
        snapshot: inventory_snapshot_label(state),
        extraction_rules: run
            .map(|run| run.extraction_rules.clone())
            .unwrap_or_default(),
    }
}

fn inventory_snapshot_label(state: &State) -> String {
    format!(
        "{} snapshot at {}",
        if state.phase.active() {
            "in-progress"
        } else {
            "complete"
        },
        inventory::utc_now()
    )
}

/// Copy the facts an inventory export will read. The snapshot is immutable, so a crawl that
/// keeps streaming after this point cannot produce a torn row set.
#[cfg_attr(not(test), allow(dead_code))]
fn inventory_snapshot(state: &State, scope: InventoryScope) -> Result<InventorySnapshot, String> {
    if state.pages.is_empty() {
        return Err("No captured URLs to inventory.".into());
    }
    // Pages share their heavy evidence lists through `Arc`, so this copies page metadata and
    // reference-counted facts, not every anchor/extraction value. Visible keeps only the
    // selected rows; All sorting happens in the background worker.
    let (pages, indices) = match scope {
        InventoryScope::All => (
            state.pages.clone(),
            (0..state.pages.len()).collect::<Vec<_>>(),
        ),
        InventoryScope::VisibleInternal => {
            let selected = internal_inventory_indices(state);
            if selected.is_empty() {
                return Err("No URLs match the selected inventory scope.".into());
            }
            let pages = selected
                .iter()
                .filter_map(|index| state.pages.get(*index).cloned())
                .collect::<Vec<_>>();
            let count = pages.len();
            (pages, (0..count).collect())
        }
    };
    if indices.is_empty() {
        return Err("No URLs match the selected inventory scope.".into());
    }
    Ok(InventorySnapshot {
        pages,
        audit: (*state.audit).clone(),
        indices,
        run: inventory_run(state),
        link_checks: (*state.link_checks).clone(),
        scope,
        visible_sort: match scope {
            InventoryScope::All => None,
            InventoryScope::VisibleInternal => Some(
                state.views[view_slot(Tab::Internal, SitemapView::Urls)]
                    .sort
                    .clone(),
            ),
        },
    })
}

fn build_inventory_csv(
    snapshot: InventorySnapshot,
    cancel: &AtomicBool,
) -> Option<InventoryExportResult> {
    if cancel.load(Ordering::Relaxed) {
        return None;
    }
    let InventorySnapshot {
        pages,
        audit,
        indices,
        run,
        link_checks,
        scope,
        visible_sort,
    } = snapshot;
    let summary = inventory::InventorySummary {
        run: &run,
        link_checks: &link_checks,
    };
    let mut indices = indices;
    if let Some((column, dir)) = visible_sort {
        indices.sort_by(|left, right| {
            dir.apply(compare(
                &pages[*left],
                &pages[*right],
                Tab::Internal,
                &column,
                &audit,
            ))
        });
    } else if matches!(scope, InventoryScope::All) {
        indices.sort_by(|left, right| pages[*left].url.cmp(&pages[*right].url));
    }
    let rows = inventory::rows(&pages, &audit, &indices, &summary);
    if cancel.load(Ordering::Relaxed) {
        return None;
    }
    let headers = inventory::headers_with_extraction(&run.extraction_rules);
    let header_refs = headers.iter().map(String::as_str).collect::<Vec<_>>();
    let row_count = rows.len();
    let scope_label = match scope {
        InventoryScope::All => "all captured URL",
        InventoryScope::VisibleInternal => "visible Internal URL",
    };
    let scope_text = format!(
        "{row_count} {scope_label} inventory rows · {}",
        run.snapshot
    );
    Some(InventoryExportResult {
        csv: calmtoad::export::to_csv(&header_refs, &rows),
        row_count,
        scope_text,
    })
}

fn start_inventory_export(state: &mut State, scope: InventoryScope) -> Result<usize, String> {
    if export_lifecycle_busy(state) {
        return Err("Another export is already being prepared or written.".into());
    }
    if state.pages.is_empty() {
        return Err("No captured URLs to inventory.".into());
    }
    let captured = state.pages.len();
    let view = &state.views[view_slot(Tab::Internal, SitemapView::Urls)];
    state.inventory_prepare = Some(InventoryPrepareJob {
        scope,
        next: 0,
        page_count: captured,
        pages: Vec::new(),
        run: inventory_run_with_limit(state, false),
        audit: Some(Arc::clone(&state.audit)),
        link_checks: Some(Arc::clone(&state.link_checks)),
        query: normalized_query(&view.query.text),
        filter: view.filter,
        sort: (scope == InventoryScope::VisibleInternal).then(|| view.sort.clone()),
        snapshot_rx: None,
        snapshot_cancel: Arc::new(AtomicBool::new(false)),
        link_evidence_limited: false,
        epoch: state.pages_epoch,
    });
    state.export_notice = Some(Ok(format!(
        "Preparing an inventory snapshot of {captured} captured URLs…"
    )));
    Ok(captured)
}

/// Clone a bounded slice of pages per frame, then hand the coherent snapshot to the CSV worker.
fn poll_inventory_prepare(state: &mut State) -> bool {
    let Some(mut job) = state.inventory_prepare.take() else {
        return false;
    };
    if job.epoch != state.pages_epoch {
        state.export_notice = Some(Err(
            "Crawl results changed while the inventory snapshot was being prepared. Start the export again."
                .into(),
        ));
        return true;
    }
    if let Some(rx) = job.snapshot_rx.take() {
        match rx.try_recv() {
            Ok(snapshot) => {
                state.inventory_prepare = None;
                spawn_inventory_build(state, snapshot);
                return true;
            }
            Err(mpsc::TryRecvError::Empty) => {
                job.snapshot_rx = Some(rx);
                state.inventory_prepare = Some(job);
                return false;
            }
            Err(mpsc::TryRecvError::Disconnected) => {
                state.export_notice = Some(Err(
                    "The inventory snapshot worker stopped before preparing the export.".into(),
                ));
                return true;
            }
        }
    }
    let mut remaining = 512_usize;
    while remaining > 0 && job.next < job.page_count {
        let index = job.next;
        let Some(page) = state.pages.get(index) else {
            state.export_notice = Some(Err(
                "Crawl results changed while the inventory snapshot was being prepared. Start the export again."
                    .into(),
            ));
            return true;
        };
        job.link_evidence_limited |= page.link_evidence_limit.contains("Run");
        let selected = match job.scope {
            InventoryScope::All => true,
            InventoryScope::VisibleInternal => {
                let finding = page_has_finding(Tab::Internal, page, &state.audit);
                let incomplete = page_incomplete(page);
                let passes_filter = match job.filter {
                    CheckFilter::All => true,
                    CheckFilter::Findings => finding,
                    CheckFilter::Incomplete => incomplete,
                };
                passes_filter
                    && (job.query.is_empty()
                        || state
                            .search_index
                            .get(index)
                            .is_some_and(|text| text.contains(&job.query))
                        || issue_for(Tab::Internal, page, &state.audit)
                            .to_lowercase()
                            .contains(&job.query))
            }
        };
        if selected {
            job.pages.push(page.clone());
        }
        job.next += 1;
        remaining -= 1;
    }
    if job.next < job.page_count {
        state.inventory_prepare = Some(job);
        return false;
    }
    if job.pages.is_empty() {
        state.export_notice = Some(Err("No URLs match the selected inventory scope.".into()));
        return true;
    }
    job.run.link_evidence_limited = job.link_evidence_limited;
    let count = job.pages.len();
    let pages = std::mem::take(&mut job.pages);
    let run = job.run.clone();
    let scope = job.scope;
    let visible_sort = job.sort.clone();
    let audit = job.audit.take().expect("audit snapshot lease");
    let link_checks = job.link_checks.take().expect("link-check snapshot lease");
    let snapshot_cancel = job.snapshot_cancel.clone();
    let worker_cancel = snapshot_cancel.clone();
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        if worker_cancel.load(Ordering::Relaxed) {
            return;
        }
        let owned_audit = (*audit).clone();
        let owned_link_checks = (*link_checks).clone();
        // The original Arc leases are dropped before notifying the UI. The next crawl event can
        // then mutate the live state without triggering a copy-on-write clone on the UI thread.
        drop(audit);
        drop(link_checks);
        if worker_cancel.load(Ordering::Relaxed) {
            return;
        }
        let snapshot = InventorySnapshot {
            indices: (0..count).collect(),
            pages,
            audit: owned_audit,
            run,
            link_checks: owned_link_checks,
            scope,
            visible_sort,
        };
        let _ = tx.send(snapshot);
    });
    job.snapshot_rx = Some(rx);
    state.inventory_prepare = Some(job);
    false
}

fn spawn_inventory_build(state: &mut State, snapshot: InventorySnapshot) {
    let cancel = Arc::new(AtomicBool::new(false));
    let (tx, rx) = mpsc::channel();
    let waker = state.waker.clone();
    let worker_cancel = cancel.clone();
    state.inventory_export_job = Some(InventoryExportJob { rx, cancel });
    state.export_notice = Some(Ok("Building the inventory CSV snapshot…".into()));
    std::thread::spawn(move || {
        if let Some(result) = build_inventory_csv(snapshot, &worker_cancel) {
            let _ = tx.send(result);
        }
        if let Some(wake) = &waker {
            wake();
        }
    });
}

fn export_inventory_csv(state: &mut State, _tx: &mut Tx, scope: InventoryScope) {
    if let Err(error) = start_inventory_export(state, scope) {
        state.export_notice = Some(Err(error));
    }
}

fn export_overview_csv(state: &mut State, tx: &mut Tx) {
    if state.phase.active() || state.pages.is_empty() {
        return;
    }
    let (column, dir) = state.views[view_slot(Tab::Internal, SitemapView::Urls)]
        .sort
        .clone();
    let mut indices: Vec<usize> = (0..state.pages.len()).collect();
    indices.sort_by(|left, right| {
        dir.apply(compare(
            &state.pages[*left],
            &state.pages[*right],
            Tab::Internal,
            &column,
            &state.audit,
        ))
    });
    let rows = indices
        .iter()
        .map(|index| export_row(Tab::Internal, &state.pages[*index], &state.audit))
        .collect::<Vec<_>>();
    if rows.is_empty() {
        return;
    }
    let scope = format!("{} crawled URL rows", rows.len());
    save_csv(
        state,
        tx,
        export_headers(Tab::Internal),
        rows,
        "Internal URLs",
        "internal-urls",
        scope,
    );
}

fn links_view_controls(k: &Kit, state: &State) -> El {
    let button = |label: &'static str, view: LinksView, key: &'static str| {
        Button::new(label)
            .variant(if state.links_view == view {
                ButtonVariant::Neutral
            } else {
                ButtonVariant::Ghost
            })
            .control_size(ControlSize::Small)
            .on_press(move |state: &mut State| {
                state.links_view = view;
                let (column, dir) = state.view().sort.clone();
                state.table.set_sort(column, dir);
                refresh_visible_forced(state);
            })
            .build(k)
            .key(key)
    };
    row()
        .gap(1.0)
        .center_y()
        .child(button("Pages", LinksView::Pages, "links-pages"))
        .child(button(
            "Link evidence",
            LinksView::Evidence,
            "links-evidence",
        ))
}

fn internal_view_controls(k: &Kit, state: &State) -> El {
    let button = |label: &'static str, view: InternalView, key: &'static str| {
        Button::new(label)
            .variant(if state.internal_view == view {
                ButtonVariant::Neutral
            } else {
                ButtonVariant::Ghost
            })
            .control_size(ControlSize::Small)
            .on_press(move |state: &mut State| {
                state.internal_view = view;
                if view == InternalView::DuplicateContent
                    && state.content_phase == ContentPhase::Idle
                    && !state.pages.is_empty()
                    && !state.phase.active()
                {
                    start_content_analysis(state);
                }
                let (column, dir) = state.view().sort.clone();
                state.table.set_sort(column, dir);
                refresh_visible_forced(state);
            })
            .build(k)
            .key(key)
    };
    row()
        .gap(1.0)
        .center_y()
        .child(button("URLs", InternalView::Urls, "internal-urls"))
        .child(button(
            "Dupes",
            InternalView::DuplicateContent,
            "internal-duplicates",
        ))
        .child(button(
            "JSON-LD",
            InternalView::StructuredData,
            "internal-structured",
        ))
        .child(button(
            "Access",
            InternalView::Accessibility,
            "internal-accessibility",
        ))
}

fn structured_internal_view_controls(k: &Kit, state: &State) -> El {
    let selected = match state.internal_view {
        InternalView::Urls => 0,
        InternalView::DuplicateContent => 1,
        InternalView::StructuredData => 2,
        InternalView::Accessibility => 3,
    };
    row().center_y().child(
        SegmentedControl::new(&["URLs", "Dupes", "JSON-LD", "Access"], Some(selected))
        .label("Internal view")
        .fit()
        .on_pick(|state: &mut State, index, _tx| {
            state.internal_view = match index {
                0 => InternalView::Urls,
                1 => InternalView::DuplicateContent,
                2 => InternalView::StructuredData,
                _ => InternalView::Accessibility,
            };
            if state.internal_view != InternalView::StructuredData {
                cancel_structured_refresh(state);
            }
            if state.internal_view != InternalView::Accessibility {
                cancel_accessibility_refresh(state);
            }
            if state.internal_view == InternalView::DuplicateContent
                && state.content_phase == ContentPhase::Idle
                && !state.pages.is_empty()
                && !state.phase.active()
            {
                start_content_analysis(state);
            }
            if state.internal_view == InternalView::Accessibility
                && state.pages.is_empty()
            {
                state.accessibility_index_limited = None;
            }
            let (column, dir) = state.view().sort.clone();
            state.table.set_sort(column, dir);
            refresh_visible_forced(state);
        })
        .build(k)
        .key("internal-menu")
        .help("Switch between Internal URLs, Duplicate content, Structured data and Accessibility"),
    )
}

fn structured_subview_controls(k: &Kit, state: &State) -> El {
    let page_count = state.pages.len();
    let block_count = state
        .pages
        .iter()
        .map(|page| page.structured.blocks.len())
        .sum::<usize>();
    let limited = state.structured_blocks_limited;
    let button = |label: String, view: StructuredView, key: &'static str| {
        Button::new(label)
            .variant(if state.structured_subview == view {
                ButtonVariant::Neutral
            } else {
                ButtonVariant::Ghost
            })
            .control_size(ControlSize::Small)
            .on_press(move |state: &mut State| {
                state.structured_subview = view;
                state
                    .table
                    .set_sort(state.view().sort.0.clone(), state.view().sort.1);
                refresh_visible_forced(state);
            })
            .build(k)
            .key(key)
    };
    row()
        .gap(1.0)
        .center_y()
        .child(button(
            format!("Pages {page_count}"),
            StructuredView::Pages,
            "structured-pages",
        ))
        .child(button(
            if limited {
                format!("Blocks {block_count}+")
            } else {
                format!("Blocks {block_count}")
            },
            StructuredView::Blocks,
            "structured-blocks",
        ))
}

fn accessibility_subview_controls(k: &Kit, state: &State) -> El {
    let page_count = state.pages.len();
    let rule_count = state.accessibility_rule_rows.len();
    let button = |label: String, view: AccessibilityView, key: &'static str| {
        Button::new(label)
            .variant(if state.accessibility_view == view {
                ButtonVariant::Neutral
            } else {
                ButtonVariant::Ghost
            })
            .control_size(ControlSize::Small)
            .on_press(move |state: &mut State| {
                state.accessibility_view = view;
                state
                    .table
                    .set_sort(state.view().sort.0.clone(), state.view().sort.1);
                refresh_visible_forced(state);
            })
            .build(k)
            .key(key)
    };
    row()
        .gap(1.0)
        .center_y()
        .child(button(
            format!("Pages {page_count}"),
            AccessibilityView::Pages,
            "accessibility-pages",
        ))
        .child(button(
            format!("Rules {rule_count}"),
            AccessibilityView::Rules,
            "accessibility-rules",
        ))
}

fn accessibility_section_header(k: &Kit, state: &State) -> El {
    let total = state.view_counts.total;
    let shown = visible_len(state);
    let noun = match state.accessibility_view {
        AccessibilityView::Pages => "URLs",
        AccessibilityView::Rules => "rule groups",
    };
    let mut summary = format!("{shown} of {total} {noun}");
    if state.view_counts.findings > 0 || state.view_counts.incomplete > 0 {
        summary.push_str(&format!(
            " · {} violation{} · {} needs review",
            state.view_counts.findings,
            if state.view_counts.findings == 1 {
                ""
            } else {
                "s"
            },
            state.view_counts.incomplete
        ));
    }
    if state.accessibility_refresh.is_some() {
        summary.push_str(" · refreshing…");
    }
    if state.accessibility_index_limited.is_some() {
        summary.push_str(" · limited");
    }
    let mut help = format!(
        "{} · {}",
        accessibility::SCOPE_NOTE,
        state.view().filter.help()
    );
    if let Some(reason) = &state.accessibility_index_limited {
        help.push_str(" · ");
        help.push_str(reason);
    }
    row()
        .w_full()
        .h(40.0)
        .px(GUTTER)
        .center_y()
        .gap(3.0)
        .child(accessibility_subview_controls(k, state))
        .child(
            text(summary)
                .font(k.ty.text_xsmall)
                .color(k.c.text_muted)
                .grow(1.0)
                .min_w(0.0)
                .truncate()
                .help(help),
        )
        .child(structured_internal_view_controls(k, state))
        .children(search_field(k, state))
        .child(check_filter(k, state))
        .child(export_button(k, state, shown))
        .children(if state.tab == Tab::Coverage {
            Vec::new()
        } else {
            vec![copy_urls_button(k, state, shown)]
        })
        .child(details_toggle(k, state))
}

fn structured_status_detail(state: &State) -> String {
    if state.pages.is_empty() {
        return String::new();
    }
    let finding = state
        .pages
        .iter()
        .filter(|page| page.structured.has_confirmed_finding())
        .count();
    let incomplete = state
        .pages
        .iter()
        .filter(|page| page.structured.is_incomplete())
        .count();
    let mut parts = Vec::new();
    if finding > 0 {
        parts.push(format!(
            "{finding} {} with a confirmed finding",
            if finding == 1 { "page" } else { "pages" }
        ));
    }
    if incomplete > 0 {
        parts.push(format!(
            "{incomplete} {} incomplete",
            if incomplete == 1 { "page" } else { "pages" }
        ));
    }
    if parts.is_empty() {
        "No confirmed JSON-LD syntax or duplicate-key finding in this crawl".into()
    } else {
        parts.join(" · ")
    }
}

fn structured_section_header(k: &Kit, state: &State) -> El {
    let total = state.view_counts.total;
    let shown = visible_len(state);
    let noun = match state.structured_subview {
        StructuredView::Pages => "URLs",
        StructuredView::Blocks => "retained blocks",
    };
    let mut summary = format!("{shown} of {total} {noun}");
    if state.structured_blocks_limited && state.structured_subview == StructuredView::Blocks {
        summary.push_str(&format!(
            " · table limited to the first {MAX_STRUCTURED_BLOCK_ROWS}"
        ));
    }
    if state.view_counts.findings > 0 || state.view_counts.incomplete > 0 {
        summary.push_str(&format!(
            " · {} {} · {} incomplete",
            state.view_counts.findings,
            if state.view_counts.findings == 1 {
                "finding"
            } else {
                "findings"
            },
            state.view_counts.incomplete
        ));
    }
    if state
        .structured_refresh
        .as_ref()
        .is_some_and(|job| job.view == state.structured_subview)
    {
        summary.push_str(" · refreshing…");
    }
    if state.structured_index_limited.is_some() {
        summary.push_str(" · index limited");
    }
    let detail = structured_status_detail(state);
    let mut help = format!(
        "{detail} · {} · Literal types are observed strings; contexts, aliases and remote contexts are not evaluated.",
        state.view().filter.help()
    );
    if let Some(reason) = &state.structured_index_limited {
        help.push_str(" · ");
        help.push_str(reason);
    }
    row()
        .w_full()
        .h(40.0)
        .px(GUTTER)
        .center_y()
        .gap(3.0)
        .child(structured_subview_controls(k, state))
        .child(
            text(summary.clone())
                .font(k.ty.text_xsmall)
                .color(k.c.text_muted)
                .grow(1.0)
                .min_w(0.0)
                .truncate()
                .help(help),
        )
        .child(structured_internal_view_controls(k, state))
        .children(search_field(k, state))
        .child(check_filter(k, state))
        .child(export_button(k, state, shown))
        .child(copy_urls_button(k, state, shown))
        .child(details_toggle(k, state))
}

fn duplicate_subview_controls(k: &Kit, state: &State) -> El {
    let counts = state.content_analysis.as_deref().map(|analysis| {
        (
            analysis.groups.len(),
            analysis.pairs.len(),
            analysis.not_compared.len(),
        )
    });
    let button = |label: String, subview: DuplicateSubview, key: &'static str| {
        Button::new(label.clone())
            .variant(if state.duplicate_subview == subview {
                ButtonVariant::Neutral
            } else {
                ButtonVariant::Ghost
            })
            .control_size(ControlSize::Small)
            .on_press(move |state: &mut State| {
                state.duplicate_subview = subview;
                state.content_members_page = 0;
                state.content_pair_left_open = false;
                state.content_pair_right_open = false;
                refresh_visible_forced(state);
            })
            .build(k)
            .key(key)
    };
    let (same, similar, not_compared) = counts.unwrap_or((0, 0, 0));
    row()
        .gap(1.0)
        .center_y()
        .child(button(
            format!("Same text {same}"),
            DuplicateSubview::SameText,
            "content-same",
        ))
        .child(button(
            format!("Similar {similar}"),
            DuplicateSubview::Similar,
            "content-similar",
        ))
        .child(button(
            format!("Not compared {not_compared}"),
            DuplicateSubview::NotCompared,
            "content-not-compared",
        ))
}

fn content_section_header(k: &Kit, state: &State) -> El {
    let total = state.view_counts.total;
    let shown = visible_len(state);
    let noun = match state.duplicate_subview {
        DuplicateSubview::SameText => "groups",
        DuplicateSubview::Similar => "pairs",
        DuplicateSubview::NotCompared => "URLs",
    };
    let mut summary = format!("{shown} of {total} {noun}");
    if !state.content_message.is_empty() {
        summary.push_str(&format!(" · {}", state.content_message));
    }
    row()
        .w_full()
        .h(40.0)
        .px(GUTTER)
        .center_y()
        .gap(6.0)
        .children(if state.internal_view == InternalView::DuplicateContent {
            let mut controls = vec![duplicate_subview_controls(k, state)];
            if matches!(
                state.content_phase,
                ContentPhase::Preparing | ContentPhase::Running
            ) {
                controls.push(
                    Button::new("Stop comparing")
                        .variant(ButtonVariant::GhostMuted)
                        .control_size(ControlSize::Small)
                        .on_press(|state: &mut State| cancel_content_analysis(state, true))
                        .build(k)
                        .key("content-stop"),
                );
            }
            controls
        } else {
            Vec::new()
        })
        .child(
            text(summary.clone())
                .font(k.ty.text_xsmall)
                .color(k.c.text_muted)
                .grow(1.0)
                .min_w(40.0)
                .truncate()
                .help(summary),
        )
        .children(if state.internal_view == InternalView::DuplicateContent {
            vec![internal_view_controls(k, state)]
        } else {
            Vec::new()
        })
        .child(run_details_button(k, state))
        .children(search_field(k, state))
        .child(export_button(k, state, shown))
        .child(copy_urls_button(k, state, shown))
        .child(details_toggle(k, state))
}

fn section_header(k: &Kit, state: &State) -> El {
    if state.tab == Tab::Sitemaps {
        return sitemap_section_header(k, state);
    }
    if state.tab == Tab::Internal && state.internal_view == InternalView::DuplicateContent {
        return content_section_header(k, state);
    }
    if structured_view_active(state) {
        return structured_section_header(k, state);
    }
    if accessibility_view_active(state) {
        return accessibility_section_header(k, state);
    }
    let total = state.view_counts.total;
    let shown = visible_len(state);
    let query_active = !state.view().query.text.trim().is_empty();
    let noun = if state.tab == Tab::Coverage {
        "input rows"
    } else if state.tab == Tab::Links && state.links_view == LinksView::Evidence {
        "link occurrences"
    } else {
        "URLs"
    };
    let mut summary = format!("{shown} of {total} {noun}");
    if query_active {
        summary.push_str(" shown");
    }
    if state.view_counts.findings > 0 || state.view_counts.incomplete > 0 {
        summary.push_str(&format!(
            " · {} findings · {} incomplete in view",
            state.view_counts.findings, state.view_counts.incomplete
        ));
    }
    if let Some(run) = &state.run {
        summary.push_str(&format!(" · {}", run_capture_label(state)));
        summary.push_str(&format!(" · {}", run.host));
    }
    row()
        .w_full()
        .h(40.0)
        .px(GUTTER)
        .center_y()
        .gap(8.0)
        .children(if state.tab == Tab::Links {
            vec![links_view_controls(k, state)]
        } else {
            Vec::new()
        })
        .child(
            text(summary)
                .font(k.ty.text_xsmall)
                .color(k.c.text_muted)
                .grow(1.0)
                .min_w(60.0)
                .truncate()
                .help(format!(
                    "{} · {} · {}",
                    active_title(state),
                    state.view().filter.help(),
                    if query_active {
                        search_scope_label(state)
                    } else {
                        "No search query"
                    }
                )),
        )
        .children(if state.tab == Tab::Internal {
            vec![internal_view_controls(k, state)]
        } else {
            Vec::new()
        })
        .child(run_details_button(k, state))
        .children(search_field(k, state))
        .child(check_filter(k, state))
        .children(if state.tab == Tab::Internal {
            vec![
                Button::new("Inventory")
                    .variant(ButtonVariant::Ghost)
                    .control_size(ControlSize::Small)
                    .disabled(shown == 0
                        || state.inventory_export_job.is_some()
                        || state.inventory_prepare.is_some()
                        || state.inventory_write.is_some()
                        || state.inventory_dialog_open
                        || state.content_export_job.is_some()
                        || state.structured_export_job.is_some())
                    .help("Export a complete content inventory for all captured URLs or the visible Internal set")
                    .on_press(|state: &mut State| state.inventory_scope_open = true)
                    .build(k)
                    .key("export-inventory"),
            ]
        } else {
            Vec::new()
        })
        .child(export_button(k, state, shown))
        .child(copy_urls_button(k, state, shown))
        .child(details_toggle(k, state))
}

fn run_capture_label(state: &State) -> &'static str {
    state
        .run
        .as_ref()
        .map(|run| run.rendering.label())
        .unwrap_or("HTML")
}

fn run_report_reason(state: &State) -> String {
    if state.phase.active() {
        state.message.clone()
    } else {
        state
            .run_outcome
            .clone()
            .unwrap_or_else(|| state.message.clone())
    }
}

fn run_view_noun(state: &State) -> &'static str {
    if state.tab == Tab::Internal && state.internal_view == InternalView::DuplicateContent {
        return match state.duplicate_subview {
            DuplicateSubview::SameText => "same-text groups",
            DuplicateSubview::Similar => "similar pairs",
            DuplicateSubview::NotCompared => "uncompared URLs",
        };
    }
    if structured_view_active(state) {
        return match state.structured_subview {
            StructuredView::Pages => "structured URLs",
            StructuredView::Blocks => "retained blocks",
        };
    }
    match state.tab {
        Tab::Links if state.links_view == LinksView::Evidence => "link occurrences",
        Tab::Coverage => "input rows",
        Tab::Sitemaps => match state.sitemap_view {
            SitemapView::Urls => "URLs",
            SitemapView::Files => "files",
        },
        _ => "URLs",
    }
}

fn run_sitemaps(state: &State) -> bool {
    state
        .run
        .as_ref()
        .map(|run| run.sitemaps)
        .unwrap_or(state.use_sitemaps)
}

fn run_details_button(k: &Kit, state: &State) -> El {
    Button::new("Run")
        .variant(if state.run_details_open {
            ButtonVariant::Neutral
        } else {
            ButtonVariant::Ghost
        })
        .control_size(ControlSize::Small)
        .disabled(state.run.is_none())
        .expanded(state.run_details_open)
        .help("Show this run's seed, limits, capture mode and coverage")
        .on_press(|state: &mut State| state.run_details_open = !state.run_details_open)
        .build(k)
        .key("run-details")
}

fn search_field(k: &Kit, state: &State) -> Option<El> {
    let has_data =
        if state.tab == Tab::Internal && state.internal_view == InternalView::DuplicateContent {
            !state.content_rows.is_empty()
        } else if structured_pages_active(state) {
            !state.pages.is_empty()
        } else if structured_blocks_active(state) {
            !state.structured_blocks.is_empty()
        } else if accessibility_pages_active(state) {
            !state.pages.is_empty()
        } else if accessibility_rules_active(state) {
            !state.accessibility_rule_rows.is_empty()
        } else if state.tab == Tab::Links && state.links_view == LinksView::Evidence {
            !state.link_rows.is_empty()
        } else if state.tab == Tab::Sitemaps {
            match state.sitemap_view {
                SitemapView::Urls => !state.sitemap.urls.is_empty(),
                SitemapView::Files => !state.sitemap.files.is_empty(),
            }
        } else if state.tab == Tab::Coverage {
            !state.list_coverage.is_empty()
        } else {
            !state.pages.is_empty()
        };
    if !has_data {
        return None;
    }
    Some(
        rune_kit::TextInput::new(&state.view().query)
            .plain()
            .height(28.0)
            .width(Some(
                if structured_view_active(state) || accessibility_view_active(state) {
                    96.0
                } else {
                    160.0
                },
            ))
            .leading_icon(k.glyph.search)
            .leading_icon_size(14.0)
            .text_style(TextStyle::new(11.5, 400.0).lh(16.0))
            .placeholder("Search results")
            .label("Search results")
            .on_edit(|state: &mut State| &mut state.view_mut().query)
            .on_change(|state: &mut State, _| refresh_visible_forced(state))
            .on_key(|state: &mut State, event: &KeyEvent, _| {
                if matches!(event.key, Key::Escape) && !state.view().query.text.is_empty() {
                    state.view_mut().query.replace_text("");
                    refresh_visible_forced(state);
                    true
                } else {
                    false
                }
            })
            .build(k)
            .key("result-search")
            .help(format!(
                "Literal, case-insensitive search over {} in this view.",
                search_scope_label(state)
            )),
    )
}

fn check_filter(k: &Kit, state: &State) -> El {
    let button = |filter: CheckFilter, key: &'static str| {
        Button::new(filter.label())
            .variant(if state.view().filter == filter {
                ButtonVariant::Neutral
            } else {
                ButtonVariant::Ghost
            })
            .control_size(ControlSize::Small)
            .help(filter.help())
            .on_press(move |state: &mut State| {
                state.view_mut().filter = filter;
                refresh_visible_forced(state);
            })
            .build(k)
            .key(key)
    };
    row()
        .h_full()
        .center_y()
        .gap(1.0)
        .child(button(CheckFilter::All, "filter-all"))
        .child(button(CheckFilter::Findings, "filter-findings"))
        .child(button(CheckFilter::Incomplete, "filter-incomplete"))
}

fn sitemap_section_header(k: &Kit, state: &State) -> El {
    let total = state.view_counts.total;
    let shown = visible_len(state);
    let query_active = !state.view().query.text.trim().is_empty();
    let view = |label: &'static str, view: SitemapView, key: &'static str| {
        Button::new(label)
            .variant(if state.sitemap_view == view {
                ButtonVariant::Neutral
            } else {
                ButtonVariant::Ghost
            })
            .control_size(ControlSize::Small)
            .on_press(move |state: &mut State| {
                state.sitemap_view = view;
                let (column, dir) = state.view().sort.clone();
                state.table.set_sort(column, dir);
                sort_sitemap(state);
            })
            .build(k)
            .key(key)
    };
    let noun = match state.sitemap_view {
        SitemapView::Urls => "URLs",
        SitemapView::Files => "files",
    };
    let mut summary = format!("{shown} of {total} {noun}");
    if state.view_counts.findings > 0 || state.view_counts.incomplete > 0 {
        summary.push_str(&format!(
            " · {} findings · {} incomplete",
            state.view_counts.findings, state.view_counts.incomplete
        ));
    }
    if state.run.is_some() {
        summary.push_str(&format!(" · {}", run_capture_label(state)));
    }
    if state.sitemap.partial.is_some() {
        summary.push_str(" · Partial");
    }
    row()
        .w_full()
        .h(40.0)
        .px(GUTTER)
        .center_y()
        .gap(6.0)
        .child(
            row()
                .gap(2.0)
                .child(view("URLs", SitemapView::Urls, "sitemap-urls"))
                .child(view("Files", SitemapView::Files, "sitemap-files")),
        )
        .child(
            text(summary)
                .font(k.ty.text_xsmall)
                .color(k.c.text_muted)
                .grow(1.0)
                .min_w(40.0)
                .truncate()
                .help(format!(
                    "{} · {}{}",
                    sitemap_summary(state),
                    state.view().filter.help(),
                    if query_active {
                        " · search active"
                    } else {
                        ""
                    }
                )),
        )
        .children(if state.tab == Tab::Internal {
            vec![internal_view_controls(k, state)]
        } else {
            Vec::new()
        })
        .child(run_details_button(k, state))
        .children(search_field(k, state))
        .child(check_filter(k, state))
        .children(if state.tab == Tab::Internal {
            vec![
                Button::new("Inventory")
                    .variant(ButtonVariant::Ghost)
                    .control_size(ControlSize::Small)
                    .disabled(shown == 0
                        || state.inventory_export_job.is_some()
                        || state.inventory_prepare.is_some()
                        || state.inventory_write.is_some()
                        || state.inventory_dialog_open
                        || state.content_export_job.is_some()
                        || state.structured_export_job.is_some())
                    .help("Export a complete content inventory for all captured URLs or the visible Internal set")
                    .on_press(|state: &mut State| state.inventory_scope_open = true)
                    .build(k)
                    .key("export-inventory"),
            ]
        } else {
            Vec::new()
        })
        .child(export_button(k, state, shown))
        .child(copy_urls_button(k, state, shown))
        .child(details_toggle(k, state))
}

fn sitemap_coverage_line(state: &State) -> String {
    if !run_sitemaps(state) {
        return "Sitemaps: discovery was off for this crawl".into();
    }
    if state.sitemap_discovering || (state.phase.active() && !state.sitemap.discovery_done) {
        let summary = state.sitemap.summary();
        return format!(
            "Sitemaps: discovery pending · {} files · {} listed so far",
            summary.files, summary.listed
        );
    }
    if !state.sitemap.discovery_done {
        return match state.phase {
            RunPhase::Stopped => "Sitemaps: discovery stopped with the crawl".into(),
            RunPhase::Limited => "Sitemaps: discovery did not finish before the page limit".into(),
            RunPhase::Failed | RunPhase::Blocked => "Sitemaps: discovery did not run".into(),
            _ => "Sitemaps: not read for this run".into(),
        };
    }
    let summary = state.sitemap.summary();
    let mut parts = vec![format!(
        "Sitemaps: {} {} · {} listed · {} checked",
        summary.files,
        if summary.files == 1 { "file" } else { "files" },
        summary.listed,
        summary.checked
    )];
    for (count, label) in [
        (summary.blocked, "blocked"),
        (summary.skipped, "skipped"),
        (summary.not_checked, "not checked"),
        (summary.pending, "pending"),
        (summary.file_errors, "file errors"),
    ] {
        if count > 0 {
            parts.push(format!("{count} {label}"));
        }
    }
    if let Some(partial) = &state.sitemap.partial {
        parts.push(format!("partial: {partial}"));
    }
    parts.join(" · ")
}

fn sitemap_summary(state: &State) -> String {
    let summary = state.sitemap.summary();
    if !state.sitemap.discovery_done {
        if !state.phase.active() && !state.sitemap_discovering {
            return "Sitemaps not read".to_string();
        }
        return if state.sitemap.files.is_empty() {
            "Reading sitemaps".to_string()
        } else {
            format!(
                "Reading sitemaps · {} files · {} listed",
                summary.files, summary.listed
            )
        };
    }
    if !run_sitemaps(state) {
        return "Sitemap discovery was off for this crawl".to_string();
    }
    if summary.files == 0 {
        return match &state.sitemap.partial {
            Some(partial) => format!("Sitemaps incomplete · {partial}"),
            None => "No sitemaps found".to_string(),
        };
    }
    let mut parts = vec![
        format!(
            "{} {}",
            summary.files,
            if summary.files == 1 { "file" } else { "files" }
        ),
        format!("{} listed", summary.listed),
        format!("{} checked", summary.checked),
    ];
    for (count, label) in [
        (summary.blocked, "blocked"),
        (summary.skipped, "skipped"),
        (summary.not_checked, "not checked"),
        (summary.pending, "pending"),
    ] {
        if count > 0 {
            parts.push(format!("{count} {label}"));
        }
    }
    if summary.file_errors > 0 {
        parts.push(format!("{} file errors", summary.file_errors));
    }
    if let Some(partial) = &state.sitemap.partial {
        parts.push(partial.clone());
    }
    parts.join(" · ")
}

fn copy_urls_button(k: &Kit, state: &State, shown: usize) -> El {
    IconButton::new(&rune_kit::glyphs::COPY)
        .variant(IconButtonVariant::GhostMuted)
        .label(format!("Copy {shown} visible URLs"))
        .help(format!(
            "Copy the {shown} visible URLs from {} in the current sort order",
            active_title(state)
        ))
        .disabled(shown == 0)
        .on_press_tx(copy_visible_urls)
        .build(k)
        .key("copy-urls")
}

fn visible_ids(state: &State) -> Vec<String> {
    if state.tab == Tab::Internal && state.internal_view == InternalView::DuplicateContent {
        return (0..visible_len(state))
            .filter_map(|row| content_row_at(state, row))
            .filter_map(|(row, analysis)| match row {
                ContentRowRef::Group(index) => analysis
                    .groups
                    .get(index)
                    .map(|group| group.representative.clone()),
                ContentRowRef::Pair(index) => {
                    analysis.pairs.get(index).map(|pair| pair.left.clone())
                }
                ContentRowRef::NotCompared(index) => analysis
                    .not_compared
                    .get(index)
                    .map(|item| item.url.clone()),
            })
            .collect();
    }
    if accessibility_pages_active(state) {
        return state
            .accessibility_pages_visible
            .iter()
            .filter_map(|index| state.pages.get(*index).map(|page| page.url.clone()))
            .collect();
    }
    if accessibility_rules_active(state) {
        let mut urls = Vec::new();
        let mut seen = HashSet::new();
        for row in &state.accessibility_rule_visible {
            let Some(rule) = state.accessibility_rule_rows.get(*row) else {
                continue;
            };
            for page in &rule.affected {
                if let Some(page) = state.pages.get(*page)
                    && seen.insert(page.url.clone())
                {
                    urls.push(page.url.clone());
                }
            }
        }
        return urls;
    }
    if structured_view_active(state) {
        return (0..visible_len(state))
            .filter_map(|row| visible_id(state, row))
            .collect();
    }
    if state.tab == Tab::Links && state.links_view == LinksView::Evidence {
        return (0..visible_len(state))
            .filter_map(|row| link_occurrence_at(state, row))
            .map(|occurrence| link_final_url(state, occurrence).to_string())
            .collect();
    }
    (0..visible_len(state))
        .filter_map(|row| visible_id(state, row))
        .collect()
}

fn copy_visible_urls(state: &mut State, tx: &mut Tx) {
    let urls = visible_ids(state);
    if urls.is_empty() {
        return;
    }
    let count = urls.len();
    tx.copy(urls.join("\n"));
    state.action_notice = Some(format!("Copied {count} visible URLs"));
}

fn export_button(k: &Kit, state: &State, shown: usize) -> El {
    Button::new("Export")
        .variant(ButtonVariant::Ghost)
        .control_size(ControlSize::Regular)
        .help(format!(
            "Save the {shown} visible rows from {} in the current sort order",
            active_title(state)
        ))
        .disabled(
            state.phase.active()
                || shown == 0
                || state.content_export_job.is_some()
                || state.structured_export_job.is_some()
                || state.inventory_prepare.is_some()
                || state.inventory_export_job.is_some()
                || state.inventory_write.is_some()
                || state.inventory_dialog_open,
        )
        .on_press_tx(export_csv)
        .build(k)
        .key("export-csv")
}

fn details_toggle(k: &Kit, state: &State) -> El {
    IconButton::new(&DETAILS_PANEL)
        .variant(IconButtonVariant::GhostMuted)
        .label(if state.details_open {
            "Hide page details"
        } else {
            "Show page details"
        })
        .help(if state.details_open {
            "Hide page details"
        } else {
            "Show page details"
        })
        .expanded(state.details_open)
        .on_press(|state: &mut State| state.details_open = !state.details_open)
        .build(k)
        .key("details-toggle")
}

fn content_context(state: &State) -> Vec<String> {
    let run = state.run.as_ref();
    vec![
        run.map(|run| run.seed.clone()).unwrap_or_default(),
        run.map(|run| run.started_utc.clone()).unwrap_or_default(),
        run.map(|run| run.rendering.label())
            .unwrap_or("HTML")
            .into(),
        content::POLICY_VERSION.to_string(),
        content_status_detail(state),
    ]
}

#[derive(Clone)]
struct ContentExportSource {
    analysis: Arc<ContentAnalysis>,
    subview: DuplicateSubview,
    rows: Vec<ContentRowRef>,
    context: Vec<String>,
    slug: &'static str,
}

fn content_export_source(state: &State) -> Option<ContentExportSource> {
    let analysis = state.content_analysis.clone()?;
    let rows = state
        .content_visible
        .iter()
        .filter_map(|index| state.content_rows.get(*index).copied())
        .collect::<Vec<_>>();
    if rows.is_empty() {
        return None;
    }
    let slug = match state.duplicate_subview {
        DuplicateSubview::SameText => "duplicate-same-text",
        DuplicateSubview::Similar => "duplicate-similar",
        DuplicateSubview::NotCompared => "duplicate-not-compared",
    };
    Some(ContentExportSource {
        analysis,
        subview: state.duplicate_subview,
        rows,
        context: content_context(state),
        slug,
    })
}

fn push_export_row(
    rows: &mut Vec<Vec<String>>,
    row: Vec<String>,
    used: &mut usize,
    max_bytes: usize,
) -> bool {
    let cost = row
        .iter()
        .map(|field| field.len().saturating_mul(2).saturating_add(32))
        .sum::<usize>();
    let Some(next) = used.checked_add(cost) else {
        return false;
    };
    if next > max_bytes {
        return false;
    }
    *used = next;
    rows.push(row);
    true
}

fn content_export_rows(
    source: &ContentExportSource,
    cancel: &AtomicBool,
) -> Option<(Vec<String>, Vec<Vec<String>>)> {
    content_export_rows_with_limit(source, cancel, usize::MAX)
}

fn content_export_rows_with_limit(
    source: &ContentExportSource,
    cancel: &AtomicBool,
    max_bytes: usize,
) -> Option<(Vec<String>, Vec<Vec<String>>)> {
    let mut used = 0_usize;
    let analysis = &source.analysis;
    let context = &source.context;
    match source.subview {
        DuplicateSubview::SameText => {
            let headers = vec![
                "GROUP ID",
                "REPRESENTATIVE URL",
                "MEMBER URL",
                "GROUP SIZE",
                "SELECTED TEXT CHARS",
                "CAPTURE",
                "SCOPE",
                "NORMALIZED HASH",
                "NORMALIZATION POLICY",
                "CRAWL SEED",
                "RUN STARTED UTC",
                "CAPTURE MODE",
                "COMPARISON STATUS",
            ]
            .into_iter()
            .map(str::to_string)
            .collect::<Vec<_>>();
            let mut rows = Vec::new();
            for row in &source.rows {
                if cancel.load(Ordering::Relaxed) {
                    return None;
                }
                let ContentRowRef::Group(index) = row else {
                    continue;
                };
                let Some(group) = analysis.groups.get(*index) else {
                    continue;
                };
                for member in &group.members {
                    if cancel.load(Ordering::Relaxed) {
                        return None;
                    }
                    if !push_export_row(
                        &mut rows,
                        vec![
                            group.id.clone(),
                            group.representative.clone(),
                            member.url.clone(),
                            group.members.len().to_string(),
                            member.normalized_chars.to_string(),
                            member.stage.label().to_string(),
                            member
                                .scope
                                .map_or("", content::ContentScope::label)
                                .to_string(),
                            group.hash_hex.clone(),
                            format!("v{}", group.policy_version),
                            context[0].clone(),
                            context[1].clone(),
                            context[2].clone(),
                            context[4].clone(),
                        ],
                        &mut used,
                        max_bytes,
                    ) {
                        return None;
                    };
                }
            }
            Some((headers, rows))
        }
        DuplicateSubview::Similar => {
            let headers = vec![
                "PAIR ID",
                "LEFT URL",
                "RIGHT URL",
                "VERIFIED OVERLAP",
                "LEFT GROUP",
                "RIGHT GROUP",
                "LEFT MEMBERS",
                "RIGHT MEMBERS",
                "LEFT CAPTURE",
                "RIGHT CAPTURE",
                "LEFT SCOPE",
                "RIGHT SCOPE",
                "LEFT TOKENS",
                "RIGHT TOKENS",
                "NORMALIZATION POLICY",
                "CRAWL SEED",
                "RUN STARTED UTC",
                "CAPTURE MODE",
                "COMPARISON STATUS",
            ]
            .into_iter()
            .map(str::to_string)
            .collect::<Vec<_>>();
            let mut rows = Vec::new();
            for row in &source.rows {
                if cancel.load(Ordering::Relaxed) {
                    return None;
                }
                let ContentRowRef::Pair(index) = row else {
                    continue;
                };
                let Some(pair) = analysis.pairs.get(*index) else {
                    continue;
                };
                if !push_export_row(
                    &mut rows,
                    vec![
                        pair.id.clone(),
                        pair.left.clone(),
                        pair.right.clone(),
                        format!("{:.6}", pair.score),
                        pair.left_group.clone(),
                        pair.right_group.clone(),
                        pair.left_members.to_string(),
                        pair.right_members.to_string(),
                        pair.left_stage.label().to_string(),
                        pair.right_stage.label().to_string(),
                        pair.left_scope
                            .map_or("", content::ContentScope::label)
                            .to_string(),
                        pair.right_scope
                            .map_or("", content::ContentScope::label)
                            .to_string(),
                        pair.left_tokens.to_string(),
                        pair.right_tokens.to_string(),
                        context[3].clone(),
                        context[0].clone(),
                        context[1].clone(),
                        context[2].clone(),
                        context[4].clone(),
                    ],
                    &mut used,
                    max_bytes,
                ) {
                    return None;
                };
            }
            Some((headers, rows))
        }
        DuplicateSubview::NotCompared => {
            let headers = vec![
                "URL",
                "CAPTURE",
                "SCOPE",
                "EXACT ELIGIBLE",
                "NEAR INPUT STATE",
                "ANALYSIS STATE",
                "REASON",
                "NORMALIZATION POLICY",
                "CRAWL SEED",
                "RUN STARTED UTC",
                "CAPTURE MODE",
                "COMPARISON STATUS",
            ]
            .into_iter()
            .map(str::to_string)
            .collect::<Vec<_>>();
            let mut rows = Vec::new();
            for row in &source.rows {
                if cancel.load(Ordering::Relaxed) {
                    return None;
                }
                let ContentRowRef::NotCompared(index) = row else {
                    continue;
                };
                let Some(item) = analysis.not_compared.get(*index) else {
                    continue;
                };
                if !push_export_row(
                    &mut rows,
                    vec![
                        item.url.clone(),
                        item.stage.label().to_string(),
                        item.scope
                            .map_or("", content::ContentScope::label)
                            .to_string(),
                        if item.exact_eligible { "yes" } else { "no" }.to_string(),
                        item.near_state.label().to_string(),
                        item.analysis_state.label().to_string(),
                        item.reason.clone(),
                        context[3].clone(),
                        context[0].clone(),
                        context[1].clone(),
                        context[2].clone(),
                        context[4].clone(),
                    ],
                    &mut used,
                    max_bytes,
                ) {
                    return None;
                };
            }
            Some((headers, rows))
        }
    }
}

#[cfg_attr(not(test), allow(dead_code))]
fn content_export(state: &State) -> (Vec<String>, Vec<Vec<String>>, &'static str, &'static str) {
    let Some(source) = content_export_source(state) else {
        return (
            Vec::new(),
            Vec::new(),
            "Duplicate content",
            "duplicate-content",
        );
    };
    let (headers, rows) = content_export_rows(&source, &AtomicBool::new(false)).unwrap_or_default();
    let title = match source.subview {
        DuplicateSubview::SameText => "Same normalized text",
        DuplicateSubview::Similar => "Similar content pairs",
        DuplicateSubview::NotCompared => "Not compared content",
    };
    (headers, rows, title, source.slug)
}

struct ContentExportJob {
    rx: mpsc::Receiver<PreparedContentExport>,
    cancel: Arc<AtomicBool>,
    generation: u64,
}

struct PreparedContentExport {
    csv: String,
    row_count: usize,
    scope: String,
    slug: &'static str,
}

fn content_export_cost(len: usize) -> usize {
    len.saturating_mul(2).saturating_add(64)
}

fn estimate_content_export_bytes(source: &ContentExportSource) -> usize {
    let analysis = &source.analysis;
    let context = &source.context;
    let context_cost = context
        .iter()
        .map(|value| content_export_cost(value.len()))
        .sum::<usize>();
    let mut rows_cost = 0_usize;
    match source.subview {
        DuplicateSubview::SameText => {
            for row in &source.rows {
                let ContentRowRef::Group(index) = row else {
                    continue;
                };
                let Some(group) = analysis.groups.get(*index) else {
                    continue;
                };
                for member in &group.members {
                    rows_cost = rows_cost.saturating_add(
                        content_export_cost(group.id.len())
                            .saturating_add(content_export_cost(group.representative.len()))
                            .saturating_add(content_export_cost(member.url.len()))
                            .saturating_add(content_export_cost(8))
                            .saturating_add(content_export_cost(8))
                            .saturating_add(content_export_cost(member.stage.label().len()))
                            .saturating_add(content_export_cost(
                                member.scope.map_or("", content::ContentScope::label).len(),
                            ))
                            .saturating_add(content_export_cost(group.hash_hex.len()))
                            .saturating_add(content_export_cost(8))
                            .saturating_add(context_cost),
                    );
                }
            }
        }
        DuplicateSubview::Similar => {
            for row in &source.rows {
                let ContentRowRef::Pair(index) = row else {
                    continue;
                };
                let Some(pair) = analysis.pairs.get(*index) else {
                    continue;
                };
                rows_cost = rows_cost.saturating_add(
                    content_export_cost(pair.id.len())
                        .saturating_add(content_export_cost(pair.left.len()))
                        .saturating_add(content_export_cost(pair.right.len()))
                        .saturating_add(content_export_cost(12))
                        .saturating_add(content_export_cost(pair.left_group.len()))
                        .saturating_add(content_export_cost(pair.right_group.len()))
                        .saturating_add(content_export_cost(8).saturating_mul(4))
                        .saturating_add(content_export_cost(
                            pair.left_scope
                                .map_or("", content::ContentScope::label)
                                .len(),
                        ))
                        .saturating_add(content_export_cost(
                            pair.right_scope
                                .map_or("", content::ContentScope::label)
                                .len(),
                        ))
                        .saturating_add(content_export_cost(8).saturating_mul(2))
                        .saturating_add(context_cost)
                        .saturating_add(context_cost),
                );
            }
        }
        DuplicateSubview::NotCompared => {
            for row in &source.rows {
                let ContentRowRef::NotCompared(index) = row else {
                    continue;
                };
                let Some(item) = analysis.not_compared.get(*index) else {
                    continue;
                };
                rows_cost = rows_cost.saturating_add(
                    content_export_cost(item.url.len())
                        .saturating_add(content_export_cost(item.stage.label().len()))
                        .saturating_add(content_export_cost(
                            item.scope.map_or("", content::ContentScope::label).len(),
                        ))
                        .saturating_add(content_export_cost(4))
                        .saturating_add(content_export_cost(item.near_state.label().len()))
                        .saturating_add(content_export_cost(item.analysis_state.label().len()))
                        .saturating_add(content_export_cost(item.reason.len()))
                        .saturating_add(content_export_cost(8))
                        .saturating_add(context_cost)
                        .saturating_add(context_cost),
                );
            }
        }
    }
    // Row vectors, headers, and the second complete CSV copy are all retained together.
    rows_cost.saturating_mul(2).saturating_add(4096)
}

fn start_content_export(state: &mut State) -> bool {
    if export_lifecycle_busy(state) {
        state.export_notice = Some(Err(
            "Another export is already being prepared or written.".into()
        ));
        return false;
    }
    let Some(source) = content_export_source(state) else {
        return false;
    };
    let estimate = estimate_content_export_bytes(&source);
    if source.analysis.retained_bytes.saturating_add(estimate) > content::CONTENT_MEMORY_BUDGET {
        state.export_notice = Some(Err(
            "This export would exceed the content-analysis memory budget; narrow the visible scope first."
                .into(),
        ));
        return false;
    }
    let generation = state.content_generation;
    let cancel = Arc::new(AtomicBool::new(false));
    let worker_cancel = cancel.clone();
    let (tx, rx) = mpsc::channel();
    let waker = state.waker.clone();
    state.content_export_job = Some(ContentExportJob {
        rx,
        cancel,
        generation,
    });
    state.export_notice = Some(Ok(format!(
        "Preparing duplicate-content CSV · {} visible rows…",
        source.rows.len()
    )));
    std::thread::spawn(move || {
        let remaining =
            content::CONTENT_MEMORY_BUDGET.saturating_sub(source.analysis.retained_bytes);
        if let Some((headers, rows)) =
            content_export_rows_with_limit(&source, &worker_cancel, remaining)
        {
            if worker_cancel.load(Ordering::Relaxed) {
                return;
            }
            let header_refs = headers.iter().map(String::as_str).collect::<Vec<_>>();
            if let Some(csv) =
                calmtoad::export::to_csv_cancellable(&header_refs, &rows, &worker_cancel)
            {
                let kind = match source.subview {
                    DuplicateSubview::SameText => "same-text member",
                    DuplicateSubview::Similar => "similar pair",
                    DuplicateSubview::NotCompared => "not-compared URL",
                };
                let _ = tx.send(PreparedContentExport {
                    csv,
                    row_count: rows.len(),
                    scope: format!(
                        "{} {kind} rows · {}",
                        rows.len(),
                        content_status_detail_from(&source.context)
                    ),
                    slug: source.slug,
                });
            }
        }
        if let Some(wake) = &waker {
            wake();
        }
    });
    true
}

fn poll_content_export(state: &mut State, tx: &mut Tx) -> bool {
    let Some(job) = state.content_export_job.take() else {
        return false;
    };
    match job.rx.try_recv() {
        Ok(prepared) => {
            if job.generation != state.content_generation {
                return false;
            }
            save_prepared_csv(
                state,
                tx,
                prepared.csv,
                prepared.row_count,
                prepared.scope,
                prepared.slug,
                true,
                "content",
                None,
            );
            true
        }
        Err(mpsc::TryRecvError::Empty) => {
            state.content_export_job = Some(job);
            false
        }
        Err(mpsc::TryRecvError::Disconnected) => {
            state.export_notice = Some(Err(
                "Duplicate-content CSV preparation stopped without a result.".into(),
            ));
            true
        }
    }
}

fn content_status_detail_from(context: &[String]) -> String {
    context.get(4).cloned().unwrap_or_default()
}

#[derive(Clone)]
enum StructuredExportRow {
    Page {
        url: String,
        report: Arc<structured_data::PageReport>,
    },
    Block {
        url: String,
        report: Arc<structured_data::PageReport>,
        block: usize,
    },
}

#[derive(Clone)]
struct StructuredExportSource {
    subview: StructuredView,
    rows: Vec<StructuredExportRow>,
    context: Vec<String>,
    slug: &'static str,
    retained_bytes: usize,
}

fn structured_context(state: &State) -> Vec<String> {
    let run = state.run.as_ref();
    let mut status = format!("{} · {}", state.phase.label(), state.message);
    if let Some(reason) = &state.structured_index_limited {
        status.push_str(" · ");
        status.push_str(reason);
    }
    vec![
        run.map(|run| run.seed.clone()).unwrap_or_default(),
        run.map(|run| run.started_utc.clone()).unwrap_or_default(),
        run.map(|run| run.rendering.label())
            .unwrap_or("HTML")
            .into(),
        status,
    ]
}

fn structured_export_source(state: &State) -> Option<StructuredExportSource> {
    let context = structured_context(state);
    let (subview, rows, slug): (StructuredView, Vec<StructuredExportRow>, &'static str) =
        match state.structured_subview {
            StructuredView::Pages => {
                let rows = state
                    .structured_pages_visible
                    .iter()
                    .filter_map(|index| state.pages.get(*index))
                    .map(|page| StructuredExportRow::Page {
                        url: page.url.clone(),
                        report: page.structured.clone(),
                    })
                    .collect::<Vec<_>>();
                (StructuredView::Pages, rows, "structured-data-pages")
            }
            StructuredView::Blocks => {
                let rows = state
                    .structured_block_visible
                    .iter()
                    .filter_map(|index| state.structured_blocks.get(*index).copied())
                    .filter_map(|row| {
                        let page = state.pages.get(row.page)?;
                        Some(StructuredExportRow::Block {
                            url: page.url.clone(),
                            report: page.structured.clone(),
                            block: row.block,
                        })
                    })
                    .collect::<Vec<_>>();
                (StructuredView::Blocks, rows, "structured-data-blocks")
            }
        };
    if rows.is_empty() {
        return None;
    }
    let mut unique = HashMap::<usize, usize>::new();
    for row in &rows {
        let report = match row {
            StructuredExportRow::Page { report, .. }
            | StructuredExportRow::Block { report, .. } => report,
        };
        unique.insert(Arc::as_ptr(report) as usize, report.retained_bytes);
    }
    let retained_bytes = unique.values().copied().sum();
    Some(StructuredExportSource {
        subview,
        rows,
        context,
        slug,
        retained_bytes,
    })
}

fn structured_export_pages_json(report: &structured_data::PageReport) -> (String, String, String) {
    let types = report.iter_types().cloned().collect::<Vec<_>>();
    let ids = report.iter_ids().cloned().collect::<Vec<_>>();
    let duplicates = report
        .blocks
        .iter()
        .flat_map(|block| {
            block.duplicates.iter().map(move |duplicate| {
                serde_json::json!({
                    "block": block.ordinal,
                    "key": duplicate.key.as_ref(),
                    "path": duplicate.path.as_ref(),
                    "truncated": duplicate.key_truncated || duplicate.path_truncated,
                })
            })
        })
        .collect::<Vec<_>>();
    (
        structured_data::types_json(&types),
        structured_data::ids_json(&ids),
        serde_json::Value::Array(duplicates).to_string(),
    )
}

fn structured_export_rows(
    source: &StructuredExportSource,
    cancel: &AtomicBool,
    max_bytes: usize,
) -> Result<(Vec<&'static str>, Vec<Vec<String>>), String> {
    let context = &source.context;
    let mut used = 0_usize;
    match source.subview {
        StructuredView::Pages => {
            let headers = vec![
                "URL",
                "CAPTURE STAGE",
                "CAPTURE COMPLETENESS",
                "CAPTURE REASON",
                "BLOCKS OBSERVED",
                "BLOCKS INSPECTED",
                "BLOCKS RETAINED",
                "BLOCKS SKIPPED",
                "SYNTAX FINDINGS",
                "OBSERVED SYNTAX PROBLEMS",
                "DUPLICATE KEY BLOCKS",
                "LITERAL TYPES COUNT",
                "LITERAL TYPES",
                "LITERAL IDS",
                "DUPLICATE KEYS",
                "INVENTORY STATE",
                "INSPECTION COVERAGE",
                "INSPECTION REASON",
                "LIMITATIONS",
                "CRAWL SEED",
                "RUN STARTED UTC",
                "CAPTURE MODE",
                "STRUCTURED-DATA STATUS",
            ];
            let mut rows = Vec::new();
            for row in &source.rows {
                if cancel.load(Ordering::Relaxed) {
                    return Err(String::new());
                }
                let StructuredExportRow::Page { url, report } = row else {
                    continue;
                };
                let (types, ids, duplicates) = structured_export_pages_json(report);
                let limitations = report
                    .limitations
                    .iter()
                    .map(|item| item.as_ref())
                    .collect::<Vec<_>>();
                if !push_export_row(
                    &mut rows,
                    vec![
                        url.clone(),
                        report.stage.label().to_string(),
                        report.capture.label().to_string(),
                        report.capture_reason.to_string(),
                        report.blocks_observed_label(),
                        report.blocks_inspected.to_string(),
                        report.blocks_retained.to_string(),
                        report.blocks_skipped.to_string(),
                        report.confirmed_findings().to_string(),
                        report.observed_syntax_problems().to_string(),
                        report.duplicate_blocks().to_string(),
                        report.literal_types_retained.to_string(),
                        types,
                        ids,
                        duplicates,
                        report
                            .blocks
                            .iter()
                            .map(|block| block.inventory.label())
                            .collect::<Vec<_>>()
                            .join(" · "),
                        report.inspection.label().to_string(),
                        report.inspection_reason.to_string(),
                        serde_json::Value::Array(
                            limitations
                                .into_iter()
                                .map(|item| serde_json::Value::String(item.to_string()))
                                .collect(),
                        )
                        .to_string(),
                        context[0].clone(),
                        context[1].clone(),
                        context[2].clone(),
                        context[3].clone(),
                    ],
                    &mut used,
                    max_bytes,
                ) {
                    return Err("This structured-data export exceeds its reserved projection/encoding allowance; narrow the visible scope first.".into());
                }
            }
            Ok((headers, rows))
        }
        StructuredView::Blocks => {
            let headers = vec![
                "URL",
                "BLOCK ORDINAL",
                "SCRIPT ID",
                "DECLARED TYPE",
                "SRC",
                "CAPTURE STAGE",
                "CAPTURE COMPLETENESS",
                "SYNTAX OUTCOME",
                "ERROR CATEGORY",
                "ERROR MESSAGE",
                "LINE",
                "COLUMN",
                "ROOT SHAPE",
                "INVENTORY STATE",
                "LITERAL TYPES",
                "LITERAL IDS",
                "DUPLICATE KEYS",
                "DUPLICATE COUNT",
                "DUPLICATES TRUNCATED",
                "RAW RETAINED",
                "RAW BYTES",
                "LIMITATIONS",
                "SCRIPT ID TRUNCATED",
                "DECLARED TYPE TRUNCATED",
                "SRC TRUNCATED",
                "CRAWL SEED",
                "RUN STARTED UTC",
                "CAPTURE MODE",
                "STRUCTURED-DATA STATUS",
            ];
            let mut rows = Vec::new();
            for row in &source.rows {
                if cancel.load(Ordering::Relaxed) {
                    return Err(String::new());
                }
                let StructuredExportRow::Block { url, report, block } = row else {
                    continue;
                };
                let Some(block) = report.blocks.get(*block) else {
                    continue;
                };
                let limitations = block
                    .limitations
                    .iter()
                    .map(|item| item.as_ref())
                    .collect::<Vec<_>>();
                if !push_export_row(
                    &mut rows,
                    vec![
                        url.clone(),
                        block.ordinal.to_string(),
                        block.script_id.to_string(),
                        block.declared_type.to_string(),
                        block.src.to_string(),
                        report.stage.label().to_string(),
                        report.capture.label().to_string(),
                        block.syntax.label().to_string(),
                        block
                            .error
                            .as_ref()
                            .map_or("", |error| error.category.label())
                            .to_string(),
                        block
                            .error
                            .as_ref()
                            .map_or("", |error| error.message.as_ref())
                            .to_string(),
                        block
                            .error
                            .as_ref()
                            .map_or(String::new(), |error| error.line.to_string()),
                        block
                            .error
                            .as_ref()
                            .map_or(String::new(), |error| error.column.to_string()),
                        block.root.label().to_string(),
                        block.inventory.label().to_string(),
                        structured_data::types_json(&block.types),
                        structured_data::ids_json(&block.ids),
                        structured_data::duplicates_json(&block.duplicates),
                        block.duplicate_count.to_string(),
                        if block.duplicates_truncated {
                            "yes"
                        } else {
                            "no"
                        }
                        .to_string(),
                        if block.raw_retained { "yes" } else { "no" }.to_string(),
                        block.raw_bytes.to_string(),
                        serde_json::Value::Array(
                            limitations
                                .into_iter()
                                .map(|item| serde_json::Value::String(item.to_string()))
                                .collect(),
                        )
                        .to_string(),
                        if block.script_id_truncated {
                            "yes"
                        } else {
                            "no"
                        }
                        .to_string(),
                        if block.declared_type_truncated {
                            "yes"
                        } else {
                            "no"
                        }
                        .to_string(),
                        if block.src_truncated { "yes" } else { "no" }.to_string(),
                        context[0].clone(),
                        context[1].clone(),
                        context[2].clone(),
                        context[3].clone(),
                    ],
                    &mut used,
                    max_bytes,
                ) {
                    return Err("This structured-data export exceeds its reserved projection/encoding allowance; narrow the visible scope first.".into());
                }
            }
            Ok((headers, rows))
        }
    }
}

/// Conservative JSON string size, including the six-byte `\u00XX` form serde_json uses for
/// control characters (for example a decoded NUL retained in `@type`).
fn json_escaped_len(value: &str) -> usize {
    value
        .chars()
        .map(|ch| match ch {
            '"' | '\\' => 2,
            ch if (ch as u32) < 0x20 => 6,
            ch => ch.len_utf8(),
        })
        .sum()
}

/// Cost of one emitted inventory-state label. The Pages projection joins every per-block
/// label with `" · "`; charging the separator for each label (including the last one) keeps the
/// estimate conservative. The Blocks projection emits a single label and gets the same small
/// delimiter allowance for free.
fn inventory_state_label_cost(label: &str) -> usize {
    label.len().saturating_add(" · ".len())
}

fn estimate_structured_export_bytes(source: &StructuredExportSource) -> usize {
    // Every output row copies all four context strings, so account for a context copy per row
    // rather than once for the whole export. Count the retained literal/path/limitation bytes
    // that are actually projected, not the raw JSON evidence that is never exported. The
    // per-block inventory-state label is a dynamic field, so charge each emitted label and its
    // join delimiter explicitly; the remaining emitted fields are short static labels or bounded
    // counters covered by the per-row allowance below.
    let context_cost = source
        .context
        .iter()
        .map(|value| value.len().saturating_mul(2).saturating_add(64))
        .sum::<usize>();
    let literals = |types: usize, ids: usize, duplicates: usize| {
        types
            .saturating_add(ids)
            .saturating_add(duplicates)
            .saturating_mul(64)
    };
    let row_cost = source
        .rows
        .iter()
        .map(|row| {
            let fields = match row {
                StructuredExportRow::Page { url, report } => {
                    let types = report
                        .iter_types()
                        .map(|item| json_escaped_len(&item.value) + json_escaped_len(&item.path))
                        .sum::<usize>();
                    let ids = report
                        .iter_ids()
                        .map(|item| json_escaped_len(&item.value) + json_escaped_len(&item.path))
                        .sum::<usize>();
                    let duplicates = report
                        .iter_duplicates()
                        .map(|(_, item)| json_escaped_len(&item.key) + json_escaped_len(&item.path))
                        .sum::<usize>();
                    let inventory = report
                        .blocks
                        .iter()
                        .map(|block| inventory_state_label_cost(block.inventory.label()))
                        .sum::<usize>();
                    url.len()
                        .saturating_mul(2)
                        .saturating_add(report.capture_reason.len().saturating_mul(2))
                        .saturating_add(report.inspection_reason.len().saturating_mul(2))
                        .saturating_add(
                            report
                                .limitations
                                .iter()
                                .map(|item| json_escaped_len(item).saturating_add(8))
                                .sum::<usize>(),
                        )
                        .saturating_add(types)
                        .saturating_add(ids)
                        .saturating_add(duplicates)
                        .saturating_add(inventory)
                        .saturating_add(literals(
                            report.literal_types_retained,
                            report.literal_ids_retained,
                            report
                                .blocks
                                .iter()
                                .map(|block| block.duplicates.len())
                                .sum(),
                        ))
                        .saturating_add(64)
                }
                StructuredExportRow::Block { url, report, block } => {
                    let block = report.blocks.get(*block);
                    let types = block.map_or(0, |block| {
                        block
                            .types
                            .iter()
                            .map(|item| {
                                json_escaped_len(&item.value) + json_escaped_len(&item.path)
                            })
                            .sum::<usize>()
                    });
                    let ids = block.map_or(0, |block| {
                        block
                            .ids
                            .iter()
                            .map(|item| {
                                json_escaped_len(&item.value) + json_escaped_len(&item.path)
                            })
                            .sum::<usize>()
                    });
                    let duplicates = block.map_or(0, |block| {
                        block
                            .duplicates
                            .iter()
                            .map(|item| json_escaped_len(&item.key) + json_escaped_len(&item.path))
                            .sum::<usize>()
                    });
                    let inventory = block.map_or(0, |block| {
                        inventory_state_label_cost(block.inventory.label())
                    });
                    url.len()
                        .saturating_mul(2)
                        .saturating_add(
                            block.map_or(0, |block| block.script_id.len().saturating_mul(2)),
                        )
                        .saturating_add(
                            block.map_or(0, |block| block.declared_type.len().saturating_mul(2)),
                        )
                        .saturating_add(block.map_or(0, |block| block.src.len().saturating_mul(2)))
                        .saturating_add(
                            block
                                .and_then(|block| block.error.as_ref())
                                .map_or(0, |error| error.message.len().saturating_mul(2)),
                        )
                        .saturating_add(block.map_or(0, |block| {
                            block
                                .limitations
                                .iter()
                                .map(|item| json_escaped_len(item).saturating_add(8))
                                .sum::<usize>()
                        }))
                        .saturating_add(types)
                        .saturating_add(ids)
                        .saturating_add(duplicates)
                        .saturating_add(inventory)
                        .saturating_add(literals(
                            block.map_or(0, |block| block.types.len()),
                            block.map_or(0, |block| block.ids.len()),
                            block.map_or(0, |block| block.duplicates.len()),
                        ))
                        .saturating_add(64)
                }
            };
            fields.saturating_add(context_cost)
        })
        .sum::<usize>();
    // Projection cells, escaped CSV and the encoded String can coexist; keep a conservative
    // factor rather than a single-pass estimate.
    row_cost.saturating_mul(3).saturating_add(8_192)
}

fn accessibility_export_context(state: &State) -> Vec<String> {
    let run = state.run.as_ref();
    vec![
        run.map(|run| run.seed.clone()).unwrap_or_default(),
        run.map(|run| run.started_utc.clone()).unwrap_or_default(),
        run.map(|run| run.rendering.label())
            .unwrap_or("HTML")
            .to_string(),
    ]
}

fn accessibility_export_source(state: &State) -> Option<AccessibilityExportSource> {
    let view = state.accessibility_view;
    let pages = state
        .pages
        .iter()
        .map(|page| (page.url.clone(), page.accessibility.clone()))
        .collect::<Vec<_>>();
    let (pages_visible, rules, slug) = match view {
        AccessibilityView::Pages => (
            state.accessibility_pages_visible.clone(),
            Vec::new(),
            "accessibility-pages",
        ),
        AccessibilityView::Rules => (
            Vec::new(),
            state
                .accessibility_rule_visible
                .iter()
                .filter_map(|index| state.accessibility_rule_rows.get(*index).cloned())
                .collect::<Vec<_>>(),
            "accessibility-rules",
        ),
    };
    if (view == AccessibilityView::Pages && pages_visible.is_empty())
        || (view == AccessibilityView::Rules && rules.is_empty())
    {
        return None;
    }
    Some(AccessibilityExportSource {
        view,
        pages,
        pages_visible,
        rules,
        context: accessibility_export_context(state),
        slug,
    })
}

const ACCESSIBILITY_COVERAGE_HEADERS: &[&str] = &[
    "URL",
    "EXECUTION",
    "REASON",
    "ENGINE",
    "PROFILE",
    "VIEWPORT",
    "BROWSER",
    "SCANNED UTC",
    "VIOLATION OCCURRENCES",
    "NEEDS REVIEW OCCURRENCES",
    "MAX IMPACT",
    "RULES RETAINED",
    "SELECTED RULES",
    "PREFLIGHT ELEMENTS",
    "ELEMENT LIMIT",
    "RULES REPORTED",
    "NODES RETAINED",
    "NODES REPORTED",
    "PAYLOAD BYTES",
    "PAYLOAD LIMITED",
    "COVERAGE LIMITED",
    "ZERO-VIOLATION ALL CLEAR",
    "SCOPE",
    "CRAWL SEED",
    "RUN STARTED UTC",
    "CAPTURE MODE",
    "RETURNED RULES",
    "RETURNED RULES TRUNCATED",
];

const ACCESSIBILITY_OCCURRENCE_HEADERS: &[&str] = &[
    "URL",
    "RULE ID",
    "OUTCOME",
    "TITLE",
    "IMPACT",
    "HELP URL",
    "ORDINAL",
    "TARGET",
    "TARGET TRUNCATED",
    "ELEMENT HTML",
    "HTML TRUNCATED",
    "FAILURE SUMMARY",
    "FAILURE TRUNCATED",
    "RULE NODES REPORTED",
    "RULE NODES TRUNCATED",
    "ENGINE",
    "PROFILE",
    "VIEWPORT",
    "SCOPE",
    "CRAWL SEED",
    "RUN STARTED UTC",
    "CAPTURE MODE",
    "RULE FIELDS TRUNCATED",
    "RULE TAGS TRUNCATED",
    "PAGE EXECUTION",
    "PAGE REASON",
    "PAGE COVERAGE LIMITED",
    "PAGE RULES TRUNCATED",
    "PAGE NODES TRUNCATED",
    "PAGE BUDGET LIMITED",
    "PAGE RUN LIMITED",
    "PAGE PAYLOAD LIMITED",
    "PAGE COVERAGE NOTES",
];

fn accessibility_page_fields(
    url: &str,
    report: &accessibility::Report,
    context: &[String],
) -> Vec<String> {
    let scan = &report.scan;
    vec![
        url.to_string(),
        report.state().label().to_string(),
        scan.reason.clone(),
        scan.engine_version.clone(),
        scan.profile.clone(),
        scan.viewport.label(),
        scan.browser.clone(),
        if scan.scanned_at == 0 {
            String::new()
        } else {
            inventory::format_utc(scan.scanned_at)
        },
        report.violation_occurrences().to_string(),
        report.needs_review_occurrences().to_string(),
        report.max_impact().label().to_string(),
        scan.coverage.rules_retained.to_string(),
        format!(
            "{}{}",
            scan.selected_rules.len(),
            if scan.selected_rules_truncated {
                " (truncated)"
            } else {
                ""
            }
        ),
        scan.preflight_elements
            .map(|count| count.to_string())
            .unwrap_or_default(),
        scan.coverage.elements_limit.to_string(),
        scan.coverage
            .rules_reported
            .map(|count| count.to_string())
            .unwrap_or_default(),
        scan.coverage.nodes_retained.to_string(),
        scan.coverage
            .nodes_reported
            .map(|count| count.to_string())
            .unwrap_or_default(),
        scan.coverage.payload_bytes.to_string(),
        yes_no(scan.coverage.payload_limited),
        yes_no(report.has_coverage_gap()),
        yes_no(report.zero_violation_all_clear()),
        accessibility::SCOPE_NOTE.to_string(),
        context.first().cloned().unwrap_or_default(),
        context.get(1).cloned().unwrap_or_default(),
        context.get(2).cloned().unwrap_or_default(),
        scan.returned_rules.len().to_string(),
        yes_no(scan.returned_rules_truncated),
    ]
}

/// A budget-limited rule keeps no node row, so its known affected pages become explicit
/// page-level summary rows. If attribution is unavailable, keep one blank-URL row rather than
/// silently dropping the group from the export.
fn accessibility_summary_rows<'a>(
    rule: &'a AccessibilityRuleRow,
    pages: &'a [(String, Arc<accessibility::Report>)],
) -> Vec<(&'a str, Option<&'a accessibility::Report>)> {
    if rule.affected.is_empty() {
        return vec![("", None)];
    }
    rule.affected
        .iter()
        .map(|page| {
            pages
                .get(*page)
                .map(|(url, report)| (url.as_str(), Some(report.as_ref())))
                .unwrap_or(("", None))
        })
        .collect()
}

fn accessibility_occurrence_fields(
    url: &str,
    rule: &AccessibilityRuleRow,
    node: Option<&accessibility::NodeOccurrence>,
    report: Option<&accessibility::Report>,
    context: &[String],
) -> Vec<String> {
    let target = node
        .map(|node| serde_json::to_string(&node.target).unwrap_or_default())
        .unwrap_or_default();
    let scan = report.map(|report| &report.scan);
    vec![
        url.to_string(),
        rule.rule_id.clone(),
        rule.kind.label().to_string(),
        rule.title.clone(),
        rule.impact.label().to_string(),
        rule.help_url.clone(),
        node.map(|node| node.ordinal.to_string())
            .unwrap_or_default(),
        target,
        yes_no(node.is_some_and(|node| node.target_truncated)),
        node.map(|node| node.html.clone()).unwrap_or_default(),
        yes_no(node.is_some_and(|node| node.html_truncated)),
        node.map(|node| node.failure.clone()).unwrap_or_default(),
        yes_no(node.is_some_and(|node| node.failure_truncated)),
        rule.nodes_reported.to_string(),
        yes_no(rule.nodes_truncated),
        accessibility::ENGINE_VERSION.to_string(),
        accessibility::PROFILE_ID.to_string(),
        report
            .map(|report| report.scan.viewport.label())
            .unwrap_or_default(),
        accessibility::SCOPE_NOTE.to_string(),
        context.first().cloned().unwrap_or_default(),
        context.get(1).cloned().unwrap_or_default(),
        context.get(2).cloned().unwrap_or_default(),
        yes_no(rule.fields_truncated),
        yes_no(rule.tags_truncated),
        report
            .map(|report| report.state().label())
            .unwrap_or_default()
            .to_string(),
        scan.map(|scan| scan.reason.clone()).unwrap_or_default(),
        yes_no(report.is_some_and(accessibility::Report::has_coverage_gap)),
        yes_no(scan.is_some_and(|scan| scan.coverage.rules_truncated)),
        yes_no(scan.is_some_and(|scan| scan.coverage.nodes_truncated)),
        yes_no(scan.is_some_and(|scan| scan.coverage.budget_limited)),
        yes_no(scan.is_some_and(|scan| scan.coverage.run_limited)),
        yes_no(scan.is_some_and(|scan| scan.coverage.payload_limited)),
        scan.map(|scan| scan.coverage.notes.join("\n"))
            .unwrap_or_default(),
    ]
}

fn yes_no(value: bool) -> String {
    if value { "yes".into() } else { String::new() }
}

fn accessibility_row_cost(fields: &[String]) -> usize {
    fields
        .iter()
        .map(|value| accessibility::csv_field_len(value).saturating_add(8))
        .sum::<usize>()
        .saturating_add(32)
}

fn push_accessibility_export_row(
    rows: &mut Vec<Vec<String>>,
    row: Vec<String>,
    used: &mut usize,
    max_bytes: usize,
) -> bool {
    let cost = accessibility_row_cost(&row);
    let Some(next) = used.checked_add(cost) else {
        return false;
    };
    if next > max_bytes {
        return false;
    }
    *used = next;
    rows.push(row);
    true
}

fn estimate_accessibility_export_bytes(source: &AccessibilityExportSource) -> usize {
    let mut rows_cost = 0_usize;
    match source.view {
        AccessibilityView::Pages => {
            for index in &source.pages_visible {
                let Some((url, report)) = source.pages.get(*index) else {
                    continue;
                };
                rows_cost = rows_cost.saturating_add(accessibility_row_cost(
                    &accessibility_page_fields(url, report, &source.context),
                ));
            }
        }
        AccessibilityView::Rules => {
            for rule in &source.rules {
                if rule.occurrences.is_empty() {
                    for (url, report) in accessibility_summary_rows(rule, &source.pages) {
                        rows_cost = rows_cost.saturating_add(accessibility_row_cost(
                            &accessibility_occurrence_fields(
                                url,
                                rule,
                                None,
                                report,
                                &source.context,
                            ),
                        ));
                    }
                } else {
                    for (page, rule_index, node_index) in &rule.occurrences {
                        let Some((url, report)) = source.pages.get(*page) else {
                            continue;
                        };
                        let node = report
                            .scan
                            .rules
                            .get(*rule_index)
                            .and_then(|rule| rule.nodes.get(*node_index));
                        rows_cost = rows_cost.saturating_add(accessibility_row_cost(
                            &accessibility_occurrence_fields(
                                url,
                                rule,
                                node,
                                Some(report),
                                &source.context,
                            ),
                        ));
                    }
                }
            }
        }
    }
    let snapshot_cost = source
        .pages
        .iter()
        .map(|(url, _)| url.len().saturating_add(64))
        .sum::<usize>()
        .saturating_add(source.pages_visible.len().saturating_mul(8))
        .saturating_add(
            source
                .rules
                .iter()
                .map(|rule| {
                    256usize
                        .saturating_add(rule.key.len())
                        .saturating_add(rule.rule_id.len())
                        .saturating_add(rule.title.len())
                        .saturating_add(rule.help_url.len())
                        .saturating_add(rule.affected.len().saturating_mul(8))
                        .saturating_add(rule.occurrences.len().saturating_mul(24))
                })
                .sum::<usize>(),
        );
    snapshot_cost
        .saturating_add(rows_cost.saturating_mul(2))
        .saturating_add(4096)
}

fn accessibility_export_rows(
    source: &AccessibilityExportSource,
    max_bytes: usize,
    cancel: &AtomicBool,
) -> Option<(Vec<String>, Vec<Vec<String>>)> {
    let headers = match source.view {
        AccessibilityView::Pages => ACCESSIBILITY_COVERAGE_HEADERS,
        AccessibilityView::Rules => ACCESSIBILITY_OCCURRENCE_HEADERS,
    }
    .iter()
    .map(|header| (*header).to_string())
    .collect::<Vec<_>>();
    let mut used = 0_usize;
    let mut rows = Vec::new();
    match source.view {
        AccessibilityView::Pages => {
            for index in &source.pages_visible {
                if cancel.load(Ordering::Relaxed) {
                    return None;
                }
                let Some((url, report)) = source.pages.get(*index) else {
                    continue;
                };
                if !push_accessibility_export_row(
                    &mut rows,
                    accessibility_page_fields(url, report, &source.context),
                    &mut used,
                    max_bytes,
                ) {
                    return None;
                }
            }
        }
        AccessibilityView::Rules => {
            for rule in &source.rules {
                if cancel.load(Ordering::Relaxed) {
                    return None;
                }
                if rule.occurrences.is_empty() {
                    for (url, report) in accessibility_summary_rows(rule, &source.pages) {
                        if !push_accessibility_export_row(
                            &mut rows,
                            accessibility_occurrence_fields(
                                url,
                                rule,
                                None,
                                report,
                                &source.context,
                            ),
                            &mut used,
                            max_bytes,
                        ) {
                            return None;
                        }
                    }
                    continue;
                }
                for (page, rule_index, node_index) in &rule.occurrences {
                    if cancel.load(Ordering::Relaxed) {
                        return None;
                    }
                    let Some((url, report)) = source.pages.get(*page) else {
                        continue;
                    };
                    let node = report
                        .scan
                        .rules
                        .get(*rule_index)
                        .and_then(|rule| rule.nodes.get(*node_index));
                    if !push_accessibility_export_row(
                        &mut rows,
                        accessibility_occurrence_fields(
                            url,
                            rule,
                            node,
                            Some(report),
                            &source.context,
                        ),
                        &mut used,
                        max_bytes,
                    ) {
                        return None;
                    }
                }
            }
        }
    }
    Some((headers, rows))
}

fn start_accessibility_export(state: &mut State) -> bool {
    start_accessibility_export_with_gate(state, None)
}

fn start_accessibility_export_with_gate(state: &mut State, pause: Option<Arc<WorkerGate>>) -> bool {
    if export_lifecycle_busy(state) {
        state.export_notice = Some(Err(
            "Another export is already being prepared or written.".into()
        ));
        return false;
    }
    if state.accessibility_refresh.is_some() {
        state.export_notice = Some(Err(
            "The accessibility view is still refreshing; try Export again when it finishes.".into(),
        ));
        return false;
    }
    let Some(source) = accessibility_export_source(state) else {
        return false;
    };
    let estimate = estimate_accessibility_export_bytes(&source);
    if estimate > state.accessibility_budget.remaining()
        || !state.accessibility_budget.try_reserve(estimate, 0)
    {
        state.export_notice = Some(Err(
            "This export would exceed the 64 MiB accessibility evidence budget; narrow the visible scope first."
                .into(),
        ));
        return false;
    }
    let epoch = state.pages_epoch;
    let lease = AccessibilityLease::new(state.accessibility_budget.clone(), estimate);
    let worker_lease = lease.clone();
    let cancel = Arc::new(AtomicBool::new(false));
    let worker_cancel = cancel.clone();
    let (tx, rx) = mpsc::channel();
    let waker = state.waker.clone();
    let scope = match source.view {
        AccessibilityView::Pages => "visible accessibility page coverage",
        AccessibilityView::Rules => "visible accessibility rule occurrences",
    }
    .to_string();
    state.accessibility_export_job = Some(AccessibilityExportJob {
        rx,
        cancel,
        epoch,
        lease,
    });
    state.export_notice = Some(Ok(format!(
        "Preparing accessibility CSV · {} visible {}…",
        match source.view {
            AccessibilityView::Pages => source.pages_visible.len(),
            AccessibilityView::Rules => source.rules.len(),
        },
        match source.view {
            AccessibilityView::Pages => "pages",
            AccessibilityView::Rules => "rule groups",
        }
    )));
    std::thread::spawn(move || {
        let _worker_lease = worker_lease;
        if let Some(gate) = pause {
            gate.wait();
        }
        let prepared = accessibility_export_rows(&source, estimate, &worker_cancel).and_then(
            |(headers, rows)| {
                if worker_cancel.load(Ordering::Relaxed) {
                    return None;
                }
                let header_refs = headers.iter().map(String::as_str).collect::<Vec<_>>();
                let csv =
                    calmtoad::export::to_csv_cancellable(&header_refs, &rows, &worker_cancel)?;
                Some(PreparedAccessibilityExport {
                    csv,
                    row_count: rows.len(),
                    scope: scope.clone(),
                    slug: source.slug,
                })
            },
        );
        let _ = tx.send(match prepared {
            Some(prepared) => Ok(prepared),
            None if worker_cancel.load(Ordering::Relaxed) => Err(String::new()),
            None => Err(
                "Accessibility CSV preparation exceeded its reserved estimate; narrow the visible scope first."
                    .into(),
            ),
        });
        if let Some(wake) = &waker {
            wake();
        }
    });
    true
}

fn poll_accessibility_export(state: &mut State, tx: &mut Tx) -> bool {
    let Some(job) = state.accessibility_export_job.take() else {
        return false;
    };
    match job.rx.try_recv() {
        Ok(Ok(prepared)) => {
            if job.epoch != state.pages_epoch {
                return false;
            }
            save_prepared_csv(
                state,
                tx,
                prepared.csv,
                prepared.row_count,
                prepared.scope,
                prepared.slug,
                true,
                "accessibility",
                Some(ExportLease::Accessibility(job.lease)),
            );
            true
        }
        Ok(Err(message)) => {
            if !message.is_empty() {
                state.export_notice = Some(Err(message));
            }
            true
        }
        Err(mpsc::TryRecvError::Empty) => {
            state.accessibility_export_job = Some(job);
            false
        }
        Err(mpsc::TryRecvError::Disconnected) => {
            state.export_notice = Some(Err(
                "Accessibility CSV preparation stopped without a result.".into(),
            ));
            true
        }
    }
}

fn structured_export_snapshot_estimate(state: &State) -> usize {
    let row_overhead = std::mem::size_of::<StructuredExportRow>() + 32;
    match state.structured_subview {
        StructuredView::Pages => state
            .structured_pages_visible
            .iter()
            .filter_map(|index| state.pages.get(*index))
            .map(|page| row_overhead.saturating_add(page.url.len()))
            .sum(),
        StructuredView::Blocks => state
            .structured_block_visible
            .iter()
            .filter_map(|row| state.structured_blocks.get(*row))
            .filter_map(|row| state.pages.get(row.page))
            .map(|page| row_overhead.saturating_add(page.url.len()))
            .sum(),
    }
}

fn start_structured_export(state: &mut State) -> bool {
    start_structured_export_with_gate(state, None)
}

fn start_structured_export_with_gate(state: &mut State, pause: Option<Arc<WorkerGate>>) -> bool {
    if export_lifecycle_busy(state) {
        state.export_notice = Some(Err(
            "Another export is already being prepared or written.".into()
        ));
        return false;
    }
    if state
        .structured_refresh
        .as_ref()
        .is_some_and(|job| job.view == state.structured_subview)
    {
        state.export_notice = Some(Err(
            "The structured-data view is still refreshing; try Export again when it finishes."
                .into(),
        ));
        return false;
    }
    let snapshot_bytes = structured_export_snapshot_estimate(state);
    if !state.structured_budget.try_reserve(snapshot_bytes) {
        state.export_notice = Some(Err(
            "The 128 MiB structured-data ledger could not retain this export snapshot; narrow the visible scope first.".into(),
        ));
        return false;
    }
    let mut lease = LedgerLease::new(state.structured_budget.clone(), snapshot_bytes);
    let Some(source) = structured_export_source(state) else {
        return false;
    };
    let estimate = estimate_structured_export_bytes(&source);
    if source.retained_bytes.saturating_add(estimate) > structured_data::STRUCTURED_DATA_BUDGET
        || estimate > state.structured_budget.remaining()
        || !state.structured_budget.try_reserve(estimate)
    {
        state.export_notice = Some(Err(
            "This export would exceed the structured-data memory budget; narrow the visible scope first.".into(),
        ));
        return false;
    }
    lease.add(estimate);
    let epoch = state.pages_epoch;
    let cancel = Arc::new(AtomicBool::new(false));
    let worker_cancel = cancel.clone();
    let (tx, rx) = mpsc::channel();
    let waker = state.waker.clone();
    let worker_lease = lease.clone();
    state.structured_export_job = Some(StructuredExportJob {
        rx,
        cancel,
        epoch,
        lease,
    });
    state.export_notice = Some(Ok(format!(
        "Preparing structured-data CSV · {} visible rows…",
        source.rows.len()
    )));
    std::thread::spawn(move || {
        let _worker_lease = worker_lease;
        if let Some(gate) = pause {
            gate.wait();
        }
        let outcome = structured_export_rows(&source, &worker_cancel, estimate).and_then(
            |(headers, rows)| {
                if worker_cancel.load(Ordering::Relaxed) {
                    return Err(String::new());
                }
                let header_refs = headers.to_vec();
                let csv = calmtoad::export::to_csv_cancellable(&header_refs, &rows, &worker_cancel)
                    .ok_or_else(String::new)?;
                let (noun, row_label) = match source.subview {
                    StructuredView::Pages => ("structured URL", "page"),
                    StructuredView::Blocks => ("retained block", "block"),
                };
                Ok(PreparedStructuredExport {
                    csv,
                    row_count: rows.len(),
                    scope: format!(
                        "{} {noun} rows · {}",
                        rows.len(),
                        source
                            .context
                            .get(3)
                            .cloned()
                            .unwrap_or_else(|| row_label.into())
                    ),
                    slug: source.slug,
                })
            },
        );
        let _ = tx.send(outcome);
        if let Some(wake) = &waker {
            wake();
        }
    });
    true
}

fn poll_structured_export(state: &mut State, tx: &mut Tx) -> bool {
    let Some(job) = state.structured_export_job.take() else {
        return false;
    };
    match job.rx.try_recv() {
        Ok(Ok(prepared)) => {
            if job.epoch != state.pages_epoch {
                return false;
            }
            save_prepared_csv(
                state,
                tx,
                prepared.csv,
                prepared.row_count,
                prepared.scope,
                prepared.slug,
                true,
                "structured-data",
                Some(ExportLease::Structured(job.lease)),
            );
            true
        }
        Ok(Err(message)) => {
            if !message.is_empty() {
                state.export_notice = Some(Err(message));
            }
            true
        }
        Err(mpsc::TryRecvError::Empty) => {
            state.structured_export_job = Some(job);
            false
        }
        Err(mpsc::TryRecvError::Disconnected) => {
            state.export_notice = Some(Err(
                "Structured-data CSV preparation stopped without a result.".into(),
            ));
            true
        }
    }
}

fn export_csv(state: &mut State, tx: &mut Tx) {
    if state.phase.active() {
        return;
    }
    if export_lifecycle_busy(state) {
        state.export_notice = Some(Err(
            "Another export is already being prepared or written.".into()
        ));
        return;
    }
    state.action_notice = None;
    if state.tab == Tab::Internal && state.internal_view == InternalView::DuplicateContent {
        let _ = start_content_export(state);
        return;
    }
    if structured_view_active(state) {
        let _ = start_structured_export(state);
        return;
    }
    if accessibility_view_active(state) {
        let _ = start_accessibility_export(state);
        return;
    }
    if state.tab == Tab::Links && state.links_view == LinksView::Evidence {
        let headers = link_evidence_headers();
        let rows = state
            .link_visible
            .iter()
            .filter_map(|row| link_occurrence_by_row(state, *row))
            .map(|occurrence| link_evidence_row(state, occurrence))
            .collect::<Vec<_>>();
        if rows.is_empty() {
            return;
        }
        let scope = export_scope(state, rows.len(), "Link evidence");
        save_csv(
            state,
            tx,
            headers,
            rows,
            "Link evidence",
            "link-evidence",
            scope,
        );
        return;
    }
    if state.tab == Tab::Sitemaps {
        let view = state.sitemap_view;
        let headers = sitemap_export_headers(view);
        let rows = match view {
            SitemapView::Urls => state
                .sitemap_visible
                .iter()
                .filter_map(|index| state.sitemap.urls.get(*index))
                .map(sitemap_url_row)
                .collect::<Vec<_>>(),
            SitemapView::Files => state
                .sitemap_file_visible
                .iter()
                .filter_map(|index| state.sitemap.files.get(*index))
                .map(sitemap_file_row)
                .collect::<Vec<_>>(),
        };
        if rows.is_empty() {
            return;
        }
        let (title, slug) = match view {
            SitemapView::Urls => ("Sitemap URLs", "sitemap-urls"),
            SitemapView::Files => ("Sitemap files", "sitemap-files"),
        };
        let scope = export_scope(state, rows.len(), title);
        save_csv(state, tx, headers, rows, title, slug, scope);
        return;
    }
    if state.tab == Tab::Coverage {
        let rows = state
            .list_visible
            .iter()
            .filter_map(|index| state.list_coverage.get(*index))
            .map(url_list::csv_row)
            .collect::<Vec<_>>();
        if rows.is_empty() {
            return;
        }
        let scope = export_scope(state, rows.len(), "URL list coverage");
        save_csv(
            state,
            tx,
            url_list::CSV_HEADERS,
            rows,
            "URL list coverage",
            "url-list-coverage",
            scope,
        );
        return;
    }
    if state.visible.is_empty() {
        return;
    }

    let tab = state.tab;
    let headers = export_headers(tab);
    let rows = state
        .visible
        .iter()
        .filter_map(|index| state.pages.get(*index))
        .map(|page| export_row(tab, page, &state.audit))
        .collect::<Vec<_>>();
    let scope = export_scope(state, rows.len(), active_title(state));
    save_csv(
        state,
        tx,
        headers,
        rows,
        active_title(state),
        tab_slug(tab),
        scope,
    );
}

fn export_scope(state: &State, rows: usize, title: &str) -> String {
    if !state.view().query.text.trim().is_empty() || state.view().filter != CheckFilter::All {
        format!("{rows} filtered visible {title} rows")
    } else {
        format!("{rows} visible {title} rows")
    }
}

fn save_csv(
    state: &mut State,
    tx: &mut Tx,
    headers: &[&str],
    rows: Vec<Vec<String>>,
    _title: &'static str,
    slug: &'static str,
    scope: String,
) {
    let csv = calmtoad::export::to_csv(headers, &rows);
    let row_count = rows.len();
    save_prepared_csv(
        state, tx, csv, row_count, scope, slug, false, "visible", None,
    );
}

fn inventory_temp_file(destination: &Path) -> Result<tempfile::NamedTempFile, String> {
    let parent = destination
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    tempfile::NamedTempFile::new_in(parent)
        .map_err(|error| format!("Could not prepare a safe inventory file: {error}"))
}

/// Write through a temporary file in the destination directory, then replace the destination
/// only after the complete CSV is flushed. A cancelled or interrupted write drops the temporary
/// file and leaves an existing destination untouched.
fn write_inventory_temp(
    mut temp: tempfile::NamedTempFile,
    destination: &Path,
    csv: &[u8],
    cancel: &AtomicBool,
) -> InventoryWriteOutcome {
    let file = temp.as_file_mut();
    for chunk in csv.chunks(1024 * 1024) {
        if cancel.load(Ordering::Relaxed) {
            return InventoryWriteOutcome::Cancelled;
        }
        if let Err(error) = file.write_all(chunk) {
            return InventoryWriteOutcome::Failed(format!("Could not save CSV: {error}"));
        }
    }
    if let Err(error) = file.flush() {
        return InventoryWriteOutcome::Failed(format!("Could not save CSV: {error}"));
    }
    if cancel.load(Ordering::Relaxed) {
        return InventoryWriteOutcome::Cancelled;
    }
    let name = destination
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("CSV file")
        .to_string();
    match temp.persist(destination) {
        Ok(_) => InventoryWriteOutcome::Complete(name),
        // tempfile already replaces existing files on supported platforms, including Windows.
        // If replacement fails, preserve the destination rather than deleting it and retrying.
        Err(error) => InventoryWriteOutcome::Failed(format!("Could not save CSV: {}", error.error)),
    }
}

#[cfg_attr(not(test), allow(dead_code))]
fn write_inventory_file(
    csv: &[u8],
    destination: &Path,
    cancel: &AtomicBool,
) -> InventoryWriteOutcome {
    match inventory_temp_file(destination) {
        Ok(temp) => write_inventory_temp(temp, destination, csv, cancel),
        Err(error) => InventoryWriteOutcome::Failed(error),
    }
}

#[allow(clippy::too_many_arguments)]
fn save_prepared_csv(
    state: &mut State,
    tx: &mut Tx,
    csv: String,
    row_count: usize,
    scope: String,
    slug: &'static str,
    background_write: bool,
    row_label: &'static str,
    lease: Option<ExportLease>,
) {
    if export_lifecycle_busy(state) {
        state.export_notice = Some(Err(
            "Another export is already being prepared or written.".into()
        ));
        return;
    }
    let options = FileDialogOptions {
        title: format!("Export {scope} as CSV"),
        file_name: Some(format!("calmtoad-{slug}.csv")),
        ..Default::default()
    }
    .filter("CSV files", &["csv"]);

    state.export_notice = None;
    if background_write {
        state.inventory_dialog_open = true;
    }
    tx.save_file(options, move |state: &mut State, result, _tx| {
        let mut lease = lease;
        state.inventory_dialog_open = false;
        match result {
            Ok(Some(path)) => {
                let path = csv_path(path);
                if background_write {
                    if !export_writer_slot_available(state) {
                        state.export_notice = Some(Err(
                            "Another export writer is still active; the destination was not replaced."
                                .into(),
                        ));
                        return;
                    }
                    let temp = match inventory_temp_file(&path) {
                        Ok(temp) => temp,
                        Err(error) => {
                            state.export_notice = Some(Err(error));
                            return;
                        }
                    };
                    let temp_path = temp.path().to_path_buf();
                    let cancel = Arc::new(AtomicBool::new(false));
                    let (tx, rx) = mpsc::channel();
                    let waker = state.waker.clone();
                    let worker_cancel = cancel.clone();
                    state.inventory_write = Some(InventoryWriteJob {
                        rx,
                        cancel,
                        temp_path,
                    });
                    std::thread::spawn(move || {
                        let _lease = lease.take();
                        let result =
                            match write_inventory_temp(temp, &path, csv.as_bytes(), &worker_cancel)
                            {
                                InventoryWriteOutcome::Complete(name) => {
                                    InventoryWriteOutcome::Complete(format!(
                                        "Exported {row_count} {row_label} rows to {name}"
                                    ))
                                }
                                other => other,
                            };
                        let _ = tx.send(result);
                        if let Some(wake) = &waker {
                            wake();
                        }
                    });
                } else {
                    let _lease = lease.take();
                    match std::fs::write(&path, csv.as_bytes()) {
                        Ok(()) => {
                            let name = path
                                .file_name()
                                .and_then(|name| name.to_str())
                                .unwrap_or("CSV file");
                            state.export_notice =
                                Some(Ok(format!("Exported {row_count} visible rows to {name}")));
                        }
                        Err(error) => {
                            state.export_notice = Some(Err(format!("Could not save CSV: {error}")));
                        }
                    }
                }
            }
            Ok(None) => {}
            Err(error) => {
                state.export_notice = Some(Err(format!("Could not open save dialog: {error}")));
            }
        }
    });
}

fn csv_path(mut path: std::path::PathBuf) -> std::path::PathBuf {
    if !path
        .extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| extension.eq_ignore_ascii_case("csv"))
    {
        path.set_extension("csv");
    }
    path
}

fn tab_slug(tab: Tab) -> &'static str {
    match tab {
        Tab::Overview => "overview",
        Tab::Issues => "issues",
        Tab::Internal => "internal-urls",
        Tab::Titles => "titles",
        Tab::Meta => "meta-descriptions",
        Tab::H1 => "h1",
        Tab::Response => "response-codes",
        Tab::Canonical => "canonicals",
        Tab::Images => "images",
        Tab::Links => "links",
        Tab::Sitemaps => "sitemaps",
        Tab::Coverage => "url-list-coverage",
    }
}

fn link_evidence_headers() -> &'static [&'static str] {
    &[
        "SOURCE",
        "RAW HREF",
        "DESTINATION",
        "FRAGMENT",
        "ANCHOR",
        "STAGE",
        "CHECK STATE",
        "CHECK REASON",
        "STATUS",
        "FINAL URL",
        "REDIRECTS",
        "TRUNCATED",
        "EVIDENCE LIMITED",
    ]
}

fn link_evidence_row(state: &State, occurrence: &LinkOccurrence) -> Vec<String> {
    let redirects = link_chain(state, occurrence)
        .iter()
        .map(|url| serde_json::Value::String(url.clone()))
        .collect::<Vec<_>>();
    vec![
        occurrence.source.clone(),
        occurrence.raw_href.clone(),
        occurrence.resolved.clone(),
        occurrence.fragment.clone(),
        occurrence.anchor.clone(),
        occurrence.stage.label().to_string(),
        link_state_label(state, occurrence).to_string(),
        link_state_reason(state, occurrence).to_string(),
        link_status(state, occurrence)
            .map(|status| status.to_string())
            .unwrap_or_default(),
        link_final_url(state, occurrence).to_string(),
        serde_json::Value::Array(redirects).to_string(),
        if occurrence.truncated { "yes" } else { "" }.to_string(),
        if link_is_incomplete(state, occurrence) {
            "incomplete".into()
        } else {
            String::new()
        },
    ]
}

fn export_headers(tab: Tab) -> &'static [&'static str] {
    match tab {
        Tab::Overview | Tab::Issues | Tab::Internal => &[
            "ADDRESS",
            "STATUS",
            "INDEXABILITY",
            "CAPTURE",
            "WORDS",
            "REASONS",
            "EVIDENCE",
        ],
        Tab::Titles => &["ADDRESS", "TITLE", "LENGTH", "ISSUE"],
        Tab::Meta => &["ADDRESS", "META DESCRIPTION", "LENGTH", "ISSUE"],
        Tab::H1 => &["ADDRESS", "H1", "COUNT", "ISSUE"],
        Tab::Response => &["ADDRESS", "STATUS", "CONTENT TYPE", "ISSUE"],
        Tab::Canonical => &["ADDRESS", "CANONICAL", "ISSUE"],
        Tab::Images => &["ADDRESS", "IMAGES", "NO ALT", "ISSUE"],
        Tab::Links => &["ADDRESS", "INBOUND", "OUTBOUND", "ISSUE"],
        Tab::Sitemaps => sitemap_export_headers(SitemapView::Urls),
        Tab::Coverage => url_list::CSV_HEADERS,
    }
}

fn sitemap_export_headers(view: SitemapView) -> &'static [&'static str] {
    match view {
        SitemapView::Urls => &["ADDRESS", "STATE", "STATUS", "SOURCE", "CAPTURE", "ISSUE"],
        SitemapView::Files => &["ADDRESS", "ORIGIN", "STATE", "STATUS", "URLS", "ISSUE"],
    }
}

fn sitemap_url_row(entry: &SitemapUrl) -> Vec<String> {
    vec![
        entry.url.clone(),
        entry.state.label().to_string(),
        if entry.status == 0 {
            "—".into()
        } else {
            entry.status.to_string()
        },
        entry.sources.join(" · "),
        entry.assessment.capture.csv_label(),
        if entry.issue.is_empty() {
            "OK".into()
        } else {
            entry.issue.clone()
        },
    ]
}

fn sitemap_file_row(file: &SitemapFile) -> Vec<String> {
    vec![
        file.url.clone(),
        file.origin.label().to_string(),
        file.state.label().to_string(),
        if file.status == 0 {
            "—".into()
        } else {
            file.status.to_string()
        },
        file.urls.to_string(),
        if file.issue.is_empty() {
            "OK".into()
        } else {
            file.issue.clone()
        },
    ]
}

/// What a row's Issue cell can honestly say.
enum RowIssue {
    /// The capture did not finish the check, so no claim is made.
    Unclaimed,
    /// The completed check's issue text; empty means OK.
    Checked(String),
}

/// One rule shared by the on-screen row and the CSV so neither can drift.
fn row_issue(tab: Tab, page: &Page, audit: &Audit) -> RowIssue {
    if !auditable(page) {
        if tab == Tab::Links {
            // Keep a broken target the crawl actually observed; otherwise do not claim a
            // healthy link check from an incomplete capture.
            let issue = issue_for(tab, page, audit);
            return if issue.is_empty() {
                RowIssue::Unclaimed
            } else {
                RowIssue::Checked(issue)
            };
        }
        if matches!(
            tab,
            Tab::Titles | Tab::Meta | Tab::H1 | Tab::Canonical | Tab::Images
        ) {
            return RowIssue::Unclaimed;
        }
    }
    RowIssue::Checked(issue_for(tab, page, audit))
}

fn export_row(tab: Tab, page: &Page, audit: &Audit) -> Vec<String> {
    let issue = || match row_issue(tab, page, audit) {
        RowIssue::Unclaimed => "—".into(),
        RowIssue::Checked(issue) => {
            if issue.is_empty() {
                "OK".into()
            } else {
                issue
            }
        }
    };
    let count = |value: usize| {
        if auditable(page) {
            value.to_string()
        } else {
            "—".into()
        }
    };
    let mut row = vec![page.url.clone()];
    match tab {
        Tab::Overview | Tab::Issues | Tab::Internal => {
            row.push(if page.status == 0 {
                "ERR".into()
            } else {
                page.status.to_string()
            });
            row.push(page.indexability.label.text().to_string());
            row.push(page.indexability.capture.csv_label());
            row.push(if auditable(page) {
                page.words.to_string()
            } else {
                "—".into()
            });
            let reasons = page.indexability.all_reasons_text();
            row.push(if reasons.is_empty() {
                "—".into()
            } else {
                reasons
            });
            row.push(page.indexability.evidence_text());
        }
        Tab::Titles => {
            row.push(dash(&page.title));
            row.push(if auditable(page) || !page.title.is_empty() {
                page.title.chars().count().to_string()
            } else {
                "—".into()
            });
            row.push(issue());
        }
        Tab::Meta => {
            row.push(dash(&page.meta_description));
            row.push(if auditable(page) || !page.meta_description.is_empty() {
                page.meta_description.chars().count().to_string()
            } else {
                "—".into()
            });
            row.push(issue());
        }
        Tab::H1 => {
            row.push(dash(&page.h1()));
            row.push(count(page.h1s.len()));
            row.push(issue());
        }
        Tab::Response => {
            row.push(if page.status == 0 {
                "ERR".into()
            } else {
                page.status.to_string()
            });
            row.push(mime(&page.content_type));
            row.push(issue());
        }
        Tab::Canonical => {
            row.push(dash(&page.canonical));
            row.push(issue());
        }
        Tab::Images => {
            row.push(count(page.images));
            row.push(count(page.images_missing_alt));
            row.push(issue());
        }
        Tab::Links => {
            row.push(audit.inbound(page).to_string());
            row.push(count(page.links.len()));
            row.push(issue());
        }
        Tab::Sitemaps | Tab::Coverage => {}
    }
    row
}

fn results(k: &Kit, state: &State) -> El {
    let frame = row().key("frame").w_full().grow(1.0).min_h(0.0);
    let has_data =
        if state.tab == Tab::Internal && state.internal_view == InternalView::DuplicateContent {
            !state.content_rows.is_empty()
        } else if structured_pages_active(state) {
            !state.pages.is_empty()
        } else if structured_blocks_active(state) {
            !state.structured_blocks.is_empty()
        } else if accessibility_pages_active(state) {
            !state.pages.is_empty()
        } else if accessibility_rules_active(state) {
            !state.accessibility_rule_rows.is_empty()
        } else if state.tab == Tab::Links && state.links_view == LinksView::Evidence {
            !state.link_rows.is_empty()
        } else if state.tab == Tab::Sitemaps {
            match state.sitemap_view {
                SitemapView::Urls => !state.sitemap.urls.is_empty(),
                SitemapView::Files => !state.sitemap.files.is_empty(),
            }
        } else if state.tab == Tab::Coverage {
            !state.list_coverage.is_empty()
        } else {
            !state.pages.is_empty()
        };
    if !has_data {
        return frame.child(empty(k, state));
    }
    if visible_len(state) == 0 {
        return frame.child(filtered_empty(k, state));
    }
    let frame = frame.child(table(k, state).grow(1.0).min_w(0.0).h_full());
    if state.details_open {
        frame.child(detail(k, state).w(320.0).h_full())
    } else {
        frame
    }
}

fn filtered_empty(k: &Kit, state: &State) -> El {
    let query = state.view().query.text.trim();
    let filter = state.view().filter;
    let (title, copy) = if !query.is_empty() {
        let filter_note = if filter == CheckFilter::All {
            String::new()
        } else {
            format!(" with the {} filter", filter.label())
        };
        (
            "No matches".to_string(),
            format!(
                "No {} match “{query}”{filter_note}. Search covers {}.",
                active_title(state).to_lowercase(),
                search_scope_label(state)
            ),
        )
    } else if filter == CheckFilter::Findings {
        (
            "No findings in this view".to_string(),
            if state.view_counts.incomplete > 0 {
                format!(
                    "No known finding in this view. {} {} still incomplete, so this is not proof the site is clean.",
                    state.view_counts.incomplete,
                    if state.view_counts.incomplete == 1 {
                        "check is"
                    } else {
                        "checks are"
                    }
                )
            } else {
                "Every URL in this view has a completed check and no known finding here. This view does not cover checks outside this tab.".to_string()
            },
        )
    } else if filter == CheckFilter::Incomplete {
        (
            "Nothing incomplete in this view".to_string(),
            "Every URL in this view has a completed capture and check. Findings may still exist under Findings.".to_string(),
        )
    } else {
        (
            "No rows".to_string(),
            "This view has no rows to show.".to_string(),
        )
    };
    let mut actions = row().gap(8.0);
    if !query.is_empty() {
        actions = actions.child(
            Button::new("Clear search")
                .variant(ButtonVariant::Ghost)
                .control_size(ControlSize::Small)
                .on_press(|state: &mut State| {
                    state.view_mut().query.replace_text("");
                    refresh_visible_forced(state);
                })
                .build(k)
                .key("clear-search"),
        );
    }
    if filter != CheckFilter::All {
        actions = actions.child(
            Button::new("Show all")
                .variant(ButtonVariant::Ghost)
                .control_size(ControlSize::Small)
                .on_press(|state: &mut State| {
                    state.view_mut().filter = CheckFilter::All;
                    refresh_visible_forced(state);
                })
                .build(k)
                .key("clear-filter"),
        );
    }
    col()
        .w_full()
        .h_full()
        .center()
        .gap(8.0)
        .child(
            text(title)
                .font(TextStyle::new(13.0, 500.0).mono().tracking(1.2))
                .color(k.c.text_base)
                .text_case(TextCase::Uppercase)
                .key("empty-title"),
        )
        .child(
            text(copy)
                .font(k.ty.text_small)
                .color(k.c.text_muted)
                .w_full()
                .px(32.0)
                .wrap()
                .align(Align::Center)
                .key("empty-copy"),
        )
        .child(actions)
}

fn empty(k: &Kit, state: &State) -> El {
    if state.tab == Tab::Coverage {
        return col()
            .w_full()
            .h_full()
            .center()
            .gap(8.0)
            .child(
                text("No URL list coverage")
                    .font(TextStyle::new(13.0, 500.0).mono().tracking(1.2))
                    .color(k.c.text_base)
                    .text_case(TextCase::Uppercase)
                    .key("empty-title"),
            )
            .child(
                text(if state.list_prepare.is_some() {
                    "Preparing the coverage table from the submitted rows."
                } else if let Some(error) = &state.list_prepare_error {
                    error.as_str()
                } else if state.phase.active() {
                    "The submitted rows appear as their checks finish."
                } else {
                    "Switch to URL list, paste or load a list, preview it, and start the check."
                })
                .font(k.ty.text_small)
                .color(k.c.text_muted)
                .w_full()
                .px(32.0)
                .wrap()
                .align(Align::Center)
                .key("empty-copy"),
            );
    }
    let (title, copy) = if state.tab == Tab::Internal
        && state.internal_view == InternalView::DuplicateContent
    {
        match state.content_phase {
            ContentPhase::Preparing => (
                "Preparing content comparison".to_string(),
                "Selecting text and building bounded exact and near fingerprints.".to_string(),
            ),
            ContentPhase::Running => (
                "Comparing content".to_string(),
                "Exact groups are ready first; near candidates are verified in the background."
                    .to_string(),
            ),
            ContentPhase::Failed => (
                "Comparison failed".to_string(),
                state.content_message.clone(),
            ),
            ContentPhase::Cancelled => (
                "Comparison stopped".to_string(),
                "Completed crawl facts and any finished comparison results are retained."
                    .to_string(),
            ),
            ContentPhase::Idle => {
                if state.phase.active() {
                    (
                        "Comparison waits for the crawl".to_string(),
                        "Content comparison starts after the captured results settle, including a stopped partial crawl."
                            .to_string(),
                    )
                } else {
                    (
                        "Content comparison has not started".to_string(),
                        "Choose Duplicate content again after a crawl, or start a new crawl."
                            .to_string(),
                    )
                }
            }
            ContentPhase::Ready => {
                if let Some(analysis) = state.content_analysis.as_deref()
                    && !analysis.coverage.limited_reasons.is_empty()
                {
                    (
                        "Comparison limited".to_string(),
                        analysis.coverage.limited_reasons.join(" · "),
                    )
                } else {
                    match state.duplicate_subview {
                        DuplicateSubview::SameText => (
                            "No same-text groups".to_string(),
                            "No two eligible captured pages had the same complete normalized text."
                                .to_string(),
                        ),
                        DuplicateSubview::Similar => (
                            "No similar pairs found".to_string(),
                            "Candidate retrieval is approximate. This does not prove that no similar content exists."
                                .to_string(),
                        ),
                        DuplicateSubview::NotCompared => (
                            "No uncompared URLs".to_string(),
                            "Every selected page has an exact or near comparison state for this crawl."
                                .to_string(),
                        ),
                    }
                }
            }
        }
    } else if structured_pages_active(state) {
        if state.phase.active() {
            (
                "Collecting JSON-LD evidence".to_string(),
                "Pages appear as captures finish; each page keeps its own inspection state."
                    .to_string(),
            )
        } else if state.pages.is_empty() {
            (
                "Crawl a site".to_string(),
                "Enter a URL above to begin.".to_string(),
            )
        } else {
            (
                "No structured-data rows".to_string(),
                "Every captured URL is listed here, including pages where JSON-LD could not be inspected."
                    .to_string(),
            )
        }
    } else if structured_blocks_active(state) {
        if state.phase.active() {
            (
                "Collecting JSON-LD blocks".to_string(),
                "Retained block records appear as captures finish.".to_string(),
            )
        } else {
            let complete_absence = !state.pages.is_empty()
                && state
                    .pages
                    .iter()
                    .all(|page| page.structured.can_assert_absence());
            if complete_absence {
                (
                    "No JSON-LD blocks found".to_string(),
                    "Every page in this crawl completed a JSON-LD inventory with no matching script elements. Microdata and RDFa are outside this inventory.".to_string(),
                )
            } else {
                (
                    "No retained JSON-LD blocks".to_string(),
                    "No block record was retained. That can mean no matching markup, or that capture, inspection or retention did not finish; open Pages to see each page's coverage."
                        .to_string(),
                )
            }
        }
    } else if accessibility_pages_active(state) {
        if state.phase.active() {
            (
                "Collecting accessibility evidence".to_string(),
                "Pages appear as captures finish. Audits run only after a successful Browser render; HTML captures are not audited.".to_string(),
            )
        } else if state.pages.is_empty() {
            (
                "Crawl a site".to_string(),
                "Turn on Check accessibility with Browser mode, then crawl to audit rendered pages.".to_string(),
            )
        } else if state
            .pages
            .iter()
            .all(|page| page.accessibility.state() == accessibility::ExecutionState::NotRequested)
        {
            (
                "Accessibility checks are off".to_string(),
                "Turn on Check accessibility in the crawl options and use Browser mode. Existing HTML or off-mode captures were not audited.".to_string(),
            )
        } else {
            (
                "No accessibility rows".to_string(),
                "Every captured URL is listed here, including pages where the check was unavailable, limited or failed.".to_string(),
            )
        }
    } else if accessibility_rules_active(state) {
        if state.phase.active() {
            (
                "Collecting accessibility rule groups".to_string(),
                "Rule and result-kind groups appear as audited captures finish.".to_string(),
            )
        } else {
            (
                "No accessibility rule groups".to_string(),
                "No retained violation or needs-review groups match the current filter. Pages still lists coverage and unavailable checks.".to_string(),
            )
        }
    } else if state.tab == Tab::Links && state.links_view == LinksView::Evidence {
        if state.phase.active() {
            (
                "Collecting link evidence".to_string(),
                "Anchor occurrences appear as pages are parsed.".to_string(),
            )
        } else {
            (
                "No link evidence".to_string(),
                "Crawl a page with anchors to retain their source, destination and check state."
                    .to_string(),
            )
        }
    } else if state.tab == Tab::Sitemaps {
        sitemap_empty(state)
    } else if state.phase == RunPhase::Preparing {
        (
            "Preparing".to_string(),
            "Reading robots.txt and sitemaps before the first page.".to_string(),
        )
    } else if state.phase == RunPhase::Crawling || state.phase == RunPhase::Stopping {
        (
            "Fetching pages".to_string(),
            "Results appear as pages are checked.".to_string(),
        )
    } else if state.rendering == RenderMode::Browser && !state.browser.status.is_ready() {
        (
            "Choose a browser".to_string(),
            "Use Chrome or Chromium, or switch to HTML.".to_string(),
        )
    } else if state.phase == RunPhase::Ready {
        (
            "Crawl a site".to_string(),
            "Enter a URL above to begin.".to_string(),
        )
    } else if state.phase == RunPhase::Blocked {
        ("Blocked".to_string(), state.message.clone())
    } else if state.phase == RunPhase::Limited {
        ("Page limit".to_string(), state.message.clone())
    } else if state.phase == RunPhase::Stopped {
        ("Stopped".to_string(), state.message.clone())
    } else {
        ("Couldn’t crawl".to_string(), state.message.clone())
    };
    col()
        .w_full()
        .h_full()
        .center()
        .gap(8.0)
        .child(
            text(title)
                .font(TextStyle::new(13.0, 500.0).mono().tracking(1.2))
                .color(k.c.text_base)
                .text_case(TextCase::Uppercase)
                .key("empty-title"),
        )
        .child(
            text(copy)
                .font(k.ty.text_small)
                .color(k.c.text_muted)
                .w_full()
                .px(32.0)
                .wrap()
                .align(Align::Center)
                .key("empty-copy"),
        )
}

fn sitemap_empty(state: &State) -> (String, String) {
    if !run_sitemaps(state) {
        return (
            "Sitemap discovery was off for this crawl".into(),
            "This crawl still followed page links. Turn on Sitemaps and crawl again to include URLs listed in sitemap files.".into(),
        );
    }
    if state.phase.active() || state.sitemap_discovering {
        return (
            "Reading sitemaps".into(),
            "Checking robots.txt and the sitemap files this site serves.".into(),
        );
    }
    if !state.sitemap.discovery_done {
        return (
            "Sitemaps not read".into(),
            "Sitemap discovery did not run for this crawl.".into(),
        );
    }
    if state.sitemap.files.is_empty() {
        if let Some(partial) = &state.sitemap.partial {
            return (
                "Sitemaps stopped".into(),
                format!("Reading sitemaps did not finish: {partial}."),
            );
        }
        return if state.pages.is_empty() && failed(state) {
            ("Couldn’t crawl".into(), state.message.clone())
        } else {
            (
                "No sitemaps found".into(),
                "This site did not declare one, and /sitemap.xml and /sitemap_index.xml are missing."
                    .into(),
            )
        };
    }
    let failed_files = state
        .sitemap
        .files
        .iter()
        .filter(|file| file.state == FileState::Error)
        .count();
    if failed_files > 0 {
        return (
            "No URLs listed".into(),
            format!(
                "{} sitemap {} failed. Switch to Files to see why.",
                failed_files,
                if failed_files == 1 { "file" } else { "files" }
            ),
        );
    }
    let skipped_files = state
        .sitemap
        .files
        .iter()
        .filter(|file| file.state == FileState::Skipped)
        .count();
    if skipped_files > 0 {
        return (
            "No URLs listed".into(),
            format!(
                "{} sitemap {} skipped. Switch to Files to see why.",
                skipped_files,
                if skipped_files == 1 {
                    "file was"
                } else {
                    "files were"
                }
            ),
        );
    }
    (
        "No URLs listed".into(),
        "The sitemap files were read but did not list any page URLs.".into(),
    )
}

fn table(k: &Kit, state: &State) -> El {
    if state.tab == Tab::Coverage {
        return coverage_table(k, state);
    }
    if state.tab == Tab::Internal && state.internal_view == InternalView::DuplicateContent {
        return content_table(k, state);
    }
    if structured_view_active(state) {
        return structured_table(k, state);
    }
    if accessibility_view_active(state) {
        return accessibility_table(k, state);
    }
    if state.tab == Tab::Links && state.links_view == LinksView::Evidence {
        return link_table(k, state);
    }
    if state.tab == Tab::Sitemaps {
        return sitemap_table(k, state);
    }
    let kit = k.clone();
    let tab = state.tab;
    let mut table = Table::new(
        |state: &State| &state.table,
        |state: &mut State| &mut state.table,
        |state: &State| visible_len(state),
        |state: &State, row| Cow::Borrowed(visible_id_ref(state, row).unwrap_or("")),
    )
    .name(tab_title(tab))
    .style(table_style(k))
    .zebra(false)
    .on_sort(|state: &mut State, column, dir, _| set_page_sort(state, column, dir));
    table = table.on_select(|state: &mut State, id, _tx| {
        sync_relation_selection(state, Some(id));
        state.view_mut().selected = Some(id.to_string());
        state.details_open = true;
    });
    table = match tab {
        Tab::Overview | Tab::Issues | Tab::Internal => table
            .column(
                TableColumn::new("url", "ADDRESS")
                    .flex(2.4)
                    .min(180.0)
                    .sortable(),
            )
            .column(
                TableColumn::new("status", "HTTP")
                    .width(76.0)
                    .align(Align::End)
                    .sortable(),
            )
            .column(
                TableColumn::new("indexability", "INDEXABILITY")
                    .width(200.0)
                    .sortable(),
            )
            .column(
                TableColumn::new("words", "WORDS")
                    .width(88.0)
                    .align(Align::End)
                    .sortable(),
            ),
        Tab::Titles => table
            .column(
                TableColumn::new("url", "ADDRESS")
                    .flex(1.2)
                    .min(140.0)
                    .sortable(),
            )
            .column(
                TableColumn::new("title", "TITLE")
                    .flex(2.0)
                    .min(160.0)
                    .sortable(),
            )
            .column(
                TableColumn::new("len", "LENGTH")
                    .width(96.0)
                    .align(Align::End)
                    .sortable(),
            )
            .column(TableColumn::new("issue", "ISSUE").width(180.0).sortable()),
        Tab::Meta => table
            .column(
                TableColumn::new("url", "ADDRESS")
                    .flex(1.1)
                    .min(120.0)
                    .sortable(),
            )
            .column(
                TableColumn::new("meta", "META DESCRIPTION")
                    .flex(2.2)
                    .min(160.0)
                    .sortable(),
            )
            .column(
                TableColumn::new("len", "LENGTH")
                    .width(96.0)
                    .align(Align::End)
                    .sortable(),
            )
            .column(TableColumn::new("issue", "ISSUE").width(180.0).sortable()),
        Tab::H1 => table
            .column(
                TableColumn::new("url", "ADDRESS")
                    .flex(1.4)
                    .min(140.0)
                    .sortable(),
            )
            .column(TableColumn::new("h1", "H1").flex(2.0).min(140.0).sortable())
            .column(
                TableColumn::new("count", "COUNT")
                    .width(96.0)
                    .align(Align::End)
                    .sortable(),
            )
            .column(TableColumn::new("issue", "ISSUE").width(150.0).sortable()),
        Tab::Response => table
            .column(
                TableColumn::new("url", "ADDRESS")
                    .flex(2.0)
                    .min(160.0)
                    .sortable(),
            )
            .column(
                TableColumn::new("status", "HTTP")
                    .width(76.0)
                    .align(Align::End)
                    .sortable(),
            )
            .column(
                TableColumn::new("type", "CONTENT TYPE")
                    .flex(1.0)
                    .min(120.0)
                    .sortable(),
            )
            .column(
                TableColumn::new("issue", "ISSUE")
                    .flex(1.2)
                    .min(140.0)
                    .sortable(),
            ),
        Tab::Canonical => table
            .column(
                TableColumn::new("url", "ADDRESS")
                    .flex(1.5)
                    .min(150.0)
                    .sortable(),
            )
            .column(
                TableColumn::new("canonical", "CANONICAL")
                    .flex(1.6)
                    .min(150.0)
                    .sortable(),
            )
            .column(
                TableColumn::new("issue", "ISSUE")
                    .flex(1.2)
                    .min(140.0)
                    .sortable(),
            ),
        Tab::Images => table
            .column(
                TableColumn::new("url", "ADDRESS")
                    .flex(2.0)
                    .min(160.0)
                    .sortable(),
            )
            .column(
                TableColumn::new("images", "IMAGES")
                    .width(96.0)
                    .align(Align::End)
                    .sortable(),
            )
            .column(
                TableColumn::new("missing_alt", "NO ALT")
                    .width(96.0)
                    .align(Align::End)
                    .sortable(),
            )
            .column(
                TableColumn::new("issue", "ISSUE")
                    .flex(1.2)
                    .min(160.0)
                    .sortable(),
            ),
        Tab::Links => table
            .column(
                TableColumn::new("url", "ADDRESS")
                    .flex(2.0)
                    .min(160.0)
                    .sortable(),
            )
            .column(
                TableColumn::new("inbound", "INBOUND")
                    .width(100.0)
                    .align(Align::End)
                    .sortable(),
            )
            .column(
                TableColumn::new("outbound", "OUTBOUND")
                    .width(104.0)
                    .align(Align::End)
                    .sortable(),
            )
            .column(
                TableColumn::new("issue", "ISSUE")
                    .flex(1.4)
                    .min(160.0)
                    .sortable(),
            ),
        Tab::Sitemaps => table,
        Tab::Coverage => table,
    };
    table
        .cell(move |state: &State, row, column| {
            let Some(page) = state.pages.get(visible_index(state, row)) else {
                return Cell::text("");
            };
            cell(&kit, state.tab, page, &state.audit, column)
        })
        .build(state, k)
}

fn content_row_at(state: &State, row: usize) -> Option<(ContentRowRef, &ContentAnalysis)> {
    let index = *state.content_visible.get(row)?;
    let row = *state.content_rows.get(index)?;
    Some((row, state.content_analysis.as_deref()?))
}

fn content_table(k: &Kit, state: &State) -> El {
    let subview = state.duplicate_subview;
    let mut table = Table::new(
        |state: &State| &state.table,
        |state: &mut State| &mut state.table,
        |state: &State| visible_len(state),
        |state: &State, row| Cow::Borrowed(visible_id_ref(state, row).unwrap_or("")),
    )
    .name(active_title(state))
    .style(table_style(k))
    .zebra(false)
    .on_sort(|state: &mut State, column, direction, _| set_content_sort(state, column, direction))
    .on_select(|state: &mut State, id, _tx| {
        state.duplicate_view.selected = Some(id.to_string());
        state.content_members_page = 0;
        state.content_pair_left_open = false;
        state.content_pair_right_open = false;
        state.details_open = true;
    });
    table = match subview {
        DuplicateSubview::SameText => table
            .column(
                TableColumn::new("url", "REPRESENTATIVE URL")
                    .flex(2.2)
                    .min(180.0)
                    .sortable(),
            )
            .column(
                TableColumn::new("matches", "MATCHES")
                    .width(88.0)
                    .align(Align::End)
                    .sortable(),
            )
            .column(
                TableColumn::new("chars", "TEXT CHARS")
                    .width(104.0)
                    .align(Align::End)
                    .sortable(),
            )
            .column(TableColumn::new("stage", "CAPTURE").width(132.0).sortable()),
        DuplicateSubview::Similar => table
            .column(
                TableColumn::new("url", "URL".to_string())
                    .flex(1.4)
                    .min(140.0)
                    .sortable(),
            )
            .column(
                TableColumn::new("right", "OTHER URL")
                    .flex(1.4)
                    .min(140.0)
                    .sortable(),
            )
            .column(
                TableColumn::new("overlap", "OVERLAP")
                    .width(88.0)
                    .align(Align::End)
                    .sortable(),
            )
            .column(
                TableColumn::new("members", "MEMBERS")
                    .width(88.0)
                    .align(Align::End)
                    .sortable(),
            )
            .column(TableColumn::new("stage", "CAPTURE").width(112.0).sortable()),
        DuplicateSubview::NotCompared => table
            .column(
                TableColumn::new("url", "URL")
                    .flex(1.8)
                    .min(180.0)
                    .sortable(),
            )
            .column(TableColumn::new("stage", "CAPTURE").width(132.0).sortable())
            .column(
                TableColumn::new("reason", "NOT COMPARED")
                    .flex(1.8)
                    .min(160.0)
                    .sortable(),
            ),
    };
    table
        .cell(
            move |state: &State, row, column| match content_row_at(state, row) {
                Some((ContentRowRef::Group(index), analysis)) => {
                    let Some(group) = analysis.groups.get(index) else {
                        return Cell::text("");
                    };
                    match column {
                        "url" => Cell::text(group.representative.clone()),
                        "matches" => Cell::text((group.members.len() - 1).to_string()).mono(),
                        "chars" => Cell::text(group.normalized_chars.to_string()).mono(),
                        "stage" => {
                            Cell::text(capture_label_for_content(group.stage, group.scope)).muted()
                        }
                        _ => Cell::text(""),
                    }
                }
                Some((ContentRowRef::Pair(index), analysis)) => {
                    let Some(pair) = analysis.pairs.get(index) else {
                        return Cell::text("");
                    };
                    match column {
                        "url" => Cell::text(pair.left.clone()),
                        "right" => Cell::text(pair.right.clone()),
                        "overlap" => Cell::text(format!("{:.1}%", pair.score * 100.0)).mono(),
                        "members" => {
                            Cell::text(format!("{} / {}", pair.left_members, pair.right_members))
                                .mono()
                        }
                        "stage" => {
                            Cell::text(capture_label_for_content(pair.left_stage, pair.left_scope))
                                .muted()
                        }
                        _ => Cell::text(""),
                    }
                }
                Some((ContentRowRef::NotCompared(index), analysis)) => {
                    let Some(item) = analysis.not_compared.get(index) else {
                        return Cell::text("");
                    };
                    match column {
                        "url" => Cell::text(item.url.clone()),
                        "stage" => {
                            Cell::text(capture_label_for_content(item.stage, item.scope)).muted()
                        }
                        "reason" => {
                            Cell::text(format!("{} · {}", item.analysis_state.label(), item.reason))
                                .muted()
                        }
                        _ => Cell::text(""),
                    }
                }
                None => Cell::text(""),
            },
        )
        .build(state, k)
}

fn accessibility_table(k: &Kit, state: &State) -> El {
    let kit = k.clone();
    let mut table = Table::new(
        |state: &State| &state.table,
        |state: &mut State| &mut state.table,
        |state: &State| visible_len(state),
        |state: &State, row| Cow::Borrowed(visible_id_ref(state, row).unwrap_or("")),
    )
    .name(active_title(state))
    .style(structured_table_style(k))
    .zebra(false)
    .on_sort(|state: &mut State, column, direction, _| {
        state.view_mut().sort = (column.to_string(), direction);
        state.table.set_sort(column, direction);
        refresh_visible_forced(state);
    })
    .on_select(|state: &mut State, id, _tx| {
        state.view_mut().selected = Some(id.to_string());
        state.details_open = true;
    });
    table = match state.accessibility_view {
        AccessibilityView::Pages => table
            .column(
                TableColumn::new("url", "URL")
                    .flex(2.2)
                    .min(120.0)
                    .sortable(),
            )
            .column(TableColumn::new("state", "STATE").width(96.0).sortable())
            .column(
                TableColumn::new("violations", "VIOLATIONS")
                    .width(94.0)
                    .align(Align::End)
                    .sortable(),
            )
            .column(
                TableColumn::new("review", "REVIEW")
                    .width(80.0)
                    .align(Align::End)
                    .sortable(),
            )
            .column(
                TableColumn::new("impact", "MAX IMPACT")
                    .width(104.0)
                    .sortable(),
            )
            .column(
                TableColumn::new("coverage", "COVERAGE")
                    .width(120.0)
                    .sortable(),
            ),
        AccessibilityView::Rules => table
            .column(
                TableColumn::new("rule", "RULE")
                    .flex(1.6)
                    .min(120.0)
                    .sortable(),
            )
            .column(TableColumn::new("kind", "OUTCOME").width(104.0).sortable())
            .column(TableColumn::new("impact", "IMPACT").width(92.0).sortable())
            .column(
                TableColumn::new("urls", "AFFECTED URLS")
                    .width(112.0)
                    .align(Align::End)
                    .sortable(),
            )
            .column(
                TableColumn::new("occurrences", "OCCURRENCES")
                    .width(112.0)
                    .align(Align::End)
                    .sortable(),
            ),
    };
    let view = state.accessibility_view;
    table
        .cell(move |state: &State, row, column| match view {
            AccessibilityView::Pages => {
                let Some(page) = state
                    .accessibility_pages_visible
                    .get(row)
                    .and_then(|index| state.pages.get(*index))
                else {
                    return Cell::text("");
                };
                accessibility_page_cell(&kit, page, column)
            }
            AccessibilityView::Rules => {
                let Some(index) = state.accessibility_rule_visible.get(row) else {
                    return Cell::text("");
                };
                let Some(rule) = state.accessibility_rule_rows.get(*index) else {
                    return Cell::text("");
                };
                accessibility_rule_cell(&kit, rule, column)
            }
        })
        .build(state, k)
}

fn accessibility_page_cell(k: &Kit, page: &Page, column: &str) -> Cell {
    let report = &page.accessibility;
    match column {
        "url" => Cell::text(page.url.clone()),
        "state" => {
            let label = report.state().label();
            if matches!(
                report.state(),
                accessibility::ExecutionState::Failed | accessibility::ExecutionState::TimedOut
            ) {
                Cell::text(label).color(k.c.danger.fg)
            } else if report.state().coverage_gap() {
                Cell::text(label).color(k.c.warning.fg)
            } else {
                Cell::text(label).muted()
            }
        }
        "violations" => {
            let count = report.violation_occurrences();
            let suffix = if report.scan.coverage.nodes_truncated {
                "+"
            } else {
                ""
            };
            if count > 0 {
                Cell::text(format!("{count}{suffix}")).color(k.c.danger.fg)
            } else {
                Cell::text(format!("{count}{suffix}")).mono().muted()
            }
        }
        "review" => {
            let count = report.needs_review_occurrences();
            let suffix = if report.scan.coverage.nodes_truncated {
                "+"
            } else {
                ""
            };
            if count > 0 {
                Cell::text(format!("{count}{suffix}")).color(k.c.warning.fg)
            } else {
                Cell::text(format!("{count}{suffix}")).mono().muted()
            }
        }
        "impact" => Cell::text(report.max_impact().label()).muted(),
        "coverage" => {
            let label = report.state().label();
            if report.state().coverage_gap() {
                Cell::text(label).color(k.c.warning.fg)
            } else {
                Cell::text(label).muted()
            }
        }
        _ => Cell::text(""),
    }
}

fn accessibility_rule_cell(k: &Kit, rule: &AccessibilityRuleRow, column: &str) -> Cell {
    match column {
        "rule" => Cell::text(rule.rule_id.clone()),
        "kind" => match rule.kind {
            accessibility::ResultKind::Violation => {
                Cell::text(rule.kind.label()).color(k.c.danger.fg)
            }
            accessibility::ResultKind::NeedsReview => {
                Cell::text(rule.kind.label()).color(k.c.warning.fg)
            }
        },
        "impact" => Cell::text(rule.impact.label()).muted(),
        "urls" => Cell::text(rule.affected.len().to_string()).mono(),
        "occurrences" => Cell::text(format!(
            "{}{}",
            accessibility_rule_occurrence_count(rule),
            if rule.nodes_truncated { "+" } else { "" }
        ))
        .mono(),
        _ => Cell::text(""),
    }
}

fn structured_table(k: &Kit, state: &State) -> El {
    let kit = k.clone();
    let mut table = Table::new(
        |state: &State| &state.table,
        |state: &mut State| &mut state.table,
        |state: &State| visible_len(state),
        |state: &State, row| Cow::Borrowed(visible_id_ref(state, row).unwrap_or("")),
    )
    .name(active_title(state))
    .style(structured_table_style(k))
    .zebra(false)
    .on_sort(|state: &mut State, column, direction, _| {
        set_structured_sort(state, column, direction)
    })
    .on_select(|state: &mut State, id, _tx| {
        state.view_mut().selected = Some(id.to_string());
        state.relation_pages.structured_types = 0;
        state.relation_pages.structured_duplicates = 0;
        state.details_open = true;
    });
    table = match state.structured_subview {
        StructuredView::Pages => table
            .column(
                TableColumn::new("url", "URL")
                    .flex(2.2)
                    .min(120.0)
                    .sortable(),
            )
            .column(
                TableColumn::new("blocks", "BLOCKS")
                    .width(70.0)
                    .align(Align::End)
                    .sortable(),
            )
            .column(
                TableColumn::new("types", "TYPES")
                    .width(64.0)
                    .align(Align::End)
                    .sortable(),
            )
            .column(TableColumn::new("syntax", "SYNTAX").width(86.0).sortable())
            .column(
                TableColumn::new("capture", "CAPTURE")
                    .width(90.0)
                    .sortable(),
            )
            .column(
                TableColumn::new("coverage", "COVERAGE")
                    .width(90.0)
                    .sortable(),
            ),
        StructuredView::Blocks => table
            .column(
                TableColumn::new("url", "URL")
                    .flex(1.9)
                    .min(120.0)
                    .sortable(),
            )
            .column(
                TableColumn::new("ordinal", "#")
                    .width(36.0)
                    .align(Align::End)
                    .sortable(),
            )
            .column(TableColumn::new("syntax", "SYNTAX").width(100.0).sortable())
            .column(
                TableColumn::new("types", "TYPES")
                    .width(64.0)
                    .align(Align::End)
                    .sortable(),
            )
            .column(
                TableColumn::new("duplicates", "DUPES")
                    .width(64.0)
                    .align(Align::End)
                    .sortable(),
            )
            .column(
                TableColumn::new("coverage", "COVERAGE")
                    .width(90.0)
                    .sortable(),
            ),
    };
    let subview = state.structured_subview;
    table
        .cell(move |state: &State, row, column| match subview {
            StructuredView::Pages => {
                let Some(page) = state
                    .structured_pages_visible
                    .get(row)
                    .and_then(|index| state.pages.get(*index))
                else {
                    return Cell::text("");
                };
                structured_page_cell(&kit, page, column)
            }
            StructuredView::Blocks => {
                let Some(index) = state.structured_block_visible.get(row) else {
                    return Cell::text("");
                };
                let Some(row_ref) = state.structured_blocks.get(*index) else {
                    return Cell::text("");
                };
                let Some(page) = state.pages.get(row_ref.page) else {
                    return Cell::text("");
                };
                let Some(block) = page.structured.blocks.get(row_ref.block) else {
                    return Cell::text("");
                };
                structured_block_cell(&kit, page, block, column)
            }
        })
        .build(state, k)
}

fn structured_page_cell(k: &Kit, page: &Page, column: &str) -> Cell {
    let report = &page.structured;
    match column {
        "url" => Cell::text(page.url.clone()),
        "blocks" => Cell::text(report.blocks_observed_label()).mono(),
        "types" => Cell::text(report.literal_type_label()).mono(),
        "syntax" => {
            let label = report.syntax_label();
            if report.has_confirmed_finding() {
                Cell::text(label).color(k.c.danger.fg)
            } else if report.observed_syntax_problems() > 0 || report.duplicate_blocks() > 0 {
                Cell::text(label).color(k.c.warning.fg)
            } else {
                Cell::text(label).muted()
            }
        }
        "coverage" => {
            let label = report.inspection.label();
            if matches!(
                report.inspection,
                structured_data::InspectionCoverage::Limited
                    | structured_data::InspectionCoverage::Cancelled
            ) {
                Cell::text(label).color(k.c.warning.fg)
            } else {
                Cell::text(label).muted()
            }
        }
        "capture" => Cell::text(report.capture_short_label()).muted(),
        _ => Cell::text(""),
    }
}

fn structured_block_cell(
    k: &Kit,
    page: &Page,
    block: &structured_data::Block,
    column: &str,
) -> Cell {
    match column {
        "url" => Cell::text(page.url.clone()),
        "ordinal" => Cell::text(block.ordinal.to_string()).mono(),
        "syntax" => {
            let label = block.syntax.short_label();
            if structured_block_finding(page, block) {
                Cell::text(label).color(k.c.danger.fg)
            } else if structured_block_incomplete(page, block) {
                Cell::text(label).color(k.c.warning.fg)
            } else {
                Cell::text(label).muted()
            }
        }
        "root" => Cell::text(block.root.label()).muted(),
        "types" => Cell::text(block.types.len().to_string()).mono(),
        "duplicates" => Cell::text(block.duplicate_count.to_string()).mono(),
        "coverage" => {
            let label = page.structured.inspection.label();
            if matches!(
                page.structured.inspection,
                structured_data::InspectionCoverage::Limited
                    | structured_data::InspectionCoverage::Cancelled
            ) {
                Cell::text(label).color(k.c.warning.fg)
            } else {
                Cell::text(label).muted()
            }
        }
        _ => Cell::text(""),
    }
}

enum StructuredSelection<'a> {
    Page(&'a Page),
    Block(&'a Page, &'a structured_data::Block),
}

fn selected_structured(state: &State) -> Option<StructuredSelection<'_>> {
    let id = state.view().selected.as_deref()?;
    let row = (0..visible_len(state)).find(|row| visible_id_ref(state, *row) == Some(id))?;
    match state.structured_subview {
        StructuredView::Pages => {
            let index = *state.structured_pages_visible.get(row)?;
            state.pages.get(index).map(StructuredSelection::Page)
        }
        StructuredView::Blocks => {
            let index = *state.structured_block_visible.get(row)?;
            let row = *state.structured_blocks.get(index)?;
            let page = state.pages.get(row.page)?;
            let block = page.structured.blocks.get(row.block)?;
            Some(StructuredSelection::Block(page, block))
        }
    }
}

fn structured_type_window(k: &Kit, types: &[structured_data::TypeOccurrence], page: usize) -> El {
    let total = types.len();
    let (start, end) = relation_window(page, total);
    let mut block = col().w_full().min_w(0.0).gap(3.0).child(
        row()
            .w_full()
            .gap(8.0)
            .center_y()
            .child(micro(k, "Literal types observed"))
            .child(el().grow(1.0))
            .child(
                text(format!("Showing {}–{} of {}", start + 1, end, total))
                    .font(k.ty.text_xsmall)
                    .color(k.c.text_muted),
            ),
    );
    for item in types.iter().skip(start).take(end - start) {
        block = block.child(value_with_copy(
            k,
            &item.path,
            &format!(
                "{}{}",
                item.value,
                if item.value_truncated || item.path_truncated {
                    " · shortened"
                } else {
                    ""
                }
            ),
            "Copy literal type",
        ));
    }
    if total > RELATION_PAGE {
        block = block.child(
            row()
                .w_full()
                .gap(6.0)
                .child(
                    Button::new("Previous")
                        .variant(ButtonVariant::GhostMuted)
                        .control_size(ControlSize::Small)
                        .disabled(page == 0)
                        .on_press(|state: &mut State| {
                            state.relation_pages.structured_types =
                                state.relation_pages.structured_types.saturating_sub(1);
                        })
                        .build(k),
                )
                .child(
                    Button::new("Next")
                        .variant(ButtonVariant::GhostMuted)
                        .control_size(ControlSize::Small)
                        .disabled(end >= total)
                        .on_press(|state: &mut State| {
                            state.relation_pages.structured_types =
                                state.relation_pages.structured_types.saturating_add(1);
                        })
                        .build(k),
                ),
        );
    }
    block
}

fn structured_duplicate_window(
    k: &Kit,
    duplicates: &[structured_data::DuplicateKey],
    total: usize,
    page: usize,
) -> El {
    let (start, end) = relation_window(page, duplicates.len());
    let mut block = col().w_full().min_w(0.0).gap(3.0).child(
        row()
            .w_full()
            .gap(8.0)
            .center_y()
            .child(micro(k, "Duplicate keys"))
            .child(el().grow(1.0))
            .child(
                text(format!(
                    "{} observed · showing {}–{} of {} retained",
                    total,
                    start + 1,
                    end,
                    duplicates.len()
                ))
                .font(k.ty.text_xsmall)
                .color(k.c.text_muted),
            ),
    );
    for item in duplicates.iter().skip(start).take(end - start) {
        block = block.child(value_with_copy(
            k,
            &item.path,
            &format!("{} is repeated", item.key),
            "Copy duplicate key",
        ));
    }
    if duplicates.len() > RELATION_PAGE {
        block = block.child(
            row()
                .w_full()
                .gap(6.0)
                .child(
                    Button::new("Previous")
                        .variant(ButtonVariant::GhostMuted)
                        .control_size(ControlSize::Small)
                        .disabled(page == 0)
                        .on_press(|state: &mut State| {
                            state.relation_pages.structured_duplicates =
                                state.relation_pages.structured_duplicates.saturating_sub(1);
                        })
                        .build(k),
                )
                .child(
                    Button::new("Next")
                        .variant(ButtonVariant::GhostMuted)
                        .control_size(ControlSize::Small)
                        .disabled(end >= duplicates.len())
                        .on_press(|state: &mut State| {
                            state.relation_pages.structured_duplicates =
                                state.relation_pages.structured_duplicates.saturating_add(1);
                        })
                        .build(k),
                ),
        );
    }
    block
}

fn structured_block_list(k: &Kit, page: &Page) -> El {
    let blocks = &page.structured.blocks;
    if blocks.is_empty() {
        return col();
    }
    let mut list = col().w_full().min_w(0.0).gap(1.0).child(micro(k, "Blocks"));
    for (index, block) in blocks.iter().enumerate() {
        let url = page.url.clone();
        let key = format!("{url}#{}", block.ordinal);
        list = list.child(
            Button::new(format!(
                "#{} · {} · {} · {} {}",
                block.ordinal,
                block.syntax.label(),
                block.root.label(),
                block.types.len(),
                if block.types.len() == 1 {
                    "type"
                } else {
                    "types"
                }
            ))
            .variant(ButtonVariant::Ghost)
            .control_size(ControlSize::Small)
            .on_press(move |state: &mut State| {
                state.structured_subview = StructuredView::Blocks;
                state.structured_blocks_view.query.replace_text(&url);
                state.structured_blocks_view.filter = CheckFilter::All;
                state.view_mut().selected = Some(key.clone());
                refresh_visible_forced(state);
                state.table.select(key.clone());
                state.details_open = true;
            })
            .build(k)
            .w_full()
            .key(format!("structured-open-block-{index}")),
        );
    }
    list
}

fn structured_raw_viewer(k: &Kit, block: &structured_data::Block) -> El {
    let line = block.error.as_ref().map_or(1, |error| error.line);
    if block.raw_retained {
        let (excerpt, start, end, total) = structured_data::raw_excerpt(&block.raw, line);
        if total == 0 {
            return col().w_full().min_w(0.0).gap(3.0).child(muted_note(
                k,
                "This is an empty inline block; 0 raw bytes were retained.",
            ));
        }
        let mut block_view = col()
            .w_full()
            .min_w(0.0)
            .gap(3.0)
            .child(
                row()
                    .w_full()
                    .gap(8.0)
                    .center_y()
                    .child(micro(k, "Retained JSON"))
                    .child(el().grow(1.0))
                    .child(
                        text(format!(
                            "lines {}–{} of {} · {} bytes",
                            start, end, total, block.raw_bytes
                        ))
                        .font(k.ty.text_xsmall)
                        .color(k.c.text_muted),
                    )
                    .child(copy_icon(k, "Copy retained JSON", block.raw.to_string())),
            )
            .child(
                text(excerpt)
                    .font(TextStyle::new(11.0, 400.0).mono())
                    .color(k.c.text_base)
                    .wrap()
                    .w_full(),
            );
        if total > (end - start + 1) {
            block_view = block_view.child(muted_note(
                k,
                "This is a bounded excerpt centered on the diagnostic. Copy retained JSON copies the whole retained block, not just this excerpt.",
            ));
        }
        block_view
    } else {
        col().w_full().min_w(0.0).gap(3.0).child(muted_note(
            k,
            "Raw JSON was not retained for this block, so no raw copy is offered.",
        ))
    }
}

fn structured_detail(k: &Kit, state: &State) -> El {
    let panel = col()
        .key("detail")
        .w(320.0)
        .h_full()
        .gap(10.0)
        .px(14.0)
        .py(12.0)
        .border_sides([0.0, 0.0, 0.0, 1.0], k.c.border_weak);
    let Some(selection) = selected_structured(state) else {
        return panel.child(micro(k, "Structured data")).child(
            text("Select a page or retained block to inspect its JSON-LD evidence.")
                .font(k.ty.body)
                .color(k.c.text_muted)
                .wrap()
                .w_full(),
        );
    };
    let primary = match &selection {
        StructuredSelection::Page(page) => page.url.clone(),
        StructuredSelection::Block(page, _) => page.url.clone(),
    };
    let position = state
        .table
        .cursor()
        .and_then(|id| (0..visible_len(state)).find(|row| visible_id_ref(state, *row) == Some(id)));
    let prev = Button::new("Previous")
        .variant(ButtonVariant::GhostMuted)
        .control_size(ControlSize::Small)
        .disabled(position.is_none_or(|position| position == 0))
        .on_press_tx(|state: &mut State, tx: &mut Tx| move_selection(state, tx, -1))
        .build(k)
        .key("detail-prev");
    let next = Button::new("Next")
        .variant(ButtonVariant::GhostMuted)
        .control_size(ControlSize::Small)
        .disabled(position.is_none_or(|position| position + 1 >= visible_len(state)))
        .on_press_tx(|state: &mut State, tx: &mut Tx| move_selection(state, tx, 1))
        .build(k)
        .key("detail-next");
    let close = IconButton::new(k.glyph.close)
        .variant(IconButtonVariant::GhostMuted)
        .label("Close structured-data details")
        .on_press(|state: &mut State| state.details_open = false)
        .build(k)
        .key("detail-close");
    let mut body = col()
        .key("structured-detail-body")
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .gap(10.0)
        .scroll(ScrollSpec {
            stick_bottom: false,
        });
    match selection {
        StructuredSelection::Page(page) => {
            let report = &page.structured;
            body = body
                .child(
                    text("JSON-LD page evidence")
                        .font(k.ty.body_medium)
                        .color(k.c.text_base),
                )
                .child(value_with_copy(k, "URL", &page.url, "Copy URL"))
                .child(value_with_copy(
                    k,
                    "Capture",
                    &report.capture_label(),
                    "Copy capture",
                ))
                .child(value_with_copy(
                    k,
                    "Inspection",
                    report.inspection.label(),
                    "Copy inspection",
                ))
                .child(value_with_copy(
                    k,
                    "Blocks",
                    &format!(
                        "{} observed · {} inspected · {} retained · {} skipped",
                        report.blocks_observed_label(),
                        report.blocks_inspected,
                        report.blocks_retained,
                        report.blocks_skipped
                    ),
                    "Copy block counts",
                ))
                .child(value_with_copy(
                    k,
                    "Literal types observed",
                    &report.literal_type_label(),
                    "Copy literal type count",
                ))
                .child(value_with_copy(
                    k,
                    "Duplicate keys",
                    &format!(
                        "{} {} · {} observed in {} {}",
                        report.duplicate_diagnostics,
                        if report.duplicate_diagnostics == 1 {
                            "retained diagnostic"
                        } else {
                            "retained diagnostics"
                        },
                        report.duplicate_diagnostics + report.duplicate_diagnostics_dropped,
                        report.duplicate_blocks(),
                        if report.duplicate_blocks() == 1 {
                            "block"
                        } else {
                            "blocks"
                        }
                    ),
                    "Copy duplicate-key counts",
                ));
            if !report.capture_reason.is_empty() {
                body = body.child(muted_note(k, report.capture_reason.as_ref()));
            }
            if !report.inspection_reason.is_empty() {
                body = body.child(muted_note(k, report.inspection_reason.as_ref()));
            }
            if report.can_assert_absence() {
                body = body.child(muted_note(
                    k,
                    "No JSON-LD blocks found in this complete capture. Microdata and RDFa are outside this inventory.",
                ));
            }
            for limitation in &report.limitations {
                body = body.child(muted_note(k, limitation.as_ref()));
            }
            body = body.child(muted_note(
                k,
                "Literal types are observed strings. Context aliases, remote contexts and value payloads are not expanded; this is not schema.org validation or a Google eligibility result.",
            ));
            let types = report.iter_types().cloned().collect::<Vec<_>>();
            if !types.is_empty() {
                body = body.child(el().w_full().h(1.0).fill(k.c.border_weak));
                body = body.child(structured_type_window(
                    k,
                    &types,
                    state.relation_pages.structured_types,
                ));
            }
            body = body.child(el().w_full().h(1.0).fill(k.c.border_weak));
            body = body.child(structured_block_list(k, page));
        }
        StructuredSelection::Block(page, block) => {
            let report = &page.structured;
            body = body
                .child(
                    text(format!("JSON-LD block #{}", block.ordinal))
                        .font(k.ty.body_medium)
                        .color(k.c.text_base),
                )
                .child(value_with_copy(k, "URL", &page.url, "Copy URL"))
                .child(value_with_copy(
                    k,
                    "Capture",
                    &report.capture_label(),
                    "Copy capture",
                ))
                .child(value_with_copy(
                    k,
                    "Syntax",
                    block.syntax.label(),
                    "Copy syntax outcome",
                ))
                .child(value_with_copy(
                    k,
                    "Root shape",
                    block.root.label(),
                    "Copy root shape",
                ))
                .child(value_with_copy(
                    k,
                    "Inventory",
                    block.inventory.label(),
                    "Copy inventory state",
                ));
            if !block.script_id.is_empty() {
                body = body.child(value_with_copy(
                    k,
                    "Script ID",
                    &block.script_id,
                    "Copy script ID",
                ));
            }
            if !block.declared_type.is_empty() {
                body = body.child(value_with_copy(
                    k,
                    "Declared type",
                    &block.declared_type,
                    "Copy declared type",
                ));
            }
            if !block.src.is_empty() {
                body = body.child(value_with_copy(
                    k,
                    "Src (not fetched)",
                    &block.src,
                    "Copy external src",
                ));
            }
            if let Some(error) = &block.error {
                body = body
                    .child(
                        text(error.message.to_string())
                            .font(k.ty.text_small)
                            .color(if error.category == structured_data::ErrorCategory::Limit {
                                k.c.warning.fg
                            } else {
                                k.c.danger.fg
                            })
                            .wrap()
                            .w_full(),
                    )
                    .child(value_with_copy(
                        k,
                        "Location in block",
                        &format!(
                            "line {} · byte column {} · {}",
                            error.line,
                            error.column,
                            error.category.label()
                        ),
                        "Copy diagnostic location",
                    ));
            }
            for limitation in &block.limitations {
                body = body.child(muted_note(k, limitation.as_ref()));
            }
            body = body.child(muted_note(
                k,
                "Literal types are observed strings. Context aliases, remote contexts and value payloads are not expanded; this is not schema.org validation or a Google eligibility result.",
            ));
            if !block.types.is_empty() {
                body = body.child(el().w_full().h(1.0).fill(k.c.border_weak));
                body = body.child(structured_type_window(
                    k,
                    &block.types,
                    state.relation_pages.structured_types,
                ));
            }
            if !block.ids.is_empty() {
                body = body.child(el().w_full().h(1.0).fill(k.c.border_weak));
                body = body.child(
                    col()
                        .w_full()
                        .gap(3.0)
                        .child(micro(k, "Literal @id values"))
                        .children(block.ids.iter().take(RELATION_PAGE).map(|item| {
                            value_with_copy(k, &item.path, &item.value, "Copy literal @id")
                        })),
                );
            }
            if block.duplicate_count > 0 {
                body = body.child(el().w_full().h(1.0).fill(k.c.border_weak));
                body = body.child(structured_duplicate_window(
                    k,
                    &block.duplicates,
                    block.duplicate_count,
                    state.relation_pages.structured_duplicates,
                ));
            }
            body = body.child(el().w_full().h(1.0).fill(k.c.border_weak));
            body = body.child(structured_raw_viewer(k, block));
        }
    }
    let open = IconButton::new(&OPEN_LINK)
        .variant(IconButtonVariant::GhostMuted)
        .label("Open page in browser")
        .on_press_tx({
            let url = primary.clone();
            move |_: &mut State, tx: &mut Tx| {
                let _ = tx.open_url(&url);
            }
        })
        .build(k);
    panel
        .child(
            row()
                .w_full()
                .center_y()
                .gap(4.0)
                .child(micro(k, "Structured data"))
                .child(el().grow(1.0))
                .child(prev)
                .child(next)
                .child(close),
        )
        .child(
            row()
                .w_full()
                .center_y()
                .gap(6.0)
                .child(
                    text(primary.clone())
                        .font(k.ty.text_small)
                        .color(k.c.text_muted)
                        .grow(1.0)
                        .min_w(0.0)
                        .truncate()
                        .help(primary),
                )
                .child(open),
        )
        .child(el().w_full().h(1.0).fill(k.c.border_weak))
        .child(body)
}

fn capture_label_for_content(stage: EvidenceStage, scope: Option<content::ContentScope>) -> String {
    format!(
        "{} · {}",
        stage.label(),
        scope.map_or("—", content::ContentScope::label)
    )
}

fn link_table(k: &Kit, state: &State) -> El {
    let kit = k.clone();
    Table::new(
        |state: &State| &state.table,
        |state: &mut State| &mut state.table,
        |state: &State| state.link_visible.len(),
        |state: &State, row| Cow::Borrowed(visible_id_ref(state, row).unwrap_or("")),
    )
    .name("Link evidence")
    .style(table_style(k))
    .zebra(false)
    .column(
        TableColumn::new("source", "SOURCE")
            .flex(1.3)
            .min(150.0)
            .sortable(),
    )
    .column(
        TableColumn::new("destination", "DESTINATION")
            .flex(1.6)
            .min(170.0)
            .sortable(),
    )
    .column(
        TableColumn::new("anchor", "ANCHOR")
            .flex(1.1)
            .min(110.0)
            .sortable(),
    )
    .column(
        TableColumn::new("status", "HTTP")
            .width(70.0)
            .align(Align::End)
            .sortable(),
    )
    .column(TableColumn::new("state", "STATE").width(112.0).sortable())
    .on_sort(|state: &mut State, column, dir, _| set_link_sort(state, column, dir))
    .on_select(|state: &mut State, id, _tx| {
        state.link_view.selected = Some(id.to_string());
        state.details_open = true;
    })
    .cell(move |state: &State, row, column| {
        let Some(occurrence) = link_occurrence_at(state, row) else {
            return Cell::text("");
        };
        cell_link_occurrence(&kit, state, occurrence, column)
    })
    .build(state, k)
}

fn cell_link_occurrence(k: &Kit, state: &State, occurrence: &LinkOccurrence, column: &str) -> Cell {
    match column {
        "source" => Cell::text(occurrence.source.clone()),
        "destination" => Cell::text(occurrence.resolved.clone()),
        "anchor" => Cell::text(occurrence.anchor.clone()),
        "status" => match link_status(state, occurrence) {
            Some(status) => Cell::text(status.to_string()).mono(),
            None => Cell::text("—").mono().muted(),
        },
        "state" => {
            let label = link_state_label(state, occurrence);
            let color = if link_is_finding(state, occurrence) {
                k.c.danger.fg
            } else if link_is_incomplete(state, occurrence) {
                k.c.warning.fg
            } else {
                k.c.text_muted
            };
            Cell::text(label).color(color)
        }
        _ => Cell::text(""),
    }
}

fn list_entry_at(state: &State, row: usize) -> Option<&url_list::Entry> {
    state
        .list_visible
        .get(row)
        .and_then(|index| state.list_coverage.get(*index))
}

fn selected_list_entry(state: &State) -> Option<&url_list::Entry> {
    let source_row = state.list_view.selected.as_deref()?.parse::<u64>().ok()?;
    state
        .list_coverage
        .iter()
        .find(|entry| entry.source_row == source_row)
}

fn coverage_table(k: &Kit, state: &State) -> El {
    let kit = k.clone();
    Table::new(
        |state: &State| &state.table,
        |state: &mut State| &mut state.table,
        |state: &State| state.list_visible.len(),
        |state: &State, row| Cow::Borrowed(list_visible_id_ref(state, row).unwrap_or("")),
    )
    .name("URL list coverage")
    .style(table_style(k))
    .zebra(false)
    .column(
        TableColumn::new("source", "ROW")
            .width(88.0)
            .align(Align::End)
            .sortable(),
    )
    .column(
        TableColumn::new("original", "ORIGINAL VALUE")
            .flex(1.5)
            .min(150.0)
            .sortable(),
    )
    .column(
        TableColumn::new("normalized", "NORMALIZED URL")
            .flex(1.5)
            .min(150.0)
            .sortable(),
    )
    .column(
        TableColumn::new("outcome", "OUTCOME")
            .width(126.0)
            .sortable(),
    )
    .column(
        TableColumn::new("status", "HTTP")
            .width(76.0)
            .align(Align::End)
            .sortable(),
    )
    .column(
        TableColumn::new("final", "FINAL URL")
            .flex(1.4)
            .min(140.0)
            .sortable(),
    )
    .column(
        TableColumn::new("duplicate", "DUP OF")
            .width(82.0)
            .align(Align::End)
            .sortable(),
    )
    .column(
        TableColumn::new("reason", "REASON")
            .flex(1.4)
            .min(140.0)
            .sortable(),
    )
    .on_sort(|state: &mut State, column, dir, _| set_list_sort(state, column, dir))
    .on_select(|state: &mut State, id, _tx| {
        state.list_view.selected = Some(id.to_string());
        state.details_open = true;
    })
    .cell(move |state: &State, row, column| {
        let Some(entry) = list_entry_at(state, row) else {
            return Cell::text("");
        };
        cell_list_entry(&kit, entry, column)
    })
    .build(state, k)
}

fn cell_list_entry(k: &Kit, entry: &url_list::Entry, column: &str) -> Cell {
    match column {
        "source" => Cell::text(entry.source_row.to_string()).mono(),
        "original" => Cell::text(entry.original.clone()),
        "normalized" => Cell::text(entry.normalized.clone()),
        "outcome" => {
            let color = if entry.outcome.is_finding() {
                k.c.danger.fg
            } else if entry.outcome.is_incomplete() {
                k.c.warning.fg
            } else if matches!(
                entry.outcome,
                ListOutcome::Duplicate | ListOutcome::Invalid | ListOutcome::OutOfScope
            ) {
                k.c.text_faint
            } else {
                k.c.text_muted
            };
            Cell::text(entry.outcome.label()).color(color)
        }
        "status" => {
            if entry.status == 0 {
                Cell::text("—").mono().muted()
            } else {
                status_cell(k, entry.status)
            }
        }
        "final" => Cell::text(entry.final_url.clone()),
        "duplicate" => entry.duplicate_of.map_or_else(
            || Cell::text("—").mono().muted(),
            |row| Cell::text(row.to_string()).mono(),
        ),
        "reason" => {
            if entry.reason.is_empty() {
                Cell::text("").muted()
            } else {
                Cell::text(entry.reason.clone())
            }
        }
        _ => Cell::text(""),
    }
}

fn coverage_summary(k: &Kit, state: &State) -> El {
    if state.list_prepare.is_some() {
        return row()
            .key("coverage-summary")
            .w_full()
            .px(GUTTER)
            .py(6.0)
            .center_y()
            .child(
                text(format!(
                    "Preparing coverage for {} submitted rows…",
                    state.run.as_ref().map_or(0, |run| run.list_total)
                ))
                .font(k.ty.text_xsmall)
                .color(k.c.text_muted)
                .grow(1.0)
                .min_w(0.0)
                .truncate(),
            );
    }
    let mut checked = 0;
    let mut failed = 0;
    let mut blocked = 0;
    let mut unchecked = 0;
    let mut duplicate = 0;
    let mut invalid = 0;
    let mut out_of_scope = 0;
    for entry in &state.list_coverage {
        match entry.outcome {
            ListOutcome::Checked => checked += 1,
            ListOutcome::Failed => failed += 1,
            ListOutcome::Blocked => blocked += 1,
            ListOutcome::Unchecked => unchecked += 1,
            ListOutcome::Duplicate => duplicate += 1,
            ListOutcome::Invalid => invalid += 1,
            ListOutcome::OutOfScope => out_of_scope += 1,
            ListOutcome::Eligible => unchecked += 1,
        }
    }
    let mut facts =
        format!("{checked} checked · {failed} failed · {blocked} blocked · {unchecked} unchecked");
    if duplicate + invalid + out_of_scope > 0 {
        facts.push_str(&format!(
            " · {duplicate} duplicate · {invalid} invalid · {out_of_scope} out of scope"
        ));
    }
    row()
        .key("coverage-summary")
        .w_full()
        .px(GUTTER)
        .py(6.0)
        .gap(8.0)
        .center_y()
        .child(
            text(facts)
                .font(k.ty.text_xsmall)
                .color(if failed + blocked + unchecked > 0 {
                    k.c.warning.fg
                } else {
                    k.c.text_muted
                })
                .grow(1.0)
                .min_w(0.0)
                .truncate(),
        )
}

fn sitemap_table(k: &Kit, state: &State) -> El {
    let kit = k.clone();
    match state.sitemap_view {
        SitemapView::Urls => Table::new(
            |state: &State| &state.table,
            |state: &mut State| &mut state.table,
            |state: &State| state.sitemap_visible.len(),
            |state: &State, row| Cow::Borrowed(visible_id_ref(state, row).unwrap_or("")),
        )
        .name("Sitemap URLs")
        .style(table_style(k))
        .zebra(false)
        .column(
            TableColumn::new("url", "ADDRESS")
                .flex(2.4)
                .min(180.0)
                .sortable(),
        )
        .column(TableColumn::new("state", "STATE").width(118.0).sortable())
        .column(
            TableColumn::new("status", "STATUS")
                .width(90.0)
                .align(Align::End)
                .sortable(),
        )
        .column(
            TableColumn::new("source", "SOURCE")
                .flex(1.2)
                .min(120.0)
                .sortable(),
        )
        .column(
            TableColumn::new("issue", "ISSUE")
                .flex(1.8)
                .min(160.0)
                .sortable(),
        )
        .on_sort(|state: &mut State, column, dir, _| set_sitemap_sort(state, column, dir))
        .on_select(|state: &mut State, id, _tx| {
            sync_relation_selection(state, Some(id));
            state.view_mut().selected = Some(id.to_string());
            state.details_open = true;
        })
        .cell(move |state: &State, row, column| {
            let Some(entry) = state
                .sitemap_visible
                .get(row)
                .and_then(|index| state.sitemap.urls.get(*index))
            else {
                return Cell::text("");
            };
            cell_sitemap_url(&kit, entry, column)
        })
        .build(state, k),
        SitemapView::Files => Table::new(
            |state: &State| &state.table,
            |state: &mut State| &mut state.table,
            |state: &State| state.sitemap_file_visible.len(),
            |state: &State, row| Cow::Borrowed(visible_id_ref(state, row).unwrap_or("")),
        )
        .name("Sitemap files")
        .style(table_style(k))
        .zebra(false)
        .column(
            TableColumn::new("url", "ADDRESS")
                .flex(2.4)
                .min(180.0)
                .sortable(),
        )
        .column(TableColumn::new("origin", "ORIGIN").width(100.0))
        .column(TableColumn::new("state", "STATE").width(118.0).sortable())
        .column(
            TableColumn::new("status", "STATUS")
                .width(90.0)
                .align(Align::End)
                .sortable(),
        )
        .column(
            TableColumn::new("urls", "URLS")
                .width(84.0)
                .align(Align::End)
                .sortable(),
        )
        .column(
            TableColumn::new("issue", "ISSUE")
                .flex(1.8)
                .min(160.0)
                .sortable(),
        )
        .on_sort(|state: &mut State, column, dir, _| set_sitemap_sort(state, column, dir))
        .on_select(|state: &mut State, id, _tx| {
            sync_relation_selection(state, Some(id));
            state.view_mut().selected = Some(id.to_string());
            state.details_open = true;
        })
        .cell(move |state: &State, row, column| {
            let Some(file) = state
                .sitemap_file_visible
                .get(row)
                .and_then(|index| state.sitemap.files.get(*index))
            else {
                return Cell::text("");
            };
            cell_sitemap_file(&kit, file, column)
        })
        .build(state, k),
    }
}

fn cell_sitemap_url(k: &Kit, entry: &SitemapUrl, column: &str) -> Cell {
    match column {
        "url" => Cell::text(entry.url.clone()),
        "state" => url_state_cell(k, entry.state),
        "status" => {
            if entry.status == 0 {
                Cell::text("—").mono().muted()
            } else {
                status_cell(k, entry.status)
            }
        }
        "source" => Cell::text(source_label(&entry.sources)).muted(),
        "issue" => {
            if entry.state == UrlState::Checked
                && !entry.issue.is_empty()
                && !entry.assessment.needs_attention()
            {
                // Informational context, such as a successful non-HTML response. It stays
                // readable but muted because it is not an issue.
                Cell::text(entry.issue.clone()).muted()
            } else {
                issue_cell(k, &entry.issue)
            }
        }
        _ => Cell::text(""),
    }
}

fn cell_sitemap_file(k: &Kit, file: &SitemapFile, column: &str) -> Cell {
    match column {
        "url" => Cell::text(file.url.clone()),
        "origin" => Cell::text(file.origin.label()).muted(),
        "state" => file_state_cell(k, file.state),
        "status" => {
            if file.status == 0 {
                Cell::text("—").mono().muted()
            } else {
                status_cell(k, file.status)
            }
        }
        "urls" => Cell::text(file.urls.to_string()).mono().muted(),
        "issue" if file.state == FileState::Absent => Cell::text(&file.issue).muted(),
        "issue" => issue_cell(k, &file.issue),
        _ => Cell::text(""),
    }
}

fn url_state_cell(k: &Kit, state: UrlState) -> Cell {
    let color = match state {
        UrlState::Checked => k.c.text_muted,
        UrlState::Blocked => k.c.danger.fg,
        UrlState::Pending | UrlState::Skipped | UrlState::NotChecked => k.c.warning.fg,
    };
    Cell::text(state.label()).color(color)
}

fn file_state_cell(k: &Kit, state: FileState) -> Cell {
    let color = match state {
        FileState::Ok => k.c.text_muted,
        FileState::Error => k.c.danger.fg,
        FileState::Absent | FileState::Skipped | FileState::Pending => k.c.warning.fg,
    };
    Cell::text(state.label()).color(color)
}

fn source_label(sources: &[String]) -> String {
    match sources {
        [] => "—".into(),
        [one] => file_path(one),
        many if many.len() == 2 => format!("2 files · {}", file_path(&many[0])),
        many => format!("{} files", many.len()),
    }
}

fn file_path(url: &str) -> String {
    let rest = url.split_once("://").map(|(_, rest)| rest).unwrap_or(url);
    match rest.split_once('/') {
        Some((_, path)) => format!("/{path}"),
        None => rest.to_string(),
    }
}

fn table_style(k: &Kit) -> TableStyle {
    let mut style = TableStyle::from_kit(k);
    style.row_height = 30.0;
    style.header_height = 32.0;
    style.cell_pad = GUTTER;
    style.font = k.ty.text_small;
    style.mono = k.ty.mono;
    style.header_font = k.ty.small;
    style.text = k.c.text_base;
    style.muted = k.c.text_muted;
    style.header_text = k.c.text_muted;
    style.rule = k.c.border_weak;
    style.selected = k.alpha(k.c.text_base, if k.dark { 0.08 } else { 0.06 });
    style.stripe = k.alpha(k.c.text_base, if k.dark { 0.03 } else { 0.02 });
    style
}

/// The structured-data tables carry six short columns; the standard gutter leaves each one
/// too narrow at the 880px minimum when the inspector is open.
fn structured_table_style(k: &Kit) -> TableStyle {
    let mut style = table_style(k);
    style.cell_pad = 10.0;
    style
}

fn cell(k: &Kit, tab: Tab, page: &Page, audit: &Audit, column: &str) -> Cell {
    match (tab, column) {
        (_, "url") => Cell::text(page.url.clone()),
        (_, "status") => status_cell(k, page.status),
        (Tab::Internal, "indexability") => Cell::text(page.indexability.label.text())
            .color(label_color(k, page.indexability.label)),
        (Tab::Internal, "words") => len_cell(page.words, auditable(page)),
        (Tab::Titles, "title") => Cell::text(dash(&page.title)),
        (Tab::Titles, "len") => len_cell(
            page.title.chars().count(),
            auditable(page) || !page.title.is_empty(),
        ),
        (Tab::Meta, "meta") => Cell::text(dash(&page.meta_description)),
        (Tab::Meta, "len") => len_cell(
            page.meta_description.chars().count(),
            auditable(page) || !page.meta_description.is_empty(),
        ),
        (Tab::H1, "h1") => Cell::text(dash(&page.h1())),
        (Tab::H1, "count") => len_cell(page.h1s.len(), auditable(page)),
        (Tab::Response, "type") => Cell::text(mime(&page.content_type)).muted(),
        (Tab::Canonical, "canonical") => Cell::text(dash(&page.canonical)),
        (Tab::Images, "images") => len_cell(page.images, auditable(page)),
        (Tab::Images, "missing_alt") => len_cell(page.images_missing_alt, auditable(page)),
        (Tab::Links, "inbound") => len_cell(audit.inbound(page), true),
        (Tab::Links, "outbound") => len_cell(page.links.len(), auditable(page)),
        (_, "issue") => match row_issue(tab, page, audit) {
            RowIssue::Unclaimed => Cell::text("—").muted(),
            RowIssue::Checked(_) if tab == Tab::Canonical => {
                canonical_issue_cell(k, &canonical_issue(page))
            }
            RowIssue::Checked(issue) => issue_cell(k, &issue),
        },
        _ => Cell::text(""),
    }
}

fn len_cell(n: usize, known: bool) -> Cell {
    Cell::text(if known { n.to_string() } else { "—".into() })
        .mono()
        .muted()
}

fn status_cell(k: &Kit, status: u16) -> Cell {
    let (label, color, flagged) = match status {
        0 => ("ERR".to_string(), k.c.danger.fg, true),
        200..=299 => (status.to_string(), k.c.text_muted, false),
        300..=399 => (status.to_string(), k.c.warning.fg, true),
        _ => (status.to_string(), k.c.danger.fg, true),
    };
    if flagged {
        Cell::el(
            row()
                .gap(7.0)
                .center_y()
                .child(dot(color))
                .child(text(label).font(k.ty.mono).color(color)),
        )
    } else {
        Cell::text(label).mono().muted()
    }
}

fn label_color(k: &Kit, label: Label) -> Color {
    match label {
        Label::FetchFailed | Label::HttpError | Label::Noindex => k.c.danger.fg,
        Label::Redirect | Label::ReviewCanonical | Label::CanonicalElsewhere => k.c.warning.fg,
        Label::NotAssessed => k.c.text_muted,
        Label::NoBlockFound => k.c.success.fg,
    }
}

fn canonical_issue_cell(k: &Kit, issue: &str) -> Cell {
    if issue.is_empty() {
        Cell::text("OK").muted()
    } else {
        // Missing, repeated, malformed and elsewhere canonicals are all preferences or
        // absences, not proof that a URL cannot be indexed.
        Cell::text(issue).color(k.c.warning.fg)
    }
}

fn issue_cell(k: &Kit, issue: &str) -> Cell {
    if issue.is_empty() {
        Cell::text("OK").muted()
    } else {
        let color = if issue.starts_with("Missing")
            || issue.contains("error")
            || issue.starts_with("Noindex")
            || issue.starts_with("Not ")
        {
            k.c.danger.fg
        } else {
            k.c.warning.fg
        };
        Cell::text(issue).color(color)
    }
}

fn selected_page(state: &State) -> Option<&Page> {
    state
        .view()
        .selected
        .as_deref()
        .and_then(|id| page_by_url(state, id))
}

enum AccessibilitySelection<'a> {
    Page(&'a Page),
    Rule(&'a AccessibilityRuleRow),
}

fn selected_accessibility(state: &State) -> Option<AccessibilitySelection<'_>> {
    let id = state.view().selected.as_deref()?;
    let row = (0..visible_len(state)).find(|row| visible_id_ref(state, *row) == Some(id))?;
    match state.accessibility_view {
        AccessibilityView::Pages => {
            let index = *state.accessibility_pages_visible.get(row)?;
            state.pages.get(index).map(AccessibilitySelection::Page)
        }
        AccessibilityView::Rules => {
            let index = *state.accessibility_rule_visible.get(row)?;
            state
                .accessibility_rule_rows
                .get(index)
                .map(AccessibilitySelection::Rule)
        }
    }
}

fn open_accessibility_page(state: &mut State, url: String) {
    state.internal_view = InternalView::Accessibility;
    state.accessibility_view = AccessibilityView::Pages;
    state.accessibility_pages_view.query.replace_text("");
    state.accessibility_pages_view.filter = CheckFilter::All;
    state.accessibility_pages_view.selected = Some(url);
    let (column, direction) = state.accessibility_pages_view.sort.clone();
    state.table.set_sort(column, direction);
    refresh_visible_forced(state);
}

fn accessibility_detail(k: &Kit, state: &State) -> El {
    let panel = col()
        .key("detail")
        .w(320.0)
        .h_full()
        .gap(10.0)
        .px(14.0)
        .py(12.0)
        .border_sides([0.0, 0.0, 0.0, 1.0], k.c.border_weak);
    let Some(selection) = selected_accessibility(state) else {
        return panel.child(micro(k, "Accessibility")).child(
            text("Select a page or rule group to inspect its automated accessibility evidence.")
                .font(k.ty.body)
                .color(k.c.text_muted)
                .wrap()
                .w_full(),
        );
    };
    let primary = match &selection {
        AccessibilitySelection::Page(page) => page.url.clone(),
        AccessibilitySelection::Rule(rule) => format!("{} · {}", rule.kind.label(), rule.rule_id),
    };
    let position = state
        .table
        .cursor()
        .and_then(|id| (0..visible_len(state)).find(|row| visible_id_ref(state, *row) == Some(id)));
    let prev = Button::new("Previous")
        .variant(ButtonVariant::GhostMuted)
        .control_size(ControlSize::Small)
        .disabled(position.is_none_or(|position| position == 0))
        .on_press_tx(|state: &mut State, tx: &mut Tx| move_selection(state, tx, -1))
        .build(k)
        .key("detail-prev");
    let next = Button::new("Next")
        .variant(ButtonVariant::GhostMuted)
        .control_size(ControlSize::Small)
        .disabled(position.is_none_or(|position| position + 1 >= visible_len(state)))
        .on_press_tx(|state: &mut State, tx: &mut Tx| move_selection(state, tx, 1))
        .build(k)
        .key("detail-next");
    let close = IconButton::new(k.glyph.close)
        .variant(IconButtonVariant::GhostMuted)
        .label("Close accessibility details")
        .on_press(|state: &mut State| state.details_open = false)
        .build(k)
        .key("detail-close");
    let mut body = col()
        .key("accessibility-detail-body")
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .gap(10.0)
        .scroll(ScrollSpec {
            stick_bottom: false,
        });
    match selection {
        AccessibilitySelection::Page(page) => {
            let report = &page.accessibility;
            let scan = &report.scan;
            body = body
                .child(
                    text("Accessibility page evidence")
                        .font(k.ty.body_medium)
                        .color(k.c.text_base),
                )
                .child(value_with_copy(k, "URL", &page.url, "Copy URL"))
                .child(value_with_copy(
                    k,
                    "Execution",
                    report.state().label(),
                    "Copy execution state",
                ));
            if !scan.reason.is_empty() {
                body = body.child(muted_note(k, &scan.reason));
            }
            body = body
                .child(value_with_copy(
                    k,
                    "Engine",
                    &format!("axe {} · {}", scan.engine_version, scan.profile),
                    "Copy engine profile",
                ))
                .child(value_with_copy(
                    k,
                    "Viewport",
                    &scan.viewport.label(),
                    "Copy viewport",
                ));
            if !scan.browser.is_empty() {
                body = body.child(value_with_copy(k, "Browser", &scan.browser, "Copy browser"));
            }
            if scan.scanned_at > 0 {
                body = body.child(value_with_copy(
                    k,
                    "Scanned",
                    &inventory::format_utc(scan.scanned_at),
                    "Copy scan time",
                ));
            }
            body = body.child(value_with_copy(
                k,
                "Outcome rules",
                &format!(
                    "{} violation · {} needs review · {} pass · {} inapplicable",
                    scan.outcome.violation_rules,
                    scan.outcome.incomplete_rules,
                    scan.outcome.pass_rules,
                    scan.outcome.inapplicable_rules
                ),
                "Copy outcome summary",
            ));
            body = body.child(value_with_copy(
                k,
                "Coverage",
                &format!(
                    "{} elements · {} rules retained{} · {} occurrences retained{}{}",
                    scan.preflight_elements
                        .map(|count| count.to_string())
                        .unwrap_or_else(|| "unknown".into()),
                    scan.coverage.rules_retained,
                    scan.coverage
                        .rules_reported
                        .map(|count| format!(" of {count}"))
                        .unwrap_or_default(),
                    scan.coverage.nodes_retained,
                    scan.coverage
                        .nodes_reported
                        .map(|count| format!(" of {count}"))
                        .unwrap_or_default(),
                    if scan.coverage.has_gap() {
                        " · coverage limited"
                    } else {
                        ""
                    }
                ),
                "Copy coverage",
            ));
            if report.zero_violation_all_clear() {
                body = body.child(
                    text("No automated violations found within the declared scope.")
                        .font(k.ty.text_small)
                        .color(k.c.success.fg)
                        .wrap()
                        .w_full(),
                );
            }
            for note in &scan.coverage.notes {
                body = body.child(muted_note(k, note));
            }
            if !scan.selected_rules.is_empty() {
                body = body.child(value_with_copy(
                    k,
                    "Selected rule inventory",
                    &format!(
                        "{}{} rule IDs",
                        scan.selected_rules.len(),
                        if scan.selected_rules_truncated {
                            "+ (truncated)"
                        } else {
                            ""
                        }
                    ),
                    "Copy rule inventory count",
                ));
            }
            let retained_rules = scan
                .rules
                .iter()
                .filter(|rule| !rule.nodes.is_empty())
                .collect::<Vec<_>>();
            if retained_rules.is_empty() {
                body = body.child(muted_note(
                    k,
                    "No affected-node evidence was retained for this page.",
                ));
            } else {
                body = body.child(el().w_full().h(1.0).fill(k.c.border_weak));
                body = body.child(micro(k, "Retained rule groups"));
                for rule in retained_rules {
                    body = body.child(
                        text(format!(
                            "{} · {} — {}",
                            rule.kind.label(),
                            rule.rule_id,
                            rule.title
                        ))
                        .font(k.ty.text_small)
                        .color(if rule.kind == accessibility::ResultKind::Violation {
                            k.c.danger.fg
                        } else {
                            k.c.warning.fg
                        })
                        .wrap()
                        .w_full(),
                    );
                }
            }
            body = body.child(el().w_full().h(1.0).fill(k.c.border_weak));
            body = body.child(muted_note(k, accessibility::SCOPE_NOTE));
        }
        AccessibilitySelection::Rule(rule) => {
            body = body
                .child(
                    text("Accessibility rule group")
                        .font(k.ty.body_medium)
                        .color(k.c.text_base),
                )
                .child(value_with_copy(k, "Rule", &rule.rule_id, "Copy rule ID"))
                .child(value_with_copy(k, "Title", &rule.title, "Copy title"))
                .child(value_with_copy(
                    k,
                    "Description",
                    &rule.description,
                    "Copy description",
                ))
                .child(value_with_copy(
                    k,
                    "Tags",
                    &rule.tags.join(", "),
                    "Copy tags",
                ))
                .child(value_with_copy(
                    k,
                    "Outcome",
                    rule.kind.label(),
                    "Copy outcome",
                ))
                .child(value_with_copy(
                    k,
                    "Impact",
                    rule.impact.label(),
                    "Copy impact",
                ))
                .child(value_with_copy(
                    k,
                    "Affected URLs",
                    &rule.affected.len().to_string(),
                    "Copy affected URL count",
                ))
                .child(value_with_copy(
                    k,
                    "Occurrences",
                    &format!(
                        "{} retained{} · {} reported",
                        rule.occurrences.len(),
                        if rule.nodes_truncated {
                            " · truncated"
                        } else {
                            ""
                        },
                        rule.nodes_reported
                    ),
                    "Copy occurrence count",
                ));
            if rule.fields_truncated || rule.tags_truncated {
                body = body.child(muted_note(
                    k,
                    "Some rule identity, description, help URL or tag text was shortened at a field bound.",
                ));
            }
            if !rule.help_url.is_empty() {
                let url = rule.help_url.clone();
                body = body.child(
                    row()
                        .w_full()
                        .gap(6.0)
                        .center_y()
                        .child(
                            text(rule.help_url.clone())
                                .font(k.ty.text_xsmall)
                                .color(k.c.text_muted)
                                .grow(1.0)
                                .min_w(0.0)
                                .truncate()
                                .help(rule.help_url.clone()),
                        )
                        .child(
                            Button::new("Open help")
                                .variant(ButtonVariant::GhostMuted)
                                .control_size(ControlSize::Small)
                                .on_press_tx(move |_state: &mut State, tx: &mut Tx| {
                                    let _ = tx.open_url(&url);
                                })
                                .build(k),
                        ),
                );
            }
            body = body.child(el().w_full().h(1.0).fill(k.c.border_weak));
            body = body.child(micro(k, "Affected pages"));
            let (start, end) = relation_window(
                state.relation_pages.accessibility_pages,
                rule.affected.len(),
            );
            for page_index in rule.affected.iter().skip(start).take(end - start) {
                let Some(page) = state.pages.get(*page_index) else {
                    continue;
                };
                let count = rule
                    .occurrences
                    .iter()
                    .filter(|(occurrence_page, _, _)| occurrence_page == page_index)
                    .count();
                let url = page.url.clone();
                body = body.child(
                    row()
                        .w_full()
                        .gap(6.0)
                        .center_y()
                        .child(
                            text(page.url.clone())
                                .font(k.ty.text_xsmall)
                                .color(k.c.text_muted)
                                .grow(1.0)
                                .min_w(0.0)
                                .truncate()
                                .help(page.url.clone()),
                        )
                        .child(text(format!("{count}")).font(k.ty.text_xsmall))
                        .child(
                            Button::new("Open page")
                                .variant(ButtonVariant::GhostMuted)
                                .control_size(ControlSize::Small)
                                .on_press(move |state: &mut State| {
                                    open_accessibility_page(state, url.clone());
                                })
                                .build(k),
                        ),
                );
            }
            if rule.affected.len() > RELATION_PAGE {
                body = body.child(
                    row()
                        .w_full()
                        .gap(6.0)
                        .child(
                            Button::new("Previous")
                                .variant(ButtonVariant::GhostMuted)
                                .control_size(ControlSize::Small)
                                .disabled(start == 0)
                                .on_press(|state: &mut State| {
                                    state.relation_pages.accessibility_pages =
                                        state.relation_pages.accessibility_pages.saturating_sub(1);
                                })
                                .build(k),
                        )
                        .child(
                            Button::new("Next")
                                .variant(ButtonVariant::GhostMuted)
                                .control_size(ControlSize::Small)
                                .disabled(end >= rule.affected.len())
                                .on_press(|state: &mut State| {
                                    state.relation_pages.accessibility_pages =
                                        state.relation_pages.accessibility_pages.saturating_add(1);
                                })
                                .build(k),
                        ),
                );
            }
            body = body.child(el().w_full().h(1.0).fill(k.c.border_weak));
            body = body.child(micro(k, "Retained occurrences"));
            for (page, rule_index, node_index) in rule.occurrences.iter().take(10) {
                let Some(report) = state.pages.get(*page).map(|page| &page.accessibility) else {
                    continue;
                };
                let Some(node) = report
                    .scan
                    .rules
                    .get(*rule_index)
                    .and_then(|rule| rule.nodes.get(*node_index))
                else {
                    continue;
                };
                body = body.child(value_with_copy(
                    k,
                    &format!("Target {}", node.ordinal),
                    &node.target_label(),
                    "Copy selector",
                ));
                if !node.html.is_empty() {
                    body = body.child(value_with_copy(
                        k,
                        "Element HTML",
                        &node.html,
                        "Copy element HTML",
                    ));
                }
                if !node.failure.is_empty() {
                    body = body.child(value_with_copy(
                        k,
                        "Failure summary",
                        &node.failure,
                        "Copy failure summary",
                    ));
                }
            }
            if rule.occurrences.len() > 10 {
                body = body.child(muted_note(
                    k,
                    format!(
                        "Showing the first 10 of {} retained occurrences. Export expands every retained occurrence.",
                        rule.occurrences.len()
                    ),
                ));
            }
            body = body.child(muted_note(k, accessibility::SCOPE_NOTE));
        }
    }
    row().w_full().h_full().gap(0.0).child(
        col()
            .w_full()
            .grow(1.0)
            .min_w(0.0)
            .gap(8.0)
            .child(
                row()
                    .w_full()
                    .gap(6.0)
                    .center_y()
                    .child(
                        text(primary)
                            .font(k.ty.body_medium)
                            .color(k.c.text_base)
                            .grow(1.0)
                            .min_w(0.0)
                            .truncate(),
                    )
                    .child(prev)
                    .child(next)
                    .child(close),
            )
            .child(body),
    )
}

fn coverage_detail(k: &Kit, state: &State) -> El {
    let panel = col()
        .key("coverage-detail")
        .w(320.0)
        .h_full()
        .gap(10.0)
        .px(14.0)
        .py(12.0)
        .border_sides([0.0, 0.0, 0.0, 1.0], k.c.border_weak);
    let Some(entry) = selected_list_entry(state) else {
        return panel.child(micro(k, "Input row")).child(
            text("Select a coverage row to inspect its submitted value and final check.")
                .font(k.ty.body)
                .color(k.c.text_muted)
                .wrap()
                .w_full(),
        );
    };
    let mut lines: Vec<String> = Vec::new();
    lines.push(format!("Source row {}", entry.source_row));
    if !entry.original.is_empty() {
        lines.push(format!("Original: {}", entry.original));
    }
    if !entry.normalized.is_empty() {
        lines.push(format!("Normalized: {}", entry.normalized));
    }
    lines.push(format!("Outcome: {}", entry.outcome.label()));
    if !entry.reason.is_empty() {
        lines.push(format!("Reason: {}", entry.reason));
    }
    if entry.status != 0 {
        lines.push(format!("HTTP status: {}", entry.status));
    }
    if !entry.final_url.is_empty() {
        lines.push(format!("Final URL: {}", entry.final_url));
    }
    if let Some(row) = entry.duplicate_of {
        lines.push(format!("Duplicate of source row {row}"));
    }
    let final_url = entry.final_url.clone();
    let has_page = !final_url.is_empty() && page_by_url(state, &final_url).is_some();
    let mut actions = row().gap(6.0);
    if has_page {
        actions = actions.child(
            Button::new("Open page diagnostics")
                .variant(ButtonVariant::Neutral)
                .control_size(ControlSize::Small)
                .on_press(move |state: &mut State| {
                    let url = final_url.clone();
                    state.tab = Tab::Internal;
                    state.internal_view = InternalView::Urls;
                    state.view_mut().query.replace_text("");
                    state.view_mut().filter = CheckFilter::All;
                    state.view_mut().selected = Some(url.clone());
                    let (column, dir) = state.view().sort.clone();
                    state.table.set_sort(column, dir);
                    refresh_visible_forced(state);
                    sync_selection(state);
                    state.details_open = true;
                })
                .build(k)
                .key("coverage-open-page"),
        );
    }
    actions = actions.child(
        IconButton::new(k.glyph.close)
            .variant(IconButtonVariant::GhostMuted)
            .label("Close coverage details")
            .help("Close coverage details")
            .on_press(|state: &mut State| state.details_open = false)
            .build(k)
            .key("coverage-close"),
    );
    panel
        .child(
            row()
                .w_full()
                .gap(6.0)
                .center_y()
                .child(micro(k, "Coverage row"))
                .child(el().grow(1.0))
                .child(actions),
        )
        .child(
            text(lines.join("\n"))
                .font(k.ty.text_small)
                .color(k.c.text_muted)
                .wrap()
                .w_full(),
        )
}

fn detail(k: &Kit, state: &State) -> El {
    if state.tab == Tab::Coverage {
        return coverage_detail(k, state);
    }
    if state.tab == Tab::Internal && state.internal_view == InternalView::DuplicateContent {
        return content_detail(k, state);
    }
    if structured_view_active(state) {
        return structured_detail(k, state);
    }
    if accessibility_view_active(state) {
        return accessibility_detail(k, state);
    }
    if state.tab == Tab::Links && state.links_view == LinksView::Evidence {
        return link_detail(k, state);
    }
    if state.tab == Tab::Sitemaps {
        return sitemap_detail(k, state);
    }
    let panel = col()
        .key("detail")
        .w(320.0)
        .h_full()
        .gap(10.0)
        .px(14.0)
        .py(12.0)
        .border_sides([0.0, 0.0, 0.0, 1.0], k.c.border_weak);
    let Some(page) = selected_page(state) else {
        return panel.child(micro(k, "Page details")).child(
            text("Select a visible result to inspect its page details.")
                .font(k.ty.body)
                .color(k.c.text_muted)
                .wrap()
                .w_full(),
        );
    };
    let page_url = page.url.clone();
    let position = state
        .table
        .cursor()
        .and_then(|id| (0..visible_len(state)).find(|row| visible_id_ref(state, *row) == Some(id)));
    let prev = Button::new("Previous")
        .variant(ButtonVariant::GhostMuted)
        .control_size(ControlSize::Small)
        .disabled(position.is_none_or(|position| position == 0))
        .help("Previous visible result")
        .on_press_tx(|state: &mut State, tx: &mut Tx| move_selection(state, tx, -1))
        .build(k)
        .key("detail-prev");
    let next = Button::new("Next")
        .variant(ButtonVariant::GhostMuted)
        .control_size(ControlSize::Small)
        .disabled(position.is_none_or(|position| position + 1 >= visible_len(state)))
        .help("Next visible result")
        .on_press_tx(|state: &mut State, tx: &mut Tx| move_selection(state, tx, 1))
        .build(k)
        .key("detail-next");
    let close = IconButton::new(k.glyph.close)
        .variant(IconButtonVariant::GhostMuted)
        .label("Close page details")
        .help("Close page details")
        .on_press(|state: &mut State| state.details_open = false)
        .build(k)
        .key("detail-close");
    let actions = row()
        .gap(4.0)
        .child(
            IconButton::new(&rune_kit::glyphs::COPY)
                .variant(IconButtonVariant::GhostMuted)
                .label("Copy page URL")
                .help("Copy page URL")
                .on_press_tx({
                    let url = page_url.clone();
                    move |_: &mut State, tx: &mut Tx| tx.copy(url.clone())
                })
                .build(k),
        )
        .child(
            IconButton::new(&OPEN_LINK)
                .variant(IconButtonVariant::GhostMuted)
                .label("Open page in browser")
                .help("Open page in browser")
                .on_press_tx({
                    let url = page_url.clone();
                    move |_: &mut State, tx: &mut Tx| {
                        let _ = tx.open_url(&url);
                    }
                })
                .build(k),
        );
    let body = col()
        .key(format!("detail-body-{}-{}", tab_short(state.tab), page.url))
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .gap(12.0)
        .scroll(ScrollSpec {
            stick_bottom: false,
        })
        .child(inspector_lead(k, state, page))
        .children(if state.tab == Tab::Internal {
            vec![extraction_disclosure(k, state, page)]
        } else {
            Vec::new()
        })
        .child(el().w_full().h(1.0).fill(k.c.border_weak))
        .child(page_fields(k, state, page))
        .child(indexability_disclosure(k, state, page));
    panel
        .child(
            row()
                .w_full()
                .center_y()
                .gap(4.0)
                .child(micro(k, active_title(state)))
                .child(el().grow(1.0))
                .child(prev)
                .child(next)
                .child(close),
        )
        .child(
            row()
                .w_full()
                .center_y()
                .gap(6.0)
                .child(
                    text(page.url.clone())
                        .key("detail-url")
                        .font(k.ty.text_small)
                        .color(k.c.text_muted)
                        .wrap()
                        .grow(1.0)
                        .min_w(0.0),
                )
                .child(actions),
        )
        .child(el().w_full().h(1.0).fill(k.c.border_weak))
        .child(body)
}

fn move_selection(state: &mut State, tx: &mut Tx, delta: i32) {
    let count = visible_len(state);
    if count == 0 {
        return;
    }
    let current = state
        .table
        .cursor()
        .and_then(|id| (0..count).find(|row| visible_id_ref(state, *row) == Some(id)));
    let target = match (current, delta < 0) {
        (Some(0), true) | (None, true) => return,
        (Some(position), true) => position - 1,
        (Some(position), false) => (position + 1).min(count - 1),
        (None, false) => 0,
    };
    let Some(id) = visible_id(state, target) else {
        return;
    };
    if state.tab == Tab::Internal && state.internal_view == InternalView::DuplicateContent {
        state.duplicate_view.selected = Some(id.clone());
        state.content_members_page = 0;
        state.content_pair_left_open = false;
        state.content_pair_right_open = false;
    } else if structured_view_active(state) {
        state.view_mut().selected = Some(id.clone());
        state.relation_pages.structured_types = 0;
        state.relation_pages.structured_duplicates = 0;
    } else if state.tab == Tab::Links && state.links_view == LinksView::Evidence {
        state.link_view.selected = Some(id.clone());
    } else {
        sync_relation_selection(state, Some(&id));
        state.view_mut().selected = Some(id.clone());
    }
    state.table.select(id.clone());
    state.table.reveal(id, tx);
    state.details_open = true;
}

/// Show a known URL, clearing only the filters that would hide it.
fn inspect_url(state: &mut State, tx: &mut Tx, url: &str) {
    if inspect_url_state(state, url) {
        state.table.reveal(url.to_string(), tx);
    }
}

fn inspect_url_state(state: &mut State, url: &str) -> bool {
    if !state.pages.iter().any(|page| page.url == url) {
        return false;
    }
    let mut cleared = false;
    let mut switched = false;
    if state.tab == Tab::Sitemaps {
        state.tab = Tab::Internal;
        state.internal_view = InternalView::Urls;
        let (column, dir) = state.view().sort.clone();
        state.table.set_sort(column, dir);
        switched = true;
    } else if state.tab == Tab::Internal && state.internal_view != InternalView::Urls {
        state.internal_view = InternalView::Urls;
        let (column, dir) = state.view().sort.clone();
        state.table.set_sort(column, dir);
        switched = true;
    }
    state.view_mut().selected = Some(url.to_string());
    refresh_visible_forced(state);
    let visible = state
        .visible
        .iter()
        .any(|index| state.pages.get(*index).is_some_and(|page| page.url == url));
    if !visible {
        state.view_mut().query.replace_text("");
        state.view_mut().filter = CheckFilter::All;
        // `refresh_visible_forced` keeps a selection only while it is visible. Set the target
        // after restoring All so the inspector follows the requested URL, not the old first row.
        state.view_mut().selected = Some(url.to_string());
        refresh_visible_forced(state);
        cleared = true;
    }
    state.view_mut().selected = Some(url.to_string());
    sync_selection(state);
    state.table.select(url.to_string());
    state.details_open = true;
    if cleared {
        state.action_notice = Some(format!("Cleared filters to show {url}"));
    } else if switched {
        state.action_notice = Some(format!("Showing {url} in Internal URLs"));
    }
    true
}

fn copy_icon(k: &Kit, label: &str, value: String) -> El {
    IconButton::new(&rune_kit::glyphs::COPY)
        .variant(IconButtonVariant::GhostMuted)
        .label(label)
        .help(label)
        .on_press_tx(move |_: &mut State, tx: &mut Tx| tx.copy(value.clone()))
        .build(k)
}

fn value_with_copy(k: &Kit, label: &str, value: &str, copy_label: &str) -> El {
    let shown = dash(value);
    let mut line = row().w_full().gap(6.0).child(
        text(shown.clone())
            .font(k.ty.text_small)
            .color(k.c.text_base)
            .wrap()
            .grow(1.0)
            .min_w(0.0),
    );
    if !value.is_empty() {
        line = line.child(copy_icon(k, copy_label, value.to_string()));
    }
    col()
        .w_full()
        .min_w(0.0)
        .gap(3.0)
        .child(micro(k, label))
        .child(line)
}

fn detail_field_copy(k: &Kit, label: &str, value: &str) -> El {
    value_with_copy(k, label, value, &format!("Copy {label}"))
}

fn primary_issue(tab: Tab, page: &Page, audit: &Audit) -> String {
    if !auditable(page) && tab != Tab::Links && tab != Tab::Internal {
        if page.status == 0 {
            return "No response · content checks not completed".into();
        }
        if page.status != 200 {
            return format!("HTTP {} · content checks not completed", page.status);
        }
        if !page.content_type.to_ascii_lowercase().contains("html") {
            return "Non-HTML content · content checks not applicable".into();
        }
        if page_incomplete(page) {
            return "Capture incomplete · content checks not completed".into();
        }
    }
    let issue = issue_for(tab, page, audit);
    if !issue.is_empty() {
        return issue;
    }
    match tab {
        Tab::Titles => "Title length is within this tool's 30–60 character heuristic".into(),
        Tab::Meta => {
            "Meta description length is within this tool's 70–160 character heuristic".into()
        }
        Tab::H1 => "One H1".into(),
        Tab::Response => match page.status {
            200..=299 => format!("HTTP {} · no response finding", page.status),
            _ => "No response finding".into(),
        },
        Tab::Canonical => "No canonical finding".into(),
        Tab::Images => "No missing image alt text".into(),
        Tab::Links => "No broken link observed in this crawl".into(),
        Tab::Overview | Tab::Issues | Tab::Internal => page.indexability.label.text().to_string(),
        Tab::Sitemaps | Tab::Coverage => "No issue".into(),
    }
}

fn inspector_lead(k: &Kit, state: &State, page: &Page) -> El {
    let tab = state.tab;
    let issue = primary_issue(tab, page, &state.audit);
    let color = if (page_incomplete(page) && !auditable(page))
        || matches!(row_issue(tab, page, &state.audit), RowIssue::Checked(ref issue) if !issue.is_empty())
        || (tab == Tab::Internal && page.indexability.needs_attention())
    {
        k.c.warning.fg
    } else {
        k.c.text_base
    };
    let mut lead = col().w_full().min_w(0.0).gap(8.0);
    if tab == Tab::Internal {
        // The assessment's own label is the single verdict line. Printing `primary_issue`
        // first duplicated it as a white heading above the same colored status.
        lead = lead.child(col().w_full().min_w(0.0).key("inspector-lead").child(
            assessment_detail(
                k,
                page,
                &state.pages,
                state.evidence_open,
                state.capture_open,
            ),
        ));
    } else {
        lead = lead.child(
            text(issue)
                .font(k.ty.body_medium)
                .color(color)
                .wrap()
                .w_full()
                .key("inspector-lead"),
        );
    }
    match tab {
        Tab::Overview | Tab::Issues | Tab::Internal => {}
        Tab::Titles | Tab::Meta => {
            let (label, value) = if tab == Tab::Titles {
                ("Title", page.title.as_str())
            } else {
                ("Meta description", page.meta_description.as_str())
            };
            lead = lead.child(value_with_copy(k, label, value, &format!("Copy {label}")));
            if auditable(page) {
                lead = lead.child(muted_note(
                    k,
                    format!(
                        "{} characters · this tool's heuristic, not a search-engine limit",
                        value.chars().count()
                    ),
                ));
            } else {
                lead = lead.child(muted_note(
                    k,
                    "The content check did not complete for this URL, so no length claim is made.",
                ));
            }
            lead = lead.child(peer_block(
                k,
                "Duplicate peers",
                state,
                page,
                tab,
                state.relation_pages.peers,
            ));
        }
        Tab::H1 => {
            let known = auditable(page);
            lead = lead.child(micro(k, "All captured H1s"));
            if page.h1s.is_empty() {
                lead = lead.child(muted_note(
                    k,
                    if known {
                        "No H1 captured."
                    } else {
                        "Not captured."
                    },
                ));
            } else {
                let (start, end) = relation_window(state.relation_pages.h1, page.h1s.len());
                lead = lead.child(muted_note(
                    k,
                    format!("Showing {}-{} of {}", start + 1, end, page.h1s.len()),
                ));
                if start > 0 {
                    lead = lead.child(
                        Button::new("Previous")
                            .variant(ButtonVariant::GhostMuted)
                            .control_size(ControlSize::Small)
                            .on_press(|state: &mut State| {
                                state.relation_pages.h1 = state.relation_pages.h1.saturating_sub(1)
                            })
                            .build(k)
                            .key("h1-prev"),
                    );
                }
                if end < page.h1s.len() {
                    lead = lead.child(
                        Button::new(format!(
                            "Show next {} H1s",
                            (page.h1s.len() - end).min(RELATION_PAGE)
                        ))
                        .variant(ButtonVariant::GhostMuted)
                        .control_size(ControlSize::Small)
                        .on_press(|state: &mut State| state.relation_pages.h1 += 1)
                        .build(k)
                        .key("h1-more"),
                    );
                }
                for (index, h1) in page.h1s.iter().enumerate().skip(start).take(RELATION_PAGE) {
                    lead = lead.child(
                        value_with_copy(
                            k,
                            &format!("H1 {}", index + 1),
                            h1,
                            &format!("Copy H1 {}", index + 1),
                        )
                        .key(format!("h1-item-{index}")),
                    );
                }
                let source_url = page.url.clone();
                lead = lead.child(
                    Button::new(format!("Copy all {} H1s", page.h1s.len()))
                        .variant(ButtonVariant::GhostMuted)
                        .control_size(ControlSize::Small)
                        .on_press_tx(move |state: &mut State, tx: &mut Tx| {
                            tx.copy(relation_copy(state, &source_url, RelationCopy::H1))
                        })
                        .build(k)
                        .key("h1-copy-all"),
                );
            }
            if page.h1s.len() == 1 {
                lead = lead.child(peer_block(
                    k,
                    "Duplicate H1 peers",
                    state,
                    page,
                    tab,
                    state.relation_pages.peers,
                ));
            }
        }
        Tab::Response => {
            let status = if page.status == 0 {
                "—".to_string()
            } else {
                page.status.to_string()
            };
            lead = lead.child(detail_field_copy(k, "HTTP status", &status));
            if !page.error.is_empty() {
                lead = lead.child(detail_field_copy(k, "Error", &page.error));
            }
            if !page.redirect_to.is_empty() {
                lead = lead.child(value_with_copy(
                    k,
                    "Redirect destination",
                    &page.redirect_to,
                    "Copy redirect destination",
                ));
                let chain = state.audit.redirect_chain(page);
                if chain.len() > 1 {
                    lead = lead.child(micro(k, "Known redirect chain"));
                    for target in chain {
                        lead = lead.child(link_target_row(k, state, &target));
                    }
                } else {
                    lead = lead.child(link_target_row(k, state, &page.redirect_to));
                }
            }
        }
        Tab::Canonical => {
            let canonical = page.canonical.as_str();
            lead = lead.child(value_with_copy(
                k,
                "Assessed canonical",
                canonical,
                "Copy canonical",
            ));
            lead = lead.child(muted_note(
                k,
                "A canonical preference is not an indexing block. Source and rendered declarations stay under evidence.",
            ));
            let target = page.indexability.first_valid_canonical().unwrap_or("");
            if !target.is_empty() {
                lead = lead.child(link_target_row(k, state, target));
            }
        }
        Tab::Images => {
            if auditable(page) {
                lead = lead.child(
                    row()
                        .w_full()
                        .gap(20.0)
                        .child(
                            col().gap(3.0).child(micro(k, "Images")).child(
                                text(page.images.to_string())
                                    .font(k.ty.text_small)
                                    .color(k.c.text_base),
                            ),
                        )
                        .child(
                            col().gap(3.0).child(micro(k, "Missing alt")).child(
                                text(page.images_missing_alt.to_string())
                                    .font(k.ty.text_small)
                                    .color(k.c.text_base),
                            ),
                        ),
                );
                lead = lead.child(muted_note(
                    k,
                    "Image elements are not retained in this version, so this is a count, not an element list.",
                ));
            } else {
                lead = lead.child(muted_note(
                    k,
                    "The image count was not captured for this URL. No zero is claimed.",
                ));
            }
        }
        Tab::Links => {
            lead = lead.child(links_lead(k, state, page));
        }
        Tab::Sitemaps | Tab::Coverage => {}
    }
    lead
}

fn peer_block(k: &Kit, title: &str, state: &State, page: &Page, tab: Tab, expanded: usize) -> El {
    let relations = inspector_relations(state, page, tab);
    let peers = &relations.peers;
    if peers.is_empty() {
        return col();
    }
    let mut block = col()
        .w_full()
        .min_w(0.0)
        .gap(4.0)
        .child(micro(k, format!("{title} ({})", peers.len())));
    let source_url = page.url.clone();
    let (start, end) = relation_window(expanded, peers.len());
    block = block.child(muted_note(
        k,
        format!("Showing {}-{} of {}", start + 1, end, peers.len()),
    ));
    if start > 0 {
        block = block.child(
            Button::new("Previous")
                .variant(ButtonVariant::GhostMuted)
                .control_size(ControlSize::Small)
                .on_press(|state: &mut State| {
                    state.relation_pages.peers = state.relation_pages.peers.saturating_sub(1)
                })
                .build(k)
                .key("peers-prev"),
        );
    }
    if end < peers.len() {
        block = block.child(
            Button::new(format!(
                "Show next {}",
                (peers.len() - end).min(RELATION_PAGE)
            ))
            .variant(ButtonVariant::GhostMuted)
            .control_size(ControlSize::Small)
            .on_press(|state: &mut State| state.relation_pages.peers += 1)
            .build(k)
            .key("peers-more"),
        );
    }
    for (index, page_index) in peers.iter().enumerate().skip(start).take(RELATION_PAGE) {
        let page = &state.pages[*page_index];
        block = block.child(
            row()
                .w_full()
                .gap(6.0)
                .center_y()
                .child(
                    text(page.url.clone())
                        .font(k.ty.small)
                        .color(k.c.text_base)
                        .truncate()
                        .grow(1.0)
                        .min_w(0.0)
                        .help(page.url.clone()),
                )
                .child(
                    Button::new("Inspect")
                        .variant(ButtonVariant::GhostMuted)
                        .control_size(ControlSize::Small)
                        .on_press_tx({
                            let url = page.url.clone();
                            move |state: &mut State, tx: &mut Tx| inspect_url(state, tx, &url)
                        })
                        .build(k)
                        .key(format!("peer-{index}")),
                ),
        );
    }
    let copy_label = match peers.len() {
        1 => "Copy 1 URL".to_string(),
        count => format!("Copy all {count} URLs"),
    };
    block.child(
        Button::new(copy_label)
            .variant(ButtonVariant::GhostMuted)
            .control_size(ControlSize::Small)
            .on_press_tx(move |state: &mut State, tx: &mut Tx| {
                tx.copy(relation_copy(state, &source_url, RelationCopy::Peers(tab)))
            })
            .build(k),
    )
}

fn page_by_url<'a>(state: &'a State, url: &str) -> Option<&'a Page> {
    let index = page_positions(state).get(url).copied()?;
    state.pages.get(index).filter(|page| page.url == url)
}

fn link_target_row(k: &Kit, state: &State, url: &str) -> El {
    link_target_row_keyed(k, state, url, None)
}

fn link_target_row_keyed(k: &Kit, state: &State, url: &str, inspect_key: Option<String>) -> El {
    let known = page_by_url(state, url);
    let status = known
        .map(|page| {
            if page.status == 0 {
                "ERR".to_string()
            } else {
                page.status.to_string()
            }
        })
        .unwrap_or_else(|| "not checked".into());
    let mut row = row()
        .w_full()
        .gap(6.0)
        .center_y()
        .child(
            text(url.to_string())
                .font(k.ty.small)
                .color(k.c.text_base)
                .truncate()
                .grow(1.0)
                .min_w(0.0)
                .help(url.to_string()),
        )
        .child(text(status).font(k.ty.mono).color(k.c.text_muted));
    if known.is_some() {
        let mut button = Button::new("Inspect")
            .variant(ButtonVariant::GhostMuted)
            .control_size(ControlSize::Small)
            .on_press_tx({
                let url = url.to_string();
                move |state: &mut State, tx: &mut Tx| inspect_url(state, tx, &url)
            })
            .build(k);
        if let Some(key) = inspect_key {
            button = button.key(key);
        }
        row = row.child(button);
    } else {
        row = row.child(
            IconButton::new(&OPEN_LINK)
                .variant(IconButtonVariant::GhostMuted)
                .label("Open link target")
                .help("This URL was not checked in this crawl")
                .on_press_tx({
                    let url = url.to_string();
                    move |_: &mut State, tx: &mut Tx| {
                        let _ = tx.open_url(&url);
                    }
                })
                .build(k),
        );
    }
    row.child(copy_icon(k, "Copy link target", url.to_string()))
}

fn links_lead(k: &Kit, state: &State, page: &Page) -> El {
    let relations = inspector_relations(state, page, Tab::Links);
    let inbound = &relations.inbound;
    let outbound = &relations.outbound;
    let mut block = col()
        .w_full()
        .min_w(0.0)
        .gap(6.0)
        .child(muted_note(
            k,
            if page_incomplete(page) {
                "Capture incomplete; links below are partial observations, not a complete site backlink map."
            } else {
                "Links observed in this crawl, not a complete site backlink map."
            },
        ))
        .child(micro(
            k,
            format!("{} incoming · {} outgoing", inbound.len(), outbound.len()),
        ));
    if !inbound.is_empty() {
        block = block.child(micro(k, "Incoming sources").key("incoming-label"));
        let (start, end) = relation_window(state.relation_pages.inbound, inbound.len());
        block = block.child(muted_note(
            k,
            format!("Showing {}-{} of {}", start + 1, end, inbound.len()),
        ));
        if start > 0 {
            block = block.child(
                Button::new("Previous")
                    .variant(ButtonVariant::GhostMuted)
                    .control_size(ControlSize::Small)
                    .on_press(|state: &mut State| {
                        state.relation_pages.inbound =
                            state.relation_pages.inbound.saturating_sub(1)
                    })
                    .build(k)
                    .key("inbound-prev"),
            );
        }
        if end < inbound.len() {
            block = block.child(
                Button::new(format!(
                    "Show next {} incoming",
                    (inbound.len() - end).min(RELATION_PAGE)
                ))
                .variant(ButtonVariant::GhostMuted)
                .control_size(ControlSize::Small)
                .on_press(|state: &mut State| state.relation_pages.inbound += 1)
                .build(k)
                .key("inbound-more"),
            );
        }
        for (index, source_index) in inbound.iter().enumerate().skip(start).take(RELATION_PAGE) {
            let source = &state.pages[*source_index];
            block = block.child(link_target_row_keyed(
                k,
                state,
                &source.url,
                Some(format!("inbound-inspect-{index}")),
            ));
        }
        let source_url = page.url.clone();
        block = block.child(
            Button::new(format!("Copy all {} incoming", inbound.len()))
                .variant(ButtonVariant::GhostMuted)
                .control_size(ControlSize::Small)
                .on_press_tx(move |state: &mut State, tx: &mut Tx| {
                    tx.copy(relation_copy(state, &source_url, RelationCopy::Incoming))
                })
                .build(k)
                .key("inbound-copy-all"),
        );
    }
    if !outbound.is_empty() {
        block = block.child(
            micro(
                k,
                if relations.has_broken {
                    "Outgoing targets · broken first"
                } else {
                    "Outgoing targets"
                },
            )
            .key("outgoing-label"),
        );
        let (start, end) = relation_window(state.relation_pages.outbound, outbound.len());
        block = block.child(muted_note(
            k,
            format!("Showing {}-{} of {}", start + 1, end, outbound.len()),
        ));
        if start > 0 {
            block = block.child(
                Button::new("Previous")
                    .variant(ButtonVariant::GhostMuted)
                    .control_size(ControlSize::Small)
                    .on_press(|state: &mut State| {
                        state.relation_pages.outbound =
                            state.relation_pages.outbound.saturating_sub(1)
                    })
                    .build(k)
                    .key("outbound-prev"),
            );
        }
        if end < outbound.len() {
            block = block.child(
                Button::new(format!(
                    "Show next {} outgoing",
                    (outbound.len() - end).min(RELATION_PAGE)
                ))
                .variant(ButtonVariant::GhostMuted)
                .control_size(ControlSize::Small)
                .on_press(|state: &mut State| state.relation_pages.outbound += 1)
                .build(k)
                .key("outbound-more"),
            );
        }
        for (index, target_index) in outbound.iter().enumerate().skip(start).take(RELATION_PAGE) {
            let target = &page.links[*target_index];
            block = block.child(link_target_row_keyed(
                k,
                state,
                target,
                Some(format!("outbound-inspect-{index}")),
            ));
        }
        let source_url = page.url.clone();
        block = block.child(
            Button::new(format!("Copy all {} targets", outbound.len()))
                .variant(ButtonVariant::GhostMuted)
                .control_size(ControlSize::Small)
                .on_press_tx(move |state: &mut State, tx: &mut Tx| {
                    tx.copy(relation_copy(state, &source_url, RelationCopy::Outgoing))
                })
                .build(k),
        );
    }
    block
}

fn page_fields(k: &Kit, state: &State, page: &Page) -> El {
    let known = auditable(page);
    let tab = state.tab;
    let h1 = page.h1();
    let mut fields = col()
        .w_full()
        .min_w(0.0)
        .gap(10.0)
        .child(micro(k, "Page fields"));
    if tab != Tab::Titles {
        fields = fields.child(detail_field_copy(
            k,
            "Title",
            if known { &page.title } else { "" },
        ));
    }
    if tab != Tab::Meta {
        fields = fields.child(detail_field_copy(
            k,
            "Meta description",
            if known { &page.meta_description } else { "" },
        ));
    }
    if tab != Tab::H1 {
        fields = fields.child(detail_field_copy(k, "H1", if known { &h1 } else { "" }));
    }
    if tab != Tab::Canonical {
        fields = fields.child(detail_field_copy(
            k,
            "Canonical",
            if known { &page.canonical } else { "" },
        ));
    }
    fields = fields
        .child(detail_field_copy(
            k,
            "HTTP status",
            &if page.status == 0 {
                "—".to_string()
            } else {
                page.status.to_string()
            },
        ))
        .child(detail_field_copy(
            k,
            "Content type",
            &mime(&page.content_type),
        ))
        .child(detail_field_copy(
            k,
            "Words",
            &if known {
                page.words.to_string()
            } else {
                "—".to_string()
            },
        ))
        .child(detail_field_copy(
            k,
            "Images · missing alt",
            &if known {
                format!("{} · {}", page.images, page.images_missing_alt)
            } else {
                "—".to_string()
            },
        ));
    fields
}

fn indexability_disclosure(k: &Kit, state: &State, page: &Page) -> El {
    if state.tab == Tab::Internal {
        return col();
    }
    detail_disclosure(
        k,
        "Indexability & evidence",
        state.evidence_open,
        "indexability-disclosure",
        "indexability-toggle",
        if state.evidence_open {
            assessment_detail(k, page, &state.pages, true, state.capture_open)
        } else {
            col()
        },
        |state| state.evidence_open ^= true,
    )
}

fn severity_color(k: &Kit, severity: Severity) -> Color {
    match severity {
        Severity::Issue => k.c.danger.fg,
        Severity::Advisory => k.c.warning.fg,
        Severity::Info => k.c.text_muted,
    }
}

fn muted_note(k: &Kit, value: impl Into<String>) -> El {
    text(value.into())
        .font(k.ty.small)
        .color(k.c.text_muted)
        .wrap()
        .w_full()
}

fn assessment_detail(
    k: &Kit,
    page: &Page,
    pages: &[Page],
    evidence_open: bool,
    capture_open: bool,
) -> El {
    let assessment = &page.indexability;
    let mut block = col().w_full().min_w(0.0).gap(8.0).child(
        text(assessment.label.text().to_string())
            .font(k.ty.body_medium)
            .color(label_color(k, assessment.label))
            .wrap()
            .w_full(),
    );

    let mut findings = col().w_full().min_w(0.0).gap(6.0);
    if assessment.findings.is_empty() {
        findings = findings.child(muted_note(k, "No supporting findings recorded."));
    } else {
        for finding in &assessment.findings {
            let mut item = col().w_full().min_w(0.0).gap(2.0).child(
                text(format!("{} · {}", finding.severity.label(), finding.text))
                    .font(k.ty.small)
                    .color(severity_color(k, finding.severity))
                    .wrap()
                    .w_full(),
            );
            if !finding.guidance.is_empty() {
                item = item.child(muted_note(k, finding.guidance.clone()));
            }
            findings = findings.child(item);
        }
    }
    // Keep the primary actionable finding visible; full explanations and raw observations
    // stay one disclosure away instead of pushing the page's own fields below guidance.
    if let Some(finding) = assessment
        .findings
        .iter()
        .find(|finding| finding.severity != Severity::Info)
    {
        block = block.child(
            text(finding.text.clone())
                .font(k.ty.text_xsmall)
                .color(severity_color(k, finding.severity))
                .wrap()
                .w_full(),
        );
    }
    let evidence_copy = format!(
        "{}\n{}\n{}",
        assessment.label.text(),
        assessment.all_reasons_text(),
        assessment.evidence_text()
    );
    let mut evidence = col()
        .key("evidence-content")
        .w_full()
        .min_w(0.0)
        .gap(12.0)
        .pb(8.0)
        .child(
            Button::new("Copy evidence")
                .variant(ButtonVariant::GhostMuted)
                .control_size(ControlSize::Small)
                .on_press_tx(move |_: &mut State, tx: &mut Tx| tx.copy(evidence_copy.clone()))
                .build(k)
                .key("copy-evidence"),
        )
        .child(findings);

    let mut canonical = col()
        .w_full()
        .min_w(0.0)
        .gap(4.0)
        .child(micro(k, "Canonical declarations"));
    if assessment.evidence.canonicals.is_empty() {
        canonical = canonical.child(muted_note(k, "Not observed"));
    } else {
        for declaration in &assessment.evidence.canonicals {
            let line = match declaration.state {
                calmtoad::indexability::CanonicalState::Valid => {
                    let resolved = declaration.resolved.as_deref().unwrap_or("");
                    if declaration.raw == resolved {
                        declaration.raw.clone()
                    } else {
                        format!("{} → {resolved}", declaration.raw)
                    }
                }
                calmtoad::indexability::CanonicalState::Empty => "Empty href".to_string(),
                calmtoad::indexability::CanonicalState::Invalid => {
                    format!("Invalid href: {}", declaration.raw)
                }
            };
            canonical = canonical.child(
                text(if assessment.capture.mode == CaptureMode::Browser {
                    format!("{line} · {}", declaration.stage.label())
                } else {
                    line
                })
                .font(k.ty.small)
                .color(k.c.text_base)
                .wrap()
                .w_full(),
            );
            if declaration.resolved.is_some() {
                let check = if declaration.matches_url(&page.url) {
                    "Self · this URL was fetched".to_string()
                } else if let Some(other) = pages
                    .iter()
                    .find(|other| declaration.matches_url(&other.url))
                {
                    format!(
                        "Target fetched · HTTP {} · {}",
                        other.status,
                        other.indexability.label.text()
                    )
                } else {
                    "Target not checked in this crawl".to_string()
                };
                canonical = canonical.child(muted_note(
                    k,
                    if declaration.truncated {
                        format!("{check} · target text truncated")
                    } else {
                        check
                    },
                ));
            }
        }
    }
    evidence = evidence.child(canonical);

    let mut robots = col()
        .w_full()
        .min_w(0.0)
        .gap(4.0)
        .child(micro(k, "Robots directives"));
    if assessment.evidence.directives.is_empty() {
        robots = robots.child(muted_note(k, "Not observed"));
    } else {
        for directive in &assessment.evidence.directives {
            let applies = directive.applies_to_google();
            let color = if applies && directive.noindex {
                k.c.danger.fg
            } else if !applies {
                k.c.text_muted
            } else {
                k.c.text_base
            };
            let stage = if assessment.capture.mode == CaptureMode::Browser {
                format!(" · {}", directive.stage.label())
            } else {
                String::new()
            };
            robots = robots.child(
                text(format!(
                    "{} · {}{stage}",
                    directive.source_label(),
                    directive.raw
                ))
                .font(k.ty.small)
                .color(color)
                .wrap()
                .w_full(),
            );
            if !applies {
                robots = robots.child(muted_note(
                    k,
                    format!(
                        "Scoped to {} · not applied to Google Web Search",
                        directive.agent.as_deref().unwrap_or("another agent")
                    ),
                ));
            } else if directive.nofollow && !directive.noindex {
                robots = robots.child(muted_note(
                    k,
                    "nofollow does not by itself prevent indexing.",
                ));
            }
        }
    }
    evidence = evidence.child(robots);

    let status = if page.status == 0 {
        "No response".to_string()
    } else {
        page.status.to_string()
    };
    evidence = evidence
        .child(detail_field(k, "HTML read", assessment.read_label()))
        .child(detail_field(k, "HTTP status", &status));
    block = block.child(detail_disclosure(
        k,
        "Evidence & guidance",
        evidence_open,
        "evidence-disclosure",
        "evidence-toggle",
        evidence,
        |state| state.evidence_open ^= true,
    ));
    if assessment.capture.render.is_some() {
        block = block.child(detail_disclosure(
            k,
            "Browser capture",
            capture_open,
            "capture-disclosure",
            "capture-toggle",
            capture_detail(k, &assessment.capture, &page.url).key("capture-content"),
            |state| state.capture_open ^= true,
        ));
    }
    block
}

fn extraction_disclosure(k: &Kit, state: &State, page: &Page) -> El {
    let Some(run) = &state.run else {
        return col();
    };
    if run.extraction_rules.is_empty() {
        return col();
    }
    let mut content = col().w_full().gap(8.0);
    for rule in &run.extraction_rules {
        let outcome = page
            .extraction
            .iter()
            .find(|outcome| outcome.rule_id == rule.id);
        let mut block = col()
            .w_full()
            .gap(2.0)
            .child(
                row()
                    .w_full()
                    .gap(6.0)
                    .center_y()
                    .child(
                        text(rule.name.clone())
                            .font(k.ty.small_medium)
                            .color(k.c.text_base)
                            .grow(1.0)
                            .min_w(0.0)
                            .truncate(),
                    )
                    .child(
                        text(
                            outcome
                                .map(|outcome| outcome.state.label())
                                .unwrap_or("Not evaluated"),
                        )
                        .font(k.ty.text_xsmall)
                        .color(k.c.text_muted),
                    ),
            )
            .child(muted_note(
                k,
                match outcome.and_then(|outcome| outcome.stage) {
                    Some(stage) => format!(
                        "{} · {} · {}",
                        rule.selector,
                        rule.output.label(),
                        stage.label()
                    ),
                    None => format!("{} · {}", rule.selector, rule.output.label()),
                },
            ));
        if let Some(outcome) = outcome {
            if !outcome.reason.is_empty() {
                block = block.child(muted_note(k, outcome.reason.clone()));
            }
            if !outcome.values.is_empty() {
                let values = outcome.values.join("\n");
                block = block.child(value_with_copy(
                    k,
                    "Values",
                    &values,
                    "Copy extracted values",
                ));
            }
        }
        content = content.child(block);
    }
    detail_disclosure(
        k,
        "Custom extraction",
        state.extraction_open,
        "extraction-content",
        "extraction-toggle",
        if state.extraction_open {
            content
        } else {
            col()
        },
        |state| state.extraction_open ^= true,
    )
}

fn detail_disclosure(
    k: &Kit,
    title: &'static str,
    open: bool,
    key: &'static str,
    toggle_key: &'static str,
    content: El,
    toggle: impl Fn(&mut State) + 'static,
) -> El {
    let glyph = if open {
        k.glyph.triangle_down
    } else {
        k.glyph.triangle_right
    };
    let font = k.ty.text_small;
    let mut section = col().w_full().min_w(0.0).key(key).child(
        Button::new(title)
            .variant(ButtonVariant::GhostMuted)
            .control_size(ControlSize::Small)
            .expanded(open)
            .label_with(move |_, ink| {
                row()
                    .w_full()
                    .gap(6.0)
                    .center_y()
                    .child(icon(glyph, 12.0).color(ink))
                    .child(text(title).font(font).color(ink))
            })
            .on_press(toggle)
            .build(k)
            .w_full()
            .key(toggle_key),
    );
    if open {
        section = section.child(content);
    }
    section
}

fn capture_detail(k: &Kit, capture: &CaptureInfo, page_url: &str) -> El {
    let Some(render) = capture.render.as_ref() else {
        return detail_field(k, "Capture", "HTML · no browser");
    };
    let color = match render.state {
        RenderState::Captured => k.c.success.fg,
        RenderState::TimedOut
        | RenderState::Redirected
        | RenderState::Navigated
        | RenderState::Truncated => k.c.warning.fg,
        RenderState::Failed | RenderState::Blocked | RenderState::Cancelled => k.c.danger.fg,
    };
    let mut block = col()
        .w_full()
        .min_w(0.0)
        .gap(4.0)
        .child(
            row().w_full().gap(8.0).center_y().child(dot(color)).child(
                text(capture.state_label())
                    .font(k.ty.small)
                    .color(k.c.text_base),
            ),
        )
        .child(muted_note(
            k,
            format!(
                "{} · {} requests · {} ms",
                if render.browser.is_empty() {
                    "Local browser"
                } else {
                    &render.browser
                },
                render.requests,
                render.elapsed_ms
            ),
        ));
    let stages = match (render.rendered_captured, render.source_state) {
        (true, SourceState::Captured) => "Source HTML and rendered DOM captured".to_string(),
        (true, SourceState::NotApplicable) => "Rendered DOM captured".to_string(),
        (true, other) => format!(
            "Rendered DOM captured; pre-script source {}",
            other.label().to_lowercase()
        ),
        (false, SourceState::Captured) => {
            "Source HTML captured; rendered DOM incomplete".to_string()
        }
        (false, other) => format!(
            "No complete document captured (source {})",
            other.label().to_lowercase()
        ),
    };
    block = block.child(muted_note(k, stages));
    if !render.reason.is_empty() {
        block = block.child(muted_note(k, render.reason.clone()));
    }
    if !render.observed_url.is_empty() && render.observed_url != page_url {
        block = block.child(detail_field(k, "Observed URL", &render.observed_url));
    }
    if !render.navigation_to.is_empty() {
        block = block.child(detail_field(k, "Queued navigation", &render.navigation_to));
    }
    if !render.source_note.is_empty() {
        block = block.child(muted_note(k, render.source_note.clone()));
    }
    block
}

fn selected_content_row(state: &State) -> Option<(ContentRowRef, &ContentAnalysis)> {
    let selected = state.duplicate_view.selected.as_deref()?;
    let index = state
        .content_row_keys
        .iter()
        .position(|key| key == selected)?;
    let row = *state.content_rows.get(index)?;
    Some((row, state.content_analysis.as_deref()?))
}

fn group_by_id<'a>(analysis: &'a ContentAnalysis, id: &str) -> Option<&'a content::ExactGroup> {
    analysis.all_groups.iter().find(|group| group.id == id)
}

fn content_member_rows(k: &Kit, group: &content::ExactGroup, page: usize) -> El {
    let per_page = 25_usize;
    let pages = group.members.len().div_ceil(per_page).max(1);
    let page = page.min(pages.saturating_sub(1));
    let start = page * per_page;
    let end = (start + per_page).min(group.members.len());
    let mut list = col().w_full().gap(4.0).child(muted_note(
        k,
        format!(
            "Showing {}–{} of {} members",
            start + 1,
            end,
            group.members.len()
        ),
    ));
    for member in &group.members[start..end] {
        let mut row = row()
            .w_full()
            .min_w(0.0)
            .gap(4.0)
            .center_y()
            .child(
                text(member.url.clone())
                    .font(k.ty.text_small)
                    .color(k.c.text_base)
                    .grow(1.0)
                    .min_w(0.0)
                    .truncate()
                    .help(member.url.clone()),
            )
            .child(copy_icon(k, "Copy member URL", member.url.clone()));
        row = row.child(
            Button::new("Show")
                .variant(ButtonVariant::GhostMuted)
                .control_size(ControlSize::Mini)
                .on_press({
                    let url = member.url.clone();
                    move |state: &mut State| {
                        inspect_url_state(state, &url);
                    }
                })
                .build(k)
                .key(format!("content-member-show-{}", member.url)),
        );
        list = list.child(row);
    }
    if pages > 1 {
        list = list.child(
            row()
                .w_full()
                .gap(4.0)
                .child(
                    Button::new("Previous members")
                        .variant(ButtonVariant::GhostMuted)
                        .control_size(ControlSize::Mini)
                        .disabled(page == 0)
                        .on_press(move |state: &mut State| {
                            state.content_members_page =
                                state.content_members_page.saturating_sub(1);
                        })
                        .build(k)
                        .key("content-members-prev"),
                )
                .child(
                    Button::new("Next members")
                        .variant(ButtonVariant::GhostMuted)
                        .control_size(ControlSize::Mini)
                        .disabled(page + 1 >= pages)
                        .on_press(move |state: &mut State| {
                            state.content_members_page += 1;
                        })
                        .build(k)
                        .key("content-members-next"),
                ),
        );
    }
    list
}

fn content_detail(k: &Kit, state: &State) -> El {
    let panel = col()
        .key("detail")
        .w(320.0)
        .h_full()
        .gap(10.0)
        .px(14.0)
        .py(12.0)
        .border_sides([0.0, 0.0, 0.0, 1.0], k.c.border_weak);
    let Some((content_row, analysis)) = selected_content_row(state) else {
        return panel.child(micro(k, "Duplicate content")).child(
            text("Select a row to inspect its text evidence.")
                .font(k.ty.body)
                .color(k.c.text_muted)
                .wrap()
                .w_full(),
        );
    };
    let position = state
        .table
        .cursor()
        .and_then(|id| (0..visible_len(state)).find(|row| visible_id_ref(state, *row) == Some(id)));
    let prev = Button::new("Previous")
        .variant(ButtonVariant::GhostMuted)
        .control_size(ControlSize::Small)
        .disabled(position.is_none_or(|position| position == 0))
        .on_press_tx(|state: &mut State, tx: &mut Tx| move_selection(state, tx, -1))
        .build(k)
        .key("detail-prev");
    let next = Button::new("Next")
        .variant(ButtonVariant::GhostMuted)
        .control_size(ControlSize::Small)
        .disabled(position.is_none_or(|position| position + 1 >= visible_len(state)))
        .on_press_tx(|state: &mut State, tx: &mut Tx| move_selection(state, tx, 1))
        .build(k)
        .key("detail-next");
    let close = IconButton::new(k.glyph.close)
        .variant(IconButtonVariant::GhostMuted)
        .label("Close duplicate content details")
        .on_press(|state: &mut State| state.details_open = false)
        .build(k)
        .key("detail-close");
    let mut body = col()
        .key("content-detail-body")
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .gap(10.0)
        .scroll(ScrollSpec {
            stick_bottom: false,
        });
    match content_row {
        ContentRowRef::Group(index) => {
            let Some(group) = analysis.groups.get(index) else {
                return panel;
            };
            body = body
                .child(
                    text("Same normalized text")
                        .font(k.ty.body_medium)
                        .color(k.c.text_base),
                )
                .child(value_with_copy(
                    k,
                    "Representative",
                    &group.representative,
                    "Copy representative URL",
                ))
                .child(value_with_copy(
                    k,
                    "Group size",
                    &group.members.len().to_string(),
                    "Copy group size",
                ))
                .child(value_with_copy(
                    k,
                    "Selected text",
                    &format!("{} characters", group.normalized_chars),
                    "Copy text length",
                ))
                .child(value_with_copy(
                    k,
                    "Capture",
                    &capture_label_for_content(group.stage, group.scope),
                    "Copy capture",
                ))
                .child(value_with_copy(k, "Group ID", &group.id, "Copy group ID"))
                .child(value_with_copy(
                    k,
                    "Normalized hash",
                    &group.hash_hex,
                    "Copy normalized hash",
                ));
            if group.scope == Some(content::ContentScope::Body) {
                body = body.child(muted_note(
                    k,
                    "Body fallback may include template text. The selected scope is retained as evidence.",
                ));
            }
            if let Some(page) = analysis.pages.get(&group.representative) {
                body = body.child(value_with_copy(k, "Excerpt", &page.excerpt, "Copy excerpt"));
                if page.excerpt_truncated {
                    body = body.child(muted_note(
                        k,
                        "This excerpt is bounded; it is not a full diff.",
                    ));
                }
            }
            body = body.child(el().w_full().h(1.0).fill(k.c.border_weak));
            body = body.child(content_member_rows(k, group, state.content_members_page));
        }
        ContentRowRef::Pair(index) => {
            let Some(pair) = analysis.pairs.get(index) else {
                return panel;
            };
            let left_group = group_by_id(analysis, &pair.left_group);
            let right_group = group_by_id(analysis, &pair.right_group);
            body = body
                .child(
                    text("Similar content pair")
                        .font(k.ty.body_medium)
                        .color(k.c.text_base),
                )
                .child(value_with_copy(
                    k,
                    "Verified overlap",
                    &format!("{:.1}%", pair.score * 100.0),
                    "Copy overlap",
                ))
                .child(value_with_copy(k, "Left URL", &pair.left, "Copy left URL"))
                .child(value_with_copy(
                    k,
                    "Right URL",
                    &pair.right,
                    "Copy right URL",
                ))
                .child(value_with_copy(
                    k,
                    "Exact members",
                    &format!("{} left · {} right", pair.left_members, pair.right_members),
                    "Copy member counts",
                ))
                .child(value_with_copy(
                    k,
                    "Token counts",
                    &format!("{} left · {} right", pair.left_tokens, pair.right_tokens),
                    "Copy token counts",
                ))
                .child(value_with_copy(
                    k,
                    "Left group",
                    &pair.left_group,
                    "Copy left group",
                ))
                .child(value_with_copy(
                    k,
                    "Right group",
                    &pair.right_group,
                    "Copy right group",
                ));
            let left_excerpt = analysis
                .pages
                .get(&pair.left)
                .map_or("", |page| &*page.excerpt);
            let right_excerpt = analysis
                .pages
                .get(&pair.right)
                .map_or("", |page| &*page.excerpt);
            body = body.child(
                row()
                    .w_full()
                    .gap(8.0)
                    .child(
                        col()
                            .w_frac(0.5)
                            .min_w(0.0)
                            .gap(2.0)
                            .child(micro(k, "Left excerpt"))
                            .child(
                                text(excerpt_text(left_excerpt))
                                    .font(k.ty.text_small)
                                    .color(k.c.text_base)
                                    .wrap()
                                    .w_full(),
                            ),
                    )
                    .child(
                        col()
                            .w_frac(0.5)
                            .min_w(0.0)
                            .gap(2.0)
                            .child(micro(k, "Right excerpt"))
                            .child(
                                text(excerpt_text(right_excerpt))
                                    .font(k.ty.text_small)
                                    .color(k.c.text_base)
                                    .wrap()
                                    .w_full(),
                            ),
                    ),
            );
            if let Some(group) = left_group {
                body = body.child(detail_disclosure(
                    k,
                    "Left exact members",
                    state.content_pair_left_open,
                    "content-left-members",
                    "content-left-members-toggle",
                    content_member_rows(k, group, state.content_members_page),
                    |state| state.content_pair_left_open ^= true,
                ));
            }
            if let Some(group) = right_group {
                body = body.child(detail_disclosure(
                    k,
                    "Right exact members",
                    state.content_pair_right_open,
                    "content-right-members",
                    "content-right-members-toggle",
                    content_member_rows(k, group, state.content_members_page),
                    |state| state.content_pair_right_open ^= true,
                ));
            }
            if pair.left_scope == Some(content::ContentScope::Body)
                || pair.right_scope == Some(content::ContentScope::Body)
            {
                body = body.child(muted_note(
                    k,
                    "Body fallback may include template text; the selected scope is retained for each side.",
                ));
            }
            body = body.child(muted_note(
                k,
                "Near matches are explicit pairs, not transitive groups. The score verifies retained five-token shingle sets; candidate retrieval is approximate.",
            ));
        }
        ContentRowRef::NotCompared(index) => {
            let Some(item) = analysis.not_compared.get(index) else {
                return panel;
            };
            body = body
                .child(
                    text("Not compared")
                        .font(k.ty.body_medium)
                        .color(k.c.text_base),
                )
                .child(value_with_copy(k, "URL", &item.url, "Copy URL"))
                .child(value_with_copy(k, "Reason", &item.reason, "Copy reason"))
                .child(value_with_copy(
                    k,
                    "Capture",
                    &capture_label_for_content(item.stage, item.scope),
                    "Copy capture",
                ))
                .child(value_with_copy(
                    k,
                    "Exact eligible",
                    if item.exact_eligible { "yes" } else { "no" },
                    "Copy exact eligibility",
                ))
                .child(value_with_copy(
                    k,
                    "Near input",
                    item.near_state.label(),
                    "Copy near input state",
                ))
                .child(value_with_copy(
                    k,
                    "Analysis state",
                    item.analysis_state.label(),
                    "Copy analysis state",
                ));
        }
    }
    let primary = match content_row {
        ContentRowRef::Group(index) => analysis
            .groups
            .get(index)
            .map(|group| group.representative.clone()),
        ContentRowRef::Pair(index) => analysis.pairs.get(index).map(|pair| pair.left.clone()),
        ContentRowRef::NotCompared(index) => analysis
            .not_compared
            .get(index)
            .map(|item| item.url.clone()),
    }
    .unwrap_or_default();
    let open = IconButton::new(&OPEN_LINK)
        .variant(IconButtonVariant::GhostMuted)
        .label("Open page in browser")
        .on_press_tx({
            let url = primary.clone();
            move |_: &mut State, tx: &mut Tx| {
                let _ = tx.open_url(&url);
            }
        })
        .build(k);
    panel
        .child(
            row()
                .w_full()
                .center_y()
                .gap(4.0)
                .child(micro(k, "Duplicate content"))
                .child(el().grow(1.0))
                .child(prev)
                .child(next)
                .child(close),
        )
        .child(
            row()
                .w_full()
                .center_y()
                .gap(6.0)
                .child(
                    text(primary.clone())
                        .font(k.ty.text_small)
                        .color(k.c.text_muted)
                        .grow(1.0)
                        .min_w(0.0)
                        .truncate()
                        .help(primary),
                )
                .child(open),
        )
        .child(el().w_full().h(1.0).fill(k.c.border_weak))
        .child(body)
}

fn excerpt_text(value: &str) -> String {
    if value.is_empty() {
        "—".into()
    } else {
        value.to_string()
    }
}

fn link_detail(k: &Kit, state: &State) -> El {
    let panel = col()
        .key("detail")
        .w(320.0)
        .h_full()
        .gap(10.0)
        .px(14.0)
        .py(12.0)
        .border_sides([0.0, 0.0, 0.0, 1.0], k.c.border_weak);
    let Some(occurrence) = selected_link(state) else {
        return panel.child(micro(k, "Link evidence")).child(
            text("Select a visible link occurrence to inspect its provenance and check.")
                .font(k.ty.body)
                .color(k.c.text_muted)
                .wrap()
                .w_full(),
        );
    };
    let position = state
        .table
        .cursor()
        .and_then(|id| (0..visible_len(state)).find(|row| visible_id_ref(state, *row) == Some(id)));
    let prev = Button::new("Previous")
        .variant(ButtonVariant::GhostMuted)
        .control_size(ControlSize::Small)
        .disabled(position.is_none_or(|position| position == 0))
        .on_press_tx(|state: &mut State, tx: &mut Tx| move_selection(state, tx, -1))
        .build(k)
        .key("detail-prev");
    let next = Button::new("Next")
        .variant(ButtonVariant::GhostMuted)
        .control_size(ControlSize::Small)
        .disabled(position.is_none_or(|position| position + 1 >= visible_len(state)))
        .on_press_tx(|state: &mut State, tx: &mut Tx| move_selection(state, tx, 1))
        .build(k)
        .key("detail-next");
    let close = IconButton::new(k.glyph.close)
        .variant(IconButtonVariant::GhostMuted)
        .label("Close link details")
        .on_press(|state: &mut State| state.details_open = false)
        .build(k)
        .key("detail-close");
    let destination = link_final_url(state, occurrence).to_string();
    let source = occurrence.source.clone();
    let open = IconButton::new(&OPEN_LINK)
        .variant(IconButtonVariant::GhostMuted)
        .label("Open destination in browser")
        .on_press_tx({
            let url = destination.clone();
            move |_: &mut State, tx: &mut Tx| {
                let _ = tx.open_url(&url);
            }
        })
        .build(k);
    let mut body = col()
        .key("link-detail-body")
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .gap(10.0)
        .scroll(ScrollSpec {
            stick_bottom: false,
        })
        .child(
            row()
                .w_full()
                .gap(6.0)
                .center_y()
                .child(
                    text(link_state_label(state, occurrence))
                        .font(k.ty.body_medium)
                        .color(if link_is_finding(state, occurrence) {
                            k.c.danger.fg
                        } else if link_is_incomplete(state, occurrence) {
                            k.c.warning.fg
                        } else {
                            k.c.text_muted
                        }),
                )
                .child(el().grow(1.0))
                .child(open),
        );
    let reason = link_state_reason(state, occurrence);
    if !reason.is_empty() {
        body = body.child(
            text(reason.to_string())
                .font(k.ty.text_small)
                .color(k.c.text_muted)
                .wrap()
                .w_full()
                .key("link-detail-reason"),
        );
    }
    body = body
        .child(value_with_copy(
            k,
            "Destination",
            &destination,
            "Copy destination",
        ))
        .child(value_with_copy(
            k,
            "Source page",
            &source,
            "Copy source page",
        ))
        .child(
            Button::new("Show source page")
                .variant(ButtonVariant::Ghost)
                .control_size(ControlSize::Small)
                .on_press({
                    let source = source.clone();
                    move |state: &mut State| {
                        inspect_url_state(state, &source);
                    }
                })
                .build(k)
                .key("link-source-page"),
        )
        .child(value_with_copy(
            k,
            "Anchor text",
            &occurrence.anchor,
            "Copy anchor text",
        ))
        .child(value_with_copy(
            k,
            "Raw href",
            &occurrence.raw_href,
            "Copy raw href",
        ))
        .child(value_with_copy(
            k,
            "Fragment",
            &occurrence.fragment,
            "Copy fragment",
        ))
        .child(value_with_copy(
            k,
            "Capture stage",
            occurrence.stage.label(),
            "Copy capture stage",
        ))
        .child(value_with_copy(
            k,
            "Observed status",
            &link_status(state, occurrence)
                .map(|status| status.to_string())
                .unwrap_or_default(),
            "Copy observed status",
        ));
    if occurrence.truncated {
        body = body.child(muted_note(
            k,
            "The raw or resolved URL was bounded for evidence and was not treated as a fetch target.",
        ));
    }
    let chain = link_chain(state, occurrence);
    if !chain.is_empty() {
        body = body.child(value_with_copy(
            k,
            "Redirect chain",
            &chain.join("\n"),
            "Copy redirect chain",
        ));
    }
    if let Some(page) = state.pages.iter().find(|page| page.url == source)
        && !page.link_evidence_limit.is_empty()
    {
        body = body.child(muted_note(k, page.link_evidence_limit.clone()));
    }
    panel
        .child(
            row()
                .w_full()
                .center_y()
                .gap(4.0)
                .child(micro(k, "Link evidence"))
                .child(el().grow(1.0))
                .child(prev)
                .child(next)
                .child(close),
        )
        .child(body)
}

fn sitemap_detail(k: &Kit, state: &State) -> El {
    let panel = col()
        .key("detail")
        .w(320.0)
        .h_full()
        .gap(10.0)
        .px(14.0)
        .py(12.0)
        .border_sides([0.0, 0.0, 0.0, 1.0], k.c.border_weak);
    let cursor = state.view().selected.as_deref();

    let url_entry = state
        .sitemap
        .urls
        .iter()
        .find(|entry| cursor == Some(entry.url.as_str()));
    let file = state
        .sitemap
        .files
        .iter()
        .find(|file| cursor == Some(file.url.as_str()));

    let (heading, selected, fields) = match state.sitemap_view {
        SitemapView::Urls => match url_entry {
            Some(entry) => (
                "Sitemap URL",
                entry.url.clone(),
                sitemap_url_fields(entry, &state.pages),
            ),
            None => return sitemap_detail_empty(k, panel, "URL"),
        },
        SitemapView::Files => match file {
            Some(file) => ("Sitemap file", file.url.clone(), sitemap_file_fields(file)),
            None => return sitemap_detail_empty(k, panel, "file"),
        },
    };

    let copy_url = selected.clone();
    let open_url = selected.clone();
    let actions = row()
        .gap(4.0)
        .child(
            Button::new("Previous")
                .variant(ButtonVariant::GhostMuted)
                .control_size(ControlSize::Small)
                .help("Previous visible sitemap row")
                .on_press_tx(|state: &mut State, tx: &mut Tx| move_selection(state, tx, -1))
                .build(k)
                .key("sitemap-prev"),
        )
        .child(
            Button::new("Next")
                .variant(ButtonVariant::GhostMuted)
                .control_size(ControlSize::Small)
                .help("Next visible sitemap row")
                .on_press_tx(|state: &mut State, tx: &mut Tx| move_selection(state, tx, 1))
                .build(k)
                .key("sitemap-next"),
        )
        .child(
            IconButton::new(&rune_kit::glyphs::COPY)
                .variant(IconButtonVariant::GhostMuted)
                .label("Copy URL")
                .help("Copy URL")
                .on_press_tx(move |_: &mut State, tx: &mut Tx| tx.copy(copy_url.clone()))
                .build(k),
        )
        .child(
            IconButton::new(&OPEN_LINK)
                .variant(IconButtonVariant::GhostMuted)
                .label("Open in browser")
                .help("Open in browser")
                .on_press_tx(move |_: &mut State, tx: &mut Tx| {
                    let _ = tx.open_url(&open_url);
                })
                .build(k),
        )
        .child(
            IconButton::new(k.glyph.close)
                .variant(IconButtonVariant::GhostMuted)
                .label("Close sitemap details")
                .help("Close sitemap details")
                .on_press(|state: &mut State| state.details_open = false)
                .build(k)
                .key("sitemap-close"),
        );
    let header = panel
        .child(
            row()
                .w_full()
                .center_y()
                .gap(4.0)
                .child(micro(k, heading))
                .child(el().grow(1.0))
                .child(actions),
        )
        .child(
            text(selected)
                .key("detail-url")
                .font(k.ty.text_small)
                .color(k.c.text_muted)
                .wrap()
                .w_full(),
        )
        .child(el().w_full().h(1.0).fill(k.c.border_weak));
    let mut body = col()
        .key(format!(
            "sitemap-detail-body-{}-{}",
            state.selection_epoch,
            state.view().selected.as_deref().unwrap_or("")
        ))
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .gap(12.0)
        .scroll(ScrollSpec {
            stick_bottom: false,
        });
    if let Some(entry) = url_entry
        && entry.state == UrlState::Checked
        && state.pages.iter().any(|page| page.url == entry.url)
    {
        body = body.child(
            Button::new("Inspect fetched page")
                .variant(ButtonVariant::Neutral)
                .control_size(ControlSize::Small)
                .on_press_tx({
                    let url = entry.url.clone();
                    move |state: &mut State, tx: &mut Tx| inspect_url(state, tx, &url)
                })
                .build(k)
                .key("sitemap-inspect-page"),
        );
    }
    if let Some(entry) = url_entry
        && let Some(source) = entry.sources.first()
        && state.sitemap.files.iter().any(|file| &file.url == source)
    {
        body = body.child(
            Button::new("Inspect source sitemap")
                .variant(ButtonVariant::Ghost)
                .control_size(ControlSize::Small)
                .on_press_tx({
                    let url = source.clone();
                    move |state: &mut State, tx: &mut Tx| inspect_sitemap_file(state, tx, &url)
                })
                .build(k)
                .key("sitemap-inspect-source"),
        );
    }
    for (label, value) in fields {
        body = body.child(detail_field(k, label, &value));
    }
    header.child(body)
}

fn inspect_sitemap_file(state: &mut State, tx: &mut Tx, url: &str) {
    let Some(index) = state.sitemap.files.iter().position(|file| file.url == url) else {
        return;
    };
    state.tab = Tab::Sitemaps;
    state.sitemap_view = SitemapView::Files;
    let (column, dir) = state.view().sort.clone();
    state.table.set_sort(column, dir);
    state.view_mut().selected = Some(url.to_string());
    refresh_sitemap_visible_inner(state, true);
    let visible = state.sitemap_file_visible.iter().any(|visible| {
        state
            .sitemap
            .files
            .get(*visible)
            .is_some_and(|file| file.url == url)
    });
    if !visible {
        state.view_mut().query.replace_text("");
        state.view_mut().filter = CheckFilter::All;
        state.view_mut().selected = Some(url.to_string());
        refresh_sitemap_visible_inner(state, true);
    }
    let id = state.sitemap.files[index].url.clone();
    sync_selection(state);
    state.table.select(id.clone());
    state.table.reveal(id, tx);
    state.details_open = true;
}

fn sitemap_detail_empty(k: &Kit, panel: El, noun: &str) -> El {
    panel.child(micro(k, "Sitemap details")).child(
        text(format!("Select a sitemap {noun} to inspect it."))
            .font(k.ty.body)
            .color(k.c.text_muted)
            .wrap()
            .w_full(),
    )
}

fn sitemap_url_fields(entry: &SitemapUrl, pages: &[Page]) -> Vec<(&'static str, String)> {
    let mut fields = vec![
        ("State", entry.state.label().to_string()),
        (
            "Status",
            if entry.status == 0 {
                "—".into()
            } else {
                entry.status.to_string()
            },
        ),
        (
            "Source",
            if entry.sources.is_empty() {
                "—".into()
            } else {
                entry.sources.join(" · ")
            },
        ),
        (
            "Finding",
            if entry.issue.is_empty() {
                "OK".into()
            } else {
                entry.issue.clone()
            },
        ),
    ];
    if entry.state == UrlState::Checked {
        fields.push(("Indexability", entry.assessment.label.text().to_string()));
        let reasons = entry.assessment.all_reasons_text();
        fields.push((
            "Reasons",
            if reasons.is_empty() {
                "—".into()
            } else {
                reasons
            },
        ));
        fields.push(("Evidence", entry.assessment.evidence_text()));
        fields.push(("Read", entry.assessment.read_label().to_string()));
        let mut seen_targets = Vec::new();
        for declaration in &entry.assessment.evidence.canonicals {
            let Some(target) = declaration.resolved.as_deref() else {
                continue;
            };
            if declaration.state != calmtoad::indexability::CanonicalState::Valid {
                continue;
            }
            let Some(hash) = declaration.resolved_hash else {
                continue;
            };
            if seen_targets.contains(&hash) {
                continue;
            }
            seen_targets.push(hash);
            let check = if declaration.matches_url(&entry.url) {
                "Self · fetched".to_string()
            } else if let Some(other) = pages.iter().find(|page| declaration.matches_url(&page.url))
            {
                format!(
                    "Fetched · HTTP {} · {}",
                    other.status,
                    other.indexability.label.text()
                )
            } else {
                "Not checked in this crawl".to_string()
            };
            fields.push((
                "Canonical target",
                format!(
                    "{target} · {check}{}",
                    if declaration.truncated {
                        " · target text truncated"
                    } else {
                        ""
                    }
                ),
            ));
        }
    }
    if !entry.redirect_to.is_empty() {
        fields.push(("Redirect to", entry.redirect_to.clone()));
    }
    if !entry.canonical.is_empty() {
        fields.push(("Canonical", entry.canonical.clone()));
    }
    if !entry.content_type.is_empty() {
        fields.push(("Content type", mime(&entry.content_type)));
    }
    if !entry.error.is_empty() {
        fields.push(("Error", entry.error.clone()));
    }
    fields
}

fn sitemap_file_fields(file: &SitemapFile) -> Vec<(&'static str, String)> {
    vec![
        ("Origin", file.origin.label().to_string()),
        ("State", file.state.label().to_string()),
        (
            "HTTP status",
            if file.status == 0 {
                "—".into()
            } else {
                file.status.to_string()
            },
        ),
        ("Document", sitemap_kind_label(file.kind).to_string()),
        ("Depth", file.depth.to_string()),
        ("Entries", file.entries.to_string()),
        ("Page URLs", file.urls.to_string()),
        (
            "Issue",
            if file.issue.is_empty() {
                "OK".into()
            } else {
                file.issue.clone()
            },
        ),
    ]
}

fn sitemap_kind_label(kind: SitemapKind) -> &'static str {
    match kind {
        SitemapKind::Unknown => "—",
        SitemapKind::Urlset => "URL set",
        SitemapKind::Index => "Index",
    }
}

fn detail_field(k: &Kit, label: &str, value: &str) -> El {
    col()
        .w_full()
        .min_w(0.0)
        .gap(3.0)
        .child(micro(k, label))
        .child(
            text(value.to_string())
                .font(k.ty.text_small)
                .color(k.c.text_base)
                .wrap()
                .w_full(),
        )
}

fn status_message(state: &State) -> String {
    if let Some(notice) = &state.action_notice {
        return notice.clone();
    }
    let elapsed = state
        .crawl_started
        .map(|started| started.elapsed())
        .unwrap_or_default();
    match state.phase {
        RunPhase::Preparing => format!(
            "Preparing {} · {} pages · {}",
            state
                .run
                .as_ref()
                .map(|run| run.host.as_str())
                .unwrap_or("the site"),
            state.pages.len(),
            format_duration(elapsed)
        ),
        RunPhase::Crawling => format!("{} pages · {}", state.pages.len(), format_duration(elapsed)),
        RunPhase::Stopping => format!(
            "Stopping · {} pages · {}",
            state.pages.len(),
            format_duration(elapsed)
        ),
        _ => {
            if let Some(notice) = &state.export_notice {
                return match notice {
                    Ok(message) | Err(message) => message.clone(),
                };
            }
            if let Some(elapsed) = state.crawl_elapsed {
                format!("{} · {}", state.message, format_duration(elapsed))
            } else {
                state.message.clone()
            }
        }
    }
}

fn status_line(k: &Kit, state: &State) -> El {
    let message = status_message(state);
    let color =
        if state.phase.active() || matches!(state.phase, RunPhase::Stopped | RunPhase::Limited) {
            k.c.warning.fg
        } else if state.export_notice.as_ref().is_some_and(Result::is_err) || failed(state) {
            k.c.danger.fg
        } else if state.phase == RunPhase::Completed && !state.pages.is_empty() {
            k.c.success.fg
        } else {
            k.c.border_strong
        };
    row()
        .key("status")
        .w_full()
        .h(30.0)
        .px(GUTTER)
        .center_y()
        .gap(9.0)
        .border_sides([1.0, 0.0, 0.0, 0.0], k.c.border_weak)
        .child(
            if !state.phase.active()
                && state.pages.is_empty()
                && state.export_notice.is_none()
                && state.message.starts_with("Ready")
            {
                row()
            } else {
                row()
                    .grow(1.0)
                    .min_w(0.0)
                    .center_y()
                    .gap(9.0)
                    .child(dot(color))
                    .child(
                        text(message.clone())
                            .font(TextStyle::new(10.5, 400.0).mono().lh(15.0).tracking(0.2))
                            .color(k.c.text_muted)
                            .grow(1.0)
                            .min_w(0.0)
                            .truncate()
                            .help_when_truncated(message),
                    )
            },
        )
        .child(el().grow(1.0))
        .child(
            text(update_status(state))
                .font(TextStyle::new(10.5, 400.0).mono().lh(15.0).tracking(0.2))
                .color(k.c.text_muted),
        )
        .child(
            text(format!("v{}", update::CURRENT_VERSION))
                .font(TextStyle::new(10.5, 400.0).mono().lh(15.0).tracking(0.2))
                .color(k.c.text_faint),
        )
}

fn update_status(state: &State) -> String {
    match &state.update {
        UpdateUi::Checking => "Checking for updates".into(),
        UpdateUi::UpToDate => "Up to date".into(),
        UpdateUi::Available(offered) => format!("{} available", offered.version),
        UpdateUi::Downloading { .. } => "Downloading update".into(),
        UpdateUi::Ready(_) => "Restart to update".into(),
        UpdateUi::Failed(_) => "Update failed".into(),
        UpdateUi::Installing => "Installing update".into(),
        UpdateUi::Idle => String::new(),
    }
}

fn format_duration(duration: Duration) -> String {
    if duration.as_millis() < 1_000 {
        format!("{}ms", duration.as_millis())
    } else {
        format!("{:.1}s", duration.as_secs_f64())
    }
}

fn mime(content_type: &str) -> String {
    let mime = content_type.split(';').next().unwrap_or("").trim();
    if mime.is_empty() {
        "—".into()
    } else {
        mime.to_string()
    }
}

fn dash(value: &str) -> String {
    if value.is_empty() {
        "—".into()
    } else {
        value.to_string()
    }
}

fn switch_tab(state: &mut State, tab: Tab) {
    let was_structured = structured_view_active(state);
    state.tab = tab;
    if was_structured && !structured_view_active(state) {
        cancel_structured_refresh(state);
    }
    state.relation_pages = RelationPages::default();
    state.selection_epoch = state.selection_epoch.wrapping_add(1);
    let (column, dir) = state.view().sort.clone();
    state.table.set_sort(column, dir);
    sort_pages(state);
}

fn select_scene_url(state: &mut State, url: &str) {
    state.relation_pages = RelationPages::default();
    state.selection_epoch = state.selection_epoch.wrapping_add(1);
    state.view_mut().selected = Some(url.to_string());
    sort_pages(state);
    state.table.select(url.to_string());
}

/// A complete document assessment for an offline scene page, matching the sample fixtures.
#[cfg_attr(not(test), allow(dead_code))]
fn scene_complete_assessment(page: &Page) -> Assessment {
    let mut evidence = calmtoad::indexability::PageEvidence {
        read: if page.status == 200 && page.content_type.to_ascii_lowercase().contains("html") {
            ReadState::Complete
        } else {
            ReadState::NotRead
        },
        ..Default::default()
    };
    if !page.canonical.is_empty()
        && let Ok(url) = url::Url::parse(&page.url)
    {
        evidence
            .canonicals
            .push(calmtoad::indexability::canonical_declaration(
                Some(&page.canonical),
                &url,
            ));
    }
    calmtoad::indexability::assess(
        &page.url,
        page.status,
        &page.content_type,
        &page.redirect_to,
        &page.error,
        evidence,
        CaptureInfo::html(),
    )
}

fn scene_empty(_state: &mut State) {}
fn scene_sample(state: &mut State) {
    load_sample(state);
}
fn scene_overview(state: &mut State) {
    load_sample(state);
    switch_tab(state, Tab::Overview);
}
fn overview_scene_page(n: usize, host: &str) -> Page {
    let url = if n == 1 {
        format!("https://{host}/")
    } else {
        format!("https://{host}/page-{n}")
    };
    let mut page = crawl::sample_pages()
        .into_iter()
        .nth(3)
        .expect("the sample keeps a clean page");
    page.url = url.clone();
    page.status = 200;
    page.content_type = "text/html; charset=utf-8".into();
    page.title = format!("Page {n} of the calm crawl guide");
    page.meta_description = format!(
        "Page {n} explains how the crawl reads titles, links, images and responses without guessing."
    );
    page.h1s = vec![format!("Page {n}: what this crawl found")];
    page.canonical = url;
    page.words = 120;
    page.depth = (n % 3) as u8;
    page.images = 1;
    page.images_missing_alt = 0;
    page.links = Arc::new(Vec::new());
    page.link_evidence = Arc::new(Vec::new());
    page.indexability = scene_complete_assessment(&page);
    page
}

fn overview_scene_sitemap(pages: &[Page], not_reached: usize) -> SitemapReport {
    let mut report = SitemapReport::default();
    report.discovery_done = true;
    report.insert_file(SitemapFile {
        url: "https://example.com/sitemap.xml".into(),
        origin: calmtoad::sitemap::SitemapOrigin::Robots,
        state: FileState::Ok,
        status: 200,
        kind: SitemapKind::Urlset,
        entries: pages.len() + not_reached,
        urls: pages.len() + not_reached,
        ..SitemapFile::default()
    });
    for page in pages {
        report.insert_url(SitemapUrl {
            url: page.url.clone(),
            sources: vec!["https://example.com/sitemap.xml".into()],
            state: UrlState::Checked,
            status: page.status,
            content_type: page.content_type.clone(),
            assessment: Box::new(page.indexability.clone()),
            ..SitemapUrl::default()
        });
    }
    for n in 1..=not_reached {
        report.insert_url(SitemapUrl {
            url: format!("https://example.com/later-{n}"),
            sources: vec!["https://example.com/sitemap.xml".into()],
            state: UrlState::NotChecked,
            ..SitemapUrl::default()
        });
    }
    report
}

fn prepare_overview_scene(
    state: &mut State,
    pages: Vec<Page>,
    phase: RunPhase,
    message: String,
    elapsed: Duration,
    not_reached: usize,
) {
    state.url.replace_text("https://example.com/");
    state.max_pages = pages.len();
    set_pages(state, pages, message.clone());
    state.phase = phase;
    state.run_outcome = Some(message);
    state.crawl_elapsed = Some(elapsed);
    if let Some(run) = state.run.as_mut() {
        run.limits.max_pages = 40;
        run.sitemaps = true;
    }
    state.sitemap = overview_scene_sitemap(&state.pages, not_reached);
    state.sitemap_discovering = false;
    state.content_phase = ContentPhase::Idle;
    state.content_analysis = None;
    analyze_content_now(state);
    state.overview_all_checks_open = true;
    state.overview_optional_open = false;
    state.counts_dirty = true;
    let _ = refresh_counts(state, true);
    switch_tab(state, Tab::Overview);
}

fn scene_overview_clean(state: &mut State) {
    let mut pages = (1..=40)
        .map(|n| overview_scene_page(n, "example.com"))
        .collect::<Vec<_>>();
    install_sample_content(&mut pages);
    prepare_overview_scene(
        state,
        pages,
        RunPhase::Completed,
        "40 pages on example.com".into(),
        Duration::from_secs_f32(2.4),
        0,
    );
}

fn scene_overview_capped(state: &mut State) {
    let mut pages = (1..=40)
        .map(|n| overview_scene_page(n, "example.com"))
        .collect::<Vec<_>>();
    for n in 1..=11 {
        pages[n - 1].title.clear();
    }
    for n in 12..=13 {
        pages[n - 1].meta_description.clear();
    }
    install_sample_content(&mut pages);
    prepare_overview_scene(
        state,
        pages,
        RunPhase::Limited,
        "40 pages on example.com · stopped at the 40 page limit".into(),
        Duration::from_secs_f32(3.0),
        81,
    );
}

fn scene_overview_serious(state: &mut State) {
    let mut pages = (1..=40)
        .map(|n| overview_scene_page(n, "example.com"))
        .collect::<Vec<_>>();
    pages[0].status = 500;
    pages[0].title.clear();
    pages[0].meta_description.clear();
    pages[0].indexability = scene_complete_assessment(&pages[0]);
    for n in 2..=12 {
        pages[n - 1].title.clear();
    }
    for n in 13..=14 {
        pages[n - 1].meta_description.clear();
    }
    install_sample_content(&mut pages);
    prepare_overview_scene(
        state,
        pages,
        RunPhase::Completed,
        "40 pages on example.com · homepage returned a 500".into(),
        Duration::from_secs_f32(2.8),
        0,
    );
}
fn scene_overview_limited(state: &mut State) {
    scene_limited(state);
    switch_tab(state, Tab::Overview);
}
fn scene_overview_failed(state: &mut State) {
    scene_failed(state);
    switch_tab(state, Tab::Overview);
}
fn scene_overview_unavailable(state: &mut State) {
    load_sample(state);
    scene_browser_unavailable(state);
    switch_tab(state, Tab::Overview);
}
fn scene_sitemap_options(state: &mut State) {
    load_sample(state);
    state.crawl_options_open = true;
    switch_tab(state, Tab::Overview);
}
fn scene_titles(state: &mut State) {
    load_sample(state);
    switch_tab(state, Tab::Titles);
}
fn scene_meta(state: &mut State) {
    load_sample(state);
    switch_tab(state, Tab::Meta);
}
fn scene_h1(state: &mut State) {
    load_sample(state);
    switch_tab(state, Tab::H1);
}
fn scene_response(state: &mut State) {
    load_sample(state);
    switch_tab(state, Tab::Response);
}
fn scene_canonical(state: &mut State) {
    load_sample(state);
    switch_tab(state, Tab::Canonical);
}
fn scene_images(state: &mut State) {
    load_sample(state);
    switch_tab(state, Tab::Images);
}
fn scene_url_list(state: &mut State) {
    let input = "https://example.com/products/widget\n\
        https://example.com/products/widget#details\n\
        https://example.com/blog/post?utm=1\n\
        https://cdn.example.com/asset\n\
        ftp://example.com/legacy\n\
        https://example.com/docs";
    let scope = url_list::Scope::from_seed("https://example.com/").expect("scene scope");
    let preview = Arc::new(url_list::parse_paste(input, &scope).expect("scene list"));
    let mut prepared = list_snapshot(
        preview.as_ref(),
        "",
        CheckFilter::All,
        &("source".to_string(), SortDir::Ascending),
    );
    for entry in &mut prepared.coverage {
        if entry.outcome != ListOutcome::Unchecked {
            continue;
        }
        match entry.normalized.as_str() {
            "https://example.com/products/widget" => {
                entry.outcome = ListOutcome::Checked;
                entry.reason = "HTTP 200".into();
                entry.status = 200;
                entry.final_url = "https://example.com/products/widget".into();
            }
            "https://example.com/blog/post?utm=1" => {
                entry.outcome = ListOutcome::Blocked;
                entry.reason = "robots.txt disallows this URL".into();
            }
            "https://example.com/docs" => {
                entry.outcome = ListOutcome::Failed;
                entry.reason = "Connection reset by peer".into();
            }
            _ => {}
        }
    }
    prepared.search_index = prepared
        .coverage
        .iter()
        .map(list_search_text)
        .collect::<Vec<_>>();
    prepared.counts = ViewCounts {
        total: prepared.coverage.len(),
        findings: prepared
            .coverage
            .iter()
            .filter(|entry| entry.outcome.is_finding())
            .count(),
        incomplete: prepared
            .coverage
            .iter()
            .filter(|entry| entry.outcome.is_incomplete())
            .count(),
    };
    state.url.replace_text("https://example.com/");
    state.pages_limit.replace_text("50");
    state.list_mode = true;
    state.list_input.replace_text(input);
    state.list_file_label.clear();
    state.list_preview_scope = "https://example.com/".into();
    state.list_preview_dirty = false;
    state.list_preview_error = None;
    state.list_preview = Some(preview.clone());
    state.list_view.query.replace_text("");
    state.list_view.filter = CheckFilter::All;
    state.list_view.sort = ("source".into(), SortDir::Ascending);
    state.list_view.selected = None;
    install_list_prepared(state, prepared);
    state.run = Some(RunContext {
        seed: "https://example.com/".into(),
        host: "example.com".into(),
        limits: Limits {
            max_pages: 50,
            max_depth: MAX_DEPTH,
        },
        rendering: RenderMode::Html,
        sitemaps: false,
        check_links: false,
        accessibility: false,
        started_utc: inventory::utc_now(),
        extraction_rules: Vec::new(),
        list_total: preview.eligible,
    });
    state.phase = RunPhase::Completed;
    state.message = "1 of 3 URLs checked on example.com · 1 failed · 1 blocked".into();
    state.run_outcome = Some(state.message.clone());
    state.max_pages = 50;
    state.tab = Tab::Coverage;
    state.details_open = false;
    state.table.set_sort("source", SortDir::Ascending);
    refresh_list_visible_forced(state);
}

fn scene_links(state: &mut State) {
    load_sample(state);
    switch_tab(state, Tab::Links);
}
fn scene_link_evidence(state: &mut State) {
    load_sample(state);
    state.links_view = LinksView::Evidence;
    switch_tab(state, Tab::Links);
    refresh_visible_forced(state);
}
fn scene_link_evidence_detail(state: &mut State) {
    scene_link_evidence(state);
    if let Some(id) = state.link_row_keys.first().cloned() {
        state.link_view.selected = Some(id.clone());
        state.table.select(id);
        state.details_open = true;
    }
}
fn scene_inventory_scope(state: &mut State) {
    load_sample(state);
    state.inventory_scope_open = true;
    switch_tab(state, Tab::Overview);
}
fn sample_structured(html: &str, complete: bool) -> Arc<structured_data::PageReport> {
    let doc = Html::parse_document(html);
    let budget = structured_data::StructuredBudget::default();
    structured_data::Inspection::new(&budget, None).inspect(&doc, EvidenceStage::Document, complete)
}

fn scene_accessibility_report(
    budget: &Arc<accessibility::Budget>,
    url: &str,
    kind: Option<accessibility::ResultKind>,
    nodes: usize,
    html: &str,
) -> Arc<accessibility::Report> {
    let rules = kind
        .map(|kind| {
            vec![accessibility::RuleResult {
                rule_id: "image-alt".into(),
                title: "Images must have alternate text".into(),
                description: "Ensures every image has alternate text".into(),
                impact: accessibility::Impact::Critical,
                kind,
                tags: vec!["wcag2a".into(), "wcag111".into()],
                help_url: "https://dequeuniversity.com/rules/axe/4.14/image-alt".into(),
                nodes_reported: nodes,
                nodes_truncated: false,
                fields_truncated: false,
                tags_truncated: false,
                nodes: (0..nodes)
                    .map(|index| accessibility::NodeOccurrence {
                        ordinal: index + 1,
                        impact: accessibility::Impact::Critical,
                        target: vec![vec!["#hero".into(), "img.hero".into()]],
                        target_truncated: false,
                        html: format!("{html}#{index}"),
                        html_truncated: false,
                        failure: "Fix any of the following: element has no alt".into(),
                        failure_truncated: false,
                    })
                    .collect(),
            }]
        })
        .unwrap_or_default();
    let scan = accessibility::Scan {
        state: accessibility::ExecutionState::Completed,
        reason: String::new(),
        requested_url: url.into(),
        observed_url: url.into(),
        frame_id: "scene-frame".into(),
        browser: "Chrome (scene)".into(),
        elapsed_ms: 42,
        scanned_at: 1_765_000_000,
        document_url: url.into(),
        engine_version: accessibility::ENGINE_VERSION.into(),
        profile: accessibility::PROFILE_ID.into(),
        tags: accessibility::PROFILE_TAGS
            .iter()
            .map(|tag| (*tag).to_string())
            .collect(),
        viewport: accessibility::Viewport {
            width: 1365,
            height: 768,
        },
        preflight_elements: Some(38),
        selected_rules: vec!["image-alt".into(), "label".into()],
        selected_rules_truncated: false,
        returned_rules: vec!["image-alt".into(), "label".into()],
        returned_rules_truncated: false,
        outcome: accessibility::OutcomeSummary {
            violation_rules: usize::from(kind == Some(accessibility::ResultKind::Violation)),
            incomplete_rules: usize::from(kind == Some(accessibility::ResultKind::NeedsReview)),
            pass_rules: 12,
            inapplicable_rules: 31,
        },
        coverage: accessibility::Coverage {
            elements_limit: accessibility::MAX_PREFLIGHT_ELEMENTS,
            preflight_elements: Some(38),
            rules_reported: kind.map(|_| 1),
            rules_retained: usize::from(kind.is_some()),
            nodes_reported: kind.map(|_| nodes),
            nodes_retained: if kind.is_some() { nodes } else { 0 },
            occurrences_reported: kind.map(|_| nodes),
            occurrences_retained: if kind.is_some() { nodes } else { 0 },
            payload_bytes: 2048,
            ..Default::default()
        },
        rules,
        payload_bytes: 2048,
    };
    Arc::new(accessibility::Report::from_scan(scan, budget))
}

fn scene_refresh_accessibility_now(state: &mut State) {
    let view = state.accessibility_view;
    let query = normalized_query(&state.view().query.text);
    let filter = state.view().filter;
    let sort = state.view().sort.clone();
    let facts = state
        .pages
        .iter()
        .enumerate()
        .map(|(index, page)| (index, page.accessibility.clone()))
        .collect::<Vec<_>>();
    if let Some(outcome) = compute_accessibility_outcome(
        view,
        0,
        0,
        facts.len(),
        facts,
        &query,
        filter,
        &sort,
        &AtomicBool::new(false),
    ) {
        state.accessibility_pages_visible = outcome.pages_visible;
        state.accessibility_rule_rows = outcome.rule_rows;
        state.accessibility_rule_visible = outcome.rule_visible;
        state.accessibility_index_limited = outcome.limited;
        state.view_counts = outcome.counts;
    }
    sync_selection(state);
}

fn scene_accessibility_pages(state: &mut State) {
    let pages = crawl::sample_pages();
    set_pages(state, pages, "9 pages on example.com".into());
    let budget = state.accessibility_budget.clone();
    state.pages[0].accessibility = scene_accessibility_report(
        &budget,
        &state.pages[0].url.clone(),
        Some(accessibility::ResultKind::Violation),
        2,
        "<img class=\"hero\">",
    );
    state.pages[1].accessibility = scene_accessibility_report(
        &budget,
        &state.pages[1].url.clone(),
        Some(accessibility::ResultKind::NeedsReview),
        1,
        "<span>",
    );
    state.pages[2].accessibility = Arc::new(accessibility::Report::declined(
        accessibility::ExecutionState::Failed,
        "The accessibility audit did not finish within its bounded window",
        state.pages[2].url.clone(),
        accessibility::Viewport {
            width: 1365,
            height: 768,
        },
        "Chrome (scene)",
    ));
    state.pages[3].accessibility = Arc::new(accessibility::Report::requires_browser(
        state.pages[3].url.clone(),
        accessibility::Viewport {
            width: 1365,
            height: 768,
        },
    ));
    state.pages[4].accessibility = Arc::new(accessibility::Report::not_requested());
    state.accessibility_checked = true;
    if let Some(run) = &mut state.run {
        run.accessibility = true;
    }
    state.internal_view = InternalView::Accessibility;
    state.accessibility_view = AccessibilityView::Pages;
    state.accessibility_pages_view.filter = CheckFilter::All;
    switch_tab(state, Tab::Internal);
    scene_refresh_accessibility_now(state);
    if let Some(key) = state
        .accessibility_pages_visible
        .iter()
        .filter_map(|index| state.pages.get(*index))
        .find(|page| page.accessibility.is_finding())
        .map(|page| page.url.clone())
    {
        state.accessibility_pages_view.selected = Some(key.clone());
        state.table.select(key);
        state.details_open = true;
    }
}

fn scene_accessibility_rules(state: &mut State) {
    scene_accessibility_pages(state);
    state.accessibility_view = AccessibilityView::Rules;
    state.accessibility_rules_view.filter = CheckFilter::All;
    scene_refresh_accessibility_now(state);
    if let Some(key) = state
        .accessibility_rule_visible
        .first()
        .and_then(|index| state.accessibility_rule_rows.get(*index))
        .map(|rule| rule.key.clone())
    {
        state.accessibility_rules_view.selected = Some(key.clone());
        state.table.select(key);
        state.details_open = true;
    }
}

fn scene_accessibility_partial(state: &mut State) {
    scene_accessibility_pages(state);
    state.accessibility_pages_view.filter = CheckFilter::Incomplete;
    scene_refresh_accessibility_now(state);
}

fn scene_accessibility_off(state: &mut State) {
    load_sample(state);
    state.accessibility_checked = false;
    if let Some(run) = &mut state.run {
        run.accessibility = false;
    }
    state.internal_view = InternalView::Accessibility;
    state.accessibility_view = AccessibilityView::Pages;
    state.accessibility_pages_view.filter = CheckFilter::All;
    switch_tab(state, Tab::Internal);
    scene_refresh_accessibility_now(state);
}

fn scene_structured_data_pages(state: &mut State) {
    let mut pages = crawl::sample_pages();
    pages[0].structured = sample_structured(
        r##"<main>
          <script type="application/ld+json" id="organization">
            {"@context":"https://schema.org","@type":["Organization","LocalBusiness"],
             "@id":"https://example.com/#org","name":"Example",
             "employee":{"@type":"Person","@id":"#person"}}
          </script>
        </main>"##,
        true,
    );
    pages[1].structured = sample_structured(
        r#"<main><script type="application/ld+json">{"@type":"Product","offers":}</script></main>"#,
        true,
    );
    pages[2].structured = sample_structured(
        r#"<main><script type="application/ld+json">{"@type":"Article","headline":"One","headline":"Two"}</script></main>"#,
        true,
    );
    pages[3].structured = structured_data::PageReport::unavailable(
        "Rendered DOM unavailable; source fallback is not used for structured data",
        EvidenceStage::Rendered,
    )
    .into();
    pages[4].structured = sample_structured(
        r#"<main><script type="application/ld+json">{"@type":["WebPage"],"@graph":[{"@type":"Person"},{"@type":"Organization"}]}</script></main>"#,
        true,
    );
    pages[5].structured = sample_structured(
        r#"<main><script src="https://example.com/data.json" type="application/ld+json"></script></main>"#,
        true,
    );
    pages[6].structured = sample_structured("<main><p>No JSON-LD here</p></main>", true);
    pages[7].structured = sample_structured("<main><p>No JSON-LD here either</p></main>", true);
    pages[8].structured = structured_data::PageReport::unavailable(
        "Response is not an HTML document",
        EvidenceStage::Document,
    )
    .into();
    set_pages(state, pages, "9 pages on example.com".into());
    state.internal_view = InternalView::StructuredData;
    state.structured_subview = StructuredView::Pages;
    state.structured_pages_view.filter = CheckFilter::All;
    switch_tab(state, Tab::Internal);
    refresh_visible_forced(state);
    if let Some(key) = state
        .structured_pages_visible
        .iter()
        .filter_map(|index| state.pages.get(*index))
        .find(|page| page.structured.has_confirmed_finding())
        .map(|page| page.url.clone())
    {
        state.structured_pages_view.selected = Some(key.clone());
        state.table.select(key);
        state.details_open = true;
    }
}

fn scene_structured_data_blocks(state: &mut State) {
    scene_structured_data_pages(state);
    state.structured_subview = StructuredView::Blocks;
    state.structured_blocks_view.query.replace_text("");
    state.structured_blocks_view.filter = CheckFilter::All;
    refresh_visible_forced(state);
    if let Some(key) = state.structured_block_keys.first().cloned() {
        state.structured_blocks_view.selected = Some(key.clone());
        state.table.select(key);
        state.details_open = true;
    }
}

fn scene_duplicate_content(state: &mut State) {
    let mut pages = crawl::sample_pages();
    let base = (0..80)
        .map(|index| format!("shared-content-token-{index}"))
        .collect::<Vec<_>>()
        .join(" ");
    let mut similar = base.clone();
    similar = similar.replacen("shared-content-token-0", "different-opening-token", 1);
    pages[0].content = sample_content(&format!(
        "<main><h1>Shared article</h1><p>{base}</p></main>"
    ));
    pages[1].content = sample_content(&format!(
        "<main><h1>Shared article</h1><p>{base}</p></main>"
    ));
    pages[2].content = sample_content(&format!(
        "<main><h1>Nearly shared article</h1><p>{similar}</p></main>"
    ));
    pages[3].content = sample_content("<main><h1>Short</h1><p>Only a few words.</p></main>");
    set_pages(state, pages, "9 pages on example.com".into());
    analyze_content_now(state);
    state.internal_view = InternalView::DuplicateContent;
    state.duplicate_subview = DuplicateSubview::SameText;
    switch_tab(state, Tab::Internal);
    refresh_visible_forced(state);
    if let Some(key) = state.content_row_keys.first().cloned() {
        state.duplicate_view.selected = Some(key.clone());
        state.table.select(key);
        state.details_open = true;
    }
}

fn scene_duplicate_content_similar(state: &mut State) {
    scene_duplicate_content(state);
    state.duplicate_subview = DuplicateSubview::Similar;
    state.details_open = false;
    refresh_visible_forced(state);
}

fn scene_duplicate_content_not_compared(state: &mut State) {
    scene_duplicate_content(state);
    state.duplicate_subview = DuplicateSubview::NotCompared;
    state.details_open = false;
    refresh_visible_forced(state);
}

fn scene_extraction_editor(state: &mut State) {
    load_sample(state);
    state.extraction_drafts = vec![
        ExtractionDraft {
            id: "rule-price".into(),
            name: TextEdit::new("Price"),
            selector: TextEdit::new(".price"),
            attribute: TextEdit::new(""),
            output: extract::ExtractionOutput::Text,
            mode: extract::MatchMode::First,
        },
        ExtractionDraft {
            id: "rule-link".into(),
            name: TextEdit::new("Primary link"),
            selector: TextEdit::new("a.primary"),
            attribute: TextEdit::new("href"),
            output: extract::ExtractionOutput::Attribute,
            mode: extract::MatchMode::All,
        },
    ];
    state.extraction_editor_open = true;
    state.crawl_options_open = false;
}
fn scene_extraction_results(state: &mut State) {
    load_sample(state);
    let rules = vec![ExtractionRule {
        id: "rule-price".into(),
        name: "Price".into(),
        selector: ".price".into(),
        output: extract::ExtractionOutput::Text,
        attribute: String::new(),
        mode: extract::MatchMode::First,
    }];
    if let Some(run) = state.run.as_mut() {
        run.extraction_rules = rules.clone();
    }
    if let Some(page) = state.pages.first_mut() {
        page.extraction = Arc::new(vec![extract::ExtractionOutcome {
            rule_id: "rule-price".into(),
            state: extract::ExtractionState::Matched,
            values: vec!["$49".into()],
            stage: Some(EvidenceStage::Document),
            reason: String::new(),
            limited: false,
        }]);
    }
    switch_tab(state, Tab::Internal);
    state.url.replace_text("https://example.com/");
    if let Some(page) = state.pages.first() {
        let url = page.url.clone();
        state.view_mut().selected = Some(url.clone());
        state.table.select(url);
    }
    state.details_open = true;
    state.extraction_open = true;
}
fn scene_extraction_preview(state: &mut State) {
    scene_extraction_editor(state);
    state
        .extraction_preview_url
        .replace_text("https://example.com/");
    state.extraction_preview = ExtractionPreviewUi::Done {
        url: "https://example.com/".into(),
        message: "1 page on example.com".into(),
        outcomes: vec![
            extract::ExtractionOutcome {
                rule_id: "rule-price".into(),
                state: extract::ExtractionState::Matched,
                values: vec!["$49".into()],
                stage: Some(EvidenceStage::Document),
                reason: String::new(),
                limited: false,
            },
            extract::ExtractionOutcome {
                rule_id: "rule-link".into(),
                state: extract::ExtractionState::NoMatch,
                values: Vec::new(),
                stage: Some(EvidenceStage::Document),
                reason: "No element matched".into(),
                limited: false,
            },
        ],
        mode: RenderMode::Html,
        rules: draft_rules(&state.extraction_drafts),
    };
}
fn scene_sitemaps(state: &mut State) {
    load_sample(state);
    switch_tab(state, Tab::Sitemaps);
}
fn scene_sitemap_files(state: &mut State) {
    scene_sitemaps(state);
    state.sitemap_view = SitemapView::Files;
    let (column, dir) = state.view().sort.clone();
    state.table.set_sort(column, dir);
    sort_sitemap(state);
}

fn scene_sitemap_files_findings(state: &mut State) {
    scene_sitemap_files(state);
    state.view_mut().filter = CheckFilter::Findings;
    sort_sitemap(state);
}
fn scene_indexability(state: &mut State) {
    load_indexability_sample(state);
}

fn scene_filter_empty(state: &mut State) {
    load_sample(state);
    switch_tab(state, Tab::Titles);
    state.view_mut().query.replace_text("no-such-result");
    refresh_visible_forced(state);
}

fn scene_filter_findings(state: &mut State) {
    load_sample(state);
    switch_tab(state, Tab::Titles);
    state.view_mut().filter = CheckFilter::Findings;
    sort_pages(state);
}

fn scene_filter_incomplete(state: &mut State) {
    load_browser_sample(state);
    switch_tab(state, Tab::Internal);
    state.view_mut().filter = CheckFilter::Incomplete;
    sort_pages(state);
}

fn scene_titles_duplicate(state: &mut State) {
    load_sample(state);
    switch_tab(state, Tab::Titles);
    select_scene_url(state, "https://example.com/pricing");
    state.details_open = true;
}

fn scene_h1_multiple(state: &mut State) {
    load_sample(state);
    switch_tab(state, Tab::H1);
    select_scene_url(state, "https://example.com/guides/launch");
    state.details_open = true;
}

fn scene_links_detail(state: &mut State) {
    load_sample(state);
    switch_tab(state, Tab::Links);
    select_scene_url(state, "https://example.com/");
    state.details_open = true;
}

fn scene_response_redirect(state: &mut State) {
    load_sample(state);
    switch_tab(state, Tab::Response);
    select_scene_url(state, "https://example.com/old-pricing");
    state.details_open = true;
}

fn scene_canonical_detail(state: &mut State) {
    load_sample(state);
    switch_tab(state, Tab::Canonical);
    select_scene_url(state, "https://example.com/blog/notes");
    state.details_open = true;
}

fn scene_images_detail(state: &mut State) {
    load_sample(state);
    switch_tab(state, Tab::Images);
    select_scene_url(state, "https://example.com/guides/launch");
    state.details_open = true;
}

fn scene_run_details(state: &mut State) {
    load_sample(state);
    state.run_details_open = true;
}

fn scene_run_snapshot(state: &mut State) {
    load_sample(state);
    state.use_sitemaps = false;
    state.url.replace_text("not a url");
    state.pages_limit.replace_text("0");
    state.depth_limit.replace_text("11");
    state.field_errors = validate_start(state).expect_err("invalid next setup");
    state.message = state.field_errors.summary();
    state.run_details_open = true;
}

fn scene_invalid_input(state: &mut State) {
    load_sample(state);
    state.pages_limit.replace_text("0");
    state.depth_limit.replace_text("11");
    state.url.replace_text("not a url");
    state.field_errors = validate_start(state).expect_err("invalid setup");
    state.message = state.field_errors.summary();
    focus_first_error(state);
}

fn scene_preparing(state: &mut State) {
    load_sample(state);
    state.phase = RunPhase::Preparing;
    state.crawl_started = Some(Instant::now());
    state.message = "Preparing https://example.com/…".into();
    state.pages.clear();
    state.visible.clear();
    state.search_index.clear();
    state.counts = Counts::default();
    state.overview = OverviewCounts::default();
    state.view_counts = ViewCounts::default();
    state.overview_model = OverviewModel::default();
    state.sitemap = SitemapReport::default();
    state.sitemap_discovering = state.use_sitemaps;
    state.table.clear_selection();
    state.counts_dirty = true;
    let _ = refresh_counts(state, true);
    switch_tab(state, Tab::Overview);
}

fn scene_stopping(state: &mut State) {
    load_sample(state);
    state.phase = RunPhase::Stopping;
    state.crawl_started = Some(Instant::now());
    state.message = "Stopping…".into();
    // The cached model was built under Completed; rebuild it for the active phase.
    state.counts_dirty = true;
    let _ = refresh_counts(state, true);
    switch_tab(state, Tab::Overview);
}

fn scene_limited(state: &mut State) {
    load_sample(state);
    state.phase = RunPhase::Limited;
    state.crawl_elapsed = Some(Duration::from_millis(2_140));
    state.message = "9 pages on example.com · stopped at the 40 page limit".into();
    state.run_outcome = Some(state.message.clone());
    // Coverage is phase-dependent; rebuild after the terminal phase is set.
    state.counts_dirty = true;
    let _ = refresh_counts(state, true);
}

fn scene_failed(state: &mut State) {
    state.phase = RunPhase::Failed;
    state.pages.clear();
    reset_inspector_dataset(state);
    state.search_index.clear();
    if let Some(job) = state.structured_export_job.take() {
        job.cancel.store(true, Ordering::Relaxed);
    }
    reset_structured_view_cache(state);
    state.visible.clear();
    state.counts = Counts::default();
    state.view_counts = ViewCounts::default();
    state.overview = OverviewCounts::default();
    state.overview_model = OverviewModel::default();
    state.sitemap = SitemapReport::default();
    state.run = Some(RunContext {
        seed: "https://example.com/".into(),
        host: "example.com".into(),
        limits: Limits {
            max_pages: DEFAULT_MAX_PAGES,
            max_depth: MAX_DEPTH,
        },
        rendering: RenderMode::Html,
        sitemaps: true,
        check_links: false,
        accessibility: false,
        started_utc: inventory::utc_now(),
        extraction_rules: Vec::new(),
        list_total: 0,
    });
    state.message = "Crawl failed · no response".into();
    state.counts_dirty = true;
    let _ = refresh_counts(state, true);
}
fn scene_indexability_details(state: &mut State) {
    load_indexability_sample(state);
    select_scene_url(state, "https://example.com/wholesale");
    state.details_open = true;
}
fn scene_indexability_clean_details(state: &mut State) {
    load_indexability_sample(state);
    let url = state
        .pages
        .iter()
        .find(|page| page.indexability.label == Label::NoBlockFound)
        .map(|page| page.url.clone())
        .expect("the mixed fixture keeps a clean page");
    select_scene_url(state, &url);
    state.details_open = true;
}
fn scene_indexability_incomplete_details(state: &mut State) {
    load_browser_sample(state);
    let url = state
        .pages
        .iter()
        .find(|page| page_incomplete(page))
        .map(|page| page.url.clone())
        .expect("the browser fixture keeps an incomplete capture");
    select_scene_url(state, &url);
    state.details_open = true;
}
fn browser_sample_status() -> BrowserStatus {
    BrowserStatus::Ready {
        path: PathBuf::from("/Applications/Google Chrome.app/Contents/MacOS/Google Chrome"),
        application: Some(PathBuf::from("/Applications/Google Chrome.app")),
        version: "Chrome/157.0.8103.40".into(),
        label: "Google Chrome".into(),
    }
}

fn recapture(page: &mut Page, state: RenderState) {
    let complete = state == RenderState::Captured;
    let summary = RenderSummary {
        state,
        reason: match state {
            RenderState::TimedOut => {
                "The page did not reach DOMContentLoaded before the deadline.".into()
            }
            RenderState::Blocked => {
                "The document navigation was outside the crawl scope or blocked by robots.txt."
                    .into()
            }
            RenderState::Navigated => {
                "A script changed the document URL; the destination was queued separately.".into()
            }
            RenderState::Truncated => {
                "A resource limit stopped loading before the page was complete.".into()
            }
            _ => String::new(),
        },
        browser: "Chrome/157.0.8103.40".into(),
        observed_url: page.url.clone(),
        source_captured: true,
        source_state: SourceState::Captured,
        source_note: if complete {
            String::new()
        } else {
            "The rendered DOM did not finish; the source capture is shown instead.".into()
        },
        rendered_captured: complete,
        rendered_truncated: state == RenderState::Truncated,
        resource_failures: Vec::new(),
        navigation_to: String::new(),
        elapsed_ms: if complete { 1_840 } else { 15_000 },
        requests: 18,
    };
    page.indexability = calmtoad::indexability::assess(
        &page.url,
        page.status,
        &page.content_type,
        &page.redirect_to,
        &page.error,
        page.indexability.evidence.clone(),
        CaptureInfo {
            mode: CaptureMode::Browser,
            render: Some(summary),
        },
    );
    page.noindex = page.indexability.has_noindex();
    page.canonical = page
        .indexability
        .first_valid_canonical()
        .unwrap_or_default()
        .to_string();
}

fn load_browser_sample(state: &mut State) {
    load_indexability_sample(state);
    for page in &mut state.pages {
        // The sample's declarations came from a plain fetch. In a browser crawl the ones that
        // survive are rendered evidence.
        for directive in &mut page.indexability.evidence.directives {
            directive.stage = EvidenceStage::Rendered;
        }
        for declaration in &mut page.indexability.evidence.canonicals {
            declaration.stage = EvidenceStage::Rendered;
        }
    }
    for page in &mut state.pages {
        let capture = match page.url.as_str() {
            // A clean page that never finished rendering must not read as clean.
            "https://example.com/nofollow" => RenderState::TimedOut,
            "https://example.com/feed" => RenderState::Blocked,
            _ => RenderState::Captured,
        };
        recapture(page, capture);
    }
    // A declaration scripts replaced stays visible as source evidence.
    if let Some(page) = state
        .pages
        .iter_mut()
        .find(|page| page.url.ends_with("/campaign"))
        && let Ok(base) = url::Url::parse(&page.url)
    {
        page.indexability.evidence.canonicals.push(
            calmtoad::indexability::canonical_declaration_staged(
                Some("/campaign-source"),
                &base,
                EvidenceStage::Document,
            ),
        );
        recapture(page, RenderState::Captured);
    }
    for page in &mut state.pages {
        // Capture state changes affect completeness and canonical text; refresh the cached
        // search facts, audit and counts together.
        page.noindex = page.indexability.has_noindex();
        page.canonical = page
            .indexability
            .first_valid_canonical()
            .unwrap_or_default()
            .to_string();
    }
    state.search_index = state.pages.iter().map(page_search_text).collect();
    state.audit = Arc::new(Audit::from_pages(&state.pages));
    invalidate_inspector(state);
    state.counts_dirty = true;
    let _ = refresh_counts(state, true);
    sort_pages(state);
    refresh_sitemap_visible(state);
    state.rendering = RenderMode::Browser;
    if let Some(run) = &mut state.run {
        run.rendering = RenderMode::Browser;
    }
    state.browser_probe = None;
    state.browser = BrowserChoice {
        path: None,
        status: browser_sample_status(),
    };
}

fn scene_browser(state: &mut State) {
    load_browser_sample(state);
}

fn scene_browser_details(state: &mut State) {
    load_browser_sample(state);
    select_scene_url(state, "https://example.com/nofollow");
    state.details_open = true;
}
fn scene_overview_browser_launch_failed(state: &mut State) {
    load_sample(state);
    state.rendering = RenderMode::Browser;
    state.browser_probe = None;
    state.browser = BrowserChoice {
        path: Some(PathBuf::from(
            "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome",
        )),
        status: browser_sample_status(),
    };
    apply_browser_setup_failure(
        state,
        "Could not start /Applications/Google Chrome.app/Contents/MacOS/Google Chrome: exited before reporting a debugging endpoint".into(),
    );
    switch_tab(state, Tab::Overview);
}
fn scene_overview_browser_launch_failed_details(state: &mut State) {
    scene_overview_browser_launch_failed(state);
    state.browser_details_open = true;
}
fn scene_overview_browser_checking(state: &mut State) {
    load_sample(state);
    state.rendering = RenderMode::Browser;
    state.browser_probe = None;
    state.browser = BrowserChoice {
        path: None,
        status: BrowserStatus::Checking,
    };
    switch_tab(state, Tab::Overview);
}
fn scene_overview_browser_ready(state: &mut State) {
    load_sample(state);
    state.rendering = RenderMode::Browser;
    state.browser_probe = None;
    state.browser = BrowserChoice {
        path: Some(PathBuf::from(
            "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome",
        )),
        status: browser_sample_status(),
    };
    switch_tab(state, Tab::Overview);
}
fn scene_browser_setup_details(state: &mut State) {
    load_sample(state);
    state.rendering = RenderMode::Browser;
    state.browser_probe = None;
    state.browser = BrowserChoice {
        path: Some(PathBuf::from(
            "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome",
        )),
        status: browser_sample_status(),
    };
    state.browser_details_open = true;
    switch_tab(state, Tab::Overview);
}

fn scene_browser_evidence(state: &mut State) {
    scene_browser_details(state);
    state.evidence_open = true;
    state.capture_open = true;
}

fn scene_browser_unavailable(state: &mut State) {
    state.rendering = RenderMode::Browser;
    state.browser_probe = None;
    state.browser = BrowserChoice {
        path: None,
        status: BrowserStatus::Unavailable {
            summary: "No Chrome or Chromium installation was found.".into(),
            detail: "Choose a browser application to use Browser mode.".into(),
        },
    };
    state.message = "Ready · enter a site URL to begin. Up to 40 pages and 3 levels deep.".into();
}

fn scene_title_issues(state: &mut State) {
    load_sample(state);
    switch_tab(state, Tab::Titles);
    state.view_mut().filter = CheckFilter::Findings;
    sort_pages(state);
}
fn scene_error(state: &mut State) {
    state.phase = RunPhase::Failed;
    state.pages.clear();
    state.message = "Couldn’t read “not a url” as a URL.".into();
}
fn scene_crawling(state: &mut State) {
    scene_preparing(state);
    state.phase = RunPhase::Crawling;
    state.message = "Crawling https://example.com/…".into();
}

fn scene_update_with_results(state: &mut State) {
    load_sample(state);
    switch_tab(state, Tab::Titles);
    state.view_mut().query.replace_text("example");
    refresh_visible_forced(state);
    state.update = UpdateUi::Available(update::AvailableUpdate {
        version: "0.2.0".into(),
        notes: "Faster crawls and a quieter update strip.".into(),
        release_url: Some("https://github.com/abrudtkuhl/calmtoad/releases/tag/v0.2.0".into()),
        asset: update::manifest::PlatformAsset {
            url: "https://github.com/abrudtkuhl/calmtoad/releases/download/v0.2.0/Calm-Toad-Mac-Apple-Silicon.zip".into(),
            sha256: "a".repeat(64),
            size: 8_123_456,
        },
    });
}

fn scene_update_ready_with_results(state: &mut State) {
    scene_update_with_results(state);
    state.update = UpdateUi::Ready(update::DownloadedUpdate::placeholder("0.2.0"));
}

fn scene_update_available(state: &mut State) {
    state.update = UpdateUi::Available(update::AvailableUpdate {
        version: "0.2.0".into(),
        notes: "Faster crawls and a quieter update strip.".into(),
        release_url: Some(
            "https://github.com/abrudtkuhl/calmtoad/releases/tag/v0.2.0".into(),
        ),
        asset: update::manifest::PlatformAsset {
            url: "https://github.com/abrudtkuhl/calmtoad/releases/download/v0.2.0/Calm-Toad-Mac-Apple-Silicon.zip".into(),
            sha256: "a".repeat(64),
            size: 8_123_456,
        },
    });
}

fn scene_update_downloading(state: &mut State) {
    state.update = UpdateUi::Downloading {
        version: "0.2.0".into(),
        received: 3_100_000,
        total: Some(8_123_456),
    };
}

fn scene_update_ready(state: &mut State) {
    state.update = UpdateUi::Ready(update::DownloadedUpdate::placeholder("0.2.0"));
}

fn scene_update_failed(state: &mut State) {
    state.update =
        UpdateUi::Failed("The update’s checksum did not match; it was discarded.".into());
}

fn scene_pmprompt(state: &mut State) {
    scene_crawl_live(state, "https://pmprompt.com/");
}

/// Live crawl of `CALMTOAD_LIVE_URL` with default limits, for end-to-end checks (needs network).
/// `CALMTOAD_LIVE_TAB=issues` opens Issues; `CALMTOAD_LIVE_REPORT=path` writes the HTML report.
fn scene_live(state: &mut State) {
    let seed =
        std::env::var("CALMTOAD_LIVE_URL").unwrap_or_else(|_| "https://pmprompt.com/".into());
    scene_crawl_live(state, &seed);
    if let Some(path) = std::env::var_os("CALMTOAD_LIVE_REPORT") {
        let html = report::render(
            state,
            &httpdate::fmt_http_date(std::time::SystemTime::now()),
        );
        if let Err(error) = std::fs::write(&path, html) {
            eprintln!("Could not write live report: {error}");
        }
    }
    if std::env::var("CALMTOAD_LIVE_TAB").is_ok_and(|tab| tab == "issues") {
        switch_tab(state, Tab::Issues);
    }
}

/// A blocking default-limit crawl of `seed`, finished the way the streaming worker finishes a
/// run so Overview, Issues and Coverage read like the real app.
fn scene_crawl_live(state: &mut State, seed: &str) {
    state.url.replace_text(seed);
    state
        .pages_limit
        .replace_text(DEFAULT_MAX_PAGES.to_string());
    state.depth_limit.replace_text(MAX_DEPTH.to_string());
    let started = Instant::now();
    let outcome = crawl::crawl_site(seed);
    let limited = outcome.message.contains("page limit");
    state.max_pages = DEFAULT_MAX_PAGES;
    set_pages(state, outcome.pages, outcome.message);
    state.crawl_elapsed = Some(started.elapsed());
    // The blocking crawl finishes sitemap discovery but does not return its report here.
    state.sitemap.discovery_done = true;
    state.phase = if limited {
        RunPhase::Limited
    } else {
        RunPhase::Completed
    };
    state.counts_dirty = true;
    refresh_counts(state, true);
}

/// Issues over the serious Overview fixture: homepage error first, then title/meta findings.
fn scene_issues(state: &mut State) {
    scene_overview_serious(state);
    refresh_counts(state, true);
    switch_tab(state, Tab::Issues);
}

/// Issues over the nine-page sample, with a duplicate-title finding selected.
fn scene_issues_sample(state: &mut State) {
    load_sample(state);
    refresh_counts(state, true);
    issues::open_issue(state, Some(overview::ReviewKind::DuplicateTitle));
}

fn main() {
    if let Some(code) = update::install::apply_from_env() {
        std::process::exit(code);
    }
    if let Err(error) = rune::set_app_icon(include_bytes!("../assets/toad-app-icon.png").to_vec()) {
        eprintln!("Could not set Calm Toad app icon: {error}");
    }
    rune::App::new(AppSpec {
        scenes: &[
            ("empty", scene_empty),
            ("sample", scene_sample),
            ("overview", scene_overview),
            ("overview-clean", scene_overview_clean),
            ("overview-capped", scene_overview_capped),
            ("overview-serious", scene_overview_serious),
            ("overview-limited", scene_overview_limited),
            ("overview-failed", scene_overview_failed),
            ("overview-unavailable", scene_overview_unavailable),
            ("sitemap-options", scene_sitemap_options),
            ("titles", scene_titles),
            ("meta", scene_meta),
            ("h1", scene_h1),
            ("response", scene_response),
            ("canonical", scene_canonical),
            ("images", scene_images),
            ("links", scene_links),
            ("url-list", scene_url_list),
            ("link-evidence", scene_link_evidence),
            ("link-evidence-detail", scene_link_evidence_detail),
            ("inventory-scope", scene_inventory_scope),
            ("structured-data-pages", scene_structured_data_pages),
            ("accessibility-pages", scene_accessibility_pages),
            ("accessibility-rules", scene_accessibility_rules),
            ("accessibility-partial", scene_accessibility_partial),
            ("accessibility-off", scene_accessibility_off),
            ("structured-data-blocks", scene_structured_data_blocks),
            ("duplicate-content", scene_duplicate_content),
            ("duplicate-content-similar", scene_duplicate_content_similar),
            (
                "duplicate-content-not-compared",
                scene_duplicate_content_not_compared,
            ),
            ("extraction-editor", scene_extraction_editor),
            ("extraction-preview", scene_extraction_preview),
            ("extraction-results", scene_extraction_results),
            ("sitemaps", scene_sitemaps),
            ("sitemap-files", scene_sitemap_files),
            ("sitemap-files-findings", scene_sitemap_files_findings),
            ("indexability", scene_indexability),
            ("indexability-details", scene_indexability_details),
            (
                "indexability-clean-details",
                scene_indexability_clean_details,
            ),
            (
                "indexability-incomplete-details",
                scene_indexability_incomplete_details,
            ),
            ("filter-empty", scene_filter_empty),
            ("filter-findings", scene_filter_findings),
            ("filter-incomplete", scene_filter_incomplete),
            ("titles-duplicate", scene_titles_duplicate),
            ("h1-multiple", scene_h1_multiple),
            ("links-detail", scene_links_detail),
            ("response-redirect", scene_response_redirect),
            ("canonical-detail", scene_canonical_detail),
            ("images-detail", scene_images_detail),
            ("run-details", scene_run_details),
            ("run-snapshot", scene_run_snapshot),
            ("invalid-input", scene_invalid_input),
            ("preparing", scene_preparing),
            ("stopping", scene_stopping),
            ("limited", scene_limited),
            ("failed", scene_failed),
            ("browser", scene_browser),
            ("browser-details", scene_browser_details),
            ("browser-setup-details", scene_browser_setup_details),
            (
                "overview-browser-launch-failed",
                scene_overview_browser_launch_failed,
            ),
            (
                "overview-browser-launch-failed-details",
                scene_overview_browser_launch_failed_details,
            ),
            ("overview-browser-checking", scene_overview_browser_checking),
            ("overview-browser-ready", scene_overview_browser_ready),
            ("browser-evidence", scene_browser_evidence),
            ("browser-unavailable", scene_browser_unavailable),
            ("title-issues", scene_title_issues),
            ("error", scene_error),
            ("crawling", scene_crawling),
            ("update-available", scene_update_available),
            ("update-with-results", scene_update_with_results),
            ("update-ready-with-results", scene_update_ready_with_results),
            ("update-downloading", scene_update_downloading),
            ("update-ready", scene_update_ready),
            ("update-failed", scene_update_failed),
            ("pmprompt", scene_pmprompt),
            ("live", scene_live),
            ("issues", scene_issues),
            ("issues-sample", scene_issues_sample),
        ],
        setup: Some(setup),
        poll: Some(poll),
        min_size: Some((880.0, 560.0)),
        ..AppSpec::new("Calm Toad", (1180.0, 740.0), init, view)
    })
    .menu_item(
        MenuItem::new("Find in Results", focus_search_results)
            .menu("Edit")
            .key_equivalent("mod+f".parse::<Shortcut>().expect("valid shortcut"))
            .keys_first(),
    )
    .menu_item(
        MenuItem::new("Focus Site URL", focus_site_url)
            .menu("Edit")
            .key_equivalent("mod+l".parse::<Shortcut>().expect("valid shortcut"))
            .keys_first(),
    )
    .menu_item(
        MenuItem::new("Close Details", close_context)
            .menu("Edit")
            .key_equivalent("escape".parse::<Shortcut>().expect("valid shortcut")),
    )
    .menu_item(MenuItem::new("Check for Updates…", check_for_updates_menu))
    .on_close(app_close)
    .run();
    // `Tx::quit` closes without running `on_close`; this is the final ownership sweep.
    render::kill_owned_browsers();
}

#[cfg(test)]
mod tests {
    use super::*;
    use rune::{Env, Mods, Runtime};

    fn test_runtime(mut state: State) -> Runtime<State> {
        state.waker = None;
        Runtime::new(
            state,
            view,
            (1180.0, 740.0),
            Env {
                system_dark: true,
                scale: 1.0,
            },
        )
    }

    #[test]
    fn tabs_switch_and_issues_only_filters_clean_title_rows() {
        let mut state = init();
        load_sample(&mut state);
        let mut rt = Runtime::new(
            state,
            view,
            (1180.0, 740.0),
            Env {
                system_dark: true,
                scale: 1.0,
            },
        );
        rt.frame(0.016);
        assert!(
            rt.find("toad-mark").is_some(),
            "the header shows the Calm Toad mark"
        );
        assert!(
            rt.find("export-csv").is_some(),
            "the results header exposes CSV export"
        );
        assert!(rt.find("grid").is_some(), "the results table is present");
        assert_eq!(rt.state.visible.len(), rt.state.pages.len());

        assert!(
            rt.find("tab-response").is_none(),
            "per-check tables are reached from Issues, not the strip"
        );
        open_check_tab(&mut rt, Tab::Response);
        assert_eq!(rt.state.tab, Tab::Response);

        open_check_tab(&mut rt, Tab::Titles);
        assert_eq!(rt.state.tab, Tab::Titles);
        assert!(
            rt.find("breadcrumb-issues").is_some(),
            "a per-check table offers the way back to Issues"
        );

        let (x, y) = rt.find("filter-findings").expect("findings filter");
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        rt.frame(0.016);
        assert!(rt.state.view().filter == CheckFilter::Findings);
        assert!(rt.state.visible.len() < rt.state.pages.len());
        assert!(rt.state.visible.iter().all(|index| {
            !issue_for(Tab::Titles, &rt.state.pages[*index], &rt.state.audit).is_empty()
        }));
    }

    #[test]
    fn overview_is_the_default_and_navigates_each_group_to_its_view() {
        let mut state = init();
        load_sample(&mut state);
        switch_tab(&mut state, Tab::Overview);
        // A stale query in a table view must not make a clicked group look empty.
        state.views[view_slot(Tab::Titles, SitemapView::Urls)]
            .query
            .replace_text("no-such-result");
        let mut rt = test_runtime(state);
        rt.frame(0.016);
        assert_eq!(rt.state.tab, Tab::Overview);
        assert!(rt.find("overview").is_some());
        assert!(rt.find("grid").is_none(), "Overview is not a URL table");
        assert!(rt.find("result-search").is_none());
        assert!(rt.find("copy-urls").is_none());
        assert!(rt.find("export-csv").is_none());
        assert!(rt.find("overview-open-urls").is_some());
        assert!(rt.find("overview-export-trigger").is_some());
        rt.update(|state: &mut State, _| state.overview_all_checks_open = true);
        rt.frame(0.016);

        assert!(rt.find("overview-response").is_some());
        let response = rt.state.overview.response;
        assert!(response > 0);
        rt.update(|state: &mut State, _| open_overview_group(state, OverviewGroup::Response));
        rt.frame(0.016);
        assert_eq!(rt.state.tab, Tab::Response);
        assert_eq!(rt.state.view().filter, CheckFilter::Findings);
        assert_eq!(rt.state.visible.len(), response);

        click_key(&mut rt, "tab-overview");
        assert!(rt.find("overview-titles").is_some());
        let titles = rt.state.overview.titles;
        assert!(titles > 0);
        rt.update(|state: &mut State, _| open_overview_group(state, OverviewGroup::Titles));
        rt.frame(0.016);
        assert_eq!(rt.state.tab, Tab::Titles);
        assert_eq!(rt.state.view().filter, CheckFilter::Findings);
        assert!(
            rt.state.view().query.text.is_empty(),
            "hidden query cleared"
        );
        assert_eq!(rt.state.visible.len(), titles);

        click_key(&mut rt, "tab-overview");
        let indexing = rt.state.overview.indexability;
        rt.update(|state: &mut State, _| open_overview_group(state, OverviewGroup::Indexability));
        rt.frame(0.016);
        assert_eq!(rt.state.tab, Tab::Internal);
        assert_eq!(rt.state.view().filter, CheckFilter::Findings);
        assert!(
            rt.state.visible.len() >= indexing,
            "the family opens the broader Internal findings table"
        );

        for (group, key, expected_tab, count) in [
            (
                OverviewGroup::Descriptions,
                "overview-descriptions",
                Tab::Meta,
                rt.state.overview.descriptions,
            ),
            (
                OverviewGroup::Headings,
                "overview-headings",
                Tab::H1,
                rt.state.overview.headings,
            ),
            (
                OverviewGroup::Images,
                "overview-images",
                Tab::Images,
                rt.state.overview.images,
            ),
            (
                OverviewGroup::Links,
                "overview-links",
                Tab::Links,
                rt.state.overview.links,
            ),
        ] {
            click_key(&mut rt, "tab-overview");
            assert!(rt.find(key).is_some(), "{key}");
            rt.update(|state: &mut State, _| open_overview_group(state, group));
            rt.frame(0.016);
            assert_eq!(rt.state.tab, expected_tab, "{key}");
            assert_eq!(rt.state.view().filter, CheckFilter::Findings, "{key}");
            assert_eq!(rt.state.visible.len(), count, "{key}");
        }
    }

    #[test]
    fn every_per_check_table_is_reachable_by_clicks_alone() {
        let mut state = init();
        load_sample(&mut state);
        let mut rt = test_runtime(state);
        rt.frame(0.016);
        click_key(&mut rt, "tab-issues");
        rt.frame(0.5);
        for tab in CHECK_TABLES {
            click_key(&mut rt, &format!("issues-table-{}", tab_slug(tab)));
            rt.frame(0.5);
            assert_eq!(rt.state.tab, tab, "Issues opens {}", tab_short(tab));
            assert!(rt.find("breadcrumb-issues").is_some());
            click_key(&mut rt, "breadcrumb-issues");
            rt.frame(0.5);
            assert_eq!(rt.state.tab, Tab::Issues);
        }
        // Sibling tables switch directly from the breadcrumb row.
        click_key(&mut rt, &format!("issues-table-{}", tab_slug(Tab::Titles)));
        rt.frame(0.5);
        click_key(
            &mut rt,
            &format!("breadcrumb-table-{}", tab_slug(Tab::Canonical)),
        );
        rt.frame(0.5);
        assert_eq!(rt.state.tab, Tab::Canonical);
    }

    #[test]
    fn a_first_launch_welcomes_with_what_gets_checked_and_a_short_crawl_bar() {
        let mut rt = test_runtime(init());
        rt.frame(0.016);
        assert!(rt.find("overview-welcome").is_some());
        assert!(
            rt.state.url.text.is_empty(),
            "the address starts empty, with a hint"
        );
        assert!(rt.find("overview-welcome-step-3").is_some());
        assert!(rt.find("url").is_some() || rt.find("crawl").is_some());
        assert!(
            rt.find("depth-limit").is_none(),
            "depth waits behind Options"
        );
        assert_eq!(options_summary(&rt.state), "Sitemaps · depth 3");
    }

    #[test]
    fn an_invalid_depth_opens_options_so_the_field_is_visible() {
        let mut state = init();
        state.depth_limit.replace_text("99");
        start_crawl(&mut state);
        assert!(!state.field_errors.depth.is_empty());
        assert!(
            state.crawl_options_open,
            "the panel opens even while the empty URL takes focus"
        );

        let mut state = init();
        state.url.replace_text("example.com");
        state.depth_limit.replace_text("99");
        start_crawl(&mut state);
        assert!(state.crawl_options_open, "the invalid depth field is shown");
        assert!(state.depth_limit.focused);
    }

    #[test]
    fn overview_preparing_shows_live_progress_not_a_wall_of_not_run_checks() {
        let mut state = init();
        scene_preparing(&mut state);
        assert_eq!(state.pages.len(), 0);
        assert_eq!(state.overview_model.checks.len(), 7);
        assert!(
            state
                .overview_model
                .checks
                .iter()
                .all(|row| row.status == CheckStatus::NotRun)
        );
        let mut rt = test_runtime(state);
        rt.frame(0.016);
        assert!(
            rt.find("overview-live").is_some(),
            "the live panel explains progress"
        );
        assert!(
            rt.find("overview-all-checks").is_none(),
            "seven Not run rows wait until the first page lands"
        );
    }

    #[test]
    fn overview_capped_scene_has_the_evidenced_shape() {
        let mut state = init();
        scene_overview_capped(&mut state);
        assert_eq!(state.phase, RunPhase::Limited);
        assert_eq!(state.pages.len(), 40);
        assert_eq!(state.overview.titles, 11);
        assert_eq!(state.overview.descriptions, 2);
        assert_eq!(state.overview.sitemap_not_reached, 81);
        assert_eq!(state.overview.sitemap_total, 121);
        assert_eq!(
            state.overview_model.review[0].kind,
            super::overview::ReviewKind::MissingTitle
        );
        assert_eq!(
            state.overview_model.review[1].kind,
            super::overview::ReviewKind::MissingMeta
        );
        assert_eq!(
            state.overview_model.review[0].count_text(),
            "11 of 40 pages"
        );
        assert_eq!(state.overview_model.review[1].count_text(), "2 of 40 pages");
        assert_eq!(
            state.overview_model.coverage[0].label,
            "81 of 121 sitemap URLs not reached"
        );
    }

    #[test]
    fn overview_serious_scene_puts_the_homepage_error_first() {
        let mut state = init();
        scene_overview_serious(&mut state);
        assert_eq!(state.phase, RunPhase::Completed);
        assert_eq!(state.overview.response, 1);
        assert_eq!(state.overview.titles, 11);
        assert_eq!(state.overview.descriptions, 2);
        assert_eq!(
            state.overview_model.review[0].kind,
            super::overview::ReviewKind::HomepageError
        );
        assert_eq!(
            state.overview_model.review[1].kind,
            super::overview::ReviewKind::MissingTitle
        );
        assert_eq!(
            state.overview_model.review[2].kind,
            super::overview::ReviewKind::MissingMeta
        );
        assert!(state.overview_model.review[0].priority > state.overview_model.review[1].priority);
    }

    #[test]
    fn overview_review_ranks_homepage_error_and_opens_its_exact_evidence() {
        let mut state = init();
        load_sample(&mut state);
        if let Some(home) = state.pages.first_mut() {
            home.status = 500;
            home.content_type = "text/html; charset=utf-8".into();
            home.indexability = scene_complete_assessment(home);
        }
        state.audit = Arc::new(Audit::from_pages(&state.pages));
        state.counts_dirty = true;
        let _ = refresh_counts(&mut state, true);
        switch_tab(&mut state, Tab::Overview);
        let first = state
            .overview_model
            .review
            .first()
            .expect("the homepage error is ranked");
        assert_eq!(first.kind, super::overview::ReviewKind::HomepageError);
        assert_eq!(first.title, "Homepage returned a 500");
        assert_eq!(first.affected, 1);
        assert_eq!(first.eligible, Some(state.pages.len()));
        assert_eq!(first.count_text(), "1 of 9 pages");

        let mut rt = test_runtime(state);
        rt.frame(0.016);
        assert!(rt.find("overview-review-0").is_some());
        let (x, y) = rt.find("overview-review-0").expect("first review row");
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        rt.frame(0.016);
        assert_eq!(
            rt.state.tab,
            Tab::Issues,
            "a review row opens its guided issue"
        );
        assert_eq!(
            rt.state.issue_selected,
            Some(super::overview::ReviewKind::HomepageError)
        );
        assert!(rt.find("issue-fix").is_some(), "the fix steps are shown");
        assert!(
            rt.find("issue-url-0").is_some(),
            "the homepage URL is listed"
        );

        // Let the newly shown Issues view settle its layout before clicking inside it.
        rt.frame(0.5);
        click_key(&mut rt, "issue-open-table");
        assert_eq!(rt.state.tab, Tab::Response);
        assert_eq!(rt.state.view().filter, CheckFilter::Findings);
        assert_eq!(
            rt.state.view().selected.as_deref(),
            Some("https://example.com/")
        );
        assert!(rt.state.details_open, "the evidence drawer opens");
        click_key(&mut rt, "breadcrumb-issues");
        assert_eq!(
            rt.state.tab,
            Tab::Issues,
            "the breadcrumb returns to Issues"
        );
    }

    #[test]
    fn overview_review_names_the_subtype_and_drills_to_that_subtype() {
        let mut state = init();
        load_sample(&mut state);
        switch_tab(&mut state, Tab::Overview);
        let candidate = state
            .overview_model
            .review
            .iter()
            .find(|candidate| candidate.kind == super::overview::ReviewKind::MissingMeta)
            .expect("the sample has a missing meta description");
        assert_eq!(candidate.affected, 1);
        assert_eq!(
            candidate.eligible,
            Some(state.overview.descriptions_eligible)
        );
        assert_eq!(candidate.query, Some("Missing"));
        let sample = candidate.sample.clone().expect("the finding names a row");
        let target = candidate.target;
        let query = candidate.query;
        let mut rt = test_runtime(state);
        rt.frame(0.016);
        rt.update(|state: &mut State, _| open_review_target(state, target, query, Some(&sample)));
        rt.frame(0.016);
        assert_eq!(rt.state.tab, Tab::Meta);
        assert_eq!(rt.state.view().filter, CheckFilter::Findings);
        assert_eq!(rt.state.view().query.text, "Missing");
        assert!(!rt.state.visible.is_empty());
        assert!(rt.state.visible.iter().all(|index| {
            issue_for(Tab::Meta, &rt.state.pages[*index], &rt.state.audit) == "Missing"
        }));
        assert_eq!(
            rt.state.view().selected.as_deref(),
            Some(sample.as_str()),
            "the clicked finding selects its own evidence row"
        );
        assert!(rt.state.details_open);
    }

    #[test]
    fn overview_server_error_review_opens_its_subtype_and_sample() {
        let mut state = init();
        scene_overview_capped(&mut state);
        let url = state.pages[1].url.clone();
        state.pages[1].status = 503;
        state.pages[1].indexability = scene_complete_assessment(&state.pages[1]);
        state.audit = Arc::new(Audit::from_pages(&state.pages));
        state.counts_dirty = true;
        let _ = refresh_counts(&mut state, true);
        let candidate = state
            .overview_model
            .review
            .iter()
            .find(|candidate| candidate.kind == super::overview::ReviewKind::ServerError)
            .expect("the 503 is a server-error finding");
        assert_eq!(candidate.query, Some("Server error"));
        assert_eq!(candidate.sample.as_deref(), Some(url.as_str()));

        let target = candidate.target;
        let query = candidate.query;
        let sample = candidate.sample.clone();
        let mut rt = test_runtime(state);
        rt.frame(0.016);
        rt.update(|state: &mut State, _| {
            open_review_target(state, target, query, sample.as_deref())
        });
        rt.frame(0.016);
        assert_eq!(rt.state.tab, Tab::Response);
        assert_eq!(rt.state.view().filter, CheckFilter::Findings);
        assert_eq!(rt.state.view().query.text, "Server error");
        assert_eq!(
            rt.state.view().selected.as_deref(),
            Some(url.as_str()),
            "the server-error finding opens its own row"
        );
        assert!(rt.state.details_open);
    }

    #[test]
    fn overview_coverage_adjusts_the_page_limit_without_starting_a_crawl() {
        let mut state = init();
        load_sample(&mut state);
        switch_tab(&mut state, Tab::Overview);
        state.phase = RunPhase::Limited;
        if let Some(run) = state.run.as_mut() {
            run.limits.max_pages = 40;
        }
        state.max_pages = 40;
        state.overview.sitemap_not_reached = 81;
        state.overview_model.coverage = vec![CoverageRow {
            key: "overview-sitemap-not-reached",
            label: "81 of 121 sitemap URLs not reached".into(),
            reason: "page limit".into(),
            target: Some(ReviewTarget::SitemapUrlsIncomplete),
            adjust_limit: true,
            signal: Signal::Amber,
        }];
        let mut rt = test_runtime(state);
        rt.frame(0.016);
        assert!(rt.find("overview-sitemap-not-reached-adjust").is_some());
        rt.update(|state: &mut State, _| adjust_page_limit(state));
        rt.frame(0.016);
        assert_eq!(rt.state.pages_limit.text, "121");
        assert!(rt.state.pages_limit.focused);
        assert!(!rt.state.phase.active());
        assert!(rt.state.job.is_none(), "adjusting never starts a crawl");
        assert!(
            rt.state
                .action_notice
                .as_deref()
                .is_some_and(|notice| notice.contains("Page limit set to 121"))
        );
    }

    #[test]
    fn custom_extraction_editor_collapses_on_crawl_start_and_keeps_drafts() {
        let mut state = init();
        state.extraction_editor_open = true;
        state.extraction_open = true;
        let drafts = state.extraction_drafts.len();
        collapse_extraction_editor(&mut state);
        assert!(
            !state.extraction_editor_open,
            "the command-bar editor closes"
        );
        assert!(
            state.extraction_open,
            "the Internal inspector disclosure keeps its own state"
        );
        assert_eq!(state.extraction_drafts.len(), drafts);
    }

    #[test]
    fn overview_open_url_table_and_keyboard_search_have_clear_destinations() {
        let mut state = init();
        load_sample(&mut state);
        switch_tab(&mut state, Tab::Overview);
        let mut rt = test_runtime(state);
        rt.frame(0.016);
        click_key(&mut rt, "overview-open-urls");
        assert_eq!(rt.state.tab, Tab::Internal);
        assert_eq!(rt.state.view().filter, CheckFilter::All);
        assert_eq!(rt.state.visible.len(), rt.state.pages.len());

        switch_tab(&mut rt.state, Tab::Overview);
        assert!(focus_search_state(&mut rt.state));
        assert_eq!(rt.state.tab, Tab::Internal);
        assert!(rt.state.view().query.focused);
    }

    #[test]
    fn streaming_and_completion_never_force_navigation_back_to_overview() {
        let mut state = init();
        state.tab = Tab::Overview;
        state.phase = RunPhase::Crawling;
        state.run = Some(RunContext {
            seed: "https://example.com/".into(),
            host: "example.com".into(),
            limits: Limits::default(),
            rendering: RenderMode::Html,
            sitemaps: false,
            check_links: false,
            accessibility: false,
            started_utc: inventory::utc_now(),
            extraction_rules: Vec::new(),
            list_total: 0,
        });
        let (tx, rx) = mpsc::channel();
        state.job = Some(CrawlJob {
            rx,
            cancel: Arc::new(AtomicBool::new(false)),
            stopping: false,
        });
        let pages = crawl::sample_pages();
        let _ = tx.send(CrawlEvent::Page(Box::new(pages[0].clone())));
        poll_crawl(&mut state);
        assert_eq!(state.tab, Tab::Overview, "streaming stays on Overview");

        switch_tab(&mut state, Tab::Titles);
        let _ = tx.send(CrawlEvent::Page(Box::new(pages[1].clone())));
        poll_crawl(&mut state);
        assert_eq!(state.tab, Tab::Titles, "a manual table choice is kept");
        let _ = tx.send(CrawlEvent::Done(
            "2 pages on example.com".into(),
            Box::new(calmtoad::sitemap::sample_report()),
            CrawlOutcome::Completed,
        ));
        poll_crawl(&mut state);
        assert_eq!(state.phase, RunPhase::Completed);
        assert_eq!(
            state.tab,
            Tab::Titles,
            "completion does not pull the person back"
        );
    }

    #[test]
    fn invalid_setup_keeps_the_current_run_and_view() {
        let mut state = init();
        load_sample(&mut state);
        switch_tab(&mut state, Tab::Titles);
        state.view_mut().filter = CheckFilter::Findings;
        state.view_mut().query.replace_text("calm");
        refresh_visible_forced(&mut state);
        let pages = state.pages.len();
        let visible = state.visible.clone();
        let filter = state.view().filter;
        let sort = state.view().sort.clone();
        state.url.replace_text("not a url");
        start_crawl(&mut state);
        assert!(state.field_errors.any());
        assert_eq!(state.tab, Tab::Titles);
        assert_eq!(state.pages.len(), pages);
        assert_eq!(state.visible, visible);
        assert_eq!(state.view().filter, filter);
        assert_eq!(state.view().sort, sort);
    }

    #[test]
    fn overview_states_do_not_claim_an_all_clear_for_missing_coverage() {
        let mut state = init();
        load_sample(&mut state);
        switch_tab(&mut state, Tab::Overview);
        state.phase = RunPhase::Stopped;
        state.overview_model = OverviewModel {
            review: Vec::new(),
            coverage: vec![CoverageRow {
                key: "overview-incomplete",
                label: "2 pages did not finish capture or read".into(),
                reason: "content checks withheld".into(),
                target: Some(ReviewTarget::InternalIncomplete),
                adjust_limit: false,
                signal: Signal::Amber,
            }],
            ..OverviewModel::default()
        };
        let mut rt = test_runtime(state);
        rt.frame(0.016);
        assert!(rt.find("overview-no-findings").is_some());
        assert!(rt.find("overview-incomplete").is_some());
        assert!(rt.find("overview-coverage-complete").is_none());

        let mut state = init();
        load_sample(&mut state);
        switch_tab(&mut state, Tab::Overview);
        state.overview_model = OverviewModel {
            coverage_complete: true,
            ..OverviewModel::default()
        };
        state.phase = RunPhase::Completed;
        let mut rt = test_runtime(state);
        rt.frame(0.016);
        assert!(rt.find("overview-no-findings").is_some());
        assert!(rt.find("overview-coverage-complete").is_some());
        assert!(rt.find("overview-incomplete").is_none());
    }

    fn test_browser_capture(
        state: RenderState,
        rendered: bool,
        source: SourceState,
        truncated: bool,
    ) -> CaptureInfo {
        CaptureInfo {
            mode: CaptureMode::Browser,
            render: Some(RenderSummary {
                state,
                reason: String::new(),
                browser: "Chrome/test".into(),
                observed_url: "https://example.com/".into(),
                source_captured: source == SourceState::Captured,
                source_state: source,
                source_note: String::new(),
                rendered_captured: rendered,
                rendered_truncated: truncated,
                resource_failures: Vec::new(),
                navigation_to: String::new(),
                elapsed_ms: 1,
                requests: 1,
            }),
        }
    }

    fn test_browser_ready() -> BrowserChoice {
        BrowserChoice {
            path: Some(PathBuf::from(
                "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome",
            )),
            status: browser_sample_status(),
        }
    }

    #[test]
    fn a_real_browser_launch_failure_opens_setup_recovery_not_a_domain_error() {
        let mut state = init();
        load_sample(&mut state);
        state.rendering = RenderMode::Browser;
        state.browser = test_browser_ready();
        let (tx, rx) = mpsc::channel();
        state.job = Some(CrawlJob {
            rx,
            cancel: Arc::new(AtomicBool::new(false)),
            stopping: false,
        });
        let detail =
            "Could not start /Applications/Google Chrome.app/Contents/MacOS/Google Chrome: exited before reporting a debugging endpoint"
                .to_string();
        tx.send(CrawlEvent::BrowserSetupFailed(detail.clone()))
            .unwrap();
        tx.send(CrawlEvent::Done(
            "Browser could not start.".into(),
            Box::default(),
            CrawlOutcome::Failed,
        ))
        .unwrap();
        poll_crawl(&mut state);
        match &state.browser.status {
            BrowserStatus::Unavailable {
                summary,
                detail: shown,
            } => {
                assert_eq!(summary, "Couldn't start Google Chrome.");
                assert_eq!(shown, &detail);
            }
            _ => panic!("a launch failure must leave the setup strip recoverable"),
        }
        assert_eq!(
            state.run_outcome.as_deref(),
            Some("Browser could not start."),
            "the primary run summary stays short"
        );
        let mut rt = test_runtime(state);
        rt.frame(0.016);
        assert!(rt.find("browser-strip").is_some());
        assert!(rt.find("retry-browser").is_some());
        assert!(rt.find("use-html").is_some());
        assert!(rt.find("choose-browser").is_some());
        assert!(rt.find("browser-detail").is_none());
        click_key(&mut rt, "browser-details");
        assert!(rt.find("browser-detail").is_some());
        assert!(
            rt.find("copy-browser-diagnostics").is_some(),
            "the raw launch diagnostic can be copied"
        );
    }

    #[test]
    fn auto_discovery_failure_details_copy_the_raw_diagnostic_without_a_path() {
        let detail = "No Chrome or Chromium installation was found. Choose a browser application."
            .to_string();
        let mut state = init();
        load_sample(&mut state);
        state.rendering = RenderMode::Browser;
        state.browser_probe = None;
        state.browser = BrowserChoice {
            path: None,
            status: BrowserStatus::Unavailable {
                summary: "No Chrome or Chromium installation was found.".into(),
                detail: detail.clone(),
            },
        };
        state.browser_details_open = false;
        let clipboard = rune::clipboard::memory();
        let mut rt = test_runtime(state);
        rt.use_clipboard(&clipboard);
        rt.frame(0.016);
        click_key(&mut rt, "browser-details");
        rt.frame(0.016);
        assert!(rt.find("browser-detail").is_some());
        click_key(&mut rt, "copy-browser-diagnostics");
        rt.frame(0.016);
        assert_eq!(
            clipboard
                .text()
                .map(|text| text.to_string())
                .unwrap_or_default(),
            detail
        );
    }

    #[test]
    fn a_domain_failure_does_not_turn_a_working_browser_into_a_setup_failure() {
        let mut state = init();
        load_sample(&mut state);
        state.rendering = RenderMode::Browser;
        state.browser = test_browser_ready();
        let (tx, rx) = mpsc::channel();
        state.job = Some(CrawlJob {
            rx,
            cancel: Arc::new(AtomicBool::new(false)),
            stopping: false,
        });
        tx.send(CrawlEvent::Done(
            "Crawl failed · no response".into(),
            Box::default(),
            CrawlOutcome::Failed,
        ))
        .unwrap();
        poll_crawl(&mut state);
        assert!(
            state.browser.status.is_ready(),
            "ordinary page/domain failures keep a working browser ready"
        );
        assert_eq!(
            state.run_outcome.as_deref(),
            Some("Crawl failed · no response")
        );
    }

    #[test]
    fn a_stopped_browser_crawl_keeps_the_browser_ready() {
        let mut state = init();
        load_sample(&mut state);
        state.rendering = RenderMode::Browser;
        state.browser = test_browser_ready();
        let (tx, rx) = mpsc::channel();
        state.job = Some(CrawlJob {
            rx,
            cancel: Arc::new(AtomicBool::new(false)),
            stopping: false,
        });
        tx.send(CrawlEvent::Done(
            "Stopped · 0 pages on example.com".into(),
            Box::default(),
            CrawlOutcome::Stopped,
        ))
        .unwrap();
        poll_crawl(&mut state);
        assert_eq!(state.phase, RunPhase::Stopped);
        assert!(
            state.browser.status.is_ready(),
            "a deliberate stop is not a browser setup failure"
        );
    }

    #[test]
    fn sitemap_incomplete_count_matches_the_incomplete_filter_copy_and_export_scope() {
        let mut report = SitemapReport::default();
        report.discovery_done = true;
        let mut not_checked = SitemapUrl {
            url: "https://example.com/not-checked".into(),
            state: UrlState::NotChecked,
            ..SitemapUrl::default()
        };
        not_checked.sources = vec!["https://example.com/sitemap.xml".into()];
        report.insert_url(not_checked);
        let mut truncated = SitemapUrl {
            url: "https://example.com/truncated".into(),
            state: UrlState::Checked,
            status: 200,
            content_type: "text/html".into(),
            ..SitemapUrl::default()
        };
        truncated.sources = vec!["https://example.com/sitemap.xml".into()];
        truncated.assessment.evidence.read = ReadState::Truncated;
        report.insert_url(truncated);
        let clean = SitemapUrl {
            url: "https://example.com/clean".into(),
            state: UrlState::Checked,
            status: 200,
            content_type: "text/html".into(),
            ..SitemapUrl::default()
        };
        report.insert_url(clean);

        let mut state = init();
        load_sample(&mut state);
        state.sitemap = report;
        state.counts_dirty = true;
        let _ = refresh_counts(&mut state, true);
        switch_tab(&mut state, Tab::Overview);
        assert_eq!(state.overview.sitemap_incomplete, 2);
        let mut rt = test_runtime(state);
        rt.frame(0.016);
        assert!(rt.find("overview-sitemap-incomplete").is_some());
        rt.update(|state: &mut State, _| {
            open_review_target(state, ReviewTarget::SitemapUrlsIncomplete, None, None)
        });
        rt.frame(0.016);
        assert_eq!(rt.state.tab, Tab::Sitemaps);
        assert_eq!(rt.state.sitemap_view, SitemapView::Urls);
        assert_eq!(rt.state.view().filter, CheckFilter::Incomplete);
        assert_eq!(visible_len(&rt.state), 2);
        assert_eq!(
            export_scope(&rt.state, visible_len(&rt.state), "Sitemap URLs"),
            "2 filtered visible Sitemap URLs rows"
        );
        let clipboard = rune::clipboard::memory();
        rt.use_clipboard(&clipboard);
        click_key(&mut rt, "copy-urls");
        let copied = clipboard
            .text()
            .map(|text| text.to_string())
            .unwrap_or_default();
        assert_eq!(copied.lines().count(), 2);
        assert_eq!(copied.lines().collect::<Vec<_>>(), visible_ids(&rt.state));
    }

    #[test]
    fn sitemap_file_findings_are_counted_without_listed_urls_or_partial_discovery() {
        let mut report = SitemapReport::default();
        report.discovery_done = true;
        report.insert_file(SitemapFile {
            url: "https://example.com/broken-sitemap.xml".into(),
            state: FileState::Error,
            status: 404,
            issue: "Not found (404)".into(),
            ..SitemapFile::default()
        });
        report.insert_file(SitemapFile {
            url: "https://example.com/sitemap_index.xml".into(),
            state: FileState::Absent,
            status: 404,
            ..SitemapFile::default()
        });
        report.insert_file(SitemapFile {
            url: "https://example.com/pending-sitemap.xml".into(),
            state: FileState::Pending,
            ..SitemapFile::default()
        });
        assert!(report.urls.is_empty());
        assert!(report.partial.is_none());

        let mut state = init();
        load_sample(&mut state);
        state.sitemap = report;
        state.counts_dirty = true;
        let _ = refresh_counts(&mut state, true);
        switch_tab(&mut state, Tab::Overview);
        assert_eq!(state.overview.sitemap_incomplete, 0);
        assert_eq!(
            state.overview.sitemap_file_findings, 1,
            "an error is a finding; guessed absence and pending discovery are not"
        );
        let mut rt = test_runtime(state);
        rt.frame(0.016);
        rt.update(|state: &mut State, _| {
            state.overview_all_checks_open = true;
            state.overview_optional_open = true;
        });
        rt.frame(0.016);
        assert!(rt.find("overview-sitemap-files").is_some());
        assert!(
            rt.find("overview-coverage-complete").is_some(),
            "a sitemap file finding is observed, not a captured-page coverage gap"
        );
        let candidate = rt
            .state
            .overview_model
            .review
            .iter()
            .find(|candidate| candidate.kind == super::overview::ReviewKind::SitemapFile)
            .expect("the broken sitemap file is ranked");
        let target = candidate.target;
        let sample = candidate.sample.clone();
        rt.update(|state: &mut State, _| {
            open_review_target(state, target, None, sample.as_deref())
        });
        rt.frame(0.016);
        assert_eq!(rt.state.tab, Tab::Sitemaps);
        assert_eq!(rt.state.sitemap_view, SitemapView::Files);
        assert_eq!(rt.state.view().filter, CheckFilter::Findings);
        assert_eq!(visible_len(&rt.state), 1);
        assert_eq!(
            rt.state.view().selected.as_deref(),
            Some("https://example.com/broken-sitemap.xml"),
            "the sitemap finding opens its own file evidence"
        );
        assert!(rt.state.details_open);
    }

    #[test]
    fn link_evidence_view_filters_inspects_and_exports_occurrences() {
        let mut state = init();
        scene_link_evidence(&mut state);
        let total = state.link_rows.len();
        assert!(total > 0);
        let mut rt = test_runtime(state);
        rt.frame(0.016);
        assert!(rt.find("links-pages").is_some());
        assert!(rt.find("links-evidence").is_some());
        assert_eq!(visible_len(&rt.state), total);
        click_key(&mut rt, "filter-findings");
        assert_eq!(rt.state.view().filter, CheckFilter::Findings);
        assert_eq!(
            visible_len(&rt.state),
            rt.state.view_counts.findings,
            "the visible occurrence set uses the finding predicate"
        );
        if visible_len(&rt.state) > 0 {
            let (x, y) = rt.find("grid").expect("evidence table");
            let _ = (x, y);
            let id = visible_id(&rt.state, 0).expect("first visible occurrence");
            rt.update(|state: &mut State, _| {
                state.link_view.selected = Some(id.clone());
                state.table.select(id);
                state.details_open = true;
            });
            rt.frame(0.016);
            assert!(rt.find("link-source-page").is_some());
            assert!(rt.find("link-detail-reason").is_some() || rt.find("detail").is_some());
        }
        let headers = link_evidence_headers();
        assert_eq!(headers[0], "SOURCE".to_string().as_str());
        assert!(headers.contains(&"DESTINATION"));
        let rows = rt
            .state
            .link_visible
            .iter()
            .filter_map(|row| link_occurrence_by_row(&rt.state, *row))
            .map(|occurrence| link_evidence_row(&rt.state, occurrence))
            .collect::<Vec<_>>();
        assert_eq!(rows.len(), visible_len(&rt.state));
        assert!(rows.iter().all(|row| row.len() == headers.len()));

        click_key(&mut rt, "links-pages");
        assert_eq!(rt.state.links_view, LinksView::Pages);
        assert!(rt.find("export-csv").is_some());
    }

    #[test]
    fn optional_link_checks_are_an_off_by_default_crawl_option() {
        let mut state = init();
        load_sample(&mut state);
        assert!(!state.check_links);
        state.crawl_options_open = true;
        let mut rt = test_runtime(state);
        rt.frame(0.016);
        assert!(rt.find("check-links").is_some());
        click_key(&mut rt, "check-links");
        assert!(rt.state.check_links);
        assert_eq!(
            rt.state.run.as_ref().map(|run| run.check_links),
            Some(false),
            "the saved run keeps its own setting"
        );
    }

    #[test]
    fn inventory_export_snapshots_an_active_run_and_builds_off_the_ui_thread() {
        let mut state = init();
        load_sample(&mut state);
        state.phase = RunPhase::Crawling;
        let snapshot = inventory_snapshot(&state, InventoryScope::All).expect("snapshot");
        let captured = snapshot.pages.len();
        assert!(captured > 0);
        assert!(snapshot.run.snapshot.starts_with("in-progress snapshot"));
        assert!(snapshot.run.snapshot.chars().any(|ch| ch.is_ascii_digit()));

        // Streaming continues after the snapshot is taken; the prepared CSV must not see it.
        let mut later = state.pages[0].clone();
        later.url = "https://example.com/after-snapshot".into();
        state.pages.push(later);
        state.overview.incomplete += 1;

        let cancel = AtomicBool::new(false);
        let result = build_inventory_csv(snapshot, &cancel).expect("csv");
        assert_eq!(result.row_count, captured);
        assert!(result.scope_text.contains("in-progress"));
        assert!(result.scope_text.contains("all captured URL"));
        let header = result.csv.lines().next().unwrap_or_default();
        assert!(header.contains("RUN SNAPSHOT"));
        assert!(!result.csv.contains("after-snapshot"));

        switch_tab(&mut state, Tab::Internal);
        state.view_mut().query.replace_text("private");
        state.view_mut().filter = CheckFilter::Findings;
        refresh_visible_forced(&mut state);
        let visible_count = visible_len(&state);
        let visible_snapshot =
            inventory_snapshot(&state, InventoryScope::VisibleInternal).expect("visible snapshot");
        assert_eq!(visible_snapshot.pages.len(), visible_count);
        assert!(visible_snapshot.pages.len() < state.pages.len());
        state.phase = RunPhase::Crawling;
        let captured = start_inventory_export(&mut state, InventoryScope::All).expect("start");
        assert!(captured > 0);
        assert!(state.inventory_prepare.is_some());
        assert!(state.export_notice.as_ref().is_some_and(|notice| {
            notice
                .as_ref()
                .is_ok_and(|message| message.contains("Preparing an inventory snapshot"))
        }));
        // The bounded preparation runs one chunk per poll, then starts the CSV worker.
        while state.inventory_export_job.is_none() && state.inventory_prepare.is_some() {
            poll_inventory_prepare(&mut state);
        }
        let job_cancel = state
            .inventory_export_job
            .as_ref()
            .expect("job")
            .cancel
            .clone();
        stop_owned_work(&mut state);
        assert!(job_cancel.load(Ordering::Relaxed));
    }

    #[test]
    fn inventory_snapshot_preparation_is_chunked_and_coherent() {
        let mut state = init();
        let template = crawl::sample_pages().remove(0);
        let pages = (0..600)
            .map(|index| {
                let mut page = template.clone();
                page.url = format!("https://example.com/chunk/page-{index}");
                page.title = format!("Chunk page {index} title long enough");
                page
            })
            .collect::<Vec<_>>();
        set_pages(&mut state, pages, "600 pages on example.com".into());
        let captured = start_inventory_export(&mut state, InventoryScope::All).expect("start");
        assert_eq!(captured, 600);
        assert!(!poll_inventory_prepare(&mut state));
        let prepared = state.inventory_prepare.as_ref().expect("still preparing");
        assert_eq!(
            prepared.pages.len(),
            512,
            "each poll clones a bounded chunk"
        );
        assert_eq!(prepared.next, 512);
        while state.inventory_export_job.is_none() && state.inventory_prepare.is_some() {
            poll_inventory_prepare(&mut state);
        }
        assert_eq!(
            state
                .inventory_export_job
                .as_ref()
                .map(|_| state.inventory_prepare.is_none()),
            Some(true)
        );
        stop_owned_work(&mut state);
    }

    #[test]
    fn inventory_snapshot_pauses_crawl_events_until_facts_are_frozen() {
        let mut state = init();
        let first = crawl::sample_pages().remove(0);
        set_pages(&mut state, vec![first], "1 page on example.com".into());
        state.phase = RunPhase::Crawling;
        let (tx, rx) = mpsc::channel();
        let mut later = state.pages[0].clone();
        later.url = "https://example.com/later".into();
        tx.send(CrawlEvent::Page(Box::new(later)))
            .expect("queue page");
        state.job = Some(CrawlJob {
            rx,
            cancel: Arc::new(AtomicBool::new(false)),
            stopping: false,
        });

        start_inventory_export(&mut state, InventoryScope::All).expect("start snapshot");
        assert!(!poll_crawl_when_inventory_snapshot_is_idle(&mut state));
        assert_eq!(
            state.pages.len(),
            1,
            "queued events wait during snapshot prep"
        );

        while state.inventory_prepare.is_some() {
            poll_inventory_prepare(&mut state);
            std::thread::yield_now();
        }
        assert!(state.inventory_export_job.is_some());
        assert_eq!(
            state.pages.len(),
            1,
            "the export owns the one-page snapshot"
        );
        assert!(poll_crawl_when_inventory_snapshot_is_idle(&mut state));
        assert_eq!(state.pages.len(), 2, "queued crawl events resume afterward");
        stop_owned_work(&mut state);
    }

    #[test]
    fn export_entrypoints_share_one_lifecycle_in_both_start_orders() {
        let mut state = init();
        scene_duplicate_content(&mut state);
        assert!(start_content_export(&mut state));
        assert!(state.content_export_job.is_some());
        assert!(start_inventory_export(&mut state, InventoryScope::All).is_err());
        assert!(state.inventory_prepare.is_none());
        if let Some(job) = state.content_export_job.take() {
            job.cancel.store(true, Ordering::Relaxed);
        }

        let mut state = init();
        load_sample(&mut state);
        assert!(start_inventory_export(&mut state, InventoryScope::All).is_ok());
        assert!(!start_content_export(&mut state));
        assert!(state.content_export_job.is_none());
        state.inventory_prepare = None;

        let mut state = init();
        scene_update_ready(&mut state);
        let dir = tempfile::TempDir::new().expect("dir");
        let temp_path = dir.path().join("active.tmp");
        std::fs::write(&temp_path, b"active").expect("temp");
        let (_tx, rx) = mpsc::channel();
        let writer_cancel = Arc::new(AtomicBool::new(false));
        state.inventory_write = Some(InventoryWriteJob {
            rx,
            cancel: writer_cancel.clone(),
            temp_path,
        });
        assert!(export_lifecycle_busy(&state));
        assert!(!export_writer_slot_available(&state));
        assert!(!can_install(&state));
        assert!(start_inventory_export(&mut state, InventoryScope::All).is_err());
        assert!(!start_content_export(&mut state));
        stop_owned_work(&mut state);
        assert!(writer_cancel.load(Ordering::Relaxed));
    }

    #[test]
    fn same_text_export_uses_each_member_scope_and_cancels_before_projection() {
        let member = |url: &str, scope: content::ContentScope| content::ExactMember {
            url: url.into(),
            scope: Some(scope),
            stage: EvidenceStage::Document,
            normalized_chars: 40,
        };
        let group = content::ExactGroup {
            id: "exact-scope".into(),
            representative: "https://example.com/main".into(),
            hash_hex: "hash".into(),
            stage: EvidenceStage::Document,
            policy_version: content::POLICY_VERSION,
            scope: Some(content::ContentScope::Main),
            normalized_chars: 40,
            members: vec![
                member("https://example.com/main", content::ContentScope::Main),
                member("https://example.com/body", content::ContentScope::Body),
            ],
        };
        let analysis = ContentAnalysis {
            all_groups: vec![group.clone()],
            groups: vec![group],
            similar_affected_urls: 2,
            ..ContentAnalysis::default()
        };
        let source = ContentExportSource {
            analysis: Arc::new(analysis),
            subview: DuplicateSubview::SameText,
            rows: vec![ContentRowRef::Group(0)],
            context: vec![
                "seed".into(),
                "time".into(),
                "HTML".into(),
                "1".into(),
                "complete".into(),
            ],
            slug: "duplicate-same-text",
        };
        let (_, rows) = content_export_rows(&source, &AtomicBool::new(false)).expect("rows");
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0][6], "Main");
        assert_eq!(rows[1][6], "Body fallback");
        assert!(content_export_rows(&source, &AtomicBool::new(true)).is_none());
    }

    #[test]
    #[ignore = "local large-result final UI processing measurement"]
    fn duplicate_content_result_completion_is_bounded_on_large_memberships() {
        let members = (0..40_000)
            .map(|index| content::ExactMember {
                url: format!("https://example.com/member/{index}"),
                scope: Some(content::ContentScope::Main),
                stage: EvidenceStage::Document,
                normalized_chars: 100,
            })
            .collect::<Vec<_>>();
        let group = content::ExactGroup {
            id: "exact-large".into(),
            representative: "https://example.com/member/0".into(),
            hash_hex: "hash".into(),
            stage: EvidenceStage::Document,
            policy_version: content::POLICY_VERSION,
            scope: Some(content::ContentScope::Main),
            normalized_chars: 100,
            members,
        };
        let other = content::ExactGroup {
            id: "exact-other".into(),
            representative: "https://example.com/other".into(),
            hash_hex: "other".into(),
            stage: EvidenceStage::Document,
            policy_version: content::POLICY_VERSION,
            scope: Some(content::ContentScope::Main),
            normalized_chars: 100,
            members: vec![content::ExactMember {
                url: "https://example.com/other".into(),
                scope: Some(content::ContentScope::Main),
                stage: EvidenceStage::Document,
                normalized_chars: 100,
            }],
        };
        let pair = content::NearPair {
            id: "pair".into(),
            left: group.representative.clone(),
            right: other.representative.clone(),
            score: 0.9,
            left_group: group.id.clone(),
            right_group: other.id.clone(),
            left_members: 40_000,
            right_members: 1,
            left_stage: EvidenceStage::Document,
            right_stage: EvidenceStage::Document,
            left_scope: Some(content::ContentScope::Main),
            right_scope: Some(content::ContentScope::Main),
            left_tokens: 100,
            right_tokens: 100,
        };
        let analysis = ContentAnalysis {
            all_groups: vec![group.clone(), other],
            groups: vec![group],
            pairs: (0..200).map(|_| pair.clone()).collect(),
            similar_affected_urls: 40_001,
            ..ContentAnalysis::default()
        };
        let mut state = init();
        state.tab = Tab::Internal;
        state.internal_view = InternalView::DuplicateContent;
        state.content_phase = ContentPhase::Ready;
        state.content_analysis = Some(Arc::new(analysis));
        state.duplicate_subview = DuplicateSubview::SameText;
        let started = Instant::now();
        refresh_visible_forced(&mut state);
        let same = started.elapsed();
        state.duplicate_subview = DuplicateSubview::Similar;
        let started = Instant::now();
        refresh_visible_forced(&mut state);
        let similar = started.elapsed();
        eprintln!("large result processing: same {same:?}, similar {similar:?}");
        assert!(same < Duration::from_millis(8));
        assert!(similar < Duration::from_millis(8));
    }

    #[test]
    fn duplicate_export_preserves_long_context_and_csv_escaping() {
        let group = content::ExactGroup {
            id: "exact-escape".into(),
            representative: "https://example.com/quote".into(),
            hash_hex: "hash".into(),
            stage: EvidenceStage::Document,
            policy_version: content::POLICY_VERSION,
            scope: Some(content::ContentScope::Main),
            normalized_chars: 100,
            members: vec![
                content::ExactMember {
                    url: "https://example.com/quote,\"line\nbreak".into(),
                    scope: Some(content::ContentScope::Main),
                    stage: EvidenceStage::Document,
                    normalized_chars: 100,
                },
                content::ExactMember {
                    url: "=SUM(A1:A2)".into(),
                    scope: Some(content::ContentScope::Body),
                    stage: EvidenceStage::Document,
                    normalized_chars: 100,
                },
            ],
        };
        let analysis = ContentAnalysis {
            all_groups: vec![group.clone()],
            groups: vec![group],
            ..ContentAnalysis::default()
        };
        let source = ContentExportSource {
            analysis: Arc::new(analysis),
            subview: DuplicateSubview::SameText,
            rows: vec![ContentRowRef::Group(0)],
            context: vec![
                "x".repeat(2_000),
                "2026-11-20T00:00:00Z".into(),
                "HTML".into(),
                "1".into(),
                "complete".into(),
            ],
            slug: "duplicate-same-text",
        };
        let (headers, rows) = content_export_rows(&source, &AtomicBool::new(false)).expect("rows");
        let refs = headers.iter().map(String::as_str).collect::<Vec<_>>();
        let csv = calmtoad::export::to_csv(&refs, &rows);
        assert!(csv.contains("quote,\"\"line"));
        assert!(csv.contains("line\nbreak"));
        assert!(csv.contains("'=SUM(A1:A2)"));
        assert!(csv.contains(&"x".repeat(2_000)));
    }

    #[test]
    #[ignore = "local 50k-member duplicate-content export measurement"]
    fn duplicate_content_export_of_50k_members_runs_in_background() {
        let members = (0..50_000)
            .map(|index| content::ExactMember {
                url: format!("https://example.com/member/{index}"),
                scope: Some(content::ContentScope::Main),
                stage: EvidenceStage::Document,
                normalized_chars: 100,
            })
            .collect::<Vec<_>>();
        let group = content::ExactGroup {
            id: "exact-50k".into(),
            representative: "https://example.com/member/0".into(),
            hash_hex: "hash".into(),
            stage: EvidenceStage::Document,
            policy_version: content::POLICY_VERSION,
            scope: Some(content::ContentScope::Main),
            normalized_chars: 100,
            members,
        };
        let analysis = ContentAnalysis {
            all_groups: vec![group.clone()],
            groups: vec![group],
            similar_affected_urls: 50_000,
            ..ContentAnalysis::default()
        };
        let mut state = init();
        state.tab = Tab::Internal;
        state.internal_view = InternalView::DuplicateContent;
        state.duplicate_subview = DuplicateSubview::SameText;
        state.content_phase = ContentPhase::Ready;
        state.content_analysis = Some(Arc::new(analysis));
        state.content_rows = vec![ContentRowRef::Group(0)];
        state.content_visible = vec![0];
        let started = Instant::now();
        assert!(start_content_export(&mut state));
        let trigger = started.elapsed();
        let job = state.content_export_job.take().expect("job");
        let prepared = job.rx.recv_timeout(Duration::from_secs(30)).expect("csv");
        let elapsed = started.elapsed();
        assert_eq!(prepared.row_count, 50_000);
        assert!(prepared.csv.len() > 1_000_000);
        eprintln!(
            "50k member export: trigger {trigger:?}, total {elapsed:?}, bytes {}",
            prepared.csv.len()
        );
        assert!(trigger < Duration::from_millis(8));
    }

    #[test]
    fn inventory_writer_is_safe_and_gates_install_until_finished() {
        let dir = tempfile::TempDir::new().expect("dir");
        let destination = dir.path().join("inventory.csv");
        std::fs::write(&destination, b"original").expect("seed");

        let cancel = AtomicBool::new(false);
        let outcome = write_inventory_file(b"replacement", &destination, &cancel);
        assert!(matches!(outcome, InventoryWriteOutcome::Complete(_)));
        assert_eq!(std::fs::read(&destination).unwrap(), b"replacement");

        let cancel = AtomicBool::new(true);
        let outcome = write_inventory_file(b"must not land", &destination, &cancel);
        assert!(matches!(outcome, InventoryWriteOutcome::Cancelled));
        assert_eq!(
            std::fs::read(&destination).unwrap(),
            b"replacement",
            "a cancelled write leaves the destination unchanged"
        );
        assert_eq!(
            std::fs::read_dir(dir.path()).unwrap().count(),
            1,
            "the temporary file is removed"
        );

        let mut state = init();
        scene_update_ready(&mut state);
        assert!(can_install(&state));
        state.inventory_dialog_open = true;
        assert!(!can_install(&state), "the save dialog owns the export");
        state.inventory_dialog_open = false;

        let temp_path = dir.path().join("inventory.csv.tmp");
        std::fs::write(&temp_path, b"temp").expect("temp");
        let (_tx, rx) = mpsc::channel();
        let job_cancel = Arc::new(AtomicBool::new(false));
        state.inventory_write = Some(InventoryWriteJob {
            rx,
            cancel: job_cancel.clone(),
            temp_path: temp_path.clone(),
        });
        assert!(!can_install(&state), "install waits for the file writer");
        stop_owned_work(&mut state);
        assert!(job_cancel.load(Ordering::Relaxed));
        assert!(!temp_path.exists(), "close removes the abandoned temp file");
    }

    #[test]
    #[ignore = "local content snapshot/poll measurement"]
    fn content_snapshot_trigger_and_poll_stay_within_the_budget() {
        let mut state = init();
        let template = crawl::sample_pages().remove(0);
        let content = Arc::new(ContentEvidence::default());
        let pages = (0..50_000)
            .map(|index| {
                let mut page = template.clone();
                page.url = format!("https://example.com/content/page-{index}");
                page.content = content.clone();
                page
            })
            .collect::<Vec<_>>();
        state.pages = pages;
        state.search_index = state.pages.iter().map(page_search_text).collect();
        state.audit = Arc::new(Audit::from_pages(&state.pages));
        state.phase = RunPhase::Completed;
        let started = Instant::now();
        start_content_analysis(&mut state);
        let trigger = started.elapsed();
        assert!(state.content_prepare.is_some());
        let started = Instant::now();
        let changed = poll_content_analysis(&mut state);
        let poll = started.elapsed();
        assert!(!changed);
        assert!(
            state
                .content_prepare
                .as_ref()
                .is_some_and(|job| job.next == 512)
        );
        eprintln!("content snapshot 50k: trigger {trigger:?}, first poll {poll:?}");
        assert!(trigger < Duration::from_millis(8));
        assert!(poll < Duration::from_millis(8));
        cancel_content_analysis(&mut state, false);
    }

    #[test]
    #[ignore = "local inventory trigger-latency measurement"]
    fn inventory_trigger_latency_with_50k_pages_and_bounded_evidence() {
        use calmtoad::indexability::EvidenceStage;
        use calmtoad::links::{LinkCheckResult, LinkOccurrence};

        let mut state = init();
        let template = crawl::sample_pages().remove(0);
        let mut pages = Vec::new();
        let evidence_per_page = 5;
        for index in 0..50_000 {
            let mut page = template.clone();
            page.url = format!("https://example.com/group-{}/page-{index}", index % 50);
            page.title = format!("Inventory page {index} title long enough");
            page.links = Arc::new(vec![format!("https://example.com/child-{}", index % 1_000)]);
            page.link_evidence = Arc::new(
                (0..evidence_per_page)
                    .map(|order| LinkOccurrence {
                        source: page.url.clone(),
                        order,
                        raw_href: format!("/child-{order}"),
                        resolved: format!("https://example.com/child-{}", (index + order) % 1_000),
                        key: format!("https://example.com/child-{}", (index + order) % 1_000),
                        anchor: format!("Child {order}"),
                        stage: EvidenceStage::Document,
                        ..LinkOccurrence::default()
                    })
                    .collect(),
            );
            page.extraction = Arc::new(
                (0..2)
                    .map(|rule| extract::ExtractionOutcome {
                        rule_id: format!("rule-{rule}"),
                        state: extract::ExtractionState::Matched,
                        values: vec![format!("value-{index}-{rule}")],
                        stage: Some(EvidenceStage::Document),
                        reason: String::new(),
                        limited: false,
                    })
                    .collect(),
            );
            pages.push(page);
        }
        state.pages = pages;
        state.search_index = state.pages.iter().map(page_search_text).collect();
        state.audit = Arc::new(Audit::from_pages(&state.pages));
        state.link_checks = Arc::new(
            (0..1_000)
                .map(|index| {
                    let key = format!("https://example.com/child-{index}");
                    (key.clone(), LinkCheckResult::checked(200, key, Vec::new()))
                })
                .collect(),
        );
        state.phase = RunPhase::Completed;
        state.max_pages = state.pages.len();
        state.run = Some(RunContext {
            seed: "https://example.com/".into(),
            host: "example.com".into(),
            limits: Limits {
                max_pages: state.pages.len(),
                max_depth: MAX_DEPTH,
            },
            rendering: RenderMode::Html,
            sitemaps: true,
            check_links: true,
            accessibility: false,
            started_utc: inventory::utc_now(),
            extraction_rules: (0..2)
                .map(|index| extract::ExtractionRule {
                    id: format!("rule-{index}"),
                    name: format!("Rule {index}"),
                    selector: format!(".field-{index}"),
                    output: extract::ExtractionOutput::Text,
                    attribute: String::new(),
                    mode: extract::MatchMode::First,
                })
                .collect(),
            list_total: 0,
        });
        switch_tab(&mut state, Tab::Internal);
        state.view_mut().query.replace_text("group-0/");
        refresh_visible_forced(&mut state);
        let visible_count = visible_len(&state);
        assert_eq!(visible_count, 1_000);
        assert_eq!(
            state
                .pages
                .iter()
                .map(|page| page.link_evidence.len())
                .sum::<usize>(),
            250_000,
            "measurement reaches the run evidence cap"
        );

        let mut measure = |scope| {
            let started = Instant::now();
            let _ = start_inventory_export(&mut state, scope).expect("trigger");
            let trigger = started.elapsed();
            let mut polls = 0_usize;
            let mut max_poll = Duration::ZERO;
            while state.inventory_prepare.is_some() {
                let was_waiting_for_worker = state
                    .inventory_prepare
                    .as_ref()
                    .is_some_and(|job| job.snapshot_rx.is_some());
                let started = Instant::now();
                poll_inventory_prepare(&mut state);
                max_poll = max_poll.max(started.elapsed());
                polls += 1;
                if was_waiting_for_worker {
                    std::thread::sleep(Duration::from_millis(1));
                }
            }
            stop_owned_work(&mut state);
            state.inventory_export_job = None;
            (trigger, max_poll, polls)
        };
        let (all_trigger, all_max_poll, all_polls) = measure(InventoryScope::All);
        let (visible_trigger, visible_max_poll, visible_polls) =
            measure(InventoryScope::VisibleInternal);
        eprintln!(
            "50k pages, 250k link occurrences, 100k extraction values, 1k checks; all: trigger {all_trigger:?}, max preparation poll {all_max_poll:?} over {all_polls} polls; Visible 1k rows: trigger {visible_trigger:?}, max preparation poll {visible_max_poll:?} over {visible_polls} polls"
        );
        assert!(all_trigger < Duration::from_millis(50));
        assert!(visible_trigger < Duration::from_millis(50));
        assert!(all_max_poll < Duration::from_millis(100));
        assert!(visible_max_poll < Duration::from_millis(100));
    }

    #[test]
    fn inventory_scope_choices_are_visible_and_cancellable() {
        let mut state = init();
        scene_inventory_scope(&mut state);
        let mut rt = test_runtime(state);
        rt.frame(0.016);
        assert!(rt.find("overview-export-trigger").is_some());
        assert!(rt.find("inventory-all").is_some());
        assert!(rt.find("inventory-visible").is_some());
        click_key(&mut rt, "inventory-cancel");
        assert!(!rt.state.inventory_scope_open);
        assert!(rt.find("inventory-all").is_none());
    }

    #[test]
    fn inventory_export_is_available_while_a_crawl_is_streaming() {
        let mut state = init();
        load_sample(&mut state);
        state.phase = RunPhase::Crawling;
        state.tab = Tab::Overview;
        let mut rt = test_runtime(state);
        rt.frame(0.016);
        rt.update(|state: &mut State, _| state.export_menu_open = true);
        rt.frame(0.016);
        // Item 0 is the shareable report, item 1 the URL table CSV, item 2 the inventory.
        assert!(rt.find("overview-export-item0").is_some());
        assert!(rt.find("overview-export-item1").is_some());
        assert!(rt.find("overview-export-item2").is_some());
        click_key(&mut rt, "overview-export-item2");
        assert!(
            rt.state.inventory_scope_open,
            "an active crawl can start a snapshot export"
        );
        click_key(&mut rt, "inventory-cancel");
        assert!(!rt.state.inventory_scope_open);
    }

    #[test]
    fn stale_preview_is_visibly_marked_after_draft_edits() {
        let mut state = init();
        scene_extraction_preview(&mut state);
        state.rendering = RenderMode::Browser;
        let mut rt = test_runtime(state);
        rt.frame(0.016);
        assert!(rt.find("extract-preview-stale").is_some());
        assert!(rt.find("extract-preview-status").is_some());
    }

    #[test]
    fn extraction_editor_adds_rules_and_reports_validation_without_touching_results() {
        let mut state = init();
        scene_extraction_editor(&mut state);
        let pages = state.pages.len();
        let mut rt = test_runtime(state);
        rt.frame(0.016);
        assert!(rt.find("extract-name-0").is_some());
        assert!(rt.find("extract-selector-0").is_some());
        assert!(rt.find("extract-preview").is_some());
        assert!(rt.find("extract-add").is_some());
        click_key(&mut rt, "extract-add");
        assert_eq!(rt.state.extraction_drafts.len(), 3);
        assert!(rt.find("extract-name-2").is_some());
        let first_id = rt.state.extraction_drafts[0].id.clone();
        click_key(&mut rt, "extract-down-0");
        assert_eq!(
            rt.state.extraction_drafts[1].id, first_id,
            "rules reorder without changing IDs"
        );
        assert_eq!(
            rt.state.pages.len(),
            pages,
            "editor state does not mutate results"
        );

        rt.state.extraction_drafts[0]
            .name
            .replace_text("Primary link");
        rt.state.extraction_drafts[1]
            .name
            .replace_text("Primary link");
        save_extraction_drafts(&mut rt.state);
        assert!(!rt.state.extraction_errors.is_empty());
        assert_eq!(
            rt.state.extraction_rules.len(),
            0,
            "invalid rules are not snapshotted"
        );
    }

    #[test]
    fn extraction_preview_validates_before_network_and_keeps_results_isolated() {
        let mut state = init();
        scene_extraction_editor(&mut state);
        let pages = state.pages.len();
        state.extraction_preview_url.replace_text("not a url");
        start_extraction_preview(&mut state);
        assert!(matches!(
            state.extraction_preview,
            ExtractionPreviewUi::Failed(_)
        ));
        assert!(state.extraction_preview_job.is_none());
        assert_eq!(
            state.pages.len(),
            pages,
            "preview cannot mutate retained results"
        );

        state.url.replace_text("https://example.com/");
        let mut rt = test_runtime(state);
        rt.frame(0.016);
        assert!(rt.find("extract-preview-error").is_some());
    }

    #[test]
    fn extraction_inspector_shows_retained_rule_values_and_stages() {
        let mut state = init();
        scene_extraction_results(&mut state);
        let mut rt = test_runtime(state);
        rt.frame(0.016);
        assert!(rt.find("extraction-toggle").is_some());
        assert!(rt.find("extraction-content").is_some());
        assert!(rt.state.details_open);
        assert!(rt.state.extraction_open);
    }

    #[test]
    fn duplicate_content_view_has_independent_state_and_compact_controls() {
        let mut state = init();
        scene_duplicate_content(&mut state);
        assert_eq!(state.internal_view, InternalView::DuplicateContent);
        assert_eq!(state.duplicate_subview, DuplicateSubview::SameText);
        assert!(!state.content_rows.is_empty());
        let same_rows = state.content_rows.len();
        let mut rt = test_runtime(state);
        rt.frame(0.016);
        assert!(rt.find("internal-urls").is_some());
        assert!(rt.find("internal-duplicates").is_some());
        assert!(rt.find("content-same").is_some());
        assert!(rt.find("content-similar").is_some());
        assert!(rt.find("content-not-compared").is_some());
        click_key(&mut rt, "content-similar");
        assert_eq!(rt.state.duplicate_subview, DuplicateSubview::Similar);
        assert!(!rt.state.content_rows.is_empty());
        click_key(&mut rt, "internal-urls");
        assert_eq!(rt.state.internal_view, InternalView::Urls);
        click_key(&mut rt, "internal-duplicates");
        assert_eq!(rt.state.internal_view, InternalView::DuplicateContent);
        assert_eq!(rt.state.duplicate_subview, DuplicateSubview::Similar);
        assert!(!rt.state.content_rows.is_empty());
        assert_ne!(same_rows, 0);
    }

    #[test]
    fn duplicate_content_inspector_and_exports_expose_evidence() {
        let mut state = init();
        scene_duplicate_content(&mut state);
        let group_id = state.content_row_keys.first().cloned().expect("group");
        let mut rt = test_runtime(state);
        rt.frame(0.016);
        rt.update(|state: &mut State, _| {
            state.duplicate_view.selected = Some(group_id.clone());
            state.table.select(group_id);
            state.details_open = true;
        });
        rt.frame(0.016);
        assert!(
            rt.find("content-members-next").is_some()
                || rt
                    .find("content-member-show-https://example.com/pricing")
                    .is_some()
        );
        let (headers, rows, title, slug) = content_export(&rt.state);
        assert_eq!(title, "Same normalized text");
        assert_eq!(slug, "duplicate-same-text");
        assert_eq!(rows.len(), 2);
        assert_eq!(headers[0], "GROUP ID");

        rt.update(|state: &mut State, _| {
            state.duplicate_subview = DuplicateSubview::Similar;
            state.details_open = false;
            refresh_visible_forced(state);
        });
        rt.frame(0.016);
        assert!(!rt.state.content_rows.is_empty());
        let pair_id = rt.state.content_row_keys.first().cloned().expect("pair");
        rt.update(|state: &mut State, _| {
            state.duplicate_view.selected = Some(pair_id.clone());
            state.table.select(pair_id.clone());
            state.details_open = true;
        });
        rt.frame(0.016);
        assert!(rt.find("content-left-members-toggle").is_some());
        click_key(&mut rt, "content-left-members-toggle");
        assert!(rt.find("content-left-members").is_some());
        let (headers, rows, title, _) = content_export(&rt.state);
        assert_eq!(title, "Similar content pairs");
        assert_eq!(headers[0], "PAIR ID");
        assert!(!rows.is_empty());
        rt.update(|state: &mut State, _| {
            state.duplicate_view.query.replace_text("pricing");
            refresh_visible_forced(state);
        });
        rt.frame(0.016);
        assert!(
            !rt.state.content_visible.is_empty(),
            "a nonrepresentative exact member must retain its similar pair"
        );
        rt.update(|state: &mut State, _| {
            state
                .duplicate_view
                .query
                .replace_text("unrelated-no-match");
            refresh_visible_forced(state);
        });
        rt.frame(0.016);
        assert!(rt.state.content_visible.is_empty());
    }

    #[test]
    fn duplicate_content_links_appear_on_overview_and_fit_narrow_window() {
        let mut state = init();
        scene_duplicate_content(&mut state);
        switch_tab(&mut state, Tab::Overview);
        let mut rt = test_runtime(state);
        rt.frame(0.016);
        rt.update(|state: &mut State, _| {
            state.overview_all_checks_open = true;
            state.overview_optional_open = true;
        });
        rt.frame(0.016);
        assert!(rt.find("overview-content-same").is_some());
        assert!(rt.find("overview-content-similar").is_some());
        click_key(&mut rt, "overview-content-same");
        assert_eq!(rt.state.internal_view, InternalView::DuplicateContent);
        assert_eq!(rt.state.duplicate_subview, DuplicateSubview::SameText);

        let mut narrow = init();
        scene_duplicate_content(&mut narrow);
        let mut rt = Runtime::new(
            narrow,
            view,
            (880.0, 560.0),
            Env {
                system_dark: true,
                scale: 1.0,
            },
        );
        rt.frame(0.016);
        assert!(rt.find("internal-duplicates").is_some());
        assert!(rt.find("content-similar").is_some());
        assert!(rt.find("result-search").is_some());
        assert!(rt.find("export-csv").is_some());
    }

    #[test]
    fn inventory_scope_uses_all_or_the_saved_internal_view_and_a_frozen_run() {
        let mut state = init();
        load_sample(&mut state);
        let all = inventory_indices(&state, InventoryScope::All);
        let urls = all
            .iter()
            .map(|index| state.pages[*index].url.clone())
            .collect::<Vec<_>>();
        let mut sorted = urls.clone();
        sorted.sort();
        assert_eq!(urls, sorted);
        assert_eq!(all.len(), state.pages.len());

        switch_tab(&mut state, Tab::Internal);
        state.view_mut().filter = CheckFilter::Findings;
        state.view_mut().query.replace_text("private");
        refresh_visible_forced(&mut state);
        let expected = state.visible.clone();
        let visible = inventory_indices(&state, InventoryScope::VisibleInternal);
        assert_eq!(visible, expected);

        let snapshot = inventory_run(&state);
        assert!(snapshot.sitemaps);
        assert!(!snapshot.check_links);
        state.use_sitemaps = false;
        state.check_links = true;
        state.url.replace_text("https://other.example/");
        let after = inventory_run(&state);
        assert!(
            after.sitemaps,
            "next-run controls do not rewrite the saved run"
        );
        assert!(!after.check_links);
        assert_eq!(after.seed, "https://example.com/");
        assert!(!after.started_utc.is_empty());
    }

    #[test]
    fn browser_non_html_is_complete_but_missing_html_dom_and_truncation_are_not() {
        let mut pdf = crawl::indexability_sample_pages()
            .into_iter()
            .find(|page| page.url.ends_with("/report-2026.pdf"))
            .expect("sample PDF");
        pdf.indexability.capture = test_browser_capture(
            RenderState::Captured,
            false,
            SourceState::NotApplicable,
            false,
        );
        assert!(
            !page_incomplete(&pdf),
            "a successful non-HTML response has no DOM to require"
        );
        assert!(!auditable(&pdf));
        assert_eq!(
            export_row(Tab::Internal, &pdf, &Audit::default())[3],
            "Browser · response"
        );

        let mut missing_dom = crawl::sample_pages()[0].clone();
        missing_dom.indexability.capture =
            test_browser_capture(RenderState::Captured, false, SourceState::Captured, false);
        assert!(
            page_incomplete(&missing_dom),
            "HTML still requires a rendered DOM"
        );
        let missing_capture = export_row(Tab::Internal, &missing_dom, &Audit::default())[3].clone();
        assert!(missing_capture.contains("incomplete"));
        assert!(missing_capture.contains("DOM missing"));

        let mut truncated = crawl::sample_pages()[1].clone();
        truncated.indexability.capture =
            test_browser_capture(RenderState::Captured, true, SourceState::Captured, true);
        assert!(
            page_incomplete(&truncated),
            "a truncated DOM remains incomplete"
        );
        assert!(export_row(Tab::Internal, &truncated, &Audit::default())[3].contains("DOM capped"));

        let mut state = init();
        set_pages(
            &mut state,
            vec![pdf, missing_dom, truncated],
            "3 pages on example.com".into(),
        );
        switch_tab(&mut state, Tab::Overview);
        assert_eq!(
            state.overview.incomplete, 2,
            "only the HTML missing-DOM and truncated captures are incomplete"
        );
        let mut rt = test_runtime(state);
        rt.frame(0.016);
        assert!(rt.find("overview-incomplete").is_some());
        rt.update(|state: &mut State, _| {
            open_review_target(state, ReviewTarget::InternalIncomplete, None, None)
        });
        rt.frame(0.016);
        assert_eq!(rt.state.tab, Tab::Internal);
        assert_eq!(rt.state.view().filter, CheckFilter::Incomplete);
        assert_eq!(visible_len(&rt.state), 2);

        let mut report = SitemapReport::default();
        report.discovery_done = true;
        report.insert_url(SitemapUrl {
            url: "https://example.com/report-2026.pdf".into(),
            state: UrlState::Checked,
            status: 200,
            content_type: "application/pdf".into(),
            assessment: Box::new(calmtoad::indexability::assess(
                "https://example.com/report-2026.pdf",
                200,
                "application/pdf",
                "",
                "",
                Default::default(),
                test_browser_capture(
                    RenderState::Captured,
                    false,
                    SourceState::NotApplicable,
                    false,
                ),
            )),
            ..SitemapUrl::default()
        });
        assert!(
            !sitemap_url_incomplete(&report.urls[0]),
            "a checked PDF sitemap URL is a complete non-HTML observation"
        );
    }

    #[test]
    fn overview_and_all_tabs_fit_the_minimum_window_without_numeric_suffixes() {
        let state = init();
        let mut rt = Runtime::new(
            state,
            view,
            (880.0, 560.0),
            Env {
                system_dark: true,
                scale: 1.0,
            },
        );
        rt.frame(0.016);
        for tab in [
            Tab::Overview,
            Tab::Issues,
            Tab::Internal,
            Tab::Links,
            Tab::Sitemaps,
        ] {
            let (x, y) = rt
                .find(tab_key(tab))
                .unwrap_or_else(|| panic!("missing {}", tab_short(tab)));
            assert!(
                (0.0..880.0).contains(&x) && (0.0..560.0).contains(&y),
                "{} is reachable at 880px: ({x}, {y})",
                tab_short(tab)
            );
        }
        assert_eq!(rt.state.tab, Tab::Overview);
    }

    #[test]
    fn set_pages_builds_the_overview_under_its_terminal_phase() {
        let mut state = init();
        state.phase = RunPhase::Crawling;
        state.sitemap.discovery_done = true;
        set_pages(
            &mut state,
            crawl::sample_pages(),
            "9 pages on example.com".into(),
        );
        assert_eq!(state.phase, RunPhase::Completed);
        assert!(
            state.overview_model.coverage_complete,
            "a completed fixture must not inherit the previous phase's coverage copy"
        );
        assert!(
            state
                .overview_model
                .coverage
                .iter()
                .all(|row| row.reason != "crawl still running"),
            "terminal coverage rows must not describe a running crawl"
        );
    }

    #[test]
    fn overview_coverage_action_stays_visible_at_the_minimum_window() {
        let mut state = init();
        scene_overview_capped(&mut state);
        let mut rt = Runtime::new(
            state,
            view,
            (880.0, 560.0),
            Env {
                system_dark: true,
                scale: 1.0,
            },
        );
        rt.frame(0.016);
        let (rect, opacity) = rt
            .presented("overview-sitemap-not-reached-adjust")
            .expect("the page-limit action is still built at 880x560");
        let [x, y, width, height] = rect;
        assert!(opacity > 0.0, "the action is not hidden: {rect:?}");
        assert!(width > 0.0 && height > 0.0, "the action has a hit target");
        assert!(
            x >= 0.0 && x + width <= 880.0,
            "the action is inside the minimum width: {rect:?}"
        );
        assert!(
            y >= 0.0 && y + height <= 560.0,
            "the action is inside the minimum height: {rect:?}"
        );
        assert!(
            rt.presented("overview-sitemap-not-reached").is_some(),
            "the coverage row itself is drawn"
        );
    }

    #[test]
    fn a_rejected_url_replaces_the_empty_invitation() {
        let mut state = init();
        scene_error(&mut state);
        let mut rt = Runtime::new(
            state,
            view,
            (1180.0, 740.0),
            Env {
                system_dark: true,
                scale: 1.0,
            },
        );
        rt.frame(0.016);
        assert!(
            rt.find("overview").is_some(),
            "Overview remains the entry point"
        );
        assert!(
            rt.find("overview-title").is_some(),
            "error state is rendered"
        );
        assert!(rt.state.pages.is_empty());
        assert!(!rt.state.phase.active());
    }

    #[test]
    fn csv_export_uses_visible_rows_in_the_active_tab_order() {
        let mut state = init();
        load_sample(&mut state);
        state.tab = Tab::Titles;
        state.view_mut().filter = CheckFilter::Findings;
        state.table.set_sort("title", SortDir::Descending);
        sort_pages(&mut state);

        let exported = state
            .visible
            .iter()
            .map(|index| export_row(state.tab, &state.pages[*index], &state.audit))
            .collect::<Vec<_>>();

        assert!(!exported.is_empty());
        assert_eq!(
            export_headers(state.tab),
            &["ADDRESS", "TITLE", "LENGTH", "ISSUE"]
        );
        assert_eq!(exported.len(), state.visible.len());
        assert_eq!(exported[0][0], state.pages[state.visible[0]].url);
        assert!(exported.iter().all(|row| row[3] != "OK"));
    }

    #[test]
    fn csv_export_path_always_uses_a_csv_extension() {
        assert_eq!(
            csv_path("crawl".into()),
            std::path::PathBuf::from("crawl.csv")
        );
        assert_eq!(
            csv_path("crawl.CSV".into()),
            std::path::PathBuf::from("crawl.CSV")
        );
        assert_eq!(
            csv_path("crawl.txt".into()),
            std::path::PathBuf::from("crawl.csv")
        );
    }

    #[test]
    fn install_and_close_own_an_active_extraction_preview() {
        let mut state = init();
        scene_update_ready(&mut state);
        assert!(can_install(&state), "a quiet app may install");
        let (_tx, rx) = mpsc::channel();
        let cancel = Arc::new(AtomicBool::new(false));
        state.extraction_preview_job = Some(ExtractionPreviewJob {
            rx,
            cancel: cancel.clone(),
        });
        state.extraction_preview = ExtractionPreviewUi::Running;
        assert!(!can_install(&state), "install waits for the preview worker");
        stop_owned_work(&mut state);
        assert!(cancel.load(Ordering::Relaxed), "close cancels the preview");
        state.extraction_preview_job = None;
        assert!(can_install(&state));
    }

    #[test]
    fn completed_preview_keeps_its_capture_mode_and_rule_definitions() {
        let mut state = init();
        scene_extraction_preview(&mut state);
        let (mode, rules) = match &state.extraction_preview {
            ExtractionPreviewUi::Done { mode, rules, .. } => (*mode, rules.clone()),
            other => panic!("expected a completed preview, got {other:?}"),
        };
        assert_eq!(mode, RenderMode::Html);
        assert!(preview_matches_current_drafts(&state, mode, &rules));
        state.rendering = RenderMode::Browser;
        state.extraction_drafts[0]
            .name
            .replace_text("Renamed after capture");
        state.extraction_drafts.remove(1);
        assert!(
            !preview_matches_current_drafts(&state, mode, &rules),
            "draft edits invalidate the old preview without relabeling it"
        );
        let names = rules
            .iter()
            .map(|rule| rule.name.as_str())
            .collect::<Vec<_>>();
        assert_eq!(names, vec!["Price", "Primary link"]);
    }

    #[test]
    fn install_waits_for_a_finished_crawl() {
        let mut state = init();
        scene_update_ready(&mut state);
        assert!(can_install(&state));

        state.phase = RunPhase::Crawling;
        assert!(!can_install(&state));

        state.phase = RunPhase::Completed;
        state.update = UpdateUi::Idle;
        assert!(!can_install(&state));
    }

    #[test]
    fn sitemaps_tab_switches_views_filters_and_exports() {
        let mut state = init();
        load_sample(&mut state);
        let mut rt = Runtime::new(
            state,
            view,
            (1180.0, 740.0),
            Env {
                system_dark: true,
                scale: 1.0,
            },
        );
        rt.frame(0.016);

        let (x, y) = rt.find("tab-sitemaps").expect("sitemaps tab");
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        rt.frame(0.016);
        assert_eq!(rt.state.tab, Tab::Sitemaps);
        assert_eq!(rt.state.sitemap_view, SitemapView::Urls);
        assert_eq!(rt.state.sitemap_visible.len(), rt.state.sitemap.urls.len());
        assert!(rt.find("sitemap-files").is_some(), "file view toggle");

        let (x, y) = rt.find("filter-findings").expect("findings filter");
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        rt.frame(0.016);
        assert!(rt.state.view().filter == CheckFilter::Findings);
        assert!(!rt.state.sitemap_visible.is_empty());
        assert!(
            rt.state
                .sitemap_visible
                .iter()
                .all(|index| rt.state.sitemap.urls[*index].needs_attention())
        );
        assert_eq!(
            sitemap_export_headers(SitemapView::Urls),
            &["ADDRESS", "STATE", "STATUS", "SOURCE", "CAPTURE", "ISSUE"]
        );
        let url_rows = rt
            .state
            .sitemap_visible
            .iter()
            .map(|index| sitemap_url_row(&rt.state.sitemap.urls[*index]))
            .collect::<Vec<_>>();
        assert!(url_rows.iter().all(|row| row.len() == 6));
        assert!(
            url_rows.iter().all(|row| row[4] == "HTML"),
            "an HTML crawl has no browser provenance: {url_rows:?}"
        );

        let (x, y) = rt.find("sitemap-files").expect("file view toggle");
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        rt.frame(0.016);
        assert_eq!(rt.state.sitemap_view, SitemapView::Files);
        // Each sitemap view keeps its own filter; apply it to Files deliberately.
        let (x, y) = rt.find("filter-findings").expect("findings filter");
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        rt.frame(0.016);
        assert!(
            rt.state
                .sitemap_file_visible
                .iter()
                .all(|index| rt.state.sitemap.files[*index].needs_attention())
        );

        assert_eq!(
            sitemap_export_headers(rt.state.sitemap_view),
            &["ADDRESS", "ORIGIN", "STATE", "STATUS", "URLS", "ISSUE"]
        );
        let rows = rt
            .state
            .sitemap_file_visible
            .iter()
            .map(|index| sitemap_file_row(&rt.state.sitemap.files[*index]))
            .collect::<Vec<_>>();
        assert_eq!(rows.len(), rt.state.sitemap_file_visible.len());
        assert!(rows.iter().all(|row| row.len() == 6));
    }

    #[test]
    fn the_sample_sitemaps_show_mixed_truthful_outcomes() {
        let mut state = init();
        load_sample(&mut state);
        let summary = state.sitemap.summary();
        assert!(summary.files >= 5);
        assert!(summary.listed >= 8);
        assert!(summary.checked >= 4);
        assert!(summary.blocked >= 1);
        assert!(summary.skipped >= 1);
        assert!(summary.not_checked >= 1);
        assert!(summary.file_errors >= 2);
        assert!(state.sitemap.partial.is_some());
        assert!(state.sitemap.files.iter().any(|file| file.origin
            == calmtoad::sitemap::SitemapOrigin::Guessed
            && file.state == FileState::Absent));

        state.tab = Tab::Sitemaps;
        sort_pages(&mut state);
        assert_eq!(state.sitemap_visible.len(), state.sitemap.urls.len());
        state.view_mut().filter = CheckFilter::Findings;
        refresh_visible(&mut state);
        assert!(state.sitemap_visible.len() < state.sitemap.urls.len());
    }

    #[test]
    fn file_errors_are_explained_when_no_sitemap_urls_were_read() {
        let mut state = init();
        state.sitemap.discovery_done = true;
        state.sitemap.insert_file(SitemapFile {
            url: "https://example.com/sitemap.xml".into(),
            origin: calmtoad::sitemap::SitemapOrigin::Guessed,
            state: FileState::Error,
            status: 500,
            issue: "HTTP 500".into(),
            ..SitemapFile::default()
        });
        let (title, copy) = sitemap_empty(&state);
        assert_eq!(title, "No URLs listed");
        assert!(copy.contains("1 sitemap file failed"), "{copy}");
        assert!(copy.contains("Switch to Files"), "{copy}");
    }

    #[test]
    fn a_stopped_sitemap_read_is_not_reported_as_missing() {
        let mut state = init();
        state.sitemap.discovery_done = true;
        state.sitemap.partial = Some("Stopped".into());
        assert_eq!(sitemap_summary(&state), "Sitemaps incomplete · Stopped");
        let (title, copy) = sitemap_empty(&state);
        assert_eq!(title, "Sitemaps stopped");
        assert!(copy.contains("Stopped"), "{copy}");
    }

    #[test]
    fn an_unread_sitemap_report_does_not_claim_discovery_is_running() {
        let mut state = init();
        assert!(state.use_sitemaps);
        assert!(!state.sitemap.discovery_done);
        assert_eq!(sitemap_summary(&state), "Sitemaps not read");

        state.phase = RunPhase::Crawling;
        assert_eq!(sitemap_summary(&state), "Reading sitemaps");

        state.phase = RunPhase::Completed;
        state.use_sitemaps = false;
        state.sitemap.discovery_done = true;
        assert_eq!(
            sitemap_summary(&state),
            "Sitemap discovery was off for this crawl"
        );
    }

    #[test]
    fn indexability_drives_filtering_sorting_and_csv_columns() {
        let mut state = init();
        load_indexability_sample(&mut state);
        let clean = state
            .pages
            .iter()
            .position(|page| page.indexability.label == Label::NoBlockFound)
            .expect("the mixed fixture keeps a clean page");
        state.view_mut().filter = CheckFilter::Findings;
        refresh_visible(&mut state);
        assert!(!state.visible.contains(&clean));
        assert!(state.visible.len() < state.pages.len());
        assert!(
            state
                .visible
                .iter()
                .all(|index| state.pages[*index].indexability.needs_attention())
        );

        state.view_mut().filter = CheckFilter::All;
        state.table.set_sort("indexability", SortDir::Ascending);
        sort_pages(&mut state);
        let ranks: Vec<u8> = state
            .visible
            .iter()
            .map(|index| label_rank(state.pages[*index].indexability.label))
            .collect();
        assert!(ranks.windows(2).all(|pair| pair[0] <= pair[1]));

        assert_eq!(
            export_headers(Tab::Internal),
            &[
                "ADDRESS",
                "STATUS",
                "INDEXABILITY",
                "CAPTURE",
                "WORDS",
                "REASONS",
                "EVIDENCE",
            ]
        );
        let wholesale = state
            .pages
            .iter()
            .find(|page| page.url.ends_with("/wholesale"))
            .expect("wholesale fixture");
        let row = export_row(Tab::Internal, wholesale, &state.audit);
        assert_eq!(row[2], "Noindex");
        assert_eq!(row[3], "HTML", "an HTTP capture has no browser provenance");
        assert!(row[5].contains("noindex"));
        assert!(
            row[6].contains("Googlebot meta") && row[6].contains("Bingbot meta"),
            "{}",
            row[6]
        );
    }

    #[test]
    fn non_html_is_context_not_an_issue_in_rows_csv_sitemaps_or_counts() {
        let mut state = init();
        load_indexability_sample(&mut state);

        let pdf_index = state
            .pages
            .iter()
            .position(|page| page.url.ends_with("/report-2026.pdf"))
            .expect("PDF fixture");
        {
            let pdf = &state.pages[pdf_index];
            assert_eq!(pdf.indexability.label, Label::NotAssessed);
            assert!(!pdf.indexability.needs_attention());
            assert!(!pdf.indexability.has_confirmed_issue());
        }

        // Findings excludes it even though its context is still readable.
        state.view_mut().filter = CheckFilter::Findings;
        refresh_visible(&mut state);
        assert!(!state.visible.contains(&pdf_index));
        assert!(
            state
                .visible
                .iter()
                .all(|index| state.pages[*index].indexability.needs_attention())
        );

        // CSV keeps the Not assessed label and explains it.
        let row = export_row(Tab::Internal, &state.pages[pdf_index], &state.audit);
        assert_eq!(row[2], "Not assessed");
        assert!(row[5].contains("Non-HTML content"), "{}", row[5]);

        // Sitemaps use the same severity: the row still explains itself, but it is not an
        // issue row and does not inflate the issue count.
        let entry = state
            .sitemap
            .url("https://example.com/report.pdf")
            .expect("sitemap PDF entry");
        assert_eq!(entry.state, UrlState::Checked);
        assert!(!entry.needs_attention());
        assert!(entry.issue.contains("Non-HTML content"), "{}", entry.issue);
        let summary = state.sitemap.summary();
        let issue_count = state
            .sitemap
            .urls
            .iter()
            .filter(|entry| entry.needs_attention())
            .count();
        assert_eq!(summary.issue_urls, issue_count);

        // Confirmed-error counts exclude it too.
        let blocked = counts_with(&state.pages, &state.audit).blocked;
        let confirmed = state
            .pages
            .iter()
            .filter(|page| page.indexability.has_confirmed_issue())
            .count();
        assert_eq!(blocked, confirmed);
        assert!(confirmed > 0);
    }

    #[test]
    fn rendering_mode_is_chosen_in_the_bar_and_reported_in_csv() {
        let mut state = init();
        scene_browser(&mut state);
        let mut rt = Runtime::new(
            state,
            view,
            (1180.0, 740.0),
            Env {
                system_dark: true,
                scale: 1.0,
            },
        );
        rt.frame(0.016);
        assert_eq!(rt.state.rendering, RenderMode::Browser);
        assert!(rt.find("browser-strip").is_some());
        assert!(rt.find("choose-browser").is_some());

        let (x, y) = rt.find("segment0").expect("HTML segment");
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        rt.frame(0.016);
        assert_eq!(rt.state.rendering, RenderMode::Html);
        assert!(
            rt.find("browser-strip").is_none(),
            "the setup strip belongs to Browser mode"
        );

        let nofollow = rt
            .state
            .pages
            .iter()
            .position(|page| page.url.ends_with("/nofollow"))
            .expect("timed-out browser sample page");
        let row = export_row(Tab::Internal, &rt.state.pages[nofollow], &rt.state.audit);
        assert_eq!(row[2], "Not assessed");
        assert!(row[3].starts_with("Browser · Timed out"), "{}", row[3]);
        assert!(
            row[3].contains("deadline"),
            "the export keeps the stop reason: {}",
            row[3]
        );
        assert!(
            rt.state.pages[nofollow]
                .indexability
                .findings
                .iter()
                .any(|finding| {
                    finding.code == calmtoad::indexability::FindingCode::CaptureIncomplete
                })
        );
    }

    #[test]
    fn detail_disclosures_reveal_evidence_and_capture_without_leaving_the_page() {
        let mut state = init();
        scene_browser_details(&mut state);
        let mut rt = Runtime::new(
            state,
            view,
            (1180.0, 740.0),
            Env {
                system_dark: true,
                scale: 1.0,
            },
        );
        rt.frame(0.016);
        assert!(rt.find("evidence-content").is_none());
        assert!(rt.find("capture-content").is_none());
        let (x, y) = rt.find("capture-toggle").expect("capture disclosure");
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        rt.frame(0.016);
        assert!(rt.find("capture-content").is_some());
        let (x, y) = rt.find("evidence-toggle").expect("evidence disclosure");
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        rt.frame(0.016);
        assert!(rt.find("evidence-content").is_some());
        assert!(rt.state.details_open);
        assert_eq!(
            rt.state.table.cursor(),
            Some("https://example.com/nofollow")
        );
    }

    #[test]
    fn footer_keeps_the_stop_reason_when_showing_elapsed_time() {
        let mut state = init();
        state.crawl_elapsed = Some(Duration::from_secs(2));
        for reason in [
            "Stopped · 12 pages on example.com",
            "40 pages on example.com · page limit reached",
        ] {
            state.message = reason.into();
            let message = status_message(&state);
            assert!(message.starts_with(reason), "{message}");
            assert!(message.ends_with("2.0s"), "{message}");
        }
    }

    #[test]
    fn rendering_mode_cannot_change_mid_crawl() {
        let mut state = init();
        scene_browser(&mut state);
        state.phase = RunPhase::Crawling;
        let mut rt = Runtime::new(
            state,
            view,
            (1180.0, 740.0),
            Env {
                system_dark: true,
                scale: 1.0,
            },
        );
        rt.frame(0.016);
        let (x, y) = rt.find("segment0").expect("HTML segment");
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        rt.frame(0.016);
        assert_eq!(
            rt.state.rendering,
            RenderMode::Browser,
            "the running crawl's capture mode stays fixed"
        );
    }

    #[test]
    fn browser_executable_cannot_change_mid_crawl() {
        let mut state = init();
        scene_browser(&mut state);
        state.phase = RunPhase::Crawling;
        let message = state.message.clone();
        let rendering = state.rendering;
        let mut rt = Runtime::new(
            state,
            view,
            (1180.0, 740.0),
            Env {
                system_dark: true,
                scale: 1.0,
            },
        );
        rt.frame(0.016);
        let (x, y) = rt
            .find("choose-browser")
            .expect("the browser chooser keeps its place");
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        rt.frame(0.016);
        assert_eq!(
            rt.state.rendering, rendering,
            "the running crawl keeps its browser setting"
        );
        assert_eq!(
            rt.state.message, message,
            "the disabled chooser does not change the run's message"
        );
        assert!(rt.state.browser_probe.is_none());
    }

    #[test]
    fn closing_the_app_stops_the_running_crawl() {
        let mut state = init();
        let (_tx, rx) = mpsc::channel();
        let cancel = Arc::new(AtomicBool::new(false));
        state.job = Some(CrawlJob {
            rx,
            cancel: cancel.clone(),
            stopping: false,
        });
        stop_owned_work(&mut state);
        assert!(
            cancel.load(Ordering::Relaxed),
            "app close cancels the detached crawl worker"
        );
    }

    #[test]
    fn incomplete_browser_rows_do_not_export_content_as_ok() {
        let mut state = init();
        load_browser_sample(&mut state);
        let page = state
            .pages
            .iter()
            .find(|page| page.url.ends_with("/nofollow"))
            .expect("incomplete browser fixture");
        assert!(!auditable(page));
        let row = export_row(Tab::H1, page, &state.audit);
        assert_eq!(row[2], "—", "the H1 count stays unclaimed");
        assert_eq!(row[3], "—", "the H1 audit stays unclaimed");
        let internal = export_row(Tab::Internal, page, &state.audit);
        assert!(
            internal[3].contains("Timed out"),
            "the capture column carries the incomplete state: {}",
            internal[3]
        );
    }

    #[test]
    fn a_rendered_page_with_missing_source_does_not_export_content_as_ok() {
        use calmtoad::indexability::{
            CaptureInfo, CaptureMode, PageEvidence, ReadState, RenderSummary,
        };
        use calmtoad::render::{RenderState, SourceState};

        let url = "https://example.com/source-missing".to_string();
        let assessment = calmtoad::indexability::assess(
            &url,
            200,
            "text/html",
            "",
            "",
            PageEvidence {
                read: ReadState::Complete,
                ..PageEvidence::default()
            },
            CaptureInfo {
                mode: CaptureMode::Browser,
                render: Some(RenderSummary {
                    state: RenderState::Captured,
                    reason: String::new(),
                    browser: "Chrome/test".into(),
                    observed_url: url.clone(),
                    source_captured: false,
                    source_state: SourceState::Unavailable,
                    source_note: "The source body was not captured.".into(),
                    rendered_captured: true,
                    rendered_truncated: false,
                    resource_failures: Vec::new(),
                    navigation_to: String::new(),
                    elapsed_ms: 120,
                    requests: 4,
                }),
            },
        );
        let page = Page {
            url: url.clone(),
            status: 200,
            content_type: "text/html".into(),
            title: "Rendered title".into(),
            meta_description: String::new(),
            h1s: vec!["Rendered heading".into()],
            noindex: assessment.has_noindex(),
            words: 2,
            redirect_to: String::new(),
            error: String::new(),
            depth: 0,
            canonical: String::new(),
            images: 0,
            images_missing_alt: 0,
            links: Vec::new().into(),
            link_evidence: Vec::new().into(),
            link_evidence_limit: String::new(),
            extraction: Vec::new().into(),
            extraction_limit: String::new(),
            content: Arc::new(ContentEvidence::default()),
            structured: Arc::new(calmtoad::structured_data::PageReport::default()),
            accessibility: Arc::new(calmtoad::accessibility::Report::not_requested()),
            indexability: assessment,
        };
        assert_eq!(page.indexability.label, Label::NotAssessed);
        assert!(!auditable(&page));
        let row = export_row(Tab::H1, &page, &Audit::default());
        assert_eq!(row[2], "—", "the H1 count is not claimed");
        assert_eq!(row[3], "—", "the H1 audit is not claimed");
        let internal = export_row(Tab::Internal, &page, &Audit::default());
        assert!(
            internal[3].contains("incomplete") && internal[3].contains("source"),
            "the capture column names the missing source stage: {}",
            internal[3]
        );
    }

    #[test]
    fn incomplete_links_rows_do_not_export_or_display_ok() {
        let mut state = init();
        load_browser_sample(&mut state);
        let page = state
            .pages
            .iter()
            .find(|page| page.url.ends_with("/nofollow"))
            .expect("incomplete browser fixture");
        assert!(!auditable(page));
        assert!(matches!(
            row_issue(Tab::Links, page, &state.audit),
            RowIssue::Unclaimed
        ));
        let row = export_row(Tab::Links, page, &state.audit);
        assert_eq!(row[2], "—", "the outbound count stays unclaimed");
        assert_eq!(row[3], "—", "an incomplete link check is not OK");

        // A source-only capture (rendered DOM absent) is equally unclaimed.
        let mut source_only = (*page).clone();
        if let Some(render) = source_only.indexability.capture.render.as_mut() {
            render.state = RenderState::Navigated;
            render.rendered_captured = false;
            render.source_state = SourceState::Captured;
        }
        assert!(!auditable(&source_only));
        assert!(matches!(
            row_issue(Tab::Links, &source_only, &state.audit),
            RowIssue::Unclaimed
        ));
        let source_row = export_row(Tab::Links, &source_only, &state.audit);
        assert_eq!(source_row[2], "—");
        assert_eq!(source_row[3], "—");
    }

    #[test]
    fn an_incomplete_page_keeps_an_observed_broken_link() {
        let mut state = init();
        load_browser_sample(&mut state);
        let mut page = state
            .pages
            .iter()
            .find(|page| page.url.ends_with("/nofollow"))
            .expect("incomplete browser fixture")
            .clone();
        page.links = Arc::new(vec!["https://example.com/missing-target".into()]);
        let mut broken = page.clone();
        broken.url = "https://example.com/missing-target".into();
        broken.status = 404;
        let audit = Audit::from_pages(&[page.clone(), broken]);

        let issue = match row_issue(Tab::Links, &page, &audit) {
            RowIssue::Checked(issue) => issue,
            RowIssue::Unclaimed => panic!("an observed broken link is not hidden"),
        };
        assert!(issue.contains("Broken link to"), "{issue}");
        let row = export_row(Tab::Links, &page, &audit);
        assert_eq!(row[2], "—", "the outbound count stays unclaimed");
        assert_eq!(row[3], issue, "the observed broken link is exported");
    }

    #[test]
    fn a_failed_script_does_not_export_content_as_ok() {
        use calmtoad::indexability::{CaptureMode, PageEvidence, ReadState, RenderSummary};
        use calmtoad::render::{RenderState, ResourceFailure, SourceState};

        let url = "https://example.com/failed-script".to_string();
        let assessment = calmtoad::indexability::assess(
            &url,
            200,
            "text/html",
            "",
            "",
            PageEvidence {
                read: ReadState::Complete,
                ..PageEvidence::default()
            },
            CaptureInfo {
                mode: CaptureMode::Browser,
                render: Some(RenderSummary {
                    state: RenderState::Captured,
                    reason: String::new(),
                    browser: "Chrome/test".into(),
                    observed_url: url.clone(),
                    source_captured: true,
                    source_state: SourceState::Captured,
                    source_note: String::new(),
                    rendered_captured: true,
                    rendered_truncated: false,
                    resource_failures: vec![ResourceFailure {
                        url: "https://example.com/app.js".into(),
                        resource_type: "Script".into(),
                        error: "net::ERR_CONTENT_LENGTH_MISMATCH".into(),
                    }],
                    navigation_to: String::new(),
                    elapsed_ms: 200,
                    requests: 5,
                }),
            },
        );
        let page = Page {
            url: url.clone(),
            status: 200,
            content_type: "text/html".into(),
            title: "Unhydrated shell".into(),
            meta_description: String::new(),
            h1s: vec!["Shell heading".into()],
            noindex: assessment.has_noindex(),
            words: 2,
            redirect_to: String::new(),
            error: String::new(),
            depth: 0,
            canonical: String::new(),
            images: 0,
            images_missing_alt: 0,
            links: Vec::new().into(),
            link_evidence: Vec::new().into(),
            link_evidence_limit: String::new(),
            extraction: Vec::new().into(),
            extraction_limit: String::new(),
            content: Arc::new(ContentEvidence::default()),
            structured: Arc::new(calmtoad::structured_data::PageReport::default()),
            accessibility: Arc::new(calmtoad::accessibility::Report::not_requested()),
            indexability: assessment,
        };
        assert_eq!(page.indexability.label, Label::NotAssessed);
        assert!(!auditable(&page));
        assert!(matches!(
            row_issue(Tab::Titles, &page, &Audit::default()),
            RowIssue::Unclaimed
        ));
        assert!(matches!(
            row_issue(Tab::Links, &page, &Audit::default()),
            RowIssue::Unclaimed
        ));
        let h1 = export_row(Tab::H1, &page, &Audit::default());
        assert_eq!(h1[2], "—");
        assert_eq!(h1[3], "—");
        let internal = export_row(Tab::Internal, &page, &Audit::default());
        assert!(
            internal[3].contains("script failed"),
            "the capture column names the failure: {}",
            internal[3]
        );
    }

    #[test]
    fn browser_recovery_actions_and_picker_context_are_scripted_safely() {
        let mut state = init();
        load_sample(&mut state);
        let pages = state.pages.len();
        scene_browser_unavailable(&mut state);
        let mut rt = test_runtime(state);
        rt.frame(0.016);
        assert!(rt.find("browser-strip").is_some());
        assert!(rt.find("retry-browser").is_some());
        assert!(rt.find("use-html").is_some());
        assert!(rt.find("choose-browser").is_some());

        click_key(&mut rt, "browser-details");
        assert!(rt.state.browser_details_open);
        assert!(rt.find("browser-detail").is_some());

        click_key(&mut rt, "choose-browser");
        let (kind, options) = rt.file_dialog().expect("browser picker opened");
        assert_eq!(kind, rune::file_dialog::FileDialogKind::Open);
        assert!(!options.title.is_empty());
        #[cfg(target_os = "macos")]
        {
            assert_eq!(
                options.directory.as_deref(),
                Some(std::path::Path::new("/Applications"))
            );
            assert!(
                options.filters.is_empty(),
                "a normal Open panel must leave .app bundles selectable"
            );
            assert!(options.title.to_lowercase().contains("application"));
        }
        rt.resolve_file_dialog(None).expect("cancel the picker");
        rt.frame(0.016);

        click_key(&mut rt, "use-html");
        assert_eq!(rt.state.rendering, RenderMode::Html);
        assert_eq!(rt.state.pages.len(), pages, "results are retained");
        assert!(rt.state.details_open || !rt.state.pages.is_empty());
    }
    #[test]
    fn browser_mode_cannot_start_without_a_usable_browser() {
        let mut state = init();
        scene_browser_unavailable(&mut state);
        let mut rt = Runtime::new(
            state,
            view,
            (1180.0, 740.0),
            Env {
                system_dark: true,
                scale: 1.0,
            },
        );
        rt.frame(0.016);
        assert!(rt.find("browser-strip").is_some());
        assert!(!rt.state.browser.status.is_ready());
        let (x, y) = rt.find("crawl").expect("crawl button");
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        rt.frame(0.016);
        assert!(
            !rt.state.phase.active(),
            "Crawl stays disabled until Browser mode can launch"
        );
    }

    #[test]
    fn invalid_setup_keeps_results_and_reports_fields() {
        let mut state = init();
        load_sample(&mut state);
        switch_tab(&mut state, Tab::Titles);
        select_scene_url(&mut state, "https://example.com/pricing");
        let before = state.pages.len();
        let selected = state.table.cursor().map(str::to_string);
        let run_pages = state.run.as_ref().map(|run| run.limits.max_pages);
        state.url.replace_text("not a url");
        state.pages_limit.replace_text("0");
        state.depth_limit.replace_text("11");
        let mut rt = test_runtime(state);
        rt.frame(0.016);
        let (x, y) = rt.find("crawl").expect("crawl button");
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        rt.frame(0.016);
        assert_eq!(rt.state.pages.len(), before, "results are not cleared");
        assert_eq!(rt.state.table.cursor().map(str::to_string), selected);
        assert_eq!(
            rt.state.run.as_ref().map(|run| run.limits.max_pages),
            run_pages,
            "the previous run context is preserved"
        );
        assert!(!rt.state.field_errors.url.is_empty());
        assert!(!rt.state.field_errors.pages.is_empty());
        assert!(!rt.state.field_errors.depth.is_empty());
        assert!(!rt.state.phase.active(), "no work was started");
        assert!(rt.find("setup-error").is_some(), "the error is visible");
        assert!(rt.state.url.focused, "the first invalid field takes focus");
    }

    #[test]
    fn unavailable_browser_blocks_every_start_path_without_clearing_results() {
        let mut state = init();
        load_sample(&mut state);
        let before = state.pages.len();
        state.rendering = RenderMode::Browser;
        state.browser_probe = None;
        state.browser = BrowserChoice {
            path: None,
            status: BrowserStatus::Unavailable {
                summary: "Couldn't use the chosen browser.".into(),
                detail: "The selected application is not available.".into(),
            },
        };
        let mut rt = test_runtime(state);
        rt.frame(0.016);
        let (x, y) = rt.find("crawl").expect("crawl button");
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        rt.frame(0.016);
        assert_eq!(rt.state.pages.len(), before);
        assert!(!rt.state.phase.active());
        start_crawl(&mut rt.state);
        assert!(
            !rt.state.field_errors.setup.is_empty(),
            "the shared start action reports the unusable browser"
        );
        assert!(
            !rt.state.phase.active(),
            "keyboard/direct start uses the same guard"
        );
        assert_eq!(rt.state.pages.len(), before);
    }

    #[test]
    fn search_filters_sort_and_exports_share_one_visible_order() {
        let mut state = init();
        load_sample(&mut state);
        switch_tab(&mut state, Tab::Titles);
        state.view_mut().query.replace_text("CALM");
        refresh_visible_forced(&mut state);
        assert!(!state.visible.is_empty());
        assert!(state.visible.iter().all(|index| {
            page_search_text(&state.pages[*index]).contains("calm")
                || issue_for(Tab::Titles, &state.pages[*index], &state.audit)
                    .to_lowercase()
                    .contains("calm")
        }));

        // Unicode case-insensitive matching uses the cached lowercase facts.
        state.pages[0].title = "Éclair guide".into();
        state.search_index = state.pages.iter().map(page_search_text).collect();
        state.view_mut().query.replace_text("éclair");
        refresh_visible_forced(&mut state);
        assert_eq!(state.visible.len(), 1);
        assert_eq!(state.pages[state.visible[0]].url, "https://example.com/");

        state.view_mut().query.replace_text("calm");
        state.view_mut().filter = CheckFilter::Findings;
        state.view_mut().sort = ("url".into(), SortDir::Descending);
        sort_pages(&mut state);
        assert!(state.visible.iter().all(|index| page_has_finding(
            Tab::Titles,
            &state.pages[*index],
            &state.audit
        )));
        let urls = visible_ids(&state);
        let mut expected = urls.clone();
        expected.sort_by(|a, b| b.cmp(a));
        assert_eq!(urls, expected, "the visible order is the sorted order");
        let exported: Vec<String> = state
            .visible
            .iter()
            .map(|index| export_row(Tab::Titles, &state.pages[*index], &state.audit)[0].clone())
            .collect();
        assert_eq!(exported, urls, "CSV and Copy use the same rows");

        // New streamed rows join the visible set without rebuilding static facts.
        state.phase = RunPhase::Crawling;
        let mut page = state.pages[0].clone();
        page.url = "https://example.com/streamed".into();
        page.title = "A streamed CALM page".into();
        state.search_index.push(page_search_text(&page));
        Arc::make_mut(&mut state.audit).push(&page);
        state.pages.push(page);
        refresh_visible(&mut state);
        assert!(visible_ids(&state).contains(&"https://example.com/streamed".into()));
    }

    #[test]
    fn zero_matches_and_zero_findings_offer_recovery_not_health_claims() {
        let mut state = init();
        load_sample(&mut state);
        switch_tab(&mut state, Tab::Titles);
        state.view_mut().query.replace_text("no-such-result");
        refresh_visible_forced(&mut state);
        assert!(state.visible.is_empty());
        let mut rt = test_runtime(state);
        rt.frame(0.016);
        assert!(rt.find("clear-search").is_some());
        assert!(rt.find("empty-title").is_some());

        rt.state.view_mut().query.replace_text("");
        rt.state.view_mut().filter = CheckFilter::Findings;
        refresh_visible_forced(&mut rt.state);
        rt.frame(0.016);
        if rt.state.visible.is_empty() {
            assert!(rt.find("clear-filter").is_some());
        }
    }

    #[test]
    fn selection_survives_sort_and_filter_changes_and_stays_in_the_visible_set() {
        let mut state = init();
        load_sample(&mut state);
        switch_tab(&mut state, Tab::Titles);
        select_scene_url(&mut state, "https://example.com/pricing");
        let pages_before: Vec<String> = state.pages.iter().map(|page| page.url.clone()).collect();
        state.view_mut().sort = ("url".into(), SortDir::Descending);
        sort_pages(&mut state);
        assert_eq!(
            pages_before,
            state
                .pages
                .iter()
                .map(|page| page.url.clone())
                .collect::<Vec<_>>(),
            "sorting does not permute the underlying page store"
        );
        assert_eq!(
            state.table.cursor(),
            Some("https://example.com/pricing"),
            "a still-visible selection survives sorting"
        );
        state.view_mut().query.replace_text("example.com/blog/calm");
        refresh_visible_forced(&mut state);
        assert_ne!(state.table.cursor(), Some("https://example.com/pricing"));
        assert_eq!(
            state.table.cursor(),
            visible_id(&state, 0).as_deref(),
            "a hidden selection moves to the first visible row"
        );
        assert_eq!(
            state.view().selected.as_deref(),
            state.table.cursor(),
            "the stored selection agrees with the table"
        );
    }

    #[test]
    fn sitemap_files_keep_file_selection_and_never_select_a_page() {
        let mut state = init();
        load_sample(&mut state);
        switch_tab(&mut state, Tab::Sitemaps);
        state.sitemap_view = SitemapView::Files;
        let file = state
            .sitemap
            .files
            .first()
            .map(|file| file.url.clone())
            .expect("sample sitemap file");
        state.view_mut().selected = Some(file.clone());
        sort_sitemap(&mut state);
        assert_eq!(state.table.cursor(), Some(file.as_str()));
        let before = state.table.cursor().map(str::to_string);
        let (tx, rx) = mpsc::channel();
        tx.send(CrawlEvent::Done(
            "done".into(),
            Box::new(calmtoad::sitemap::sample_report()),
            CrawlOutcome::Completed,
        ))
        .unwrap();
        state.job = Some(CrawlJob {
            rx,
            cancel: Arc::new(AtomicBool::new(false)),
            stopping: false,
        });
        poll_crawl(&mut state);
        assert_eq!(state.phase, RunPhase::Completed);
        assert_eq!(state.table.cursor().map(str::to_string), before);
        assert!(
            state
                .sitemap
                .files
                .iter()
                .any(|file| Some(file.url.as_str()) == state.table.cursor())
        );
    }

    #[test]
    fn each_view_keeps_its_own_query_filter_sort_and_selection() {
        let mut state = init();
        load_sample(&mut state);
        switch_tab(&mut state, Tab::Titles);
        state.view_mut().query.replace_text("calm");
        state.view_mut().filter = CheckFilter::Findings;
        state.view_mut().sort = ("url".into(), SortDir::Descending);
        sort_pages(&mut state);
        let titles_visible = state.visible.clone();
        let titles_selected = state.view().selected.clone();
        assert!(titles_visible.is_empty(), "the sample has no calm finding");
        assert!(titles_selected.is_none());

        switch_tab(&mut state, Tab::Meta);
        assert!(state.view().query.text.is_empty());
        assert_eq!(state.view().filter, CheckFilter::All);
        state.view_mut().query.replace_text("description");
        refresh_visible_forced(&mut state);

        switch_tab(&mut state, Tab::Titles);
        assert_eq!(state.view().query.text, "calm");
        assert_eq!(state.view().filter, CheckFilter::Findings);
        assert_eq!(state.view().sort, ("url".into(), SortDir::Descending));
        assert_eq!(state.visible, titles_visible);
        assert_eq!(
            state.view().selected,
            titles_selected,
            "the view's selection is restored"
        );

        switch_tab(&mut state, Tab::Sitemaps);
        state.sitemap_view = SitemapView::Urls;
        state.view_mut().query.replace_text("pricing");
        refresh_sitemap_visible_inner(&mut state, true);
        let urls_visible = state.sitemap_visible.clone();
        state.sitemap_view = SitemapView::Files;
        sort_sitemap(&mut state);
        assert!(state.view().query.text.is_empty());
        state.view_mut().filter = CheckFilter::Findings;
        refresh_sitemap_visible_inner(&mut state, true);
        state.sitemap_view = SitemapView::Urls;
        sort_sitemap(&mut state);
        assert_eq!(state.view().query.text, "pricing");
        assert_eq!(state.sitemap_visible, urls_visible);

        // A new run clears transient result searches and selections in every view.
        state.view_mut().query.replace_text("pricing");
        state.view_mut().filter = CheckFilter::Findings;
        reset_view_searches(&mut state);
        assert!(state.views.iter().all(|view| view.query.text.is_empty()));
        assert!(
            state
                .views
                .iter()
                .all(|view| view.filter == CheckFilter::All && view.selected.is_none())
        );
        switch_tab(&mut state, Tab::Titles);
        assert_eq!(
            state.view().sort,
            ("url".into(), SortDir::Descending),
            "intentional sort choices are not transient"
        );
    }

    #[test]
    fn copy_visible_urls_matches_the_visible_order_and_scope() {
        let mut state = init();
        load_sample(&mut state);
        switch_tab(&mut state, Tab::Titles);
        state.view_mut().filter = CheckFilter::Findings;
        state.view_mut().sort = ("url".into(), SortDir::Ascending);
        sort_pages(&mut state);
        let expected = visible_ids(&state);
        assert!(!expected.is_empty());
        let clipboard = rune::clipboard::memory();
        let mut rt = test_runtime(state);
        rt.use_clipboard(&clipboard);
        rt.frame(0.016);
        let (x, y) = rt.find("copy-urls").expect("copy visible URLs");
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        rt.frame(0.016);
        let copied = clipboard
            .text()
            .map(|text| text.to_string())
            .unwrap_or_default();
        assert_eq!(copied.lines().collect::<Vec<_>>(), expected);
        assert!(
            rt.state
                .action_notice
                .as_deref()
                .is_some_and(|notice| notice.contains(&expected.len().to_string()))
        );
    }

    #[test]
    fn sitemap_search_filter_and_exports_share_each_view_order() {
        let mut state = init();
        load_sample(&mut state);
        switch_tab(&mut state, Tab::Sitemaps);
        state.view_mut().query.replace_text("example");
        state.view_mut().filter = CheckFilter::Findings;
        state.view_mut().sort = ("url".into(), SortDir::Ascending);
        sort_sitemap(&mut state);
        let urls = visible_ids(&state);
        let rows: Vec<String> = state
            .sitemap_visible
            .iter()
            .map(|index| sitemap_url_row(&state.sitemap.urls[*index])[0].clone())
            .collect();
        assert_eq!(urls, rows, "sitemap URLs export the visible order");

        state.sitemap_view = SitemapView::Files;
        state.view_mut().query.replace_text("sitemap");
        state.view_mut().filter = CheckFilter::Findings;
        sort_sitemap(&mut state);
        let files = visible_ids(&state);
        let file_rows: Vec<String> = state
            .sitemap_file_visible
            .iter()
            .map(|index| sitemap_file_row(&state.sitemap.files[*index])[0].clone())
            .collect();
        assert_eq!(files, file_rows, "sitemap files export the visible order");

        // A query that matches nothing is an empty view, not an empty dataset.
        state.view_mut().query.replace_text("no-such-sitemap");
        refresh_sitemap_visible_inner(&mut state, true);
        assert!(visible_ids(&state).is_empty());
        assert!(!state.sitemap.files.is_empty());
    }

    #[test]
    fn crawl_completion_preserves_a_still_visible_selection() {
        let mut state = init();
        load_sample(&mut state);
        switch_tab(&mut state, Tab::Titles);
        select_scene_url(&mut state, "https://example.com/pricing");
        let selected = state.view().selected.clone();
        let (tx, rx) = mpsc::channel();
        tx.send(CrawlEvent::Done(
            "completed".into(),
            Box::new(calmtoad::sitemap::sample_report()),
            CrawlOutcome::Completed,
        ))
        .unwrap();
        state.job = Some(CrawlJob {
            rx,
            cancel: Arc::new(AtomicBool::new(false)),
            stopping: false,
        });
        poll_crawl(&mut state);
        assert_eq!(state.phase, RunPhase::Completed);
        assert_eq!(state.view().selected, selected);
        assert_eq!(
            state.table.cursor(),
            selected.as_deref(),
            "completion does not jump to the first page"
        );
    }

    /// Open a per-check table the way Issues and Overview do; those tables have no strip button.
    fn open_check_tab(rt: &mut Runtime<State>, tab: Tab) {
        assert!(check_table_tab(tab));
        select_tab(&mut rt.state, tab);
        // State changed outside an input event, so ask the runtime to re-run the view.
        rt.invalidate();
        rt.frame(0.016);
        // The breadcrumb row shifts the table down; settle before the next click lands.
        rt.frame(0.5);
    }

    /// Depth and Use sitemap URLs live behind the Options disclosure.
    fn open_crawl_options(rt: &mut Runtime<State>) {
        if !rt.state.crawl_options_open {
            click_key(rt, "sitemap-options");
            rt.frame(0.5);
        }
    }

    fn click_key(rt: &mut Runtime<State>, key: &str) {
        let (x, y) = rt.find(key).unwrap_or_else(|| panic!("missing {key}"));
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        rt.frame(0.016);
    }

    #[test]
    fn sitemap_header_clicks_and_streamed_rows_keep_each_view_order() {
        let mut state = init();
        load_sample(&mut state);
        switch_tab(&mut state, Tab::Sitemaps);
        let mut rt = test_runtime(state);
        rt.frame(0.016);

        click_key(&mut rt, "header/status");
        assert_eq!(rt.state.view().sort, ("status".into(), SortDir::Ascending));
        assert_eq!(rt.state.table.sort(), Some(("status", SortDir::Ascending)));
        click_key(&mut rt, "header/status");
        assert_eq!(rt.state.view().sort, ("status".into(), SortDir::Descending));
        let before = visible_ids(&rt.state);
        rt.state.phase = RunPhase::Crawling;
        rt.state.crawl_started = Some(Instant::now());
        let (tx, rx) = mpsc::channel();
        rt.state.job = Some(CrawlJob {
            rx,
            cancel: Arc::new(AtomicBool::new(false)),
            stopping: false,
        });
        let mut entry = rt.state.sitemap.urls[0].clone();
        entry.url = "https://example.com/sitemap-streamed".into();
        entry.issue = "streamed".into();
        let _ = tx.send(CrawlEvent::SitemapUrl(entry.clone()));
        poll_crawl(&mut rt.state);
        assert_eq!(
            visible_ids(&rt.state)[..before.len()],
            before[..],
            "a streamed sitemap URL does not reorder existing rows"
        );

        click_key(&mut rt, "sitemap-files");
        assert_eq!(rt.state.sitemap_view, SitemapView::Files);
        click_key(&mut rt, "header/state");
        assert_eq!(rt.state.view().sort, ("state".into(), SortDir::Ascending));
        let before = visible_ids(&rt.state);
        let mut file = rt.state.sitemap.files[0].clone();
        file.url = "https://example.com/sitemap-streamed.xml".into();
        file.state = FileState::Ok;
        let _ = tx.send(CrawlEvent::SitemapFile(file));
        poll_crawl(&mut rt.state);
        assert_eq!(
            visible_ids(&rt.state)[..before.len()],
            before[..],
            "a streamed sitemap file does not reorder existing rows"
        );

        let _ = tx.send(CrawlEvent::Done(
            "completed".into(),
            Box::new(calmtoad::sitemap::sample_report()),
            CrawlOutcome::Completed,
        ));
        poll_crawl(&mut rt.state);
        assert_eq!(rt.state.phase, RunPhase::Completed);
        assert!(
            rt.state
                .sitemap
                .files
                .iter()
                .any(|file| Some(file.url.as_str()) == rt.state.table.cursor())
        );
    }
    #[test]
    fn header_clicks_set_the_effective_sort_and_keep_streamed_order_stable() {
        let mut state = init();
        load_sample(&mut state);
        switch_tab(&mut state, Tab::Titles);
        let mut rt = test_runtime(state);
        rt.frame(0.016);

        // Numeric column: both click directions reach the view model and the visible order.
        click_key(&mut rt, "header/len");
        assert_eq!(rt.state.table.sort(), Some(("len", SortDir::Ascending)));
        assert_eq!(rt.state.view().sort, ("len".into(), SortDir::Ascending));
        let lengths: Vec<usize> = rt
            .state
            .visible
            .iter()
            .map(|index| rt.state.pages[*index].title.chars().count())
            .collect();
        assert!(lengths.windows(2).all(|pair| pair[0] <= pair[1]));
        click_key(&mut rt, "header/len");
        assert_eq!(rt.state.table.sort(), Some(("len", SortDir::Descending)));
        assert_eq!(rt.state.view().sort, ("len".into(), SortDir::Descending));
        let changed_order = visible_ids(&rt.state);
        let exported_order: Vec<String> = rt
            .state
            .visible
            .iter()
            .map(|index| {
                export_row(Tab::Titles, &rt.state.pages[*index], &rt.state.audit)[0].clone()
            })
            .collect();
        assert_eq!(
            exported_order, changed_order,
            "CSV follows the header-clicked order"
        );

        // URL and issue headers use the same seam.
        click_key(&mut rt, "header/url");
        assert_eq!(rt.state.view().sort, ("url".into(), SortDir::Ascending));
        assert_eq!(rt.state.table.sort(), Some(("url", SortDir::Ascending)));
        click_key(&mut rt, "header/issue");
        assert_eq!(rt.state.view().sort, ("issue".into(), SortDir::Ascending));

        // Per-view restoration: Titles keeps its column when another tab changes its own.
        click_key(&mut rt, "header/len");
        let expected_titles_sort = rt.state.view().sort.clone();
        let titles_rows = visible_ids(&rt.state);
        open_check_tab(&mut rt, Tab::Meta);
        click_key(&mut rt, "header/issue");
        assert_eq!(rt.state.view().sort, ("issue".into(), SortDir::Descending));
        open_check_tab(&mut rt, Tab::Titles);
        assert_eq!(rt.state.view().sort, expected_titles_sort);
        assert_eq!(
            rt.state.table.sort(),
            Some((expected_titles_sort.0.as_str(), expected_titles_sort.1))
        );
        assert_eq!(visible_ids(&rt.state), titles_rows);
        // Make the chosen direction descending before observing streamed arrivals.
        click_key(&mut rt, "header/len");
        assert_eq!(rt.state.view().sort, ("len".into(), SortDir::Descending));

        // Streaming bursts append without resetting the existing order.
        rt.state.phase = RunPhase::Crawling;
        rt.state.crawl_started = Some(Instant::now());
        let (tx, rx) = mpsc::channel();
        rt.state.job = Some(CrawlJob {
            rx,
            cancel: Arc::new(AtomicBool::new(false)),
            stopping: false,
        });
        let before = visible_ids(&rt.state);
        let mut page = rt.state.pages[0].clone();
        page.url = "https://example.com/zz-streamed".into();
        page.title = "A streamed title".into();
        let _ = tx.send(CrawlEvent::Page(Box::new(page.clone())));
        poll_crawl(&mut rt.state);
        assert_eq!(
            visible_ids(&rt.state)[..before.len()],
            before[..],
            "the first burst does not reorder existing rows"
        );
        let after_first = visible_ids(&rt.state);
        let mut second = page.clone();
        second.url = "https://example.com/zz-streamed-1".into();
        let _ = tx.send(CrawlEvent::Page(Box::new(second)));
        poll_crawl(&mut rt.state);
        assert_eq!(
            visible_ids(&rt.state)[..after_first.len()],
            after_first[..],
            "a later burst keeps earlier order"
        );

        // A real filter click deliberately re-sorts, then keeps that order while streaming.
        click_key(&mut rt, "filter-findings");
        let filtered = visible_ids(&rt.state);
        let mut page = rt.state.pages[0].clone();
        page.url = "https://example.com/zz-streamed-2".into();
        page.title = "Another streamed title".into();
        let _ = tx.send(CrawlEvent::Page(Box::new(page)));
        poll_crawl(&mut rt.state);
        assert_eq!(
            visible_ids(&rt.state)[..filtered.len()],
            filtered[..],
            "a new event does not undo the clicked filter order"
        );

        // Completion applies the chosen order across every row and preserves selection.
        let selected = rt.state.view().selected.clone();
        let _ = tx.send(CrawlEvent::Done(
            "completed".into(),
            Box::new(calmtoad::sitemap::sample_report()),
            CrawlOutcome::Completed,
        ));
        poll_crawl(&mut rt.state);
        assert_eq!(rt.state.phase, RunPhase::Completed);
        assert_eq!(rt.state.view().selected, selected);
        let lengths: Vec<usize> = rt
            .state
            .visible
            .iter()
            .map(|index| rt.state.pages[*index].title.chars().count())
            .collect();
        assert!(lengths.windows(2).all(|pair| pair[0] >= pair[1]));
    }

    #[test]
    fn confirmed_findings_survive_an_incomplete_capture() {
        let mut state = init();
        load_browser_sample(&mut state);
        let private = state
            .pages
            .iter_mut()
            .find(|page| page.url == "https://example.com/private")
            .expect("noindex sample");
        recapture(private, RenderState::TimedOut);
        assert!(page_incomplete(private));
        assert_eq!(private.indexability.label, Label::Noindex);
        assert!(page_has_finding(Tab::Internal, private, &state.audit));

        let mut rt = test_runtime(state);
        rt.frame(0.016);
        click_key(&mut rt, "filter-findings");
        assert!(rt.find("https://example.com/private").is_some());

        let promo = rt
            .state
            .pages
            .iter_mut()
            .find(|page| page.url == "https://example.com/promo")
            .expect("404 sample");
        recapture(promo, RenderState::TimedOut);
        assert!(page_incomplete(promo));
        assert!(page_has_finding(Tab::Response, promo, &rt.state.audit));

        let home = rt
            .state
            .pages
            .iter_mut()
            .find(|page| page.url == "https://example.com/")
            .expect("home sample");
        recapture(home, RenderState::TimedOut);
        assert!(page_incomplete(home));
        assert!(page_has_finding(Tab::Links, home, &rt.state.audit));

        let report = crawl::indexability_sample_pages()
            .into_iter()
            .find(|page| page.url == "https://example.com/report-2026.pdf")
            .expect("non-HTML sample");
        assert!(!page_incomplete(&report));
        assert!(
            !page_has_finding(Tab::Internal, &report, &Audit::default()),
            "a successful non-HTML page is context, not a finding"
        );

        let report = calmtoad::sitemap::sample_report();
        let blocked = report
            .urls
            .iter()
            .find(|entry| entry.state == UrlState::Blocked)
            .expect("blocked sitemap URL");
        assert!(sitemap_url_has_finding(blocked));
        let skipped = report
            .urls
            .iter()
            .find(|entry| entry.state == UrlState::Skipped)
            .expect("skipped sitemap URL");
        assert!(sitemap_url_has_finding(skipped));
        let mut pending = blocked.clone();
        pending.state = UrlState::Pending;
        pending.issue.clear();
        assert!(!sitemap_url_has_finding(&pending));
    }

    #[test]
    fn internal_csv_does_not_invent_word_counts_for_unknown_captures() {
        let mut state = init();
        load_browser_sample(&mut state);
        let nofollow = state
            .pages
            .iter()
            .find(|page| page.url == "https://example.com/nofollow")
            .expect("incomplete browser page");
        assert!(
            nofollow.words > 0,
            "the fixture retains a partial observation"
        );
        let row = export_row(Tab::Internal, nofollow, &state.audit);
        assert_eq!(
            row[4], "—",
            "a partial word count is not exported as measured"
        );

        let report = crawl::indexability_sample_pages()
            .into_iter()
            .find(|page| page.url == "https://example.com/report-2026.pdf")
            .expect("non-HTML page");
        assert_eq!(
            export_row(Tab::Internal, &report, &Audit::default())[4],
            "—"
        );

        let mut known_zero = state
            .pages
            .iter()
            .find(|page| page.url == "https://example.com/")
            .expect("auditable page")
            .clone();
        known_zero.words = 0;
        assert_eq!(
            export_row(Tab::Internal, &known_zero, &state.audit)[4],
            "0",
            "an observed zero is distinguishable from unknown"
        );
    }

    #[test]
    fn run_panel_exposes_reconciled_coverage_without_hover() {
        let mut state = init();
        load_sample(&mut state);
        state.view_mut().filter = CheckFilter::Findings;
        let coverage = sitemap_coverage_line(&state);
        for needle in ["listed", "checked", "blocked", "skipped", "file errors"] {
            assert!(
                coverage.contains(needle),
                "coverage omits {needle}: {coverage}"
            );
        }
        let mut rt = test_runtime(state);
        rt.frame(0.016);
        click_key(&mut rt, "run-details");
        assert!(rt.state.run_details_open);
        assert!(rt.find("run-details-panel").is_some());

        rt.state.sitemap.discovery_done = false;
        rt.state.sitemap_discovering = true;
        rt.state.phase = RunPhase::Crawling;
        assert!(sitemap_coverage_line(&rt.state).contains("pending"));
        rt.state.sitemap_discovering = false;
        rt.state.phase = RunPhase::Stopped;
        assert!(sitemap_coverage_line(&rt.state).contains("stopped"));
        let before = sitemap_coverage_line(&rt.state);
        rt.state.use_sitemaps = false;
        assert_eq!(
            sitemap_coverage_line(&rt.state),
            before,
            "the next-run checkbox does not rewrite completed coverage"
        );
        if let Some(run) = rt.state.run.as_mut() {
            run.sitemaps = false;
        }
        assert!(sitemap_coverage_line(&rt.state).contains("off"));
    }

    #[test]
    fn deferred_counts_are_woken_and_reported_as_a_visible_change() {
        let mut state = init();
        load_sample(&mut state);
        state.phase = RunPhase::Crawling;
        state.counts_at = Some(Instant::now());
        state.counts_dirty = true; // force the next refresh into the throttle window
        let (tx, rx) = mpsc::channel();
        state.job = Some(CrawlJob {
            rx,
            cancel: Arc::new(AtomicBool::new(false)),
            stopping: false,
        });
        let mut page = state.pages[0].clone();
        page.url = "https://example.com/counts-deferred".into();
        let _ = tx.send(CrawlEvent::Page(Box::new(page)));
        let before = state.counts.pages;
        let changed = poll_crawl(&mut state);
        assert!(
            changed,
            "a deferred count refresh still requests a redraw/wake"
        );
        assert!(state.counts_deferred);
        assert_eq!(
            state.counts.pages, before,
            "the cached count is not rebuilt yet"
        );
        let wait = deferred_counts_wait(&state).expect("a deferred wake time");
        assert!(wait <= Duration::from_millis(100));

        std::thread::sleep(Duration::from_millis(105));
        let changed = poll_crawl(&mut state);
        assert!(changed, "the woken poll reports the count change");
        assert!(!state.counts_deferred);
        assert_eq!(state.counts.pages, before + 1);
    }

    #[test]
    fn inspector_relations_reuse_indices_and_refresh_after_streaming_and_replacement() {
        let template = crawl::sample_pages()[0].clone();
        let mut hub = template.clone();
        hub.url = "https://example.com/hub".into();
        hub.links = Arc::new(vec![
            "https://example.com/healthy".into(),
            "https://example.com/late".into(),
            "https://example.com/healthy".into(),
        ]);
        let mut healthy = template.clone();
        healthy.url = hub.links[0].clone();
        Arc::make_mut(&mut healthy.links).clear();
        let mut state = init();
        set_pages(
            &mut state,
            vec![hub.clone(), healthy.clone()],
            "fixture".into(),
        );
        let original = relation_copy(&state, &hub.url, RelationCopy::Outgoing);
        assert_eq!(
            original.lines().collect::<Vec<_>>(),
            vec![healthy.url.as_str(), "https://example.com/late"]
        );
        let builds = state.inspector_relations.borrow().builds;
        for _ in 0..5 {
            state.relation_pages.outbound += 1;
            assert_eq!(
                relation_copy(&state, &hub.url, RelationCopy::Outgoing),
                original
            );
        }
        assert_eq!(
            state.inspector_relations.borrow().builds,
            builds,
            "paging/repaint reuse relation indices"
        );
        let mut late = template.clone();
        late.url = hub.links[1].clone();
        late.status = 404;
        Arc::make_mut(&mut late.links).clear();
        let mut source = template;
        source.url = "https://example.com/source".into();
        source.links = Arc::new(vec![hub.url.clone(), hub.url.clone()]);
        let (tx, rx) = mpsc::channel();
        tx.send(CrawlEvent::Page(Box::new(late))).unwrap();
        tx.send(CrawlEvent::Page(Box::new(source.clone()))).unwrap();
        state.phase = RunPhase::Crawling;
        state.job = Some(CrawlJob {
            rx,
            cancel: Arc::new(AtomicBool::new(false)),
            stopping: false,
        });
        assert!(poll_crawl(&mut state));
        assert_eq!(
            relation_copy(&state, &hub.url, RelationCopy::Outgoing)
                .lines()
                .collect::<Vec<_>>(),
            vec!["https://example.com/late", healthy.url.as_str()]
        );
        assert_eq!(
            relation_copy(&state, &hub.url, RelationCopy::Incoming),
            source.url,
            "repeated links list one incoming source"
        );
        let mut replacement = state.pages.clone();
        replacement[3].url = "https://example.com/replaced-source".into();
        set_pages(&mut state, replacement, "replacement".into());
        assert_eq!(
            relation_copy(&state, &hub.url, RelationCopy::Incoming),
            "https://example.com/replaced-source"
        );
        assert!(
            page_by_url(&state, &source.url).is_none(),
            "same-length replacement invalidates URL indices"
        );
    }

    #[test]
    fn related_inspection_and_row_navigation_reset_relation_windows() {
        let mut long = crawl::sample_pages()[0].clone();
        long.url = "https://example.com/a-long".into();
        long.h1s = (0..1000).map(|index| format!("Heading {index}")).collect();
        let mut short = long.clone();
        short.url = "https://example.com/b-short".into();
        short.h1s.truncate(50);
        let mut state = init();
        set_pages(
            &mut state,
            vec![long.clone(), short.clone()],
            "fixture".into(),
        );
        switch_tab(&mut state, Tab::H1);
        assert!(inspect_url_state(&mut state, &long.url));
        state.relation_pages.h1 = 39;
        let mut rt = test_runtime(state);
        rt.frame(0.016);
        assert!(rt.find("h1-item-999").is_some());
        click_key(&mut rt, "detail-next");
        assert_eq!(rt.state.table.cursor(), Some(short.url.as_str()));
        assert_eq!(rt.state.relation_pages.h1, 0);
        assert!(rt.find("h1-item-0").is_some());
        rt.state.relation_pages.h1 = 1;
        assert!(inspect_url_state(&mut rt.state, &long.url));
        assert_eq!(
            rt.state.relation_pages.h1, 0,
            "Inspect uses the same identity reset"
        );
        rt.state.relation_pages.h1 = 39;
        let mut replacement = long.clone();
        replacement.h1s.truncate(50);
        set_pages(
            &mut rt.state,
            vec![replacement],
            "new dataset, same URL".into(),
        );
        rt.frame(0.032);
        assert_eq!(
            rt.state.relation_pages.h1, 0,
            "a new dataset resets paging even for the same selected URL"
        );
        assert!(rt.find("h1-item-0").is_some());
        assert_eq!(relation_window(usize::MAX, 50), (25, 50));
        assert_eq!(relation_window(39, 0), (0, 0));
    }

    #[test]
    fn outgoing_relations_page_beyond_bounded_rows_and_keep_broken_first() {
        let template = crawl::sample_pages()
            .into_iter()
            .find(|page| page.url == "https://example.com/")
            .expect("template");
        let hub_url = "https://example.com/outbound-hub".to_string();
        let broken_url = "https://example.com/broken-outbound".to_string();
        let mut hub = template.clone();
        hub.url = hub_url.clone();
        hub.title = "Outbound hub title that is long enough".into();
        hub.links = Arc::new(
            (0..50)
                .map(|index| format!("https://example.com/target-{index}"))
                .collect::<Vec<_>>(),
        );
        Arc::make_mut(&mut hub.links).push(broken_url.clone());
        let mut pages = vec![hub];
        for index in 0..50 {
            let mut target = template.clone();
            target.url = format!("https://example.com/target-{index}");
            Arc::make_mut(&mut target.links).clear();
            pages.push(target);
        }
        let mut broken = template.clone();
        broken.url = broken_url.clone();
        broken.status = 404;
        Arc::make_mut(&mut broken.links).clear();
        pages.push(broken);

        let mut state = init();
        let message = format!("{} pages", pages.len());
        set_pages(&mut state, pages, message);
        switch_tab(&mut state, Tab::Links);
        select_scene_url(&mut state, &hub_url);
        state.details_open = true;
        let mut rt = test_runtime(state);
        rt.frame(0.016);
        assert!(rt.find("incoming-label").is_none());
        assert!(rt.find("outbound-inspect-0").is_some());
        assert!(rt.find("outbound-inspect-30").is_none());
        assert!(inspect_url_state(&mut rt.state, &broken_url));
        assert_eq!(rt.state.table.cursor(), Some(broken_url.as_str()));

        select_scene_url(&mut rt.state, &hub_url);
        rt.frame(0.016);
        click_key(&mut rt, "outbound-more");
        rt.frame(0.016);
        assert!(rt.find("outbound-inspect-30").is_some());
        assert!(
            rt.find("outbound-inspect-0").is_none(),
            "the broken-first previous window is unmounted"
        );
        assert!(rt.find("outbound-prev").is_some());
        assert!(inspect_url_state(
            &mut rt.state,
            "https://example.com/target-29"
        ));
        assert_eq!(
            rt.state.table.cursor(),
            Some("https://example.com/target-29")
        );
    }
    #[test]
    fn relation_lists_page_beyond_their_first_bounded_rows() {
        let template = crawl::sample_pages()
            .into_iter()
            .find(|page| page.status == 200 && page.url == "https://example.com/")
            .expect("template");
        let hub_url = "https://example.com/hub".to_string();
        let broken_url = "https://example.com/broken-target".to_string();
        let mut hub = template.clone();
        hub.url = hub_url.clone();
        hub.title = "Shared relation title".into();
        hub.h1s = (0..1000)
            .map(|index| format!("Hub heading {index}"))
            .collect();
        hub.links = Arc::new(
            (0..50)
                .map(|index| format!("https://example.com/source-{index}"))
                .collect::<Vec<_>>(),
        );
        Arc::make_mut(&mut hub.links).push(broken_url.clone());
        let mut pages = vec![hub];
        for index in 0..50 {
            let mut source = template.clone();
            source.url = format!("https://example.com/source-{index}");
            source.title = if index < 30 {
                "Shared relation title".into()
            } else {
                format!("Source title {index}")
            };
            source.h1s = vec![format!("Source heading {index}")];
            source.links = Arc::new(vec![hub_url.clone()]);
            pages.push(source);
        }
        let mut broken = template.clone();
        broken.url = broken_url.clone();
        broken.status = 404;
        pages.push(broken);

        let mut state = init();
        let message = format!("{} pages", pages.len());
        set_pages(&mut state, pages, message);
        switch_tab(&mut state, Tab::H1);
        select_scene_url(&mut state, &hub_url);
        state.details_open = true;
        let mut rt = test_runtime(state);
        rt.frame(0.016);
        assert!(rt.find("h1-item-24").is_some());
        assert!(rt.find("h1-item-25").is_none());
        let mut clicks = 0;
        while rt.find("h1-more").is_some() && clicks < 50 {
            click_key(&mut rt, "h1-more");
            clicks += 1;
        }
        rt.frame(0.016);

        assert!(
            rt.find("h1-item-999").is_some(),
            "the 1,000th H1 is reachable"
        );
        assert!(
            rt.find("h1-item-0").is_none(),
            "earlier H1 rows are no longer mounted"
        );
        assert!(rt.find("h1-prev").is_some());
        assert!(rt.find("h1-copy-all").is_some());

        click_key(&mut rt, "tab-links");
        select_scene_url(&mut rt.state, &hub_url);
        rt.frame(0.016);
        assert!(rt.find("inbound-inspect-24").is_some());
        click_key(&mut rt, "inbound-more");
        rt.frame(0.016);
        assert!(rt.find("inbound-inspect-30").is_some());
        assert!(
            rt.find("inbound-inspect-0").is_none(),
            "the previous inbound window is unmounted"
        );
        assert!(rt.find("inbound-prev").is_some());
        assert!(inspect_url_state(
            &mut rt.state,
            "https://example.com/source-30"
        ));
        assert_eq!(
            rt.state.table.cursor(),
            Some("https://example.com/source-30")
        );

        open_check_tab(&mut rt, Tab::Titles);
        select_scene_url(&mut rt.state, &hub_url);
        rt.frame(0.016);
        assert!(rt.find("peers-more").is_some());
        assert!(rt.find("peer-25").is_none());
        click_key(&mut rt, "peers-more");
        rt.frame(0.016);
        assert!(rt.find("peer-25").is_some());
        assert!(
            rt.find("peer-0").is_none(),
            "the previous peer window is unmounted"
        );
        assert!(rt.find("peers-prev").is_some());
        assert!(inspect_url_state(
            &mut rt.state,
            "https://example.com/source-25"
        ));
        assert_eq!(
            rt.state.table.cursor(),
            Some("https://example.com/source-25")
        );
    }

    #[test]
    fn skipped_sitemap_files_are_findings_in_the_files_view() {
        let mut state = init();
        load_sample(&mut state);
        switch_tab(&mut state, Tab::Sitemaps);
        state.sitemap_view = SitemapView::Files;
        let (column, dir) = state.view().sort.clone();
        state.table.set_sort(column, dir);
        sort_sitemap(&mut state);
        let mut rt = test_runtime(state);
        rt.frame(0.016);
        click_key(&mut rt, "filter-findings");
        assert!(rt.state.view().filter == CheckFilter::Findings);
        assert!(rt.state.view_counts.findings >= 1);
        let skipped = rt
            .state
            .sitemap
            .files
            .iter()
            .find(|file| file.state == FileState::Skipped)
            .expect("skipped sitemap file");
        assert!(sitemap_file_has_finding(skipped));
        assert!(
            rt.find(&skipped.url).is_some(),
            "the skipped file is visible"
        );
        assert!(
            rt.state
                .sitemap_file_visible
                .iter()
                .all(|index| sitemap_file_has_finding(&rt.state.sitemap.files[*index]))
        );
        let rows: Vec<String> = rt
            .state
            .sitemap_file_visible
            .iter()
            .map(|index| sitemap_file_row(&rt.state.sitemap.files[*index])[0].clone())
            .collect();
        assert_eq!(rows, visible_ids(&rt.state));
        let clipboard = rune::clipboard::memory();
        rt.use_clipboard(&clipboard);
        click_key(&mut rt, "copy-urls");
        let copied = clipboard
            .text()
            .map(|text| text.to_string())
            .unwrap_or_default();
        assert_eq!(copied.lines().collect::<Vec<_>>(), rows);
    }

    #[test]
    fn completed_run_reporting_ignores_next_run_controls_and_validation_notices() {
        let mut state = init();
        load_sample(&mut state);
        let coverage = sitemap_coverage_line(&state);
        let summary = sitemap_summary(&state);
        let reason = run_report_reason(&state);
        let pages = state.pages.len();
        assert!(coverage.contains("listed"));
        assert!(!summary.contains("off"));

        switch_tab(&mut state, Tab::Sitemaps);
        state.sitemap_view = SitemapView::Files;
        let (column, dir) = state.view().sort.clone();
        state.table.set_sort(column, dir);
        sort_sitemap(&mut state);
        let mut rt = test_runtime(state);
        rt.frame(0.016);
        // A next-run control change never rewrites the completed run's coverage.
        open_crawl_options(&mut rt);
        click_key(&mut rt, "use-sitemaps");
        assert!(!rt.state.use_sitemaps);
        assert_eq!(sitemap_coverage_line(&rt.state), coverage);
        assert!(!sitemap_summary(&rt.state).contains("off"));
        assert!(!sitemap_empty(&rt.state).0.contains("off"));

        // The Files noun belongs only to the active Sitemaps Files view.
        assert_eq!(run_view_noun(&rt.state), "files");
        open_check_tab(&mut rt, Tab::Titles);
        assert_eq!(rt.state.tab, Tab::Titles);
        assert_eq!(run_view_noun(&rt.state), "URLs");
        assert_eq!(run_report_reason(&rt.state), reason);

        // Rejecting the next-run setup keeps the old terminal reason and results intact.
        rt.state.url.replace_text("not a url");
        rt.state.pages_limit.replace_text("0");
        rt.state.depth_limit.replace_text("11");
        click_key(&mut rt, "crawl");
        assert!(rt.state.field_errors.any());
        assert_eq!(rt.state.pages.len(), pages);
        assert_eq!(rt.state.run_outcome.as_deref(), Some(reason.as_str()));
        assert_eq!(run_report_reason(&rt.state), reason);
        assert_eq!(sitemap_coverage_line(&rt.state), coverage);
        assert_eq!(rt.state.phase, RunPhase::Completed);

        rt.state.phase = RunPhase::Stopped;
        rt.state.run_outcome = Some("Stopped · 3 pages on example.com".into());
        rt.state.url.replace_text("still not a url");
        click_key(&mut rt, "crawl");
        assert_eq!(
            run_report_reason(&rt.state),
            "Stopped · 3 pages on example.com"
        );
    }

    #[test]
    fn sitemap_explanation_is_a_compact_disclosure_not_a_permanent_strip() {
        let mut state = init();
        load_sample(&mut state);
        let mut rt = test_runtime(state);
        rt.frame(0.016);
        assert!(rt.find("sitemap-options").is_some());
        assert!(
            rt.find("crawl-options-note").is_none(),
            "the explanation is available without a permanent strip"
        );
        click_key(&mut rt, "sitemap-options");
        rt.frame(0.5);
        assert!(rt.state.crawl_options_open);
        assert!(rt.find("crawl-options-note").is_some());
        click_key(&mut rt, "use-sitemaps");
        assert!(!rt.state.use_sitemaps);
        assert!(rt.find("crawl-options-note").is_some());
        click_key(&mut rt, "sitemap-options");
        assert!(!rt.state.crawl_options_open);
        assert!(rt.find("crawl-options-note").is_none());
    }

    #[test]
    fn sitemap_option_copy_and_retained_capture_provenance_are_explicit() {
        assert!(crawl_option_note_text(true).contains("same page limit"));
        assert!(crawl_option_note_text(false).contains("page links only"));
        let mut state = init();
        load_sample(&mut state);
        assert_eq!(run_capture_label(&state), "HTML");
        scene_browser_unavailable(&mut state);
        assert_eq!(
            run_capture_label(&state),
            "HTML",
            "next-run Browser setup does not relabel retained HTML results"
        );
        assert!(sitemap_summary(&state).contains("listed"));
        state.use_sitemaps = false;
        assert!(
            sitemap_summary(&state).contains("listed"),
            "the next-run checkbox does not erase saved sitemap coverage"
        );
        state.run.as_mut().unwrap().sitemaps = false;
        assert_eq!(
            sitemap_summary(&state),
            "Sitemap discovery was off for this crawl"
        );
    }
    #[test]
    fn sample_fixture_separates_known_findings_from_incomplete_checks() {
        let mut state = init();
        load_sample(&mut state);
        assert_eq!(state.view_counts.total, 9);
        assert_eq!(
            state.view_counts.incomplete, 0,
            "no sample page is incomplete"
        );
        assert!(
            state.view_counts.findings >= 3,
            "known indexability findings are counted: {:?}",
            state.view_counts
        );
        switch_tab(&mut state, Tab::Titles);
        assert_eq!(state.view_counts.incomplete, 0);
        assert_eq!(state.view_counts.findings, 3);
    }
    #[test]
    fn contextual_inspector_evidence_is_available_and_honest() {
        let mut state = init();
        load_sample(&mut state);
        let pages = state.pages.clone();
        let pricing = pages
            .iter()
            .find(|page| page.url == "https://example.com/pricing")
            .unwrap();
        assert!(
            !state
                .audit
                .title_duplicate_peers(&pages, pricing)
                .is_empty()
        );
        assert!(primary_issue(Tab::Titles, pricing, &state.audit).contains("Duplicate"));

        let launch = pages
            .iter()
            .find(|page| page.url == "https://example.com/guides/launch")
            .unwrap();
        assert_eq!(launch.h1s.len(), 2);
        assert_eq!(primary_issue(Tab::H1, launch, &state.audit), "Multiple");

        let redirect = pages
            .iter()
            .find(|page| page.url == "https://example.com/old-pricing")
            .unwrap();
        assert_eq!(
            state.audit.redirect_chain(redirect),
            vec!["https://example.com/pricing".to_string()]
        );

        let inbound = state.audit.inbound_sources(&pages, pricing);
        assert!(
            inbound
                .iter()
                .any(|page| page.url == "https://example.com/")
        );
        assert_eq!(pricing.links.len(), 0);

        let non_html = pages
            .iter()
            .find(|page| page.url == "https://example.com/api/health")
            .unwrap();
        assert!(primary_issue(Tab::Response, non_html, &state.audit).contains("500"));

        let canonical = pages
            .iter()
            .find(|page| page.url == "https://example.com/blog/notes")
            .unwrap();
        let target = canonical
            .indexability
            .first_valid_canonical()
            .expect("canonical target");
        assert!(pages.iter().any(|page| page.url == target));

        let mut browser = init();
        load_browser_sample(&mut browser);
        let incomplete = browser
            .pages
            .iter()
            .find(|page| page.url == "https://example.com/nofollow")
            .expect("incomplete browser fixture");
        assert!(page_incomplete(incomplete));
        assert!(
            primary_issue(Tab::Titles, incomplete, &browser.audit).contains("Capture incomplete")
        );
        assert!(matches!(
            row_issue(Tab::H1, incomplete, &browser.audit),
            RowIssue::Unclaimed
        ));

        let non_html = crawl::indexability_sample_pages()
            .into_iter()
            .find(|page| page.url == "https://example.com/report-2026.pdf")
            .expect("non-HTML sample");
        assert!(
            primary_issue(
                Tab::Titles,
                &non_html,
                &Audit::from_pages(std::slice::from_ref(&non_html))
            )
            .contains("Non-HTML")
        );
    }

    #[test]
    fn related_navigation_and_previous_next_follow_visible_rows() {
        let mut state = init();
        load_sample(&mut state);
        switch_tab(&mut state, Tab::Titles);
        select_scene_url(&mut state, "https://example.com/pricing");
        state.details_open = true;
        let mut rt = test_runtime(state);
        rt.frame(0.016);
        assert!(rt.find("detail-prev").is_some());
        assert!(rt.find("detail-next").is_some());
        assert!(rt.find("detail-close").is_some());
        assert!(rt.find("peer-0").is_some(), "duplicate peers are listed");
        let before = rt.state.table.cursor().map(str::to_string);
        let (x, y) = rt.find("peer-0").expect("peer inspect");
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        rt.frame(0.016);
        assert_ne!(rt.state.table.cursor().map(str::to_string), before);
        assert!(rt.state.details_open);
        assert_eq!(rt.state.view().selected.as_deref(), rt.state.table.cursor());

        // A related URL hidden by filters is revealed by clearing only those filters.
        rt.state.view_mut().filter = CheckFilter::Findings;
        rt.state.view_mut().query.replace_text("pricing");
        refresh_visible_forced(&mut rt.state);
        assert!(inspect_url_state(&mut rt.state, "https://example.com/"));
        assert_eq!(rt.state.view().filter, CheckFilter::All);
        assert!(rt.state.view().query.text.is_empty());
        assert_eq!(rt.state.table.cursor(), Some("https://example.com/"));
        assert_eq!(
            rt.state.view().selected.as_deref(),
            Some("https://example.com/"),
            "the inspector follows the related URL, not the first row"
        );
    }

    #[test]
    fn keyboard_help_does_not_hijack_typing_or_stop_work() {
        let mut state = init();
        load_sample(&mut state);
        switch_tab(&mut state, Tab::Titles);
        state.details_open = true;
        state.evidence_open = true;
        let mut rt = test_runtime(state);
        rt.frame(0.016);
        // Headless Runtime has no native menu, so exercise the same action the Escape key
        // equivalent invokes. The menu item is what reaches users while a table has focus.
        assert!(close_context_state(&mut rt.state));
        assert!(!rt.state.details_open, "closing details first");
        assert!(rt.state.evidence_open, "one close handles one layer");
        assert!(!rt.state.phase.active(), "closing never stops a crawl");
        assert!(close_context_state(&mut rt.state));
        assert!(!rt.state.evidence_open);

        rt.state.details_open = true;
        assert!(focus_search_state(&mut rt.state));
        rt.frame(0.016);
        for ch in "calm".chars() {
            rt.key(KeyEvent {
                key: Key::Text(ch.to_string()),
                mods: Mods::default(),
            });
            rt.frame(0.016);
        }
        assert_eq!(rt.state.view().query.text, "calm");
        assert!(!rt.state.visible.is_empty());
        assert!(!rt.state.phase.active());
        rt.key(KeyEvent {
            key: Key::Escape,
            mods: Mods::default(),
        });
        rt.frame(0.016);
        assert!(
            rt.state.view().query.text.is_empty(),
            "Escape clears the query"
        );
        assert!(
            rt.state.details_open,
            "the focused field kept the inspector open"
        );
        assert!(!rt.state.phase.active());

        assert!(focus_url_state(&mut rt.state));
        rt.frame(0.016);
        assert!(rt.state.url.focused && !rt.state.view().query.focused);
        let (x, y) = rt.find("url").expect("site URL field");
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        rt.frame(0.016);
        let before = rt.state.url.text.clone();
        rt.key(KeyEvent {
            key: Key::Text("x".into()),
            mods: Mods::default(),
        });
        rt.frame(0.016);
        assert_ne!(rt.state.url.text, before, "typing still edits the URL");

        // Table arrow keys move the visible selection and the inspector follows it.
        switch_tab(&mut rt.state, Tab::Titles);
        select_scene_url(&mut rt.state, "https://example.com/pricing");
        rt.frame(0.016);
        let (x, y) = rt
            .find("https://example.com/pricing")
            .expect("selected row");
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        rt.frame(0.016);
        let before = rt.state.table.cursor().map(str::to_string);
        rt.key(KeyEvent {
            key: Key::Down,
            mods: Mods::default(),
        });
        rt.frame(0.016);
        assert_ne!(
            rt.state.table.cursor().map(str::to_string),
            before,
            "table arrow keys move the selection"
        );
        assert_eq!(rt.state.view().selected.as_deref(), rt.state.table.cursor());
    }

    #[test]
    fn polling_is_budgeted_without_losing_events_or_the_final_report() {
        let mut state = init();
        state.phase = RunPhase::Crawling;
        state.crawl_started = Some(Instant::now());
        let (tx, rx) = mpsc::channel();
        let template = crawl::sample_pages()[0].clone();
        for index in 0..600 {
            let mut page = template.clone();
            page.url = format!("https://example.com/page-{index}");
            let _ = tx.send(CrawlEvent::Page(Box::new(page)));
        }
        let _ = tx.send(CrawlEvent::Done(
            "stopped · 600 pages".into(),
            Box::new(calmtoad::sitemap::sample_report()),
            CrawlOutcome::Stopped,
        ));
        state.job = Some(CrawlJob {
            rx,
            cancel: Arc::new(AtomicBool::new(false)),
            stopping: false,
        });
        let changed = poll_crawl(&mut state);
        assert!(changed);
        assert!(
            state.crawl_more,
            "the poll yields before draining everything"
        );
        assert!(state.pages.len() < 600);
        let mut polls = 0;
        while state.job.is_some() && polls < 10 {
            poll_crawl(&mut state);
            polls += 1;
        }
        assert_eq!(state.pages.len(), 600, "every event is preserved");
        assert_eq!(state.phase, RunPhase::Stopped);
        assert!(
            state
                .pages
                .iter()
                .enumerate()
                .all(|(index, page)| page.url == format!("https://example.com/page-{index}")),
            "event order is preserved"
        );
    }

    fn synthetic_pages(count: usize) -> Vec<Page> {
        let template = crawl::sample_pages();
        let base = template
            .iter()
            .find(|page| page.status == 200 && !page.title.is_empty())
            .expect("sample template")
            .clone();
        (0..count)
            .map(|index| {
                let mut page = base.clone();
                page.url = format!("https://example.com/page-{index}");
                page.depth = (index % 4) as u8;
                page.title = match index % 7 {
                    0 => String::new(),
                    1 => "Shared duplicate title for measurement".into(),
                    _ => format!("A representative page title number {index} for the workflow test"),
                };
                page.meta_description = match index % 5 {
                    0 => String::new(),
                    _ => format!("A description for page {index} that is long enough for the meta length heuristic in this tool."),
                };
                page.h1s = match index % 6 {
                    0 => Vec::new(),
                    1 => vec!["One".into(), "Two".into()],
                    _ => vec![format!("Heading {index}")],
                };
                page.status = match index % 41 {
                    0 => 404,
                    1 => 301,
                    _ => 200,
                };
                page.redirect_to = if page.status == 301 {
                    format!("https://example.com/page-{}", index + 1)
                } else {
                    String::new()
                };
                page.canonical = if page.status == 200 {
                    format!("https://example.com/page-{index}")
                } else {
                    String::new()
                };
                page.words = index % 900;
                page.images = index % 8;
                page.images_missing_alt = index % 5;
                page.links = Arc::new(
                    (1..=3)
                        .map(|step| format!("https://example.com/page-{}", index + step * 7))
                        .collect::<Vec<_>>(),
                );
                page
            })
            .collect()
    }

    #[test]
    #[ignore = "synthetic measurement; run in release with --ignored --nocapture"]
    fn measure_large_result_workflows() {
        for count in [10_000_usize, 50_000] {
            let pages = synthetic_pages(count);
            let audit = Audit::from_pages(&pages);
            let index: Vec<String> = pages.iter().map(page_search_text).collect();

            let mut state = init();
            state.pages = pages.clone();
            state.audit = Arc::new(audit.clone());
            state.search_index = index;
            state.phase = RunPhase::Completed;
            state.counts_dirty = true;
            refresh_counts(&mut state, true);
            switch_tab(&mut state, Tab::Titles);
            state.view_mut().query.replace_text("representative");
            state.view_mut().filter = CheckFilter::Findings;
            state.view_mut().sort = ("url".into(), SortDir::Ascending);

            let started = Instant::now();
            refresh_visible_forced(&mut state);
            let cached_query = started.elapsed();
            let matched = state.visible.len();

            let started = Instant::now();
            let cached_matches = state
                .search_index
                .iter()
                .filter(|text| text.contains("representative"))
                .count();
            let cached_match = started.elapsed();
            let started = Instant::now();
            let rebuilt = pages
                .iter()
                .filter(|page| page_search_text(page).contains("representative"))
                .count();
            let rebuilt_query = started.elapsed();

            let started = Instant::now();
            let _ = counts_with(&pages, &state.audit);
            let count_refresh = started.elapsed();

            let mut physical = pages.clone();
            let started = Instant::now();
            physical.sort_by(|a, b| compare(a, b, Tab::Titles, "url", &audit));
            let physical_sort = started.elapsed();
            let started = Instant::now();
            let mut indices: Vec<usize> = (0..pages.len()).collect();
            indices.sort_by(|a, b| compare(&pages[*a], &pages[*b], Tab::Titles, "url", &audit));
            let index_sort = started.elapsed();
            assert_eq!(physical.len(), indices.len());

            // A burst of 10,000 events: old unbounded drain versus one budgeted poll.
            let (tx, rx) = mpsc::channel();
            for _ in 0..10_000 {
                let _ = tx.send(CrawlEvent::Page(Box::new(pages[0].clone())));
            }
            let mut burst = init();
            burst.phase = RunPhase::Crawling;
            burst.job = Some(CrawlJob {
                rx,
                cancel: Arc::new(AtomicBool::new(false)),
                stopping: false,
            });
            let started = Instant::now();
            poll_crawl(&mut burst);
            let budgeted_poll = started.elapsed();
            let budgeted_pages = burst.pages.len();

            // The previous poll loop drained every available event in one frame.
            let mut unbounded = init();
            let started = Instant::now();
            for _ in 0..10_000 {
                unbounded.sitemap.observe_page(&pages[0]);
                unbounded.search_index.push(page_search_text(&pages[0]));
                unbounded.pages.push(pages[0].clone());
                Arc::make_mut(&mut unbounded.audit).push(&pages[0]);
            }
            refresh_visible(&mut unbounded);
            let unbounded_burst = started.elapsed();

            let started = Instant::now();
            sync_selection(&mut state);
            let selection_sync = started.elapsed();

            let mut sstate = init();
            sstate.tab = Tab::Sitemaps;
            sstate.sitemap_view = SitemapView::Urls;
            sstate.phase = RunPhase::Completed;
            sstate.sitemap.discovery_done = true;
            sstate.sitemap.urls = pages
                .iter()
                .map(|page| SitemapUrl {
                    url: page.url.clone(),
                    sources: vec!["https://example.com/sitemap.xml".into()],
                    state: UrlState::Checked,
                    status: page.status,
                    issue: if page.status >= 400 {
                        format!("HTTP {}", page.status)
                    } else {
                        String::new()
                    },
                    content_type: page.content_type.clone(),
                    assessment: Box::new(page.indexability.clone()),
                    ..SitemapUrl::default()
                })
                .collect();
            sstate.view_mut().query.replace_text("representative");
            sstate.view_mut().filter = CheckFilter::Findings;
            let started = Instant::now();
            refresh_sitemap_visible_inner(&mut sstate, true);
            let sitemap_query = started.elapsed();

            let mut rt = test_runtime(state);
            let started = Instant::now();
            rt.frame(0.016);
            let first_frame = started.elapsed();
            // Actual inspector construction for a duplicate-heavy selection and for a page with
            // many incoming links (both read-model paths normalize/scan retained data).
            let duplicate_url = pages[8].url.clone();
            rt.update(|state: &mut State, _tx: &mut Tx| {
                switch_tab(state, Tab::Titles);
                select_scene_url(state, &duplicate_url);
                state.details_open = true;
            });
            let started = Instant::now();
            rt.frame(0.016);
            let duplicate_inspector_frame = started.elapsed();
            rt.update(|state: &mut State, _| state.relation_pages.peers = 1);
            let started = Instant::now();
            rt.frame(0.032);
            let duplicate_paging_frame = started.elapsed();
            rt.update(|state: &mut State, _| state.action_notice = None);
            let started = Instant::now();
            rt.frame(0.048);
            let duplicate_repeat_frame = started.elapsed();
            let duplicate_peers = {
                let page = rt
                    .state
                    .pages
                    .iter()
                    .find(|page| page.url == duplicate_url)
                    .unwrap();
                rt.state
                    .audit
                    .title_duplicate_peers(&rt.state.pages, page)
                    .len()
            };

            let hub_url = pages[0].url.clone();
            rt.update(|state: &mut State, _tx: &mut Tx| {
                for page in &mut state.pages {
                    if page.url != hub_url && !page.links.contains(&hub_url) {
                        Arc::make_mut(&mut page.links).push(hub_url.clone());
                    }
                }
                state.audit = Arc::new(Audit::from_pages(&state.pages));
                invalidate_inspector(state);
                switch_tab(state, Tab::Links);
                select_scene_url(state, &hub_url);
                state.details_open = true;
            });
            let started = Instant::now();
            rt.frame(0.016);
            let inbound_inspector_frame = started.elapsed();
            rt.update(|state: &mut State, _| state.relation_pages.inbound = 1);
            let started = Instant::now();
            rt.frame(0.032);
            let inbound_paging_frame = started.elapsed();
            rt.update(|state: &mut State, _| state.action_notice = None);
            let started = Instant::now();
            rt.frame(0.048);
            let inbound_repeat_frame = started.elapsed();
            let started = Instant::now();
            let inbound_sources = {
                let page = rt
                    .state
                    .pages
                    .iter()
                    .find(|page| page.url == hub_url)
                    .unwrap();
                rt.state.audit.inbound_sources(&rt.state.pages, page).len()
            };
            let inbound_audit_scan = started.elapsed();
            invalidate_inspector(&mut rt.state);
            let started = Instant::now();
            drop(page_positions(&rt.state));
            let positions_rebuild = started.elapsed();
            let started = Instant::now();
            let page = page_by_url(&rt.state, &hub_url).unwrap();
            drop(inspector_relations(&rt.state, page, Tab::Links));
            let inbound_relations_rebuild = started.elapsed();

            // A heavy outbound selection exercises stable broken-first lookup without an
            // O(pages × targets) sort key. It has no pre-change outbound baseline.
            rt.update(|state: &mut State, _| {
                let links = state
                    .pages
                    .iter()
                    .map(|page| page.url.clone())
                    .collect::<Vec<_>>();
                state.pages[0].links = Arc::new(links);
                state.audit = Arc::new(Audit::from_pages(&state.pages));
                invalidate_inspector(state);
                state.relation_pages.outbound = 0;
            });
            let started = Instant::now();
            rt.frame(0.064);
            let outbound_inspector_frame = started.elapsed();
            rt.update(|state: &mut State, _| state.relation_pages.outbound = 1);
            let started = Instant::now();
            rt.frame(0.080);
            let outbound_paging_frame = started.elapsed();

            println!(
                "results={count} matched={matched} cached_matches={cached_matches} rebuilt_matches={rebuilt} cached_query={cached_query:?} cached_match={cached_match:?} rebuilt_query={rebuilt_query:?} count_refresh={count_refresh:?} physical_sort={physical_sort:?} index_sort={index_sort:?} budgeted_poll={budgeted_poll:?} budgeted_pages={budgeted_pages} unbounded_burst={unbounded_burst:?} first_frame={first_frame:?} duplicate_inspector_frame={duplicate_inspector_frame:?} duplicate_peers={duplicate_peers} duplicate_paging_frame={duplicate_paging_frame:?} duplicate_repeat_frame={duplicate_repeat_frame:?} inbound_inspector_frame={inbound_inspector_frame:?} inbound_sources={inbound_sources} inbound_paging_frame={inbound_paging_frame:?} inbound_repeat_frame={inbound_repeat_frame:?} selection_sync={selection_sync:?} sitemap_query={sitemap_query:?} positions_rebuild={positions_rebuild:?} inbound_audit_scan={inbound_audit_scan:?} inbound_relations_rebuild={inbound_relations_rebuild:?} outbound_inspector_frame={outbound_inspector_frame:?} outbound_paging_frame={outbound_paging_frame:?}"
            );
        }
    }
    #[test]
    fn the_use_sitemaps_checkbox_drives_the_next_crawl_option() {
        let state = init();
        assert!(state.use_sitemaps);
        let mut rt = Runtime::new(
            state,
            view,
            (1180.0, 740.0),
            Env {
                system_dark: true,
                scale: 1.0,
            },
        );
        rt.frame(0.016);
        assert!(
            rt.find("use-sitemaps").is_none(),
            "the option waits behind Options"
        );
        open_crawl_options(&mut rt);
        let (x, y) = rt.find("use-sitemaps").expect("use sitemaps checkbox");
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        rt.frame(0.016);
        assert!(!rt.state.use_sitemaps);
    }
    #[test]
    fn structured_data_views_keep_independent_state_and_fit_the_minimum_window() {
        let mut state = init();
        scene_structured_data_pages(&mut state);
        assert_eq!(state.internal_view, InternalView::StructuredData);
        assert_eq!(state.structured_subview, StructuredView::Pages);
        assert!(!state.structured_pages_visible.is_empty());

        let mut rt = test_runtime(state);
        rt.state.views[0].selected = None;
        rt.frame(0.016);
        // Force the minimum window after the first layout.
        let mut narrow = Runtime::new(
            rt.state,
            view,
            (880.0, 560.0),
            Env {
                system_dark: true,
                scale: 1.0,
            },
        );
        narrow.frame(0.016);
        assert!(narrow.find("internal-menu").is_some());
        assert!(narrow.find("structured-pages").is_some());
        assert!(narrow.find("structured-blocks").is_some());
        for key in ["export-csv", "copy-urls", "details-toggle"] {
            let (x, _) = narrow.find(key).unwrap_or_else(|| panic!("{key} missing"));
            assert!(x < 880.0, "{key} sits outside the 880px window at x={x}");
        }

        narrow.update(|state: &mut State, _| {
            state
                .structured_pages_view
                .query
                .replace_text("Organization");
            state.structured_pages_view.filter = CheckFilter::All;
            state.structured_pages_view.sort = ("types".into(), SortDir::Descending);
            refresh_visible_forced(state);
        });
        let _ = pump_structured_view(&mut narrow.state);
        narrow.frame(0.016);
        let pages_query = narrow.state.structured_pages_view.query.text.clone();
        let pages_filter = narrow.state.structured_pages_view.filter;
        let pages_sort = narrow.state.structured_pages_view.sort.clone();
        let filtered_pages = narrow.state.structured_pages_visible.len();
        assert!(!narrow.state.structured_pages_visible.is_empty());

        click_key(&mut narrow, "structured-blocks");
        assert_eq!(narrow.state.structured_subview, StructuredView::Blocks);
        assert!(!narrow.state.structured_blocks.is_empty());
        narrow.update(|state: &mut State, _| {
            state.structured_blocks_view.query.replace_text("headline");
            state.structured_blocks_view.filter = CheckFilter::All;
            state.structured_blocks_view.sort = ("syntax".into(), SortDir::Descending);
            refresh_visible_forced(state);
        });
        let _ = pump_structured_view(&mut narrow.state);
        narrow.frame(0.016);
        assert!(
            !narrow.state.structured_block_visible.is_empty(),
            "block search matches a literal key/path without indexing raw JSON"
        );

        click_key(&mut narrow, "structured-pages");
        assert_eq!(narrow.state.structured_subview, StructuredView::Pages);
        assert_eq!(narrow.state.structured_pages_view.query.text, pages_query);
        assert_eq!(narrow.state.structured_pages_view.filter, pages_filter);
        assert_eq!(narrow.state.structured_pages_view.sort, pages_sort);
        assert_eq!(narrow.state.structured_pages_visible.len(), filtered_pages);

        // Search does not concatenate or scan the raw JSON body.
        narrow.update(|state: &mut State, _| {
            state.structured_pages_view.query.replace_text("offers");
            state.structured_pages_view.filter = CheckFilter::All;
            refresh_visible_forced(state);
        });
        let _ = pump_structured_view(&mut narrow.state);
        narrow.frame(0.016);
        assert!(
            narrow.state.structured_pages_visible.is_empty(),
            "a raw-only token must not become a page search match"
        );
    }

    #[test]
    fn structured_data_overview_links_known_findings_and_incomplete_coverage() {
        let mut state = init();
        scene_structured_data_pages(&mut state);
        switch_tab(&mut state, Tab::Overview);
        state.counts_dirty = true;
        let _ = refresh_counts(&mut state, true);
        assert!(state.overview.structured_urls > 0);
        assert!(state.overview.structured_incomplete > 0);
        let mut rt = test_runtime(state);
        rt.frame(0.016);
        rt.update(|state: &mut State, _| {
            state.overview_all_checks_open = true;
            state.overview_optional_open = true;
        });
        rt.frame(0.016);
        assert!(rt.find("overview-structured").is_some());
        assert!(rt.find("overview-structured-incomplete").is_some());

        rt.update(|state: &mut State, _| {
            open_review_target(state, ReviewTarget::StructuredFindings, None, None)
        });
        rt.frame(0.016);
        assert_eq!(rt.state.tab, Tab::Internal);
        assert_eq!(rt.state.internal_view, InternalView::StructuredData);
        assert_eq!(rt.state.structured_subview, StructuredView::Pages);
        assert_eq!(rt.state.structured_pages_view.filter, CheckFilter::Findings);
        assert!(!rt.state.structured_pages_visible.is_empty());

        switch_tab(&mut rt.state, Tab::Overview);
        rt.frame(0.016);
        rt.update(|state: &mut State, _| {
            open_review_target(state, ReviewTarget::StructuredIncomplete, None, None)
        });
        rt.frame(0.016);
        assert_eq!(
            rt.state.structured_pages_view.filter,
            CheckFilter::Incomplete
        );
        assert!(!rt.state.structured_pages_visible.is_empty());
    }

    #[test]
    fn structured_exports_project_the_exact_visible_snapshot_and_stay_bounded() {
        let mut state = init();
        scene_structured_data_pages(&mut state);
        state.structured_pages_view.filter = CheckFilter::All;
        state.structured_pages_view.query.replace_text("");
        refresh_visible_forced(&mut state);
        let source = structured_export_source(&state).expect("pages source");
        assert_eq!(source.rows.len(), state.structured_pages_visible.len());
        assert_eq!(source.context[0], "https://example.com/");
        let (headers, rows) = structured_export_rows(&source, &AtomicBool::new(false), usize::MAX)
            .expect("pages rows");
        assert_eq!(rows.len(), source.rows.len());
        assert_eq!(headers[0], "URL");
        assert!(!headers.contains(&"RAW JSON"));
        for row in &rows {
            assert_eq!(row.len(), headers.len());
            for column in [
                "LITERAL TYPES",
                "LITERAL IDS",
                "DUPLICATE KEYS",
                "LIMITATIONS",
            ] {
                let index = headers.iter().position(|header| *header == column).unwrap();
                serde_json::from_str::<serde_json::Value>(&row[index]).unwrap_or_else(|error| {
                    panic!("{column} was not JSON: {error}: {}", row[index])
                });
            }
        }
        assert!(structured_export_rows(&source, &AtomicBool::new(true), usize::MAX).is_err());
        let limited = structured_export_rows(&source, &AtomicBool::new(false), 10);
        assert!(limited.unwrap_err().contains("reserved projection"));
        assert!(estimate_structured_export_bytes(&source) > 0);

        state.structured_subview = StructuredView::Blocks;
        state.structured_blocks_view.query.replace_text("");
        state.structured_blocks_view.filter = CheckFilter::All;
        refresh_visible_forced(&mut state);
        let source = structured_export_source(&state).expect("blocks source");
        assert_eq!(source.rows.len(), state.structured_block_visible.len());
        let (headers, rows) = structured_export_rows(&source, &AtomicBool::new(false), usize::MAX)
            .expect("block rows");
        assert_eq!(headers[0], "URL");
        assert!(headers.contains(&"RAW RETAINED"));
        assert!(!headers.contains(&"RAW JSON"));
        for row in &rows {
            assert_eq!(row.len(), headers.len());
            for column in [
                "LITERAL TYPES",
                "LITERAL IDS",
                "DUPLICATE KEYS",
                "LIMITATIONS",
            ] {
                let index = headers.iter().position(|header| *header == column).unwrap();
                serde_json::from_str::<serde_json::Value>(&row[index]).unwrap_or_else(|error| {
                    panic!("{column} was not JSON: {error}: {}", row[index])
                });
            }
        }
    }

    fn structured_test_pages(count: usize, blocks_per_page: usize) -> Vec<Page> {
        let template = crawl::sample_pages().remove(0);
        let html = (1..=blocks_per_page)
            .map(|index| {
                format!(
                    r##"<script type="application/ld+json">{{"@type":["Thing","Person"],"@id":"#x{index}","name":"Example"}}</script>"##
                )
            })
            .collect::<Vec<_>>()
            .join("\n");
        let report = sample_structured(&html, true);
        assert_eq!(report.blocks.len(), blocks_per_page);
        let mut pages = Vec::with_capacity(count);
        for index in 0..count {
            let mut page = template.clone();
            page.url = format!("https://example.com/page/{index}");
            page.structured = report.clone();
            pages.push(page);
        }
        pages
    }

    fn structured_test_state(count: usize, blocks_per_page: usize) -> State {
        let mut state = init();
        state.pages = structured_test_pages(count, blocks_per_page);
        state.pages_epoch = state.pages_epoch.wrapping_add(1);
        state.tab = Tab::Internal;
        state.internal_view = InternalView::StructuredData;
        state.structured_subview = StructuredView::Pages;
        state.structured_pages_view.filter = CheckFilter::All;
        state
    }

    /// Drive the real poll path without a window. Every individual step is measured so a
    /// synchronous scan cannot hide inside the total.
    fn pump_structured_view(state: &mut State) -> (Duration, Duration, Duration) {
        let wall = Instant::now();
        let mut total = Duration::ZERO;
        let mut max_step = Duration::ZERO;
        let mut steps = 0_usize;
        while state.structured_refresh.is_some() {
            let started = Instant::now();
            let _ = poll_structured_view(state);
            let step = started.elapsed();
            total += step;
            max_step = max_step.max(step);
            steps += 1;
            assert!(steps < 200_000, "structured view worker did not finish");
            if state.structured_refresh.is_some() {
                std::thread::sleep(Duration::from_millis(1));
            }
        }
        (max_step, total, wall.elapsed())
    }

    #[test]
    fn structured_large_refresh_moves_index_and_sort_work_off_the_ui_step() {
        let mut state = structured_test_state(300, 1);
        let started = Instant::now();
        refresh_visible_forced(&mut state);
        let trigger = started.elapsed();
        assert!(
            trigger < Duration::from_millis(8),
            "trigger took {trigger:?}"
        );
        assert!(
            state.structured_refresh.is_some(),
            "300 pages must use the bounded worker path"
        );
        assert!(
            !start_structured_export(&mut state),
            "an export must not freeze a half-refreshed visible snapshot"
        );
        assert!(
            state
                .export_notice
                .as_ref()
                .is_some_and(|notice| notice.is_err())
        );
        state.export_notice = None;
        let (max_step, total, wall) = pump_structured_view(&mut state);
        assert!(
            max_step < Duration::from_millis(8),
            "poll step {max_step:?}"
        );
        assert_eq!(state.structured_pages_visible.len(), 300);
        assert!(state.structured_index_limited.is_none());
        assert!(
            state.structured_budget.used() <= structured_data::STRUCTURED_DATA_BUDGET,
            "index caches must stay inside the shared ledger"
        );

        state.structured_pages_view.query.replace_text("Person");
        let started = Instant::now();
        refresh_visible_forced(&mut state);
        let query_trigger = started.elapsed();
        assert!(
            query_trigger < Duration::from_millis(8),
            "query trigger {query_trigger:?}"
        );
        let (query_step, query_total, query_wall) = pump_structured_view(&mut state);
        assert!(query_step < Duration::from_millis(8));
        assert_eq!(state.structured_pages_visible.len(), 300);

        state.structured_subview = StructuredView::Blocks;
        state.structured_blocks_view.filter = CheckFilter::All;
        let started = Instant::now();
        refresh_visible_forced(&mut state);
        let blocks_trigger = started.elapsed();
        assert!(blocks_trigger < Duration::from_millis(8));
        let (blocks_step, blocks_total, blocks_wall) = pump_structured_view(&mut state);
        assert!(blocks_step < Duration::from_millis(8));
        assert_eq!(state.structured_block_visible.len(), 300);

        eprintln!(
            "structured 300-page worker: trigger {trigger:?}, pages ui {total:?} wall {wall:?}, query trigger {query_trigger:?}, query ui {query_total:?} wall {query_wall:?}, blocks trigger {blocks_trigger:?}, blocks ui {blocks_total:?} wall {blocks_wall:?}, ledger {}",
            state.structured_budget.used()
        );
    }

    #[test]
    fn structured_index_reservation_failure_stops_retained_rows_and_reports_coverage() {
        let mut state = structured_test_state(300, 1);
        state.structured_budget = Arc::new(structured_data::StructuredBudget::with_used(
            structured_data::STRUCTURED_DATA_BUDGET - 4_096,
        ));
        refresh_visible_forced(&mut state);
        let (_, _, _) = pump_structured_view(&mut state);
        assert!(
            state.structured_index_limited.is_some(),
            "a failed aggregate reservation must be visible"
        );
        assert!(state.structured_facts.len() < state.pages.len());
        assert!(state.structured_pages_visible.len() <= state.structured_facts.len());
        assert!(
            state.structured_budget.used() <= structured_data::STRUCTURED_DATA_BUDGET,
            "the ledger must never exceed its cap"
        );

        // The same limited state stays honest when switching to Blocks: no unbounded cache is
        // allocated after the failed reservation.
        state.structured_subview = StructuredView::Blocks;
        refresh_visible_forced(&mut state);
        let (_, _, _) = pump_structured_view(&mut state);
        assert!(state.structured_blocks.len() <= state.structured_facts.len());
        assert!(state.structured_budget.used() <= structured_data::STRUCTURED_DATA_BUDGET);
    }

    #[test]
    fn structured_search_matches_retained_fields_after_the_old_prefix_bound() {
        let mut page = crawl::sample_pages().remove(0);
        let filler = "a".repeat(1_000);
        let mut scripts = String::new();
        for index in 0..9 {
            let marker = if index == 8 { "NeedleMarker" } else { "" };
            scripts.push_str(&format!(
                r##"<script type="application/ld+json">{{"@type":"Type{index}{filler}{marker}","payload":"rawonlytoken"}}</script>"##
            ));
        }
        page.structured = sample_structured(&scripts, true);
        assert_eq!(page.structured.literal_types_retained, 9);
        assert!(
            page.structured
                .iter_types()
                .map(|item| item.value.len())
                .sum::<usize>()
                > MAX_STRUCTURED_SEARCH_BYTES
        );
        let mut state = init();
        state.pages = vec![page];
        state.pages_epoch = state.pages_epoch.wrapping_add(1);
        state.tab = Tab::Internal;
        state.internal_view = InternalView::StructuredData;
        state.structured_subview = StructuredView::Pages;
        state
            .structured_pages_view
            .query
            .replace_text("needlemarker");
        state.structured_pages_view.filter = CheckFilter::All;
        refresh_visible_forced(&mut state);
        let _ = pump_structured_view(&mut state);
        assert_eq!(state.structured_pages_visible.len(), 1);

        state.structured_subview = StructuredView::Blocks;
        state
            .structured_blocks_view
            .query
            .replace_text("needlemarker");
        state.structured_blocks_view.filter = CheckFilter::All;
        refresh_visible_forced(&mut state);
        let _ = pump_structured_view(&mut state);
        assert_eq!(state.structured_block_visible.len(), 1);

        state
            .structured_pages_view
            .query
            .replace_text("rawonlytoken");
        state.structured_subview = StructuredView::Pages;
        refresh_visible_forced(&mut state);
        let _ = pump_structured_view(&mut state);
        assert!(
            state.structured_pages_visible.is_empty(),
            "search must not read raw JSON"
        );
    }

    #[test]
    fn cancelled_export_keeps_the_lease_until_the_paused_worker_drops() {
        let mut state = init();
        scene_structured_data_pages(&mut state);
        state.structured_subview = StructuredView::Pages;
        state.structured_pages_view.query.replace_text("");
        state.structured_pages_view.filter = CheckFilter::All;
        refresh_visible_forced(&mut state);
        let before = state.structured_budget.used();
        let gate = Arc::new(WorkerGate::closed());
        assert!(start_structured_export_with_gate(
            &mut state,
            Some(gate.clone())
        ));
        for _ in 0..500 {
            if gate.has_entered() {
                break;
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        assert!(
            gate.has_entered(),
            "the export worker must reach the paused allocation"
        );
        let reserved = state.structured_budget.used();
        assert!(reserved > before);
        stop_owned_work(&mut state);
        assert!(state.structured_export_job.is_none());
        assert_eq!(
            state.structured_budget.used(),
            reserved,
            "dropping the UI job must not release the worker-owned source/rows/CSV"
        );
        gate.open();
        let mut released = false;
        for _ in 0..500 {
            if state.structured_budget.used() < reserved {
                released = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        assert!(
            released,
            "the export lease must release once the worker drops its allocations"
        );
    }

    #[test]
    fn export_estimate_accounts_for_json_escaped_control_characters() {
        let escapes = "\\u0000".repeat(1_000);
        let report = sample_structured(
            &format!(r##"<script type="application/ld+json">{{"@type":"{escapes}"}}</script>"##),
            true,
        );
        assert_eq!(report.literal_types_retained, 1);
        assert_eq!(report.blocks[0].types[0].value.len(), 1_000);
        let context = vec![
            "https://example.com/".to_string(),
            "2026-11-21T00:00:00Z".to_string(),
            "HTML".to_string(),
            "Completed · 1 page".to_string(),
        ];
        let source = StructuredExportSource {
            subview: StructuredView::Pages,
            rows: vec![StructuredExportRow::Page {
                url: "https://example.com/".into(),
                report: report.clone(),
            }],
            context: context.clone(),
            slug: "structured-data-pages",
            retained_bytes: report.retained_bytes,
        };
        let estimate = estimate_structured_export_bytes(&source);
        assert!(
            estimate < structured_data::STRUCTURED_DATA_BUDGET,
            "one escaped row must fit the ledger: {estimate}"
        );
        let (headers, rows) = structured_export_rows(&source, &AtomicBool::new(false), estimate)
            .expect("escaped retained NULs must fit the reserved estimate");
        let types = headers
            .iter()
            .position(|header| *header == "LITERAL TYPES")
            .expect("literal types column");
        assert!(
            rows[0][types].contains("\\u0000"),
            "the projected JSON column must carry escaped NULs"
        );
        let csv = calmtoad::export::to_csv(&headers, &rows);
        assert!(
            csv.len() <= estimate,
            "the estimate must cover encoded CSV bytes: {} <= {}",
            csv.len(),
            estimate
        );

        let blocks = StructuredExportSource {
            subview: StructuredView::Blocks,
            rows: vec![StructuredExportRow::Block {
                url: "https://example.com/".into(),
                report: report.clone(),
                block: 0,
            }],
            context,
            slug: "structured-data-blocks",
            retained_bytes: report.retained_bytes,
        };
        let estimate = estimate_structured_export_bytes(&blocks);
        structured_export_rows(&blocks, &AtomicBool::new(false), estimate)
            .expect("the Blocks projection must use the same escaped allowance");
    }

    #[test]
    fn structured_export_estimate_charges_context_for_every_row() {
        let report = sample_structured(
            r##"<script type="application/ld+json">{"@type":"Thing"}</script>"##,
            true,
        );
        let context = vec!["c".repeat(4_096); 4];
        let source = StructuredExportSource {
            subview: StructuredView::Pages,
            rows: vec![StructuredExportRow::Page {
                url: "https://example.com/a".into(),
                report: report.clone(),
            }],
            context: context.clone(),
            slug: "structured-data-pages",
            retained_bytes: report.retained_bytes,
        };
        let one = estimate_structured_export_bytes(&source);
        let mut many = source.clone();
        many.rows = (0..100)
            .map(|index| StructuredExportRow::Page {
                url: format!("https://example.com/{index}"),
                report: report.clone(),
            })
            .collect();
        let hundred = estimate_structured_export_bytes(&many);
        assert!(
            hundred > one.saturating_add(99 * 4_096),
            "each row must carry its own context allowance: {one} -> {hundred}"
        );
    }

    #[test]
    fn structured_export_estimate_covers_inventory_labels_for_many_zero_literal_blocks() {
        // 32 blocks per page with no literal @type/@id evidence: the only dynamic per-block
        // output is the INVENTORY STATE label. Before the estimate charged that column, 10,000
        // rows overshot their reserved projection allowance.
        let html = (0..32)
            .map(|_| r#"<script type="application/ld+json">{}</script>"#)
            .collect::<Vec<_>>()
            .join("\n");
        let report = sample_structured(&html, true);
        assert_eq!(report.blocks.len(), 32);
        assert_eq!(report.literal_types_retained, 0);
        assert_eq!(report.literal_ids_retained, 0);
        assert!(report.blocks.iter().all(|block| {
            block.types.is_empty() && block.ids.is_empty() && block.duplicates.is_empty()
        }));
        let context = vec![
            "https://example.com/".to_string(),
            "2026-11-21T00:00:00Z".to_string(),
            "HTML".to_string(),
            "Completed · 10,000 pages".to_string(),
        ];
        let rows = (0..10_000)
            .map(|index| StructuredExportRow::Page {
                url: format!("https://example.com/page/{index}"),
                report: report.clone(),
            })
            .collect::<Vec<_>>();
        let source = StructuredExportSource {
            subview: StructuredView::Pages,
            rows,
            context,
            slug: "structured-data-pages",
            retained_bytes: report.retained_bytes,
        };
        let estimate = estimate_structured_export_bytes(&source);
        assert!(estimate < structured_data::STRUCTURED_DATA_BUDGET);
        assert!(
            source.retained_bytes.saturating_add(estimate)
                <= structured_data::STRUCTURED_DATA_BUDGET,
            "the estimate must fit the shared 128 MiB ledger"
        );
        let (headers, rows) = structured_export_rows(&source, &AtomicBool::new(false), estimate)
            .expect("the reserved allowance must cover inventory labels for every row");
        assert_eq!(rows.len(), source.rows.len());
        let inventory = headers
            .iter()
            .position(|header| *header == "INVENTORY STATE")
            .expect("inventory column");
        assert_eq!(rows[0][inventory].matches("Complete").count(), 32);
        let csv = calmtoad::export::to_csv(&headers, &rows);
        assert!(
            csv.len() <= estimate,
            "the estimate must cover encoded CSV bytes: {} <= {}",
            csv.len(),
            estimate
        );

        // The Blocks projection emits one inventory label per row; keep that cost accounted too.
        let blocks = StructuredExportSource {
            subview: StructuredView::Blocks,
            rows: (0..10_000)
                .map(|index| StructuredExportRow::Block {
                    url: format!("https://example.com/page/{index}"),
                    report: report.clone(),
                    block: index % report.blocks.len(),
                })
                .collect(),
            context: source.context.clone(),
            slug: "structured-data-blocks",
            retained_bytes: report.retained_bytes,
        };
        let estimate = estimate_structured_export_bytes(&blocks);
        let (headers, rows) = structured_export_rows(&blocks, &AtomicBool::new(false), estimate)
            .expect("the Blocks estimate must cover its inventory label");
        let csv = calmtoad::export::to_csv(&headers, &rows);
        assert!(
            csv.len() <= estimate,
            "the Blocks estimate must cover encoded CSV bytes: {} <= {}",
            csv.len(),
            estimate
        );
    }

    #[test]
    fn structured_export_start_and_cancel_move_the_ledger_lease() {
        let mut state = init();
        scene_structured_data_pages(&mut state);
        state.structured_subview = StructuredView::Pages;
        state.structured_pages_view.query.replace_text("");
        state.structured_pages_view.filter = CheckFilter::All;
        refresh_visible_forced(&mut state);
        let before = state.structured_budget.used();
        assert!(start_structured_export(&mut state));
        let during = state.structured_budget.used();
        assert!(
            during > before,
            "snapshot and projection/encoding must be reserved before work"
        );
        assert!(state.structured_export_job.is_some());
        stop_owned_work(&mut state);
        assert!(state.structured_export_job.is_none());
        let mut released = false;
        for _ in 0..500 {
            if state.structured_budget.used() <= before {
                released = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        assert!(
            released,
            "the export lease releases only after the cancelled worker drops its allocations"
        );
    }

    #[test]
    fn cancelled_refresh_keeps_the_snapshot_lease_until_the_worker_drops_it() {
        let mut state = structured_test_state(300, 1);
        refresh_visible_forced(&mut state);
        let gate = Arc::new(WorkerGate::closed());
        state
            .structured_refresh
            .as_mut()
            .expect("queued refresh")
            .pause = Some(gate.clone());
        let _ = poll_structured_view(&mut state);
        assert!(
            state
                .structured_refresh
                .as_ref()
                .is_some_and(|job| job.rx.is_some()),
            "the worker has the snapshot and is paused at the gate"
        );
        let used_before = state.structured_budget.used();
        cancel_structured_refresh(&mut state);
        assert!(state.structured_refresh.is_none());
        assert_eq!(
            state.structured_budget.used(),
            used_before,
            "cancelling the UI job must not release the worker's live snapshot"
        );
        gate.open();
        let mut released = false;
        for _ in 0..500 {
            if state.structured_budget.used() < used_before {
                released = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        assert!(
            released,
            "the snapshot lease must release when the worker ends"
        );
    }

    #[test]
    fn inactive_structured_results_do_not_touch_another_views_counts_or_selection() {
        let mut state = structured_test_state(300, 1);
        refresh_visible_forced(&mut state);
        let _ = poll_structured_view(&mut state);
        assert!(
            state
                .structured_refresh
                .as_ref()
                .is_some_and(|job| job.rx.is_some())
        );
        state.tab = Tab::Titles;
        state.view_counts = ViewCounts {
            total: 7,
            findings: 3,
            incomplete: 2,
        };
        state.visible = vec![0, 1, 2];
        state.view_mut().selected = Some("titles-sentinel".into());
        while state.structured_refresh.is_some() {
            let _ = poll_structured_view(&mut state);
            std::thread::sleep(Duration::from_millis(1));
        }
        assert_eq!(
            state.view_counts,
            ViewCounts {
                total: 7,
                findings: 3,
                incomplete: 2
            }
        );
        assert_eq!(state.visible, vec![0, 1, 2]);
        assert_eq!(
            state.view().selected.as_deref(),
            Some("titles-sentinel"),
            "an inactive worker result must not reselect another view"
        );

        let mut navigating = structured_test_state(300, 1);
        refresh_visible_forced(&mut navigating);
        switch_tab(&mut navigating, Tab::Titles);
        assert!(
            navigating.structured_refresh.is_none(),
            "leaving the structured view cancels its owned work"
        );
    }

    #[test]
    #[ignore = "local 50k structured-data UI and export measurement"]
    fn structured_data_50k_pages_ui_and_export_measure_bounded_work() {
        let mut state = structured_test_state(50_000, 1);
        let started = Instant::now();
        refresh_visible_forced(&mut state);
        let pages_trigger = started.elapsed();
        assert!(
            pages_trigger < Duration::from_millis(8),
            "pages trigger {pages_trigger:?}"
        );
        let (pages_step, pages_total, pages_wall) = pump_structured_view(&mut state);
        assert!(
            pages_step < Duration::from_millis(8),
            "pages step {pages_step:?}"
        );
        assert_eq!(state.structured_pages_visible.len(), 50_000);
        let pages_ledger = state.structured_budget.used();

        state.structured_pages_view.query.replace_text("Person");
        let started = Instant::now();
        refresh_visible_forced(&mut state);
        let query_trigger = started.elapsed();
        assert!(query_trigger < Duration::from_millis(8));
        let (query_step, query_total, query_wall) = pump_structured_view(&mut state);
        assert!(query_step < Duration::from_millis(8));
        assert_eq!(state.structured_pages_visible.len(), 50_000);
        let query_ledger = state.structured_budget.used();

        // A second query replaces the previous result; it must not accumulate a second
        // per-page search cache.
        state.structured_pages_view.query.replace_text("Thing");
        refresh_visible_forced(&mut state);
        let (second_step, _, second_wall) = pump_structured_view(&mut state);
        assert!(second_step < Duration::from_millis(8));
        assert_eq!(state.structured_pages_visible.len(), 50_000);
        let second_query_ledger = state.structured_budget.used();
        assert!(
            second_query_ledger <= query_ledger + 8 * 1024 * 1024,
            "query caches must be replaced, not accumulated: {query_ledger} -> {second_query_ledger}"
        );

        state.structured_subview = StructuredView::Blocks;
        state.structured_blocks_view.filter = CheckFilter::All;
        let started = Instant::now();
        refresh_visible_forced(&mut state);
        let blocks_trigger = started.elapsed();
        assert!(blocks_trigger < Duration::from_millis(8));
        let (blocks_step, blocks_total, blocks_wall) = pump_structured_view(&mut state);
        assert!(blocks_step < Duration::from_millis(8));
        assert_eq!(state.structured_block_visible.len(), 50_000);
        let blocks_ledger = state.structured_budget.used();

        state.structured_blocks_view.query.replace_text("Person");
        let started = Instant::now();
        refresh_visible_forced(&mut state);
        let block_query_trigger = started.elapsed();
        assert!(block_query_trigger < Duration::from_millis(8));
        let (block_query_step, block_query_total, block_query_wall) =
            pump_structured_view(&mut state);
        assert!(block_query_step < Duration::from_millis(8));
        assert_eq!(state.structured_block_visible.len(), 50_000);

        let started = Instant::now();
        for page in state.pages.iter().take(128) {
            std::hint::black_box(structured_page_matches(
                &page.url,
                &page.structured,
                "thing",
            ));
        }
        let page_search_step = started.elapsed();
        let started = Instant::now();
        for page in state.pages.iter().take(128) {
            if let Some(block) = page.structured.blocks.first() {
                std::hint::black_box(structured_block_matches(&page.url, block, "thing"));
            }
        }
        let block_search_step = started.elapsed();
        assert!(page_search_step < Duration::from_millis(8));
        assert!(block_search_step < Duration::from_millis(8));
        assert!(pages_ledger < 64 * 1024 * 1024);
        assert!(query_ledger < 64 * 1024 * 1024);
        assert!(second_query_ledger < 64 * 1024 * 1024);
        assert!(blocks_ledger < 64 * 1024 * 1024);
        assert!(state.structured_budget.used() <= structured_data::STRUCTURED_DATA_BUDGET);

        state.structured_subview = StructuredView::Pages;
        let started = Instant::now();
        let source = structured_export_source(&state).expect("source");
        let estimate = estimate_structured_export_bytes(&source);
        assert!(
            estimate < structured_data::STRUCTURED_DATA_BUDGET,
            "a 50k-row export estimate must remain usable: {estimate}"
        );
        let export_trigger = started.elapsed();
        let allowed = structured_export_rows(&source, &AtomicBool::new(false), estimate)
            .expect("the reserved projection/encoding allowance must cover the real rows");
        assert_eq!(allowed.1.len(), 50_000);
        let export_trigger_target = if cfg!(debug_assertions) {
            Duration::from_millis(50)
        } else {
            Duration::from_millis(8)
        };
        assert!(
            export_trigger < export_trigger_target,
            "one-off export snapshot trigger {export_trigger:?}"
        );
        let started = Instant::now();
        let (headers, rows) =
            structured_export_rows(&source, &AtomicBool::new(false), usize::MAX).expect("rows");
        let projection = started.elapsed();
        assert_eq!(rows.len(), 50_000);
        let header_refs = headers.to_vec();
        let started = Instant::now();
        let csv = calmtoad::export::to_csv(&header_refs, &rows);
        let encoding = started.elapsed();
        eprintln!(
            "structured 50k measured: pages trigger {pages_trigger:?} step {pages_step:?} ui {pages_total:?} wall {pages_wall:?} ledger {pages_ledger}; query trigger {query_trigger:?} step {query_step:?} ui {query_total:?} wall {query_wall:?} ledger {query_ledger}; second query step {second_step:?} wall {second_wall:?}; blocks trigger {blocks_trigger:?} step {blocks_step:?} ui {blocks_total:?} wall {blocks_wall:?} ledger {blocks_ledger}; block query trigger {block_query_trigger:?} step {block_query_step:?} ui {block_query_total:?} wall {block_query_wall:?}; export trigger {export_trigger:?} projection {projection:?} encoding {encoding:?} csv bytes {}",
            csv.len()
        );
        assert!(projection < Duration::from_secs(5));
        assert!(encoding < Duration::from_secs(2));
        let started = Instant::now();
        assert!(structured_export_rows(&source, &AtomicBool::new(true), usize::MAX).is_err());
        assert!(started.elapsed() < Duration::from_millis(20));
    }

    #[test]
    #[ignore = "local 100k-block structured-data cache exhaustion measurement"]
    fn structured_data_100k_blocks_stop_at_the_aggregate_ledger() {
        // 3,126 pages x 32 retained blocks = 100,032 rows, above the 100,000-row table cap.
        let mut state = structured_test_state(3_126, 32);
        state.structured_subview = StructuredView::Blocks;
        let started = Instant::now();
        refresh_visible_forced(&mut state);
        let trigger = started.elapsed();
        assert!(trigger < Duration::from_millis(8), "trigger {trigger:?}");
        let (step, total, wall) = pump_structured_view(&mut state);
        assert!(step < Duration::from_millis(8), "step {step:?}");
        assert_eq!(state.structured_blocks.len(), MAX_STRUCTURED_BLOCK_ROWS);
        assert!(state.structured_blocks_limited);
        assert_eq!(
            state.structured_block_visible.len(),
            MAX_STRUCTURED_BLOCK_ROWS
        );
        let full_ledger = state.structured_budget.used();
        assert!(full_ledger <= structured_data::STRUCTURED_DATA_BUDGET);

        // Re-run with only 5 MiB left in the shared ledger. The retained block/key caches must
        // stop where the reservation fails, and the failure must be reported rather than
        // silently warning and allocating.
        let mut limited = structured_test_state(3_126, 32);
        limited.structured_subview = StructuredView::Blocks;
        limited.structured_budget = Arc::new(structured_data::StructuredBudget::with_used(
            structured_data::STRUCTURED_DATA_BUDGET - 5 * 1024 * 1024,
        ));
        refresh_visible_forced(&mut limited);
        let (limited_step, limited_total, limited_wall) = pump_structured_view(&mut limited);
        assert!(limited_step < Duration::from_millis(8));
        assert!(limited.structured_index_limited.is_some());
        assert!(limited.structured_blocks.len() < MAX_STRUCTURED_BLOCK_ROWS);
        assert!(
            limited.structured_budget.used() <= structured_data::STRUCTURED_DATA_BUDGET,
            "ledger {}",
            limited.structured_budget.used()
        );
        let exhausted_rows = limited.structured_blocks.len();
        limit_check_after_failure(&mut limited, exhausted_rows);
        eprintln!(
            "structured 100k measured: trigger {trigger:?} step {step:?} ui {total:?} wall {wall:?} full ledger {full_ledger}; exhausted step {limited_step:?} ui {limited_total:?} wall {limited_wall:?} rows {exhausted_rows} ledger {}",
            limited.structured_budget.used()
        );
    }

    fn limit_check_after_failure(state: &mut State, rows: usize) {
        // Another refresh cannot grow the retained rows after the ledger refused them.
        state.structured_blocks_view.query.replace_text("Person");
        refresh_visible_forced(state);
        let _ = pump_structured_view(state);
        assert_eq!(state.structured_blocks.len(), rows);
        assert!(state.structured_budget.used() <= structured_data::STRUCTURED_DATA_BUDGET);
    }

    #[test]
    fn structured_export_shares_the_exclusive_lifecycle_and_has_frozen_epochs() {
        let mut state = init();
        scene_structured_data_pages(&mut state);
        assert!(start_structured_export(&mut state));
        assert!(state.structured_export_job.is_some());
        assert!(export_lifecycle_busy(&state));
        assert!(!can_install(&state));
        assert!(!start_content_export(&mut state));
        assert!(!start_structured_export(&mut state));
        assert!(
            state
                .export_notice
                .as_ref()
                .is_some_and(|notice| notice.is_err())
        );
        let cancel = state
            .structured_export_job
            .as_ref()
            .expect("job")
            .cancel
            .clone();
        assert!(!cancel.load(Ordering::Relaxed));
        stop_owned_work(&mut state);
        assert!(cancel.load(Ordering::Relaxed));
        state.structured_export_job = None;
        state.export_notice = None;

        let epoch = state.pages_epoch;
        let (tx, rx) = mpsc::channel();
        tx.send(Ok(PreparedStructuredExport {
            csv: "stale".into(),
            row_count: 1,
            scope: "stale snapshot".into(),
            slug: "structured-data-pages",
        }))
        .expect("queue stale result");
        state.structured_export_job = Some(StructuredExportJob {
            rx,
            cancel: Arc::new(AtomicBool::new(false)),
            epoch,
            lease: LedgerLease::new(state.structured_budget.clone(), 0),
        });
        state.pages_epoch = state.pages_epoch.wrapping_add(1);
        let mut rt = test_runtime(state);
        rt.update(|state: &mut State, tx: &mut Tx| {
            // A stale completion is dropped without opening a save dialog or replacing a
            // destination.
            assert!(!poll_structured_export(state, tx));
            assert!(state.structured_export_job.is_none());
            assert!(state.export_notice.is_none());
        });
    }
    fn accessibility_report_for_test(
        budget: &Arc<accessibility::Budget>,
        url: &str,
        kind: Option<accessibility::ResultKind>,
        nodes: usize,
        html: &str,
    ) -> Arc<accessibility::Report> {
        let rules = kind
            .map(|kind| {
                vec![accessibility::RuleResult {
                    rule_id: "image-alt".into(),
                    title: "Images must have alternate text".into(),
                    description: "Ensures every image has alternate text".into(),
                    impact: accessibility::Impact::Critical,
                    kind,
                    tags: vec!["wcag2a".into(), "wcag111".into()],
                    help_url: "https://example.test/rules/image-alt".into(),
                    nodes_reported: nodes,
                    nodes_truncated: false,
                    fields_truncated: false,
                    tags_truncated: false,
                    nodes: (0..nodes)
                        .map(|index| accessibility::NodeOccurrence {
                            ordinal: index + 1,
                            impact: accessibility::Impact::Critical,
                            target: vec![vec!["#host".into(), "img.hero".into()]],
                            target_truncated: false,
                            html: format!("{html}#{index}"),
                            html_truncated: false,
                            failure: "Fix any of the following: element has no alt".into(),
                            failure_truncated: false,
                        })
                        .collect(),
                }]
            })
            .unwrap_or_default();
        let scan = accessibility::Scan {
            state: accessibility::ExecutionState::Completed,
            reason: String::new(),
            requested_url: url.into(),
            observed_url: url.into(),
            frame_id: "frame".into(),
            browser: "Test Chrome".into(),
            elapsed_ms: 12,
            scanned_at: 1_765_000_000,
            document_url: url.into(),
            engine_version: accessibility::ENGINE_VERSION.into(),
            profile: accessibility::PROFILE_ID.into(),
            tags: accessibility::PROFILE_TAGS
                .iter()
                .map(|tag| (*tag).to_string())
                .collect(),
            viewport: accessibility::Viewport {
                width: 1365,
                height: 768,
            },
            preflight_elements: Some(12),
            selected_rules: vec!["image-alt".into()],
            selected_rules_truncated: false,
            returned_rules: vec!["image-alt".into()],
            returned_rules_truncated: false,
            outcome: accessibility::OutcomeSummary {
                violation_rules: usize::from(kind == Some(accessibility::ResultKind::Violation)),
                incomplete_rules: usize::from(kind == Some(accessibility::ResultKind::NeedsReview)),
                pass_rules: 2,
                inapplicable_rules: 3,
            },
            coverage: accessibility::Coverage {
                elements_limit: accessibility::MAX_PREFLIGHT_ELEMENTS,
                preflight_elements: Some(12),
                rules_reported: kind.map(|_| 1),
                rules_retained: usize::from(kind.is_some()),
                nodes_reported: kind.map(|_| nodes),
                nodes_retained: if kind.is_some() { nodes } else { 0 },
                occurrences_reported: kind.map(|_| nodes),
                occurrences_retained: if kind.is_some() { nodes } else { 0 },
                payload_bytes: 1024,
                ..Default::default()
            },
            rules,
            payload_bytes: 1024,
        };
        Arc::new(accessibility::Report::from_scan(scan, budget))
    }

    fn accessibility_scene(state: &mut State) -> Arc<accessibility::Budget> {
        state.pages = crawl::sample_pages().into_iter().take(3).collect();
        state.accessibility_budget = Arc::new(accessibility::Budget::default());
        let budget = state.accessibility_budget.clone();
        state.pages[0].accessibility = accessibility_report_for_test(
            &budget,
            &state.pages[0].url.clone(),
            Some(accessibility::ResultKind::Violation),
            2,
            "<img class=\"hero\">\n",
        );
        state.pages[1].accessibility = accessibility_report_for_test(
            &budget,
            &state.pages[1].url.clone(),
            Some(accessibility::ResultKind::NeedsReview),
            1,
            "<span>",
        );
        state.pages[2].accessibility = Arc::new(accessibility::Report::requires_browser(
            state.pages[2].url.clone(),
            accessibility::Viewport {
                width: 1365,
                height: 768,
            },
        ));
        state.accessibility_checked = true;
        state.tab = Tab::Internal;
        state.phase = RunPhase::Completed;
        state.internal_view = InternalView::Accessibility;
        state.accessibility_view = AccessibilityView::Pages;
        state.accessibility_pages_visible = vec![2, 0, 1];
        state.view_counts = ViewCounts {
            total: 3,
            findings: 1,
            incomplete: 2,
        };
        budget
    }

    #[test]
    fn accessibility_coverage_export_keeps_unavailable_pages_and_frozen_order() {
        let mut state = init();
        let budget = accessibility_scene(&mut state);
        let source = accessibility_export_source(&state).expect("coverage source");
        let estimate = estimate_accessibility_export_bytes(&source);
        assert!(estimate <= budget.remaining());
        let (headers, rows) = accessibility_export_rows(&source, estimate, &AtomicBool::new(false))
            .expect("coverage rows fit the estimate");
        assert_eq!(rows.len(), 3, "every visible page appears in coverage");
        assert_eq!(
            rows.iter().map(|row| row[0].as_str()).collect::<Vec<_>>(),
            vec![
                state.pages[2].url.as_str(),
                state.pages[0].url.as_str(),
                state.pages[1].url.as_str()
            ],
            "the frozen visible order is preserved"
        );
        assert_eq!(rows[0][1], "Requires Browser mode");
        assert_eq!(rows[1][8], "2");
        assert_eq!(rows[1][9], "0");
        assert_eq!(rows[2][8], "0");
        assert_eq!(rows[2][9], "1");
        assert_eq!(
            rows[2][21], "yes",
            "completed needs-review scan has no violation"
        );
        assert!(!headers.is_empty());
        let header_refs = headers.iter().map(String::as_str).collect::<Vec<_>>();
        let csv = calmtoad::export::to_csv(&header_refs, &rows);
        assert!(
            csv.len() <= estimate,
            "encoded CSV {} <= estimate {estimate}",
            csv.len()
        );
        assert!(
            accessibility_export_rows(&source, estimate, &AtomicBool::new(true)).is_none(),
            "cancelling preparation returns no partial CSV"
        );
        assert!(
            accessibility_export_rows(&source, 64, &AtomicBool::new(false)).is_none(),
            "a runtime ceiling never returns a silently partial CSV"
        );
    }

    #[test]
    fn accessibility_rule_export_expands_occurrences_and_preserves_nested_targets() {
        let mut state = init();
        state.pages = crawl::sample_pages().into_iter().take(2).collect();
        state.accessibility_budget = Arc::new(accessibility::Budget::default());
        let budget = state.accessibility_budget.clone();
        state.pages[0].accessibility = accessibility_report_for_test(
            &budget,
            &state.pages[0].url.clone(),
            Some(accessibility::ResultKind::Violation),
            2,
            "<button title=\"x\">\n",
        );
        state.pages[1].accessibility = accessibility_report_for_test(
            &budget,
            &state.pages[1].url.clone(),
            Some(accessibility::ResultKind::Violation),
            1,
            "<img>",
        );
        // Preserve nested shadow/frame paths and a control character in a selector.
        let page0 = Arc::get_mut(&mut state.pages[0].accessibility).unwrap();
        page0.scan.rules[0].nodes[0].target =
            vec![vec!["#host".into(), "button".into()], vec!["#other".into()]];
        page0.scan.rules[0].nodes[1].target = vec![vec!["#nul\u{0}".into()]];
        state.internal_view = InternalView::Accessibility;
        state.accessibility_view = AccessibilityView::Rules;
        state.accessibility_rule_rows = vec![AccessibilityRuleRow {
            key: "image-alt|Violation".into(),
            rule_id: "image-alt".into(),
            kind: accessibility::ResultKind::Violation,
            title: "Images must have alternate text".into(),
            description: "Ensures every image has alternate text".into(),
            impact: accessibility::Impact::Critical,
            tags: vec!["wcag2a".into(), "wcag111".into()],
            help_url: "https://example.test/rules/image-alt".into(),
            nodes_reported: 3,
            nodes_truncated: false,
            fields_truncated: false,
            tags_truncated: false,
            affected: vec![0, 1],
            occurrences: vec![(0, 0, 0), (0, 0, 1), (1, 0, 0)],
        }];
        state.accessibility_rule_visible = vec![0];
        let source = accessibility_export_source(&state).expect("rule source");
        let estimate = estimate_accessibility_export_bytes(&source);
        let (headers, rows) = accessibility_export_rows(&source, estimate, &AtomicBool::new(false))
            .expect("occurrence rows fit");
        assert_eq!(rows.len(), 3, "every retained occurrence is exported");
        assert_eq!(rows[0][0], state.pages[0].url);
        assert_eq!(rows[2][0], state.pages[1].url);
        assert_eq!(
            rows[0][7], r##"[["#host","button"],["#other"]]"##,
            "nested target arrays stay structural"
        );
        assert!(
            rows[1][7].contains(r"\u0000"),
            "control characters in selectors are JSON-escaped"
        );
        assert!(rows[0][9].contains('\n'), "element text is not markup");
        let header_refs = headers.iter().map(String::as_str).collect::<Vec<_>>();
        let csv = calmtoad::export::to_csv(&header_refs, &rows);
        assert!(
            csv.len() <= estimate,
            "encoded CSV {} <= estimate {estimate}",
            csv.len()
        );
        assert_eq!(rows[0][1], "image-alt");
        assert_eq!(rows[0][2], "Violation");
        assert_eq!(rows[0][13], "3", "rule nodes reported for the group");
    }

    #[test]
    fn accessibility_occurrence_export_carries_page_limitation_provenance() {
        let mut state = init();
        state.pages = crawl::sample_pages().into_iter().take(1).collect();
        state.accessibility_budget = Arc::new(accessibility::Budget::default());
        let budget = state.accessibility_budget.clone();
        state.pages[0].accessibility = accessibility_report_for_test(
            &budget,
            &state.pages[0].url.clone(),
            Some(accessibility::ResultKind::Violation),
            1,
            "<img>",
        );
        {
            let report = Arc::get_mut(&mut state.pages[0].accessibility).expect("unique report");
            report.scan.state = accessibility::ExecutionState::Partial;
            report.scan.reason =
                "Some accessibility nodes were dropped by a documented bound".into();
            report.scan.coverage.nodes_truncated = true;
            report.scan.coverage.notes =
                vec!["Projection reached the documented node bound".into()];
        }
        state.internal_view = InternalView::Accessibility;
        state.accessibility_view = AccessibilityView::Rules;
        state.accessibility_rule_rows = vec![AccessibilityRuleRow {
            key: "image-alt|Violation".into(),
            rule_id: "image-alt".into(),
            kind: accessibility::ResultKind::Violation,
            title: "Images must have alternate text".into(),
            description: "Ensures every image has alternate text".into(),
            impact: accessibility::Impact::Critical,
            tags: vec!["wcag2a".into(), "wcag111".into()],
            help_url: "https://example.test/rules/image-alt".into(),
            nodes_reported: 1,
            nodes_truncated: true,
            fields_truncated: false,
            tags_truncated: false,
            affected: vec![0],
            occurrences: vec![(0, 0, 0)],
        }];
        state.accessibility_rule_visible = vec![0];
        let source = accessibility_export_source(&state).expect("rule source");
        let estimate = estimate_accessibility_export_bytes(&source);
        let (headers, rows) = accessibility_export_rows(&source, estimate, &AtomicBool::new(false))
            .expect("limited occurrence rows fit");
        let column = |name: &str| {
            headers
                .iter()
                .position(|header| header == name)
                .unwrap_or_else(|| panic!("missing {name} header"))
        };
        assert_eq!(rows.len(), 1, "the retained violation still exports");
        let row = &rows[0];
        assert_eq!(row[column("PAGE EXECUTION")], "Partial");
        assert_eq!(
            row[column("PAGE REASON")],
            "Some accessibility nodes were dropped by a documented bound"
        );
        assert_eq!(row[column("PAGE COVERAGE LIMITED")], "yes");
        assert_eq!(row[column("PAGE RULES TRUNCATED")], "");
        assert_eq!(row[column("PAGE NODES TRUNCATED")], "yes");
        assert_eq!(row[column("PAGE BUDGET LIMITED")], "");
        assert_eq!(row[column("PAGE RUN LIMITED")], "");
        assert_eq!(row[column("PAGE PAYLOAD LIMITED")], "");
        assert_eq!(
            row[column("PAGE COVERAGE NOTES")],
            "Projection reached the documented node bound"
        );
    }

    #[test]
    fn cancelled_accessibility_export_keeps_the_lease_until_the_paused_worker_drops() {
        let mut state = init();
        let budget = accessibility_scene(&mut state);
        let before = budget.used();
        let gate = Arc::new(WorkerGate::closed());
        assert!(start_accessibility_export_with_gate(
            &mut state,
            Some(gate.clone())
        ));
        for _ in 0..500 {
            if gate.has_entered() {
                break;
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        assert!(
            gate.has_entered(),
            "the export worker reaches its allocation"
        );
        let reserved = budget.used();
        assert!(reserved > before);
        let job = state
            .accessibility_export_job
            .take()
            .expect("export job is queued");
        job.cancel.store(true, Ordering::Relaxed);
        drop(job);
        assert_eq!(
            budget.used(),
            reserved,
            "dropping the UI job must not release worker-owned rows or CSV"
        );
        gate.open();
        let mut released = false;
        for _ in 0..500 {
            if budget.used() < reserved {
                released = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        assert!(
            released,
            "the export reservation releases when the cancelled worker drops"
        );
    }

    #[test]
    fn accessibility_filters_keep_violations_review_and_off_scans_distinct() {
        let mut state = init();
        accessibility_scene(&mut state);
        let mut off = crawl::sample_pages().into_iter().nth(3).unwrap();
        off.accessibility = Arc::new(accessibility::Report::not_requested());
        state.pages.push(off);
        let facts = state
            .pages
            .iter()
            .enumerate()
            .map(|(index, page)| (index, page.accessibility.clone()))
            .collect::<Vec<_>>();
        let cancel = AtomicBool::new(false);
        let findings = compute_accessibility_outcome(
            AccessibilityView::Pages,
            1,
            0,
            facts.len(),
            facts.clone(),
            "",
            CheckFilter::Findings,
            &("url".into(), SortDir::Ascending),
            &cancel,
        )
        .expect("pages findings");
        assert_eq!(findings.pages_visible, vec![0]);
        let incomplete = compute_accessibility_outcome(
            AccessibilityView::Pages,
            1,
            0,
            facts.len(),
            facts.clone(),
            "",
            CheckFilter::Incomplete,
            &("url".into(), SortDir::Ascending),
            &cancel,
        )
        .expect("pages incomplete");
        assert_eq!(
            incomplete.pages_visible.len(),
            2,
            "needs-review and Requires Browser are incomplete; an off scan is not"
        );
        assert!(incomplete.pages_visible.contains(&1));
        assert!(incomplete.pages_visible.contains(&2));
        let rules = compute_accessibility_outcome(
            AccessibilityView::Rules,
            1,
            0,
            facts.len(),
            facts.clone(),
            "",
            CheckFilter::All,
            &("rule".into(), SortDir::Ascending),
            &cancel,
        )
        .expect("rule groups");
        assert_eq!(rules.counts.total, 2);
        assert_eq!(rules.counts.findings, 1);
        assert_eq!(rules.counts.incomplete, 1);
        assert_eq!(rules.rule_visible.len(), 2);
        let violation = &rules.rule_rows[0];
        assert_eq!(violation.kind, accessibility::ResultKind::Violation);
        assert_eq!(violation.affected.len(), 1, "unique affected URLs");
        assert_eq!(violation.occurrences.len(), 2, "distinct occurrences");
        let review = &rules.rule_rows[1];
        assert_eq!(review.kind, accessibility::ResultKind::NeedsReview);
        assert_eq!(review.affected.len(), 1);
        assert_eq!(review.occurrences.len(), 1);
        let matched = compute_accessibility_outcome(
            AccessibilityView::Rules,
            1,
            0,
            facts.len(),
            facts.clone(),
            "img class",
            CheckFilter::All,
            &("rule".into(), SortDir::Ascending),
            &cancel,
        )
        .expect("rule search");
        assert_eq!(
            matched.rule_visible.len(),
            1,
            "field-wise selector/HTML search"
        );
        let absent = compute_accessibility_outcome(
            AccessibilityView::Rules,
            1,
            0,
            facts.len(),
            facts,
            "not-present-anywhere",
            CheckFilter::All,
            &("rule".into(), SortDir::Ascending),
            &cancel,
        )
        .expect("rule search miss");
        assert!(absent.rule_visible.is_empty());
    }

    #[test]
    fn occurrence_capped_accessibility_ledger_keeps_pages_rules_and_csv_attribution() {
        let mut state = init();
        state.pages = crawl::sample_pages().into_iter().take(2).collect();
        let budget = Arc::new(accessibility::Budget::default());
        assert!(budget.try_reserve(0, accessibility::MAX_RUN_OCCURRENCES));
        state.accessibility_budget = budget.clone();
        for page in state.pages.iter_mut().take(2) {
            let url = page.url.clone();
            page.accessibility = accessibility_report_for_test(
                &budget,
                &url,
                Some(accessibility::ResultKind::Violation),
                2,
                "<img>",
            );
            assert_eq!(
                page.accessibility.state(),
                accessibility::ExecutionState::Limited
            );
            assert!(
                page.accessibility.scan.coverage.budget_limited,
                "the regression uses the exhausted-ledger path"
            );
        }
        let facts = state
            .pages
            .iter()
            .enumerate()
            .map(|(index, page)| (index, page.accessibility.clone()))
            .collect::<Vec<_>>();
        let cancel = AtomicBool::new(false);

        let pages = compute_accessibility_outcome(
            AccessibilityView::Pages,
            1,
            0,
            facts.len(),
            facts.clone(),
            "",
            CheckFilter::Findings,
            &("url".into(), SortDir::Ascending),
            &cancel,
        )
        .expect("pages findings");
        assert_eq!(pages.pages_visible, vec![0, 1]);
        assert_eq!(pages.counts.findings, 2);
        for page in &state.pages {
            assert!(page.accessibility.is_finding());
            assert_eq!(page.accessibility.violation_occurrences(), 2);
        }

        let rules = compute_accessibility_outcome(
            AccessibilityView::Rules,
            1,
            0,
            facts.len(),
            facts,
            "",
            CheckFilter::Findings,
            &("rule".into(), SortDir::Ascending),
            &cancel,
        )
        .expect("rule groups");
        assert_eq!(rules.rule_rows.len(), 1);
        let rule = &rules.rule_rows[0];
        assert_eq!(rule.affected, vec![0, 1], "known pages stay attributed");
        assert!(
            rule.occurrences.is_empty(),
            "node rows were removed by the ledger"
        );
        assert!(rule.nodes_truncated);
        assert_eq!(rule.nodes_reported, 4);
        assert_eq!(accessibility_rule_occurrence_count(rule), 4);
        assert_eq!(rules.counts.findings, 1);

        state.internal_view = InternalView::Accessibility;
        state.accessibility_view = AccessibilityView::Rules;
        state.accessibility_rule_rows = rules.rule_rows;
        state.accessibility_rule_visible = vec![0];
        let source = accessibility_export_source(&state).expect("limited rule source");
        let estimate = estimate_accessibility_export_bytes(&source);
        let (headers, rows) = accessibility_export_rows(&source, estimate, &AtomicBool::new(false))
            .expect("limited summary rows fit");
        let column = |name: &str| {
            headers
                .iter()
                .position(|header| header == name)
                .unwrap_or_else(|| panic!("missing {name} header"))
        };
        assert_eq!(rows.len(), 2, "one explicit summary row per known page");
        assert_eq!(rows[0][column("URL")], state.pages[0].url);
        assert_eq!(rows[1][column("URL")], state.pages[1].url);
        for row in &rows {
            assert_eq!(row[column("RULE ID")], "image-alt");
            assert_eq!(row[column("ORDINAL")], "");
            assert_eq!(row[column("TARGET")], "");
            assert_eq!(row[column("ELEMENT HTML")], "");
            assert_eq!(row[column("PAGE EXECUTION")], "Limited");
            assert_eq!(row[column("PAGE COVERAGE LIMITED")], "yes");
            assert_eq!(row[column("PAGE BUDGET LIMITED")], "yes");
            assert_eq!(row[column("PAGE RUN LIMITED")], "yes");
        }
    }

    fn accessibility_50k_state() -> State {
        let mut state = init();
        state.accessibility_budget = Arc::new(accessibility::Budget::default());
        let budget = state.accessibility_budget.clone();
        let sample = crawl::sample_pages();
        let report = accessibility_report_for_test(
            &budget,
            "https://example.com/accessibility",
            Some(accessibility::ResultKind::Violation),
            3,
            "<img>",
        );
        let mut pages = Vec::with_capacity(50_000);
        for index in 0..50_000 {
            let mut page = sample[index % sample.len()].clone();
            page.url = format!("https://example.com/page-{index}");
            page.accessibility = report.clone();
            pages.push(page);
        }
        state.pages = pages;
        state
    }

    #[test]
    fn accessibility_refresh_snapshot_keeps_50k_page_indices_and_ledger_estimate() {
        let state = accessibility_50k_state();
        let (facts, snapshot_bytes) = accessibility_snapshot(&state.pages, 12);
        assert_eq!(facts.len(), 50_000);
        assert_eq!(facts.first().map(|(index, _)| *index), Some(0));
        assert_eq!(facts.last().map(|(index, _)| *index), Some(49_999));
        assert_eq!(
            facts[12_345].1.scan.coverage.occurrences_retained, 3,
            "the retained report pointer is preserved"
        );
        assert!(
            snapshot_bytes >= 50_000 * 32 + 50_000 * 3 * 24,
            "the ledger estimate covers page facts and retained occurrences"
        );
    }

    #[test]
    #[ignore = "local 50k accessibility refresh measurement"]
    fn accessibility_50k_refresh_snapshot_stays_under_eight_ms() {
        let state = accessibility_50k_state();
        let mut samples = Vec::with_capacity(9);
        for _ in 0..9 {
            let started = Instant::now();
            let (facts, snapshot_bytes) = accessibility_snapshot(&state.pages, 0);
            let elapsed = started.elapsed();
            std::hint::black_box(&facts);
            std::hint::black_box(snapshot_bytes);
            assert_eq!(facts.len(), 50_000);
            samples.push(elapsed);
        }
        samples.sort();
        let p50 = samples[samples.len() / 2];
        let p95 = samples[(samples.len() * 95 / 100).min(samples.len() - 1)];
        eprintln!(
            "accessibility 50k refresh snapshot: p50 {p50:?}, p95 {p95:?}, max {:?}",
            samples[samples.len() - 1]
        );
        assert!(
            p95 < Duration::from_millis(8),
            "normal 50k-page accessibility refresh prep must stay under 8 ms: p95 {p95:?}"
        );
    }

    #[test]
    fn exhausted_accessibility_ledger_keeps_pages_and_reports_limited_rules() {
        let mut state = init();
        state.pages = crawl::sample_pages().into_iter().take(2).collect();
        let budget = Arc::new(accessibility::Budget::default());
        assert!(budget.try_reserve(accessibility::BUDGET_BYTES, 0));
        state.accessibility_budget = budget.clone();
        for page in state.pages.iter_mut().take(2) {
            let url = page.url.clone();
            page.accessibility = accessibility_report_for_test(
                &budget,
                &url,
                Some(accessibility::ResultKind::Violation),
                2,
                "<img>",
            );
            assert!(
                page.accessibility.scan.rules.is_empty(),
                "full exhaustion retains no uncharged rule vectors"
            );
        }
        let facts = state
            .pages
            .iter()
            .enumerate()
            .map(|(index, page)| (index, page.accessibility.clone()))
            .collect::<Vec<_>>();
        let cancel = AtomicBool::new(false);
        let pages = compute_accessibility_outcome(
            AccessibilityView::Pages,
            1,
            0,
            facts.len(),
            facts.clone(),
            "",
            CheckFilter::Findings,
            &("url".into(), SortDir::Ascending),
            &cancel,
        )
        .expect("pages findings");
        assert_eq!(pages.pages_visible, vec![0, 1]);
        assert_eq!(pages.counts.findings, 2);
        for page in &state.pages {
            assert_eq!(page.accessibility.violation_occurrences(), 2);
            assert_eq!(
                page.accessibility.state(),
                accessibility::ExecutionState::Limited
            );
        }

        let rules = compute_accessibility_outcome(
            AccessibilityView::Rules,
            1,
            0,
            facts.len(),
            facts,
            "",
            CheckFilter::Findings,
            &("rule".into(), SortDir::Ascending),
            &cancel,
        )
        .expect("rules outcome");
        assert!(rules.rule_rows.is_empty(), "no fabricated rule groups");
        assert_eq!(rules.counts.findings, 0);
        assert!(
            rules
                .limited
                .as_deref()
                .is_some_and(|reason| reason.contains("run evidence cap")),
            "Rules must explain that detail was dropped: {:?}",
            rules.limited
        );
        state.accessibility_index_limited = rules.limited;
        assert!(state.accessibility_index_limited.is_some());

        state.internal_view = InternalView::Accessibility;
        state.accessibility_view = AccessibilityView::Pages;
        state.accessibility_pages_visible = pages.pages_visible;
        let source = accessibility_export_source(&state).expect("pages coverage source");
        let estimate = estimate_accessibility_export_bytes(&source);
        let (headers, rows) = accessibility_export_rows(&source, estimate, &AtomicBool::new(false))
            .expect("pages coverage rows fit");
        let column = |name: &str| {
            headers
                .iter()
                .position(|header| header == name)
                .unwrap_or_else(|| panic!("missing {name} header"))
        };
        assert_eq!(rows.len(), 2);
        for row in &rows {
            assert_eq!(row[column("VIOLATION OCCURRENCES")], "2");
            assert_eq!(row[column("COVERAGE LIMITED")], "yes");
            assert_eq!(row[column("RULES RETAINED")], "0");
        }
    }

    #[test]
    fn accessibility_views_fit_the_minimum_window_in_pages_and_rules() {
        let mut state = init();
        accessibility_scene(&mut state);
        let mut rt = test_runtime(state);
        rt.frame(0.016);
        let mut narrow = Runtime::new(
            rt.state,
            view,
            (880.0, 560.0),
            Env {
                system_dark: true,
                scale: 1.0,
            },
        );
        narrow.frame(0.016);
        assert!(narrow.find("internal-menu").is_some());
        assert!(narrow.find("accessibility-pages").is_some());
        assert!(narrow.find("accessibility-rules").is_some());
        for key in ["export-csv", "copy-urls", "details-toggle"] {
            let (x, _) = narrow.find(key).unwrap_or_else(|| panic!("{key} missing"));
            assert!(x < 880.0, "{key} sits outside the 880px window at x={x}");
        }
        click_key(&mut narrow, "accessibility-rules");
        assert_eq!(narrow.state.accessibility_view, AccessibilityView::Rules);
        narrow.frame(0.016);
        assert!(narrow.find("export-csv").is_some());
        let _ = pump_accessibility_view(&mut narrow.state);
        narrow.frame(0.016);
    }

    fn pump_accessibility_view(state: &mut State) -> bool {
        for _ in 0..200 {
            if poll_accessibility_view(state) {
                return true;
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        false
    }

    #[test]
    fn accessibility_scenes_render_at_both_review_sizes_and_themes() {
        for (scene_index, scene) in [
            scene_accessibility_pages as fn(&mut State),
            scene_accessibility_rules,
            scene_accessibility_partial,
            scene_accessibility_off,
        ]
        .into_iter()
        .enumerate()
        {
            for (width, height) in [(880.0, 560.0), (1180.0, 740.0)] {
                for dark in [true, false] {
                    let mut state = init();
                    scene(&mut state);
                    let mut rt = Runtime::new(
                        state,
                        view,
                        (width, height),
                        Env {
                            system_dark: dark,
                            scale: 1.0,
                        },
                    );
                    rt.frame(0.016);
                    assert!(
                        rt.find("internal-menu").is_some(),
                        "scene controls render at {width}x{height}"
                    );
                    assert!(rt.find("accessibility-pages").is_some());
                    assert!(rt.find("export-csv").is_some());
                    if rt.state.details_open {
                        assert!(
                            rt.find("accessibility-detail-body").is_some(),
                            "scene {scene_index} at {width}x{height} dark={dark} visible={} selected={:?}",
                            visible_len(&rt.state),
                            rt.state.view().selected
                        );
                    }
                }
            }
        }
    }
    #[test]
    fn internal_view_menu_fits_the_minimum_window() {
        let mut state = init();
        load_sample(&mut state);
        state.internal_view = InternalView::Urls;
        switch_tab(&mut state, Tab::Internal);
        let mut rt = test_runtime(state);
        rt.frame(0.016);
        let mut narrow = Runtime::new(
            rt.state,
            view,
            (880.0, 560.0),
            Env {
                system_dark: true,
                scale: 1.0,
            },
        );
        narrow.frame(0.016);
        for key in [
            "internal-accessibility",
            "export-csv",
            "copy-urls",
            "details-toggle",
        ] {
            let (x, _) = narrow.find(key).unwrap_or_else(|| panic!("{key} missing"));
            assert!(x < 880.0, "{key} sits outside the 880px window at x={x}");
        }
    }

    fn list_test_entry(
        source_row: u64,
        original: &str,
        outcome: ListOutcome,
        reason: &str,
    ) -> url_list::Entry {
        url_list::Entry {
            source_row,
            original: original.into(),
            normalized: original.into(),
            outcome,
            reason: reason.into(),
            status: if outcome == ListOutcome::Checked {
                200
            } else {
                0
            },
            final_url: if outcome == ListOutcome::Checked {
                original.into()
            } else {
                String::new()
            },
            duplicate_of: None,
        }
    }

    fn wait_for_list_preview(state: &mut State) {
        let deadline = Instant::now() + Duration::from_secs(10);
        while state.list_preview_job.is_some() && Instant::now() < deadline {
            let _ = poll_list_preview(state);
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(
            state.list_preview_job.is_none(),
            "list preview did not finish"
        );
    }

    #[test]
    fn list_preview_parses_off_thread_and_keeps_a_prior_draft_on_file_error() {
        let mut state = init();
        state.list_mode = true;
        state.url.replace_text("https://example.com/");
        state
            .list_input
            .replace_text("https://example.com/a\nhttps://cdn.example.com/out\n");
        start_list_paste_preview(&mut state);
        wait_for_list_preview(&mut state);
        let preview = state.list_preview.as_ref().expect("preview");
        assert_eq!(preview.eligible, 1);
        assert_eq!(preview.out_of_scope, 1);
        assert!(list_can_start(&state));
        assert!(validate_start(&state).is_ok());

        let path =
            std::env::temp_dir().join(format!("calmtoad-list-preview-{}.csv", std::process::id()));
        std::fs::write(&path, "Name,Address\npage,https://example.com/a\n").expect("write fixture");
        handle_list_file_choice(&mut state, Ok(Some(path.clone())));
        wait_for_list_preview(&mut state);
        let _ = std::fs::remove_file(path);
        assert!(
            state
                .list_preview_error
                .as_deref()
                .is_some_and(|error| error.contains("named URL")),
            "{:?}",
            state.list_preview_error
        );
        assert_eq!(
            state.list_preview.as_ref().map(|preview| preview.eligible),
            Some(1),
            "the prior draft is retained"
        );
        assert!(
            state.list_input.text.contains("https://example.com/a"),
            "a failed import must not clear the pasted draft"
        );
        assert!(list_can_start(&state));
        assert!(validate_start(&state).is_ok());
        let mut rt = test_runtime(state);
        rt.frame(0.016);
        assert!(rt.find("list-error").is_some());
        assert!(rt.find("list-summary").is_some());
        assert!(rt.find("setup-error").is_none());
        assert!(rt.state.list_input.text.contains("https://example.com/a"));
    }

    #[test]
    fn choose_list_file_preserves_pasted_draft_across_a_failed_dialog_import() {
        let mut state = init();
        state.list_mode = true;
        state.url.replace_text("https://example.com/");
        state
            .list_input
            .replace_text("https://example.com/a\nhttps://cdn.example.com/out\n");
        start_list_paste_preview(&mut state);
        wait_for_list_preview(&mut state);
        assert_eq!(
            state.list_preview.as_ref().map(|preview| preview.eligible),
            Some(1)
        );
        let prior_label = state.list_file_label.clone();
        let prior_total = state.list_preview.as_ref().map(|preview| preview.total());

        let bad =
            std::env::temp_dir().join(format!("calmtoad-choose-bad-{}.csv", std::process::id()));
        std::fs::write(&bad, "Name,Address\npage,https://example.com/a\n").expect("bad fixture");
        let mut rt = test_runtime(state);
        rt.frame(0.016);
        click_key(&mut rt, "list-load");
        let (kind, _) = rt.file_dialog().expect("URL-list picker opened");
        assert_eq!(kind, rune::file_dialog::FileDialogKind::Open);
        rt.resolve_file_dialog(Some(bad.clone()))
            .expect("resolve URL-list picker");
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            rt.frame(0.016);
            let _ = poll_list_preview(&mut rt.state);
            if rt.state.list_preview_job.is_none() {
                break;
            }
            assert!(Instant::now() < deadline, "list preview did not finish");
            std::thread::sleep(Duration::from_millis(5));
        }
        let _ = std::fs::remove_file(bad);
        assert!(
            rt.state
                .list_preview_error
                .as_deref()
                .is_some_and(|error| error.contains("named URL")),
            "{:?}",
            rt.state.list_preview_error
        );
        assert_eq!(
            rt.state.list_input.text,
            "https://example.com/a\nhttps://cdn.example.com/out\n"
        );
        assert_eq!(rt.state.list_file_label, prior_label);
        assert_eq!(
            rt.state
                .list_preview
                .as_ref()
                .map(|preview| preview.total()),
            prior_total
        );
        assert!(list_can_start(&rt.state));
        let mut fresh = test_runtime(rt.state);
        fresh.frame(0.016);
        assert!(fresh.find("list-error").is_some());
    }

    #[test]
    fn failed_file_import_keeps_prior_file_draft_and_source_label() {
        let mut state = init();
        state.list_mode = true;
        state.url.replace_text("https://example.com/");
        let dir = std::env::temp_dir();
        let good = dir.join(format!("calmtoad-good-list-{}.csv", std::process::id()));
        let bad = dir.join(format!("calmtoad-bad-list-{}.csv", std::process::id()));
        std::fs::write(&good, "URL\nhttps://example.com/a\n").expect("good fixture");
        handle_list_file_choice(&mut state, Ok(Some(good.clone())));
        wait_for_list_preview(&mut state);
        assert!(state.list_preview_error.is_none());
        let prior_label = state.list_file_label.clone();
        assert!(prior_label.contains("calmtoad-good-list-"));
        let prior_total = state.list_preview.as_ref().map(|preview| preview.total());

        std::fs::write(&bad, "Name,Address\npage,https://example.com/a\n").expect("bad fixture");
        handle_list_file_choice(&mut state, Ok(Some(bad.clone())));
        wait_for_list_preview(&mut state);
        let _ = std::fs::remove_file(good);
        let _ = std::fs::remove_file(bad);
        assert!(state.list_preview_error.is_some());
        assert_eq!(state.list_file_label, prior_label);
        assert_eq!(
            state.list_preview.as_ref().map(|preview| preview.total()),
            prior_total
        );
        assert!(list_can_start(&state));
        let mut rt = test_runtime(state);
        rt.frame(0.016);
        assert!(rt.find("list-error").is_some());
        assert_eq!(rt.state.list_file_label, prior_label);
        assert!(list_can_start(&rt.state));
    }

    fn wait_for_list_prepare(state: &mut State) {
        let deadline = Instant::now() + Duration::from_secs(10);
        while state.list_prepare.is_some() && Instant::now() < deadline {
            let _ = poll_list_prepare(state);
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(
            state.list_prepare.is_none(),
            "coverage preparation did not finish"
        );
    }

    #[test]
    fn list_prepare_builds_indexed_coverage_off_thread_and_applies_pending_checks() {
        let mut state = init();
        state.list_mode = true;
        state.url.replace_text("https://example.com/");
        state.list_view.sort = ("source".into(), SortDir::Descending);
        let scope = url_list::Scope::from_seed("https://example.com/").expect("scope");
        let preview = Arc::new(
            url_list::parse_paste(
                "https://example.com/a\nhttps://example.com/b\nhttps://cdn.example.com/c\n",
                &scope,
            )
            .expect("preview"),
        );
        state.list_preview = Some(preview.clone());
        state.list_preview_scope = "https://example.com/".into();
        state.list_preview_dirty = false;
        start_list_prepare(&mut state, preview);
        let first_row = 1_u64;
        state.list_pending_checks.push(ListCheck {
            source_row: first_row,
            outcome: ListOutcome::Checked,
            reason: "HTTP 200".into(),
            status: 200,
            final_url: "https://example.com/a".into(),
        });
        wait_for_list_prepare(&mut state);
        assert_eq!(state.list_coverage.len(), 3);
        assert_eq!(state.list_index.get(&first_row), Some(&0));
        assert_eq!(state.list_search_index.len(), 3);
        assert_eq!(state.list_row_keys.len(), 3);
        assert_eq!(state.list_visible, vec![2, 1, 0]);
        assert_eq!(state.list_coverage[0].outcome, ListOutcome::Checked);
        assert!(state.list_pending_checks.is_empty());
        assert!(apply_list_check(
            &mut state,
            &ListCheck {
                source_row: 2,
                outcome: ListOutcome::Failed,
                reason: "timeout".into(),
                status: 0,
                final_url: String::new(),
            }
        ));
        assert_eq!(state.list_coverage[1].outcome, ListOutcome::Failed);
    }

    #[test]
    fn list_prepare_50k_rows_builds_complete_indexed_state() {
        let mut state = init();
        state.list_mode = true;
        state.url.replace_text("https://example.com/");
        let scope = url_list::Scope::from_seed("https://example.com/").expect("scope");
        let mut text = String::with_capacity(2 * 1024 * 1024);
        for index in 0..50_000 {
            text.push_str(&format!("https://example.com/page-{index}\n"));
        }
        let preview = Arc::new(url_list::parse_paste(&text, &scope).expect("50k preview"));
        assert_eq!(preview.total(), 50_000);
        state.list_preview = Some(preview.clone());
        state.list_preview_scope = "https://example.com/".into();
        state.list_preview_dirty = false;
        start_list_prepare(&mut state, preview);
        wait_for_list_prepare(&mut state);
        assert_eq!(state.list_coverage.len(), 50_000);
        assert_eq!(state.list_index.len(), 50_000);
        assert_eq!(state.list_search_index.len(), 50_000);
        assert_eq!(state.list_row_keys.len(), 50_000);
        assert_eq!(state.list_visible.len(), 50_000);
        assert_eq!(state.list_row_keys.first().map(String::as_str), Some("1"));
        assert_eq!(
            state.list_row_keys.last().map(String::as_str),
            Some("50000")
        );
        let last = ListCheck {
            source_row: 50_000,
            outcome: ListOutcome::Checked,
            reason: "HTTP 200".into(),
            status: 200,
            final_url: "https://example.com/page-49999".into(),
        };
        assert!(apply_list_check(&mut state, &last));
        assert_eq!(
            state.list_coverage.last().map(|entry| entry.outcome),
            Some(ListOutcome::Checked)
        );
    }

    #[test]
    fn coverage_table_filters_sorts_and_exports_visible_rows() {
        let mut state = init();
        state.list_mode = true;
        state.tab = Tab::Coverage;
        state.list_coverage = vec![
            list_test_entry(
                1,
                "https://example.com/beta",
                ListOutcome::Checked,
                "HTTP 200",
            ),
            list_test_entry(
                2,
                "https://example.com/alpha",
                ListOutcome::Failed,
                "=SUM(A1:A2)",
            ),
            list_test_entry(
                3,
                "https://example.com/gamma",
                ListOutcome::Blocked,
                "robots.txt disallows this URL",
            ),
        ];
        state.list_search_index = state.list_coverage.iter().map(list_search_text).collect();
        state.list_row_keys = state
            .list_coverage
            .iter()
            .map(|entry| entry.source_row.to_string())
            .collect();
        state.list_view.filter = CheckFilter::Findings;
        refresh_list_visible_forced(&mut state);
        assert_eq!(state.list_visible, vec![1, 2]);

        state.list_view.filter = CheckFilter::All;
        state.list_view.sort = ("source".into(), SortDir::Descending);
        refresh_list_visible_forced(&mut state);
        assert_eq!(state.list_visible, vec![2, 1, 0]);

        state.list_view.query.replace_text("beta");
        refresh_list_visible_forced(&mut state);
        assert_eq!(state.list_visible, vec![0]);
        let rows = state
            .list_visible
            .iter()
            .map(|index| url_list::csv_row(&state.list_coverage[*index]))
            .collect::<Vec<_>>();
        let csv = calmtoad::export::to_csv(url_list::CSV_HEADERS, &rows);
        assert!(csv.starts_with("\"SOURCE ROW\",\"ORIGINAL VALUE\""));
        assert!(csv.contains("\"https://example.com/beta\""));
        assert!(!csv.contains("alpha"));

        // The exported rows are owned copies; starting a later run cannot mutate them.
        let frozen = rows.clone();
        state.list_coverage.clear();
        assert_eq!(frozen[0][1], "https://example.com/beta");
    }

    #[test]
    fn url_list_scene_renders_coverage_input_and_export_controls() {
        let mut state = init();
        scene_url_list(&mut state);
        assert!(state.list_mode);
        assert_eq!(state.tab, Tab::Coverage);
        assert_eq!(visible_len(&state), state.list_coverage.len());
        assert!(
            state
                .list_coverage
                .iter()
                .any(|entry| entry.outcome == ListOutcome::Checked)
        );
        assert!(
            state
                .list_coverage
                .iter()
                .any(|entry| entry.outcome == ListOutcome::Blocked)
        );
        let mut rt = test_runtime(state);
        rt.frame(0.016);
        for key in [
            "list-input",
            "list-preview",
            "list-load",
            "coverage-summary",
            "tab-coverage",
            "export-csv",
        ] {
            assert!(rt.find(key).is_some(), "{key} missing");
        }
    }

    #[test]
    fn list_mode_renders_input_and_preview_actions_offline() {
        let mut state = init();
        state.list_mode = true;
        let mut rt = test_runtime(state);
        rt.frame(0.016);
        assert!(rt.find("mode-list").is_some());
        assert!(rt.find("list-input").is_some());
        assert!(rt.find("list-preview").is_some());
        assert!(rt.find("list-load").is_some());
        assert!(rt.find("crawl").is_some());
        assert!(rt.find("depth-limit").is_none());
    }
}
