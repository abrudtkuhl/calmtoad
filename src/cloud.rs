//! Upload a bounded v2 crawl snapshot to Calm Toad Cloud.
//!
//! Snapshots follow Cloud's version 2 contract (`POST /api/v1/projects/{project_id}/runs` with a
//! project-scoped `Bearer` upload key). Sensitive query parameters and credentials are stripped
//! before serialization so uploads never leak secrets.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::mpsc;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::*;
use calmtoad::aeo;
use overview::{IssueTier, ReviewCandidate, ReviewKind};

const SCHEMA_VERSION: u16 = 2;
const CHECK_VERSION: &str = "1.0.0";
const MAX_SNAPSHOT_BYTES: usize = 5 * 1024 * 1024;
const MAX_URLS_PER_LIST: usize = 50_000;
const UPLOAD_TIMEOUT: Duration = Duration::from_secs(30);

const SENSITIVE_QUERY_KEYS: &[&str] = &[
    "token",
    "access_token",
    "api_key",
    "apikey",
    "secret",
    "password",
    "authorization",
    "auth",
    "session",
];

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(super) struct CloudSnapshot {
    pub schema_version: u16,
    pub crawl_id: String,
    pub captured_at: String,
    pub settings: Value,
    pub stop_reason: String,
    pub coverage: CloudCoverage,
    pub findings: Vec<CloudFinding>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(super) struct CloudCoverage {
    pub complete: bool,
    pub pages_checked: u64,
    pub scope: CloudCoverageScope,
    pub checks: Vec<CloudCheckCoverage>,
    pub notes: Vec<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(super) struct CloudCoverageScope {
    pub kind: String,
    pub urls: Vec<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(super) struct CloudCheckCoverage {
    pub kind: String,
    pub check_version: String,
    pub complete: bool,
    pub checked_urls: Vec<String>,
    pub unreachable_urls: Vec<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(super) struct CloudFinding {
    pub key: String,
    pub kind: String,
    pub title: String,
    pub description: String,
    pub severity: String,
    pub affected_urls: Vec<String>,
    pub evidence: Value,
    pub check_version: String,
}

#[derive(Clone, Debug, Deserialize)]
pub(super) struct UploadReceipt {
    #[allow(dead_code)]
    pub id: String,
    pub crawl_id: String,
    pub duplicate: bool,
}

#[derive(Clone, Debug, Deserialize)]
pub(super) struct RecheckListResponse {
    pub count: usize,
    pub urls: Vec<String>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub(super) struct SavedCloudConnection {
    pub endpoint: String,
    pub upload_key: String,
}

pub(super) struct CloudUploadJob {
    pub rx: mpsc::Receiver<Result<UploadReceipt, String>>,
}

pub(super) struct CloudRecheckJob {
    pub rx: mpsc::Receiver<Result<RecheckListResponse, String>>,
}

/// Build a Cloud v2 snapshot from the current retained crawl state.
pub(super) fn build_snapshot(state: &State) -> Result<CloudSnapshot, String> {
    let run = state
        .run
        .as_ref()
        .ok_or_else(|| "Run a crawl before uploading to Calm Toad Cloud.".to_string())?;

    let crawl_id = make_crawl_id(&run.host, &run.started_utc);
    let captured_at = if run.started_utc.trim().is_empty() {
        "1970-01-01T00:00:00Z".to_string()
    } else {
        run.started_utc.chars().take(80).collect()
    };

    let stop_reason = match state.phase {
        RunPhase::Completed => "complete",
        RunPhase::Limited => "page_limit",
        RunPhase::Stopped => "stopped",
        RunPhase::Blocked => "blocked",
        RunPhase::Failed => "failed",
        _ => "in_progress",
    }
    .to_string();

    let scope_kind = if run.list_total > 0 { "list" } else { "full" }.to_string();
    let mut checked_urls = Vec::new();
    let mut unreachable_urls = Vec::new();
    for page in &state.pages {
        if checked_urls.len() + unreachable_urls.len() >= MAX_URLS_PER_LIST {
            break;
        }
        let Some(safe_url) = sanitize_url(&page.url) else {
            continue;
        };
        if !page.error.is_empty() {
            unreachable_urls.push(safe_url);
        } else {
            checked_urls.push(safe_url);
        }
    }

    let mut scope_urls = Vec::with_capacity(checked_urls.len() + unreachable_urls.len());
    scope_urls.extend(checked_urls.iter().cloned());
    scope_urls.extend(unreachable_urls.iter().cloned());
    scope_urls.truncate(MAX_URLS_PER_LIST);

    let complete = state.phase == RunPhase::Completed && state.overview.incomplete == 0;
    let mut notes = Vec::new();
    if state.phase == RunPhase::Limited {
        notes.push(format!("Page limit ({}) reached", run.limits.max_pages));
    } else if state.phase == RunPhase::Stopped {
        notes.push("Crawl stopped before finishing".to_string());
    }
    if state.overview.incomplete > 0 {
        notes.push(format!(
            "{} pages had incomplete checks",
            state.overview.incomplete
        ));
    }

    let mut findings = Vec::new();
    let mut checks = Vec::new();
    let mut seen_kinds = std::collections::HashSet::new();

    for candidate in &state.overview_model.review {
        let kind = review_kind_slug(candidate.kind);
        let affected_urls: Vec<String> = candidate
            .urls
            .iter()
            .filter_map(|raw| sanitize_url(raw))
            .take(MAX_URLS_PER_LIST)
            .collect();
        if affected_urls.is_empty() {
            continue;
        }
        if seen_kinds.insert(kind) {
            checks.push(CloudCheckCoverage {
                kind: kind.to_string(),
                check_version: CHECK_VERSION.to_string(),
                complete,
                checked_urls: checked_urls.clone(),
                unreachable_urls: unreachable_urls.clone(),
            });
        }
        let mut evidence = json!({
            "affected": candidate.affected,
            "eligible": candidate.eligible,
            "summary": candidate.count_text(),
        });
        match candidate.kind {
            ReviewKind::AiSearchBotsBlocked => {
                if let Some(robots_txt) = state.robots_txt.as_deref() {
                    let report = crate::overview::audit_robots_for_state(state, robots_txt);
                    let blocked: Vec<&str> = report
                        .blocked_search_bots()
                        .into_iter()
                        .map(|r| r.agent.as_str())
                        .collect();
                    evidence["blocked_search_bots"] = json!(blocked);
                }
            }
            ReviewKind::AiTrainingBotsBlocked => {
                if let Some(robots_txt) = state.robots_txt.as_deref() {
                    let report = crate::overview::audit_robots_for_state(state, robots_txt);
                    let blocked: Vec<&str> = report
                        .blocked_training_bots()
                        .into_iter()
                        .map(|r| r.agent.as_str())
                        .collect();
                    evidence["blocked_training_bots"] = json!(blocked);
                }
            }
            ReviewKind::SitemapLastmodHygiene => {
                let hygiene = aeo::audit_sitemap_lastmod(
                    state.sitemap.urls.iter().map(|u| u.lastmod.as_deref()),
                );
                evidence["hygiene"] = json!(hygiene);
            }
            ReviewKind::LlmsTxt => {
                if let Some(status) = state.llms_txt.as_ref() {
                    evidence["llms_txt"] = json!(status);
                }
            }
            _ => {}
        }
        findings.push(CloudFinding {
            key: kind.to_string(),
            kind: kind.to_string(),
            title: candidate.title.chars().take(500).collect(),
            description: candidate.why.chars().take(4000).collect(),
            severity: candidate_severity(candidate).to_string(),
            affected_urls,
            evidence,
            check_version: CHECK_VERSION.to_string(),
        });
    }

    let settings = json!({
        "mode": match run.rendering {
            RenderMode::Html => "html",
            RenderMode::Browser => "browser",
        },
        "max_pages": run.limits.max_pages,
        "max_depth": run.limits.max_depth,
        "sitemaps": run.sitemaps,
        "check_links": run.check_links,
        "accessibility": run.accessibility,
    });

    Ok(CloudSnapshot {
        schema_version: SCHEMA_VERSION,
        crawl_id,
        captured_at,
        settings,
        stop_reason,
        coverage: CloudCoverage {
            complete,
            pages_checked: state.pages.len() as u64,
            scope: CloudCoverageScope {
                kind: scope_kind,
                urls: scope_urls,
            },
            checks,
            notes,
        },
        findings,
    })
}

/// Upload a serialized v2 snapshot to Calm Toad Cloud.
pub(super) fn upload_snapshot(
    endpoint: &str,
    token: &str,
    snapshot: &CloudSnapshot,
) -> Result<UploadReceipt, String> {
    let endpoint = endpoint.trim();
    let token = token.trim();
    if endpoint.is_empty() {
        return Err("Enter your Calm Toad Cloud upload URL.".to_string());
    }
    if !(endpoint.starts_with("http://") || endpoint.starts_with("https://")) {
        return Err("Upload URL must start with http:// or https://.".to_string());
    }
    if token.is_empty() {
        return Err("Enter your project upload key (ctu_...).".to_string());
    }

    let payload = serde_json::to_vec(snapshot)
        .map_err(|err| format!("Could not serialize snapshot: {err}"))?;
    if payload.len() > MAX_SNAPSHOT_BYTES {
        return Err("Snapshot exceeds the 5 MiB Cloud upload limit.".to_string());
    }

    let agent = ureq::AgentBuilder::new().timeout(UPLOAD_TIMEOUT).build();
    let response = agent
        .post(endpoint)
        .set("Authorization", &format!("Bearer {token}"))
        .set("Content-Type", "application/json")
        .send_bytes(&payload);

    match response {
        Ok(resp) => {
            let text = resp
                .into_string()
                .map_err(|err| format!("Could not read Cloud response: {err}"))?;
            let receipt: UploadReceipt = serde_json::from_str(&text)
                .map_err(|err| format!("Cloud returned an unexpected response: {err}"))?;
            Ok(receipt)
        }
        Err(ureq::Error::Status(401, _)) => {
            Err("Upload key was rejected (401). Create a fresh key in Cloud Settings.".to_string())
        }
        Err(ureq::Error::Status(413, _)) => {
            Err("Snapshot exceeded Cloud's 5 MiB upload limit (413).".to_string())
        }
        Err(ureq::Error::Status(422, _)) => {
            Err("Cloud rejected the snapshot format (422).".to_string())
        }
        Err(ureq::Error::Status(429, _)) => {
            Err("Cloud rate limit reached (429). Wait a moment and try again.".to_string())
        }
        Err(ureq::Error::Status(code, _)) => Err(format!("Cloud upload failed (HTTP {code}).")),
        Err(ureq::Error::Transport(err)) => Err(format!("Could not reach Cloud: {err}")),
    }
}

pub(super) fn recheck_endpoint_from_runs(runs_endpoint: &str) -> Result<String, String> {
    let trimmed = runs_endpoint.trim().trim_end_matches('/');
    if let Some(prefix) = trimmed.strip_suffix("/runs") {
        return Ok(format!("{prefix}/recheck-list"));
    }
    Err("Cloud URL should end with /api/v1/projects/{id}/runs.".to_string())
}

pub(super) fn pull_recheck_list(
    runs_endpoint: &str,
    token: &str,
) -> Result<RecheckListResponse, String> {
    let url = recheck_endpoint_from_runs(runs_endpoint)?;
    let token = token.trim();
    if token.is_empty() {
        return Err("Enter your project upload key (ctu_...).".to_string());
    }
    let agent = ureq::AgentBuilder::new().timeout(UPLOAD_TIMEOUT).build();
    match agent
        .get(&url)
        .set("Authorization", &format!("Bearer {token}"))
        .call()
    {
        Ok(resp) => {
            let text = resp
                .into_string()
                .map_err(|err| format!("Could not read Cloud response: {err}"))?;
            serde_json::from_str(&text)
                .map_err(|err| format!("Cloud returned an unexpected recheck list: {err}"))
        }
        Err(ureq::Error::Status(401, _)) => {
            Err("Upload key was rejected (401). Check your key in Cloud Settings.".to_string())
        }
        Err(ureq::Error::Status(code, _)) => {
            Err(format!("Could not fetch recheck list (HTTP {code})."))
        }
        Err(ureq::Error::Transport(err)) => Err(format!("Could not reach Cloud: {err}")),
    }
}

fn config_path() -> Option<PathBuf> {
    let base = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))?;
    Some(base.join("calmtoad").join("cloud.json"))
}

pub(super) fn load_saved_connection(host: &str) -> Option<SavedCloudConnection> {
    let path = config_path()?;
    let bytes = std::fs::read(path).ok()?;
    let map: BTreeMap<String, SavedCloudConnection> = serde_json::from_slice(&bytes).ok()?;
    map.get(&host.to_ascii_lowercase()).cloned()
}

pub(super) fn save_connection(host: &str, endpoint: &str, upload_key: &str) {
    let Some(path) = config_path() else {
        return;
    };
    let mut map: BTreeMap<String, SavedCloudConnection> = std::fs::read(&path)
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default();
    map.insert(
        host.to_ascii_lowercase(),
        SavedCloudConnection {
            endpoint: endpoint.trim().to_string(),
            upload_key: upload_key.trim().to_string(),
        },
    );
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    if let Ok(json) = serde_json::to_vec_pretty(&map)
        && std::fs::write(&path, json).is_ok()
    {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600));
        }
    }
}

pub(super) fn open_cloud_bar(state: &mut State) {
    state.export_menu_open = false;
    state.inventory_scope_open = false;
    state.cloud_upload_open = true;
    state.cloud_upload_error = None;
    if state.cloud_endpoint.text.trim().is_empty()
        && let Some(host) = state.run.as_ref().map(|r| r.host.as_str())
        && let Some(saved) = load_saved_connection(host)
    {
        state.cloud_endpoint = TextEdit::new(&saved.endpoint);
        state.cloud_upload_key = TextEdit::new(&saved.upload_key);
    }
}

pub(super) fn start_upload(state: &mut State) {
    if state.cloud_upload_job.is_some() {
        return;
    }
    let snapshot = match build_snapshot(state) {
        Ok(snapshot) => snapshot,
        Err(err) => {
            state.cloud_upload_error = Some(err);
            return;
        }
    };
    let endpoint = state.cloud_endpoint.text.trim().to_string();
    let token = state.cloud_upload_key.text.trim().to_string();
    if endpoint.is_empty() || token.is_empty() {
        state.cloud_upload_error =
            Some("Enter both the Cloud upload URL and upload key.".to_string());
        return;
    }
    if let Some(host) = state.run.as_ref().map(|r| r.host.as_str()) {
        save_connection(host, &endpoint, &token);
    }
    state.cloud_upload_error = None;
    let (tx, rx) = mpsc::channel();
    let waker = state.waker.clone();
    state.cloud_upload_job = Some(CloudUploadJob { rx });
    std::thread::spawn(move || {
        let result = upload_snapshot(&endpoint, &token, &snapshot);
        let _ = tx.send(result);
        if let Some(wake) = &waker {
            wake();
        }
    });
}

pub(super) fn start_pull_recheck(state: &mut State) {
    if state.cloud_recheck_job.is_some() {
        return;
    }
    let endpoint = state.cloud_endpoint.text.trim().to_string();
    let token = state.cloud_upload_key.text.trim().to_string();
    if endpoint.is_empty() || token.is_empty() {
        state.cloud_upload_error =
            Some("Enter both the Cloud upload URL and upload key.".to_string());
        return;
    }
    if let Some(host) = state.run.as_ref().map(|r| r.host.as_str()) {
        save_connection(host, &endpoint, &token);
    }
    state.cloud_upload_error = None;
    let (tx, rx) = mpsc::channel();
    let waker = state.waker.clone();
    state.cloud_recheck_job = Some(CloudRecheckJob { rx });
    std::thread::spawn(move || {
        let result = pull_recheck_list(&endpoint, &token);
        let _ = tx.send(result);
        if let Some(wake) = &waker {
            wake();
        }
    });
}

pub(super) fn poll_upload(state: &mut State) -> bool {
    let mut changed = false;
    if let Some(job) = state.cloud_upload_job.take() {
        match job.rx.try_recv() {
            Ok(Ok(receipt)) => {
                state.cloud_upload_open = false;
                state.cloud_upload_error = None;
                state.action_notice = Some(if receipt.duplicate {
                    format!("Already uploaded ({}) to Calm Toad Cloud", receipt.crawl_id)
                } else {
                    format!("Uploaded {} to Calm Toad Cloud", receipt.crawl_id)
                });
                changed = true;
            }
            Ok(Err(err)) => {
                state.cloud_upload_error = Some(err);
                changed = true;
            }
            Err(mpsc::TryRecvError::Empty) => {
                state.cloud_upload_job = Some(job);
            }
            Err(mpsc::TryRecvError::Disconnected) => {
                state.cloud_upload_error =
                    Some("Cloud upload worker stopped unexpectedly.".to_string());
                changed = true;
            }
        }
    }
    if let Some(job) = state.cloud_recheck_job.take() {
        match job.rx.try_recv() {
            Ok(Ok(list)) => {
                state.cloud_upload_error = None;
                if list.urls.is_empty() {
                    state.action_notice =
                        Some("No URLs marked ready to recheck in Calm Toad Cloud".to_string());
                } else {
                    let count = list.count;
                    state.list_mode = true;
                    state.redirect_mode = false;
                    state.list_input = TextEdit::new(list.urls.join("\n"));
                    state.cloud_upload_open = false;
                    state.action_notice = Some(format!(
                        "Loaded {count} recheck URLs from Calm Toad Cloud into URL list mode"
                    ));
                }
                changed = true;
            }
            Ok(Err(err)) => {
                state.cloud_upload_error = Some(err);
                changed = true;
            }
            Err(mpsc::TryRecvError::Empty) => {
                state.cloud_recheck_job = Some(job);
            }
            Err(mpsc::TryRecvError::Disconnected) => {
                state.cloud_upload_error =
                    Some("Cloud recheck worker stopped unexpectedly.".to_string());
                changed = true;
            }
        }
    }
    changed
}

pub(super) fn cloud_upload_bar(k: &Kit, state: &State) -> El {
    let busy = state.cloud_upload_job.is_some() || state.cloud_recheck_job.is_some();
    let mut bar = col().w_full().px(GUTTER).pb(8.0).gap(6.0);
    bar = bar.child(
        row()
            .w_full()
            .gap(8.0)
            .center_y()
            .child(micro(k, "Calm Toad Cloud"))
            .child(
                rune_kit::TextInput::new(&state.cloud_endpoint)
                    .plain()
                    .height(26.0)
                    .text_style(TextStyle::new(11.5, 400.0).lh(16.0))
                    .placeholder("https://.../api/v1/projects/{id}/runs")
                    .label("Cloud upload URL")
                    .on_edit(|state: &mut State| &mut state.cloud_endpoint)
                    .build(k)
                    .grow(1.0)
                    .min_w(160.0)
                    .key("cloud-upload-endpoint"),
            )
            .child(
                rune_kit::TextInput::new(&state.cloud_upload_key)
                    .plain()
                    .height(26.0)
                    .text_style(TextStyle::new(11.5, 400.0).lh(16.0))
                    .placeholder("ctu_...")
                    .label("Upload key")
                    .on_edit(|state: &mut State| &mut state.cloud_upload_key)
                    .build(k)
                    .w(160.0)
                    .key("cloud-upload-key"),
            )
            .child(
                Button::new(if state.cloud_upload_job.is_some() {
                    "Uploading…"
                } else {
                    "Upload"
                })
                .variant(ButtonVariant::Outline)
                .control_size(ControlSize::Small)
                .disabled(busy || state.phase.active() || state.run.is_none())
                .on_press(start_upload)
                .build(k)
                .key("cloud-upload-submit"),
            )
            .child(
                Button::new(if state.cloud_recheck_job.is_some() {
                    "Pulling…"
                } else {
                    "Pull recheck URLs"
                })
                .variant(ButtonVariant::Ghost)
                .control_size(ControlSize::Small)
                .disabled(busy || state.phase.active())
                .help("Load URLs marked Ready to recheck from Cloud into URL-list mode")
                .on_press(start_pull_recheck)
                .build(k)
                .key("cloud-pull-recheck"),
            )
            .child(
                Button::new("Cancel")
                    .variant(ButtonVariant::GhostMuted)
                    .control_size(ControlSize::Small)
                    .disabled(busy)
                    .on_press(|state: &mut State| {
                        state.cloud_upload_open = false;
                        state.cloud_upload_error = None;
                    })
                    .build(k)
                    .key("cloud-upload-cancel"),
            ),
    );
    if let Some(error) = &state.cloud_upload_error {
        bar = bar.child(
            text(error.clone())
                .font(k.ty.text_xsmall)
                .color(signal_color(k, Signal::Red))
                .key("cloud-upload-error"),
        );
    }
    bar
}

fn candidate_severity(candidate: &ReviewCandidate) -> &'static str {
    match (candidate.tier(), candidate.signal) {
        (IssueTier::FixFirst, Signal::Red) => "critical",
        (IssueTier::FixFirst, _) => "high",
        (IssueTier::FixNext, _) => "medium",
        (IssueTier::Polish, _) => "low",
    }
}

fn review_kind_slug(kind: ReviewKind) -> &'static str {
    match kind {
        ReviewKind::HomepageError => "homepage_error",
        ReviewKind::ServerError => "server_error",
        ReviewKind::FetchFailure => "fetch_failure",
        ReviewKind::ClientError => "client_error",
        ReviewKind::SitemapFile => "sitemap_file_error",
        ReviewKind::Noindex => "noindex",
        ReviewKind::Accessibility => "accessibility_violation",
        ReviewKind::BrokenLinks => "broken_link",
        ReviewKind::LinkFinding => "link_finding",
        ReviewKind::Redirect => "redirect",
        ReviewKind::RedirectChain => "redirect_chain",
        ReviewKind::CanonicalTargetBroken => "canonical_target_broken",
        ReviewKind::CanonicalElsewhere => "canonical_elsewhere",
        ReviewKind::CanonicalReview => "canonical_review",
        ReviewKind::MissingFromSitemap => "missing_from_sitemap",
        ReviewKind::MissingTitle => "missing_title",
        ReviewKind::DuplicateTitle => "duplicate_title",
        ReviewKind::TitleTooLong => "title_too_long",
        ReviewKind::TitleTooShort => "title_too_short",
        ReviewKind::MissingMeta => "missing_meta_description",
        ReviewKind::DuplicateMeta => "duplicate_meta_description",
        ReviewKind::MetaTooLong => "meta_description_too_long",
        ReviewKind::MetaTooShort => "meta_description_too_short",
        ReviewKind::MissingH1 => "missing_h1",
        ReviewKind::MultipleH1 => "multiple_h1",
        ReviewKind::DuplicateH1 => "duplicate_h1",
        ReviewKind::Structured => "structured_data",
        ReviewKind::ContentSame => "duplicate_content",
        ReviewKind::ContentSimilar => "similar_content",
        ReviewKind::MissingAlt => "missing_image_alt",
        ReviewKind::MissingOpenGraph => "missing_open_graph",
        ReviewKind::InvalidOpenGraphImage => "invalid_open_graph_image",
        ReviewKind::MissingHtmlLang => "missing_html_lang",
        ReviewKind::InvalidHreflang => "invalid_hreflang",
        ReviewKind::MixedContent => "mixed_content",
        ReviewKind::MissingViewport => "missing_viewport",
        ReviewKind::OrphanPage => "orphan_page",
        ReviewKind::DeepPage => "deep_page",
        ReviewKind::AiSearchBotsBlocked => "ai_search_bots_blocked",
        ReviewKind::AiTrainingBotsBlocked => "ai_training_bots_blocked",
        ReviewKind::ThinRawHtmlForAi => "thin_raw_html_for_ai",
        ReviewKind::SitemapLastmodHygiene => "sitemap_lastmod_hygiene",
        ReviewKind::LlmsTxt => "llms_txt",
        ReviewKind::AiHiddenPromptInjection => "ai_hidden_prompt_injection",
        ReviewKind::AiSnippetBlocked => "ai_snippet_blocked",
        ReviewKind::AiCopilotLimited => "ai_copilot_limited",
        ReviewKind::AiUserFetchBotsBlocked => "ai_user_fetch_bots_blocked",
    }
}

fn make_crawl_id(host: &str, started_utc: &str) -> String {
    let clean = |s: &str| -> String {
        s.chars()
            .map(|ch| {
                if ch.is_ascii_alphanumeric() {
                    ch.to_ascii_lowercase()
                } else {
                    '-'
                }
            })
            .collect::<String>()
            .trim_matches('-')
            .to_string()
    };
    let host_part = clean(host);
    let ts_part = clean(started_utc);
    let raw = if ts_part.is_empty() {
        format!(
            "crawl-{}",
            if host_part.is_empty() {
                "site"
            } else {
                &host_part
            }
        )
    } else if host_part.is_empty() {
        format!("crawl-{ts_part}")
    } else {
        format!("crawl-{host_part}-{ts_part}")
    };
    raw.chars().take(120).collect()
}

/// Sanitize a URL so it always satisfies Cloud's `is_safe_http_url` guard:
/// http/https only, no embedded credentials, no whitespace, and no sensitive query params.
fn sanitize_url(raw: &str) -> Option<String> {
    let mut parsed = url::Url::parse(raw.trim()).ok()?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return None;
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        let _ = parsed.set_username("");
        let _ = parsed.set_password(None);
    }
    if parsed.query().is_some() {
        let filtered: Vec<(String, String)> = parsed
            .query_pairs()
            .filter(|(key, _)| !SENSITIVE_QUERY_KEYS.contains(&key.to_ascii_lowercase().as_str()))
            .map(|(k, v)| (k.into_owned(), v.into_owned()))
            .collect();
        if filtered.is_empty() {
            parsed.set_query(None);
        } else {
            let mut serializer = url::form_urlencoded::Serializer::new(String::new());
            for (k, v) in filtered {
                serializer.append_pair(&k, &v);
            }
            parsed.set_query(Some(&serializer.finish()));
        }
    }
    let out = parsed.to_string();
    if out.len() > 2048 || out.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return None;
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpListener;

    #[test]
    fn sanitize_url_strips_sensitive_query_params_and_credentials() {
        assert_eq!(
            sanitize_url("https://user:pass@example.com/path?token=abc&page=2").as_deref(),
            Some("https://example.com/path?page=2")
        );
        assert_eq!(
            sanitize_url("https://example.com/only?api_key=secret").as_deref(),
            Some("https://example.com/only")
        );
        assert!(sanitize_url("ftp://example.com/file").is_none());
    }

    #[test]
    fn make_crawl_id_contains_only_cloud_safe_characters() {
        let id = make_crawl_id("Northwind.Example:443", "2026-12-11T14:30:00Z");
        assert!(
            id.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        );
        assert!(id.starts_with("crawl-northwind-example"));
    }

    #[test]
    fn upload_snapshot_sends_bearer_token_and_parses_receipt() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();

        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(2)))
                .unwrap();
            let mut req_bytes = Vec::new();
            let mut chunk = [0u8; 4096];
            loop {
                let n = stream.read(&mut chunk).unwrap();
                if n == 0 {
                    break;
                }
                req_bytes.extend_from_slice(&chunk[..n]);
                if req_bytes.windows(18).any(|w| w == b"\"schema_version\":2") {
                    break;
                }
            }
            let req = String::from_utf8_lossy(&req_bytes).to_string();
            assert!(req.starts_with("POST /api/v1/projects/p1/runs HTTP/1.1"));
            assert!(req.contains("Authorization: Bearer ctu_test_key"));
            assert!(req.contains("\"schema_version\":2"));

            let body = r#"{"id":"run-1","crawl_id":"crawl-test","duplicate":false}"#;
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            stream.write_all(resp.as_bytes()).unwrap();
        });

        let snapshot = CloudSnapshot {
            schema_version: 2,
            crawl_id: "crawl-test".to_string(),
            captured_at: "2026-12-11T14:30:00Z".to_string(),
            settings: json!({ "mode": "html" }),
            stop_reason: "complete".to_string(),
            coverage: CloudCoverage {
                complete: true,
                pages_checked: 1,
                scope: CloudCoverageScope {
                    kind: "full".to_string(),
                    urls: vec!["https://example.test/".to_string()],
                },
                checks: vec![],
                notes: vec![],
            },
            findings: vec![],
        };

        let url = format!("http://{addr}/api/v1/projects/p1/runs");
        let receipt = upload_snapshot(&url, "ctu_test_key", &snapshot).unwrap();
        assert_eq!(receipt.id, "run-1");
        assert_eq!(receipt.crawl_id, "crawl-test");
        assert!(!receipt.duplicate);
        server.join().unwrap();
    }

    #[test]
    fn pull_recheck_list_derives_endpoint_and_reads_urls() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();

        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut buf = [0u8; 2048];
            let n = stream.read(&mut buf).unwrap();
            let req = String::from_utf8_lossy(&buf[..n]).to_string();
            assert!(req.starts_with("GET /api/v1/projects/p1/recheck-list HTTP/1.1"));
            assert!(req.contains("Authorization: Bearer ctu_test_key"));

            let body = r#"{"count":2,"urls":["https://example.test/a","https://example.test/b"]}"#;
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            stream.write_all(resp.as_bytes()).unwrap();
        });

        let runs_url = format!("http://{addr}/api/v1/projects/p1/runs");
        let list = pull_recheck_list(&runs_url, "ctu_test_key").unwrap();
        assert_eq!(list.count, 2);
        assert_eq!(
            list.urls,
            vec!["https://example.test/a", "https://example.test/b"]
        );
        server.join().unwrap();
    }
}
