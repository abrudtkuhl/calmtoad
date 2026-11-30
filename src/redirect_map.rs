//! Redirect-map validation for migrations.
//!
//! A redirect map is an explicit CSV of old and expected URLs. Unlike a URL-list audit it is
//! not scoped to one site: old URLs may move to another host. The engine requests only the
//! unique valid old URLs, follows a fixed number of redirects, and records every hop. It never
//! discovers or schedules links.

use std::collections::{HashMap, HashSet};
use std::io::Read;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use url::Url;

use crate::crawl::{self, Robots, USER_AGENT};
use crate::links::MAX_REDIRECT_HOPS;
use crate::url_list::{self, InputFormat, MAX_INPUT_BYTES, MAX_RECORDS, MAX_URL_BYTES};

const MAX_ROBOTS_BYTES: u64 = 256 * 1024;

/// One CSV row's local validation state before any request is made.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InputState {
    Valid,
    Invalid,
    Identical,
    DuplicateSource,
    ConflictingDestination,
}

impl InputState {
    pub fn label(self) -> &'static str {
        match self {
            Self::Valid => "Valid",
            Self::Invalid => "Invalid URL",
            Self::Identical => "Identical source and destination",
            Self::DuplicateSource => "Duplicate source",
            Self::ConflictingDestination => "Conflicting destination",
        }
    }
}

/// The four validation verdicts plus the local-only state used by rows that are not requested.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Verdict {
    Passed,
    PassedWithWarnings,
    NeedsAttention,
    Unverified,
    NotChecked,
}

impl Verdict {
    pub fn label(self) -> &'static str {
        match self {
            Self::Passed => "Passed",
            Self::PassedWithWarnings => "Passed with warnings",
            Self::NeedsAttention => "Needs attention",
            Self::Unverified => "Unverified",
            Self::NotChecked => "Not checked",
        }
    }

    pub fn is_finding(self) -> bool {
        self == Self::NeedsAttention
    }

    pub fn is_incomplete(self) -> bool {
        self == Self::Unverified
    }
}

/// Why a row could not be verified. These are evidence gaps, never passes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UnverifiedKind {
    Timeout,
    Network,
    CrawlRestriction,
    Cancelled,
    HopLimit,
    NotStarted,
}

impl UnverifiedKind {
    pub fn label(self) -> &'static str {
        match self {
            Self::Timeout => "Timeout",
            Self::Network => "Network failure",
            Self::CrawlRestriction => "Crawl restriction",
            Self::Cancelled => "Cancelled",
            Self::HopLimit => "Redirect hop limit",
            Self::NotStarted => "Not started",
        }
    }
}

/// One request in the observed redirect chain.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Hop {
    pub url: String,
    pub status: u16,
    pub location: String,
    pub error: String,
}

/// One original input row and its current validation result.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Row {
    pub source_row: u64,
    pub old_original: String,
    pub expected_original: String,
    pub old_url: String,
    pub expected_url: String,
    pub input: InputState,
    pub input_reason: String,
    pub duplicate_of: Option<u64>,
    pub conflict_with: Option<u64>,
    pub verdict: Verdict,
    pub reason: String,
    pub final_url: String,
    pub final_status: u16,
    pub hops: Vec<Hop>,
    pub unverified: Option<UnverifiedKind>,
}

impl Row {
    /// A valid row that has not received an engine result yet.
    pub fn is_pending(&self) -> bool {
        self.input == InputState::Valid && self.verdict == Verdict::NotChecked
    }

    /// A local validation issue is finished, but is never a successful verdict.
    pub fn is_local_issue(&self) -> bool {
        self.input != InputState::Valid && self.verdict == Verdict::NotChecked
    }

    pub fn is_finding(&self) -> bool {
        self.verdict.is_finding() || self.is_local_issue()
    }

    pub fn is_incomplete(&self) -> bool {
        self.verdict.is_incomplete()
    }

    /// What the table and CSV show. Local validation states replace "Not checked" so an
    /// invalid or conflicting row can never read as a clean result.
    pub fn display_verdict(&self) -> &'static str {
        if self.is_local_issue() {
            self.input.label()
        } else {
            self.verdict.label()
        }
    }

    pub fn chain_text(&self) -> String {
        self.hops
            .iter()
            .map(|hop| {
                if hop.status == 0 {
                    format!("ERR {}", hop.url)
                } else {
                    format!("{} {}", hop.status, hop.url)
                }
            })
            .collect::<Vec<_>>()
            .join(" -> ")
    }
}

/// The full bounded preview. Every original input row is retained for export.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Preview {
    pub format: InputFormat,
    pub rows: Vec<Row>,
    pub valid: usize,
    pub invalid: usize,
    pub identical: usize,
    pub duplicate_source: usize,
    pub conflicting: usize,
}

impl Preview {
    pub fn total(&self) -> usize {
        self.rows.len()
    }

    pub fn has_valid(&self) -> bool {
        self.valid > 0
    }
}

/// A hard input error. The whole CSV is rejected before any request is made.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MapError {
    TooLarge { bytes: u64, limit: u64 },
    TooManyRecords { found: usize, limit: usize },
    NotUtf8,
    Empty,
    MissingHeaders,
    MultipleHeaders(&'static str),
    MalformedCsv { record: u64, detail: String },
    Io(String),
}

impl MapError {
    pub fn message(&self) -> String {
        match self {
            Self::TooLarge { bytes, limit } => format!(
                "Redirect map is {} ({bytes} bytes); the limit is {} ({limit} bytes).",
                bytes_label(*bytes),
                bytes_label(*limit)
            ),
            Self::TooManyRecords { found, limit } => {
                format!("Redirect map has {found} records; the limit is {limit}.")
            }
            Self::NotUtf8 => "Redirect map is not valid UTF-8 text.".into(),
            Self::Empty => "The redirect map is empty.".into(),
            Self::MissingHeaders => {
                "CSV needs one old_url column and one expected_url column.".into()
            }
            Self::MultipleHeaders(name) => {
                format!("CSV has more than one column named {name}; keep exactly one.")
            }
            Self::MalformedCsv { record, detail } => {
                format!("CSV record {record} is malformed: {detail}.")
            }
            Self::Io(detail) => format!("Could not read the redirect map: {detail}"),
        }
    }
}

impl From<url_list::ListError> for MapError {
    fn from(error: url_list::ListError) -> Self {
        match error {
            url_list::ListError::TooLarge { bytes, limit } => Self::TooLarge { bytes, limit },
            url_list::ListError::TooManyRecords { found, limit } => {
                Self::TooManyRecords { found, limit }
            }
            url_list::ListError::NotUtf8 => Self::NotUtf8,
            url_list::ListError::Empty => Self::Empty,
            url_list::ListError::MissingUrlHeader => Self::MissingHeaders,
            url_list::ListError::MultipleUrlHeaders => Self::MultipleHeaders("old_url"),
            url_list::ListError::MalformedCsv { record, detail } => {
                Self::MalformedCsv { record, detail }
            }
            url_list::ListError::Io(detail) => Self::Io(detail),
        }
    }
}

fn bytes_label(bytes: u64) -> String {
    if bytes >= 1024 * 1024 {
        format!("{:.1} MiB", bytes as f64 / (1024.0 * 1024.0))
    } else if bytes >= 1024 {
        format!("{:.1} KiB", bytes as f64 / 1024.0)
    } else {
        format!("{bytes} bytes")
    }
}

/// Read a CSV file with the same hard byte ceiling as a URL list.
pub fn read_file(path: &Path) -> Result<Vec<u8>, MapError> {
    let file = std::fs::File::open(path).map_err(|error| MapError::Io(error.to_string()))?;
    let mut bytes = Vec::new();
    file.take(MAX_INPUT_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|error| MapError::Io(error.to_string()))?;
    if bytes.len() as u64 > MAX_INPUT_BYTES {
        return Err(MapError::TooLarge {
            bytes: bytes.len() as u64,
            limit: MAX_INPUT_BYTES,
        });
    }
    Ok(bytes)
}

/// Parse a pasted CSV body.
pub fn parse_paste(text: &str) -> Result<Preview, MapError> {
    check_size(text.len() as u64)?;
    parse_csv_text(text, InputFormat::Paste)
}

/// Parse a local UTF-8 CSV file. A leading BOM and CRLF line endings are accepted.
pub fn parse_csv(bytes: &[u8]) -> Result<Preview, MapError> {
    check_size(bytes.len() as u64)?;
    let text = std::str::from_utf8(bytes).map_err(|_| MapError::NotUtf8)?;
    parse_csv_text(text, InputFormat::Csv)
}

fn check_size(bytes: u64) -> Result<(), MapError> {
    if bytes > MAX_INPUT_BYTES {
        Err(MapError::TooLarge {
            bytes,
            limit: MAX_INPUT_BYTES,
        })
    } else {
        Ok(())
    }
}

fn parse_csv_text(text: &str, format: InputFormat) -> Result<Preview, MapError> {
    let text = url_list::strip_bom(text);
    let records = url_list::parse_csv_records(text)?;
    let Some(header) = records.first() else {
        return Err(MapError::Empty);
    };
    let old_index = unique_header(&header.fields, "old_url")?;
    let expected_index = unique_header(&header.fields, "expected_url")?;

    let mut rows = Vec::new();
    let mut seen = 0usize;
    for record in records.iter().skip(1) {
        if url_list::csv_record_is_blank(&record.fields) {
            continue;
        }
        seen += 1;
        if seen > MAX_RECORDS {
            return Err(MapError::TooManyRecords {
                found: seen,
                limit: MAX_RECORDS,
            });
        }
        let old = record.fields.get(old_index).cloned().unwrap_or_default();
        let expected = record
            .fields
            .get(expected_index)
            .cloned()
            .unwrap_or_default();
        rows.push((record.number, old, expected));
    }
    if rows.is_empty() {
        return Err(MapError::Empty);
    }
    Ok(classify(rows, format))
}

fn unique_header(fields: &[String], name: &'static str) -> Result<usize, MapError> {
    let mut matches = fields
        .iter()
        .enumerate()
        .filter(|(_, field)| field.trim().eq_ignore_ascii_case(name));
    let Some((index, _)) = matches.next() else {
        return Err(MapError::MissingHeaders);
    };
    if matches.next().is_some() {
        return Err(MapError::MultipleHeaders(name));
    }
    Ok(index)
}

fn classify(rows: Vec<(u64, String, String)>, format: InputFormat) -> Preview {
    let mut entries: Vec<Row> = Vec::with_capacity(rows.len());
    for (source_row, old_original, expected_original) in rows {
        let mut row = Row {
            source_row,
            old_original,
            expected_original,
            old_url: String::new(),
            expected_url: String::new(),
            input: InputState::Valid,
            input_reason: String::new(),
            duplicate_of: None,
            conflict_with: None,
            verdict: Verdict::NotChecked,
            reason: "Queued for validation".into(),
            final_url: String::new(),
            final_status: 0,
            hops: Vec::new(),
            unverified: None,
        };
        let old = normalize_url(&row.old_original);
        let expected = normalize_url(&row.expected_original);
        match (old, expected) {
            (Err(reason), _) => {
                row.input = InputState::Invalid;
                row.input_reason = format!("Old URL: {reason}");
                row.reason = row.input_reason.clone();
            }
            (_, Err(reason)) => {
                row.input = InputState::Invalid;
                row.input_reason = format!("Expected URL: {reason}");
                row.reason = row.input_reason.clone();
            }
            (Ok(old), Ok(expected)) => {
                row.old_url = old;
                row.expected_url = expected;
                if row.old_url == row.expected_url {
                    row.input = InputState::Identical;
                    row.input_reason = "Old and expected URLs are identical".into();
                    row.reason = row.input_reason.clone();
                }
            }
        }
        entries.push(row);
    }

    // Group only rows that passed URL parsing and are not identical. One source with two
    // different expected destinations is ambiguous, so none of its rows is requested.
    let mut groups: HashMap<String, Vec<usize>> = HashMap::new();
    for (index, row) in entries.iter().enumerate() {
        if row.input == InputState::Valid {
            groups.entry(row.old_url.clone()).or_default().push(index);
        }
    }
    let mut conflicting = 0usize;
    let mut duplicate_source = 0usize;
    for indices in groups.values() {
        let distinct = indices
            .iter()
            .map(|index| entries[*index].expected_url.clone())
            .collect::<HashSet<_>>();
        if distinct.len() > 1 {
            for index in indices {
                let other = indices
                    .iter()
                    .copied()
                    .find(|other| entries[*other].expected_url != entries[*index].expected_url)
                    .expect("multiple destinations imply a conflicting row");
                let other_row = entries[other].source_row;
                let row = &mut entries[*index];
                row.input = InputState::ConflictingDestination;
                row.conflict_with = Some(other_row);
                row.input_reason =
                    format!("Source has conflicting expected destinations (see row {other_row})");
                row.reason = row.input_reason.clone();
                conflicting += 1;
            }
        } else if indices.len() > 1 {
            let owner = entries[indices[0]].source_row;
            for index in indices.iter().skip(1) {
                let row = &mut entries[*index];
                row.input = InputState::DuplicateSource;
                row.duplicate_of = Some(owner);
                row.input_reason = format!("Duplicate of source row {owner}");
                row.reason = row.input_reason.clone();
                duplicate_source += 1;
            }
        }
    }

    let mut valid = 0;
    let mut invalid = 0;
    let mut identical = 0;
    for row in &entries {
        match row.input {
            InputState::Valid => valid += 1,
            InputState::Invalid => invalid += 1,
            InputState::Identical => identical += 1,
            InputState::DuplicateSource | InputState::ConflictingDestination => {}
        }
    }
    Preview {
        format,
        rows: entries,
        valid,
        invalid,
        identical,
        duplicate_source,
        conflicting,
    }
}

/// Normalize an absolute HTTP(S) URL for comparison and display.
///
/// The `url` crate lowercases the host and removes a default port. Path case, a trailing slash
/// and the query are preserved; a fragment is dropped because it is not sent to a server.
pub fn normalize_url(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("Empty URL".into());
    }
    if trimmed.len() > MAX_URL_BYTES {
        return Err(format!("URL is longer than the {MAX_URL_BYTES}-byte limit"));
    }
    let url =
        Url::parse(trimmed).map_err(|_| format!("Couldn't read “{trimmed}” as an absolute URL"))?;
    normalize_parsed(url)
}

fn normalize_parsed(mut url: Url) -> Result<String, String> {
    if url.scheme() != "http" && url.scheme() != "https" {
        return Err(format!("Unsupported scheme ({})", url.scheme()));
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err("URL embeds credentials".into());
    }
    if url.host_str().is_none() {
        return Err("URL has no host".into());
    }
    url.set_fragment(None);
    Ok(url.to_string())
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Fetched {
    pub status: u16,
    pub location: String,
    pub error: String,
    pub failure: FetchFailure,
    /// The complete robots policy was not retained, so it must not be treated as permission.
    pub body_truncated: bool,
    /// Only robots.txt bodies are retained; page responses are drained and discarded.
    pub body: String,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum FetchFailure {
    #[default]
    None,
    Timeout,
    Network,
}

/// The final rows and whether a person stopped the run.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RunResult {
    pub rows: Vec<Row>,
    pub stopped: bool,
}

/// Validate a preview using production HTTP. Up to eight sources are requested concurrently.
pub fn validate_preview_with(
    preview: Arc<Preview>,
    cancel: Arc<AtomicBool>,
    mut on_event: impl FnMut(Row) + Send,
) -> RunResult {
    validate_with_workers(
        &preview,
        &|url| fetch_url(agent(), url),
        &cancel,
        8,
        &mut on_event,
    )
}

/// Deterministic single-worker seam for tests.
#[cfg_attr(not(test), allow(dead_code))]
pub fn validate_with_fetch(
    preview: &Preview,
    fetch: impl Fn(&str) -> Fetched + Sync,
    cancel: &AtomicBool,
    on_event: &mut (dyn FnMut(Row) + Send),
) -> RunResult {
    validate_with_workers(preview, &fetch, cancel, 1, on_event)
}

fn validate_with_workers<F>(
    preview: &Preview,
    fetch: &F,
    cancel: &AtomicBool,
    workers: usize,
    on_event: &mut (dyn FnMut(Row) + Send),
) -> RunResult
where
    F: Fn(&str) -> Fetched + Sync,
{
    let rows = preview.rows.clone();
    let queue = rows
        .iter()
        .enumerate()
        .filter(|(_, row)| row.is_pending())
        .map(|(index, _)| index)
        .collect::<Vec<_>>();
    let next = AtomicUsize::new(0);
    let results = Mutex::new(rows.clone());
    let policies = Mutex::new(HashMap::new());
    let emit = Mutex::new(on_event);
    let worker_count = workers.clamp(1, queue.len().max(1));
    std::thread::scope(|scope| {
        for _ in 0..worker_count {
            scope.spawn(|| {
                loop {
                    if cancel.load(Ordering::Relaxed) {
                        break;
                    }
                    let position = next.fetch_add(1, Ordering::Relaxed);
                    let Some(index) = queue.get(position).copied() else {
                        break;
                    };
                    let row = validate_row(&rows[index], fetch, cancel, &policies);
                    results.lock().unwrap()[index] = row.clone();
                    (emit.lock().unwrap())(row);
                }
            });
        }
    });

    let stopped = cancel.load(Ordering::Relaxed);
    let mut rows = results.into_inner().unwrap();
    for row in &mut rows {
        if !row.is_pending() {
            continue;
        }
        if stopped {
            set_unverified(
                row,
                UnverifiedKind::Cancelled,
                "Cancelled before validation".into(),
            );
        } else {
            set_unverified(
                row,
                UnverifiedKind::NotStarted,
                "Validation did not start".into(),
            );
        }
    }
    RunResult { rows, stopped }
}

#[derive(Clone)]
enum RobotsPolicy {
    Known(Option<Robots>),
    Unavailable(String),
}

fn robots_policy<F>(
    origin: &str,
    fetch: &F,
    policies: &Mutex<HashMap<String, Arc<OnceLock<RobotsPolicy>>>>,
) -> RobotsPolicy
where
    F: Fn(&str) -> Fetched + Sync,
{
    let policy = {
        let mut policies = policies.lock().unwrap();
        policies
            .entry(origin.to_string())
            .or_insert_with(|| Arc::new(OnceLock::new()))
            .clone()
    };
    policy
        .get_or_init(|| {
            let fetched = fetch(&format!("{origin}/robots.txt"));
            if fetched.status == 200 {
                if fetched.body_truncated {
                    RobotsPolicy::Unavailable(format!(
                        "robots.txt exceeds the {} KiB policy limit; the policy is unknown",
                        MAX_ROBOTS_BYTES / 1024
                    ))
                } else if !fetched.error.is_empty() || fetched.failure == FetchFailure::Network {
                    RobotsPolicy::Unavailable(format!(
                        "robots.txt could not be read: {}",
                        if fetched.error.is_empty() {
                            "network failure"
                        } else {
                            fetched.error.as_str()
                        }
                    ))
                } else if fetched.body_is_empty() {
                    RobotsPolicy::Known(None)
                } else {
                    RobotsPolicy::Known(Some(Robots::parse(&fetched.body, USER_AGENT)))
                }
            } else if (400..500).contains(&fetched.status) {
                RobotsPolicy::Known(None)
            } else if fetched.failure == FetchFailure::Timeout {
                RobotsPolicy::Unavailable("robots.txt request timed out".into())
            } else if !fetched.error.is_empty() || fetched.failure == FetchFailure::Network {
                RobotsPolicy::Unavailable(format!(
                    "robots.txt could not be read: {}",
                    if fetched.error.is_empty() {
                        "network failure"
                    } else {
                        fetched.error.as_str()
                    }
                ))
            } else {
                RobotsPolicy::Unavailable(format!("robots.txt returned HTTP {}", fetched.status))
            }
        })
        .clone()
}

impl Fetched {
    fn body_is_empty(&self) -> bool {
        self.body.is_empty()
    }
}

fn check_robots<F>(
    url: &Url,
    fetch: &F,
    policies: &Mutex<HashMap<String, Arc<OnceLock<RobotsPolicy>>>>,
) -> Result<(), (UnverifiedKind, String)>
where
    F: Fn(&str) -> Fetched + Sync,
{
    let origin = url.origin().ascii_serialization();
    match robots_policy(&origin, fetch, policies) {
        RobotsPolicy::Known(Some(robots)) => {
            let path = crawl::request_path(url);
            if robots.allows(path.as_ref()) {
                Ok(())
            } else {
                Err((
                    UnverifiedKind::CrawlRestriction,
                    format!("Blocked by robots.txt at {origin}"),
                ))
            }
        }
        RobotsPolicy::Known(None) => Ok(()),
        RobotsPolicy::Unavailable(reason) => Err((UnverifiedKind::CrawlRestriction, reason)),
    }
}

fn validate_row<F>(
    row: &Row,
    fetch: &F,
    cancel: &AtomicBool,
    policies: &Mutex<HashMap<String, Arc<OnceLock<RobotsPolicy>>>>,
) -> Row
where
    F: Fn(&str) -> Fetched + Sync,
{
    let mut result = row.clone();
    result.verdict = Verdict::Unverified;
    result.reason.clear();
    result.final_url = row.old_url.clone();
    result.final_status = 0;
    result.hops.clear();
    result.unverified = None;

    let mut current = row.old_url.clone();
    let mut visited = HashSet::new();
    visited.insert(current.clone());
    let mut redirects = 0usize;
    loop {
        if cancel.load(Ordering::Relaxed) {
            set_unverified(
                &mut result,
                UnverifiedKind::Cancelled,
                "Cancelled during validation".into(),
            );
            return result;
        }
        let Ok(url) = Url::parse(&current) else {
            set_attention(
                &mut result,
                "The current URL is no longer readable as an absolute HTTP(S) URL",
            );
            return result;
        };
        if let Err((kind, reason)) = check_robots(&url, fetch, policies) {
            set_unverified(&mut result, kind, reason);
            return result;
        }
        if cancel.load(Ordering::Relaxed) {
            set_unverified(
                &mut result,
                UnverifiedKind::Cancelled,
                "Cancelled before the next request".into(),
            );
            return result;
        }
        let fetched = fetch(&current);
        result.final_status = fetched.status;
        result.final_url = current.clone();
        result.hops.push(Hop {
            url: current.clone(),
            status: fetched.status,
            location: fetched.location.clone(),
            error: fetched.error.clone(),
        });
        if cancel.load(Ordering::Relaxed) {
            set_unverified(
                &mut result,
                UnverifiedKind::Cancelled,
                "Cancelled during the request; response evidence is partial".into(),
            );
            return result;
        }
        if fetched.failure == FetchFailure::Timeout {
            set_unverified(
                &mut result,
                UnverifiedKind::Timeout,
                "Timed out before a final response".into(),
            );
            return result;
        }
        if fetched.failure == FetchFailure::Network || fetched.status == 0 {
            let detail = if fetched.error.is_empty() {
                "network failure".to_string()
            } else {
                fetched.error.clone()
            };
            set_unverified(
                &mut result,
                UnverifiedKind::Network,
                format!("Network failure: {detail}"),
            );
            return result;
        }
        if matches!(fetched.status, 301 | 302 | 303 | 307 | 308) {
            if fetched.location.trim().is_empty() {
                set_attention(&mut result, "Redirect without a Location header");
                return result;
            }
            let next = match resolve_location(&url, &fetched.location) {
                Ok(next) => next,
                Err(reason) => {
                    set_attention(&mut result, &reason);
                    return result;
                }
            };
            if let Some(hop) = result.hops.last_mut() {
                hop.location = next.clone();
            }
            if visited.contains(&next) {
                set_attention(&mut result, "Redirect loop");
                return result;
            }
            if redirects >= MAX_REDIRECT_HOPS {
                set_unverified(
                    &mut result,
                    UnverifiedKind::HopLimit,
                    format!(
                        "Redirect hop limit reached after {MAX_REDIRECT_HOPS} redirects before a final response"
                    ),
                );
                return result;
            }
            redirects += 1;
            visited.insert(next.clone());
            current = next;
            continue;
        }
        result.final_url = current.clone();
        if current != row.expected_url {
            set_attention(
                &mut result,
                &format!(
                    "Final destination does not match the expected URL (HTTP {})",
                    fetched.status
                ),
            );
            return result;
        }
        if !(200..=299).contains(&fetched.status) {
            set_attention(
                &mut result,
                &format!("Expected destination returned HTTP {}", fetched.status),
            );
            return result;
        }
        let mut warnings = Vec::new();
        for hop in &result.hops {
            if matches!(hop.status, 302 | 303 | 307) {
                warnings.push(format!("Temporary redirect (HTTP {})", hop.status));
            }
        }
        if redirects > 1 {
            warnings.push(format!("Redirect chain has {redirects} hops"));
        }
        if !warnings.is_empty() {
            result.verdict = Verdict::PassedWithWarnings;
            result.reason = format!("Matched the expected URL · {}", warnings.join(" · "));
        } else {
            result.verdict = Verdict::Passed;
            result.reason = "Matched the expected URL".into();
        }
        return result;
    }
}

fn resolve_location(base: &Url, location: &str) -> Result<String, String> {
    let next = base
        .join(location.trim())
        .map_err(|_| "Redirect target is not a valid URL".to_string())?;
    normalize_parsed(next)
        .map_err(|reason| format!("Redirect target is not a usable HTTP(S) URL: {reason}"))
}

fn set_attention(row: &mut Row, reason: &str) {
    row.verdict = Verdict::NeedsAttention;
    row.reason = reason.to_string();
    row.unverified = None;
}

fn set_unverified(row: &mut Row, kind: UnverifiedKind, reason: String) {
    row.verdict = Verdict::Unverified;
    row.reason = reason;
    row.unverified = Some(kind);
}

/// Redirect-map export columns, in a stable order.
pub const CSV_HEADERS: &[&str] = &[
    "SOURCE ROW",
    "OLD URL",
    "EXPECTED URL",
    "NORMALIZED OLD URL",
    "NORMALIZED EXPECTED URL",
    "VERDICT",
    "REASON",
    "FINAL URL",
    "FINAL STATUS",
    "REDIRECT CHAIN",
    "INPUT ISSUE",
    "DUPLICATE OF ROW",
    "CONFLICTING ROW",
];

pub fn csv_row(row: &Row) -> Vec<String> {
    vec![
        row.source_row.to_string(),
        row.old_original.clone(),
        row.expected_original.clone(),
        row.old_url.clone(),
        row.expected_url.clone(),
        row.display_verdict().into(),
        row.reason.clone(),
        row.final_url.clone(),
        if row.final_status == 0 {
            String::new()
        } else {
            row.final_status.to_string()
        },
        row.chain_text(),
        row.input.label().into(),
        row.duplicate_of
            .map(|row| row.to_string())
            .unwrap_or_default(),
        row.conflict_with
            .map(|row| row.to_string())
            .unwrap_or_default(),
    ]
}

fn agent() -> &'static ureq::Agent {
    static AGENT: std::sync::OnceLock<ureq::Agent> = std::sync::OnceLock::new();
    AGENT.get_or_init(|| {
        ureq::AgentBuilder::new()
            .timeout_connect(Duration::from_secs(5))
            .timeout_read(Duration::from_secs(8))
            .redirects(0)
            .no_delay(true)
            .user_agent(USER_AGENT)
            .build()
    })
}

fn fetch_url(agent: &ureq::Agent, url: &str) -> Fetched {
    let keep_body = url
        .split(['?', '#'])
        .next()
        .is_some_and(|path| path.ends_with("/robots.txt"));
    match agent
        .get(url)
        .set("Accept", "text/html,application/xhtml+xml;q=0.9,*/*;q=0.1")
        .timeout(Duration::from_secs(10))
        .call()
    {
        Ok(response) => from_response(response.status(), response, keep_body),
        Err(ureq::Error::Status(code, response)) => from_response(code, response, keep_body),
        Err(ureq::Error::Transport(error)) => {
            let text = error.to_string();
            let lower = text.to_ascii_lowercase();
            Fetched {
                error: text,
                failure: if lower.contains("timed out") || lower.contains("timeout") {
                    FetchFailure::Timeout
                } else {
                    FetchFailure::Network
                },
                ..Fetched::default()
            }
        }
    }
}

fn from_response(status: u16, response: ureq::Response, keep_body: bool) -> Fetched {
    let location = response.header("location").unwrap_or("").to_string();
    // Drain a bounded amount so the connection can return to the pool. Only robots.txt text
    // is retained; page bodies are never parsed by redirect-map validation.
    let (body, body_truncated, failure, error) = if keep_body {
        read_robots_body(response.into_reader())
    } else {
        // Redirect validation needs only status and Location. Dropping the response avoids
        // spending time draining an arbitrary page body and lets the agent close the socket.
        (String::new(), false, FetchFailure::None, String::new())
    };
    Fetched {
        status,
        location,
        body,
        body_truncated,
        failure,
        error,
    }
}

fn read_robots_body(reader: impl Read) -> (String, bool, FetchFailure, String) {
    let mut bytes = Vec::new();
    match reader.take(MAX_ROBOTS_BYTES + 1).read_to_end(&mut bytes) {
        Ok(_) if bytes.len() as u64 > MAX_ROBOTS_BYTES => {
            (String::new(), true, FetchFailure::None, String::new())
        }
        Ok(_) => (
            String::from_utf8_lossy(&bytes).into_owned(),
            false,
            FetchFailure::None,
            String::new(),
        ),
        Err(error) => (
            String::new(),
            false,
            FetchFailure::Network,
            error.to_string(),
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;
    use std::io::{Cursor, Write};
    use std::net::TcpListener;

    fn csv(body: &str) -> Preview {
        parse_csv(body.as_bytes()).expect("valid redirect map")
    }

    fn fetch_map(responses: HashMap<&'static str, Fetched>) -> impl Fn(&str) -> Fetched + Sync {
        move |url: &str| {
            if url.ends_with("/robots.txt") {
                return Fetched {
                    status: 404,
                    ..Fetched::default()
                };
            }
            responses.get(url).cloned().unwrap_or(Fetched {
                status: 200,
                ..Fetched::default()
            })
        }
    }

    fn redirect(status: u16, location: &str) -> Fetched {
        Fetched {
            status,
            location: location.into(),
            ..Fetched::default()
        }
    }

    fn ok() -> Fetched {
        Fetched {
            status: 200,
            ..Fetched::default()
        }
    }

    fn run(preview: &Preview, responses: HashMap<&'static str, Fetched>) -> RunResult {
        let fetch = fetch_map(responses);
        let cancel = AtomicBool::new(false);
        validate_with_fetch(preview, fetch, &cancel, &mut |_| {})
    }

    #[test]
    fn normalization_keeps_path_case_slash_and_query() {
        assert_eq!(
            normalize_url("HTTPS://Example.COM:443/Path/?Q=One#frag").unwrap(),
            "https://example.com/Path/?Q=One"
        );
        assert_eq!(
            normalize_url("http://Example.com:80/a").unwrap(),
            "http://example.com/a"
        );
        assert_ne!(
            normalize_url("https://example.com/a").unwrap(),
            normalize_url("https://example.com/a/").unwrap()
        );
        assert_eq!(
            normalize_url("https://example.com/a?x=1").unwrap(),
            "https://example.com/a?x=1"
        );
    }

    #[test]
    fn normalization_rejects_non_http_and_relative_urls() {
        assert!(normalize_url("ftp://example.com/a").is_err());
        assert!(normalize_url("/relative").is_err());
        assert!(normalize_url("https://user:pass@example.com/").is_err());
    }

    #[test]
    fn preview_accounts_for_every_input_row_in_order() {
        let preview = csv("old_url,expected_url\n\
             https://a.test/one,https://b.test/one\n\
             not-a-url,https://b.test/two\n\
             https://a.test/same,https://a.test/same\n\
             https://a.test/dup,https://b.test/dup\n\
             https://a.test/dup,https://b.test/dup\n\
             https://a.test/conflict,https://b.test/x\n\
             https://a.test/conflict,https://b.test/y\n");
        assert_eq!(preview.total(), 7);
        assert_eq!(preview.valid, 2);
        assert_eq!(preview.invalid, 1);
        assert_eq!(preview.identical, 1);
        assert_eq!(preview.duplicate_source, 1);
        assert_eq!(preview.conflicting, 2);
        assert_eq!(
            preview
                .rows
                .iter()
                .map(|row| row.source_row)
                .collect::<Vec<_>>(),
            vec![2, 3, 4, 5, 6, 7, 8]
        );
        assert_eq!(preview.rows[4].input, InputState::DuplicateSource);
        assert_eq!(preview.rows[4].duplicate_of, Some(5));
        assert_eq!(preview.rows[5].input, InputState::ConflictingDestination);
        assert_eq!(preview.rows[5].conflict_with, Some(8));
        assert_eq!(preview.rows[6].conflict_with, Some(7));
        for row in &preview.rows {
            if row.input != InputState::Valid {
                assert_eq!(row.verdict, Verdict::NotChecked);
                assert_ne!(row.display_verdict(), "Passed");
            }
        }
    }

    #[test]
    fn each_conflicting_row_points_to_a_different_destination() {
        let preview = csv("old_url,expected_url\n\
             https://a.test/conflict,https://b.test/x\n\
             https://a.test/conflict,https://b.test/y\n\
             https://a.test/conflict,https://b.test/y\n");
        assert_eq!(preview.conflicting, 3);
        let destinations = preview
            .rows
            .iter()
            .map(|row| (row.source_row, row.expected_url.as_str()))
            .collect::<HashMap<_, _>>();
        for row in &preview.rows {
            let other = row.conflict_with.expect("conflict points to a row");
            assert_ne!(destinations[&row.source_row], destinations[&other]);
        }
    }

    #[test]
    fn direct_permanent_redirect_passes() {
        let preview = csv("old_url,expected_url\nhttps://a.test/old,https://a.test/new\n");
        let result = run(
            &preview,
            HashMap::from([("https://a.test/old", redirect(301, "https://a.test/new"))]),
        );
        let row = &result.rows[0];
        assert_eq!(row.verdict, Verdict::Passed);
        assert_eq!(row.final_url, "https://a.test/new");
        assert_eq!(row.final_status, 200);
        assert_eq!(row.hops.len(), 2);
    }

    #[test]
    fn healthy_multi_hop_cross_domain_passes() {
        let preview = csv("old_url,expected_url\nhttps://a.test/old,https://b.test/final\n");
        let result = run(
            &preview,
            HashMap::from([
                ("https://a.test/old", redirect(308, "https://a.test/mid")),
                ("https://a.test/mid", redirect(301, "https://b.test/final")),
            ]),
        );
        let row = &result.rows[0];
        assert_eq!(row.verdict, Verdict::PassedWithWarnings);
        assert!(row.reason.contains("Redirect chain has 2 hops"));
        assert_eq!(row.hops.len(), 3);
    }

    #[test]
    fn temporary_redirect_passes_with_warnings() {
        let preview = csv("old_url,expected_url\nhttps://a.test/old,https://a.test/new\n");
        let result = run(
            &preview,
            HashMap::from([("https://a.test/old", redirect(302, "https://a.test/new"))]),
        );
        assert_eq!(result.rows[0].verdict, Verdict::PassedWithWarnings);
        assert!(
            result.rows[0]
                .reason
                .contains("Temporary redirect (HTTP 302)")
        );
    }

    #[test]
    fn wrong_destination_returning_200_needs_attention() {
        let preview = csv("old_url,expected_url\nhttps://a.test/old,https://a.test/new\n");
        let result = run(
            &preview,
            HashMap::from([(
                "https://a.test/old",
                redirect(301, "https://a.test/elsewhere"),
            )]),
        );
        let row = &result.rows[0];
        assert_eq!(row.verdict, Verdict::NeedsAttention);
        assert_eq!(row.final_url, "https://a.test/elsewhere");
        assert_eq!(row.final_status, 200);
    }

    #[test]
    fn destination_404_needs_attention() {
        let preview = csv("old_url,expected_url\nhttps://a.test/old,https://a.test/new\n");
        let result = run(
            &preview,
            HashMap::from([
                ("https://a.test/old", redirect(301, "https://a.test/new")),
                (
                    "https://a.test/new",
                    Fetched {
                        status: 404,
                        ..Fetched::default()
                    },
                ),
            ]),
        );
        assert_eq!(result.rows[0].verdict, Verdict::NeedsAttention);
        assert_eq!(result.rows[0].final_status, 404);
    }

    #[test]
    fn redirect_loop_needs_attention() {
        let preview = csv("old_url,expected_url\nhttps://a.test/a,https://a.test/c\n");
        let result = run(
            &preview,
            HashMap::from([
                ("https://a.test/a", redirect(301, "https://a.test/b")),
                ("https://a.test/b", redirect(301, "https://a.test/a")),
            ]),
        );
        assert_eq!(result.rows[0].verdict, Verdict::NeedsAttention);
        assert!(result.rows[0].reason.contains("loop"));
    }

    #[test]
    fn timeout_is_unverified() {
        let preview = csv("old_url,expected_url\nhttps://a.test/old,https://a.test/new\n");
        let result = run(
            &preview,
            HashMap::from([(
                "https://a.test/old",
                Fetched {
                    failure: FetchFailure::Timeout,
                    error: "timed out".into(),
                    ..Fetched::default()
                },
            )]),
        );
        assert_eq!(result.rows[0].verdict, Verdict::Unverified);
        assert_eq!(result.rows[0].unverified, Some(UnverifiedKind::Timeout));
    }

    #[test]
    fn cancellation_is_unverified_and_never_passes() {
        let preview = csv("old_url,expected_url\nhttps://a.test/old,https://a.test/new\n");
        let cancel = AtomicBool::new(true);
        let fetch = fetch_map(HashMap::new());
        let result = validate_with_fetch(&preview, fetch, &cancel, &mut |_| {});
        assert!(result.stopped);
        assert_eq!(result.rows[0].verdict, Verdict::Unverified);
        assert_eq!(result.rows[0].unverified, Some(UnverifiedKind::Cancelled));
    }

    #[test]
    fn cancellation_during_a_request_preserves_partial_evidence_without_passing() {
        let preview = csv("old_url,expected_url\nhttps://a.test/old,https://a.test/new\n");
        let cancel = AtomicBool::new(false);
        let fetch = |url: &str| {
            if url.ends_with("/robots.txt") {
                return Fetched {
                    status: 404,
                    ..Fetched::default()
                };
            }
            cancel.store(true, Ordering::Relaxed);
            redirect(301, "https://a.test/new")
        };
        let result = validate_with_fetch(&preview, fetch, &cancel, &mut |_| {});
        let row = &result.rows[0];
        assert!(result.stopped);
        assert_eq!(row.verdict, Verdict::Unverified);
        assert_eq!(row.unverified, Some(UnverifiedKind::Cancelled));
        assert_eq!(row.hops.len(), 1);
        assert_eq!(row.hops[0].status, 301);
        assert!(row.reason.contains("partial"));
    }

    #[test]
    fn duplicate_source_rows_are_requested_once() {
        let preview = csv("old_url,expected_url\n\
             https://a.test/old,https://a.test/new\n\
             https://a.test/old,https://a.test/new\n");
        let requests = std::sync::atomic::AtomicUsize::new(0);
        let fetch = |url: &str| {
            if url.ends_with("/robots.txt") {
                return Fetched {
                    status: 404,
                    ..Fetched::default()
                };
            }
            if url == "https://a.test/old" {
                requests.fetch_add(1, Ordering::Relaxed);
                redirect(301, "https://a.test/new")
            } else {
                ok()
            }
        };
        let cancel = AtomicBool::new(false);
        let result = validate_with_fetch(&preview, fetch, &cancel, &mut |_| {});
        assert_eq!(requests.load(Ordering::Relaxed), 1);
        assert_eq!(result.rows[0].verdict, Verdict::Passed);
        assert_eq!(result.rows[1].input, InputState::DuplicateSource);
        assert_eq!(result.rows[1].verdict, Verdict::NotChecked);
    }

    #[test]
    fn workers_share_one_robots_request_per_origin() {
        let preview = csv("old_url,expected_url\n\
             https://old.test/a,https://new.test/a\n\
             https://old.test/b,https://new.test/b\n\
             https://old.test/c,https://new.test/c\n\
             https://old.test/d,https://new.test/d\n\
             https://old.test/e,https://new.test/e\n\
             https://old.test/f,https://new.test/f\n\
             https://old.test/g,https://new.test/g\n\
             https://old.test/h,https://new.test/h\n");
        let robots_requests = AtomicUsize::new(0);
        let fetch = |url: &str| {
            if url == "https://old.test/robots.txt" {
                robots_requests.fetch_add(1, Ordering::Relaxed);
                std::thread::sleep(Duration::from_millis(10));
            }
            Fetched {
                status: 404,
                ..Fetched::default()
            }
        };
        let cancel = AtomicBool::new(false);
        let result = validate_with_workers(&preview, &fetch, &cancel, 8, &mut |_| {});
        assert_eq!(robots_requests.load(Ordering::Relaxed), 1);
        assert_eq!(result.rows.len(), 8);
    }

    #[test]
    fn production_http_client_records_real_redirect_hops() {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback fixture");
        let address = listener.local_addr().expect("fixture address");
        let server = std::thread::spawn(move || {
            let mut paths = Vec::new();
            for _ in 0..3 {
                let (mut stream, _) = listener.accept().expect("accept fixture request");
                let mut request = [0_u8; 4096];
                let read = stream.read(&mut request).expect("read request");
                let request = String::from_utf8_lossy(&request[..read]);
                let path = request
                    .lines()
                    .next()
                    .and_then(|line| line.split_whitespace().nth(1))
                    .expect("request path")
                    .to_string();
                let response = match path.as_str() {
                    "/robots.txt" => {
                        "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                            .to_string()
                    }
                    "/old" => format!(
                        "HTTP/1.1 301 Moved Permanently\r\nLocation: http://{address}/new\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                    ),
                    "/new" => "HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                        .to_string(),
                    _ => panic!("unexpected fixture path: {path}"),
                };
                stream
                    .write_all(response.as_bytes())
                    .expect("write response");
                paths.push(path);
            }
            paths
        });

        let preview = csv(&format!(
            "old_url,expected_url\nhttp://{address}/old,http://{address}/new\n"
        ));
        let result =
            validate_preview_with(Arc::new(preview), Arc::new(AtomicBool::new(false)), |_| {});
        let paths = server.join().expect("fixture thread");
        assert_eq!(paths, ["/robots.txt", "/old", "/new"]);
        assert_eq!(result.rows[0].verdict, Verdict::Passed);
        assert_eq!(result.rows[0].final_status, 200);
        assert_eq!(
            result.rows[0]
                .hops
                .iter()
                .map(|hop| hop.status)
                .collect::<Vec<_>>(),
            [301, 200]
        );
    }

    #[test]
    fn hop_limit_is_unverified() {
        let preview = csv("old_url,expected_url\nhttps://a.test/0,https://a.test/9\n");
        let mut responses = HashMap::new();
        for index in 0..=MAX_REDIRECT_HOPS {
            let location = format!("https://a.test/{}", index + 1);
            responses.insert(
                Box::leak(format!("https://a.test/{index}").into_boxed_str()) as &'static str,
                redirect(301, &location),
            );
        }
        let result = run(&preview, responses);
        assert_eq!(result.rows[0].verdict, Verdict::Unverified);
        assert_eq!(result.rows[0].unverified, Some(UnverifiedKind::HopLimit));
    }

    #[test]
    fn robots_restriction_is_unverified() {
        let preview = csv("old_url,expected_url\nhttps://a.test/private,https://a.test/new\n");
        let fetch = |url: &str| {
            if url.ends_with("/robots.txt") {
                Fetched {
                    status: 200,
                    body: "User-agent: *\nDisallow: /private\n".into(),
                    ..Fetched::default()
                }
            } else {
                ok()
            }
        };
        let cancel = AtomicBool::new(false);
        let result = validate_with_fetch(&preview, fetch, &cancel, &mut |_| {});
        assert_eq!(result.rows[0].verdict, Verdict::Unverified);
        assert_eq!(
            result.rows[0].unverified,
            Some(UnverifiedKind::CrawlRestriction)
        );
    }

    #[test]
    fn robots_reader_marks_a_tail_disallow_beyond_the_limit_incomplete() {
        let mut bytes = vec![b' '; MAX_ROBOTS_BYTES as usize];
        bytes.extend_from_slice(b"\nUser-agent: *\nDisallow: /private\n");
        let (body, truncated, failure, error) = read_robots_body(Cursor::new(bytes));
        assert!(body.is_empty());
        assert!(truncated);
        assert_eq!(failure, FetchFailure::None);
        assert!(error.is_empty());
    }

    #[test]
    fn oversized_robots_policy_is_unknown_and_does_not_fetch_the_source() {
        let preview = csv("old_url,expected_url\nhttps://old.test/a,https://new.test/a\n");
        let source_requests = AtomicUsize::new(0);
        let fetch = |url: &str| {
            if url == "https://old.test/robots.txt" {
                Fetched {
                    status: 200,
                    body: format!("{}\nUser-agent: *\nDisallow: /a\n", " ".repeat(512)),
                    body_truncated: true,
                    ..Fetched::default()
                }
            } else if url == "https://old.test/a" {
                source_requests.fetch_add(1, Ordering::Relaxed);
                ok()
            } else {
                Fetched {
                    status: 404,
                    ..Fetched::default()
                }
            }
        };
        let cancel = AtomicBool::new(false);
        let result = validate_with_fetch(&preview, fetch, &cancel, &mut |_| {});

        let row = &result.rows[0];
        assert_eq!(row.verdict, Verdict::Unverified);
        assert_eq!(row.unverified, Some(UnverifiedKind::CrawlRestriction));
        assert!(row.reason.contains("policy is unknown"));
        assert_eq!(source_requests.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn csv_export_keeps_one_row_per_input_in_order() {
        let preview = csv("old_url,expected_url\n\
             not-a-url,https://b.test/two\n\
             https://a.test/dup,https://b.test/dup\n\
             https://a.test/dup,https://b.test/dup\n");
        let rows = preview.rows.iter().map(csv_row).collect::<Vec<_>>();
        assert_eq!(rows.len(), preview.total());
        assert_eq!(rows[0][0], "2");
        assert_eq!(rows[2][0], "4");
        assert_eq!(rows[2][11], "3");
        assert_eq!(rows[2][5], "Duplicate source");
    }
}
