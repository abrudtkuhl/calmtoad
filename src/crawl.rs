//! One-host crawl and the four on-page audits around it.
//!
//! The spider stores every fetched URL. Titles, meta descriptions and H1s are judged only on
//! HTTP 200 HTML. Response codes cover every URL, including redirects, 404s and 500s.

use std::borrow::Cow;
use std::collections::{HashMap, HashSet, VecDeque};
use std::hash::BuildHasherDefault;
use std::io::Read;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock, mpsc};
use std::time::{Duration, Instant};

use scraper::{ElementRef, Html, Node};
use url::Url;

use crate::accessibility;
use crate::content::{self, ContentBudget, ContentEvidence};
use crate::extract::{self, ExtractionOutcome};
use crate::indexability::{
    self, Assessment, CanonicalDeclaration, CaptureInfo, CaptureMode, EvidenceStage,
    OmittedEvidence, PageEvidence, ReadState, RobotsDirective,
};
use crate::links::{self, LinkCheckResult, LinkCheckState, LinkOccurrence};
use crate::render::{self, BrowserRenderer, Capture, RenderMode, RenderState, SourceState};
use crate::sitemap;
use crate::structured_data::{self, StructuredBudget};
use crate::url_list::{
    ListCheck, Outcome as ListOutcome, Preview as ListPreview, Scope as ListScope, Seed as ListSeed,
};

/// A small, dependency-free hasher for the crawl's hot maps.
///
/// The default SipHash is a poor fit for short URL and title keys that never leave the
/// process. This is the FxHash mixing function (the one rustc uses): fast, deterministic and
/// good enough for lookups. It is not collision-resistant against an attacker, which is fine
/// for a local desktop spider reading a site it was pointed at.
#[derive(Clone, Copy, Debug, Default)]
struct FastHasher {
    hash: u64,
}

impl FastHasher {
    #[inline]
    fn add(&mut self, word: u64) {
        self.hash = (self.hash.rotate_left(5) ^ word).wrapping_mul(0x51_7c_c1_b7_27_22_0a_95);
    }
}

impl std::hash::Hasher for FastHasher {
    #[inline]
    fn write(&mut self, bytes: &[u8]) {
        let (chunks, rest) = bytes.as_chunks::<8>();
        for chunk in chunks {
            self.add(u64::from_ne_bytes(*chunk));
        }
        if rest.len() >= 4 {
            self.add(u32::from_ne_bytes(rest[..4].try_into().unwrap()) as u64);
            let tail = &rest[4..];
            if !tail.is_empty() {
                self.add(
                    tail[0] as u64
                        | (tail.get(1).copied().unwrap_or(0) as u64) << 8
                        | (tail.get(2).copied().unwrap_or(0) as u64) << 16,
                );
            }
        } else if !rest.is_empty() {
            let mut word = 0_u64;
            for (index, byte) in rest.iter().enumerate() {
                word |= (*byte as u64) << (index * 8);
            }
            self.add(word);
        }
    }

    #[inline]
    fn finish(&self) -> u64 {
        self.hash
    }
}

type FastMap<K, V> = HashMap<K, V, BuildHasherDefault<FastHasher>>;
type FastSet<T> = HashSet<T, BuildHasherDefault<FastHasher>>;
type SitemapFetcher<'a> =
    dyn Fn(&str, &dyn Fn() -> bool, &dyn Fn(u64)) -> sitemap::FetchedBytes + Sync + 'a;

fn fast_set<T: std::hash::Hash + Eq>(capacity: usize) -> FastSet<T> {
    let mut set = FastSet::default();
    set.reserve(capacity);
    set
}

fn fast_map<K: std::hash::Hash + Eq, V>(capacity: usize) -> FastMap<K, V> {
    let mut map = FastMap::default();
    map.reserve(capacity);
    map
}

pub const DEFAULT_MAX_PAGES: usize = 40;
pub const MAX_DEPTH: u8 = 3;
pub const TITLE_MIN: usize = 30;
pub const TITLE_MAX: usize = 60;
pub const META_MIN: usize = 70;
pub const META_MAX: usize = 160;

/// Sent on every crawl request (HTML fetches, robots.txt, sitemaps, and Browser mode), so site
/// owners see the release that visited them. The version comes from `Cargo.toml` at build time.
pub const USER_AGENT: &str = concat!(
    "CalmToad/",
    env!("CARGO_PKG_VERSION"),
    " (+https://calmtoad.com)"
);
/// Fetches run in parallel because almost all of a crawl is spent waiting on the network.
/// The cap keeps us fast without hammering a small site.
const PARALLEL_REQUESTS: usize = 16;
const MAX_BODY_BYTES: u64 = 1_000_000;
/// Error and redirect bodies we are willing to read just to keep the connection reusable.
const DRAIN_BYTES: u64 = 64 * 1024;
/// How long the pool rests after a server pushes back, when it sent no `Retry-After`.
const PAUSE_PUSHBACK_MS: u64 = 1_000;
/// Longest server `Retry-After` the crawler waits out before retrying. Storefront bot
/// protection commonly asks for a full minute; a shorter cap retries inside the penalty.
const MAX_RETRY_AFTER_MS: u64 = 120_000;
/// Transient failures get a few retries before they become crawl results.
const FETCH_ATTEMPTS: usize = 4;
/// First spacing between request starts after the server pushes back (a 429 or 503). The
/// pool spreads its retries instead of resuming every worker at once.
const PUSHBACK_PACE_START_MS: u64 = 250;
/// Upper bound for the adaptive spacing between request starts after pushback.
const PUSHBACK_PACE_MAX_MS: u64 = 4_000;
/// Once the adaptive pace has eased back to this, normal unthrottled fetching resumes.
const PUSHBACK_PACE_FLOOR_MS: u64 = 50;
/// Consecutive non-throttled responses needed before the adaptive pace halves.
const PUSHBACK_RECOVER_STREAK: usize = 25;
/// Repeated pushbacks within this window count as one wave, so a burst of 429s from several
/// workers raises the pace once instead of once per worker.
const PUSHBACK_PACE_DEBOUNCE_SECS: u64 = 5;

/// One `<link rel="alternate" hreflang="...">` entry observed on a page.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct HreflangAlternate {
    pub lang: String,
    pub href: String,
}

/// True when `og:image` is an absolute HTTP(S) URL with a host (social platforms ignore relative paths).
pub fn is_valid_og_image_url(raw: &str) -> bool {
    Url::parse(raw.trim())
        .is_ok_and(|u| matches!(u.scheme(), "http" | "https") && u.host_str().is_some())
}

/// True when `lang` is `x-default` or a well-formed BCP 47 language tag (e.g. `en`, `en-US`, `zh-Hans`).
pub fn is_valid_hreflang(lang: &str) -> bool {
    let trimmed = lang.trim();
    if trimmed.eq_ignore_ascii_case("x-default") {
        return true;
    }
    let mut parts = trimmed.split('-');
    let Some(primary) = parts.next() else {
        return false;
    };
    if !(2..=3).contains(&primary.len()) || !primary.bytes().all(|b| b.is_ascii_alphabetic()) {
        return false;
    }
    parts.all(|sub| (2..=4).contains(&sub.len()) && sub.bytes().all(|b| b.is_ascii_alphanumeric()))
}

/// Coverage state for one page-level AI-readiness check.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AiCheckCoverage {
    /// The check ran on a complete HTML capture and nothing was truncated.
    Complete,
    /// The check ran on a truncated or incomplete capture, or hit a bound; a clean result is
    /// never claimed from partial evidence.
    Partial,
    /// The response has no HTML document to inspect (non-HTML or non-200 answer).
    NotApplicable,
    /// No HTML capture was available to inspect; unknown is never treated as clean.
    #[default]
    Unavailable,
}

impl AiCheckCoverage {
    pub fn label(self) -> &'static str {
        match self {
            Self::Complete => "Complete",
            Self::Partial => "Partial",
            Self::NotApplicable => "Not applicable",
            Self::Unavailable => "Unavailable",
        }
    }

    /// True only when the check completed with nothing truncated.
    pub fn is_complete(self) -> bool {
        self == Self::Complete
    }

    /// True when the check ran, completely or partially, so observed evidence is meaningful.
    pub fn ran(self) -> bool {
        matches!(self, Self::Complete | Self::Partial)
    }
}

/// AI & agent-readiness evidence captured for one page: snippet/archive directives, hidden
/// prompt-injection signals and, for Browser captures with both documents, a raw-HTML vs
/// rendered-DOM diff. Shared through an `Arc` on [`Page`].
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct PageAiChecks {
    /// Which HTML document the snippet/archive audit read (source HTML first, else rendered).
    pub snippet_stage: EvidenceStage,
    pub snippet_coverage: AiCheckCoverage,
    pub snippet: crate::ai_checks::SnippetArchiveReport,
    /// Which HTML document the hidden prompt-injection scan read.
    pub injection_stage: EvidenceStage,
    pub injection_coverage: AiCheckCoverage,
    pub injection: crate::ai_checks::InjectionScanReport,
    /// Present only when both raw source HTML and the browser-rendered DOM were captured.
    pub dom_diff_coverage: AiCheckCoverage,
    pub dom_diff: Option<Box<crate::ai_checks::HtmlDomDiff>>,
    /// Complete raw HTML byte length when the raw response body was read in full.
    pub raw_html_bytes: Option<usize>,
    pub raw_html_size: Option<crate::ai_checks::RawHtmlSize>,
}

impl Default for PageAiChecks {
    fn default() -> Self {
        Self {
            snippet_stage: EvidenceStage::Document,
            snippet_coverage: AiCheckCoverage::Unavailable,
            snippet: crate::ai_checks::SnippetArchiveReport::default(),
            injection_stage: EvidenceStage::Document,
            injection_coverage: AiCheckCoverage::Unavailable,
            injection: crate::ai_checks::InjectionScanReport::default(),
            dom_diff_coverage: AiCheckCoverage::NotApplicable,
            dom_diff: None,
            raw_html_bytes: None,
            raw_html_size: None,
        }
    }
}

/// Run the pure page-level AI-readiness checks for one crawl result.
///
/// `raw_html` is the response body (HTML mode, or the browser's pre-script source capture);
/// `rendered_html` is the browser-rendered DOM. `raw_complete` / `rendered_complete` are true
/// only when that document was captured in full. A truncated capture, a hit bound, or a missing
/// document is recorded as `Partial`/`Unavailable`, never as a clean result.
#[allow(clippy::too_many_arguments)]
pub fn audit_page_ai(
    status: u16,
    content_type: &str,
    raw_html: Option<&str>,
    raw_complete: bool,
    rendered_html: Option<&str>,
    rendered_complete: bool,
    x_robots_tag: &[String],
) -> PageAiChecks {
    if status == 0 {
        return PageAiChecks::default();
    }
    if status != 200 || !is_html(content_type, "") {
        return PageAiChecks {
            snippet_coverage: AiCheckCoverage::NotApplicable,
            injection_coverage: AiCheckCoverage::NotApplicable,
            dom_diff_coverage: AiCheckCoverage::NotApplicable,
            ..PageAiChecks::default()
        };
    }
    let x_refs: Vec<&str> = x_robots_tag.iter().map(String::as_str).collect();
    let (snippet_stage, snippet_coverage, snippet) = if let Some(html) = raw_html {
        let report = crate::ai_checks::audit_snippet_directives(html, &x_refs);
        let coverage = if raw_complete && !report.truncated {
            AiCheckCoverage::Complete
        } else {
            AiCheckCoverage::Partial
        };
        (EvidenceStage::Document, coverage, report)
    } else if let Some(html) = rendered_html {
        let report = crate::ai_checks::audit_snippet_directives(html, &x_refs);
        let coverage = if rendered_complete && !report.truncated {
            AiCheckCoverage::Complete
        } else {
            AiCheckCoverage::Partial
        };
        (EvidenceStage::Rendered, coverage, report)
    } else {
        (
            EvidenceStage::Document,
            AiCheckCoverage::Unavailable,
            crate::ai_checks::SnippetArchiveReport::default(),
        )
    };
    let (injection_stage, injection_coverage, injection) = if let Some(html) = raw_html {
        let report = crate::ai_checks::scan_hidden_prompt_injection(html);
        let coverage = if raw_complete && !report.truncated {
            AiCheckCoverage::Complete
        } else {
            AiCheckCoverage::Partial
        };
        (EvidenceStage::Document, coverage, report)
    } else if let Some(html) = rendered_html {
        let report = crate::ai_checks::scan_hidden_prompt_injection(html);
        let coverage = if rendered_complete && !report.truncated {
            AiCheckCoverage::Complete
        } else {
            AiCheckCoverage::Partial
        };
        (EvidenceStage::Rendered, coverage, report)
    } else {
        (
            EvidenceStage::Document,
            AiCheckCoverage::Unavailable,
            crate::ai_checks::InjectionScanReport::default(),
        )
    };
    let (dom_diff_coverage, dom_diff) = match (raw_html, rendered_html) {
        (Some(raw), Some(rendered)) => {
            let diff = crate::ai_checks::diff_raw_vs_rendered(raw, rendered);
            let coverage = if raw_complete && rendered_complete {
                AiCheckCoverage::Complete
            } else {
                AiCheckCoverage::Partial
            };
            (coverage, Some(Box::new(diff)))
        }
        _ => (AiCheckCoverage::NotApplicable, None),
    };
    let (raw_html_bytes, raw_html_size) = match raw_html {
        Some(raw) if raw_complete => (
            Some(raw.len()),
            Some(crate::ai_checks::classify_raw_html_size(raw.len())),
        ),
        _ => (None, None),
    };
    PageAiChecks {
        snippet_stage,
        snippet_coverage,
        snippet,
        injection_stage,
        injection_coverage,
        injection,
        dom_diff_coverage,
        dom_diff,
        raw_html_bytes,
        raw_html_size,
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Page {
    pub url: String,
    pub status: u16,
    pub content_type: String,
    pub title: String,
    pub meta_description: String,
    /// Open Graph social preview tags (`og:title`, `og:description`, `og:image`).
    pub og_title: String,
    pub og_description: String,
    pub og_image: String,
    /// Root `<html lang="...">` attribute value, if present.
    pub html_lang: String,
    /// `<link rel="alternate" hreflang="...">` declarations observed on the page (bounded to 64).
    pub hreflangs: Vec<HreflangAlternate>,
    /// True when the HTML includes a non-empty `<meta name="viewport">`.
    pub has_viewport: bool,
    /// Count of insecure `http://` images, scripts, or stylesheets referenced on an `https://` page.
    pub mixed_content: usize,
    pub h1s: Vec<String>,
    /// Compatibility derivative of the assessment: an applicable generic or Googlebot rule.
    /// The authoritative object is [`Page::indexability`].
    pub noindex: bool,
    pub words: usize,
    pub redirect_to: String,
    pub error: String,
    pub depth: u8,
    /// Compatibility derivative: the first valid HTML canonical target, normalized like `url`.
    /// The authoritative evidence is [`Page::indexability`].
    pub canonical: String,
    pub images: usize,
    pub images_missing_alt: usize,
    /// Same-host links found on the page, normalized like `url`.
    ///
    /// The vector is shared so an inventory snapshot can retain the page without copying a
    /// potentially large link list. Pages are never mutated after publication except through
    /// `Arc::make_mut` during the pre-publication check pass.
    pub links: Arc<Vec<String>>,
    /// Individual anchor occurrences, including skipped and external destinations.
    pub link_evidence: Arc<Vec<LinkOccurrence>>,
    /// Nonempty when this page's retained link evidence hit a page or run cap.
    pub link_evidence_limit: String,
    /// Custom CSS extraction outcomes for this page, in rule order.
    pub extraction: Arc<Vec<ExtractionOutcome>>,
    /// Nonempty when extraction stopped at a per-page or per-run cap.
    pub extraction_limit: String,
    /// Duplicate-content evidence for the selected capture, shared across clones.
    pub content: Arc<ContentEvidence>,
    /// JSON-LD block inventory and JSON syntax evidence for the selected capture, shared across
    /// clones and snapshots.
    pub structured: Arc<structured_data::PageReport>,
    /// Opt-in accessibility evidence for the selected Browser capture, shared across clones.
    pub accessibility: Arc<accessibility::Report>,
    /// True when the HTML response looks like a client-rendered JS app shell (minimal text,
    /// script tags, and an SPA mount root, module script, or JavaScript noscript notice).
    pub js_app_shell: bool,
    /// The one evidence-backed indexability assessment every view reads.
    pub indexability: Assessment,
    /// AI & agent-readiness evidence (snippet/archive directives, hidden prompt-injection scan,
    /// raw-vs-rendered DOM diff). Shared across clones and snapshots.
    pub ai: Arc<PageAiChecks>,
}

impl Page {
    pub fn h1(&self) -> String {
        self.h1s.join(" · ")
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Limits {
    pub max_pages: usize,
    pub max_depth: u8,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            max_pages: DEFAULT_MAX_PAGES,
            max_depth: MAX_DEPTH,
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct Fetched {
    pub status: u16,
    pub content_type: String,
    pub location: String,
    pub body: String,
    pub error: String,
    /// `Retry-After` in milliseconds, when a rate-limited server sent one.
    pub retry_after_ms: u64,
    /// Every bounded `X-Robots-Tag` directive, including agent scopes.
    pub header_directives: Vec<RobotsDirective>,
    /// Raw `X-Robots-Tag` header values as received, for snippet/archive directive audits.
    pub x_robots_tag: Vec<String>,
    /// More header directives were present than the evidence cap retained.
    pub header_truncated: bool,
    /// Effective restrictions from header directives beyond the retained cap.
    pub header_omitted: OmittedEvidence,
    /// Whether the body was read completely, truncated at the crawl limit, or not read.
    pub read: ReadState,
}

#[derive(Clone, Debug, Default)]
pub struct Outcome {
    /// The streaming UI consumes pages as they land; the final outcome keeps them for callers
    /// that want the whole set at once (and for tests).
    #[cfg_attr(not(test), allow(dead_code))]
    pub pages: Vec<Page>,
    pub message: String,
}

/// Per-crawl choices. Links-only callers keep the old behavior with the default.
#[derive(Clone, Debug, Default)]
pub struct CrawlOptions {
    /// Read the seed origin's sitemaps and schedule the URLs they list.
    pub sitemaps: bool,
    /// Capture pages with the fast HTTP fetch or a local headless browser.
    pub rendering: RenderMode,
    /// An explicit Chrome/Chromium for Browser mode. `None` discovers one.
    pub browser_path: Option<PathBuf>,
    /// Check observed external anchors and same-host document downloads after the page crawl.
    pub check_links: bool,
    /// Draft rules are compiled once before any page work starts.
    pub extraction_rules: Vec<extract::ExtractionRule>,
    /// The run's structured-data evidence ledger. The window supplies this so its immutable
    /// page snapshots, visible-result caches and exports reserve against the same 128 MiB
    /// budget as captured evidence instead of adding an unaccounted second cache.
    pub structured_budget: Option<Arc<StructuredBudget>>,
    /// Run the opt-in accessibility audit after Browser capture. Off by default.
    pub accessibility: bool,
    /// The run's accessibility evidence ledger. Kept separate from structured-data evidence.
    pub accessibility_budget: Option<Arc<accessibility::Budget>>,
    /// Already-crawled URLs to skip when resuming a page-capped crawl.
    pub resume_seen: Vec<String>,
    /// Unvisited `(url, depth)` frontier to continue from when resuming a page-capped crawl.
    pub resume_frontier: Vec<(String, u8)>,
}

/// Everything the window streams while a crawl runs.
#[derive(Clone, Debug)]
pub enum CrawlEvent {
    /// Boxed because a fully assessed page is much larger than the sitemap variants.
    Page(Box<Page>),
    /// Raw `robots.txt` text fetched for the seed origin, used for AI-bot access audits.
    RobotsTxt(String),
    /// `/llms.txt` availability check at the seed origin.
    LlmsTxt(crate::aeo::LlmsTxtStatus),
    SitemapFile(sitemap::SitemapFile),
    SitemapUrl(sitemap::SitemapUrl),
    SitemapPartial(String),
    /// Discovery finished; page fetches for the listed URLs may still be running.
    SitemapDone,
    /// Optional external/document checks started with this many unique destinations.
    LinkCheckStarted(usize),
    /// One optional destination check finished.
    LinkCheck(String, LinkCheckResult),
    /// One submitted URL-list row reached a final coverage state. The row identities come from
    /// the caller's preview so duplicates and convergence stay distinguishable.
    ListCheck(ListCheck),
}

/// The whole result of one crawl, including the sitemap report.
#[derive(Clone, Debug, Default)]
pub struct CrawlResult {
    pub pages: Vec<Page>,
    pub message: String,
    pub sitemap: sitemap::SitemapReport,
    /// Why the crawl ended, as a typed fact rather than a presentation string.
    pub outcome: CrawlOutcome,
    /// A browser setup failure, separate from page/domain failures. The message stays short
    /// for the run summary; this detail belongs behind the browser setup disclosure.
    pub setup_failure: Option<String>,
    /// The retained link-evidence tail hit the run cap.
    pub link_evidence_limited: bool,
    /// Final per-submitted-row coverage for a URL-list run. Empty for an ordinary crawl.
    pub list: Vec<ListCheck>,
    /// Raw `robots.txt` text fetched for the seed origin, if present.
    pub robots_txt: Option<String>,
    /// `/llms.txt` availability at the seed origin, if probed.
    pub llms_txt: Option<crate::aeo::LlmsTxtStatus>,
}

/// How a crawl ended.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum CrawlOutcome {
    #[default]
    Completed,
    /// The user stopped it.
    Stopped,
    /// The crawl reached its page budget.
    Limited,
    /// No page could be checked, or startup failed.
    Failed,
    /// robots.txt refused the seed before any page work started.
    Blocked,
}

#[derive(Clone, Debug, Default)]
pub(crate) struct Robots {
    rules: Vec<RobotsRule>,
    crawl_delay_ms: u64,
    /// `Sitemap:` declarations, which are independent of user-agent groups.
    sitemaps: Vec<String>,
    /// Retained raw `robots.txt` text (bounded) for AEO bot-access auditing.
    raw: String,
}

#[derive(Clone, Debug)]
struct RobotsRule {
    allow: bool,
    pattern: String,
    length: usize,
}

impl Robots {
    pub(crate) fn parse(body: &str, user_agent: &str) -> Self {
        #[derive(Default)]
        struct Group {
            agents: Vec<String>,
            rules: Vec<(bool, String)>,
            delay_ms: u64,
        }

        let mut groups: Vec<Group> = Vec::new();
        let mut current: Option<Group> = None;
        let mut after_agent = false;
        let mut sitemaps: Vec<String> = Vec::new();
        for raw in body.lines() {
            let line = raw.split('#').next().unwrap_or("").trim();
            let Some((field, value)) = line.split_once(':') else {
                continue;
            };
            let field = field.trim();
            let value = value.trim();
            if field.eq_ignore_ascii_case("sitemap") {
                if !value.is_empty() && !sitemaps.iter().any(|seen| seen == value) {
                    sitemaps.push(value.to_string());
                }
                continue;
            }
            if field.eq_ignore_ascii_case("user-agent") {
                if !after_agent {
                    if let Some(group) = current.take() {
                        groups.push(group);
                    }
                    current = Some(Group::default());
                }
                if let Some(group) = current.as_mut()
                    && !value.is_empty()
                {
                    group.agents.push(value.to_ascii_lowercase());
                }
                after_agent = true;
                continue;
            }
            after_agent = false;
            let Some(group) = current.as_mut() else {
                continue;
            };
            if field.eq_ignore_ascii_case("allow") || field.eq_ignore_ascii_case("disallow") {
                if !value.is_empty() {
                    group
                        .rules
                        .push((field.eq_ignore_ascii_case("allow"), value.to_string()));
                }
            } else if field.eq_ignore_ascii_case("crawl-delay")
                && let Ok(seconds) = value.parse::<f64>()
                && seconds.is_finite()
                && seconds > 0.0
            {
                group.delay_ms = (seconds * 1_000.0).round() as u64;
            }
        }
        if let Some(group) = current {
            groups.push(group);
        }

        let agent = user_agent.to_ascii_lowercase();
        let mut best = 0;
        let mut matched: Vec<&Group> = Vec::new();
        let mut wildcard: Vec<&Group> = Vec::new();
        for group in &groups {
            for token in &group.agents {
                if token == "*" {
                    wildcard.push(group);
                } else if agent.contains(token.as_str()) {
                    if token.len() > best {
                        best = token.len();
                        matched.clear();
                        matched.push(group);
                    } else if token.len() == best {
                        matched.push(group);
                    }
                }
            }
        }
        if matched.is_empty() {
            matched = wildcard;
        }

        let mut rules = Vec::new();
        let mut crawl_delay_ms = 0;
        for group in matched {
            crawl_delay_ms = crawl_delay_ms.max(group.delay_ms);
            for (allow, pattern) in &group.rules {
                rules.push(RobotsRule {
                    allow: *allow,
                    pattern: pattern.clone(),
                    length: pattern.len(),
                });
            }
        }
        Self {
            rules,
            crawl_delay_ms,
            sitemaps,
            raw: body.to_string(),
        }
    }

    pub(crate) fn allows(&self, path: &str) -> bool {
        let mut best: Option<(usize, bool)> = None;
        for rule in &self.rules {
            if !robots_pattern_matches(&rule.pattern, path) {
                continue;
            }
            let replace = match best {
                None => true,
                Some((length, allow)) => {
                    rule.length > length || (rule.length == length && rule.allow && !allow)
                }
            };
            if replace {
                best = Some((rule.length, rule.allow));
            }
        }
        best.is_none_or(|(_, allow)| allow)
    }

    fn crawl_delay(&self) -> Option<Duration> {
        (self.crawl_delay_ms > 0).then(|| Duration::from_millis(self.crawl_delay_ms))
    }
}

/// Match a `robots.txt` `Allow`/`Disallow` pattern supporting `*` wildcards and trailing `$`
/// end-anchors. Shared between the crawler and the AEO AI-bot audit.
pub(crate) fn robots_pattern_matches(pattern: &str, path: &str) -> bool {
    if pattern.is_empty() {
        return false;
    }
    let (pattern, anchored) = match pattern.strip_suffix('$') {
        Some(pattern) => (pattern, true),
        None => (pattern, false),
    };
    if pattern.is_empty() {
        return false;
    }
    let pat = pattern.as_bytes();
    let txt = path.as_bytes();
    let (mut pi, mut ti) = (0usize, 0usize);
    let (mut star_pi, mut star_ti) = (None, 0usize);

    while ti < txt.len() {
        if pi < pat.len() && pat[pi] == b'*' {
            star_pi = Some(pi);
            pi += 1;
            star_ti = ti;
        } else if !anchored && pi == pat.len() {
            return true;
        } else if pi < pat.len() && pat[pi] == txt[ti] {
            pi += 1;
            ti += 1;
        } else if let Some(sp) = star_pi {
            pi = sp + 1;
            star_ti += 1;
            ti = star_ti;
        } else {
            return false;
        }
    }
    while pi < pat.len() && pat[pi] == b'*' {
        pi += 1;
    }
    pi == pat.len()
}

pub(crate) fn request_path(url: &Url) -> Cow<'_, str> {
    match url.query() {
        Some(query) => Cow::Owned(format!("{}?{}", url.path(), query)),
        None => Cow::Borrowed(url.path()),
    }
}

static ROBOTS_CACHE: OnceLock<Mutex<HashMap<String, Option<Robots>>>> = OnceLock::new();

fn robots_for(
    seed: &Url,
    fetch: &(impl Fn(&str) -> Fetched + Sync),
    cache: bool,
) -> Option<Robots> {
    let origin = seed.origin().ascii_serialization();
    if cache {
        let cache = ROBOTS_CACHE.get_or_init(|| Mutex::new(HashMap::new()));
        if let Some(hit) = cache.lock().unwrap().get(&origin) {
            return hit.clone();
        }
    }
    let fetched = fetch(&format!("{origin}/robots.txt"));
    let robots = (fetched.status == 200 && !fetched.body.is_empty())
        .then(|| Robots::parse(&fetched.body, USER_AGENT));
    if cache {
        let cache = ROBOTS_CACHE.get_or_init(|| Mutex::new(HashMap::new()));
        cache.lock().unwrap().insert(origin, robots.clone());
    }
    robots
}

/// A URL-list run is strict about robots evidence: a policy that cannot be read is not
/// permission. Redirect destinations are checked through the same per-origin cache.
fn list_robots_policy(
    origin: &str,
    fetch: &(impl Fn(&str) -> Fetched + Sync),
    policies: &mut HashMap<String, RobotsPolicy>,
) -> RobotsPolicy {
    if let Some(policy) = policies.get(origin) {
        return policy.clone();
    }
    let fetched = fetch(&format!("{origin}/robots.txt"));
    let policy = if fetched.status == 200 {
        if fetched.body.is_empty() {
            RobotsPolicy::Known(None)
        } else {
            RobotsPolicy::Known(Some(Robots::parse(&fetched.body, USER_AGENT)))
        }
    } else if (400..500).contains(&fetched.status) {
        RobotsPolicy::Known(None)
    } else if !fetched.error.is_empty() {
        RobotsPolicy::Unavailable(fetched.error)
    } else {
        RobotsPolicy::Unavailable(format!("robots.txt returned HTTP {}", fetched.status))
    };
    policies.insert(origin.to_string(), policy.clone());
    policy
}

fn list_origin(url: &Url) -> String {
    url.origin().ascii_serialization()
}

/// The scope permits both schemes on their default ports and, for a fixture seed, its explicit
/// non-default port. Prefetch every possible in-scope origin so redirects and Browser navigation
/// never find an allowed origin without a resolved robots policy.
fn list_scope_origins(seed: &Url) -> Vec<Url> {
    let mut origins: Vec<Url> = Vec::new();
    for scheme in ["http", "https"] {
        for port in [seed.port(), None] {
            let mut url = seed.clone();
            if url.set_scheme(scheme).is_err() {
                continue;
            }
            url.set_path("/");
            url.set_query(None);
            url.set_fragment(None);
            if url.set_port(port).is_err() {
                continue;
            }
            let origin = list_origin(&url);
            if !origins.iter().any(|seen| list_origin(seen) == origin) {
                origins.push(url);
            }
        }
    }
    origins
}

fn list_policy_blocks(policy: &RobotsPolicy, url: &Url) -> Option<String> {
    match policy {
        RobotsPolicy::Known(Some(robots)) if !robots.allows(&request_path(url)) => {
            Some("robots.txt disallows this URL".into())
        }
        RobotsPolicy::Unavailable(reason) => {
            Some(format!("robots.txt could not be read: {reason}"))
        }
        _ => None,
    }
}

fn list_policies_allow(policies: &HashMap<String, RobotsPolicy>, url: &Url) -> bool {
    policies
        .get(&list_origin(url))
        .is_some_and(|policy| list_policy_blocks(policy, url).is_none())
}

#[derive(Clone, Debug, Default)]
pub struct Audit {
    /// Values seen so far, kept so a streaming caller can add one page at a time without
    /// rebuilding the sets. The duplicate sets only hold values seen more than once.
    title_seen: FastSet<String>,
    meta_seen: FastSet<String>,
    h1_seen: FastSet<String>,
    title_dups: FastSet<String>,
    meta_dups: FastSet<String>,
    h1_dups: FastSet<String>,
    /// Redirect source → target, for spotting chains.
    redirects: FastMap<String, String>,
    /// How many crawled pages link to each URL.
    inbound: FastMap<String, usize>,
    /// URLs that ended in an error, used to find broken outbound links.
    broken_targets: FastSet<String>,
    /// Source URL → (broken outbound count, first broken target).
    broken_links: FastMap<String, (usize, String)>,
    /// Reused by `push` so normalizing one page's fields does not allocate per page.
    scratch: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DuplicateField {
    Title,
    Meta,
    H1,
}

impl Audit {
    pub fn from_pages(pages: &[Page]) -> Self {
        let mut audit = Self {
            inbound: fast_map(pages.len()),
            redirects: fast_map(pages.len() / 16),
            title_seen: fast_set(pages.len()),
            meta_seen: fast_set(pages.len()),
            h1_seen: fast_set(pages.len()),
            ..Self::default()
        };
        // `inbound` is only ever read for URLs that became pages, so links to anything else
        // do not need an entry. Count in a borrowed-key map first: one hash per link, and no
        // string copies until the final map is built.
        let mut inbound: FastMap<&str, usize> = fast_map(pages.len());
        for page in pages {
            inbound.entry(page.url.as_str()).or_insert(0);
            if (300..400).contains(&page.status) && !page.redirect_to.is_empty() {
                audit
                    .redirects
                    .insert(page.url.clone(), page.redirect_to.clone());
            }
            if is_broken_status(page.status) {
                audit.broken_targets.insert(page.url.clone());
            }
        }
        let has_broken = !audit.broken_targets.is_empty();
        for page in pages {
            for link in page.links.iter() {
                let Some(count) = inbound.get_mut(link.as_str()) else {
                    continue;
                };
                *count += 1;
                if has_broken && audit.broken_targets.contains(link) {
                    audit.record_broken_link(page, link);
                }
            }
        }
        for (url, count) in inbound {
            if count > 0 {
                audit.inbound.insert(url.to_string(), count);
            }
        }
        let mut buffer = String::new();
        for page in pages {
            if !auditable(page) {
                continue;
            }
            collect_duplicate(
                &mut audit.title_seen,
                &mut audit.title_dups,
                &mut buffer,
                &page.title,
            );
            collect_duplicate(
                &mut audit.meta_seen,
                &mut audit.meta_dups,
                &mut buffer,
                &page.meta_description,
            );
            if page.h1s.len() == 1 {
                collect_duplicate(
                    &mut audit.h1_seen,
                    &mut audit.h1_dups,
                    &mut buffer,
                    &page.h1s[0],
                );
            }
        }
        audit
    }

    /// Add one page to the audit without rebuilding anything already counted.
    ///
    /// A streaming crawl calls this for each page as it lands. Broken-link backfill is handled
    /// separately by `rebuild_broken_links`, because a page that is broken may have been linked
    /// from pages that arrived earlier.
    pub fn push(&mut self, page: &Page) {
        if (300..400).contains(&page.status) && !page.redirect_to.is_empty() {
            self.redirects
                .insert(page.url.clone(), page.redirect_to.clone());
        }
        let broken = is_broken_status(page.status);
        if broken {
            self.broken_targets.insert(page.url.clone());
        }
        // Most crawls have no broken pages at all; skip the lookup for every link when so.
        let has_broken = !self.broken_targets.is_empty();
        for link in page.links.iter() {
            // Clone only when the link is new; most links repeat across pages.
            match self.inbound.get_mut(link.as_str()) {
                Some(count) => *count += 1,
                None => {
                    self.inbound.insert(link.clone(), 1);
                }
            }
            if has_broken && self.broken_targets.contains(link) {
                self.record_broken_link(page, link);
            }
        }
        if !auditable(page) {
            return;
        }
        let Self {
            title_seen,
            meta_seen,
            h1_seen,
            title_dups,
            meta_dups,
            h1_dups,
            scratch,
            ..
        } = self;
        collect_duplicate(title_seen, title_dups, scratch, &page.title);
        collect_duplicate(meta_seen, meta_dups, scratch, &page.meta_description);
        if page.h1s.len() == 1 {
            collect_duplicate(h1_seen, h1_dups, scratch, &page.h1s[0]);
        }
    }

    fn record_broken_link(&mut self, page: &Page, link: &str) {
        let entry = self
            .broken_links
            .entry(page.url.clone())
            .or_insert_with(|| (0, String::new()));
        entry.0 += 1;
        if entry.1.is_empty() {
            entry.1 = link.to_string();
        }
    }

    /// Recompute outbound broken-link counts from every page seen so far.
    ///
    /// Cheap to skip when nothing is broken, which is the common case.
    pub fn rebuild_broken_links(&mut self, pages: &[Page]) {
        self.broken_links.clear();
        if self.broken_targets.is_empty() {
            return;
        }
        for page in pages {
            for link in page.links.iter() {
                if self.broken_targets.contains(link) {
                    self.record_broken_link(page, link);
                }
            }
        }
    }

    pub fn inbound(&self, page: &Page) -> usize {
        self.inbound.get(&page.url).copied().unwrap_or(0)
    }

    /// Whether these rows would show a broken-link finding.
    pub fn has_broken_links(&self, page: &Page) -> bool {
        self.broken_links.contains_key(&page.url)
    }

    /// Other auditable pages whose title normalizes to this page's title.
    pub fn title_duplicate_peers<'a>(&self, pages: &'a [Page], page: &Page) -> Vec<&'a Page> {
        self.duplicate_peers(
            pages,
            page,
            &page.title,
            &self.title_dups,
            DuplicateField::Title,
        )
    }

    /// Other auditable pages whose meta description normalizes to this page's.
    pub fn meta_duplicate_peers<'a>(&self, pages: &'a [Page], page: &Page) -> Vec<&'a Page> {
        self.duplicate_peers(
            pages,
            page,
            &page.meta_description,
            &self.meta_dups,
            DuplicateField::Meta,
        )
    }

    /// Other auditable pages whose single H1 normalizes to this page's single H1.
    pub fn h1_duplicate_peers<'a>(&self, pages: &'a [Page], page: &Page) -> Vec<&'a Page> {
        if page.h1s.len() != 1 {
            return Vec::new();
        }
        self.duplicate_peers(pages, page, &page.h1s[0], &self.h1_dups, DuplicateField::H1)
    }

    fn duplicate_peers<'a>(
        &self,
        pages: &'a [Page],
        page: &Page,
        value: &str,
        dups: &FastSet<String>,
        field: DuplicateField,
    ) -> Vec<&'a Page> {
        let key = norm(value);
        if key.is_empty() || !dups.contains(&key) {
            return Vec::new();
        }
        pages
            .iter()
            .filter(|other| other.url != page.url && auditable(other))
            .filter(|other| {
                let other_value = match field {
                    DuplicateField::Title => &other.title,
                    DuplicateField::Meta => &other.meta_description,
                    DuplicateField::H1 => {
                        if other.h1s.len() != 1 {
                            return false;
                        }
                        &other.h1s[0]
                    }
                };
                norm(other_value) == key
            })
            .collect()
    }

    /// Pages that contain an observed link to this page.
    pub fn inbound_sources<'a>(&self, pages: &'a [Page], page: &Page) -> Vec<&'a Page> {
        let mut seen: FastSet<&str> = FastSet::default();
        pages
            .iter()
            .filter(|other| other.url != page.url)
            .filter(|other| other.links.iter().any(|link| link == &page.url))
            .filter(|other| seen.insert(other.url.as_str()))
            .collect()
    }

    /// Follow the redirect target chain for this page, stopping at a repeat or eight hops.
    pub fn redirect_chain(&self, page: &Page) -> Vec<String> {
        let mut chain = Vec::new();
        let mut seen: FastSet<&str> = FastSet::default();
        let mut target = page.redirect_to.as_str();
        while !target.is_empty() && chain.len() < 8 && seen.insert(target) {
            chain.push(target.to_string());
            let Some(next) = self.redirects.get(target) else {
                break;
            };
            target = next;
        }
        chain
    }
}

/// The content checks the result views filter on, without formatting their issue text.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ContentCheck {
    Title,
    Meta,
    H1,
    Canonical,
    Images,
}

/// Whether a page has a finding for `check`, using the same rules as the row audit.
pub fn content_issue(page: &Page, audit: &Audit, check: ContentCheck) -> bool {
    let auditable = auditable(page);
    let mut buffer = String::new();
    match check {
        ContentCheck::Title => title_has_issue(page, auditable, audit, &mut buffer),
        ContentCheck::Meta => meta_has_issue(page, auditable, audit, &mut buffer),
        ContentCheck::H1 => h1_has_issue(page, auditable, audit, &mut buffer),
        ContentCheck::Canonical => canonical_has_issue(page, auditable),
        ContentCheck::Images => auditable && page.images_missing_alt > 0,
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Counts {
    pub pages: usize,
    pub title: usize,
    pub meta: usize,
    pub h1: usize,
    pub response: usize,
    pub blocked: usize,
    pub canonical: usize,
    pub images: usize,
    pub links: usize,
}

#[cfg_attr(not(test), allow(dead_code))]
pub fn counts(pages: &[Page]) -> Counts {
    counts_with(pages, &Audit::from_pages(pages))
}

/// Counts with an audit that is already built, for callers that repaint more often than the
/// page set changes.
///
/// Counting only needs to know whether a field has an issue, not what the issue says, so this
/// path avoids building issue strings and reuses one normalization buffer across the page set.
pub fn counts_with(pages: &[Page], audit: &Audit) -> Counts {
    let mut counts = Counts {
        pages: pages.len(),
        ..Counts::default()
    };
    let mut buffer = String::new();
    for page in pages {
        let auditable = auditable(page);
        counts.title += title_has_issue(page, auditable, audit, &mut buffer) as usize;
        counts.meta += meta_has_issue(page, auditable, audit, &mut buffer) as usize;
        counts.h1 += h1_has_issue(page, auditable, audit, &mut buffer) as usize;
        // `response_issue` is empty for a 2xx response. A 429 is the server throttling the
        // crawler, not a site error, so it belongs to coverage rather than the Response count.
        counts.response += (page.status != 429 && !(200..=299).contains(&page.status)) as usize;
        counts.blocked += page.indexability.has_confirmed_issue() as usize;
        counts.canonical += canonical_has_issue(page, auditable) as usize;
        counts.images += (auditable && page.images_missing_alt > 0) as usize;
        counts.links +=
            (!audit.broken_links.is_empty() && audit.broken_links.contains_key(&page.url)) as usize;
    }
    counts
}

/// Character count, with a cheap fast path for the ASCII that dominates real pages.
fn text_len(value: &str) -> usize {
    if value.is_ascii() {
        value.len()
    } else {
        value.chars().count()
    }
}

fn title_has_issue(page: &Page, auditable: bool, audit: &Audit, buffer: &mut String) -> bool {
    if !auditable {
        return false;
    }
    let length = text_len(&page.title);
    length == 0
        || !(TITLE_MIN..=TITLE_MAX).contains(&length)
        || (!audit.title_dups.is_empty()
            && audit.title_dups.contains(norm_into(&page.title, buffer)))
}

fn meta_has_issue(page: &Page, auditable: bool, audit: &Audit, buffer: &mut String) -> bool {
    if !auditable {
        return false;
    }
    let length = text_len(&page.meta_description);
    length == 0
        || !(META_MIN..=META_MAX).contains(&length)
        || (!audit.meta_dups.is_empty()
            && audit
                .meta_dups
                .contains(norm_into(&page.meta_description, buffer)))
}

fn h1_has_issue(page: &Page, auditable: bool, audit: &Audit, buffer: &mut String) -> bool {
    if !auditable {
        return false;
    }
    if page.h1s.is_empty() || page.h1s.len() > 1 {
        return true;
    }
    !audit.h1_dups.is_empty() && audit.h1_dups.contains(norm_into(&page.h1s[0], buffer))
}

fn canonical_has_issue(page: &Page, auditable: bool) -> bool {
    auditable && page.indexability.canonical_needs_attention()
}

/// True when the server gave a complete answer that is not an HTML 200 document, so no
/// selected DOM could exist for document-level inspections.
fn parsed_html_missing_by_response(had_html: bool, status: u16, content_type: &str) -> bool {
    !had_html && status != 0 && (status != 200 || !is_html(content_type, ""))
}

pub fn auditable(page: &Page) -> bool {
    page.status == 200
        && is_html(&page.content_type, "")
        && page.error.is_empty()
        && !matches!(
            page.indexability.evidence.read,
            ReadState::Failed | ReadState::Truncated | ReadState::NotRead
        )
        // An incomplete Browser capture can look whole while scripts, source evidence or the
        // document itself were cut short. Content audits wait until the capture is complete.
        && page.indexability.capture.is_complete()
}

pub fn title_issue(page: &Page, audit: &Audit) -> String {
    let duplicate = !audit.title_dups.is_empty() && audit.title_dups.contains(&norm(&page.title));
    field_issue(page, &page.title, TITLE_MIN, TITLE_MAX, duplicate)
}

pub fn meta_issue(page: &Page, audit: &Audit) -> String {
    let duplicate =
        !audit.meta_dups.is_empty() && audit.meta_dups.contains(&norm(&page.meta_description));
    field_issue(page, &page.meta_description, META_MIN, META_MAX, duplicate)
}

pub fn h1_issue(page: &Page, audit: &Audit) -> String {
    if !auditable(page) {
        return String::new();
    }
    if page.h1s.is_empty() {
        return "Missing".into();
    }
    if page.h1s.len() > 1 {
        return "Multiple".into();
    }
    if !audit.h1_dups.is_empty() && audit.h1_dups.contains(&norm(&page.h1s[0])) {
        return "Duplicate".into();
    }
    String::new()
}

pub fn canonical_issue(page: &Page) -> String {
    if !auditable(page) {
        return String::new();
    }
    page.indexability.canonical_issue_text()
}

pub fn image_issue(page: &Page) -> String {
    if !auditable(page) || page.images_missing_alt == 0 {
        return String::new();
    }
    if page.images_missing_alt == page.images {
        match page.images {
            1 => "1 image without alt".into(),
            n => format!("{n} images without alt"),
        }
    } else {
        format!(
            "{} of {} images without alt",
            page.images_missing_alt, page.images
        )
    }
}

/// A same-host link on a page that ended in an error, or never answered.
pub fn links_issue(page: &Page, audit: &Audit) -> String {
    match audit.broken_links.get(&page.url) {
        None => String::new(),
        Some((1, target)) => format!("Broken link to {}", short_target(target)),
        Some((n, _)) => format!("{n} broken links"),
    }
}

/// A redirect whose target redirects again; the final hop may be several pages away.
pub fn redirect_issue(page: &Page, audit: &Audit) -> String {
    if !(300..400).contains(&page.status) || page.redirect_to.is_empty() {
        return String::new();
    }
    let mut hops = 1_usize;
    let mut target = page.redirect_to.as_str();
    let mut seen: FastSet<&str> = FastSet::default();
    while let Some(next) = audit.redirects.get(target) {
        if hops > 8 || !seen.insert(target) {
            break;
        }
        hops += 1;
        target = next;
    }
    if hops > 1 {
        format!("Chain of {hops}")
    } else {
        String::new()
    }
}

/// True when a status is a broken target for link and response reports. A 429 is the server
/// throttling this crawler, not proof that the URL is missing or broken, so it is excluded
/// and reported as a coverage gap instead.
pub fn is_broken_status(status: u16) -> bool {
    status != 429 && (status == 0 || status >= 400)
}

pub fn response_issue(page: &Page) -> String {
    if page.status == 0 {
        return if page.error.is_empty() {
            "Error".into()
        } else {
            page.error.clone()
        };
    }
    match page.status {
        200..=299 => String::new(),
        300..=399 => {
            if page.redirect_to.is_empty() {
                "Redirect".into()
            } else {
                format!("Redirect to {}", short_target(&page.redirect_to))
            }
        }
        429 => "429 Rate limited".into(),
        400..=499 => format!("{} Client error", page.status),
        500..=599 => format!("{} Server error", page.status),
        status => format!("{status}"),
    }
}

/// `https://` is assumed when the scheme is missing.
pub fn normalize_seed(raw: &str) -> Result<String, String> {
    let raw = raw.trim();
    if raw.is_empty() {
        return Err("Enter a URL to crawl.".into());
    }
    let with_scheme = if raw.contains("://") {
        raw.to_string()
    } else {
        format!("https://{raw}")
    };
    let url = Url::parse(&with_scheme).map_err(|_| format!("Couldn't read “{raw}” as a URL."))?;
    if url.scheme() != "http" && url.scheme() != "https" {
        return Err("Use an http or https URL.".into());
    }
    if url.host_str().is_none() {
        return Err("That URL has no host.".into());
    }
    Ok(url_key(url))
}

#[cfg_attr(not(test), allow(dead_code))]
pub fn crawl_site(seed: &str) -> Outcome {
    let result = crawl_engine(
        seed,
        Limits::default(),
        |url| fetch_once(agent(), url),
        |url, before, backoff| fetch_sitemap(agent(), url, None, before, backoff),
        true,
        CrawlOptions::default(),
        None,
        None,
        None,
        None,
        &mut |_| {},
    );
    Outcome {
        pages: result.pages,
        message: result.message,
    }
}

/// Crawl while reporting every page as soon as it lands. `cancel` is polled between pages so
/// the UI can stop a crawl without waiting for the whole queue to drain.
pub fn crawl_site_stream(
    seed: &str,
    limits: Limits,
    cancel: &AtomicBool,
    on_page: impl FnMut(&Page),
) -> Outcome {
    let mut on_page = on_page;
    let result = crawl_engine(
        seed,
        limits,
        |url| fetch_once(agent(), url),
        |url, before, backoff| fetch_sitemap(agent(), url, Some(cancel), before, backoff),
        true,
        CrawlOptions::default(),
        Some(cancel),
        None,
        None,
        None,
        &mut |event| {
            if let CrawlEvent::Page(page) = event {
                on_page(&page);
            }
        },
    );
    Outcome {
        pages: result.pages,
        message: result.message,
    }
}

/// Crawl with sitemap discovery and stream every update as it happens.
///
/// Browser mode launches one local browser for the whole crawl. A missing or unusable browser
/// is reported before any page work starts, so HTML mode never pays for a browser check.
pub fn crawl_site_with(
    seed: &str,
    limits: Limits,
    options: CrawlOptions,
    cancel: Arc<AtomicBool>,
    mut on_event: impl FnMut(CrawlEvent),
) -> CrawlResult {
    crawl_site_with_mode(seed, limits, options, None, cancel, &mut on_event)
}

/// Check an explicit, already normalized URL list through the ordinary crawl machinery.
///
/// This is the same engine as [`crawl_site_with`]: fetches, robots decisions, redirects,
/// throttling, Browser capture, extraction and evidence are shared. List mode only changes
/// scheduling (no discovered links or sitemaps) and adds per-submitted-row coverage.
pub fn crawl_list_with(
    seed: &str,
    limits: Limits,
    options: CrawlOptions,
    seeds: Vec<ListSeed>,
    cancel: Arc<AtomicBool>,
    mut on_event: impl FnMut(CrawlEvent),
) -> CrawlResult {
    let result = crawl_site_with_mode(seed, limits, options, Some(&seeds), cancel, &mut on_event);
    // Coverage is final only after redirects settle, so emit the complete set once.
    for check in &result.list {
        on_event(CrawlEvent::ListCheck(check.clone()));
    }
    result
}

/// The window entry point. The parsed preview is moved into the crawl thread so the UI does not
/// build seeds or coverage rows for a large list.
pub fn crawl_list_preview_with(
    seed: &str,
    limits: Limits,
    options: CrawlOptions,
    preview: Arc<ListPreview>,
    cancel: Arc<AtomicBool>,
    mut on_event: impl FnMut(CrawlEvent),
) -> CrawlResult {
    let seeds = preview.seeds();
    crawl_list_with(seed, limits, options, seeds, cancel, &mut on_event)
}

/// Deterministic list-mode seam for integration tests. Production uses
/// [`crawl_list_preview_with`].
#[cfg_attr(not(test), allow(dead_code))]
#[allow(clippy::too_many_arguments)]
pub fn crawl_list_with_options(
    seed: &str,
    limits: Limits,
    options: CrawlOptions,
    seeds: Vec<ListSeed>,
    fetch: impl Fn(&str) -> Fetched + Sync,
    cancel: Option<&AtomicBool>,
    mut on_event: impl FnMut(CrawlEvent),
) -> CrawlResult {
    let result = crawl_engine(
        seed,
        limits,
        fetch,
        |_, _, _| sitemap::FetchedBytes::default(),
        false,
        options,
        cancel,
        None,
        None,
        Some(&seeds),
        &mut on_event,
    );
    for check in &result.list {
        on_event(CrawlEvent::ListCheck(check.clone()));
    }
    result
}

fn list_unchecked(seeds: &[ListSeed], reason: &str) -> Vec<ListCheck> {
    seeds
        .iter()
        .map(|seed| ListCheck {
            source_row: seed.source_row,
            outcome: ListOutcome::Unchecked,
            reason: reason.to_string(),
            status: 0,
            final_url: String::new(),
        })
        .collect()
}

fn crawl_site_with_mode(
    seed: &str,
    limits: Limits,
    options: CrawlOptions,
    list_seeds: Option<&[ListSeed]>,
    cancel: Arc<AtomicBool>,
    on_event: &mut dyn FnMut(CrawlEvent),
) -> CrawlResult {
    let browser = match options.rendering {
        RenderMode::Html => None,
        RenderMode::Browser => {
            let config = render::RenderConfig {
                browser_path: options.browser_path.clone(),
                accessibility: options.accessibility,
                ..render::RenderConfig::default()
            };
            match BrowserRenderer::launch(config, cancel.clone()) {
                Ok(renderer) => Some(renderer),
                Err(reason) => {
                    // A stop during startup is not a broken installation, and must not open
                    // browser recovery controls.
                    if cancel.load(Ordering::Relaxed) {
                        return CrawlResult {
                            message: "Stopped before the browser finished starting.".into(),
                            pages: Vec::new(),
                            sitemap: sitemap::SitemapReport::default(),
                            outcome: CrawlOutcome::Stopped,
                            setup_failure: None,
                            link_evidence_limited: false,
                            list: list_seeds
                                .map(|seeds| {
                                    list_unchecked(seeds, "Stopped before the browser started")
                                })
                                .unwrap_or_default(),
                            robots_txt: None,
                            llms_txt: None,
                        };
                    }
                    return CrawlResult {
                        message: "Browser could not start.".into(),
                        pages: Vec::new(),
                        sitemap: sitemap::SitemapReport::default(),
                        outcome: CrawlOutcome::Failed,
                        setup_failure: Some(reason),
                        link_evidence_limited: false,
                        list: list_seeds
                            .map(|seeds| list_unchecked(seeds, "Browser could not start"))
                            .unwrap_or_default(),
                        robots_txt: None,
                        llms_txt: None,
                    };
                }
            }
        }
    };
    let job = browser.as_ref().map(|renderer| BrowserJob {
        renderer,
        cancel: cancel.clone(),
    });
    let extraction = if options.extraction_rules.is_empty() {
        None
    } else {
        match extract::CompiledRules::compile(&options.extraction_rules) {
            Ok(compiled) => Some(compiled),
            Err(errors) => {
                return CrawlResult {
                    message: format!(
                        "Custom extraction rules are invalid: {}",
                        errors
                            .first()
                            .map(|error| error.message.as_str())
                            .unwrap_or("check the rule fields")
                    ),
                    outcome: CrawlOutcome::Failed,
                    list: list_seeds
                        .map(|seeds| list_unchecked(seeds, "Extraction rules are invalid"))
                        .unwrap_or_default(),
                    ..CrawlResult::default()
                };
            }
        }
    };
    let llms_txt = if list_seeds.is_none()
        && options.resume_frontier.is_empty()
        && !cancel.load(Ordering::Relaxed)
        && let Ok(norm) = normalize_seed(seed)
        && let Ok(parsed_seed) = Url::parse(&norm)
    {
        let origin = parsed_seed.origin().ascii_serialization();
        let status = fetch_llms_txt(&origin, |url| fetch(agent(), url));
        on_event(CrawlEvent::LlmsTxt(status.clone()));
        Some(status)
    } else {
        None
    };
    let mut result = crawl_engine(
        seed,
        limits,
        |url| fetch_once(agent(), url),
        |url, before, backoff| fetch_sitemap(agent(), url, Some(&cancel), before, backoff),
        true,
        options,
        Some(&cancel),
        job,
        extraction,
        list_seeds,
        on_event,
    );
    result.llms_txt = llms_txt;
    drop(browser);
    result
}

/// Probe `/llms.txt` at `origin`, following HTTP redirects (relative or absolute) up to
/// `links::MAX_REDIRECT_HOPS` with cycle protection before classifying the final response.
pub(crate) fn fetch_llms_txt(
    origin: &str,
    fetch: impl Fn(&str) -> Fetched,
) -> crate::aeo::LlmsTxtStatus {
    let mut url = format!("{origin}/llms.txt");
    let mut visited = HashSet::new();
    for hop in 0..=links::MAX_REDIRECT_HOPS {
        if !visited.insert(url.clone()) {
            return crate::aeo::LlmsTxtStatus::Missing;
        }
        let fetched = fetch(&url);
        if matches!(fetched.status, 301 | 302 | 303 | 307 | 308) {
            if hop == links::MAX_REDIRECT_HOPS {
                return crate::aeo::LlmsTxtStatus::Missing;
            }
            let location = fetched.location.trim();
            if location.is_empty() {
                return crate::aeo::LlmsTxtStatus::Missing;
            }
            let Ok(base) = Url::parse(&url) else {
                return crate::aeo::LlmsTxtStatus::Missing;
            };
            let Ok(next) = base.join(location) else {
                return crate::aeo::LlmsTxtStatus::Missing;
            };
            if next.scheme() != "http" && next.scheme() != "https" {
                return crate::aeo::LlmsTxtStatus::Missing;
            }
            url = next.to_string();
            continue;
        }
        return crate::aeo::classify_llms_txt(fetched.status, &fetched.content_type, &fetched.body);
    }
    crate::aeo::LlmsTxtStatus::Missing
}

/// A shared agent keeps its connection pool (and TLS sessions) warm between crawls, so
/// re-crawling the same site does not pay for a fresh handshake on every page.
fn agent() -> &'static ureq::Agent {
    static AGENT: OnceLock<ureq::Agent> = OnceLock::new();
    AGENT.get_or_init(|| {
        ureq::AgentBuilder::new()
            .timeout_connect(Duration::from_secs(5))
            .timeout_read(Duration::from_secs(8))
            .redirects(0)
            .max_idle_connections_per_host(PARALLEL_REQUESTS)
            .no_delay(true)
            .user_agent(USER_AGENT)
            .build()
    })
}

/// A fetched page on its way from a worker to the crawl loop.
/// A launched browser and the stop flag shared by every page it renders.
#[derive(Clone)]
struct BrowserJob<'a> {
    renderer: &'a BrowserRenderer,
    cancel: Arc<AtomicBool>,
}

struct FetchedPage {
    url: String,
    depth: u8,
    fetched: Fetched,
    parsed: Option<Parsed>,
    /// The pre-script source document, kept only when the rendered DOM was also parsed.
    source: Option<Parsed>,
    capture: CaptureInfo,
    extraction: ExtractionInput,
    accessibility: Option<accessibility::Scan>,
    ai_checks: PageAiChecks,
}

struct ExtractionInput {
    html: Option<String>,
    stage: EvidenceStage,
    applicable: bool,
    partial: bool,
}

/// Page results and sitemap discovery share one channel so the loop can end only after
/// both kinds of work report completion.
enum EngineEvent {
    Page(Box<FetchedPage>),
    SitemapFile(sitemap::SitemapFile),
    SitemapUrl(sitemap::SitemapUrl),
    SitemapPartial(String),
    SitemapDone,
}

/// Shared work queue for the fetch workers.
#[derive(Default)]
struct Work {
    queue: VecDeque<(String, u8)>,
    done: bool,
    /// Set when a server pushes back; every worker pauses until then.
    pause_until: Option<Instant>,
    /// From `Crawl-delay`, shared so the whole pool paces itself as one client.
    crawl_delay: Option<Duration>,
    next_start: Option<Instant>,
    /// Adaptive spacing between request starts after the server pushes back.
    pace: Option<Duration>,
    /// Non-throttled responses since the last pushback, used to ease the pace back down.
    success_streak: usize,
    /// When the pace was last raised, so one wave of 429s raises it once.
    last_pace_bump: Option<Instant>,
}

/// Wakes the workers even if the crawl loop panics, so a bad page cannot hang the scope.
struct Finish<'a> {
    shared: &'a Mutex<Work>,
    wake: &'a Condvar,
}

impl Drop for Finish<'_> {
    fn drop(&mut self) {
        let mut work = self
            .shared
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        work.done = true;
        drop(work);
        self.wake.notify_all();
    }
}

/// Claim the next origin-wide request start, shared by page workers and sitemap reads.
fn reserve_request_slot(shared: &Mutex<Work>, wake: &Condvar, cancel: &AtomicBool) -> bool {
    loop {
        if cancel.load(Ordering::Relaxed) {
            return false;
        }
        let mut work = shared.lock().unwrap_or_else(|error| error.into_inner());
        if work.done {
            return false;
        }
        let now = Instant::now();
        let mut available = now;
        if let Some(until) = work.pause_until {
            if until > available {
                available = until;
            } else {
                work.pause_until = None;
            }
        }
        if let Some(next_start) = work.next_start
            && next_start > available
        {
            available = next_start;
        }
        if available > now {
            let wait = (available - now).min(Duration::from_millis(50));
            let (guard, _) = wake
                .wait_timeout(work, wait)
                .unwrap_or_else(|error| error.into_inner());
            drop(guard);
            continue;
        }
        if let Some(delay) = work.crawl_delay.into_iter().chain(work.pace).max() {
            // Crawl-delay is untrusted robots.txt input. Keep a pathological value from
            // overflowing Instant while still applying a long, visible wait.
            work.next_start = Some(
                now.checked_add(delay)
                    .unwrap_or_else(|| now + Duration::from_secs(86_400)),
            );
        }
        return true;
    }
}

/// The server pushed back (429 or 503): pause the whole pool for the server's `Retry-After`
/// and ease into a slower request pace so the retries do not all land at once.
fn note_pushback(shared: &Mutex<Work>, wake: &Condvar, wait_ms: u64) {
    let now = Instant::now();
    let wait = Duration::from_millis(wait_ms.max(PAUSE_PUSHBACK_MS));
    let mut work = shared.lock().unwrap_or_else(|error| error.into_inner());
    let until = now + wait;
    if work.pause_until.is_none_or(|current| until > current) {
        work.pause_until = Some(until);
    }
    let same_wave = work.last_pace_bump.is_some_and(|last| {
        now.saturating_duration_since(last) < Duration::from_secs(PUSHBACK_PACE_DEBOUNCE_SECS)
    });
    if !same_wave {
        let next = match work.pace {
            Some(current) => (current * 2).min(Duration::from_millis(PUSHBACK_PACE_MAX_MS)),
            None => Duration::from_millis(PUSHBACK_PACE_START_MS),
        };
        work.pace = Some(next);
        work.last_pace_bump = Some(now);
    }
    work.success_streak = 0;
    drop(work);
    wake.notify_all();
}

/// A normal response arrived: after a sustained run of them, halve the adaptive pace so the
/// crawl recovers its speed. Permanently throttled sites keep a slower, stable rate.
fn note_success(shared: &Mutex<Work>) {
    let mut work = shared.lock().unwrap_or_else(|error| error.into_inner());
    if work.pace.is_none() {
        return;
    }
    work.success_streak += 1;
    if work.success_streak >= PUSHBACK_RECOVER_STREAK {
        work.success_streak = 0;
        work.pace = match work.pace {
            Some(current) if current > Duration::from_millis(PUSHBACK_PACE_FLOOR_MS) => {
                Some(current / 2)
            }
            _ => None,
        };
    }
}

#[cfg_attr(not(test), allow(dead_code))]
pub fn crawl_with(seed: &str, limits: Limits, fetch: impl Fn(&str) -> Fetched + Sync) -> Outcome {
    let result = crawl_engine(
        seed,
        limits,
        fetch,
        |_, _before, _backoff| sitemap::FetchedBytes::default(),
        false,
        CrawlOptions::default(),
        None,
        None,
        None,
        None,
        &mut |_| {},
    );
    Outcome {
        pages: result.pages,
        message: result.message,
    }
}

/// Deterministic seam for sitemap integration tests. Production callers use
/// [`crawl_site_with`], which fetches both kinds of body over the shared agent.
#[cfg_attr(not(test), allow(dead_code))]
#[allow(clippy::too_many_arguments)]
pub fn crawl_with_options(
    seed: &str,
    limits: Limits,
    options: CrawlOptions,
    fetch: impl Fn(&str) -> Fetched + Sync,
    fetch_sitemap: impl Fn(&str) -> sitemap::FetchedBytes + Sync,
    cancel: Option<&AtomicBool>,
    mut on_event: impl FnMut(CrawlEvent),
) -> CrawlResult {
    crawl_engine(
        seed,
        limits,
        fetch,
        |url, _before, _backoff| fetch_sitemap(url),
        false,
        options,
        cancel,
        None,
        None,
        None,
        &mut on_event,
    )
}

#[derive(Clone, Debug)]
enum RobotsPolicy {
    /// A known robots policy: `Some` when parsed, `None` for a confirmed absence.
    Known(Option<Robots>),
    /// The policy could not be read. This is unknown, not permission.
    Unavailable(String),
}

enum CheckStop {
    Cancelled,
    Deadline,
}

enum RobotsFailure {
    Stop(CheckStop),
    Unavailable(String),
}

impl CheckStop {
    fn limited(self) -> LinkCheckResult {
        match self {
            Self::Cancelled => LinkCheckResult::limited("Stopped during optional check"),
            Self::Deadline => {
                LinkCheckResult::limited("Optional check exceeded the 30 second deadline")
            }
        }
    }
}

fn check_agent() -> ureq::Agent {
    ureq::AgentBuilder::new()
        .redirects(0)
        .timeout_connect(Duration::from_secs(5))
        .timeout_read(Duration::from_secs(5))
        .user_agent(USER_AGENT)
        .build()
}

fn check_remaining(cancel: &AtomicBool, deadline: Instant) -> Result<Duration, CheckStop> {
    if cancel.load(Ordering::Relaxed) {
        return Err(CheckStop::Cancelled);
    }
    let now = Instant::now();
    if now >= deadline {
        return Err(CheckStop::Deadline);
    }
    Ok(deadline - now)
}

fn sleep_cancellable_until(
    duration: Duration,
    cancel: &AtomicBool,
    deadline: Instant,
) -> Result<(), CheckStop> {
    let wake = Instant::now() + duration;
    loop {
        let remaining = check_remaining(cancel, deadline)?;
        let now = Instant::now();
        if now >= wake {
            return Ok(());
        }
        let wait = wake.saturating_duration_since(now).min(remaining);
        if wait.is_zero() {
            return Ok(());
        }
        std::thread::sleep(wait.min(Duration::from_millis(50)));
    }
}

/// Read a robots body with an absolute deadline and cancellation. Reads are chunked so a
/// server that trickles bytes cannot hold the check open past the chain deadline.
fn read_robots_body(
    mut reader: impl Read,
    cancel: &AtomicBool,
    deadline: Instant,
) -> Result<String, RobotsFailure> {
    let mut bytes = Vec::new();
    let mut buffer = [0_u8; 8 * 1024];
    loop {
        check_remaining(cancel, deadline).map_err(RobotsFailure::Stop)?;
        match reader.read(&mut buffer) {
            Ok(0) => break,
            Ok(read) => {
                let room = (256usize * 1024).saturating_sub(bytes.len());
                if read > room {
                    bytes.extend_from_slice(&buffer[..room]);
                    return Err(RobotsFailure::Unavailable(
                        "robots.txt exceeds the 256 KiB policy limit; the policy is unknown".into(),
                    ));
                }
                bytes.extend_from_slice(&buffer[..read]);
                if read == 0 || bytes.len() == 256 * 1024 {
                    // The next read tells us whether a complete policy ended exactly at the cap.
                    continue;
                }
            }
            Err(error) => {
                if let Err(stop) = check_remaining(cancel, deadline) {
                    return Err(RobotsFailure::Stop(stop));
                }
                return Err(RobotsFailure::Unavailable(format!(
                    "robots.txt read failed: {error}"
                )));
            }
        }
    }
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

fn check_robots_origin(
    origin: &str,
    agent: &ureq::Agent,
    cancel: &AtomicBool,
    deadline: Instant,
) -> Result<Option<Robots>, RobotsFailure> {
    let mut url = format!("{origin}/robots.txt");
    for _ in 0..=links::MAX_REDIRECT_HOPS {
        let remaining = check_remaining(cancel, deadline).map_err(RobotsFailure::Stop)?;
        let response = match agent
            .get(&url)
            .set("Accept-Encoding", "identity")
            .timeout(remaining.min(Duration::from_secs(10)))
            .call()
        {
            Ok(response) => response,
            Err(ureq::Error::Status(status, _)) if (400..500).contains(&status) => {
                return Ok(None);
            }
            Err(ureq::Error::Status(status, _)) => {
                return Err(RobotsFailure::Unavailable(format!(
                    "robots.txt returned HTTP {status}"
                )));
            }
            Err(error) => {
                return Err(RobotsFailure::Unavailable(format!(
                    "robots.txt could not be read: {error}"
                )));
            }
        };
        let status = response.status();
        if (300..400).contains(&status) {
            let Some(location) = response.header("location") else {
                return Err(RobotsFailure::Unavailable(format!(
                    "robots.txt redirected without a location ({status})"
                )));
            };
            let base =
                Url::parse(&url).map_err(|error| RobotsFailure::Unavailable(error.to_string()))?;
            let next = base
                .join(location)
                .map_err(|error| RobotsFailure::Unavailable(error.to_string()))?;
            if next.scheme() != "http" && next.scheme() != "https" {
                return Err(RobotsFailure::Unavailable(
                    "robots.txt redirected outside HTTP(S)".into(),
                ));
            }
            url = next.to_string();
            continue;
        }
        if status == 200 {
            let body = read_robots_body(response.into_reader(), cancel, deadline)?;
            return Ok(Some(Robots::parse(&body, USER_AGENT)));
        }
        if (400..500).contains(&status) {
            return Ok(None);
        }
        return Err(RobotsFailure::Unavailable(format!(
            "robots.txt returned HTTP {status}"
        )));
    }
    Err(RobotsFailure::Unavailable(
        "robots.txt exceeded the redirect limit".into(),
    ))
}

fn checked_with_retry_after(
    status: u16,
    final_url: String,
    chain: Vec<String>,
    retry_after: Option<&str>,
) -> LinkCheckResult {
    let mut result = LinkCheckResult::checked(status, final_url, chain);
    if let Some(retry_after) = retry_after.filter(|value| !value.trim().is_empty()) {
        result.reason = format!(
            "HTTP {status}; Retry-After: {} (not retried)",
            retry_after.trim()
        );
    }
    result
}

fn retry_after_delay(value: Option<&str>, now: std::time::SystemTime) -> Option<Duration> {
    let value = value?.trim();
    if let Ok(seconds) = value.parse::<u64>() {
        return Some(Duration::from_secs(seconds));
    }
    httpdate::parse_http_date(value)
        .ok()
        .map(|date| date.duration_since(now).unwrap_or_default())
}

/// Server `Retry-After` in milliseconds, accepting seconds or an HTTP date and bounded by
/// [`MAX_RETRY_AFTER_MS`] so a retry never lands inside a longer penalty window.
fn retry_after_header_ms(header: Option<&str>) -> u64 {
    retry_after_delay(header, std::time::SystemTime::now())
        .map(|delay| {
            u64::try_from(delay.as_millis())
                .unwrap_or(u64::MAX)
                .min(MAX_RETRY_AFTER_MS)
        })
        .unwrap_or(0)
}

#[derive(Clone, Copy)]
enum RetryCooldown {
    Until(Instant),
    /// A server delay beyond the monotonic clock's range must never become permission.
    Unrepresentable,
}

fn record_retry_cooldown(
    cooldowns: &mut HashMap<String, RetryCooldown>,
    origin: &str,
    header: Option<&str>,
) {
    if let Some(delay) = retry_after_delay(header, std::time::SystemTime::now()) {
        let cooldown = Instant::now()
            .checked_add(delay)
            .map_or(RetryCooldown::Unrepresentable, RetryCooldown::Until);
        cooldowns.insert(origin.to_string(), cooldown);
    }
}

fn cache_actual_response(
    checked: &mut FastMap<String, LinkCheckResult>,
    url: &Url,
    result: &LinkCheckResult,
) {
    if result.status == 0 {
        return;
    }
    // Every requested redirect destination is reusable, including intermediate redirects.
    // Its cached chain starts after that destination, so later sources retain only their own
    // prefix followed by the shared suffix. A terminal response has an empty suffix.
    for (index, destination) in result.redirect_chain.iter().enumerate() {
        if let Ok(destination) = Url::parse(destination) {
            let mut cached = result.clone();
            cached.redirect_chain = result.redirect_chain[index + 1..].to_vec();
            checked.insert(url_key(destination), cached);
        }
    }
    let mut cached = result.clone();
    cached.redirect_chain.clear();
    checked.insert(url_key(url.clone()), cached);
}

#[allow(clippy::too_many_arguments)]
fn optional_check_result(
    key: &str,
    known_pages: &FastMap<String, LinkCheckResult>,
    checked: &mut FastMap<String, LinkCheckResult>,
    optional_checks: &FastSet<String>,
    internal_host: &str,
    agent: &ureq::Agent,
    robots_cache: &mut HashMap<String, RobotsPolicy>,
    last_start: &mut HashMap<String, Instant>,
    retry_after_until: &mut HashMap<String, RetryCooldown>,
    cancel: &AtomicBool,
    budget: &mut usize,
) -> LinkCheckResult {
    if let Some(known) = known_pages.get(key) {
        return known.clone();
    }
    if let Some(done) = checked.get(key) {
        return done.clone();
    }
    if *budget == 0 {
        return LinkCheckResult::limited("Optional check budget exhausted");
    }
    let Ok(mut current) = Url::parse(key) else {
        return LinkCheckResult {
            state: LinkCheckState::Invalid,
            reason: "Invalid destination URL".into(),
            ..LinkCheckResult::default()
        };
    };
    if !current.username().is_empty() || current.password().is_some() {
        return LinkCheckResult::limited("Embedded credentials are not checked");
    }
    let started = Instant::now();
    let deadline = started + Duration::from_secs(30);
    let mut chain = Vec::new();
    let mut visited: FastSet<String> = fast_set(8);
    visited.insert(url_key(current.clone()));
    let mut final_url;
    for _ in 0..=links::MAX_REDIRECT_HOPS {
        if let Err(stop) = check_remaining(cancel, deadline) {
            return stop.limited();
        }
        let origin = current.origin().ascii_serialization();
        if !robots_cache.contains_key(&origin) {
            let policy = match check_robots_origin(&origin, agent, cancel, deadline) {
                Ok(policy) => RobotsPolicy::Known(policy),
                Err(RobotsFailure::Stop(stop)) => return stop.limited(),
                Err(RobotsFailure::Unavailable(reason)) => {
                    robots_cache.insert(origin.clone(), RobotsPolicy::Unavailable(reason.clone()));
                    return LinkCheckResult::blocked(format!(
                        "robots.txt could not be read: {reason}"
                    ));
                }
            };
            robots_cache.insert(origin.clone(), policy);
        }
        match robots_cache.get(&origin) {
            Some(RobotsPolicy::Unavailable(reason)) => {
                return LinkCheckResult::blocked(format!("robots.txt could not be read: {reason}"));
            }
            Some(RobotsPolicy::Known(Some(robots))) if !robots.allows(&request_path(&current)) => {
                return LinkCheckResult::blocked("robots.txt disallows this URL");
            }
            _ => {}
        }
        let delay = match robots_cache.get(&origin) {
            Some(RobotsPolicy::Known(Some(robots))) => robots.crawl_delay(),
            _ => None,
        }
        .unwrap_or_default()
        .max(Duration::from_secs(1));
        let now = Instant::now();
        let delay_until = last_start
            .get(&origin)
            .map(|last| last.checked_add(delay).unwrap_or(deadline))
            .unwrap_or(now);
        let cooldown_until = match retry_after_until.get(&origin) {
            Some(RetryCooldown::Until(until)) => *until,
            Some(RetryCooldown::Unrepresentable) => {
                return LinkCheckResult::limited(
                    "Retry-After exceeds the supported time range; destination not requested",
                );
            }
            None => now,
        };
        let wait_until = delay_until.max(cooldown_until);
        if wait_until >= deadline {
            return LinkCheckResult::limited(
                "Origin cooldown exceeds the 30 second check deadline; destination not requested",
            );
        }
        if wait_until > now
            && let Err(stop) = sleep_cancellable_until(wait_until - now, cancel, deadline)
        {
            return stop.limited();
        }
        last_start.insert(origin.clone(), Instant::now());
        if *budget == 0 {
            return LinkCheckResult::limited("Optional check budget exhausted");
        }
        let remaining = match check_remaining(cancel, deadline) {
            Ok(remaining) => remaining,
            Err(stop) => return stop.limited(),
        };
        *budget -= 1;
        let response = match agent
            .get(current.as_str())
            .set("Accept-Encoding", "identity")
            .timeout(remaining.min(Duration::from_secs(10)))
            .call()
        {
            Ok(response) => response,
            Err(ureq::Error::Status(status, response)) if (300..400).contains(&status) => response,
            Err(ureq::Error::Status(status, response)) => {
                let retry_header = response.header("retry-after");
                if matches!(status, 429 | 503) {
                    record_retry_cooldown(retry_after_until, &origin, retry_header);
                }
                let result =
                    checked_with_retry_after(status, current.to_string(), chain, retry_header);
                cache_actual_response(checked, &current, &result);
                return result;
            }
            Err(error) => {
                if let Err(stop) = check_remaining(cancel, deadline) {
                    return stop.limited();
                }
                return LinkCheckResult::unavailable(error.to_string());
            }
        };
        let status = response.status();
        let retry_header = response.header("retry-after");
        if matches!(status, 429 | 503) {
            record_retry_cooldown(retry_after_until, &origin, retry_header);
        }
        final_url = current.to_string();
        if (300..400).contains(&status) {
            let Some(location) = response.header("location") else {
                let result = LinkCheckResult {
                    state: LinkCheckState::Checked,
                    reason: "Redirect without a Location header".into(),
                    status,
                    final_url,
                    redirect_chain: chain,
                    limited: false,
                };
                cache_actual_response(checked, &current, &result);
                return result;
            };
            let Ok(next) = current.join(location) else {
                let result = LinkCheckResult::limited("Redirect target is not a valid URL");
                cache_actual_response(checked, &current, &result);
                return result;
            };
            if next.scheme() != "http" && next.scheme() != "https" {
                let result = LinkCheckResult::limited("Redirect target is not HTTP(S)");
                cache_actual_response(checked, &current, &result);
                return result;
            }
            if !next.username().is_empty() || next.password().is_some() {
                let result = LinkCheckResult::limited("Redirect target embeds credentials");
                cache_actual_response(checked, &current, &result);
                return result;
            }
            let next_key = url_key(next.clone());
            if !visited.insert(next_key.clone()) {
                return LinkCheckResult::limited("Redirect loop");
            }
            if same_host(&next, internal_host)
                && !known_pages.contains_key(&next_key)
                && !optional_checks.contains(&next_key)
            {
                return LinkCheckResult::limited(
                    "Redirect target is an internal page outside the page crawl",
                );
            }
            if let Some(done) = known_pages
                .get(&next_key)
                .or_else(|| checked.get(&next_key))
            {
                // Keep the chain that belongs to this source and append the cached
                // destination's own chain, including intermediate shared redirects.
                let mut reused_chain = chain.clone();
                reused_chain.push(next.to_string());
                reused_chain.extend(done.redirect_chain.iter().cloned());
                return LinkCheckResult {
                    state: done.state,
                    reason: done.reason.clone(),
                    status: done.status,
                    final_url: if done.final_url.is_empty() {
                        next_key
                    } else {
                        done.final_url.clone()
                    },
                    redirect_chain: reused_chain,
                    limited: done.limited,
                };
            }
            chain.push(next.to_string());
            current = next;
            continue;
        }
        let result = checked_with_retry_after(status, final_url, chain, retry_header);
        cache_actual_response(checked, &current, &result);
        return result;
    }
    LinkCheckResult::limited("Redirect hop limit reached")
}

fn apply_link_checks(
    pages: &mut [Page],
    known_pages: &FastMap<String, LinkCheckResult>,
    checked: &FastMap<String, LinkCheckResult>,
) {
    for page in pages {
        for occurrence in Arc::make_mut(&mut page.link_evidence).iter_mut() {
            if matches!(
                occurrence.check.as_ref().map(|check| check.state),
                Some(LinkCheckState::Blocked | LinkCheckState::Invalid | LinkCheckState::Fragment)
            ) {
                continue;
            }
            if let Some(result) = known_pages
                .get(&occurrence.key)
                .or_else(|| checked.get(&occurrence.key))
            {
                occurrence.check = Some(Box::new(result.clone()));
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn crawl_engine(
    seed: &str,
    limits: Limits,
    fetch: impl Fn(&str) -> Fetched + Sync,
    fetch_sitemap: impl Fn(&str, &dyn Fn() -> bool, &dyn Fn(u64)) -> sitemap::FetchedBytes + Sync,
    cache_robots: bool,
    options: CrawlOptions,
    cancel: Option<&AtomicBool>,
    browser: Option<BrowserJob<'_>>,
    compiled_extraction: Option<extract::CompiledRules>,
    list_seeds: Option<&[ListSeed]>,
    on_event: &mut dyn FnMut(CrawlEvent),
) -> CrawlResult {
    let no_cancel = AtomicBool::new(false);
    let cancel = cancel.unwrap_or(&no_cancel);
    let cancelled = || cancel.load(Ordering::Relaxed);
    let wants_extraction = !options.extraction_rules.is_empty();
    let list_mode = list_seeds.is_some();
    let list_seeds = list_seeds.unwrap_or(&[]);
    // List mode never performs the optional external/document check pass.
    let check_links = options.check_links && !list_mode;
    let seed = match normalize_seed(seed) {
        Ok(seed) => seed,
        Err(message) => {
            return CrawlResult {
                message,
                outcome: CrawlOutcome::Failed,
                list: list_unchecked(list_seeds, "The site scope is invalid"),
                ..CrawlResult::default()
            };
        }
    };
    let host = host_of(&seed).unwrap_or_default();
    let list_scope = list_mode
        .then(|| ListScope::from_seed(&seed).ok())
        .flatten();

    if limits.max_pages == 0 {
        return CrawlResult {
            pages: Vec::new(),
            message: format!("0 pages on {host}"),
            list: list_seeds
                .iter()
                .map(|seed| ListCheck {
                    source_row: seed.source_row,
                    outcome: ListOutcome::Unchecked,
                    reason: "Page limit is zero".into(),
                    status: 0,
                    final_url: String::new(),
                })
                .collect(),
            ..CrawlResult::default()
        };
    }

    // robots.txt is fetched once per origin. A missing or unreadable file allows an ordinary
    // crawl. List mode is stricter: an unavailable policy blocks the affected rows. This read
    // happens before the worker pool exists, so it retries transient failures on its own.
    let fetch_robots = |url: &str| fetch_with_simple_retries(&fetch, url, cancel);
    let seed_url = Url::parse(&seed).ok();
    let robots = if list_mode {
        None
    } else {
        let robots = seed_url
            .as_ref()
            .and_then(|seed_url| robots_for(seed_url, &fetch_robots, cache_robots));
        if let (Some(seed_url), Some(robots)) = (seed_url.as_ref(), robots.as_ref())
            && !robots.allows(&request_path(seed_url))
        {
            return CrawlResult {
                pages: Vec::new(),
                message: format!("Blocked by robots.txt · {host}"),
                outcome: CrawlOutcome::Blocked,
                ..CrawlResult::default()
            };
        }
        robots
    };
    let robots_txt = robots
        .as_ref()
        .filter(|r| !r.raw.is_empty())
        .map(|r| r.raw.clone());
    if let Some(raw) = &robots_txt {
        on_event(CrawlEvent::RobotsTxt(raw.clone()));
    }

    // Reserve a modest starting amount. The user can set a large page limit, so
    // allocating the full crawl budget before discovering any URLs is wasteful.
    let mut seen: FastSet<String> = fast_set(limits.max_pages.min(256).saturating_mul(4).max(16));
    let mut pages: Vec<Page> = Vec::with_capacity(limits.max_pages.min(256));
    let mut page_index: FastMap<String, usize> = fast_map(limits.max_pages.min(256));
    let mut committed = 0_usize;
    let mut over_cap = false;
    let mut stopped_early = false;
    let mut link_evidence_total = 0_usize;
    let mut link_evidence_limited = false;
    let mut extraction_budget = extract::MAX_RUN_VALUE_BYTES;
    let mut optional_checks: FastSet<String> = fast_set(64);
    let mut list_checks: Vec<ListCheck> = Vec::new();
    // Destination URL -> one stop per redirecting source page. A destination can be shared by
    // several submitted rows, so a single destination-level status would overwrite provenance.
    let mut list_stops: HashMap<String, Vec<ListStop>> = HashMap::new();
    let mut list_hops: HashMap<String, usize> = HashMap::new();
    let mut list_policies: HashMap<String, RobotsPolicy> = HashMap::new();
    let mut initial_queue: VecDeque<(String, u8)> = VecDeque::new();

    if let (true, Some(scope), Some(seed_url)) = (list_mode, list_scope.as_ref(), seed_url.as_ref())
    {
        for origin in list_scope_origins(seed_url) {
            let origin = list_origin(&origin);
            list_robots_policy(&origin, &fetch_robots, &mut list_policies);
        }
        for seed in list_seeds {
            let source_row = seed.source_row;
            // Every submitted row up to the page budget consumes its slot, including a row
            // that robots blocks. The slot order is the source order, so the same input always
            // leaves the same tail unchecked.
            if committed >= limits.max_pages {
                over_cap = true;
                list_checks.push(ListCheck {
                    source_row,
                    outcome: ListOutcome::Unchecked,
                    reason: "Page limit".into(),
                    status: 0,
                    final_url: seed.url.clone(),
                });
                continue;
            }
            committed += 1;
            let Ok(url) = Url::parse(&seed.url) else {
                list_checks.push(ListCheck {
                    source_row,
                    outcome: ListOutcome::Failed,
                    reason: "The submitted URL is no longer readable".into(),
                    status: 0,
                    final_url: String::new(),
                });
                continue;
            };
            if !scope.allows(&url) {
                list_checks.push(ListCheck {
                    source_row,
                    outcome: ListOutcome::Blocked,
                    reason: format!(
                        "The submitted URL is outside the site scope {}",
                        scope.host()
                    ),
                    status: 0,
                    final_url: seed.url.clone(),
                });
                continue;
            }
            let origin = list_origin(&url);
            let policy = list_robots_policy(&origin, &fetch_robots, &mut list_policies);
            if let Some(reason) = list_policy_blocks(&policy, &url) {
                list_checks.push(ListCheck {
                    source_row,
                    outcome: ListOutcome::Blocked,
                    reason,
                    status: 0,
                    final_url: seed.url.clone(),
                });
                continue;
            }
            if !seen.insert(seed.url.clone()) {
                // The preview already deduplicates. Treat any caller duplicate as unbounded
                // input rather than fetching it twice.
                list_checks.push(ListCheck {
                    source_row,
                    outcome: ListOutcome::Unchecked,
                    reason: "Duplicate normalized URL in the submitted list".into(),
                    status: 0,
                    final_url: seed.url.clone(),
                });
                continue;
            }
            initial_queue.push_back((seed.url.clone(), 0));
            list_hops.insert(seed.url.clone(), 0);
        }
    } else if !list_mode {
        if !options.resume_frontier.is_empty() {
            for url in &options.resume_seen {
                seen.insert(url.clone());
            }
            for (url, depth) in &options.resume_frontier {
                if *depth > limits.max_depth {
                    continue;
                }
                if let Some(robots) = robots.as_ref()
                    && let Ok(parsed) = Url::parse(url)
                    && !robots.allows(&request_path(&parsed))
                {
                    continue;
                }
                if !seen.insert(url.clone()) {
                    continue;
                }
                if committed >= limits.max_pages {
                    over_cap = true;
                    break;
                }
                initial_queue.push_back((url.clone(), *depth));
                committed += 1;
            }
        } else {
            seen.insert(seed.clone());
            initial_queue.push_back((seed, 0_u8));
            committed = 1;
        }
    }

    let crawl_delay = if list_mode {
        list_policies
            .values()
            .filter_map(|policy| match policy {
                RobotsPolicy::Known(Some(robots)) => robots.crawl_delay(),
                _ => None,
            })
            .max()
    } else {
        robots.as_ref().and_then(Robots::crawl_delay)
    };

    let initial_jobs = initial_queue.len();
    let shared = Mutex::new(Work {
        queue: initial_queue,
        crawl_delay,
        ..Work::default()
    });
    let wake = Condvar::new();
    // Browser pages are far heavier than HTTP fetches, so Browser mode runs at most two at a
    // time. HTML mode keeps the wide pool that makes it fast.
    let workers = if browser.is_some() {
        limits.max_pages.min(render::MAX_CONCURRENCY)
    } else {
        limits.max_pages.min(PARALLEL_REQUESTS)
    };
    // A browser may only request documents that the crawl would itself schedule. This closure
    // is consulted before a navigation leaves the browser, so scripts cannot widen the crawl.
    // List mode uses the explicit host/scheme/port scope and the same prefetched robots policy
    // for every in-scope origin, including redirect destinations.
    let browser_allowed: Option<render::UrlFilter> = browser.as_ref().map(|_| {
        if let Some(scope) = list_scope.clone() {
            let policies = list_policies.clone();
            let allowed = move |url: &str| {
                let Ok(url) = Url::parse(url) else {
                    return false;
                };
                if !scope.allows(&url) {
                    return false;
                }
                list_policies_allow(&policies, &url)
            };
            Arc::new(allowed) as render::UrlFilter
        } else {
            let host = host.clone();
            let robots = robots.clone();
            let allowed = move |url: &str| {
                let Ok(url) = Url::parse(url) else {
                    return false;
                };
                same_host(&url, &host)
                    && robots
                        .as_ref()
                        .is_none_or(|robots| robots.allows(&request_path(&url)))
            };
            Arc::new(allowed) as render::UrlFilter
        }
    });
    let mut discovery_done = !options.sitemaps || list_mode;
    let mut sitemap_report = sitemap::SitemapReport::default();
    sitemap_report.discovery_done = discovery_done;

    std::thread::scope(|scope| {
        let (tx, rx) = mpsc::channel::<EngineEvent>();
        let content_budget = Arc::new(ContentBudget::default());
        let structured_budget = options
            .structured_budget
            .clone()
            .unwrap_or_else(|| Arc::new(StructuredBudget::default()));
        let accessibility_budget = options
            .accessibility_budget
            .clone()
            .unwrap_or_else(|| Arc::new(accessibility::Budget::default()));

        for _ in 0..workers {
            let tx = tx.clone();
            let shared = &shared;
            let wake = &wake;
            let fetch = &fetch;
            let browser_allowed = browser_allowed.clone();
            let browser = browser.as_ref();
            let content_budget = content_budget.clone();
            let structured_budget = structured_budget.clone();
            scope.spawn(move || {
                // Each HTML fetch is one attempt. A transient failure (rate limit or server
                // error) retries here after the shared pause and adaptive pacing have elapsed,
                // so a long Retry-After pauses every worker instead of only the one that saw it.
                let fetch_retrying = |url: &str| -> Fetched {
                    let mut attempt = 1;
                    loop {
                        let fetched = fetch(url);
                        if matches!(fetched.status, 429 | 503) {
                            note_pushback(shared, wake, fetched.retry_after_ms);
                        } else if fetched.status > 0 {
                            note_success(shared);
                        }
                        if attempt >= FETCH_ATTEMPTS || !retryable(&fetched) {
                            return fetched;
                        }
                        let may_retry = if matches!(fetched.status, 429 | 503) {
                            // Wait out the pool-wide Retry-After pause, then claim the next
                            // request slot so retries spread out under the adaptive pace.
                            reserve_request_slot(shared, wake, cancel)
                        } else {
                            sleep_cancellable(
                                Duration::from_millis(
                                    fetched.retry_after_ms.max(retry_wait(attempt)),
                                ),
                                Some(cancel),
                            )
                        };
                        if !may_retry {
                            return fetched;
                        }
                        attempt += 1;
                    }
                };
                loop {
                    let (url, depth) = {
                        let mut work = shared.lock().unwrap();
                        loop {
                            if work.done {
                                return;
                            }
                            if let Some(job) = work.queue.pop_front() {
                                break job;
                            }
                            work = wake.wait(work).unwrap();
                        }
                    };
                    if !reserve_request_slot(shared, wake, cancel) {
                        return;
                    }
                    // A panicking fetcher must still produce a result, or the crawl loop would
                    // wait forever for this URL.
                    let (
                        fetched,
                        parsed,
                        source,
                        capture,
                        extraction,
                        accessibility_scan,
                        ai_checks,
                    ) = catch_unwind(AssertUnwindSafe(|| {
                        if let (Some(job), Some(allowed)) = (browser, browser_allowed.as_ref()) {
                            let capture =
                                job.renderer
                                    .render(&url, allowed.clone(), job.cancel.clone());
                            let (fetched, parsed, source, capture_info) = browser_page(
                                &capture,
                                &content_budget,
                                &structured_budget,
                                Some(cancel),
                            );
                            let applicable =
                                capture.status == 200 && is_html(&capture.content_type, "");
                            let partial = !capture_info.is_complete();
                            let raw_html = capture.source_html.as_deref();
                            let raw_complete =
                                raw_html.is_some() && capture.source_state == SourceState::Captured;
                            let rendered_html = capture.rendered_html.as_deref();
                            let rendered_complete = rendered_html.is_some()
                                && capture_info.is_complete()
                                && !capture.rendered_truncated;
                            let ai_checks = audit_page_ai(
                                capture.status,
                                &capture.content_type,
                                raw_html,
                                raw_complete,
                                rendered_html,
                                rendered_complete,
                                &fetched.x_robots_tag,
                            );
                            (
                                fetched,
                                parsed,
                                source,
                                capture_info,
                                ExtractionInput {
                                    html: wants_extraction
                                        .then(|| capture.rendered_html.clone())
                                        .flatten(),
                                    stage: EvidenceStage::Rendered,
                                    applicable,
                                    partial,
                                },
                                capture.accessibility.clone(),
                                ai_checks,
                            )
                        } else {
                            let fetched = fetch_retrying(&url);
                            let is_html_200 = fetched.status == 200
                                && is_html(&fetched.content_type, &fetched.body);
                            let complete = fetched.status == 200
                                && fetched.error.is_empty()
                                && is_html(&fetched.content_type, &fetched.body)
                                && fetched.read == ReadState::Complete;
                            let parsed = if is_html_200 {
                                let inspection = structured_data::Inspection::new(
                                    &structured_budget,
                                    Some(cancel),
                                );
                                Some(parse_html_staged(
                                    &fetched.body,
                                    EvidenceStage::Document,
                                    &content_budget,
                                    Some(&inspection),
                                    complete,
                                    Some(cancel),
                                ))
                            } else {
                                None
                            };
                            let partial = fetched.read != ReadState::Complete;
                            let raw_html = (fetched.read != ReadState::Failed
                                && !fetched.body.is_empty())
                            .then_some(fetched.body.as_str());
                            let raw_complete = fetched.read == ReadState::Complete;
                            let ai_content_type = if fetched.content_type.is_empty() && is_html_200
                            {
                                "text/html"
                            } else {
                                fetched.content_type.as_str()
                            };
                            let ai_checks = audit_page_ai(
                                fetched.status,
                                ai_content_type,
                                raw_html,
                                raw_complete,
                                None,
                                false,
                                &fetched.x_robots_tag,
                            );
                            let extraction_html = wants_extraction
                                .then(|| fetched.body.clone())
                                .filter(|body| !body.is_empty());
                            let mut fetched = fetched;
                            // The body is no longer needed once parsed; dropping it here keeps
                            // large pages from crossing the channel into the crawl loop.
                            fetched.body = String::new();
                            (
                                fetched,
                                parsed,
                                None,
                                CaptureInfo::html(),
                                ExtractionInput {
                                    html: extraction_html,
                                    stage: EvidenceStage::Document,
                                    applicable: true,
                                    partial,
                                },
                                None,
                                ai_checks,
                            )
                        }
                    }))
                    .unwrap_or_else(|_| {
                        (
                            Fetched {
                                error: "crawler worker panicked".into(),
                                ..Fetched::default()
                            },
                            None,
                            None,
                            CaptureInfo::default(),
                            ExtractionInput {
                                html: None,
                                stage: EvidenceStage::Document,
                                applicable: false,
                                partial: true,
                            },
                            None,
                            PageAiChecks::default(),
                        )
                    });
                    // The HTML path already reported pushback during its attempts; Browser
                    // captures arrive here directly.
                    if browser.is_some() && matches!(fetched.status, 429 | 503) {
                        note_pushback(shared, wake, fetched.retry_after_ms);
                    }
                    if tx
                        .send(EngineEvent::Page(Box::new(FetchedPage {
                            url,
                            depth,
                            fetched,
                            parsed,
                            source,
                            capture,
                            extraction,
                            accessibility: accessibility_scan,
                            ai_checks,
                        })))
                        .is_err()
                    {
                        return;
                    }
                }
            });
        }

        if let (true, false, Some(seed_url)) = (options.sitemaps, list_mode, seed_url.clone()) {
            let tx_sitemap = tx.clone();
            let shared_work = &shared;
            let wake_condvar = &wake;
            let fetch_sitemap: &SitemapFetcher<'_> = &fetch_sitemap;
            let declared = robots
                .as_ref()
                .map(|robots| robots.sitemaps.clone())
                .unwrap_or_default();
            let robots_for_discovery = robots.clone();
            scope.spawn(move || {
                let allows = |url: &Url| {
                    robots_for_discovery
                        .as_ref()
                        .is_none_or(|robots| robots.allows(&request_path(url)))
                };
                let before_request = || reserve_request_slot(shared_work, wake_condvar, cancel);
                let note_backoff =
                    |milliseconds: u64| note_pushback(shared_work, wake_condvar, milliseconds);
                let fetch_with_delay =
                    |url: &str| fetch_sitemap(url, &before_request, &note_backoff);
                let mut send = |event: sitemap::DiscoveryEvent| {
                    let event = match event {
                        sitemap::DiscoveryEvent::File(file) => EngineEvent::SitemapFile(file),
                        sitemap::DiscoveryEvent::Url(url) => EngineEvent::SitemapUrl(url),
                        sitemap::DiscoveryEvent::Partial(reason) => {
                            EngineEvent::SitemapPartial(reason)
                        }
                        sitemap::DiscoveryEvent::Done => EngineEvent::SitemapDone,
                    };
                    let _ = tx_sitemap.send(event);
                };
                let panic_tx = tx_sitemap.clone();
                let result = catch_unwind(AssertUnwindSafe(|| {
                    sitemap::discover(
                        &seed_url,
                        declared,
                        &allows,
                        &fetch_with_delay,
                        cancel,
                        &mut send,
                    )
                }));
                if result.is_err() {
                    let _ = panic_tx.send(EngineEvent::SitemapPartial(
                        "Sitemap discovery failed".into(),
                    ));
                    let _ = panic_tx.send(EngineEvent::SitemapDone);
                }
            });
        } else if options.sitemaps {
            discovery_done = true;
        }
        drop(tx);
        let _finish = Finish {
            shared: &shared,
            wake: &wake,
        };

        let mut pending = initial_jobs;
        while pending > 0 || !discovery_done {
            if cancelled() {
                stopped_early = true;
                // The discovery thread's final events are not drained after this break, so
                // record the interruption here instead of letting the report read as complete.
                if !discovery_done {
                    sitemap_report.note_partial("Stopped");
                }
                break;
            }
            let event = match rx.recv_timeout(Duration::from_millis(50)) {
                Ok(event) => event,
                Err(mpsc::RecvTimeoutError::Timeout) => continue,
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    discovery_done = true;
                    break;
                }
            };
            let result = match event {
                EngineEvent::Page(result) => {
                    pending -= 1;
                    result
                }
                EngineEvent::SitemapFile(file) => {
                    sitemap_report.insert_file(file.clone());
                    on_event(CrawlEvent::SitemapFile(file));
                    continue;
                }
                EngineEvent::SitemapUrl(entry) => {
                    let is_new = sitemap_report.insert_url(entry.clone());
                    if is_new && entry.state == sitemap::UrlState::Pending {
                        if seen.insert(entry.url.clone()) {
                            if committed >= limits.max_pages {
                                over_cap = true;
                                if let Some(url) = sitemap_report.url_mut(&entry.url) {
                                    url.state = sitemap::UrlState::NotChecked;
                                    url.issue = "Page limit".into();
                                }
                            } else {
                                committed += 1;
                                {
                                    let mut work = shared.lock().unwrap();
                                    work.queue.push_back((entry.url.clone(), 0));
                                }
                                pending += 1;
                                wake.notify_all();
                            }
                        } else if let Some(index) = page_index.get(&entry.url).copied()
                            && let Some(page) = pages.get(index)
                        {
                            sitemap_report.observe_page(page);
                        }
                    }
                    let current = sitemap_report.url(&entry.url).cloned().unwrap_or(entry);
                    on_event(CrawlEvent::SitemapUrl(current));
                    continue;
                }
                EngineEvent::SitemapPartial(reason) => {
                    sitemap_report.note_partial(reason.clone());
                    on_event(CrawlEvent::SitemapPartial(reason));
                    continue;
                }
                EngineEvent::SitemapDone => {
                    discovery_done = true;
                    sitemap_report.discovery_done = true;
                    on_event(CrawlEvent::SitemapDone);
                    continue;
                }
            };
            let FetchedPage {
                url,
                depth,
                fetched,
                parsed,
                source,
                capture,
                extraction,
                accessibility: accessibility_scan,
                ai_checks,
            } = *result;
            let page_url =
                if parsed.is_some() || source.is_some() || (300..400).contains(&fetched.status) {
                    Url::parse(&url).ok()
                } else {
                    None
                };
            let mut new_jobs: Vec<(String, u8)> = Vec::new();
            let mut page_links: Vec<String> = Vec::new();
            let mut canonicals: Vec<CanonicalDeclaration> = Vec::new();
            let mut link_evidence: Vec<LinkOccurrence> = Vec::new();
            let mut link_evidence_limit = String::new();

            // One policy path for every discovered link, whether it came from the rendered DOM
            // or from the source document when no rendered DOM exists. Scheduling and evidence
            // are separate: blocked, external and asset links remain evidence even when they are
            // not page jobs.
            let mut discover_links = |anchors: &[Anchor],
                                      link_base: &Url,
                                      scheduling: bool,
                                      stage: EvidenceStage,
                                      tail: &[LinkRef],
                                      evidence: &mut Vec<LinkOccurrence>,
                                      limit: &mut String| {
                for anchor in anchors {
                    let mut occurrence = LinkOccurrence {
                        source: url.clone(),
                        order: anchor.order,
                        raw_href: anchor.href.clone(),
                        anchor: anchor.text.clone(),
                        stage,
                        ..LinkOccurrence::default()
                    };
                    if anchor.overlong {
                        occurrence.resolved = anchor.href.clone();
                        occurrence.truncated = true;
                        occurrence.check = Some(Box::new(LinkCheckResult::limited(
                            "URL exceeds 8 KiB; not requested",
                        )));
                        occurrence.skip_reason = "URL exceeds 8 KiB; not requested".into();
                        retain_occurrence(evidence, occurrence, limit);
                        continue;
                    }
                    match resolve_evidence(link_base, &anchor.href) {
                        EvidenceHref::Invalid(reason) => {
                            occurrence.check = Some(Box::new(LinkCheckResult {
                                state: LinkCheckState::Invalid,
                                reason: reason.clone(),
                                ..LinkCheckResult::default()
                            }));
                            occurrence.skip_reason = reason;
                            retain_occurrence(evidence, occurrence, limit);
                            continue;
                        }
                        EvidenceHref::Fragment { url, key, fragment } => {
                            occurrence.truncated = url.as_str().len() > links::MAX_URL_BYTES;
                            occurrence.resolved =
                                links::truncate_bytes(url.as_str(), links::MAX_URL_BYTES);
                            occurrence.key = key;
                            occurrence.fragment = fragment;
                            occurrence.check = Some(Box::new(LinkCheckResult {
                                state: LinkCheckState::Fragment,
                                reason: "Same-document fragment; not fetched".into(),
                                ..LinkCheckResult::default()
                            }));
                            occurrence.skip_reason = "Same-document fragment".into();
                            retain_occurrence(evidence, occurrence, limit);
                            continue;
                        }
                        EvidenceHref::Url {
                            url: next,
                            key,
                            fragment,
                        } => {
                            occurrence.truncated = next.as_str().len() > links::MAX_URL_BYTES;
                            occurrence.resolved =
                                links::truncate_bytes(next.as_str(), links::MAX_URL_BYTES);
                            occurrence.key = key.clone();
                            occurrence.fragment = fragment;
                            if is_cdn_synthetic_path(&next) {
                                occurrence.skip_reason = "Synthetic CDN path; not fetched".into();
                                occurrence.check = Some(Box::new(LinkCheckResult {
                                    state: LinkCheckState::Invalid,
                                    reason: "Synthetic CDN path; not fetched".into(),
                                    ..LinkCheckResult::default()
                                }));
                                retain_occurrence(evidence, occurrence, limit);
                                continue;
                            }
                            let same = same_host(&next, &host);
                            let asset = looks_like_asset(&next);
                            let document = is_document_download(&next);
                            let web_asset = is_web_asset(&next);
                            let allowed = robots
                                .as_ref()
                                .is_none_or(|robots| robots.allows(&request_path(&next)));
                            let optional_candidate = check_links
                                && ((same && asset && document) || (!same && !web_asset));

                            if scheduling && same && !asset {
                                if !allowed {
                                    occurrence.skip_reason = "Blocked by robots.txt".into();
                                    occurrence.check = Some(Box::new(LinkCheckResult::blocked(
                                        "robots.txt disallows this URL",
                                    )));
                                } else {
                                    page_links.push(key.clone());
                                    if depth >= limits.max_depth {
                                        occurrence.skip_reason = "Not fetched (depth limit)".into();
                                        occurrence.check =
                                            Some(Box::new(LinkCheckResult::limited(
                                                "Depth limit prevented a fetch",
                                            )));
                                    } else if !seen.insert(key.clone()) {
                                        occurrence.skip_reason =
                                            "Already discovered in this crawl".into();
                                    } else if committed >= limits.max_pages {
                                        over_cap = true;
                                        occurrence.skip_reason = "Not fetched (page limit)".into();
                                        occurrence.check =
                                            Some(Box::new(LinkCheckResult::limited(
                                                "Page limit prevented a fetch",
                                            )));
                                    } else {
                                        committed += 1;
                                        new_jobs.push((key, depth + 1));
                                    }
                                }
                            } else if optional_candidate {
                                occurrence.skip_reason = "Queued for optional check".into();
                                optional_checks.insert(key.clone());
                            } else if same && asset {
                                occurrence.skip_reason = if document {
                                    "Document download not checked".into()
                                } else {
                                    "Asset not checked".into()
                                };
                            } else if !same {
                                occurrence.skip_reason = if web_asset {
                                    "External asset not checked".into()
                                } else if check_links {
                                    "Queued for optional check".into()
                                } else {
                                    "External link; checking is off".into()
                                };
                            } else if !scheduling {
                                occurrence.skip_reason = if list_mode {
                                    "Not scheduled in URL list mode".into()
                                } else {
                                    "Source evidence; rendered document supplied discovery".into()
                                };
                            }
                            retain_occurrence(evidence, occurrence, limit);
                        }
                    }
                }
                // The retained evidence list is bounded; discovery after the cap still
                // follows the same page scope, robots and budget rules.
                for link in tail {
                    if link.overlong {
                        continue;
                    }
                    let Some(next) = resolve(link_base, &link.href) else {
                        continue;
                    };
                    if !next.username().is_empty() || next.password().is_some() {
                        continue;
                    }
                    if is_cdn_synthetic_path(&next) {
                        continue;
                    }
                    if !same_host(&next, &host) || looks_like_asset(&next) {
                        continue;
                    }
                    if robots
                        .as_ref()
                        .is_some_and(|robots| !robots.allows(&request_path(&next)))
                    {
                        continue;
                    }
                    let key = url_key(next);
                    page_links.push(key.clone());
                    if depth >= limits.max_depth || !seen.insert(key.clone()) {
                        continue;
                    }
                    if committed >= limits.max_pages {
                        over_cap = true;
                        continue;
                    }
                    committed += 1;
                    new_jobs.push((key, depth + 1));
                }
            };

            if let (Some(parsed), Some(page_url)) = (parsed.as_ref(), page_url.as_ref()) {
                let link_base = parsed
                    .base
                    .as_deref()
                    .and_then(|href| resolve(page_url, href))
                    .unwrap_or_else(|| page_url.clone());
                let stage = if capture.mode == CaptureMode::Browser {
                    EvidenceStage::Rendered
                } else {
                    EvidenceStage::Document
                };
                for raw in &parsed.canonicals {
                    canonicals.push(indexability::canonical_declaration_staged(
                        raw.as_deref(),
                        &link_base,
                        stage,
                    ));
                }
                discover_links(
                    &parsed.anchors,
                    &link_base,
                    !list_mode,
                    stage,
                    &parsed.links[parsed.anchors.len()..],
                    &mut link_evidence,
                    &mut link_evidence_limit,
                );
                if parsed.anchors_truncated {
                    link_evidence_limit = "Page link evidence limited to 10,000 occurrences".into();
                }
            }

            if let (Some(source), Some(page_url)) = (source.as_ref(), page_url.as_ref()) {
                let source_base = source
                    .base
                    .as_deref()
                    .and_then(|href| resolve(page_url, href))
                    .unwrap_or_else(|| page_url.clone());
                let mut source_canonicals = Vec::new();
                for raw in &source.canonicals {
                    source_canonicals.push(indexability::canonical_declaration_staged(
                        raw.as_deref(),
                        &source_base,
                        EvidenceStage::Document,
                    ));
                }
                indexability::merge_canonicals(&mut canonicals, source_canonicals);
                // Without a rendered document the source is the only document that can supply
                // discovered links. Those links are still not a completed content audit.
                let source_schedules = !list_mode && parsed.is_none();
                let source_tail: &[LinkRef] = if source_schedules {
                    &source.links[source.anchors.len()..]
                } else {
                    &[]
                };
                discover_links(
                    &source.anchors,
                    &source_base,
                    source_schedules,
                    EvidenceStage::Document,
                    source_tail,
                    &mut link_evidence,
                    &mut link_evidence_limit,
                );
                if source.anchors_truncated && link_evidence_limit.is_empty() {
                    link_evidence_limit = "Page link evidence limited to 10,000 occurrences".into();
                }
            }
            drop(discover_links);

            let remaining = links::MAX_RUN_OCCURRENCES.saturating_sub(link_evidence_total);
            if link_evidence.len() > remaining {
                link_evidence.truncate(remaining);
                link_evidence_limit = "Run link evidence limited to 250,000 occurrences".into();
                link_evidence_limited = true;
            }
            link_evidence_total += link_evidence.len();

            let redirect = if (300..400).contains(&fetched.status) {
                page_url
                    .as_ref()
                    .and_then(|page| resolve(page, &fetched.location))
            } else {
                None
            };
            let redirect_to = redirect
                .as_ref()
                .map(|next| url_key(next.clone()))
                .unwrap_or_default();
            if let Some(next) = redirect {
                if list_mode {
                    let key = redirect_to.clone();
                    let origin = list_origin(&next);
                    let policy = match list_policies.get(&origin).cloned() {
                        Some(policy) => policy,
                        None => list_robots_policy(&origin, &fetch, &mut list_policies),
                    };
                    let reason = if let Some(scope) = list_scope.as_ref()
                        && !scope.allows(&next)
                    {
                        Some(format!("Redirect left the site scope {}", scope.host()))
                    } else {
                        list_policy_blocks(&policy, &next)
                    };
                    if let Some(reason) = reason {
                        push_list_stop(
                            &mut list_stops,
                            key,
                            &url,
                            ListCheck {
                                source_row: 0,
                                outcome: ListOutcome::Blocked,
                                reason,
                                status: fetched.status,
                                final_url: next.to_string(),
                            },
                        );
                    } else {
                        let hops = list_hops.get(&url).copied().unwrap_or(0);
                        if hops >= links::MAX_REDIRECT_HOPS {
                            push_list_stop(
                                &mut list_stops,
                                key,
                                &url,
                                ListCheck {
                                    source_row: 0,
                                    outcome: ListOutcome::Unchecked,
                                    reason: "Redirect hop limit".into(),
                                    status: fetched.status,
                                    final_url: next.to_string(),
                                },
                            );
                        } else if committed >= limits.max_pages {
                            over_cap = true;
                            push_list_stop(
                                &mut list_stops,
                                key,
                                &url,
                                ListCheck {
                                    source_row: 0,
                                    outcome: ListOutcome::Unchecked,
                                    reason: "Page limit".into(),
                                    status: fetched.status,
                                    final_url: next.to_string(),
                                },
                            );
                        } else if seen.insert(key.clone()) {
                            committed += 1;
                            list_hops.insert(key.clone(), hops + 1);
                            new_jobs.push((key, depth));
                        }
                    }
                } else if same_host(&next, &host)
                    && robots
                        .as_ref()
                        .is_none_or(|robots| robots.allows(&request_path(&next)))
                    && seen.insert(redirect_to.clone())
                {
                    if committed < limits.max_pages {
                        committed += 1;
                        new_jobs.push((redirect_to.clone(), depth));
                    } else {
                        over_cap = true;
                    }
                }
            }

            // A script that moved the document to a new path or query is a destination, not a
            // fact about this URL. Admit it through the same scope, robots and budget path as a
            // discovered link, at the same depth as a replacement navigation. List mode keeps
            // the evidence but never schedules a URL the person did not submit.
            let navigation = capture
                .render
                .as_ref()
                .map(|render| render.navigation_to.as_str())
                .filter(|to| !to.is_empty())
                .and_then(|to| Url::parse(to).ok());
            if let Some(next) = navigation
                && !list_mode
                && same_host(&next, &host)
                && !looks_like_asset(&next)
                && robots
                    .as_ref()
                    .is_none_or(|robots| robots.allows(&request_path(&next)))
            {
                let key = url_key(next);
                if seen.insert(key.clone()) {
                    if committed < limits.max_pages {
                        committed += 1;
                        new_jobs.push((key, depth));
                    } else {
                        over_cap = true;
                    }
                }
            }

            let content_stage = if capture.mode == crate::indexability::CaptureMode::Browser {
                EvidenceStage::Rendered
            } else {
                EvidenceStage::Document
            };
            let content = parsed
                .as_ref()
                .map(|parsed| Arc::new(parsed.content.clone()))
                .unwrap_or_else(|| {
                    Arc::new(ContentEvidence::ineligible(
                        if content_stage == EvidenceStage::Rendered {
                            "Rendered DOM unavailable; source fallback is not used for content comparison"
                        } else {
                            "No complete HTML document"
                        },
                        content_stage,
                    ))
                });
            // Structured data follows the same selected-document rule: rendered DOM in Browser
            // mode, document HTML in HTML mode. A missing selected DOM is unavailable evidence,
            // never a fabricated empty result.
            let structured = parsed
                .as_ref()
                .map(|parsed| parsed.structured.clone())
                .unwrap_or_else(|| {
                    Arc::new(structured_data::PageReport::unavailable(
                        if content_stage == EvidenceStage::Rendered {
                            "Rendered DOM unavailable; source fallback is not used for structured data"
                        } else {
                            "No complete HTML document"
                        },
                        content_stage,
                    ))
                });
            let had_html = parsed.is_some();
            let (
                title,
                meta_description,
                og_title,
                og_description,
                og_image,
                html_lang,
                hreflangs,
                has_viewport,
                insecure_assets,
                h1s,
                words,
                images,
                images_missing_alt,
                js_app_shell,
                mut directives,
            ) = match parsed {
                Some(parsed) => (
                    parsed.title,
                    parsed.meta,
                    parsed.og_title,
                    parsed.og_description,
                    parsed.og_image,
                    parsed.html_lang,
                    parsed.hreflangs,
                    parsed.has_viewport,
                    parsed.insecure_assets,
                    parsed.h1s,
                    parsed.words,
                    parsed.images,
                    parsed.images_missing_alt,
                    parsed.js_app_shell,
                    parsed.robots_directives,
                ),
                None => (
                    String::new(),
                    String::new(),
                    String::new(),
                    String::new(),
                    String::new(),
                    String::new(),
                    Vec::new(),
                    false,
                    0,
                    Vec::new(),
                    0,
                    0,
                    0,
                    false,
                    Vec::new(),
                ),
            };
            if let Some(source) = source {
                indexability::merge_directives(&mut directives, source.robots_directives);
            }
            directives.extend(fetched.header_directives);
            let content_type = if fetched.content_type.is_empty() && had_html {
                "text/html".into()
            } else {
                fetched.content_type
            };
            let evidence = PageEvidence {
                directives,
                canonicals,
                read: fetched.read,
                truncated: fetched.header_truncated,
                omitted: fetched.header_omitted,
            };
            let indexability = indexability::assess(
                &url,
                fetched.status,
                &content_type,
                &redirect_to,
                &fetched.error,
                evidence,
                capture,
            );
            let extraction_results =
                compiled_extraction
                    .as_ref()
                    .map_or_else(Vec::new, |compiled| {
                        extract::evaluate(
                            compiled,
                            extraction.html.as_deref(),
                            extraction.stage,
                            extraction.applicable,
                            extraction.partial,
                            &mut extraction_budget,
                        )
                    });
            let extraction_limit = if extraction_results.iter().any(|outcome| outcome.limited) {
                "Extraction stopped at a value cap".to_string()
            } else {
                String::new()
            };
            let accessibility = if !options.accessibility {
                Arc::new(accessibility::Report::not_requested())
            } else if options.rendering == RenderMode::Html {
                Arc::new(accessibility::Report::requires_browser(
                    url.clone(),
                    accessibility::Viewport {
                        width: render::VIEWPORT.0,
                        height: render::VIEWPORT.1,
                    },
                ))
            } else if let Some(scan) = accessibility_scan {
                Arc::new(accessibility::Report::from_scan(
                    scan,
                    &accessibility_budget,
                ))
            } else {
                Arc::new(accessibility::Report::declined(
                    accessibility::ExecutionState::Failed,
                    "The Browser capture did not produce accessibility evidence",
                    url.clone(),
                    accessibility::Viewport {
                        width: render::VIEWPORT.0,
                        height: render::VIEWPORT.1,
                    },
                    String::new(),
                ))
            };
            // A complete non-HTML or non-200 answer has no HTML document that could carry
            // JSON-LD. That is outside the check, not an unfinished inspection; fetch failures
            // (status 0) stay unavailable because nothing is known about them.
            let structured =
                if parsed_html_missing_by_response(had_html, fetched.status, &content_type) {
                    Arc::new(structured_data::PageReport::not_applicable(content_stage))
                } else {
                    structured
                };
            let mixed_content = if url.starts_with("https://") {
                insecure_assets
            } else {
                0
            };
            let page = Page {
                url,
                status: fetched.status,
                content_type,
                title,
                meta_description,
                og_title,
                og_description,
                og_image,
                html_lang,
                hreflangs,
                has_viewport,
                mixed_content,
                h1s,
                noindex: indexability.has_noindex(),
                words,
                redirect_to,
                error: fetched.error,
                depth,
                canonical: indexability
                    .first_valid_canonical()
                    .unwrap_or_default()
                    .to_string(),
                images,
                images_missing_alt,
                links: Arc::new(page_links),
                link_evidence: Arc::new(link_evidence),
                link_evidence_limit,
                extraction: Arc::new(extraction_results),
                extraction_limit,
                content,
                structured,
                accessibility,
                js_app_shell,
                indexability,
                ai: Arc::new(ai_checks),
            };
            sitemap_report.observe_page(&page);
            on_event(CrawlEvent::Page(Box::new(page.clone())));
            page_index.insert(page.url.clone(), pages.len());
            pages.push(page);

            if !new_jobs.is_empty() {
                let added = new_jobs.len();
                {
                    let mut work = shared.lock().unwrap();
                    work.queue.extend(new_jobs);
                }
                pending += added;
                wake.notify_all();
            }
        }
    });

    let mut known_pages: FastMap<String, LinkCheckResult> = fast_map(pages.len());
    for page in &pages {
        let result = if page.status == 0 {
            LinkCheckResult::unavailable(if page.error.is_empty() {
                "Page crawl could not fetch this URL".to_string()
            } else {
                page.error.clone()
            })
        } else {
            LinkCheckResult::checked(page.status, page.url.clone(), Vec::new())
        };
        known_pages.insert(page.url.clone(), result);
    }
    let mut checked: FastMap<String, LinkCheckResult> = fast_map(optional_checks.len());
    let mut check_limited = false;
    let mut check_stopped = false;
    if check_links && !optional_checks.is_empty() && !cancelled() {
        let mut destinations: Vec<String> = optional_checks
            .iter()
            .filter(|key| !known_pages.contains_key(*key))
            .cloned()
            .collect();
        destinations.sort();
        if !destinations.is_empty() {
            on_event(CrawlEvent::LinkCheckStarted(destinations.len()));
            let agent = check_agent();
            let mut robots_cache: HashMap<String, RobotsPolicy> = HashMap::new();
            let mut last_start: HashMap<String, Instant> = HashMap::new();
            let mut retry_after_until: HashMap<String, RetryCooldown> = HashMap::new();
            let mut budget = links::MAX_CHECKED_DESTINATIONS;
            for key in destinations {
                if cancelled() {
                    check_stopped = true;
                    break;
                }
                let result = optional_check_result(
                    &key,
                    &known_pages,
                    &mut checked,
                    &optional_checks,
                    &host,
                    &agent,
                    &mut robots_cache,
                    &mut last_start,
                    &mut retry_after_until,
                    cancel,
                    &mut budget,
                );
                if result.limited {
                    check_limited = true;
                }
                checked.insert(key.clone(), result.clone());
                on_event(CrawlEvent::LinkCheck(key, result));
                if cancelled() {
                    check_stopped = true;
                    break;
                }
            }
        }
    }
    if cancelled() {
        check_stopped = true;
    }
    if check_stopped {
        stopped_early = true;
    }
    apply_link_checks(&mut pages, &known_pages, &checked);

    let list = resolve_list_checks(
        list_seeds,
        &list_checks,
        &pages,
        &list_stops,
        list_scope.as_ref(),
        stopped_early,
        over_cap,
    );
    let list_checked = list
        .iter()
        .filter(|check| check.outcome == ListOutcome::Checked)
        .count();
    let list_failed = list
        .iter()
        .filter(|check| check.outcome == ListOutcome::Failed)
        .count();
    let list_blocked = list
        .iter()
        .filter(|check| check.outcome == ListOutcome::Blocked)
        .count();
    let list_unchecked = list
        .iter()
        .filter(|check| check.outcome == ListOutcome::Unchecked)
        .count();

    let (message, outcome) = if list_mode {
        let total = list.len();
        let mut message = if stopped_early {
            format!("Stopped · {list_checked} of {total} URLs checked on {host}")
        } else {
            format!("{list_checked} of {total} URLs checked on {host}")
        };
        if over_cap && !stopped_early {
            message.push_str(&format!(
                " · stopped at the {} page limit",
                limits.max_pages
            ));
        }
        if list_failed > 0 {
            message.push_str(&format!(" · {list_failed} failed"));
        }
        if list_blocked > 0 {
            message.push_str(&format!(" · {list_blocked} blocked"));
        }
        if list_unchecked > 0 {
            message.push_str(&format!(" · {list_unchecked} unchecked"));
        }
        let outcome = if stopped_early {
            CrawlOutcome::Stopped
        } else if over_cap {
            CrawlOutcome::Limited
        } else if total > 0 && list_blocked == total {
            CrawlOutcome::Blocked
        } else if list_checked == 0 {
            CrawlOutcome::Failed
        } else {
            CrawlOutcome::Completed
        };
        (message, outcome)
    } else {
        let mut message = if stopped_early {
            format!("Stopped · {} pages on {host}", pages.len())
        } else {
            format!("{} pages on {host}", pages.len())
        };
        let mut outcome = if stopped_early {
            CrawlOutcome::Stopped
        } else {
            CrawlOutcome::Completed
        };
        if over_cap && !stopped_early {
            message.push_str(&format!(
                " · stopped at the {} page limit",
                limits.max_pages
            ));
            outcome = CrawlOutcome::Limited;
        }
        if check_limited && !stopped_early {
            message.push_str(" · link checks incomplete");
        }
        if !stopped_early && pages.iter().all(|page| page.status == 0) {
            let why = pages
                .first()
                .map(|page| page.error.as_str())
                .filter(|e| !e.is_empty())
                .unwrap_or("no response");
            message = format!("Crawl failed · {why}");
            outcome = CrawlOutcome::Failed;
        }
        (message, outcome)
    };
    sitemap_report.discovery_done = true;
    if stopped_early {
        sitemap_report.mark_not_checked("Stopped");
    } else if over_cap {
        sitemap_report.mark_not_checked("Page limit");
    } else {
        sitemap_report.mark_not_checked("Not fetched");
    }
    CrawlResult {
        pages,
        message,
        sitemap: sitemap_report,
        outcome,
        setup_failure: None,
        link_evidence_limited,
        list,
        robots_txt,
        llms_txt: None,
    }
}

#[derive(Clone, Debug)]
struct ListStop {
    /// The redirecting page that produced this stop (`ListStop::from`). Two submitted URLs can
    /// converge on one destination with different redirect codes, so the stop belongs to a
    /// source page, not only to the shared destination. Resolution matches this against the
    /// page it just followed from before applying the stop to that source row.
    from: String,
    check: ListCheck,
}

fn push_list_stop(
    stops: &mut HashMap<String, Vec<ListStop>>,
    key: String,
    from: &str,
    check: ListCheck,
) {
    stops.entry(key).or_default().push(ListStop {
        from: from.to_string(),
        check,
    });
}

fn resolve_list_checks(
    seeds: &[ListSeed],
    prechecks: &[ListCheck],
    pages: &[Page],
    stops: &HashMap<String, Vec<ListStop>>,
    scope: Option<&ListScope>,
    stopped: bool,
    limited: bool,
) -> Vec<ListCheck> {
    if seeds.is_empty() {
        return Vec::new();
    }
    let by_row: HashMap<u64, &ListCheck> = prechecks
        .iter()
        .map(|check| (check.source_row, check))
        .collect();
    let by_url: HashMap<&str, &Page> = pages.iter().map(|page| (page.url.as_str(), page)).collect();
    let mut results = Vec::with_capacity(seeds.len());

    for seed in seeds {
        if let Some(precheck) = by_row.get(&seed.source_row) {
            results.push((*precheck).clone());
            continue;
        }
        let mut current = seed.url.clone();
        let mut previous = String::new();
        let mut visited = HashSet::new();
        let mut hops = 0_usize;
        let mut last_redirect_status = 0_u16;
        let check = loop {
            if !visited.insert(current.clone()) {
                break ListCheck {
                    source_row: seed.source_row,
                    outcome: ListOutcome::Failed,
                    reason: "Redirect loop".into(),
                    status: last_redirect_status,
                    final_url: current,
                };
            }
            if !previous.is_empty()
                && let Some(stop) = stops
                    .get(&current)
                    .and_then(|entries| entries.iter().find(|stop| stop.from == previous))
            {
                break ListCheck {
                    source_row: seed.source_row,
                    ..stop.check.clone()
                };
            }
            let Some(page) = by_url.get(current.as_str()) else {
                let (outcome, reason) = if stopped {
                    (
                        ListOutcome::Unchecked,
                        "Stopped before this URL was checked",
                    )
                } else if limited {
                    (ListOutcome::Unchecked, "Page limit")
                } else if scope
                    .is_some_and(|scope| Url::parse(&current).is_ok_and(|url| !scope.allows(&url)))
                {
                    (ListOutcome::Blocked, "Redirect left the site scope")
                } else {
                    (ListOutcome::Unchecked, "Not checked")
                };
                break ListCheck {
                    source_row: seed.source_row,
                    outcome,
                    reason: reason.into(),
                    status: last_redirect_status,
                    final_url: current,
                };
            };
            if page.status == 0 {
                break ListCheck {
                    source_row: seed.source_row,
                    outcome: ListOutcome::Failed,
                    reason: if page.error.is_empty() {
                        "No response".into()
                    } else {
                        page.error.clone()
                    },
                    status: 0,
                    final_url: current,
                };
            }
            if !page.error.is_empty() {
                break ListCheck {
                    source_row: seed.source_row,
                    outcome: ListOutcome::Failed,
                    reason: page.error.clone(),
                    status: page.status,
                    final_url: current,
                };
            }
            if (300..400).contains(&page.status) && !page.redirect_to.is_empty() {
                if hops >= links::MAX_REDIRECT_HOPS {
                    break ListCheck {
                        source_row: seed.source_row,
                        outcome: ListOutcome::Unchecked,
                        reason: "Redirect hop limit".into(),
                        status: page.status,
                        final_url: page.redirect_to.clone(),
                    };
                }
                last_redirect_status = page.status;
                hops += 1;
                previous = current.clone();
                current = page.redirect_to.clone();
                continue;
            }
            break ListCheck {
                source_row: seed.source_row,
                outcome: ListOutcome::Checked,
                reason: if hops == 0 {
                    format!("HTTP {}", page.status)
                } else {
                    format!("HTTP {} after {hops} redirect(s)", page.status)
                },
                status: page.status,
                final_url: current,
            };
        };
        results.push(check);
    }
    results
}

#[derive(Clone, Debug)]
struct LinkRef {
    /// The literal href when it fits the evidence bound; a bounded display form with
    /// `overlong` set otherwise.
    href: String,
    overlong: bool,
}

#[derive(Clone, Debug)]
struct Anchor {
    href: String,
    overlong: bool,
    text: String,
    order: u32,
}

struct Parsed {
    title: String,
    meta: String,
    og_title: String,
    og_description: String,
    og_image: String,
    html_lang: String,
    hreflangs: Vec<HreflangAlternate>,
    has_viewport: bool,
    insecure_assets: usize,
    h1s: Vec<String>,
    words: usize,
    /// Every anchor href in document order, independent of the evidence cap.
    links: Vec<LinkRef>,
    anchors: Vec<Anchor>,
    anchors_truncated: bool,
    /// `<base href>`, resolved by the crawler against the page URL before joining links.
    base: Option<String>,
    /// Every robots meta declaration, in document order, including agent scopes.
    robots_directives: Vec<RobotsDirective>,
    /// Every canonical href, in document order. `None` means the element had no href.
    canonicals: Vec<Option<String>>,
    images: usize,
    images_missing_alt: usize,
    js_app_shell: bool,
    content: ContentEvidence,
    structured: Arc<structured_data::PageReport>,
}

/// The counts the audits read out of a parsed document.
///
/// Exposed only so benchmarks and the profiling example can time parsing on its own.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ParseStats {
    pub title_len: usize,
    pub meta_len: usize,
    pub h1s: usize,
    pub links: usize,
    pub words: usize,
    pub images: usize,
}

/// Parse one HTML document and return the counts the audits use. Not part of the stable API.
#[doc(hidden)]
pub fn parse_stats(body: &str) -> ParseStats {
    let parsed = parse_html(body);
    ParseStats {
        title_len: parsed.title.len(),
        meta_len: parsed.meta.len(),
        h1s: parsed.h1s.len(),
        links: parsed.links.len(),
        words: parsed.words,
        images: parsed.images,
    }
}

/// Elements whose text counts toward the page's word count.
fn is_word_block(name: &str) -> bool {
    matches!(
        name,
        "p" | "h1" | "h2" | "h3" | "h4" | "li" | "td" | "th" | "blockquote" | "figcaption"
    )
}

/// Parse a document in one tree walk.
///
/// The previous version ran a separate selector match for the title, meta tags, H1s, links,
/// base, canonical, images and word blocks — eight full traversals of the DOM per page. The
/// tree is immutable, so everything can be collected while visiting each node once.
/// Turn one browser capture into the fetch result, parses and provenance the crawl uses.
///
/// The rendered DOM is the only document that supplies audited content. The pre-script source is
/// parsed for evidence that scripts may have removed, and is used for link discovery only when no
/// rendered DOM exists. An incomplete capture therefore keeps its source evidence without
/// pretending the source was a completed rendered audit.
fn browser_page(
    capture: &Capture,
    content_budget: &ContentBudget,
    structured_budget: &StructuredBudget,
    cancel: Option<&AtomicBool>,
) -> (Fetched, Option<Parsed>, Option<Parsed>, CaptureInfo) {
    let mut fetched = Fetched {
        status: capture.status,
        content_type: capture.content_type.clone(),
        location: capture.location.clone(),
        ..Fetched::default()
    };
    let header_values: Vec<&str> = capture
        .headers
        .iter()
        .filter(|(name, _)| name.eq_ignore_ascii_case("x-robots-tag"))
        .map(|(_, value)| value.as_str())
        .collect();
    let (directives, truncated, omitted) = indexability::parse_x_robots_tag(&header_values);
    fetched.x_robots_tag = header_values
        .iter()
        .map(|value| (*value).to_string())
        .collect();
    fetched.header_directives = directives;
    fetched.header_truncated = truncated;
    fetched.header_omitted = omitted;
    if capture.state == RenderState::Failed {
        fetched.error = capture.reason.clone();
    }

    let mut parsed = None;
    let mut source_parsed = None;
    if capture.status == 200 && is_html(&capture.content_type, "") {
        let capture_info = CaptureInfo::browser(capture);
        let complete = capture_info.is_complete();
        if let Some(body) = capture.rendered_html.as_deref() {
            // The rendered DOM is the selected Browser document. Source parsing below must not
            // masquerade as rendered JSON-LD or consume a second structured-data budget.
            let inspection = structured_data::Inspection::new(structured_budget, cancel);
            parsed = Some(parse_html_staged(
                body,
                EvidenceStage::Rendered,
                content_budget,
                Some(&inspection),
                complete,
                cancel,
            ));
        }
        if let Some(body) = capture.source_html.as_deref() {
            source_parsed = Some(parse_html_staged(
                body,
                EvidenceStage::Document,
                content_budget,
                None,
                false,
                cancel,
            ));
        }
        // Content completeness follows the rendered DOM. Source-only captures remain available
        // for evidence inspection but are not completed content audits.
        fetched.read = if capture.rendered_html.is_some() {
            if capture.rendered_truncated {
                ReadState::Truncated
            } else {
                ReadState::Complete
            }
        } else {
            match capture.source_state {
                SourceState::Captured => ReadState::Complete,
                SourceState::Truncated => ReadState::Truncated,
                SourceState::TooLarge | SourceState::Unavailable | SourceState::NotApplicable => {
                    ReadState::NotRead
                }
            }
        };
    }
    (
        fetched,
        parsed,
        source_parsed,
        CaptureInfo::browser(capture),
    )
}

/// Normalized descendant text for an anchor, excluding non-content elements. An image-only
/// anchor intentionally has an empty label: alt text is not an accessibility name here.
fn anchor_text(element: ElementRef<'_>) -> String {
    let mut text = String::new();
    for node in element.descendants() {
        let Node::Text(value) = node.value() else {
            continue;
        };
        let excluded = node.ancestors().skip(1).any(|ancestor| {
            ancestor
                .value()
                .as_element()
                .is_some_and(|element| matches!(element.name(), "script" | "style" | "template"))
        });
        if excluded {
            continue;
        }
        for word in value.text.split_whitespace() {
            if !text.is_empty() {
                text.push(' ');
            }
            text.push_str(word);
        }
    }
    text
}

fn parse_html(body: &str) -> Parsed {
    // Parsing-only callers (tests and the benchmark gate) do not need content or structured-data
    // evidence. Real crawl workers use `parse_html_staged` with the capture-completeness decision.
    parse_html_staged(
        body,
        EvidenceStage::Document,
        &ContentBudget::default(),
        None,
        false,
        None,
    )
}

fn parse_html_staged(
    body: &str,
    stage: EvidenceStage,
    content_budget: &ContentBudget,
    structured: Option<&structured_data::Inspection<'_>>,
    content_complete: bool,
    content_cancel: Option<&AtomicBool>,
) -> Parsed {
    let doc = Html::parse_document(body);

    let mut title: Option<String> = None;
    let mut meta = String::new();
    let mut saw_description = false;
    let mut og_title = String::new();
    let mut og_description = String::new();
    let mut og_image = String::new();
    let mut html_lang = String::new();
    let mut hreflangs = Vec::new();
    let mut has_viewport = false;
    let mut insecure_assets = 0_usize;
    let mut h1s = Vec::new();
    let mut links: Vec<LinkRef> = Vec::new();
    let mut anchors = Vec::new();
    let mut anchors_truncated = false;
    let mut base: Option<String> = None;
    let mut robots_directives: Vec<RobotsDirective> = Vec::new();
    let mut canonicals: Vec<Option<String>> = Vec::new();
    let mut images = 0_usize;
    let mut images_missing_alt = 0_usize;
    let mut words = 0_usize;
    let mut has_script = false;
    let mut has_module_script = false;
    let mut has_spa_root = false;
    let mut has_js_noscript = false;
    let mut structured_capture = structured.map(|inspection| {
        inspection.begin_with_reason(
            stage,
            content_complete,
            if content_complete {
                "Selected capture completed"
            } else {
                "Selected capture is incomplete; structured-data evidence is partial"
            },
        )
    });

    for node in doc.tree.nodes() {
        match node.value() {
            Node::Element(element) => match element.name() {
                "html" => {
                    if html_lang.is_empty()
                        && let Some(lang) = element.attr("lang")
                    {
                        html_lang = clean(lang);
                    }
                }
                "title" => {
                    if title.is_none() {
                        title = ElementRef::wrap(node).map(|element| text_of(element.text()));
                    }
                }
                "meta" => {
                    let name = element.attr("name").unwrap_or("");
                    let property = element.attr("property").unwrap_or("");
                    let og_key = if !property.is_empty() { property } else { name };
                    if !saw_description && name.eq_ignore_ascii_case("description") {
                        saw_description = true;
                        meta = element.attr("content").map(clean).unwrap_or_default();
                    }
                    if og_title.is_empty() && og_key.eq_ignore_ascii_case("og:title") {
                        og_title = element.attr("content").map(clean).unwrap_or_default();
                    } else if og_description.is_empty()
                        && og_key.eq_ignore_ascii_case("og:description")
                    {
                        og_description = element.attr("content").map(clean).unwrap_or_default();
                    } else if og_image.is_empty() && og_key.eq_ignore_ascii_case("og:image") {
                        og_image = element.attr("content").map(clean).unwrap_or_default();
                    }
                    if !has_viewport
                        && name.eq_ignore_ascii_case("viewport")
                        && element
                            .attr("content")
                            .is_some_and(|c| !c.trim().is_empty())
                    {
                        has_viewport = true;
                    }
                    if let Some(directive) = element.attr("content").and_then(|content| {
                        indexability::parse_meta_directive_staged(name, content, stage)
                    }) {
                        robots_directives.push(directive);
                    }
                }
                "h1" => {
                    if let Some(element) = ElementRef::wrap(node) {
                        let text = text_of(element.text());
                        if !text.is_empty() {
                            h1s.push(text);
                        }
                    }
                }
                "a" => {
                    if let Some(raw) = element.attr("href") {
                        // An overlong href is declined explicitly. It is never truncated into a
                        // different destination and then requested as if it were the real one.
                        let overlong = raw.len() > links::MAX_URL_BYTES;
                        let href = if overlong {
                            links::truncate_bytes(raw, links::MAX_URL_BYTES)
                        } else {
                            raw.to_string()
                        };
                        let text = ElementRef::wrap(node).map(anchor_text).unwrap_or_default();
                        let order = links.len() as u32;
                        links.push(LinkRef {
                            href: href.clone(),
                            overlong,
                        });
                        if anchors.len() < links::MAX_PAGE_OCCURRENCES {
                            anchors.push(Anchor {
                                href,
                                overlong,
                                text: links::truncate_chars(&text, links::MAX_ANCHOR_CHARS),
                                order,
                            });
                        } else {
                            anchors_truncated = true;
                        }
                    }
                }
                "base" => {
                    if base.is_none() {
                        base = element.attr("href").map(str::to_string);
                    }
                }
                "link" => {
                    if let Some(rel) = element.attr("rel") {
                        if rel
                            .split_whitespace()
                            .any(|token| token.eq_ignore_ascii_case("canonical"))
                        {
                            canonicals.push(element.attr("href").map(str::to_string));
                        }
                        if rel
                            .split_whitespace()
                            .any(|token| token.eq_ignore_ascii_case("stylesheet"))
                            && element.attr("href").is_some_and(|h| {
                                h.trim().len() >= 7 && h.trim()[..7].eq_ignore_ascii_case("http://")
                            })
                        {
                            insecure_assets += 1;
                        }
                        if hreflangs.len() < 64
                            && rel
                                .split_whitespace()
                                .any(|token| token.eq_ignore_ascii_case("alternate"))
                            && let Some(lang) = element.attr("hreflang")
                        {
                            hreflangs.push(HreflangAlternate {
                                lang: clean(lang),
                                href: element.attr("href").map(clean).unwrap_or_default(),
                            });
                        }
                    }
                }
                "img" => {
                    images += 1;
                    if element.attr("alt").is_none_or(|alt| alt.trim().is_empty()) {
                        images_missing_alt += 1;
                    }
                    if element.attr("src").is_some_and(|s| {
                        s.trim().len() >= 7 && s.trim()[..7].eq_ignore_ascii_case("http://")
                    }) {
                        insecure_assets += 1;
                    }
                }
                "script" => {
                    if element.attr("src").is_some_and(|s| {
                        s.trim().len() >= 7 && s.trim()[..7].eq_ignore_ascii_case("http://")
                    }) {
                        insecure_assets += 1;
                    }
                    let script_type = element.attr("type").unwrap_or("").trim();
                    let is_js_script = script_type.is_empty()
                        || script_type.eq_ignore_ascii_case("text/javascript")
                        || script_type.eq_ignore_ascii_case("application/javascript")
                        || script_type.eq_ignore_ascii_case("module");
                    if is_js_script {
                        has_script = true;
                        if script_type.eq_ignore_ascii_case("module") {
                            has_module_script = true;
                        }
                    }
                    if let Some(capture) = structured_capture.as_mut()
                        && let Some(element) = ElementRef::wrap(node)
                    {
                        capture.observe_script(element);
                    }
                }
                "div" | "main" | "section" => {
                    if !has_spa_root
                        && let Some(id) = element.attr("id")
                        && matches!(
                            id,
                            "root" | "app" | "__next" | "__nuxt" | "svelte" | "___gatsby"
                        )
                    {
                        has_spa_root = true;
                    }
                }
                "noscript" => {
                    if !has_js_noscript
                        && let Some(element) = ElementRef::wrap(node)
                        && text_of(element.text())
                            .to_ascii_lowercase()
                            .contains("javascript")
                    {
                        has_js_noscript = true;
                    }
                }
                _ => {}
            },
            Node::Text(text) => {
                // Count words once per text node, and only when it sits inside a block that
                // the word count has always covered. Nested blocks are no longer counted twice.
                let count = text.text.split_whitespace().count();
                let in_block = count > 0
                    && node.ancestors().any(|ancestor| {
                        ancestor
                            .value()
                            .as_element()
                            .is_some_and(|element| is_word_block(element.name()))
                    });
                if in_block {
                    words += count;
                }
            }
            _ => {}
        }
    }

    let content = content::extract_with_cancel(
        &doc,
        stage,
        content_complete,
        content_budget,
        content_cancel,
    );
    let structured = structured_capture.map_or_else(
        || Arc::new(structured_data::PageReport::default()),
        structured_data::PageCapture::finish,
    );
    let js_app_shell =
        words < 30 && has_script && (has_spa_root || has_module_script || has_js_noscript);
    Parsed {
        title: title.unwrap_or_default(),
        meta,
        og_title,
        og_description,
        og_image,
        html_lang,
        hreflangs,
        has_viewport,
        insecure_assets,
        h1s,
        words,
        links,
        anchors,
        anchors_truncated,
        base,
        robots_directives,
        canonicals,
        images,
        images_missing_alt,
        js_app_shell,
        content,
        structured,
    }
}

fn fetch(agent: &ureq::Agent, url: &str) -> Fetched {
    let mut attempt = 1;
    loop {
        let fetched = fetch_once(agent, url);
        if attempt >= FETCH_ATTEMPTS || !retryable(&fetched) {
            return fetched;
        }
        // 250ms, then 750ms. A server that sent `Retry-After` gets the longer of the two.
        let wait = fetched.retry_after_ms.max(retry_wait(attempt));
        std::thread::sleep(Duration::from_millis(wait));
        attempt += 1;
    }
}

fn fetch_once(agent: &ureq::Agent, url: &str) -> Fetched {
    match agent
        .get(url)
        .set("Accept", "text/html,application/xhtml+xml;q=0.9,*/*;q=0.1")
        .call()
    {
        Ok(response) => from_response(response.status(), response),
        Err(ureq::Error::Status(code, response)) => from_response(code, response),
        Err(error) => Fetched {
            error: error.to_string(),
            ..Fetched::default()
        },
    }
}

fn retryable(fetched: &Fetched) -> bool {
    matches!(fetched.status, 0 | 429 | 500 | 502 | 503 | 504)
}

fn retry_wait(attempt: usize) -> u64 {
    (250 * 3_u64.pow((attempt.saturating_sub(1)).min(3) as u32)).min(2_000)
}

/// Retry a one-off fetch (robots.txt) that runs outside the worker pool, honoring the server's
/// `Retry-After` and stopping promptly when the crawl is cancelled.
fn fetch_with_simple_retries(
    fetch: &(impl Fn(&str) -> Fetched + Sync),
    url: &str,
    cancel: &AtomicBool,
) -> Fetched {
    let mut attempt = 1;
    loop {
        let fetched = fetch(url);
        if attempt >= FETCH_ATTEMPTS || !retryable(&fetched) {
            return fetched;
        }
        let wait = fetched.retry_after_ms.max(retry_wait(attempt));
        if !sleep_cancellable(Duration::from_millis(wait), Some(cancel)) {
            return fetched;
        }
        attempt += 1;
    }
}

fn from_response(status: u16, response: ureq::Response) -> Fetched {
    let content_type = response.header("content-type").unwrap_or("").to_string();
    let location = response.header("location").unwrap_or("").to_string();
    let retry_after_ms = retry_after_header_ms(response.header("retry-after"));
    let x_robots_values = response.all("x-robots-tag");
    let (header_directives, header_truncated, header_omitted) =
        indexability::parse_x_robots_tag(&x_robots_values);
    let x_robots_tag: Vec<String> = x_robots_values
        .iter()
        .map(|value| (*value).to_string())
        .collect();
    let mut body = String::new();
    let mut read = ReadState::NotRead;
    // Only a 200 is parsed, so downloading the body of a redirect or an error page is wasted
    // bandwidth and time.
    if status == 200 && wants_body(&content_type) {
        let capacity = response
            .header("content-length")
            .and_then(|value| value.trim().parse::<usize>().ok())
            .unwrap_or(0)
            .min(MAX_BODY_BYTES as usize);
        let mut bytes = Vec::with_capacity(capacity);
        // Read one byte past the cap so a body that exactly fills it is still complete.
        match response
            .into_reader()
            .take(MAX_BODY_BYTES + 1)
            .read_to_end(&mut bytes)
        {
            Ok(_) => {
                if bytes.len() as u64 > MAX_BODY_BYTES {
                    bytes.truncate(MAX_BODY_BYTES as usize);
                    read = ReadState::Truncated;
                } else {
                    read = ReadState::Complete;
                }
            }
            Err(_) => read = ReadState::Failed,
        }
        body = match String::from_utf8(bytes) {
            Ok(text) => text,
            Err(error) => String::from_utf8_lossy(error.as_bytes()).into_owned(),
        };
    } else if status != 200 {
        // A redirect or an error page still has a body on many servers. Consume a little of it
        // so ureq can return the socket to the pool and the next request skips a handshake.
        let _ = std::io::copy(
            &mut response.into_reader().take(DRAIN_BYTES),
            &mut std::io::sink(),
        );
    }
    Fetched {
        status,
        content_type,
        location,
        body,
        error: String::new(),
        retry_after_ms,
        header_directives,
        x_robots_tag,
        header_truncated,
        header_omitted,
        read,
    }
}

fn wants_body(content_type: &str) -> bool {
    content_type.is_empty()
        || contains_ascii_ci(content_type, "html")
        || contains_ascii_ci(content_type, "text/plain")
}

/// Fetch a sitemap document as bounded bytes. Kept separate from the HTML path because
/// `Fetched` stores text and the crawler must not parse `.gz` bytes as a page.
fn fetch_sitemap(
    agent: &ureq::Agent,
    url: &str,
    cancel: Option<&AtomicBool>,
    before_attempt: &dyn Fn() -> bool,
    note_backoff: &dyn Fn(u64),
) -> sitemap::FetchedBytes {
    let mut attempt = 1;
    loop {
        if cancel.is_some_and(|cancel| cancel.load(Ordering::Relaxed)) || !before_attempt() {
            return sitemap::FetchedBytes {
                error: "Stopped".into(),
                ..sitemap::FetchedBytes::default()
            };
        }
        let fetched = fetch_sitemap_once(agent, url, cancel);
        if matches!(fetched.status, 429 | 503) {
            note_backoff(fetched.retry_after_ms.max(PAUSE_PUSHBACK_MS));
        }
        if attempt >= FETCH_ATTEMPTS || !matches!(fetched.status, 0 | 429 | 500 | 502 | 503 | 504) {
            return fetched;
        }
        let wait = fetched.retry_after_ms.max(retry_wait(attempt));
        if !sleep_cancellable(Duration::from_millis(wait), cancel) {
            return sitemap::FetchedBytes {
                error: "Stopped".into(),
                ..sitemap::FetchedBytes::default()
            };
        }
        attempt += 1;
    }
}

fn fetch_sitemap_once(
    agent: &ureq::Agent,
    url: &str,
    cancel: Option<&AtomicBool>,
) -> sitemap::FetchedBytes {
    match agent
        .get(url)
        .set(
            "Accept",
            "application/xml,text/xml,application/gzip,*/*;q=0.1",
        )
        .call()
    {
        Ok(response) => from_sitemap_response(response.status(), response, cancel),
        Err(ureq::Error::Status(code, response)) => from_sitemap_response(code, response, cancel),
        Err(error) => sitemap::FetchedBytes {
            error: error.to_string(),
            ..sitemap::FetchedBytes::default()
        },
    }
}

fn from_sitemap_response(
    status: u16,
    response: ureq::Response,
    cancel: Option<&AtomicBool>,
) -> sitemap::FetchedBytes {
    let content_type = response.header("content-type").unwrap_or("").to_string();
    let location = response.header("location").unwrap_or("").to_string();
    let retry_after_ms = retry_after_header_ms(response.header("retry-after"));
    let mut body = Vec::new();
    let mut error = String::new();
    if (200..300).contains(&status) {
        let capacity = response
            .header("content-length")
            .and_then(|value| value.trim().parse::<usize>().ok())
            .unwrap_or(0)
            .min(sitemap::MAX_COMPRESSED_BYTES as usize);
        body.reserve(capacity);
        let mut reader = response.into_reader();
        let mut chunk = [0_u8; 64 * 1024];
        loop {
            if cancel.is_some_and(|cancel| cancel.load(Ordering::Relaxed)) {
                body.clear();
                error = "Stopped".into();
                break;
            }
            match reader.read(&mut chunk) {
                Ok(0) => break,
                Ok(read) => {
                    body.extend_from_slice(&chunk[..read]);
                    if body.len() as u64 > sitemap::MAX_COMPRESSED_BYTES {
                        body.clear();
                        error = "Sitemap download is larger than 16 MiB".into();
                        break;
                    }
                }
                Err(cause) => {
                    error = cause.to_string();
                    break;
                }
            }
        }
    } else {
        // Keep the connection reusable even when the document is a redirect or an error.
        let _ = std::io::copy(
            &mut response.into_reader().take(DRAIN_BYTES),
            &mut std::io::sink(),
        );
    }
    sitemap::FetchedBytes {
        status,
        content_type,
        location,
        body,
        error,
        retry_after_ms,
    }
}

fn sleep_cancellable(duration: Duration, cancel: Option<&AtomicBool>) -> bool {
    let started = Instant::now();
    loop {
        if cancel.is_some_and(|cancel| cancel.load(Ordering::Relaxed)) {
            return false;
        }
        let remaining = duration.saturating_sub(started.elapsed());
        if remaining.is_zero() {
            return true;
        }
        std::thread::sleep(remaining.min(Duration::from_millis(50)));
    }
}

fn retain_occurrence(
    evidence: &mut Vec<LinkOccurrence>,
    occurrence: LinkOccurrence,
    limit: &mut String,
) {
    if evidence.len() < links::MAX_PAGE_OCCURRENCES {
        evidence.push(occurrence);
    } else if limit.is_empty() {
        *limit = "Page link evidence limited to 10,000 occurrences".into();
    }
}

/// Resolve an anchor for evidence without silently dropping malformed or non-network links.
enum EvidenceHref {
    Url {
        url: Url,
        key: String,
        fragment: String,
    },
    Fragment {
        url: Url,
        key: String,
        fragment: String,
    },
    Invalid(String),
}

fn resolve_evidence(page: &Url, href: &str) -> EvidenceHref {
    let raw = href.trim();
    if raw.is_empty() {
        return EvidenceHref::Invalid("Empty href".into());
    }
    if let Some(fragment) = raw.strip_prefix('#') {
        let mut url = page.clone();
        url.set_fragment(None);
        return EvidenceHref::Fragment {
            key: url_key(url.clone()),
            url,
            fragment: links::truncate_chars(fragment, links::MAX_ANCHOR_CHARS),
        };
    }
    let lower = raw.to_ascii_lowercase();
    if lower.starts_with("mailto:")
        || lower.starts_with("javascript:")
        || lower.starts_with("tel:")
        || lower.starts_with("data:")
    {
        return EvidenceHref::Invalid(format!(
            "Non-HTTP scheme ({})",
            lower.split(':').next().unwrap_or("unknown")
        ));
    }
    let mut url = match page.join(raw) {
        Ok(url) => url,
        Err(_) => return EvidenceHref::Invalid("Invalid URL".into()),
    };
    if url.scheme() != "http" && url.scheme() != "https" {
        return EvidenceHref::Invalid(format!("Non-HTTP scheme ({})", url.scheme()));
    }
    if !url.username().is_empty() || url.password().is_some() {
        return EvidenceHref::Invalid("Embedded credentials are not checked".into());
    }
    let fragment = url.fragment().unwrap_or("").to_string();
    url.set_fragment(None);
    let key = url_key(url.clone());
    EvidenceHref::Url {
        url,
        key,
        fragment: links::truncate_chars(&fragment, links::MAX_ANCHOR_CHARS),
    }
}

/// Document downloads that the optional checker may request without turning them into pages.
fn is_document_download(url: &Url) -> bool {
    const EXTENSIONS: &[&str] = &[
        "pdf", "doc", "docx", "xls", "xlsx", "ppt", "pptx", "odt", "ods", "odp", "rtf", "csv",
        "txt", "zip", "gz", "tar", "tgz", "7z", "rar", "epub",
    ];
    extension_is(url, EXTENSIONS)
}

/// Image, script, font, style, and media assets that are never optional link checks.
fn is_web_asset(url: &Url) -> bool {
    const EXTENSIONS: &[&str] = &[
        "png", "jpg", "jpeg", "gif", "svg", "webp", "ico", "css", "js", "mjs", "map", "mp4", "mp3",
        "wav", "ogg", "woff", "woff2", "ttf", "eot", "xml", "json", "rss", "atom",
    ];
    extension_is(url, EXTENSIONS)
}

fn extension_is(url: &Url, extensions: &[&str]) -> bool {
    let last = url.path().rsplit('/').next().unwrap_or("");
    last.rsplit_once('.').is_some_and(|(_, ext)| {
        extensions
            .iter()
            .any(|known| ext.eq_ignore_ascii_case(known))
    })
}

fn resolve(page: &Url, href: &str) -> Option<Url> {
    let href = href.trim();
    if href.is_empty()
        || href.starts_with('#')
        || href.starts_with("mailto:")
        || href.starts_with("javascript:")
        || href.starts_with("tel:")
        || href.starts_with("data:")
    {
        return None;
    }
    let mut url = page.join(href).ok()?;
    if url.scheme() != "http" && url.scheme() != "https" {
        return None;
    }
    url.set_fragment(None);
    Some(url)
}

pub(crate) fn url_key(mut url: Url) -> String {
    url.set_fragment(None);
    // Keep trailing slashes: `/about` and `/about/` are distinct HTTP resources, and
    // collapsing them made a trailing-slash 301 look like a redirect to itself (a loop) and
    // prevented the destination page from ever being crawled.
    // `Url` keeps its serialization as a string, so copying that is cheaper than going
    // through the `Display` machinery.
    url.as_str().to_owned()
}

fn host_of(url: &str) -> Option<String> {
    Url::parse(url).ok().and_then(|url| {
        url.host_str()
            .map(|host| host.trim_end_matches('.').to_ascii_lowercase())
    })
}

/// Cloudflare injects synthetic paths such as `/cdn-cgi/l/email-protection` into pages at
/// response time. They are not site content and often answer 404 when requested directly.
fn is_cdn_synthetic_path(url: &Url) -> bool {
    url.path().starts_with("/cdn-cgi/")
}

fn same_host(url: &Url, host: &str) -> bool {
    url.host_str()
        .is_some_and(|candidate| candidate.trim_end_matches('.').eq_ignore_ascii_case(host))
}

fn looks_like_asset(url: &Url) -> bool {
    const SKIP: &[&str] = &[
        "png", "jpg", "jpeg", "gif", "svg", "webp", "ico", "css", "js", "mjs", "map", "pdf", "zip",
        "gz", "mp4", "mp3", "woff", "woff2", "ttf", "eot", "xml", "json", "rss", "atom",
    ];
    let last = url.path().rsplit('/').next().unwrap_or("");
    let Some((_, ext)) = last.rsplit_once('.') else {
        return false;
    };
    SKIP.iter().any(|skip| ext.eq_ignore_ascii_case(skip))
}

fn contains_ascii_ci(haystack: &str, needle: &str) -> bool {
    let needle = needle.as_bytes();
    haystack.len() >= needle.len()
        && haystack
            .as_bytes()
            .windows(needle.len())
            .any(|window| window.eq_ignore_ascii_case(needle))
}

fn is_html(content_type: &str, body: &str) -> bool {
    if contains_ascii_ci(content_type, "html") {
        return true;
    }
    if !content_type.is_empty() && !contains_ascii_ci(content_type, "text/plain") {
        return false;
    }
    let head = body.trim_start();
    let head = head.get(..240).unwrap_or(head).to_ascii_lowercase();
    head.starts_with("<!doctype html")
        || head.starts_with("<html")
        || head.contains("<head")
        || head.contains("<body")
}

/// The stable subtype behind a title or meta issue, without formatting its row text.
///
/// The overview ranks subtypes, so it needs the same decision the table makes without
/// allocating a String per page on every cached refresh.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum FieldIssueKind {
    Missing,
    TooLong,
    TooShort,
    Duplicate,
    DuplicateTooLong,
    DuplicateTooShort,
}

impl FieldIssueKind {
    pub fn label(self) -> &'static str {
        match self {
            Self::Missing => "Missing",
            Self::TooLong => "Too long",
            Self::TooShort => "Too short",
            Self::Duplicate => "Duplicate",
            Self::DuplicateTooLong => "Duplicate, too long",
            Self::DuplicateTooShort => "Duplicate, too short",
        }
    }

    /// The subtype as a ranked finding: a duplicate that is also short is still a duplicate.
    pub fn duplicate_or_length(self) -> Self {
        match self {
            Self::DuplicateTooLong => Self::Duplicate,
            Self::DuplicateTooShort => Self::Duplicate,
            other => other,
        }
    }
}

/// The stable subtype behind an H1 issue.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum H1IssueKind {
    Missing,
    Multiple,
    Duplicate,
}

impl H1IssueKind {
    pub fn label(self) -> &'static str {
        match self {
            Self::Missing => "Missing",
            Self::Multiple => "Multiple",
            Self::Duplicate => "Duplicate",
        }
    }
}

fn field_issue_kind(
    page: &Page,
    value: &str,
    min: usize,
    max: usize,
    duplicate: bool,
) -> Option<FieldIssueKind> {
    if !auditable(page) {
        return None;
    }
    let length = text_len(value);
    if length == 0 {
        return Some(FieldIssueKind::Missing);
    }
    let length_issue = if length > max {
        Some(FieldIssueKind::TooLong)
    } else if length < min {
        Some(FieldIssueKind::TooShort)
    } else {
        None
    };
    match (duplicate, length_issue) {
        (true, None) => Some(FieldIssueKind::Duplicate),
        (true, Some(FieldIssueKind::TooLong)) => Some(FieldIssueKind::DuplicateTooLong),
        (true, Some(FieldIssueKind::TooShort)) => Some(FieldIssueKind::DuplicateTooShort),
        (false, Some(kind)) => Some(kind),
        _ => None,
    }
}

/// Title subtype for Overview ranking; writes only into `buffer`.
pub fn title_issue_kind(page: &Page, audit: &Audit, buffer: &mut String) -> Option<FieldIssueKind> {
    if !auditable(page) {
        return None;
    }
    let duplicate =
        !audit.title_dups.is_empty() && audit.title_dups.contains(norm_into(&page.title, buffer));
    field_issue_kind(page, &page.title, TITLE_MIN, TITLE_MAX, duplicate)
}

/// Meta-description subtype for Overview ranking; writes only into `buffer`.
pub fn meta_issue_kind(page: &Page, audit: &Audit, buffer: &mut String) -> Option<FieldIssueKind> {
    if !auditable(page) {
        return None;
    }
    let duplicate = !audit.meta_dups.is_empty()
        && audit
            .meta_dups
            .contains(norm_into(&page.meta_description, buffer));
    field_issue_kind(page, &page.meta_description, META_MIN, META_MAX, duplicate)
}

/// H1 subtype for Overview ranking; writes only into `buffer`.
pub fn h1_issue_kind(page: &Page, audit: &Audit, buffer: &mut String) -> Option<H1IssueKind> {
    if !auditable(page) {
        return None;
    }
    if page.h1s.is_empty() {
        return Some(H1IssueKind::Missing);
    }
    if page.h1s.len() > 1 {
        return Some(H1IssueKind::Multiple);
    }
    if !audit.h1_dups.is_empty() && audit.h1_dups.contains(norm_into(&page.h1s[0], buffer)) {
        return Some(H1IssueKind::Duplicate);
    }
    None
}

fn field_issue(page: &Page, value: &str, min: usize, max: usize, duplicate: bool) -> String {
    if !auditable(page) {
        return String::new();
    }
    let length = text_len(value);
    if length == 0 {
        return "Missing".into();
    }
    let length_issue = if length > max {
        "Too long"
    } else if length < min {
        "Too short"
    } else {
        ""
    };
    match (duplicate, length_issue) {
        (true, "") => "Duplicate".into(),
        (true, issue) => format!("Duplicate, {}", issue.to_lowercase()),
        (false, issue) => issue.into(),
    }
}

/// Record a normalized value in `seen`, adding it to `dups` when it has been seen before.
///
/// Checking with the borrowed key first means a repeated value costs no allocation at all
/// after the first time it is marked duplicate.
fn collect_duplicate(
    seen: &mut FastSet<String>,
    dups: &mut FastSet<String>,
    buffer: &mut String,
    value: &str,
) {
    let key = norm_into(value, buffer);
    if key.is_empty() {
        return;
    }
    if seen.contains(key) {
        if !dups.contains(key) {
            dups.insert(key.to_string());
        }
    } else {
        seen.insert(key.to_string());
    }
}

fn norm(value: &str) -> String {
    clean(value).to_lowercase()
}

/// Collapse whitespace and lowercase into a caller-owned buffer, so callers that normalize
/// many values can reuse the allocation. Matches `norm`.
fn norm_into<'a>(value: &str, buffer: &'a mut String) -> &'a str {
    buffer.clear();
    let mut first = true;
    for word in value.split_whitespace() {
        if !first {
            buffer.push(' ');
        }
        first = false;
        buffer.push_str(word);
    }
    if buffer.is_ascii() {
        buffer.make_ascii_lowercase();
    } else {
        let lower = buffer.to_lowercase();
        buffer.clear();
        buffer.push_str(&lower);
    }
    buffer.as_str()
}

fn short_target(url: &str) -> String {
    Url::parse(url)
        .map(|url| url.path().to_string())
        .unwrap_or_else(|_| url.to_string())
}

fn clean(value: &str) -> String {
    text_of(std::iter::once(value))
}

/// Collapse runs of whitespace across text chunks in one pass, without building a temporary
/// string or a `Vec` of words.
fn text_of<'a>(chunks: impl Iterator<Item = &'a str>) -> String {
    let mut text = String::new();
    for chunk in chunks {
        for word in chunk.split_whitespace() {
            if !text.is_empty() {
                text.push(' ');
            }
            text.push_str(word);
        }
    }
    text
}

pub fn sample_pages() -> Vec<Page> {
    let html = |url: &str| Page {
        url: url.into(),
        status: 200,
        content_type: "text/html; charset=utf-8".into(),
        title: String::new(),
        meta_description: String::new(),
        og_title: "Example".into(),
        og_description: "Example summary".into(),
        og_image: "https://example.com/og.png".into(),
        html_lang: "en".into(),
        hreflangs: Vec::new(),
        has_viewport: true,
        mixed_content: 0,
        h1s: Vec::new(),
        noindex: false,
        words: 0,
        redirect_to: String::new(),
        error: String::new(),
        depth: 0,
        canonical: String::new(),
        images: 0,
        images_missing_alt: 0,
        links: Arc::new(Vec::new()),
        link_evidence: Arc::new(Vec::new()),
        link_evidence_limit: String::new(),
        extraction: Arc::new(Vec::new()),
        extraction_limit: String::new(),
        content: Arc::new(ContentEvidence::default()),
        structured: Arc::new(structured_data::PageReport::empty_complete(
            EvidenceStage::Document,
        )),
        accessibility: Arc::new(accessibility::Report::not_requested()),
        js_app_shell: false,
        indexability: Assessment::default(),
        ai: Arc::new(PageAiChecks::default()),
    };
    let ok_meta =
        "A short field guide to the pages, titles and links that decide whether a page gets found.";
    let mut pages = vec![
        Page {
            title: "Example".into(),
            meta_description: String::new(),
            h1s: vec!["Welcome".into()],
            words: 86,
            ..html("https://example.com/")
        },
        Page {
            title: "Example".into(),
            meta_description: "Plans for teams.".into(),
            words: 40,
            depth: 1,
            ..html("https://example.com/pricing")
        },
        Page {
            title: "A practical guide to launching a small site without losing the whole week to it".into(),
            meta_description: "This description keeps going long after a search result would have cut it off, repeating the same promise about launches, checklists, reviews and the week you will not get back.".into(),
            h1s: vec!["Launch guide".into(), "Start here".into()],
            words: 240,
            depth: 1,
            ..html("https://example.com/guides/launch")
        },
        Page {
            title: "Why a calm homepage converts better".into(),
            meta_description: ok_meta.into(),
            h1s: vec!["Why a calm homepage converts better".into()],
            words: 180,
            depth: 1,
            ..html("https://example.com/blog/calm")
        },
        Page {
            title: "Field notes from a quiet redesign".into(),
            meta_description: "Notes from rebuilding a homepage so the first screen says one thing and the title matches it.".into(),
            h1s: vec!["Why a calm homepage converts better".into()],
            words: 150,
            depth: 2,
            ..html("https://example.com/blog/notes")
        },
        Page {
            title: "A private page for the team only".into(),
            meta_description: "Internal notes that stay out of the index and are not a public description of the product.".into(),
            h1s: vec!["Team notes".into()],
            noindex: true,
            words: 60,
            depth: 1,
            ..html("https://example.com/private")
        },
        Page {
            status: 301,
            title: String::new(),
            redirect_to: "https://example.com/pricing".into(),
            depth: 1,
            ..html("https://example.com/old-pricing")
        },
        Page {
            status: 404,
            depth: 1,
            ..html("https://example.com/promo")
        },
        Page {
            status: 500,
            content_type: "text/plain".into(),
            depth: 2,
            ..html("https://example.com/api/health")
        },
    ];
    pages[6].content_type = "text/html".into();
    pages[7].content_type = "text/html".into();

    pages[0].canonical = "https://example.com/".into();
    pages[1].canonical = "https://example.com/pricing".into();
    pages[3].canonical = "https://example.com/blog/calm".into();
    pages[4].canonical = "https://example.com/blog/calm".into();
    pages[0].images = 2;
    pages[0].images_missing_alt = 1;
    pages[2].images = 3;
    pages[2].images_missing_alt = 3;
    pages[0].links = Arc::new(vec![
        "https://example.com/pricing".into(),
        "https://example.com/promo".into(),
        "https://example.com/blog/calm".into(),
    ]);
    pages[3].links = Arc::new(vec![
        "https://example.com/blog/notes".into(),
        "https://example.com/guides/launch".into(),
    ]);
    for page in &mut pages {
        page.indexability = sample_assessment(page);
        page.noindex = page.indexability.has_noindex();
        page.canonical = page
            .indexability
            .first_valid_canonical()
            .unwrap_or_default()
            .to_string();
        page.link_evidence = Arc::new(
            page.links
                .iter()
                .enumerate()
                .map(|(order, link)| {
                    let anchor = link
                        .rsplit('/')
                        .next()
                        .filter(|part| !part.is_empty())
                        .unwrap_or("Home")
                        .replace('-', " ");
                    LinkOccurrence {
                        source: page.url.clone(),
                        order: order as u32,
                        raw_href: link.clone(),
                        resolved: link.clone(),
                        key: link.clone(),
                        anchor,
                        stage: EvidenceStage::Document,
                        ..LinkOccurrence::default()
                    }
                })
                .collect(),
        );
    }
    pages
}

/// The nine-page sample plus mixed indexability states for offline review scenes.
pub fn indexability_sample_pages() -> Vec<Page> {
    let mut pages = sample_pages();
    let page = |url: &str| Page {
        url: url.into(),
        status: 200,
        content_type: "text/html; charset=utf-8".into(),
        title: String::new(),
        meta_description: String::new(),
        og_title: "Example".into(),
        og_description: "Example summary".into(),
        og_image: "https://example.com/og.png".into(),
        html_lang: "en".into(),
        hreflangs: Vec::new(),
        has_viewport: true,
        mixed_content: 0,
        h1s: Vec::new(),
        noindex: false,
        words: 0,
        redirect_to: String::new(),
        error: String::new(),
        depth: 1,
        canonical: String::new(),
        images: 0,
        images_missing_alt: 0,
        links: Arc::new(Vec::new()),
        link_evidence: Arc::new(Vec::new()),
        link_evidence_limit: String::new(),
        extraction: Arc::new(Vec::new()),
        extraction_limit: String::new(),
        content: Arc::new(ContentEvidence::default()),
        structured: Arc::new(structured_data::PageReport::empty_complete(
            EvidenceStage::Document,
        )),
        accessibility: Arc::new(accessibility::Report::not_requested()),
        js_app_shell: false,
        indexability: Assessment::default(),
        ai: Arc::new(PageAiChecks::default()),
    };
    let generic = |raw: &str| indexability::parse_meta_directive("robots", raw).unwrap();
    let google = |raw: &str| indexability::parse_meta_directive("googlebot", raw).unwrap();
    let bing = |raw: &str| indexability::parse_meta_directive("bingbot", raw).unwrap();
    let mut push =
        |mut page: Page, directives: Vec<RobotsDirective>, canonicals: &[&str], read: ReadState| {
            let base = Url::parse(&page.url).unwrap();
            let evidence = PageEvidence {
                directives,
                canonicals: canonicals
                    .iter()
                    .map(|raw| indexability::canonical_declaration(Some(raw), &base))
                    .collect(),
                read,
                truncated: false,
                ..PageEvidence::default()
            };
            page.indexability = indexability::assess(
                &page.url,
                page.status,
                &page.content_type,
                &page.redirect_to,
                &page.error,
                evidence,
                indexability::CaptureInfo::html(),
            );
            page.noindex = page.indexability.has_noindex();
            page.canonical = page
                .indexability
                .first_valid_canonical()
                .unwrap_or_default()
                .to_string();
            pages.push(page);
        };

    push(
        Page {
            title: "Wholesale enquiry notes for the spring range".into(),
            meta_description:
                "How the wholesale range is planned, packed and shipped to stockists each season."
                    .into(),
            h1s: vec!["Wholesale notes".into()],
            words: 132,
            ..page("https://example.com/wholesale")
        },
        vec![
            generic("noindex"),
            google("noindex, nofollow"),
            bing("noindex"),
        ],
        &["https://example.com/blog/calm", "/wholesale"],
        ReadState::Complete,
    );
    push(
        Page {
            title: "Spring campaign landing page".into(),
            meta_description:
                "A campaign page with two competing canonical declarations for the review scene."
                    .into(),
            h1s: vec!["Spring campaign".into()],
            words: 118,
            ..page("https://example.com/campaign")
        },
        Vec::new(),
        &["/campaign", "/spring"],
        ReadState::Complete,
    );
    push(
        Page {
            title: "Seasonal report 2026".into(),
            meta_description: "A PDF report linked from the blog.".into(),
            words: 0,
            content_type: "application/pdf".into(),
            ..page("https://example.com/report-2026.pdf")
        },
        Vec::new(),
        &[],
        ReadState::NotRead,
    );
    push(
        Page {
            title: "Old guide".into(),
            redirect_to: "https://example.com/pricing".into(),
            status: 301,
            ..page("https://example.com/legacy")
        },
        Vec::new(),
        &[],
        ReadState::NotRead,
    );
    push(
        Page {
            title: "Long feed page".into(),
            words: 340,
            ..page("https://example.com/feed")
        },
        Vec::new(),
        &["/feed"],
        ReadState::Truncated,
    );
    push(
        Page {
            title: "Status page".into(),
            status: 503,
            ..page("https://example.com/status")
        },
        Vec::new(),
        &[],
        ReadState::NotRead,
    );
    push(
        Page {
            error: "connection reset by peer".into(),
            status: 0,
            content_type: String::new(),
            ..page("https://example.com/offline")
        },
        Vec::new(),
        &[],
        ReadState::Failed,
    );
    push(
        Page {
            title: "Quiet notes page".into(),
            meta_description:
                "A nofollow page that still has no noindex rule and no canonical declaration."
                    .into(),
            h1s: vec!["Quiet notes".into()],
            words: 96,
            ..page("https://example.com/nofollow")
        },
        vec![generic("nofollow")],
        &[],
        ReadState::Complete,
    );
    pages
}

fn sample_assessment(page: &Page) -> Assessment {
    let mut evidence = PageEvidence {
        // Mirror the transport: only a 200 HTML response has a body to read.
        read: if page.status == 200 && page.content_type.to_ascii_lowercase().contains("html") {
            ReadState::Complete
        } else {
            ReadState::NotRead
        },
        ..PageEvidence::default()
    };
    if page.noindex {
        evidence.directives.push(RobotsDirective {
            source: indexability::EvidenceSource::Meta,
            stage: indexability::EvidenceStage::Document,
            agent: None,
            raw: "noindex".into(),
            noindex: true,
            nofollow: false,
            truncated: false,
        });
    }
    if !page.canonical.is_empty()
        && let Ok(url) = Url::parse(&page.url)
    {
        evidence
            .canonicals
            .push(indexability::canonical_declaration(
                Some(&page.canonical),
                &url,
            ));
    }
    indexability::assess(
        &page.url,
        page.status,
        &page.content_type,
        &page.redirect_to,
        &page.error,
        evidence,
        indexability::CaptureInfo::html(),
    )
}

#[cfg(test)]
mod tests {
    #[test]
    fn optional_retry_after_parses_seconds_http_dates_and_past_dates() {
        use std::time::{Duration, UNIX_EPOCH};
        let date = UNIX_EPOCH + Duration::from_secs(784111777);
        for header in [
            "Sun, 06 Nov 1994 08:49:37 GMT",
            "Sunday, 06-Nov-94 08:49:37 GMT",
            "Sun Nov  6 08:49:37 1994",
        ] {
            assert_eq!(
                retry_after_delay(Some(header), date - Duration::from_secs(7)),
                Some(Duration::from_secs(7))
            );
            assert_eq!(
                retry_after_delay(Some(header), date + Duration::from_secs(7)),
                Some(Duration::ZERO)
            );
        }
        assert_eq!(
            retry_after_delay(Some(" 7 "), date),
            Some(Duration::from_secs(7))
        );
        assert_eq!(retry_after_delay(Some("nonsense"), date), None);
    }

    #[test]
    fn optional_huge_crawl_delay_is_limited_without_a_request() {
        let origin = "https://example.test";
        let mut robots = HashMap::from([(
            origin.to_string(),
            RobotsPolicy::Known(Some(Robots {
                crawl_delay_ms: u64::MAX,
                ..Robots::default()
            })),
        )]);
        let mut starts = HashMap::from([(origin.to_string(), Instant::now())]);
        let mut budget = 1;
        let result = optional_check_result(
            "https://example.test/target",
            &fast_map(0),
            &mut fast_map(0),
            &fast_set(0),
            "internal.test",
            &check_agent(),
            &mut robots,
            &mut starts,
            &mut HashMap::new(),
            &AtomicBool::new(false),
            &mut budget,
        );
        assert_eq!(result.state, LinkCheckState::Limited);
        assert_eq!(budget, 1, "an impossible delay must not issue a request");
    }

    #[test]
    fn optional_retry_after_huge_seconds_is_explicitly_unrepresentable() {
        let mut cooldowns = HashMap::new();
        record_retry_cooldown(
            &mut cooldowns,
            "https://example.test",
            Some("18446744073709551615"),
        );
        assert!(matches!(
            cooldowns.get("https://example.test"),
            Some(RetryCooldown::Unrepresentable)
        ));
    }

    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::thread;

    fn html_fetch(status: u16, body: &str) -> Fetched {
        Fetched {
            status,
            content_type: "text/html; charset=utf-8".into(),
            body: body.into(),
            read: ReadState::Complete,
            ..Fetched::default()
        }
    }

    #[test]
    fn normalization_buffer_matches_the_allocating_form() {
        let samples = [
            "  Hello   There ",
            "MIXED case\twith\nnewlines",
            "unicode Straße Σ",
            "",
            "   ",
        ];
        let mut buffer = String::new();
        for sample in samples {
            assert_eq!(
                norm_into(sample, &mut buffer).to_string(),
                norm(sample),
                "{sample:?}"
            );
        }
    }

    #[test]
    fn source_only_browser_capture_keeps_document_stage_link_evidence() {
        let capture = Capture {
            status: 200,
            content_type: "text/html".into(),
            source_html: Some("<a href=\"/from-source\">Source link</a>".into()),
            source_state: SourceState::Captured,
            rendered_html: None,
            state: RenderState::Captured,
            ..Capture::default()
        };
        let (_, parsed, source, info) = browser_page(
            &capture,
            &ContentBudget::default(),
            &StructuredBudget::default(),
            None,
        );
        assert!(parsed.is_none(), "no rendered DOM is audited");
        let source = source.expect("source fallback is retained");
        assert_eq!(source.anchors.len(), 1);
        assert_eq!(source.anchors[0].href, "/from-source");
        assert!(!source.content.exact_eligible);
        assert!(!info.is_complete(), "the HTML capture remains incomplete");
    }

    #[test]
    fn anchor_evidence_caps_without_truncating_page_discovery_links() {
        let body = (0..links::MAX_PAGE_OCCURRENCES + 1)
            .map(|index| format!("<a href=\"/p{index}\">Page</a>"))
            .collect::<String>();
        let parsed = parse_html(&body);
        assert_eq!(parsed.anchors.len(), links::MAX_PAGE_OCCURRENCES);
        assert!(parsed.anchors_truncated);
        assert_eq!(parsed.links.len(), links::MAX_PAGE_OCCURRENCES + 1);
    }

    #[test]
    fn optional_waits_honor_the_absolute_deadline_and_cancellation() {
        let cancel = AtomicBool::new(false);
        let deadline = Instant::now() + Duration::from_millis(60);
        let started = Instant::now();
        let stopped = sleep_cancellable_until(Duration::from_secs(60), &cancel, deadline);
        assert!(matches!(stopped, Err(CheckStop::Deadline)));
        assert!(started.elapsed() < Duration::from_secs(2));

        cancel.store(true, Ordering::Relaxed);
        let stopped = sleep_cancellable_until(
            Duration::from_secs(60),
            &cancel,
            Instant::now() + Duration::from_secs(30),
        );
        assert!(matches!(stopped, Err(CheckStop::Cancelled)));
    }

    #[test]
    fn combined_rendered_and_source_evidence_share_the_page_cap() {
        let mut evidence = Vec::new();
        let mut limit = String::new();
        for order in 0..6_000 {
            retain_occurrence(
                &mut evidence,
                LinkOccurrence {
                    order,
                    stage: EvidenceStage::Rendered,
                    ..LinkOccurrence::default()
                },
                &mut limit,
            );
        }
        for order in 6_000..11_000 {
            retain_occurrence(
                &mut evidence,
                LinkOccurrence {
                    order,
                    stage: EvidenceStage::Document,
                    ..LinkOccurrence::default()
                },
                &mut limit,
            );
        }
        assert_eq!(evidence.len(), links::MAX_PAGE_OCCURRENCES);
        assert!(limit.contains("10,000"));
        assert_eq!(
            evidence.last().map(|occurrence| occurrence.stage),
            Some(EvidenceStage::Document)
        );
    }

    #[test]
    fn evidence_cap_does_not_cut_ordinary_page_discovery() {
        let body = format!(
            "{}<a href='/tail'>Tail</a>",
            "<a href='/'>Home</a>".repeat(links::MAX_PAGE_OCCURRENCES)
        );
        let out = crawl_with(
            "http://example.test/",
            Limits {
                max_pages: 2,
                max_depth: 1,
            },
            |url| Fetched {
                status: 200,
                content_type: "text/html".into(),
                body: if url.ends_with("/tail") {
                    "<p>Tail</p>".into()
                } else {
                    body.clone()
                },
                read: ReadState::Complete,
                ..Fetched::default()
            },
        );
        assert!(
            out.pages.iter().any(|page| page.url.ends_with("/tail")),
            "evidence cap removed ordinary discovery: {}",
            out.message
        );
    }

    #[test]
    fn discovery_beyond_the_evidence_cap_still_rejects_embedded_credentials() {
        use std::sync::{Arc, Mutex};
        let requested = Arc::new(Mutex::new(Vec::new()));
        let seen = requested.clone();
        let body = format!(
            "{}<a href='http://user:pass@example.test/secret'>Secret</a>",
            "<a href='/'>Home</a>".repeat(links::MAX_PAGE_OCCURRENCES)
        );
        let _ = crawl_with(
            "http://example.test/",
            Limits {
                max_pages: 2,
                max_depth: 1,
            },
            move |url| {
                seen.lock().unwrap().push(url.to_string());
                Fetched {
                    status: 200,
                    content_type: "text/html".into(),
                    body: body.clone(),
                    read: ReadState::Complete,
                    ..Fetched::default()
                }
            },
        );
        assert!(
            requested
                .lock()
                .unwrap()
                .iter()
                .all(|url| !url.contains("user:pass")),
            "credentials in a tail anchor were requested"
        );
    }

    #[test]
    fn overlong_hrefs_are_declined_without_requesting_a_truncated_destination() {
        use std::sync::{Arc, Mutex};
        let requested = Arc::new(Mutex::new(Vec::new()));
        let seen = requested.clone();
        let long = format!(
            "https://example.test/{}/{}",
            "segment".repeat(links::MAX_URL_BYTES / 7),
            "tail-marker"
        );
        let body = format!("<a href='{long}'>Long</a><a href='/real'>Real</a>");
        let out = crawl_with(
            "https://example.test/",
            Limits {
                max_pages: 4,
                max_depth: 1,
            },
            move |url| {
                seen.lock().unwrap().push(url.to_string());
                Fetched {
                    status: 200,
                    content_type: "text/html".into(),
                    body: if url.ends_with("/real") {
                        "<p>Real</p>".into()
                    } else {
                        body.clone()
                    },
                    read: ReadState::Complete,
                    ..Fetched::default()
                }
            },
        );
        assert!(out.pages.iter().any(|page| page.url.ends_with("/real")));
        let requested = requested.lock().unwrap();
        assert!(
            requested
                .iter()
                .all(|url| url.len() <= links::MAX_URL_BYTES && !url.contains('…')),
            "a truncated URL was requested: {:?}",
            requested
                .iter()
                .filter(|url| url.len() > links::MAX_URL_BYTES || url.contains('…'))
                .collect::<Vec<_>>()
        );
        let home = out
            .pages
            .iter()
            .find(|page| page.url == "https://example.test/")
            .expect("home");
        let long = home
            .link_evidence
            .iter()
            .find(|link| link.anchor == "Long")
            .expect("overlong evidence");
        assert_eq!(long.check_state(), LinkCheckState::Limited);
        assert!(long.truncated);
        assert!(long.state_reason().contains("8 KiB"));
    }

    #[test]
    fn parses_the_fields_the_audits_need() {
        let body = r#"<!doctype html><html><head>
            <title>  Hello   there </title>
            <base href="https://example.com/docs/">
            <meta name="description" content="A description.">
            <meta name="robots" content="noindex, nofollow">
            <link rel="canonical" href="/canonical">
            </head><body>
            <h1>Welcome</h1><h1>Again</h1>
            <p>Two words</p>
            <img src="a.png"><img src="b.png" alt=""><img src="c.png" alt="Cat">
            <script>var ignore = "lots of script words here";</script>
            <a href="/pricing">Pricing</a>
            <a href="mailto:a@b.c">Mail</a>
            <a href="https://other.test/out">Out</a>
            </body></html>"#;
        let parsed = parse_html(body);
        assert_eq!(parsed.title, "Hello there");
        assert_eq!(parsed.meta, "A description.");
        assert_eq!(parsed.h1s, vec!["Welcome".to_string(), "Again".to_string()]);
        assert!(
            parsed
                .robots_directives
                .iter()
                .any(|directive| directive.noindex)
        );
        assert_eq!(parsed.canonicals, vec![Some("/canonical".to_string())]);
        assert_eq!(parsed.images, 3);
        assert_eq!(parsed.images_missing_alt, 2);
        assert!(parsed.links.iter().any(|link| link.href == "/pricing"));
        assert!(
            parsed
                .links
                .iter()
                .any(|link| link.href.contains("other.test"))
        );
        assert!(resolve(&Url::parse("https://example.com/").unwrap(), "mailto:a@b.c").is_none());
        assert_eq!(
            resolve(
                &Url::parse("https://example.com/docs/page").unwrap(),
                "/pricing"
            )
            .unwrap()
            .as_str(),
            "https://example.com/pricing"
        );
        assert!(parsed.words >= 2);
        assert!(!parsed.links.is_empty());
    }

    #[test]
    fn stays_on_the_host_and_respects_depth_and_the_page_cap() {
        let fetch = |url: &str| match url {
            "https://example.com/" => html_fetch(
                200,
                r#"<title>Home page title that is comfortably long</title><a href="/a">a</a><a href="/missing">m</a><a href="https://other.test/x">o</a><a href="/photo.png">p</a>"#,
            ),
            "https://example.com/a" => html_fetch(
                200,
                r#"<title>A second page title that is comfortably long</title><a href="/b">b</a>"#,
            ),
            "https://example.com/b" => html_fetch(
                200,
                r#"<title>A third page title that is comfortably long</title>"#,
            ),
            "https://example.com/missing" => Fetched {
                status: 404,
                content_type: "text/html".into(),
                body: "missing".into(),
                ..Fetched::default()
            },
            other => Fetched {
                error: format!("unexpected {other}"),
                ..Fetched::default()
            },
        };
        let outcome = crawl_with(
            "example.com",
            Limits {
                max_pages: 10,
                max_depth: 1,
            },
            fetch,
        );
        let urls: Vec<_> = outcome.pages.iter().map(|page| page.url.as_str()).collect();
        assert!(urls.contains(&"https://example.com/"), "{urls:?}");
        assert!(urls.contains(&"https://example.com/a"), "{urls:?}");
        assert!(urls.contains(&"https://example.com/missing"), "{urls:?}");
        assert!(
            !urls.iter().any(|url| url.contains("other.test")),
            "{urls:?}"
        );
        assert!(
            !urls.contains(&"https://example.com/b"),
            "depth stops before /b: {urls:?}"
        );
        assert!(!urls.iter().any(|url| url.ends_with(".png")), "{urls:?}");
        assert!(outcome.pages.iter().any(|page| page.status == 404));

        let capped = crawl_with(
            "https://example.com/",
            Limits {
                max_pages: 1,
                max_depth: 3,
            },
            fetch,
        );
        assert_eq!(capped.pages.len(), 1);
        assert!(capped.message.contains("stopped"));
    }

    #[test]
    fn follows_a_same_host_redirect_and_records_it() {
        let fetch = |url: &str| match url {
            "https://example.com/old" => Fetched {
                status: 301,
                content_type: "text/html".into(),
                location: "/pricing".into(),
                ..Fetched::default()
            },
            "https://example.com/pricing" => html_fetch(
                200,
                "<title>Pricing page title that is long enough</title><h1>Pricing</h1><p>Plans for teams that want a calmer homepage.</p>",
            ),
            other => Fetched {
                error: format!("unexpected {other}"),
                ..Fetched::default()
            },
        };
        let outcome = crawl_with(
            "https://example.com/old",
            Limits {
                max_pages: 10,
                max_depth: 2,
            },
            fetch,
        );
        let old = outcome
            .pages
            .iter()
            .find(|page| page.url.ends_with("/old"))
            .unwrap();
        assert_eq!(old.status, 301);
        assert_eq!(old.redirect_to, "https://example.com/pricing");
        assert!(response_issue(old).contains("Redirect"));
        assert!(
            outcome
                .pages
                .iter()
                .any(|page| page.url == "https://example.com/pricing" && page.status == 200)
        );
    }

    #[test]
    fn sample_site_has_one_issue_of_each_kind_the_tabs_count() {
        let pages = sample_pages();
        let counts = counts(&pages);
        assert_eq!(counts.pages, 9);
        assert_eq!(counts.title, 3, "short duplicate, and the long guide");
        assert_eq!(counts.meta, 3);
        assert_eq!(
            counts.h1, 4,
            "missing, multiple, and both copies of the duplicate"
        );
        assert_eq!(counts.response, 3, "301, 404, 500");
        let audit = Audit::from_pages(&pages);
        let home = &pages[0];
        assert_eq!(title_issue(home, &audit), "Duplicate, too short");
        assert_eq!(title_issue(&pages[1], &audit), "Duplicate, too short");
        assert_eq!(h1_issue(&pages[1], &audit), "Missing");
        assert_eq!(h1_issue(&pages[2], &audit), "Multiple");
        assert_eq!(h1_issue(&pages[4], &audit), "Duplicate");
        assert_eq!(pages[5].indexability.label.text(), "Noindex");
        assert!(
            title_issue(&pages[6], &audit).is_empty(),
            "redirects are not missing-title issues"
        );
        assert!(response_issue(&pages[7]).contains("404"));
    }

    #[test]
    fn parallel_workers_fill_the_page_cap_and_terminate() {
        let fetch = |url: &str| {
            let n = url
                .rsplit('/')
                .next()
                .and_then(|part| part.strip_prefix('p').unwrap_or(part).parse::<usize>().ok())
                .unwrap_or(0);
            let mut links = String::new();
            for k in 1..=4 {
                links.push_str(&format!("<a href=\"/p{}\">next</a>", n * 4 + k));
            }
            html_fetch(
                200,
                &format!("<title>Page {n} with a title that is long enough</title>{links}"),
            )
        };
        let outcome = crawl_with(
            "https://example.com/",
            Limits {
                max_pages: 40,
                max_depth: 3,
            },
            fetch,
        );
        assert_eq!(outcome.pages.len(), 40);
        assert!(outcome.message.contains("stopped"), "{}", outcome.message);
        let unique: HashSet<_> = outcome.pages.iter().map(|page| page.url.as_str()).collect();
        assert_eq!(unique.len(), 40, "no page is fetched twice");
    }

    #[test]
    fn list_scope_origins_cover_default_and_explicit_ports() {
        let seed = Url::parse("http://127.0.0.1:8123/").expect("seed");
        let origins = list_scope_origins(&seed)
            .iter()
            .map(list_origin)
            .collect::<Vec<_>>();
        assert_eq!(
            origins,
            vec![
                "http://127.0.0.1:8123".to_string(),
                "http://127.0.0.1".to_string(),
                "https://127.0.0.1:8123".to_string(),
                "https://127.0.0.1".to_string(),
            ]
        );

        let seed = Url::parse("https://example.com/").expect("seed");
        let origins = list_scope_origins(&seed)
            .iter()
            .map(list_origin)
            .collect::<Vec<_>>();
        assert_eq!(
            origins,
            vec![
                "http://example.com".to_string(),
                "https://example.com".to_string(),
            ]
        );
    }

    #[test]
    fn robots_rules_honor_specificity_wildcards_and_crawl_delay() {
        let robots = Robots::parse(
            "User-agent: *\nDisallow: /private\nAllow: /private/ok\nDisallow: /*.pdf$\nCrawl-delay: 1.5\n",
            USER_AGENT,
        );
        assert!(!robots.allows("/private"));
        assert!(!robots.allows("/private/deep"));
        assert!(robots.allows("/private/ok"), "the longer Allow wins");
        assert!(!robots.allows("/guide.pdf"), "$ anchors the pattern");
        assert!(
            !robots.allows("/a.pdf/b.pdf"),
            "anchored wildcard matches the final suffix even after an earlier occurrence"
        );
        assert!(robots.allows("/guide.pdf?v=2"));
        assert!(robots.allows("/"));
        assert_eq!(robots.crawl_delay(), Some(Duration::from_millis(1_500)));

        let specific = Robots::parse(
            "User-agent: *\nDisallow: /\n\nUser-agent: Calmtoad\nDisallow: /admin\n",
            USER_AGENT,
        );
        assert!(
            specific.allows("/"),
            "the specific group replaces the wildcard"
        );
        assert!(!specific.allows("/admin"));

        let sitemap_between_agents = Robots::parse(
            "User-agent: Calmtoad\nSitemap: https://example.com/map.xml\nUser-agent: *\nDisallow: /\n",
            USER_AGENT,
        );
        assert!(
            !sitemap_between_agents.allows("/"),
            "a Sitemap directive does not split adjacent user-agent groups"
        );
    }

    #[test]
    fn fetch_llms_txt_follows_redirects_and_stops_on_loops_or_hop_limits() {
        let status = fetch_llms_txt("https://example.com", |url| match url {
            "https://example.com/llms.txt" => Fetched {
                status: 301,
                location: "/static/llms.txt".into(),
                ..Fetched::default()
            },
            "https://example.com/static/llms.txt" => Fetched {
                status: 200,
                content_type: "text/plain; charset=utf-8".into(),
                body: "# Example\n- /docs\n".into(),
                ..Fetched::default()
            },
            other => panic!("unexpected url {other}"),
        });
        assert_eq!(status, crate::aeo::LlmsTxtStatus::Present { bytes: 17 });

        let status = fetch_llms_txt("https://example.com", |url| match url {
            "https://example.com/llms.txt" => Fetched {
                status: 302,
                location: "https://www.example.com/llms.txt".into(),
                ..Fetched::default()
            },
            "https://www.example.com/llms.txt" => Fetched {
                status: 308,
                location: "https://docs.example.com/llms.txt".into(),
                ..Fetched::default()
            },
            "https://docs.example.com/llms.txt" => Fetched {
                status: 200,
                content_type: "text/markdown".into(),
                body: "# Docs".into(),
                ..Fetched::default()
            },
            other => panic!("unexpected url {other}"),
        });
        assert_eq!(status, crate::aeo::LlmsTxtStatus::Present { bytes: 6 });

        let status = fetch_llms_txt("https://example.com", |url| match url {
            "https://example.com/llms.txt" => Fetched {
                status: 301,
                location: "/missing.txt".into(),
                ..Fetched::default()
            },
            "https://example.com/missing.txt" => Fetched {
                status: 404,
                content_type: "text/plain".into(),
                body: "Not Found".into(),
                ..Fetched::default()
            },
            other => panic!("unexpected url {other}"),
        });
        assert_eq!(status, crate::aeo::LlmsTxtStatus::Missing);

        let status = fetch_llms_txt("https://example.com", |url| match url {
            "https://example.com/llms.txt" => Fetched {
                status: 307,
                location: "/llms-v2.txt".into(),
                ..Fetched::default()
            },
            "https://example.com/llms-v2.txt" => Fetched {
                status: 503,
                ..Fetched::default()
            },
            other => panic!("unexpected url {other}"),
        });
        assert_eq!(status, crate::aeo::LlmsTxtStatus::Error { status: 503 });

        let status = fetch_llms_txt("https://example.com", |url| match url {
            "https://example.com/llms.txt" => Fetched {
                status: 302,
                location: "/a".into(),
                ..Fetched::default()
            },
            "https://example.com/a" => Fetched {
                status: 302,
                location: "/llms.txt".into(),
                ..Fetched::default()
            },
            other => panic!("unexpected url {other}"),
        });
        assert_eq!(status, crate::aeo::LlmsTxtStatus::Missing);

        let status = fetch_llms_txt("https://example.com", |url| {
            let hop: usize = url
                .rsplit('/')
                .next()
                .and_then(|s| s.strip_prefix("hop-"))
                .and_then(|n| n.parse().ok())
                .unwrap_or(0);
            Fetched {
                status: 302,
                location: format!("/hop-{}", hop + 1),
                ..Fetched::default()
            }
        });
        assert_eq!(status, crate::aeo::LlmsTxtStatus::Missing);
    }

    #[test]
    fn robots_txt_blocks_disallowed_links_and_a_disallowed_seed() {
        let fetch = |url: &str| match url {
            "https://example.com/robots.txt" => Fetched {
                status: 200,
                content_type: "text/plain".into(),
                body: "User-agent: *\nDisallow: /private\n".into(),
                ..Fetched::default()
            },
            "https://example.com/" => html_fetch(
                200,
                r#"<title>Home page title that is comfortably long</title><a href="/private">p</a><a href="/public">q</a>"#,
            ),
            "https://example.com/public" => {
                html_fetch(200, "<title>Public page title that is long enough</title>")
            }
            "https://example.com/private" => {
                html_fetch(200, "<title>Private page title that is long enough</title>")
            }
            other => Fetched {
                error: format!("unexpected {other}"),
                ..Fetched::default()
            },
        };
        let limits = Limits {
            max_pages: 10,
            max_depth: 2,
        };
        let outcome = crawl_with("https://example.com/", limits, fetch);
        let urls: Vec<_> = outcome.pages.iter().map(|page| page.url.as_str()).collect();
        assert!(urls.contains(&"https://example.com/"), "{urls:?}");
        assert!(urls.contains(&"https://example.com/public"), "{urls:?}");
        assert!(
            !urls.contains(&"https://example.com/private"),
            "robots.txt kept us out: {urls:?}"
        );

        let blocked = crawl_with("https://example.com/private", limits, fetch);
        assert!(blocked.pages.is_empty());
        assert_eq!(blocked.message, "Blocked by robots.txt · example.com");
    }

    #[test]
    fn cloudflare_synthetic_cdn_cgi_links_are_not_crawled() {
        let fetch = |url: &str| match url {
            "https://example.com/robots.txt" => Fetched {
                status: 404,
                ..Fetched::default()
            },
            "https://example.com/" => html_fetch(
                200,
                r#"<title>Home page title that is comfortably long</title><a href="/cdn-cgi/l/email-protection#abc">Email</a><a href="/about">About</a>"#,
            ),
            "https://example.com/about" => {
                html_fetch(200, "<title>About page title that is long enough</title>")
            }
            other => Fetched {
                error: format!("unexpected {other}"),
                ..Fetched::default()
            },
        };
        let outcome = crawl_with(
            "https://example.com/",
            Limits {
                max_pages: 10,
                max_depth: 2,
            },
            fetch,
        );
        let urls: Vec<_> = outcome.pages.iter().map(|page| page.url.as_str()).collect();
        assert!(urls.contains(&"https://example.com/about"), "{urls:?}");
        assert!(
            !urls.iter().any(|url| url.contains("/cdn-cgi/")),
            "synthetic CDN paths must not become pages: {urls:?}"
        );
    }

    #[test]
    fn streaming_reports_each_page_and_cancel_stops_the_crawl() {
        let fetch = |url: &str| {
            if url.ends_with("/robots.txt") {
                return Fetched {
                    status: 404,
                    ..Fetched::default()
                };
            }
            let n = url
                .rsplit('/')
                .next()
                .and_then(|part| part.strip_prefix('p'))
                .and_then(|part| part.parse::<usize>().ok())
                .unwrap_or(0);
            let links: String = (1..=3)
                .map(|k| format!("<a href=\"/p{}\">next</a>", n * 3 + k))
                .collect();
            html_fetch(
                200,
                &format!("<title>Streamed page {n} title that is long enough</title>{links}"),
            )
        };

        let all = std::cell::RefCell::new(Vec::new());
        let no_stop = AtomicBool::new(false);
        let outcome = crawl_engine(
            "https://example.com/",
            Limits {
                max_pages: 6,
                max_depth: 2,
            },
            fetch,
            |_, _before, _backoff| sitemap::FetchedBytes::default(),
            false,
            CrawlOptions::default(),
            Some(&no_stop),
            None,
            None,
            None,
            &mut |event| {
                if let CrawlEvent::Page(page) = event {
                    all.borrow_mut().push(page.url.clone());
                }
            },
        );
        assert_eq!(outcome.pages.len(), 6);
        let streamed = all.into_inner();
        assert_eq!(
            streamed,
            outcome
                .pages
                .iter()
                .map(|page| page.url.clone())
                .collect::<Vec<_>>()
        );

        let stop_after_one = AtomicBool::new(false);
        let seen = std::cell::RefCell::new(Vec::new());
        let outcome = crawl_engine(
            "https://example.com/",
            Limits {
                max_pages: 6,
                max_depth: 2,
            },
            fetch,
            |_, _before, _backoff| sitemap::FetchedBytes::default(),
            false,
            CrawlOptions::default(),
            Some(&stop_after_one),
            None,
            None,
            None,
            &mut |event| {
                if let CrawlEvent::Page(page) = event {
                    seen.borrow_mut().push(page.url.clone());
                    stop_after_one.store(true, Ordering::Relaxed);
                }
            },
        );
        assert_eq!(seen.borrow().len(), 1);
        assert_eq!(outcome.pages.len(), 1);
        assert!(
            outcome
                .message
                .starts_with("Stopped · 1 pages on example.com"),
            "{}",
            outcome.message
        );
    }

    #[test]
    fn retry_policy_targets_transient_failures_only() {
        for status in [0, 429, 500, 502, 503, 504] {
            assert!(retryable(&Fetched {
                status,
                ..Fetched::default()
            }));
        }
        for status in [200, 301, 404, 410] {
            assert!(!retryable(&Fetched {
                status,
                ..Fetched::default()
            }));
        }
        assert_eq!(retry_wait(1), 250);
        assert_eq!(retry_wait(2), 750);
        assert_eq!(retry_wait(9), 2_000, "backoff is capped");
        let cancelled = AtomicBool::new(true);
        assert!(!sleep_cancellable(
            Duration::from_secs(30),
            Some(&cancelled)
        ));
    }

    #[test]
    fn retry_after_header_accepts_seconds_dates_and_caps_long_waits() {
        assert_eq!(retry_after_header_ms(Some("60")), 60_000);
        assert_eq!(retry_after_header_ms(Some(" 7 ")), 7_000);
        assert_eq!(retry_after_header_ms(Some("0")), 0);
        assert_eq!(retry_after_header_ms(Some("nonsense")), 0);
        assert_eq!(retry_after_header_ms(None), 0);
        let date = httpdate::fmt_http_date(std::time::SystemTime::now() + Duration::from_secs(30));
        let parsed = retry_after_header_ms(Some(&date));
        assert!(
            (28_000..=31_000).contains(&parsed),
            "HTTP date should be honored, got {parsed}"
        );
        assert_eq!(
            retry_after_header_ms(Some("18446744073709551615")),
            MAX_RETRY_AFTER_MS,
            "a huge Retry-After is bounded, not clamped to a retry inside the penalty"
        );
        assert_eq!(MAX_RETRY_AFTER_MS, 120_000);
    }

    #[test]
    fn pushback_pauses_the_whole_pool_and_eases_the_pace() {
        let shared = Mutex::new(Work::default());
        let wake = Condvar::new();
        note_pushback(&shared, &wake, 40);
        {
            let work = shared.lock().unwrap();
            let pause = work.pause_until.expect("pushback sets a pool-wide pause");
            assert!(
                pause >= Instant::now() + Duration::from_millis(PAUSE_PUSHBACK_MS - 100),
                "a short Retry-After still rests the pool for the pushback floor"
            );
            assert_eq!(
                work.pace,
                Some(Duration::from_millis(PUSHBACK_PACE_START_MS))
            );
        }
        // A second 429 from the same wave extends the pause but does not double the pace again.
        note_pushback(&shared, &wake, 40);
        assert_eq!(
            shared.lock().unwrap().pace,
            Some(Duration::from_millis(PUSHBACK_PACE_START_MS))
        );
        // A later wave doubles the pace.
        shared.lock().unwrap().last_pace_bump =
            Some(Instant::now() - Duration::from_secs(PUSHBACK_PACE_DEBOUNCE_SECS + 1));
        note_pushback(&shared, &wake, 40);
        assert_eq!(
            shared.lock().unwrap().pace,
            Some(Duration::from_millis(PUSHBACK_PACE_START_MS * 2))
        );
        // Sustained normal responses halve the pace again.
        for _ in 0..PUSHBACK_RECOVER_STREAK {
            note_success(&shared);
        }
        assert_eq!(
            shared.lock().unwrap().pace,
            Some(Duration::from_millis(PUSHBACK_PACE_START_MS))
        );
    }

    #[test]
    fn request_slots_share_the_adaptive_pushback_pace() {
        let pace = Duration::from_millis(30);
        let shared = Mutex::new(Work {
            pace: Some(pace),
            ..Work::default()
        });
        let wake = Condvar::new();
        let cancel = AtomicBool::new(false);
        assert!(reserve_request_slot(&shared, &wake, &cancel));
        let started = Instant::now();
        assert!(reserve_request_slot(&shared, &wake, &cancel));
        assert!(started.elapsed() >= pace);
    }

    #[test]
    fn a_rate_limited_page_is_retried_after_the_pause_and_recovers() {
        let calls = std::sync::atomic::AtomicUsize::new(0);
        let fetch = |url: &str| {
            if url.ends_with("/robots.txt") {
                return Fetched {
                    status: 404,
                    ..Fetched::default()
                };
            }
            if calls.fetch_add(1, Ordering::SeqCst) == 0 {
                return Fetched {
                    status: 429,
                    retry_after_ms: 60,
                    ..Fetched::default()
                };
            }
            html_fetch(
                200,
                "<!doctype html><html><head><title>Recovered page title that is long enough</title></head><body><h1>Recovered</h1></body></html>",
            )
        };
        let started = Instant::now();
        let result = crawl_with_options(
            "https://example.com/",
            Limits {
                max_pages: 1,
                max_depth: 0,
            },
            CrawlOptions::default(),
            fetch,
            |_| sitemap::FetchedBytes::default(),
            None,
            |_| {},
        );
        assert_eq!(calls.load(Ordering::SeqCst), 2, "the 429 was retried once");
        assert!(
            started.elapsed() >= Duration::from_millis(PAUSE_PUSHBACK_MS),
            "the retry waited out the pushback pause: {:?}",
            started.elapsed()
        );
        assert_eq!(result.pages.len(), 1);
        assert_eq!(result.pages[0].status, 200);
        assert_eq!(
            result.pages[0].title,
            "Recovered page title that is long enough"
        );
    }

    #[test]
    fn stopping_during_a_long_retry_after_pause_returns_promptly() {
        let cancel = Arc::new(AtomicBool::new(false));
        let stopper = {
            let cancel = cancel.clone();
            thread::spawn(move || {
                thread::sleep(Duration::from_millis(120));
                cancel.store(true, Ordering::SeqCst);
            })
        };
        let fetch = |url: &str| {
            if url.ends_with("/robots.txt") {
                return Fetched {
                    status: 404,
                    ..Fetched::default()
                };
            }
            Fetched {
                status: 429,
                retry_after_ms: 60_000,
                ..Fetched::default()
            }
        };
        let started = Instant::now();
        let result = crawl_with_options(
            "https://example.com/",
            Limits {
                max_pages: 1,
                max_depth: 0,
            },
            CrawlOptions::default(),
            fetch,
            |_| sitemap::FetchedBytes::default(),
            Some(cancel.as_ref()),
            |_| {},
        );
        stopper.join().unwrap();
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "Stop must interrupt a 60-second Retry-After pause: {:?}",
            started.elapsed()
        );
        assert_eq!(result.outcome, CrawlOutcome::Stopped);
    }

    #[test]
    fn rate_limited_pages_are_unverified_not_broken_or_client_errors() {
        assert!(is_broken_status(404));
        assert!(is_broken_status(410));
        assert!(is_broken_status(500));
        assert!(is_broken_status(0));
        assert!(
            !is_broken_status(429),
            "429 is throttling, not a broken URL"
        );
        let mut limited = sample_pages().remove(1);
        limited.url = "https://example.com/products/limited".into();
        limited.status = 429;
        limited.links = Arc::new(Vec::new());
        assert_eq!(response_issue(&limited), "429 Rate limited");
        let mut home = sample_pages().remove(0);
        home.links = Arc::new(vec![limited.url.clone()]);
        let pages = vec![home, limited];
        let counts = counts(&pages);
        assert_eq!(
            counts.response, 0,
            "a 429 is coverage, not a response error"
        );
        let audit = Audit::from_pages(&pages);
        assert!(
            audit.broken_targets.is_empty(),
            "a throttled target must not be reported as a broken link"
        );
        assert!(links_issue(&pages[0], &audit).is_empty());
    }

    #[test]
    fn incomplete_html_bodies_are_not_used_for_content_audits() {
        let mut page = sample_pages().remove(0);
        page.indexability.evidence.read = ReadState::Failed;
        assert!(!auditable(&page));
        page.indexability.evidence.read = ReadState::Truncated;
        assert!(!auditable(&page));
        page.indexability.evidence.read = ReadState::Complete;
        assert!(auditable(&page));
    }

    #[test]
    fn request_slots_share_the_robots_crawl_delay() {
        let delay = Duration::from_millis(25);
        let shared = Mutex::new(Work {
            crawl_delay: Some(delay),
            ..Work::default()
        });
        let wake = Condvar::new();
        let cancel = AtomicBool::new(false);
        assert!(reserve_request_slot(&shared, &wake, &cancel));
        let started = Instant::now();
        assert!(reserve_request_slot(&shared, &wake, &cancel));
        assert!(started.elapsed() >= delay);
    }

    #[test]
    fn incremental_audit_matches_a_full_rebuild() {
        let pages = sample_pages();
        let mut incremental = Audit::default();
        for page in &pages {
            incremental.push(page);
        }
        // The home page links to /promo, which only arrives as a 404 later in the list.
        incremental.rebuild_broken_links(&pages);
        let full = Audit::from_pages(&pages);
        assert_eq!(
            counts_with(&pages, &incremental),
            counts_with(&pages, &full)
        );
        for page in &pages {
            assert_eq!(incremental.inbound(page), full.inbound(page));
            assert_eq!(
                links_issue(page, &incremental),
                links_issue(page, &full),
                "{}",
                page.url
            );
            assert_eq!(title_issue(page, &incremental), title_issue(page, &full));
            assert_eq!(meta_issue(page, &incremental), meta_issue(page, &full));
            assert_eq!(h1_issue(page, &incremental), h1_issue(page, &full));
        }
    }

    #[test]
    fn audits_canonicals_images_links_and_redirect_chains() {
        let mut pages = sample_pages();
        let counts = counts(&pages);
        assert_eq!(counts.canonical, 3, "two missing, one points elsewhere");
        assert_eq!(counts.images, 2);
        assert_eq!(counts.links, 1, "the home page links to the 404");

        let audit = Audit::from_pages(&pages);
        assert_eq!(canonical_issue(&pages[0]), "");
        assert_eq!(canonical_issue(&pages[2]), "Missing");
        assert_eq!(canonical_issue(&pages[4]), "Points to /blog/calm");
        assert_eq!(image_issue(&pages[0]), "1 of 2 images without alt");
        assert_eq!(image_issue(&pages[2]), "3 images without alt");
        assert_eq!(links_issue(&pages[0], &audit), "Broken link to /promo");
        assert_eq!(audit.inbound(&pages[1]), 1);

        let mut chain = pages[6].clone();
        chain.url = "https://example.com/legacy".into();
        chain.redirect_to = "https://example.com/old-pricing".into();
        pages.push(chain);
        let audit = Audit::from_pages(&pages);
        let legacy = pages.last().unwrap();
        assert_eq!(redirect_issue(legacy, &audit), "Chain of 2");
        assert_eq!(
            redirect_issue(&pages[6], &audit),
            "",
            "a single redirect is not a chain"
        );
    }

    #[test]
    fn workers_fetch_in_parallel_instead_of_one_at_a_time() {
        let in_flight = std::sync::atomic::AtomicUsize::new(0);
        let peak = std::sync::atomic::AtomicUsize::new(0);
        let fetch = |url: &str| {
            let now = in_flight.fetch_add(1, Ordering::SeqCst) + 1;
            peak.fetch_max(now, Ordering::SeqCst);
            // Stand in for network latency so overlap is observable.
            std::thread::sleep(Duration::from_millis(5));
            in_flight.fetch_sub(1, Ordering::SeqCst);
            if url.ends_with("/robots.txt") {
                return Fetched {
                    status: 404,
                    ..Fetched::default()
                };
            }
            let n = url
                .rsplit('/')
                .next()
                .and_then(|part| part.strip_prefix('p'))
                .and_then(|part| part.parse::<usize>().ok())
                .unwrap_or(0);
            let links: String = (1..=3)
                .map(|k| format!("<a href=\"/p{}\">next</a>", n * 3 + k))
                .collect();
            html_fetch(
                200,
                &format!("<title>Parallel page {n} title that is long enough</title>{links}"),
            )
        };
        let outcome = crawl_with(
            "https://example.com/",
            Limits {
                max_pages: 40,
                max_depth: 3,
            },
            fetch,
        );
        assert_eq!(outcome.pages.len(), 40);
        assert!(
            peak.load(Ordering::SeqCst) >= 4,
            "at most {} fetches ever overlapped",
            peak.load(Ordering::SeqCst)
        );
    }

    #[test]
    fn crawls_a_local_site_over_http() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        thread::spawn(move || {
            for _ in 0..8 {
                let Ok((mut sock, _)) = listener.accept() else {
                    break;
                };
                let mut buf = [0_u8; 2048];
                let _ = sock.read(&mut buf);
                let req = String::from_utf8_lossy(&buf);
                let path = req
                    .lines()
                    .next()
                    .unwrap_or("")
                    .split_whitespace()
                    .nth(1)
                    .unwrap_or("/");
                let (status, extra, body) = match path {
                    "/" => (
                        "200 OK",
                        "",
                        "<title>Local home title that is long enough</title><h1>Home</h1><p>Hello local spider.</p><a href=\"/pricing\">Pricing</a><a href=\"/gone\">Gone</a><a href=\"https://other.test/no\">No</a>",
                    ),
                    "/pricing" => (
                        "200 OK",
                        "",
                        "<title>Local pricing title that is long enough</title><h1>Pricing</h1><p>Plans.</p>",
                    ),
                    "/gone" => ("404 Not Found", "", "missing"),
                    _ => ("404 Not Found", "", "no"),
                };
                let resp = format!(
                    "HTTP/1.1 {status}\r\nContent-Type: text/html; charset=utf-8\r\n{extra}Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = sock.write_all(resp.as_bytes());
            }
        });
        let outcome = crawl_site(&format!("http://{addr}/"));
        let urls: Vec<_> = outcome.pages.iter().map(|page| page.url.clone()).collect();
        assert!(
            urls.iter().any(|url| url.ends_with("/pricing")),
            "{urls:?} {}",
            outcome.message
        );
        assert!(
            outcome.pages.iter().any(|page| page.status == 404),
            "{urls:?}"
        );
        assert!(
            !urls.iter().any(|url| url.contains("other.test")),
            "{urls:?}"
        );
        let home = outcome
            .pages
            .iter()
            .find(|page| page.url.ends_with('/') || page.depth == 0)
            .unwrap();
        assert_eq!(home.title, "Local home title that is long enough");
        assert_eq!(home.h1s, vec!["Home".to_string()]);
    }

    #[test]
    fn repeated_header_directives_and_body_truncation_are_reported() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        thread::spawn(move || {
            for _ in 0..4 {
                let Ok((mut sock, _)) = listener.accept() else {
                    break;
                };
                let mut buf = [0_u8; 2048];
                let _ = sock.read(&mut buf);
                let req = String::from_utf8_lossy(&buf);
                let path = req
                    .lines()
                    .next()
                    .unwrap_or("")
                    .split_whitespace()
                    .nth(1)
                    .unwrap_or("/");
                let (extra, body) = match path {
                    "/headers" => (
                        "X-Robots-Tag: googlebot: noindex\r\nX-Robots-Tag: noindex\r\n",
                        r#"<!doctype html><html><head><title>Header evidence</title><meta name="robots" content="nofollow"></head><body><p>ok</p></body></html>"#.to_string(),
                    ),
                    "/cap" => {
                        let metas: String = (0..indexability::MAX_EVIDENCE_ITEMS)
                            .map(|_| r#"<meta name="robots" content="index">"#)
                            .collect();
                        (
                            "X-Robots-Tag: noindex\r\n",
                            format!(
                                "<!doctype html><html><head><title>Cap evidence</title>{metas}</head><body><p>ok</p></body></html>"
                            ),
                        )
                    }
                    "/big" => {
                        let mut body = String::from(
                            "<!doctype html><html><head><title>Big body</title></head><body>",
                        );
                        body.push_str(&"x".repeat(MAX_BODY_BYTES as usize));
                        body.push_str("</body></html>");
                        ("", body)
                    }
                    "/partial" => (
                        "X-Robots-Tag: noindex\r\n",
                        "<!doctype html><html><head><title>Partial page title</title></head>"
                            .to_string(),
                    ),
                    _ => ("", String::new()),
                };
                let content_length = if path == "/partial" {
                    body.len() + 64
                } else {
                    body.len()
                };
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\n{extra}Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    content_length
                );
                let _ = sock.write_all(resp.as_bytes());
            }
        });

        let headers = fetch(agent(), &format!("http://{addr}/headers"));
        assert_eq!(headers.read, ReadState::Complete);
        assert_eq!(headers.header_directives.len(), 2);
        assert!(
            headers
                .header_directives
                .iter()
                .all(|directive| directive.noindex)
        );
        assert_eq!(
            headers.header_directives[0].agent.as_deref(),
            Some("googlebot")
        );
        assert_eq!(headers.header_directives[1].agent, None);
        let parsed = parse_html(&headers.body);
        let mut directives = parsed.robots_directives.clone();
        directives.extend(headers.header_directives.clone());
        let assessment = indexability::assess(
            &format!("http://{addr}/headers"),
            headers.status,
            &headers.content_type,
            "",
            "",
            PageEvidence {
                directives,
                ..PageEvidence::default()
            },
            indexability::CaptureInfo::default(),
        );
        assert_eq!(assessment.label, indexability::Label::Noindex);
        assert!(
            assessment
                .evidence
                .directives
                .iter()
                .any(|directive| directive.nofollow && directive.agent.is_none())
        );

        let big = fetch(agent(), &format!("http://{addr}/big"));
        assert_eq!(big.read, ReadState::Truncated);
        assert_eq!(big.body.len(), MAX_BODY_BYTES as usize);
        let assessment = indexability::assess(
            &format!("http://{addr}/big"),
            big.status,
            &big.content_type,
            "",
            "",
            PageEvidence {
                read: big.read,
                ..PageEvidence::default()
            },
            indexability::CaptureInfo::default(),
        );
        assert_eq!(assessment.label, indexability::Label::NotAssessed);
        assert!(assessment.reason_text().contains("truncated"));

        // The engine appends header directives after every meta tag. A noindex header that
        // lands just past the retained cap must still win the assessment.
        let cap = fetch(agent(), &format!("http://{addr}/cap"));
        let parsed = parse_html(&cap.body);
        assert_eq!(
            parsed.robots_directives.len(),
            indexability::MAX_EVIDENCE_ITEMS
        );
        let mut directives = parsed.robots_directives.clone();
        directives.extend(cap.header_directives.clone());
        let assessment = indexability::assess(
            &format!("http://{addr}/cap"),
            cap.status,
            &cap.content_type,
            "",
            "",
            PageEvidence {
                directives,
                truncated: cap.header_truncated,
                omitted: cap.header_omitted,
                ..PageEvidence::default()
            },
            indexability::CaptureInfo::default(),
        );
        assert_eq!(assessment.label, indexability::Label::Noindex);
        assert!(assessment.has_noindex());
        assert!(assessment.has_confirmed_issue());
        assert!(assessment.evidence.truncated);
        assert!(assessment.evidence.omitted.applicable_noindex);
        assert!(
            assessment
                .evidence_text()
                .contains("among directives not retained")
        );

        let partial = fetch(agent(), &format!("http://{addr}/partial"));
        assert_eq!(partial.status, 200);
        assert_eq!(partial.read, ReadState::Failed);
        assert!(partial.body.contains("Partial page title"));
        let parsed = parse_html(&partial.body);
        let assessment = indexability::assess(
            &format!("http://{addr}/partial"),
            partial.status,
            &partial.content_type,
            "",
            &partial.error,
            PageEvidence {
                directives: partial.header_directives.clone(),
                read: partial.read,
                truncated: partial.header_truncated,
                omitted: partial.header_omitted,
                ..PageEvidence::default()
            },
            indexability::CaptureInfo::default(),
        );
        assert_eq!(assessment.label, indexability::Label::FetchFailed);
        assert!(assessment.has_noindex());
        assert!(
            assessment
                .findings
                .iter()
                .any(|finding| finding.code == indexability::FindingCode::Noindex)
        );
        let mut incomplete_page = sample_pages().remove(0);
        incomplete_page.status = partial.status;
        incomplete_page.content_type = partial.content_type;
        incomplete_page.title = parsed.title;
        incomplete_page.error = partial.error;
        incomplete_page.indexability = assessment;
        assert!(!auditable(&incomplete_page));
        assert!(title_issue(&incomplete_page, &Audit::default()).is_empty());
    }

    fn sitemap_xml(locs: &[&str]) -> sitemap::FetchedBytes {
        let urls: String = locs
            .iter()
            .map(|loc| format!("<url><loc>{loc}</loc></url>"))
            .collect();
        sitemap::FetchedBytes {
            status: 200,
            content_type: "application/xml".into(),
            body: format!(
                r#"<?xml version="1.0"?><urlset xmlns="http://www.sitemaps.org/schemas/sitemap/0.9">{urls}</urlset>"#
            )
            .into_bytes(),
            ..sitemap::FetchedBytes::default()
        }
    }

    fn missing_sitemap(status: u16) -> sitemap::FetchedBytes {
        sitemap::FetchedBytes {
            status,
            ..sitemap::FetchedBytes::default()
        }
    }

    #[test]
    fn sitemap_urls_are_fetched_once_alongside_the_link_crawl() {
        let fetch = |url: &str| match url {
            "https://example.com/robots.txt" => Fetched {
                status: 404,
                ..Fetched::default()
            },
            "https://example.com/" => {
                html_fetch(200, "<title>Home title that is long enough</title>")
            }
            "https://example.com/only" => {
                html_fetch(200, "<title>Sitemap only title that is long enough</title>")
            }
            "https://example.com/shared" => {
                html_fetch(200, "<title>Shared title that is long enough</title>")
            }
            other => Fetched {
                error: format!("unexpected {other}"),
                ..Fetched::default()
            },
        };
        let fetch_sitemap = |url: &str| match url {
            "https://example.com/sitemap.xml" => sitemap_xml(&[
                "https://example.com/only",
                "https://example.com/shared",
                "https://example.com/",
            ]),
            _ => missing_sitemap(404),
        };
        let result = crawl_with_options(
            "https://example.com/",
            Limits {
                max_pages: 10,
                max_depth: 0,
            },
            CrawlOptions {
                sitemaps: true,
                ..CrawlOptions::default()
            },
            fetch,
            fetch_sitemap,
            None,
            |_| {},
        );
        let urls: Vec<_> = result.pages.iter().map(|page| page.url.as_str()).collect();
        for expected in [
            "https://example.com/",
            "https://example.com/only",
            "https://example.com/shared",
        ] {
            assert_eq!(
                urls.iter().filter(|url| **url == expected).count(),
                1,
                "{urls:?}"
            );
        }
        assert_eq!(result.sitemap.urls.len(), 3);
        assert!(
            result
                .sitemap
                .urls
                .iter()
                .all(|entry| entry.state == sitemap::UrlState::Checked),
            "{:?}",
            result.sitemap.urls
        );
        assert_eq!(result.sitemap.summary().checked, 3);
        assert!(
            result
                .sitemap
                .files
                .iter()
                .any(|file| file.origin == sitemap::SitemapOrigin::Guessed)
        );
    }

    #[test]
    fn robots_declarations_supply_sitemaps_and_block_listed_urls() {
        let requested = Mutex::new(Vec::new());
        let fetch = |url: &str| {
            requested.lock().unwrap().push(url.to_string());
            match url {
                "https://example.com/robots.txt" => Fetched {
                    status: 200,
                    content_type: "text/plain".into(),
                    body:
                        "User-agent: *\nDisallow: /private\nSitemap: https://example.com/map.xml\n"
                            .into(),
                    ..Fetched::default()
                },
                "https://example.com/" => {
                    html_fetch(200, "<title>Home title that is long enough</title>")
                }
                "https://example.com/a" => {
                    html_fetch(200, "<title>Allowed title that is long enough</title>")
                }
                other => Fetched {
                    error: format!("unexpected {other}"),
                    ..Fetched::default()
                },
            }
        };
        let fetch_sitemap = |url: &str| match url {
            "https://example.com/map.xml" => {
                sitemap_xml(&["https://example.com/a", "https://example.com/private/b"])
            }
            other => panic!("unexpected sitemap fetch: {other}"),
        };
        let result = crawl_with_options(
            "https://example.com/",
            Limits {
                max_pages: 10,
                max_depth: 0,
            },
            CrawlOptions {
                sitemaps: true,
                ..CrawlOptions::default()
            },
            fetch,
            fetch_sitemap,
            None,
            |_| {},
        );
        assert_eq!(result.sitemap.files.len(), 1);
        assert_eq!(
            result.sitemap.files[0].origin,
            sitemap::SitemapOrigin::Robots
        );
        let blocked = result.sitemap.url("https://example.com/private/b").unwrap();
        assert_eq!(blocked.state, sitemap::UrlState::Blocked);
        let requested = requested.into_inner().unwrap();
        assert!(
            !requested
                .iter()
                .any(|url| url.contains("/private/b") || url.ends_with("/sitemap.xml")),
            "{requested:?}"
        );
    }

    #[test]
    fn the_combined_page_cap_marks_unvisited_sitemap_urls_not_checked() {
        let fetch = |url: &str| match url {
            "https://example.com/robots.txt" => Fetched {
                status: 404,
                ..Fetched::default()
            },
            _ => html_fetch(200, "<title>A page title that is comfortably long</title>"),
        };
        let fetch_sitemap = |url: &str| match url {
            "https://example.com/sitemap.xml" => sitemap_xml(&[
                "https://example.com/a",
                "https://example.com/b",
                "https://example.com/c",
            ]),
            _ => missing_sitemap(404),
        };
        let result = crawl_with_options(
            "https://example.com/",
            Limits {
                max_pages: 2,
                max_depth: 0,
            },
            CrawlOptions {
                sitemaps: true,
                ..CrawlOptions::default()
            },
            fetch,
            fetch_sitemap,
            None,
            |_| {},
        );
        assert_eq!(result.pages.len(), 2);
        assert!(result.message.contains("stopped"), "{}", result.message);
        let summary = result.sitemap.summary();
        assert!(summary.not_checked >= 1, "{summary:?}");
        assert!(
            result
                .sitemap
                .urls
                .iter()
                .filter(|entry| entry.state == sitemap::UrlState::NotChecked)
                .all(|entry| entry.issue == "Page limit"),
            "{:?}",
            result.sitemap.urls
        );
    }

    #[test]
    fn gzip_sitemaps_are_read_and_malformed_ones_do_not_stop_the_crawl() {
        let fetch = |url: &str| match url {
            "https://example.com/robots.txt" => Fetched {
                status: 404,
                ..Fetched::default()
            },
            _ => html_fetch(200, "<title>A page title that is comfortably long</title>"),
        };
        let gzipped = {
            use std::io::Write;
            let body = br#"<?xml version="1.0"?><urlset xmlns="http://www.sitemaps.org/schemas/sitemap/0.9"><url><loc>https://example.com/zipped</loc></url></urlset>"#;
            let mut encoder =
                flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
            encoder.write_all(body).unwrap();
            encoder.finish().unwrap()
        };
        let fetch_sitemap = move |url: &str| match url {
            "https://example.com/sitemap.xml" => sitemap::FetchedBytes {
                status: 200,
                content_type: "application/gzip".into(),
                body: gzipped.clone(),
                ..sitemap::FetchedBytes::default()
            },
            _ => missing_sitemap(404),
        };
        let result = crawl_with_options(
            "https://example.com/",
            Limits {
                max_pages: 10,
                max_depth: 0,
            },
            CrawlOptions {
                sitemaps: true,
                ..CrawlOptions::default()
            },
            fetch,
            fetch_sitemap,
            None,
            |_| {},
        );
        assert_eq!(result.sitemap.files[0].state, sitemap::FileState::Ok);
        assert!(
            result
                .pages
                .iter()
                .any(|page| page.url == "https://example.com/zipped")
        );

        let broken = |url: &str| match url {
            "https://example.com/sitemap.xml" => sitemap::FetchedBytes {
                status: 200,
                body: b"<urlset><url>".to_vec(),
                ..sitemap::FetchedBytes::default()
            },
            _ => missing_sitemap(404),
        };
        let result = crawl_with_options(
            "https://example.com/",
            Limits {
                max_pages: 10,
                max_depth: 0,
            },
            CrawlOptions {
                sitemaps: true,
                ..CrawlOptions::default()
            },
            fetch,
            broken,
            None,
            |_| {},
        );
        assert_eq!(result.pages.len(), 1);
        assert_eq!(result.sitemap.files[0].state, sitemap::FileState::Error);
        assert!(result.sitemap.partial.is_some());
    }

    #[test]
    fn sitemap_entries_carry_the_pages_own_findings() {
        let fetch = |url: &str| match url {
            "https://example.com/robots.txt" => Fetched {
                status: 404,
                ..Fetched::default()
            },
            "https://example.com/" => {
                html_fetch(200, "<title>Home title that is long enough</title>")
            }
            "https://example.com/gone" => Fetched {
                status: 404,
                content_type: "text/html".into(),
                body: "missing".into(),
                ..Fetched::default()
            },
            "https://example.com/noindex" => html_fetch(
                200,
                r#"<title>Noindex page title that is long enough</title><meta name="robots" content="noindex">"#,
            ),
            "https://example.com/canonical" => html_fetch(
                200,
                r#"<title>Canonical page title that is long enough</title><link rel="canonical" href="/elsewhere">"#,
            ),
            other => Fetched {
                error: format!("unexpected {other}"),
                ..Fetched::default()
            },
        };
        let fetch_sitemap = |url: &str| match url {
            "https://example.com/sitemap.xml" => sitemap_xml(&[
                "https://example.com/gone",
                "https://example.com/noindex",
                "https://example.com/canonical",
            ]),
            _ => missing_sitemap(404),
        };
        let result = crawl_with_options(
            "https://example.com/",
            Limits {
                max_pages: 10,
                max_depth: 0,
            },
            CrawlOptions {
                sitemaps: true,
                ..CrawlOptions::default()
            },
            fetch,
            fetch_sitemap,
            None,
            |_| {},
        );
        let entry = |url: &str| result.sitemap.url(url).unwrap();
        assert_eq!(entry("https://example.com/gone").status, 404);
        assert!(entry("https://example.com/gone").issue.contains("404"));
        assert!(
            entry("https://example.com/noindex")
                .issue
                .contains("Meta robots: noindex")
        );
        assert!(
            entry("https://example.com/canonical")
                .issue
                .contains("Canonical points to /elsewhere")
        );
        assert_eq!(
            entry("https://example.com/noindex").assessment.label,
            crate::indexability::Label::Noindex
        );
        assert_eq!(
            entry("https://example.com/canonical").assessment.label,
            crate::indexability::Label::CanonicalElsewhere
        );
        for page in &result.pages {
            if let Some(entry) = result.sitemap.url(&page.url) {
                assert_eq!(
                    *entry.assessment, page.indexability,
                    "sitemap and page assessment disagree for {}",
                    page.url
                );
                assert_eq!(
                    entry.issue,
                    page.indexability.reason_text(),
                    "sitemap reason disagrees for {}",
                    page.url
                );
            }
        }
    }

    #[test]
    fn zero_page_limit_skips_all_work_even_with_sitemaps() {
        let fetch = |_: &str| panic!("page fetch with a zero budget");
        let fetch_sitemap = |_: &str| panic!("sitemap fetch with a zero budget");
        let cancel = AtomicBool::new(false);
        let result = crawl_with_options(
            "https://example.com/",
            Limits {
                max_pages: 0,
                max_depth: 2,
            },
            CrawlOptions {
                sitemaps: true,
                ..CrawlOptions::default()
            },
            fetch,
            fetch_sitemap,
            Some(&cancel),
            |_| {},
        );
        assert!(result.pages.is_empty());
        assert!(result.sitemap.files.is_empty());
        assert!(result.message.contains("0 pages"));
    }

    #[test]
    fn stopping_before_discovery_finishes_marks_the_sitemap_report_partial() {
        let cancel = AtomicBool::new(true);
        let fetch = |url: &str| match url {
            "https://example.com/robots.txt" => Fetched {
                status: 404,
                ..Fetched::default()
            },
            _ => panic!("page fetch after cancellation"),
        };
        let fetch_sitemap = |_: &str| panic!("sitemap fetch after cancellation");
        let result = crawl_with_options(
            "https://example.com/",
            Limits {
                max_pages: 4,
                max_depth: 0,
            },
            CrawlOptions {
                sitemaps: true,
                ..CrawlOptions::default()
            },
            fetch,
            fetch_sitemap,
            Some(&cancel),
            |_| {},
        );
        assert!(result.message.starts_with("Stopped"));
        assert!(result.sitemap.discovery_done);
        assert_eq!(result.sitemap.partial.as_deref(), Some("Stopped"));
        assert!(result.sitemap.files.is_empty());
    }

    #[test]
    fn turning_sitemaps_off_keeps_the_crawl_links_only() {
        let requested = Mutex::new(Vec::new());
        let fetch = |url: &str| {
            requested.lock().unwrap().push(url.to_string());
            match url {
                "https://example.com/robots.txt" => Fetched {
                    status: 404,
                    ..Fetched::default()
                },
                _ => html_fetch(200, "<title>A page title that is comfortably long</title>"),
            }
        };
        let fetch_sitemap = |_: &str| panic!("sitemap fetch while disabled");
        let result = crawl_with_options(
            "https://example.com/",
            Limits {
                max_pages: 4,
                max_depth: 0,
            },
            CrawlOptions::default(),
            fetch,
            fetch_sitemap,
            None,
            |_| {},
        );
        assert_eq!(result.pages.len(), 1);
        assert!(result.sitemap.files.is_empty());
        assert!(result.sitemap.urls.is_empty());
        assert!(result.sitemap.discovery_done);
        let requested = requested.into_inner().unwrap();
        assert!(
            !requested.iter().any(|url| url.ends_with("/sitemap.xml")),
            "{requested:?}"
        );
    }

    #[test]
    fn html_parser_detects_client_rendered_js_app_shells() {
        let spa = parse_html(
            "<!doctype html><html><head><title>App</title><script type=\"module\" src=\"/assets/index.js\"></script></head><body><div id=\"root\"></div><noscript>Enable JavaScript to run this app.</noscript></body></html>",
        );
        assert!(spa.js_app_shell, "empty SPA root with script is detected");

        let normal = parse_html(
            "<!doctype html><html><head><title>Guide</title><script src=\"/analytics.js\"></script></head><body><main><h1>Calm Toad Guide</h1><p>This server rendered page already has plenty of real prose content so a normal marketing site or blog post with an analytics script is never misclassified as an empty client rendered single page application shell.</p></main></body></html>",
        );
        assert!(
            !normal.js_app_shell,
            "server-rendered HTML with real copy is not flagged"
        );
    }

    #[test]
    fn html_parser_extracts_open_graph_tags() {
        let parsed = parse_html(
            "<!doctype html><html lang=\"en-US\"><head><meta property=\"og:title\" content=\"Calm Toad\"><meta property=\"og:description\" content=\"Fast SEO spider\"><meta property=\"og:image\" content=\"https://calmtoad.com/og.png\"><link rel=\"alternate\" hreflang=\"en-US\" href=\"https://calmtoad.com/\"><link rel=\"alternate\" hreflang=\"x-default\" href=\"https://calmtoad.com/\"></head><body><p>Hello</p></body></html>",
        );
        assert_eq!(parsed.html_lang, "en-US");
        assert_eq!(parsed.og_title, "Calm Toad");
        assert_eq!(parsed.og_description, "Fast SEO spider");
        assert_eq!(parsed.og_image, "https://calmtoad.com/og.png");
        assert_eq!(parsed.hreflangs.len(), 2);
        assert_eq!(parsed.hreflangs[0].lang, "en-US");
        assert_eq!(parsed.hreflangs[1].lang, "x-default");
        assert!(is_valid_og_image_url("https://calmtoad.com/og.png"));
        assert!(!is_valid_og_image_url("/og.png"));
        assert!(is_valid_hreflang("en-US"));
        assert!(is_valid_hreflang("x-default"));
        assert!(!is_valid_hreflang("english"));
        assert!(!parsed.has_viewport);
        assert_eq!(parsed.insecure_assets, 0);

        let mobile_mixed = parse_html(
            "<!doctype html><html><head><meta name=\"viewport\" content=\"width=device-width, initial-scale=1\"><link rel=\"stylesheet\" href=\"http://cdn.example.com/a.css\"></head><body><img src=\"http://cdn.example.com/x.png\" alt=\"x\"></body></html>",
        );
        assert!(mobile_mixed.has_viewport);
        assert_eq!(mobile_mixed.insecure_assets, 2);
    }

    #[test]
    fn resume_crawl_skips_seen_urls_and_fetches_frontier() {
        let requested = Mutex::new(Vec::new());
        let fetch = |url: &str| {
            requested.lock().unwrap().push(url.to_string());
            match url {
                "https://example.com/robots.txt" => Fetched {
                    status: 404,
                    ..Fetched::default()
                },
                _ => html_fetch(200, "<title>Resumed page</title>"),
            }
        };
        let result = crawl_with_options(
            "https://example.com/",
            Limits {
                max_pages: 5,
                max_depth: 2,
            },
            CrawlOptions {
                resume_seen: vec!["https://example.com/".into()],
                resume_frontier: vec![
                    ("https://example.com/".into(), 0),
                    ("https://example.com/about".into(), 1),
                    ("https://example.com/pricing".into(), 1),
                ],
                ..CrawlOptions::default()
            },
            fetch,
            |_| sitemap::FetchedBytes::default(),
            None,
            |_| {},
        );
        let urls: Vec<&str> = result.pages.iter().map(|p| p.url.as_str()).collect();
        assert_eq!(urls.len(), 2);
        assert!(urls.contains(&"https://example.com/about"));
        assert!(urls.contains(&"https://example.com/pricing"));
        let requested = requested.into_inner().unwrap();
        assert!(
            !requested.iter().any(|u| u == "https://example.com/"),
            "already-seen homepage must not be re-fetched: {requested:?}"
        );
    }
}
