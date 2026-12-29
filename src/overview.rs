//! The Overview's cached facts and its ranked review.
//!
//! Everything here is computed by [`build`] from the retained crawl, only when the throttled
//! count refresh runs. The view reads the model; it never rescans pages per frame.

use super::*;

/// Cached counts for the default Overview. Group counts overlap by design and are never summed
/// into a unique-page claim.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct OverviewCounts {
    pub pages: usize,
    pub response: usize,
    pub indexability: usize,
    pub titles: usize,
    pub descriptions: usize,
    pub headings: usize,
    pub images: usize,
    pub links: usize,
    pub incomplete: usize,
    pub sitemap_incomplete: usize,
    pub sitemap_file_findings: usize,
    pub link_findings: usize,
    pub link_incomplete: usize,
    pub content_same_urls: usize,
    pub content_similar_urls: usize,
    pub structured_urls: usize,
    pub structured_incomplete: usize,
    pub accessibility_urls: usize,
    pub accessibility_review_urls: usize,
    pub accessibility_incomplete: usize,

    // Eligible populations and observed subtypes, so the review can state a truthful
    // denominator and name what is actually wrong.
    pub response_eligible: usize,
    pub indexing_eligible: usize,
    pub titles_eligible: usize,
    pub descriptions_eligible: usize,
    pub headings_eligible: usize,
    pub images_eligible: usize,
    pub links_eligible: usize,
    pub content_partial: usize,
    pub indexability_partial: usize,
    pub response_homepage: usize,
    pub response_server: usize,
    pub response_client: usize,
    /// Pages whose server answered 429 (rate limited). These are a coverage gap, not site errors.
    pub response_rate_limited: usize,
    pub response_fetch: usize,
    pub response_redirect: usize,
    pub title_missing: usize,
    pub title_duplicate: usize,
    pub title_too_long: usize,
    pub title_too_short: usize,
    pub description_missing: usize,
    pub description_duplicate: usize,
    pub description_too_long: usize,
    pub description_too_short: usize,
    pub heading_missing: usize,
    pub heading_multiple: usize,
    pub heading_duplicate: usize,
    pub images_missing_alt_total: usize,
    pub noindex: usize,
    pub canonical_elsewhere: usize,
    pub canonical_review: usize,
    pub sitemap_total: usize,
    pub sitemap_checked: usize,
    pub sitemap_not_reached: usize,
    pub sitemap_blocked: usize,
    pub sitemap_skipped: usize,
    pub sitemap_checked_incomplete: usize,
    pub sitemap_url_findings: usize,
    pub sitemap_file_total: usize,
    pub structured_eligible: usize,
    pub accessibility_eligible: usize,
    pub content_exact_eligible: usize,
    pub content_near_eligible: usize,
    pub ai_snippet_eligible: usize,
    pub ai_snippet_partial: usize,
    pub ai_snippet_blocked: usize,
    pub ai_copilot_limited: usize,
    pub ai_directive_pages: usize,
    pub ai_injection_eligible: usize,
    pub ai_injection_partial: usize,
    pub ai_injection_pages: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum OverviewGroup {
    Response,
    Indexability,
    Titles,
    Descriptions,
    Headings,
    Images,
    Links,
}

impl OverviewGroup {
    pub(super) fn key(self) -> &'static str {
        match self {
            Self::Response => "overview-response",
            Self::Indexability => "overview-indexability",
            Self::Titles => "overview-titles",
            Self::Descriptions => "overview-descriptions",
            Self::Headings => "overview-headings",
            Self::Images => "overview-images",
            Self::Links => "overview-links",
        }
    }

    pub(super) fn label(self) -> &'static str {
        match self {
            Self::Response => "Response and fetch",
            Self::Indexability => "Indexing and canonical",
            Self::Titles => "Titles",
            Self::Descriptions => "Meta descriptions",
            Self::Headings => "H1",
            Self::Images => "Image alt",
            Self::Links => "Broken links",
        }
    }

    pub(super) fn help(self) -> &'static str {
        match self {
            Self::Response => "HTTP errors, redirects, and pages that could not be fetched",
            Self::Indexability => "Noindex and canonical findings, with capture gaps kept separate",
            Self::Titles => "Missing, long, short, or duplicate page titles",
            Self::Descriptions => "Missing, long, short, or duplicate meta descriptions",
            Self::Headings => "Missing, multiple, or duplicate H1 headings",
            Self::Images => "Images without alternative text on completed captures",
            Self::Links => "Same-host links whose target failed in this crawl",
        }
    }

    pub(super) fn target(self) -> (Tab, CheckFilter) {
        match self {
            Self::Response => (Tab::Response, CheckFilter::Findings),
            Self::Indexability => (Tab::Internal, CheckFilter::Findings),
            Self::Titles => (Tab::Titles, CheckFilter::Findings),
            Self::Descriptions => (Tab::Meta, CheckFilter::Findings),
            Self::Headings => (Tab::H1, CheckFilter::Findings),
            Self::Images => (Tab::Images, CheckFilter::Findings),
            Self::Links => (Tab::Links, CheckFilter::Findings),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Unit {
    Pages,
    Files,
    Urls,
    Occurrences,
    Bots,
}

impl Unit {
    pub(super) fn label(self, count: usize) -> &'static str {
        match (self, count == 1) {
            (Self::Pages, true) => "page",
            (Self::Pages, false) => "pages",
            (Self::Files, true) => "file",
            (Self::Files, false) => "files",
            (Self::Urls, true) => "URL",
            (Self::Urls, false) => "URLs",
            (Self::Occurrences, true) => "occurrence",
            (Self::Occurrences, false) => "occurrences",
            (Self::Bots, true) => "bot",
            (Self::Bots, false) => "bots",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum CheckStatus {
    Findings,
    Clean,
    Partial,
    NotRun,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Signal {
    Red,
    Amber,
    Muted,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum ReviewKind {
    HomepageError,
    ServerError,
    FetchFailure,
    ClientError,
    SitemapFile,
    Noindex,
    Accessibility,
    AiSearchBotsBlocked,
    CanonicalTargetBroken,
    CanonicalElsewhere,
    CanonicalReview,
    MissingTitle,
    RedirectChain,
    DuplicateTitle,
    MissingMeta,
    DuplicateMeta,
    MixedContent,
    BrokenLinks,
    ThinRawHtmlForAi,
    MissingH1,
    MultipleH1,
    DuplicateH1,
    Structured,
    ContentSame,
    ContentSimilar,
    OrphanPage,
    LinkFinding,
    MissingFromSitemap,
    SitemapLastmodHygiene,
    MissingViewport,
    InvalidHreflang,
    TitleTooLong,
    TitleTooShort,
    LlmsTxt,
    MetaTooLong,
    MetaTooShort,
    MissingAlt,
    MissingOpenGraph,
    InvalidOpenGraphImage,
    MissingHtmlLang,
    Redirect,
    DeepPage,
    AiTrainingBotsBlocked,
    AiHiddenPromptInjection,
    AiSnippetBlocked,
    AiCopilotLimited,
    AiUserFetchBotsBlocked,
}

impl ReviewKind {
    /// Deterministic impact order. Homepage errors rank first, then other server/fetch/client
    /// failures, sitemap file errors, indexing blocks and accessibility violations; title/meta
    /// findings and lower-confidence advisories fill the remaining slots. Ties break by
    /// affected count, then kind, then title, never by page order.
    pub(super) fn priority(self) -> u8 {
        match self {
            Self::HomepageError => 100,
            Self::ServerError => 95,
            Self::FetchFailure => 93,
            Self::ClientError => 90,
            Self::SitemapFile => 85,
            Self::Noindex => 80,
            Self::Accessibility => 75,
            Self::AiSearchBotsBlocked => 72,
            Self::CanonicalTargetBroken => 74,
            Self::CanonicalElsewhere => 70,
            Self::CanonicalReview => 68,
            Self::MissingTitle => 65,
            Self::RedirectChain => 62,
            Self::DuplicateTitle => 60,
            Self::MissingMeta => 55,
            Self::DuplicateMeta => 50,
            Self::MixedContent => 48,
            Self::BrokenLinks => 45,
            Self::ThinRawHtmlForAi => 43,
            Self::MissingH1 => 42,
            Self::MultipleH1 => 40,
            Self::DuplicateH1 => 38,
            Self::Structured => 35,
            Self::ContentSame => 33,
            Self::ContentSimilar => 32,
            Self::OrphanPage => 31,
            Self::LinkFinding => 30,
            Self::MissingFromSitemap => 29,
            Self::SitemapLastmodHygiene => 28,
            Self::MissingViewport => 27,
            Self::InvalidHreflang => 26,
            Self::TitleTooLong => 25,
            Self::TitleTooShort => 24,
            Self::LlmsTxt => 23,
            Self::MetaTooLong => 22,
            Self::MetaTooShort => 21,
            Self::MissingAlt => 20,
            Self::MissingOpenGraph => 19,
            Self::InvalidOpenGraphImage => 19,
            Self::MissingHtmlLang => 19,
            Self::Redirect => 18,
            Self::DeepPage => 17,
            Self::AiTrainingBotsBlocked => 16,
            Self::AiHiddenPromptInjection => 41,
            Self::AiSnippetBlocked => 39,
            Self::AiCopilotLimited => 22,
            Self::AiUserFetchBotsBlocked => 15,
        }
    }

    fn order(self) -> u8 {
        self as u8
    }

    pub(super) fn signal(self) -> Signal {
        match self {
            Self::HomepageError
            | Self::ServerError
            | Self::FetchFailure
            | Self::ClientError
            | Self::Noindex
            | Self::Accessibility => Signal::Red,
            Self::SitemapFile
            | Self::AiSearchBotsBlocked
            | Self::CanonicalTargetBroken
            | Self::CanonicalElsewhere
            | Self::CanonicalReview
            | Self::MissingTitle
            | Self::RedirectChain
            | Self::DuplicateTitle
            | Self::MissingMeta
            | Self::DuplicateMeta
            | Self::MixedContent
            | Self::BrokenLinks
            | Self::ThinRawHtmlForAi
            | Self::MissingH1
            | Self::MultipleH1
            | Self::DuplicateH1
            | Self::Structured
            | Self::ContentSame
            | Self::ContentSimilar
            | Self::OrphanPage
            | Self::LinkFinding
            | Self::MissingFromSitemap
            | Self::SitemapLastmodHygiene
            | Self::MissingViewport
            | Self::InvalidHreflang
            | Self::TitleTooLong
            | Self::TitleTooShort
            | Self::LlmsTxt
            | Self::MetaTooLong
            | Self::MetaTooShort
            | Self::MissingAlt
            | Self::MissingOpenGraph
            | Self::InvalidOpenGraphImage
            | Self::MissingHtmlLang
            | Self::Redirect
            | Self::DeepPage
            | Self::AiHiddenPromptInjection
            | Self::AiSnippetBlocked
            | Self::AiCopilotLimited => Signal::Amber,
            Self::AiTrainingBotsBlocked | Self::AiUserFetchBotsBlocked => Signal::Muted,
        }
    }
}

/// Plain-language severity groups for the Issues view, derived from the existing signal and
/// priority. It is a grouping, not a score.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum IssueTier {
    FixFirst,
    FixNext,
    Polish,
}

impl IssueTier {
    pub(super) const ALL: [IssueTier; 3] = [Self::FixFirst, Self::FixNext, Self::Polish];

    pub(super) fn label(self) -> &'static str {
        match self {
            Self::FixFirst => "Fix first",
            Self::FixNext => "Fix next",
            Self::Polish => "Polish",
        }
    }

    pub(super) fn help(self) -> &'static str {
        match self {
            Self::FixFirst => {
                "Errors and indexing blocks that stop pages from being reached or listed"
            }
            Self::FixNext => "Missing or repeated on-page signals and broken paths",
            Self::Polish => "Length advisories, alt text and redirect hops",
        }
    }
}

impl ReviewKind {
    pub(super) fn tier(self) -> IssueTier {
        match self.signal() {
            Signal::Red => IssueTier::FixFirst,
            _ if self.priority() >= 30 => IssueTier::FixNext,
            _ => IssueTier::Polish,
        }
    }

    /// Concrete next steps. They describe what to change in the page or server, never a promise
    /// about how a search engine will respond.
    pub(super) fn fix(self) -> &'static [&'static str] {
        match self {
            Self::HomepageError => &[
                "Load the homepage in a browser and check the server or application log for the error.",
                "Fix the cause so the homepage answers with 200 OK.",
                "If the homepage moved on purpose, send a 301 redirect to its new address.",
            ],
            Self::ServerError => &[
                "Open an affected URL and check the server or application log at that time.",
                "5xx errors usually come from crashes, timeouts or misconfiguration in the app or host.",
                "Crawl again after the fix to confirm each page answers with 200 OK.",
            ],
            Self::FetchFailure => &[
                "Check that the site is reachable and is not blocking the crawler (firewall, bot protection or rate limits).",
                "If pages are slow, raise server timeouts or reduce the work done per request.",
                "Crawl again to confirm the pages respond.",
            ],
            Self::ClientError => &[
                "Restore the page, or 301-redirect the URL to the page that replaced it.",
                "Update the internal links that point at it; the Links view lists each page's outbound links.",
                "If the URL should not exist, remove every link to it.",
            ],
            Self::SitemapFile => &[
                "Open the sitemap file and confirm it answers with 200 OK.",
                "Validate the XML: it should use the sitemaps.org namespace and list absolute URLs on this host.",
                "Keep each file under 50,000 URLs and 50 MB uncompressed.",
            ],
            Self::Noindex => &[
                "If these pages should appear in search, remove noindex from the robots meta tag and the X-Robots-Tag header.",
                "Check CMS, SEO plugin and staging settings, which often add noindex site-wide.",
                "If hiding them is intentional, leave them, and consider removing them from your sitemap.",
            ],
            Self::Accessibility => &[
                "Open the Accessibility view to see each failing rule, the element selector and its HTML.",
                "Fix the markup the rule names: labels, accessible names, contrast or ARIA attributes.",
                "Crawl again in Browser mode with accessibility checks on to confirm.",
            ],
            Self::CanonicalElsewhere => &[
                "Confirm each page really should defer to the URL in its canonical tag.",
                "If the page should rank on its own, point its canonical at its own URL.",
                "If it is a true duplicate, consider redirecting it to the canonical URL.",
            ],
            Self::CanonicalReview => &[
                "Keep exactly one rel=canonical per page, with an absolute and valid URL.",
                "Remove duplicate or conflicting tags, including ones added by plugins, headers or scripts.",
            ],
            Self::MissingTitle => &[
                "Add a <title> inside <head> that names the page's topic.",
                "Aim for 30–60 characters, with the most specific words first.",
            ],
            Self::DuplicateTitle => &[
                "Give each page a title that says what is different about it.",
                "If a template sets one title everywhere, have it use the page's own name or heading.",
            ],
            Self::MissingMeta => &[
                "Add <meta name=\"description\" content=\"…\"> inside <head>.",
                "Write a 70–160 character summary that would make someone choose this page.",
            ],
            Self::DuplicateMeta => &[
                "Write a distinct description for each page.",
                "If a template fills in one default, generate it from each page's own content or leave it out.",
            ],
            Self::BrokenLinks => &[
                "Open an affected page and check its outbound links for targets that failed.",
                "Point each broken link at a working URL, or remove it.",
            ],
            Self::MissingH1 => {
                &["Add one <h1> that states the page's main topic, usually its visible heading."]
            }
            Self::MultipleH1 => &[
                "Keep one <h1> for the page's main heading.",
                "Change the others to <h2>–<h6>. Logos, navigation and footers often use <h1> by mistake.",
            ],
            Self::DuplicateH1 => &[
                "Make each page's H1 describe that page specifically.",
                "If a template repeats one heading, use the page's own title there instead.",
            ],
            Self::Structured => &[
                "Open the JSON-LD view to see the parse error or duplicate key and the exact block.",
                "Fix the script contents, then check the block with a JSON-LD validator.",
            ],
            Self::ContentSame => &[
                "Decide which URL should rank for this content.",
                "Merge or rewrite the others, redirect them, or point their canonical at the preferred URL.",
            ],
            Self::ContentSimilar => &[
                "Give each page content that is clearly its own.",
                "Or combine them into one page and redirect the rest to it.",
            ],
            Self::LinkFinding => &[
                "Open Link evidence to see which destinations failed and where they are linked from.",
                "Update or remove those links.",
            ],
            Self::TitleTooLong => &[
                "Shorten titles to about 60 characters.",
                "Put the distinctive words first, and trim long site-name or keyword suffixes.",
            ],
            Self::TitleTooShort => &[
                "Expand titles toward 30–60 characters with the page's topic and a useful qualifier.",
            ],
            Self::MetaTooLong => {
                &["Trim descriptions to about 160 characters, with the key message first."]
            }
            Self::MetaTooShort => &[
                "Expand descriptions toward 70–160 characters with a concrete summary of the page.",
            ],
            Self::MissingAlt => &[
                "Add a short alt attribute describing each meaningful image.",
                "Give purely decorative images an empty alt=\"\" so screen readers skip them.",
            ],
            Self::MissingOpenGraph => &[
                "Add <meta property=\"og:title\" content=\"...\">, <meta property=\"og:description\" content=\"...\">, and <meta property=\"og:image\" content=\"https://...\"> inside <head>.",
                "Use an absolute HTTPS URL for og:image (1200×630 px renders cleanly across Slack, X, LinkedIn, and iMessage).",
            ],
            Self::InvalidOpenGraphImage => &[
                "Replace relative or malformed og:image values with an absolute HTTPS URL (for example, https://example.com/og.png).",
                "Social platforms like Slack, X, LinkedIn, and iMessage ignore relative og:image paths and show a blank preview.",
            ],
            Self::InvalidHreflang => &[
                "Use valid BCP 47 language codes (such as en, en-US, fr, or x-default) on <link rel=\"alternate\" hreflang=\"...\"> tags.",
                "Ensure every hreflang alternate includes a non-empty href pointing to the localized URL.",
            ],
            Self::MixedContent => &[
                "Update insecure http:// image, script, and stylesheet URLs to https:// on HTTPS pages.",
                "Browsers block mixed active content (scripts/styles) and warn on mixed images.",
            ],
            Self::MissingViewport => &[
                "Add <meta name=\"viewport\" content=\"width=device-width, initial-scale=1\"> inside <head>.",
                "Set it in your shared layout template so mobile devices and Google's mobile-first indexer render the page properly.",
            ],
            Self::OrphanPage => &[
                "Link to this page from relevant hub pages, navigation, or related articles so visitors and crawlers can discover it through internal links.",
                "If the page is retired or not meant to be indexed, remove it from your XML sitemap.",
            ],
            Self::DeepPage => &[
                "Bring important pages within 3 clicks of the homepage by linking from category hubs, top navigation, or footer links.",
                "Deep pages receive less internal link equity and are crawled less frequently.",
            ],
            Self::MissingHtmlLang => &[
                "Add a BCP 47 lang attribute to the root <html> element (for example, <html lang=\"en\">).",
                "Set it in your shared layout template so screen readers, search engines, and AI crawlers know the page language.",
            ],
            Self::AiSearchBotsBlocked => &[
                "Open /robots.txt and review Disallow rules matching OAI-SearchBot, PerplexityBot, Claude-SearchBot, or User-agent: *.",
                "Add explicit Allow: / rules for AI search bots if you want pages cited in live AI answers (you can still block training crawlers like GPTBot separately).",
                "Re-crawl after updating robots.txt to confirm AI search bots can access key paths.",
            ],
            Self::AiTrainingBotsBlocked => &[
                "Review Disallow rules in /robots.txt for GPTBot, ClaudeBot, Google-Extended, Meta-ExternalAgent, Amazonbot, and Applebot-Extended.",
                "If you intentionally opt out of AI model training, no change is needed — keep AI search bots like OAI-SearchBot and PerplexityBot allowed separately.",
                "Note that blocking Google-Extended opts out of Gemini grounding as well as training; remove that rule if you want Gemini citations.",
            ],
            Self::ThinRawHtmlForAi => &[
                "Render primary page copy on the server (SSR or static generation) so the initial HTML contains full readable text.",
                "Verify with HTML mode or curl that key headings and paragraphs appear without executing JavaScript.",
            ],
            Self::SitemapLastmodHygiene => &[
                "Populate <lastmod> on each <url> entry with the page's real content modification date in ISO 8601 format (YYYY-MM-DD).",
                "Avoid stamping every URL with the build or deploy timestamp — omit <lastmod> when a page's true modified date is unknown.",
            ],
            Self::LlmsTxt => &[
                "Publish a concise Markdown file at /llms.txt linking to your key documentation, pricing, and product overview pages.",
                "Serve /llms.txt with text/plain or text/markdown and HTTP 200 rather than an HTML SPA fallback page.",
            ],
            Self::AiUserFetchBotsBlocked => &[
                "Open /robots.txt and review Disallow rules that match user-triggered fetchers such as ChatGPT-User, Claude-User, Perplexity-User or MistralAI-User.",
                "If assistants should be able to open pages when a person asks them to, add Allow rules for those user agents; blocking them does not block AI search answers.",
                "Re-crawl after updating robots.txt to confirm user-fetch bots can reach key paths.",
            ],
            Self::AiSnippetBlocked => &[
                "Remove nosnippet or max-snippet:0 from robots meta tags and X-Robots-Tag headers on pages you want cited in AI answers.",
                "If snippets must be capped, set a positive max-snippet value (for example max-snippet:160) instead of 0.",
                "If blocking snippets is intentional, scope it to the pages that should not be summarized.",
            ],
            Self::AiCopilotLimited => &[
                "Review noarchive, nocache, noimageindex and ai-grounding directives in robots meta tags and X-Robots-Tag headers.",
                "Remove noarchive, nocache or ai-grounding:disallow from pages you want included in Bing/Copilot AI answers and grounding.",
                "Keep noimageindex only on pages whose images should stay out of image search.",
            ],
            Self::AiHiddenPromptInjection => &[
                "Open the affected page's HTML source and inspect the hidden element, comment, attribute, meta tag, JSON-LD block or invisible Unicode sequence.",
                "Remove hidden instructions aimed at AI assistants unless they are an intentional, documented UI or accessibility pattern.",
                "Automated matching is heuristic; review the excerpt before treating it as malicious or removing legitimate hidden UI text.",
            ],
            Self::CanonicalTargetBroken => &[
                "Update rel=\"canonical\" to point to a live, indexable 200 URL.",
                "If the target URL moved, point the canonical directly at its final destination.",
            ],
            Self::RedirectChain => &[
                "Update the first redirect so it points straight to the final destination in one hop.",
                "If the chain loops back on itself, break the cycle so visitors and crawlers reach a 200 page.",
            ],
            Self::MissingFromSitemap => &[
                "Add this URL to your XML sitemap so search engines discover it and track updates.",
                "If this page should not be indexed, add a noindex directive or canonicalize it to the primary URL.",
            ],
            Self::Redirect => &[
                "Update internal links to point straight at the final URL.",
                "Keep the redirect in place for visitors and links from other sites.",
            ],
        }
    }

    /// Whether a finding on nearly every page most likely comes from one shared template. Server
    /// and fetch failures are excluded: those are rarely fixed in page markup.
    fn template_prone(self) -> bool {
        !matches!(
            self,
            Self::HomepageError
                | Self::ServerError
                | Self::FetchFailure
                | Self::ClientError
                | Self::SitemapFile
                | Self::AiSearchBotsBlocked
                | Self::AiTrainingBotsBlocked
                | Self::AiUserFetchBotsBlocked
                | Self::SitemapLastmodHygiene
                | Self::MissingFromSitemap
                | Self::CanonicalTargetBroken
                | Self::RedirectChain
                | Self::LlmsTxt
                | Self::ContentSame
                | Self::ContentSimilar
                | Self::LinkFinding
                | Self::OrphanPage
                | Self::DeepPage
                | Self::Redirect
        )
    }
}

/// The smallest affected count, and the share of eligible pages, at which a finding reads as
/// site-wide rather than page-by-page.
const TEMPLATE_MIN_PAGES: usize = 5;
const TEMPLATE_SHARE_PERCENT: usize = 80;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ReviewTarget {
    Response,
    InternalFindings,
    InternalIncomplete,
    Titles,
    Meta,
    H1,
    Images,
    Links,
    SitemapFilesFindings,
    SitemapUrlsIncomplete,
    SitemapUrlsFindings,
    SitemapUrlsAll,
    StructuredFindings,
    StructuredIncomplete,
    AccessibilityFindings,
    AccessibilityIncomplete,
    DuplicateSame,
    DuplicateSimilar,
    DuplicateNotCompared,
    LinkEvidenceFindings,
    LinkEvidenceIncomplete,
    Issue(ReviewKind),
}

/// A dominant URL path prefix shared by most affected pages in a finding.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct RouteCluster {
    pub prefix: String,
    pub count: usize,
    pub total: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct ReviewCandidate {
    pub kind: ReviewKind,
    pub title: String,
    pub why: &'static str,
    pub affected: usize,
    pub eligible: Option<usize>,
    pub unit: Unit,
    pub sample: Option<String>,
    pub signal: Signal,
    pub target: ReviewTarget,
    pub query: Option<&'static str>,
    pub priority: u8,
    /// Up to [`REVIEW_URL_CAP`] affected URLs in crawl order; empty when the finding is not a
    /// per-page tally (files, occurrences, content pairs).
    pub urls: Vec<String>,
}

impl ReviewCandidate {
    pub(super) fn tier(&self) -> IssueTier {
        self.kind.tier()
    }

    /// True when the finding covers most eligible pages, which usually means one shared
    /// template or layout produces it and one change there fixes most rows.
    pub(super) fn site_wide(&self) -> bool {
        let Some(eligible) = self.eligible.filter(|eligible| *eligible > 0) else {
            return false;
        };
        self.unit == Unit::Pages
            && self.kind.template_prone()
            && self.affected >= TEMPLATE_MIN_PAGES
            && self.affected <= eligible
            && self.affected * 100 >= eligible * TEMPLATE_SHARE_PERCENT
    }

    /// When a per-page finding is not site-wide, detect whether at least 60% (and at least 3)
    /// of its affected URLs share one top-level path prefix such as `/blog/*`.
    pub(super) fn route_cluster(&self) -> Option<RouteCluster> {
        if self.site_wide() || self.unit != Unit::Pages || self.urls.len() < 3 {
            return None;
        }
        let mut counts = std::collections::BTreeMap::<String, usize>::new();
        for raw in &self.urls {
            let Ok(parsed) = url::Url::parse(raw) else {
                continue;
            };
            let Some(segment) = parsed
                .path_segments()
                .and_then(|mut segments| segments.next())
                .filter(|seg| !seg.is_empty())
            else {
                continue;
            };
            *counts.entry(segment.to_string()).or_default() += 1;
        }
        let (segment, count) =
            counts
                .into_iter()
                .max_by(|(a_seg, a_count), (b_seg, b_count)| {
                    a_count.cmp(b_count).then_with(|| b_seg.cmp(a_seg))
                })?;
        let total = self.urls.len();
        if count >= 3 && count * 100 >= total * 60 {
            Some(RouteCluster {
                prefix: format!("/{segment}/*"),
                count,
                total,
            })
        } else {
            None
        }
    }

    pub(super) fn count_text(&self) -> String {
        // A confirmed finding can coexist with incomplete coverage, so a small complete
        // denominator must never be printed below a larger affected count.
        match self
            .eligible
            .filter(|eligible| *eligible > 0 && *eligible >= self.affected)
        {
            Some(eligible) => format!(
                "{} of {} {}",
                self.affected,
                eligible,
                self.unit.label(eligible)
            ),
            None => format!("{} {}", self.affected, self.unit.label(self.affected)),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct CheckRow {
    pub group: OverviewGroup,
    pub status: CheckStatus,
    pub signal: Signal,
    pub affected: usize,
    pub eligible: usize,
    pub partial: usize,
    pub unit: Unit,
    pub note: String,
}

impl CheckRow {
    pub(super) fn count_text(&self) -> String {
        if self.affected > 0 && self.eligible >= self.affected {
            format!(
                "{} of {} {}",
                self.affected,
                self.eligible,
                self.unit.label(self.eligible)
            )
        } else if self.affected > 0 {
            format!("{} {}", self.affected, self.unit.label(self.affected))
        } else if self.partial > 0 {
            format!(
                "{} {} unchecked",
                self.partial,
                self.unit.label(self.partial)
            )
        } else if self.eligible > 0 {
            format!("{} {}", self.eligible, self.unit.label(self.eligible))
        } else {
            String::new()
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct OptionalRow {
    pub key: &'static str,
    pub label: &'static str,
    pub status: CheckStatus,
    pub signal: Signal,
    pub affected: usize,
    pub eligible: usize,
    pub partial: usize,
    pub unit: Unit,
    pub note: String,
    pub target: Option<ReviewTarget>,
}

impl OptionalRow {
    pub(super) fn count_text(&self) -> String {
        if self.affected > 0 && self.eligible >= self.affected && self.eligible > 0 {
            format!(
                "{} of {} {}",
                self.affected,
                self.eligible,
                self.unit.label(self.eligible)
            )
        } else if self.affected > 0 {
            format!("{} {}", self.affected, self.unit.label(self.affected))
        } else if self.partial > 0 {
            format!(
                "{} {} unchecked",
                self.partial,
                self.unit.label(self.partial)
            )
        } else if self.eligible > 0 {
            format!("{} {}", self.eligible, self.unit.label(self.eligible))
        } else {
            String::new()
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct CoverageRow {
    pub key: &'static str,
    pub label: String,
    pub reason: String,
    pub target: Option<ReviewTarget>,
    pub adjust_limit: bool,
    pub signal: Signal,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct OverviewModel {
    /// Every ranked finding, sorted by the deterministic priority below. The view shows the
    /// first three; the rest stay available for tests and future expansion.
    pub review: Vec<ReviewCandidate>,
    pub hidden_review: usize,
    pub checks: Vec<CheckRow>,
    pub optional: Vec<OptionalRow>,
    pub coverage: Vec<CoverageRow>,
    pub clean_checks: usize,
    pub finding_checks: usize,
    pub partial_checks: usize,
    pub not_run_checks: usize,
    pub coverage_complete: bool,
}

/// Affected URLs retained per review item for the Issues view and report. The count stays exact;
/// only the listed examples are bounded.
pub(super) const REVIEW_URL_CAP: usize = 200;

#[derive(Default)]
struct Tally {
    affected: usize,
    sample: Option<String>,
    urls: Vec<String>,
}

impl Tally {
    fn add(&mut self, page: &Page) {
        if self.affected == 0 {
            self.sample = Some(page.url.clone());
        }
        if self.urls.len() < REVIEW_URL_CAP {
            self.urls.push(page.url.clone());
        }
        self.affected += 1;
    }
}

#[derive(Default)]
struct FieldTally {
    missing: Tally,
    duplicate: Tally,
    too_long: Tally,
    too_short: Tally,
}

impl FieldTally {
    fn add(&mut self, page: &Page, kind: FieldIssueKind) {
        match kind {
            FieldIssueKind::Missing => self.missing.add(page),
            FieldIssueKind::Duplicate
            | FieldIssueKind::DuplicateTooLong
            | FieldIssueKind::DuplicateTooShort => self.duplicate.add(page),
            FieldIssueKind::TooLong => self.too_long.add(page),
            FieldIssueKind::TooShort => self.too_short.add(page),
        }
    }

    fn note(&self) -> String {
        subtype_note(&[
            (self.missing.affected, "Missing"),
            (self.duplicate.affected, "Duplicate"),
            (self.too_long.affected, "Too long"),
            (self.too_short.affected, "Too short"),
        ])
    }
}

#[derive(Default)]
struct H1Tally {
    missing: Tally,
    multiple: Tally,
    duplicate: Tally,
}

impl H1Tally {
    fn add(&mut self, page: &Page, kind: H1IssueKind) {
        match kind {
            H1IssueKind::Missing => self.missing.add(page),
            H1IssueKind::Multiple => self.multiple.add(page),
            H1IssueKind::Duplicate => self.duplicate.add(page),
        }
    }

    fn note(&self) -> String {
        subtype_note(&[
            (self.missing.affected, "Missing"),
            (self.multiple.affected, "Multiple"),
            (self.duplicate.affected, "Duplicate"),
        ])
    }
}

/// Names the largest subtype and how many others contribute, so a row reading "Too long" never
/// sits beside a count that also includes short or duplicate findings.
fn subtype_note(counts: &[(usize, &'static str)]) -> String {
    let present: Vec<_> = counts.iter().filter(|(count, _)| *count > 0).collect();
    let Some((_, label)) = present
        .iter()
        .copied()
        .max_by(|left, right| left.0.cmp(&right.0).then_with(|| right.1.cmp(left.1)))
    else {
        return String::new();
    };
    match present.len() {
        1 => (*label).to_string(),
        n => format!("{label} +{} more", n - 1),
    }
}

/// The normalized start URL and every URL reachable from it via 3xx redirects in this crawl.
///
/// Sitemap-only pages enter the crawl queue at depth 0, so excluding `depth == 0` would hide
/// truly unlinked sitemap pages. Excluding the start URL and its redirect landing page instead
/// keeps the homepage from being flagged as an orphan while still catching sitemap-only pages
/// and non-seed redirect targets with zero internal inbound links.
fn seed_urls(seed: &str, pages: &[Page]) -> Vec<String> {
    if seed.is_empty() {
        return Vec::new();
    }
    let start = crawl::normalize_seed(seed).unwrap_or_else(|_| seed.to_string());
    let mut excluded = vec![start.clone()];
    if start != seed {
        excluded.push(seed.to_string());
    }
    let mut current = start;
    for _ in 0..16 {
        let Some(next) = pages.iter().find_map(|page| {
            if (300..400).contains(&page.status)
                && page.url == current
                && !page.redirect_to.is_empty()
            {
                Some(page.redirect_to.as_str())
            } else {
                None
            }
        }) else {
            break;
        };
        let normalized = crawl::normalize_seed(next).unwrap_or_else(|_| next.to_string());
        if excluded.iter().any(|seen| seen == &normalized) {
            break;
        }
        excluded.push(normalized.clone());
        if normalized != next && !excluded.iter().any(|seen| seen == next) {
            excluded.push(next.to_string());
        }
        current = normalized;
    }
    excluded
}

/// Trace a redirect chain or loop starting at `start` using crawled pages on the same host.
/// Returns `Some((hops, is_loop))` only when the redirect has 2+ hops or loops back on itself.
pub(super) fn trace_redirect_chain<'a>(
    start: &'a Page,
    by_url: &std::collections::HashMap<&'a str, &'a Page>,
) -> Option<(Vec<&'a str>, bool)> {
    if !(300..400).contains(&start.status) || start.redirect_to.is_empty() {
        return None;
    }
    let mut hops: Vec<&'a str> = vec![start.url.as_str()];
    let mut current: &'a str = start.redirect_to.as_str();
    let mut is_loop = false;
    for _ in 0..10 {
        if hops.contains(&current) {
            hops.push(current);
            is_loop = true;
            break;
        }
        hops.push(current);
        let Some(next_page) = by_url.get(current) else {
            break;
        };
        if !(300..400).contains(&next_page.status) || next_page.redirect_to.is_empty() {
            break;
        }
        current = next_page.redirect_to.as_str();
    }
    if is_loop || hops.len() >= 3 {
        Some((hops, is_loop))
    } else {
        None
    }
}

/// Build the Overview counts and its ranked model in one pass over the retained crawl.
pub(super) fn build(
    state: &State,
    accessibility_enabled: bool,
) -> (Counts, OverviewCounts, OverviewModel) {
    let counts = counts_with(&state.pages, &state.audit);
    let seed = state
        .run
        .as_ref()
        .map(|run| run.seed.as_str())
        .unwrap_or("");
    let mut oc = OverviewCounts {
        pages: counts.pages,
        response: counts.response,
        titles: counts.title,
        descriptions: counts.meta,
        headings: counts.h1,
        images: counts.images,
        links: counts.links,
        response_eligible: counts.pages,
        indexing_eligible: counts.pages,
        ..OverviewCounts::default()
    };

    let has_internal_graph = state.pages.iter().any(|p| !p.links.is_empty());
    let has_http_response = state.pages.iter().any(|page| page.status > 0);
    let has_complete_sitemap = state.sitemap.discovery_done
        && state.sitemap.partial.is_none()
        && !state.sitemap.urls.is_empty();
    let page_by_url: std::collections::HashMap<&str, &Page> =
        state.pages.iter().map(|p| (p.url.as_str(), p)).collect();
    let excluded_seed_urls = seed_urls(seed, &state.pages);
    let mut title = FieldTally::default();
    let mut description = FieldTally::default();
    let mut heading = H1Tally::default();
    let mut server = Tally::default();
    let mut client = Tally::default();
    let mut fetch = Tally::default();
    let mut redirect = Tally::default();
    let mut redirect_chains = Tally::default();
    let mut homepage = Tally::default();
    let mut noindex = Tally::default();
    let mut canonical_target_broken = Tally::default();
    let mut canonical_elsewhere = Tally::default();
    let mut canonical_review = Tally::default();
    let mut missing_from_sitemap = Tally::default();
    let mut images = Tally::default();
    let mut missing_og = Tally::default();
    let mut invalid_og_image = Tally::default();
    let mut missing_lang = Tally::default();
    let mut invalid_hreflang = Tally::default();
    let mut missing_viewport = Tally::default();
    let mut mixed_content = Tally::default();
    let mut orphan_pages = Tally::default();
    let mut deep_pages = Tally::default();
    let mut thin_raw_html = Tally::default();
    let mut ai_snippet_blocked = Tally::default();
    let mut ai_copilot_limited = Tally::default();
    let mut ai_injection = Tally::default();
    let mut links = Tally::default();
    let mut auditable_count = 0_usize;
    let mut pages_with_images = 0_usize;
    let mut content_partial = 0_usize;
    let mut structured_eligible = 0_usize;
    let mut buffer = String::new();

    for page in &state.pages {
        let in_redirect_chain =
            (300..400).contains(&page.status) && trace_redirect_chain(page, &page_by_url).is_some();
        if !(200..=299).contains(&page.status) {
            if page.status == 429 {
                // The server throttled this crawler. That is not proof the page is broken, so
                // it is tracked as a coverage gap rather than a homepage or client error.
                oc.response_rate_limited += 1;
            } else if page.url == seed && !(300..=399).contains(&page.status) {
                homepage.add(page);
                oc.response_homepage += 1;
            } else {
                match page.status {
                    0 => {
                        fetch.add(page);
                        oc.response_fetch += 1;
                    }
                    300..=399 => {
                        // A chain page is reported once as RedirectChain; single-hop
                        // redirects are reported as Redirect so the same URL is not listed
                        // under two findings at different priorities.
                        if in_redirect_chain {
                            redirect_chains.add(page);
                        } else {
                            redirect.add(page);
                        }
                        oc.response_redirect += 1;
                    }
                    400..=499 => {
                        client.add(page);
                        oc.response_client += 1;
                    }
                    500..=599 => {
                        server.add(page);
                        oc.response_server += 1;
                    }
                    _ => {}
                }
            }
        }

        match page.indexability.label {
            Label::Noindex => {
                noindex.add(page);
                oc.noindex += 1;
            }
            Label::CanonicalElsewhere => {
                canonical_elsewhere.add(page);
                oc.canonical_elsewhere += 1;
            }
            Label::ReviewCanonical => {
                canonical_review.add(page);
                oc.canonical_review += 1;
            }
            _ => {}
        }

        let html_200 =
            page.status == 200 && page.content_type.to_ascii_lowercase().contains("html");
        match page.ai.snippet_coverage {
            crate::crawl::AiCheckCoverage::Complete => oc.ai_snippet_eligible += 1,
            crate::crawl::AiCheckCoverage::Partial => oc.ai_snippet_partial += 1,
            crate::crawl::AiCheckCoverage::Unavailable if html_200 => oc.ai_snippet_partial += 1,
            _ => {}
        }
        if page.ai.snippet_coverage.ran() {
            let snippet_blocked = page.ai.snippet.google_snippet_blocked;
            let copilot_limited =
                page.ai.snippet.copilot_limit.is_some() || page.ai.snippet.google_noimageindex;
            if snippet_blocked {
                ai_snippet_blocked.add(page);
                oc.ai_snippet_blocked += 1;
            }
            if copilot_limited {
                ai_copilot_limited.add(page);
                oc.ai_copilot_limited += 1;
            }
            if snippet_blocked || copilot_limited {
                oc.ai_directive_pages += 1;
            }
        }
        match page.ai.injection_coverage {
            crate::crawl::AiCheckCoverage::Complete => oc.ai_injection_eligible += 1,
            crate::crawl::AiCheckCoverage::Partial => oc.ai_injection_partial += 1,
            crate::crawl::AiCheckCoverage::Unavailable if html_200 => oc.ai_injection_partial += 1,
            _ => {}
        }
        if page.ai.injection_coverage.ran() && !page.ai.injection.is_clean() {
            ai_injection.add(page);
            oc.ai_injection_pages += 1;
        }

        if auditable(page) {
            auditable_count += 1;
            if page.images > 0 {
                pages_with_images += 1;
            }
            if page.images_missing_alt > 0 {
                images.add(page);
                oc.images_missing_alt_total += page.images_missing_alt;
            }
            if page.og_title.is_empty()
                || page.og_description.is_empty()
                || page.og_image.is_empty()
            {
                missing_og.add(page);
            }
            if !page.og_image.is_empty() && !crawl::is_valid_og_image_url(&page.og_image) {
                invalid_og_image.add(page);
            }
            if page.html_lang.is_empty() {
                missing_lang.add(page);
            }
            if page
                .hreflangs
                .iter()
                .any(|alt| !crawl::is_valid_hreflang(&alt.lang) || alt.href.is_empty())
            {
                invalid_hreflang.add(page);
            }
            if !page.has_viewport {
                missing_viewport.add(page);
            }
            if page.mixed_content > 0 {
                mixed_content.add(page);
            }
            if !page.canonical.is_empty()
                && page.canonical != page.url
                && let Some(target) = page_by_url.get(page.canonical.as_str())
                && (target.status >= 300 || !target.error.is_empty() || target.noindex)
            {
                canonical_target_broken.add(page);
            }
            if has_complete_sitemap
                && !page.noindex
                && (page.canonical.is_empty() || page.canonical == page.url)
                && !state.sitemap.contains_url(&page.url)
            {
                missing_from_sitemap.add(page);
            }
            if has_internal_graph
                && !excluded_seed_urls.iter().any(|url| url == &page.url)
                && state.audit.inbound(page) == 0
                && state.sitemap.contains_url(&page.url)
            {
                orphan_pages.add(page);
            }
            if page.depth >= 4 {
                deep_pages.add(page);
            }
            if calmtoad::aeo::is_thin_raw_html_for_ai(page.status, &page.content_type, page.words) {
                thin_raw_html.add(page);
            }
            if state.audit.has_broken_links(page) {
                links.add(page);
            }
            if let Some(kind) = title_issue_kind(page, &state.audit, &mut buffer) {
                title.add(page, kind);
            }
            if let Some(kind) = meta_issue_kind(page, &state.audit, &mut buffer) {
                description.add(page, kind);
            }
            if let Some(kind) = h1_issue_kind(page, &state.audit, &mut buffer) {
                heading.add(page, kind);
            }
            if !page.structured.is_incomplete() {
                structured_eligible += 1;
            }
        } else if page.status == 200
            && page.content_type.to_ascii_lowercase().contains("html")
            && page_incomplete(page)
        {
            content_partial += 1;
        }
    }

    // Indexing and canonical is its own family; response findings stay in the Response row and
    // the Review's response subtypes instead of being counted twice here.
    oc.indexability = oc.noindex + oc.canonical_elsewhere + oc.canonical_review;
    oc.titles_eligible = auditable_count;
    oc.descriptions_eligible = auditable_count;
    oc.headings_eligible = auditable_count;
    oc.links_eligible = auditable_count;
    oc.images_eligible = pages_with_images;
    oc.title_missing = title.missing.affected;
    oc.title_duplicate = title.duplicate.affected;
    oc.title_too_long = title.too_long.affected;
    oc.title_too_short = title.too_short.affected;
    oc.description_missing = description.missing.affected;
    oc.description_duplicate = description.duplicate.affected;
    oc.description_too_long = description.too_long.affected;
    oc.description_too_short = description.too_short.affected;
    oc.heading_missing = heading.missing.affected;
    oc.heading_multiple = heading.multiple.affected;
    oc.heading_duplicate = heading.duplicate.affected;
    oc.content_partial = content_partial;
    oc.indexability_partial = content_partial;
    oc.structured_eligible = structured_eligible;
    oc.incomplete = state
        .pages
        .iter()
        .filter(|page| page_incomplete(page))
        .count();
    oc.sitemap_incomplete = sitemap_incomplete(&state.sitemap);
    oc.sitemap_file_findings = sitemap_file_findings(&state.sitemap);
    oc.sitemap_file_total = state
        .sitemap
        .files
        .iter()
        .filter(|file| file.state != FileState::Absent)
        .count();
    for entry in &state.sitemap.urls {
        oc.sitemap_total += 1;
        match entry.state {
            UrlState::Checked => {
                oc.sitemap_checked += 1;
                if sitemap_url_has_finding(entry) {
                    oc.sitemap_url_findings += 1;
                }
                if sitemap_url_incomplete(entry) {
                    oc.sitemap_checked_incomplete += 1;
                }
            }
            UrlState::NotChecked => oc.sitemap_not_reached += 1,
            UrlState::Blocked => oc.sitemap_blocked += 1,
            UrlState::Skipped => oc.sitemap_skipped += 1,
            UrlState::Pending => {}
        }
    }
    for page in &state.pages {
        for occurrence in page.link_evidence.iter() {
            let check = state
                .link_checks
                .get(&occurrence.key)
                .or(occurrence.check.as_deref());
            if check.is_some_and(LinkCheckResult::is_finding) {
                oc.link_findings += 1;
            }
            if check.is_none_or(|check| check.state.is_incomplete()) {
                oc.link_incomplete += 1;
            }
        }
    }
    if accessibility_enabled {
        let not_applicable = |page: &&Page| {
            page.accessibility.scan.state == calmtoad::accessibility::ExecutionState::NotApplicable
        };
        oc.accessibility_eligible = state
            .pages
            .iter()
            .filter(|page| not_applicable(page) || !page.accessibility.has_coverage_gap())
            .count();
        oc.accessibility_urls = state
            .pages
            .iter()
            .filter(|page| page.accessibility.is_finding())
            .count();
        oc.accessibility_review_urls = state
            .pages
            .iter()
            .filter(|page| page.accessibility.needs_review_occurrences() > 0)
            .count();
        oc.accessibility_incomplete = state
            .pages
            .iter()
            .filter(|page| !not_applicable(page) && page.accessibility.has_coverage_gap())
            .count();
    }
    if let Some(analysis) = state.content_analysis.as_deref() {
        oc.content_same_urls = analysis.same_text_affected();
        oc.content_similar_urls = analysis.similar_affected();
        oc.content_exact_eligible = analysis.coverage.exact_eligible;
        oc.content_near_eligible = analysis.coverage.near_eligible;
    }
    oc.structured_urls = state
        .pages
        .iter()
        .filter(|page| page.structured.has_confirmed_finding())
        .count();
    oc.structured_incomplete = state
        .pages
        .iter()
        .filter(|page| page.structured.is_incomplete())
        .count();

    let model = model_from(
        state,
        &oc,
        counts,
        &title,
        &description,
        &heading,
        &server,
        &client,
        &fetch,
        &redirect,
        &redirect_chains,
        &homepage,
        &noindex,
        &canonical_target_broken,
        &canonical_elsewhere,
        &canonical_review,
        &missing_from_sitemap,
        &images,
        &missing_og,
        &invalid_og_image,
        &missing_lang,
        &invalid_hreflang,
        &missing_viewport,
        &mixed_content,
        &orphan_pages,
        &deep_pages,
        &thin_raw_html,
        &ai_snippet_blocked,
        &ai_copilot_limited,
        &ai_injection,
        &links,
        content_partial,
        accessibility_enabled,
        has_http_response,
    );
    (counts, oc, model)
}

#[allow(clippy::too_many_arguments)]
fn model_from(
    state: &State,
    oc: &OverviewCounts,
    counts: Counts,
    title: &FieldTally,
    description: &FieldTally,
    heading: &H1Tally,
    server: &Tally,
    client: &Tally,
    fetch: &Tally,
    redirect: &Tally,
    redirect_chains: &Tally,
    homepage: &Tally,
    noindex: &Tally,
    canonical_target_broken: &Tally,
    canonical_elsewhere: &Tally,
    canonical_review: &Tally,
    missing_from_sitemap: &Tally,
    images: &Tally,
    missing_og: &Tally,
    invalid_og_image: &Tally,
    missing_lang: &Tally,
    invalid_hreflang: &Tally,
    missing_viewport: &Tally,
    mixed_content: &Tally,
    orphan_pages: &Tally,
    deep_pages: &Tally,
    thin_raw_html: &Tally,
    ai_snippet_blocked: &Tally,
    ai_copilot_limited: &Tally,
    ai_injection: &Tally,
    links: &Tally,
    content_partial: usize,
    accessibility_enabled: bool,
    has_http_response: bool,
) -> OverviewModel {
    let mut review = Vec::new();
    let pages_eligible = counts.pages;
    let auditable_eligible = oc.titles_eligible;

    if let Some(sample) = homepage.sample.as_deref() {
        let status = state
            .pages
            .iter()
            .find(|page| page.url == sample)
            .map_or(0, |page| page.status);
        let (name, why) = if status == 0 {
            (
                "Homepage did not respond".to_string(),
                "The homepage is the first page visitors and search engines see; an error there costs the whole site.",
            )
        } else {
            (
                format!("Homepage returned a {status}"),
                "The homepage is the first page visitors and search engines see; an error there costs the whole site.",
            )
        };
        let mut item = candidate(
            ReviewKind::HomepageError,
            name,
            why,
            1,
            Some(pages_eligible),
            Unit::Pages,
            Some(sample.to_string()),
            ReviewTarget::Response,
            None,
        );
        item.urls = vec![sample.to_string()];
        review.push(item);
    }
    push_pages(
        &mut review,
        ReviewKind::ServerError,
        "page returned a server error",
        "pages returned server errors",
        "A server error page cannot be indexed or reached.",
        server,
        pages_eligible,
        ReviewTarget::Response,
        Some("Server error"),
    );
    push_pages(
        &mut review,
        ReviewKind::FetchFailure,
        "page did not respond",
        "pages did not respond",
        "The page did not respond, so its content could not be checked.",
        fetch,
        pages_eligible,
        ReviewTarget::Response,
        None,
    );
    push_pages(
        &mut review,
        ReviewKind::ClientError,
        "page returned a client error",
        "pages returned client errors",
        "The URL is broken, so visitors and crawlers hit a dead end.",
        client,
        pages_eligible,
        ReviewTarget::Response,
        Some("Client error"),
    );
    if has_http_response && oc.sitemap_file_findings > 0 {
        review.push(candidate(
            ReviewKind::SitemapFile,
            format!(
                "{} sitemap {} attention",
                oc.sitemap_file_findings,
                if oc.sitemap_file_findings == 1 {
                    "file needs"
                } else {
                    "files need"
                }
            ),
            "A sitemap file error can hide every URL it lists.",
            oc.sitemap_file_findings,
            Some(oc.sitemap_file_total),
            Unit::Files,
            state
                .sitemap
                .files
                .iter()
                .find(|file| sitemap_file_has_finding(file))
                .map(|file| file.url.clone()),
            ReviewTarget::SitemapFilesFindings,
            None,
        ));
    }
    push_pages(
        &mut review,
        ReviewKind::Noindex,
        "page is set to noindex",
        "pages are set to noindex",
        "Search engines are told to keep this page out of their results.",
        noindex,
        pages_eligible,
        ReviewTarget::InternalFindings,
        Some("Noindex"),
    );
    if accessibility_enabled && oc.accessibility_urls > 0 {
        review.push(candidate(
            ReviewKind::Accessibility,
            if oc.accessibility_urls == 1 {
                "1 page has an automated accessibility violation".to_string()
            } else {
                format!(
                    "{} pages have automated accessibility violations",
                    oc.accessibility_urls
                )
            },
            "An axe rule found a barrier that can block keyboard or screen-reader users.",
            oc.accessibility_urls,
            Some(oc.accessibility_eligible),
            Unit::Pages,
            state
                .pages
                .iter()
                .find(|page| page.accessibility.is_finding())
                .map(|page| page.url.clone()),
            ReviewTarget::AccessibilityFindings,
            None,
        ));
    }
    push_pages(
        &mut review,
        ReviewKind::CanonicalElsewhere,
        "page canonicalizes to another URL",
        "pages canonicalize to another URL",
        "Search engines may credit another URL for this page's content.",
        canonical_elsewhere,
        pages_eligible,
        ReviewTarget::InternalFindings,
        Some("Canonical elsewhere"),
    );
    push_field(
        &mut review,
        ReviewKind::CanonicalTargetBroken,
        "page canonical points to a redirect, error, or noindex page",
        "page canonicals point to redirects, errors, or noindex pages",
        "Search engines ignore canonicals that point to broken, redirected, or noindexed URLs.",
        canonical_target_broken,
        auditable_eligible,
        ReviewTarget::InternalFindings,
        None,
    );
    push_pages(
        &mut review,
        ReviewKind::RedirectChain,
        "page is in a redirect chain or loop",
        "pages are in redirect chains or loops",
        "Multi-hop redirect chains slow visitors down and waste crawl budget; loops stop crawlers completely.",
        redirect_chains,
        pages_eligible,
        ReviewTarget::Response,
        Some("Redirect"),
    );
    push_field(
        &mut review,
        ReviewKind::MissingFromSitemap,
        "indexable page is missing from the sitemap",
        "indexable pages are missing from the sitemap",
        "Adding indexable pages to your XML sitemap helps search engines discover them and track updates faster.",
        missing_from_sitemap,
        auditable_eligible,
        ReviewTarget::SitemapUrlsAll,
        None,
    );
    push_pages(
        &mut review,
        ReviewKind::CanonicalReview,
        "page has a canonical to review",
        "pages have a canonical to review",
        "Conflicting or invalid canonical evidence needs a person to decide.",
        canonical_review,
        pages_eligible,
        ReviewTarget::InternalFindings,
        Some("Review canonical"),
    );
    push_field(
        &mut review,
        ReviewKind::MissingTitle,
        "page has no title",
        "pages have no title",
        "Search results show a title the crawler could not read; the page loses its best relevance signal.",
        &title.missing,
        auditable_eligible,
        ReviewTarget::Titles,
        Some("Missing"),
    );
    push_field(
        &mut review,
        ReviewKind::DuplicateTitle,
        "page shares a title",
        "pages share a title",
        "Repeat titles make pages compete for the same query and blur which page should rank.",
        &title.duplicate,
        auditable_eligible,
        ReviewTarget::Titles,
        Some("Duplicate"),
    );
    push_field(
        &mut review,
        ReviewKind::MissingMeta,
        "page has no meta description",
        "pages have no meta description",
        "Search engines write their own snippet, so the page loses control of its click-through copy.",
        &description.missing,
        auditable_eligible,
        ReviewTarget::Meta,
        Some("Missing"),
    );
    push_field(
        &mut review,
        ReviewKind::DuplicateMeta,
        "page shares a meta description",
        "pages share a meta description",
        "Repeated descriptions make results look interchangeable and weaken the click.",
        &description.duplicate,
        auditable_eligible,
        ReviewTarget::Meta,
        Some("Duplicate"),
    );
    push_field(
        &mut review,
        ReviewKind::MissingH1,
        "page has no H1",
        "pages have no H1",
        "The page does not state its main topic in a heading.",
        &heading.missing,
        auditable_eligible,
        ReviewTarget::H1,
        Some("Missing"),
    );
    push_field(
        &mut review,
        ReviewKind::MultipleH1,
        "page has multiple H1s",
        "pages have multiple H1s",
        "Competing top-level headings make the page outline ambiguous.",
        &heading.multiple,
        auditable_eligible,
        ReviewTarget::H1,
        Some("Multiple"),
    );
    push_field(
        &mut review,
        ReviewKind::DuplicateH1,
        "page shares an H1",
        "pages share an H1",
        "Repeated top-level headings make pages harder to tell apart.",
        &heading.duplicate,
        auditable_eligible,
        ReviewTarget::H1,
        Some("Duplicate"),
    );
    push_pages(
        &mut review,
        ReviewKind::BrokenLinks,
        "page contains broken internal links",
        "pages contain broken internal links",
        "A broken same-host link wastes crawl paths and sends visitors to a dead end.",
        links,
        auditable_eligible,
        ReviewTarget::Links,
        None,
    );
    if oc.structured_urls > 0 {
        review.push(candidate(
            ReviewKind::Structured,
            format!(
                "{} {} a JSON-LD syntax or duplicate-key finding",
                oc.structured_urls,
                if oc.structured_urls == 1 {
                    "page has"
                } else {
                    "pages have"
                }
            ),
            "Malformed JSON-LD cannot be parsed, so structured-data consumers ignore it.",
            oc.structured_urls,
            Some(oc.structured_eligible),
            Unit::Pages,
            state
                .pages
                .iter()
                .find(|page| page.structured.has_confirmed_finding())
                .map(|page| page.url.clone()),
            ReviewTarget::StructuredFindings,
            None,
        ));
    }
    if oc.content_same_urls > 0 {
        review.push(candidate(
            ReviewKind::ContentSame,
            if oc.content_same_urls == 1 {
                "1 URL shares the same text".to_string()
            } else {
                format!("{} URLs share the same text", oc.content_same_urls)
            },
            "Pages that repeat the same text compete with each other in search.",
            oc.content_same_urls,
            Some(oc.content_exact_eligible),
            Unit::Pages,
            None,
            ReviewTarget::DuplicateSame,
            None,
        ));
    }
    if oc.content_similar_urls > 0 {
        review.push(candidate(
            ReviewKind::ContentSimilar,
            if oc.content_similar_urls == 1 {
                "1 URL has similar content".to_string()
            } else {
                format!("{} URLs have similar content", oc.content_similar_urls)
            },
            "Near-duplicate pages split ranking signals across interchangeable URLs.",
            oc.content_similar_urls,
            Some(oc.content_near_eligible),
            Unit::Pages,
            None,
            ReviewTarget::DuplicateSimilar,
            None,
        ));
    }
    if state.run.as_ref().is_some_and(|run| run.check_links) && oc.link_findings > 0 {
        review.push(candidate(
            ReviewKind::LinkFinding,
            format!(
                "{} link {} returned a finding",
                oc.link_findings,
                if oc.link_findings == 1 {
                    "occurrence"
                } else {
                    "occurrences"
                }
            ),
            "A checked destination returned an error; the anchor leads somewhere broken.",
            oc.link_findings,
            None,
            Unit::Occurrences,
            None,
            ReviewTarget::LinkEvidenceFindings,
            None,
        ));
    }
    push_field(
        &mut review,
        ReviewKind::TitleTooLong,
        "title is too long",
        "titles are too long",
        "Search results cut off titles past about 60 characters, so the end of the title is hidden.",
        &title.too_long,
        auditable_eligible,
        ReviewTarget::Titles,
        Some("Too long"),
    );
    push_field(
        &mut review,
        ReviewKind::TitleTooShort,
        "title is too short",
        "titles are too short",
        "A very short title gives searchers little reason to choose this result.",
        &title.too_short,
        auditable_eligible,
        ReviewTarget::Titles,
        Some("Too short"),
    );
    push_field(
        &mut review,
        ReviewKind::MetaTooLong,
        "meta description is too long",
        "meta descriptions are too long",
        "Search results cut off descriptions past about 160 characters.",
        &description.too_long,
        auditable_eligible,
        ReviewTarget::Meta,
        Some("Too long"),
    );
    push_field(
        &mut review,
        ReviewKind::MetaTooShort,
        "meta description is too short",
        "meta descriptions are too short",
        "A short description gives the search engine less to work with.",
        &description.too_short,
        auditable_eligible,
        ReviewTarget::Meta,
        Some("Too short"),
    );
    if has_http_response
        && let Some(robots_txt) = state.robots_txt.as_deref()
        && !robots_txt.trim().is_empty()
    {
        let report = audit_robots_for_state(state, robots_txt);
        let robots_url = state
            .run
            .as_ref()
            .and_then(|run| url::Url::parse(&run.seed).ok())
            .map(|u| format!("{}/robots.txt", u.origin().ascii_serialization()))
            .unwrap_or_else(|| "/robots.txt".to_string());
        let blocked = report.blocked_search_bots();
        let total_search = report
            .results
            .iter()
            .filter(|r| r.category == calmtoad::aeo::BotCategory::Search)
            .count();
        if !blocked.is_empty() {
            let mut item = candidate(
                ReviewKind::AiSearchBotsBlocked,
                format!(
                    "robots.txt blocks {} AI search {}",
                    blocked.len(),
                    if blocked.len() == 1 { "bot" } else { "bots" }
                ),
                "Blocking AI search crawlers prevents engines like ChatGPT Search, Perplexity, and Claude Search from citing your pages.",
                blocked.len(),
                Some(total_search),
                Unit::Bots,
                Some(robots_url.clone()),
                ReviewTarget::InternalFindings,
                None,
            );
            item.urls = vec![robots_url.clone()];
            review.push(item);
        }
        let blocked_training = report.blocked_training_bots();
        let total_training = report
            .results
            .iter()
            .filter(|r| r.category == calmtoad::aeo::BotCategory::Training)
            .count();
        if !blocked_training.is_empty() {
            let mut item = candidate(
                ReviewKind::AiTrainingBotsBlocked,
                format!(
                    "robots.txt blocks {} AI training {}",
                    blocked_training.len(),
                    if blocked_training.len() == 1 {
                        "bot"
                    } else {
                        "bots"
                    }
                ),
                "Blocking AI training crawlers is often intentional to opt out of model training. Confirm this matches your policy — Google-Extended also governs Gemini grounding.",
                blocked_training.len(),
                Some(total_training),
                Unit::Bots,
                Some(robots_url.clone()),
                ReviewTarget::InternalFindings,
                None,
            );
            item.urls = vec![robots_url.clone()];
            review.push(item);
        }
        let matrix = audit_robots_matrix_for_state(state, robots_txt);
        let blocked_user_fetch =
            matrix.blocked_in_group(calmtoad::ai_checks::BotPurposeGroup::UserFetch);
        if !blocked_user_fetch.is_empty() {
            let total_user_fetch = matrix
                .in_group(calmtoad::ai_checks::BotPurposeGroup::UserFetch)
                .count();
            let mut item = candidate(
                ReviewKind::AiUserFetchBotsBlocked,
                format!(
                    "robots.txt blocks {} AI user-fetch {}",
                    blocked_user_fetch.len(),
                    if blocked_user_fetch.len() == 1 {
                        "bot"
                    } else {
                        "bots"
                    }
                ),
                "User-triggered AI fetchers open a page when a person asks an assistant about it. Blocking them is often intentional; confirm this matches your policy and that AI search answers stay allowed.",
                blocked_user_fetch.len(),
                Some(total_user_fetch),
                Unit::Bots,
                Some(robots_url.clone()),
                ReviewTarget::InternalFindings,
                None,
            );
            item.urls = vec![robots_url.clone()];
            review.push(item);
        }
    }
    push_field(
        &mut review,
        ReviewKind::ThinRawHtmlForAi,
        "page has thin HTML for AI crawlers",
        "pages have thin HTML for AI crawlers",
        "Non-JavaScript AI crawlers see fewer than 40 readable words in the HTML response, so they may skip or misread the page.",
        thin_raw_html,
        auditable_eligible,
        ReviewTarget::InternalFindings,
        None,
    );
    push_field(
        &mut review,
        ReviewKind::AiSnippetBlocked,
        "page blocks AI answer snippets",
        "pages block AI answer snippets",
        "A nosnippet or max-snippet:0 directive keeps the page's text out of Google AI Overviews and AI Mode answers, as well as ordinary snippets.",
        ai_snippet_blocked,
        oc.ai_snippet_eligible,
        ReviewTarget::InternalFindings,
        None,
    );
    push_field(
        &mut review,
        ReviewKind::AiCopilotLimited,
        "page limits AI answers or archiving",
        "pages limit AI answers or archiving",
        "noarchive, nocache, noimageindex or Bing ai-grounding directives limit caching, image indexing or Bing and Copilot AI answers. Confirm the restriction is intentional.",
        ai_copilot_limited,
        oc.ai_snippet_eligible,
        ReviewTarget::InternalFindings,
        None,
    );
    push_field(
        &mut review,
        ReviewKind::AiHiddenPromptInjection,
        "page hides text that reads as an AI instruction",
        "pages hide text that reads as an AI instruction",
        "Heuristic, low-confidence signal: hidden page text matches common instructions aimed at AI assistants (prompt injection). Review the excerpt before treating it as intentional and malicious.",
        ai_injection,
        oc.ai_injection_eligible,
        ReviewTarget::InternalFindings,
        None,
    );
    if has_http_response && !state.sitemap.urls.is_empty() {
        let hygiene = calmtoad::aeo::audit_sitemap_lastmod(
            state.sitemap.urls.iter().map(|u| u.lastmod.as_deref()),
        );
        let sitemap_urls: Vec<String> = state
            .sitemap
            .files
            .iter()
            .filter(|f| f.kind == calmtoad::sitemap::SitemapKind::Urlset)
            .map(|f| f.url.clone())
            .collect();
        let fallback_url = sitemap_urls
            .first()
            .cloned()
            .or_else(|| state.sitemap.files.first().map(|f| f.url.clone()));
        let mut urls = if !sitemap_urls.is_empty() {
            sitemap_urls
        } else {
            fallback_url.iter().cloned().collect()
        };
        if urls.is_empty() {
            urls.push("/sitemap.xml".to_string());
        }
        let finding = match hygiene {
            calmtoad::aeo::LastmodHygiene::Healthy { .. } => None,
            calmtoad::aeo::LastmodHygiene::MissingAll { total } => Some((
                "Sitemap entries are missing <lastmod> dates".to_string(),
                "Search and AI crawlers use <lastmod> to prioritize re-crawling updated pages instead of guessing freshness.",
                total,
                total,
            )),
            calmtoad::aeo::LastmodHygiene::MostlyMissing {
                with_lastmod,
                total,
            } => Some((
                "Most sitemap entries are missing <lastmod> dates".to_string(),
                "Fewer than half of sitemap URLs declare a <lastmod> date, weakening freshness signals for search and AI crawlers.",
                total.saturating_sub(with_lastmod),
                total,
            )),
            calmtoad::aeo::LastmodHygiene::UniformDate { date, count, total } => Some((
                format!("Sitemap <lastmod> repeats {date} on most URLs"),
                "Stamping almost every sitemap URL with the same build date looks like fake freshness and causes crawlers to ignore <lastmod>.",
                count,
                total,
            )),
        };
        if let Some((title, reason, affected, total)) = finding {
            let mut item = candidate(
                ReviewKind::SitemapLastmodHygiene,
                title,
                reason,
                affected,
                Some(total),
                Unit::Urls,
                urls.first().cloned(),
                ReviewTarget::SitemapUrlsAll,
                None,
            );
            item.urls = urls;
            review.push(item);
        }
    }
    if has_http_response && let Some(llms_status) = state.llms_txt.as_ref() {
        let llms_url = state
            .run
            .as_ref()
            .and_then(|run| url::Url::parse(&run.seed).ok())
            .map(|u| format!("{}/llms.txt", u.origin().ascii_serialization()))
            .unwrap_or_else(|| "/llms.txt".to_string());
        let finding = match llms_status {
            calmtoad::aeo::LlmsTxtStatus::Present { .. } => None,
            calmtoad::aeo::LlmsTxtStatus::Missing => Some((
                "No /llms.txt file found".to_string(),
                "Adding a plain-text /llms.txt index helps AI assistants and agents locate your most important docs and pages.",
            )),
            calmtoad::aeo::LlmsTxtStatus::Error { status } => Some((
                format!("/llms.txt returned HTTP {status}"),
                "AI tools probing /llms.txt receive an error response instead of a clean guide or 404.",
            )),
        };
        if let Some((title, reason)) = finding {
            let mut item = candidate(
                ReviewKind::LlmsTxt,
                title,
                reason,
                1,
                None,
                Unit::Files,
                Some(llms_url.clone()),
                ReviewTarget::InternalFindings,
                None,
            );
            item.urls = vec![llms_url];
            review.push(item);
        }
    }
    push_field(
        &mut review,
        ReviewKind::MissingAlt,
        "page has images without alt text",
        "pages have images without alt text",
        "Images without alt text are invisible to screen readers and image search.",
        images,
        oc.images_eligible,
        ReviewTarget::Images,
        None,
    );
    push_field(
        &mut review,
        ReviewKind::MissingOpenGraph,
        "page is missing Open Graph tags",
        "pages are missing Open Graph tags",
        "Social apps and messaging previews fall back to guessed text or blank thumbnails when og:title, og:description, or og:image are missing.",
        missing_og,
        auditable_eligible,
        ReviewTarget::Meta,
        None,
    );
    push_field(
        &mut review,
        ReviewKind::InvalidOpenGraphImage,
        "page has a relative or invalid og:image URL",
        "pages have relative or invalid og:image URLs",
        "Social apps and messaging previews ignore relative og:image paths and require an absolute http:// or https:// URL.",
        invalid_og_image,
        auditable_eligible,
        ReviewTarget::Meta,
        None,
    );
    push_field(
        &mut review,
        ReviewKind::InvalidHreflang,
        "page has an invalid hreflang tag",
        "pages have invalid hreflang tags",
        "Malformed hreflang language codes or empty href targets prevent search engines from matching localized pages.",
        invalid_hreflang,
        auditable_eligible,
        ReviewTarget::InternalFindings,
        None,
    );
    push_field(
        &mut review,
        ReviewKind::MixedContent,
        "HTTPS page loads insecure http:// assets",
        "HTTPS pages load insecure http:// assets",
        "Browsers block mixed active scripts/stylesheets and warn on insecure images loaded on HTTPS pages.",
        mixed_content,
        auditable_eligible,
        ReviewTarget::InternalFindings,
        None,
    );
    push_field(
        &mut review,
        ReviewKind::MissingViewport,
        "page is missing <meta name=\"viewport\">",
        "pages are missing <meta name=\"viewport\">",
        "Without a viewport meta tag, mobile browsers zoom out to desktop layout and mobile-first indexing signals degrade.",
        missing_viewport,
        auditable_eligible,
        ReviewTarget::InternalFindings,
        None,
    );
    push_field(
        &mut review,
        ReviewKind::OrphanPage,
        "sitemap page has no internal links pointing to it",
        "sitemap pages have no internal links pointing to them",
        "Orphan pages listed only in sitemaps receive no internal link equity and are harder for users and crawlers to find.",
        orphan_pages,
        auditable_eligible,
        ReviewTarget::Links,
        None,
    );
    push_field(
        &mut review,
        ReviewKind::DeepPage,
        "page is 4 or more clicks from the start URL",
        "pages are 4 or more clicks from the start URL",
        "Pages buried 4+ clicks deep receive less crawl budget and weaker internal link signals.",
        deep_pages,
        auditable_eligible,
        ReviewTarget::InternalFindings,
        None,
    );
    push_field(
        &mut review,
        ReviewKind::MissingHtmlLang,
        "page is missing <html lang>",
        "pages are missing <html lang>",
        "Screen readers, search engines, and AI crawlers rely on <html lang> to detect page language accurately.",
        missing_lang,
        auditable_eligible,
        ReviewTarget::InternalFindings,
        None,
    );
    push_field(
        &mut review,
        ReviewKind::Redirect,
        "page redirects",
        "pages redirect",
        "A redirect adds a hop; the destination should be linked directly.",
        redirect,
        pages_eligible,
        ReviewTarget::Response,
        Some("Redirect"),
    );

    review.sort_by(|left, right| {
        right
            .priority
            .cmp(&left.priority)
            .then_with(|| right.affected.cmp(&left.affected))
            .then_with(|| left.kind.order().cmp(&right.kind.order()))
            .then_with(|| left.title.cmp(&right.title))
    });

    let checks = check_rows(
        oc,
        counts,
        title,
        description,
        heading,
        server,
        client,
        fetch,
        homepage,
        noindex,
        canonical_elsewhere,
        canonical_review,
        images,
        links,
        content_partial,
    );
    let mut clean_checks = 0;
    let mut finding_checks = 0;
    let mut partial_checks = 0;
    let mut not_run_checks = 0;
    for row in &checks {
        match row.status {
            CheckStatus::Findings => finding_checks += 1,
            CheckStatus::Clean => clean_checks += 1,
            CheckStatus::Partial => partial_checks += 1,
            CheckStatus::NotRun => not_run_checks += 1,
        }
    }

    let optional = optional_rows(state, oc, accessibility_enabled);
    let mut coverage = coverage_rows(state, oc, content_partial);
    coverage.retain(|row| !row.label.is_empty());
    let coverage_complete = coverage.is_empty()
        && !state.phase.active()
        && counts.pages > 0
        && state.run.is_some()
        && state.sitemap.discovery_done
        && !matches!(
            state.content_phase,
            ContentPhase::Preparing | ContentPhase::Running
        )
        && !state
            .run
            .as_ref()
            .is_some_and(|run| run.check_links && state.link_check_total > state.link_check_done);
    let hidden_review = review.len().saturating_sub(3);

    OverviewModel {
        review,
        hidden_review,
        checks,
        optional,
        coverage,
        clean_checks,
        finding_checks,
        partial_checks,
        not_run_checks,
        coverage_complete,
    }
}

#[allow(clippy::too_many_arguments)]
fn candidate(
    kind: ReviewKind,
    title: String,
    why: &'static str,
    affected: usize,
    eligible: Option<usize>,
    unit: Unit,
    sample: Option<String>,
    target: ReviewTarget,
    query: Option<&'static str>,
) -> ReviewCandidate {
    ReviewCandidate {
        kind,
        title,
        why,
        affected,
        eligible,
        unit,
        sample,
        signal: kind.signal(),
        target,
        query,
        priority: kind.priority(),
        urls: Vec::new(),
    }
}

#[allow(clippy::too_many_arguments)]
fn push_pages(
    out: &mut Vec<ReviewCandidate>,
    kind: ReviewKind,
    singular: &str,
    plural: &str,
    why: &'static str,
    tally: &Tally,
    eligible: usize,
    target: ReviewTarget,
    query: Option<&'static str>,
) {
    if tally.affected == 0 {
        return;
    }
    let phrase = if tally.affected == 1 {
        format!("1 {singular}")
    } else {
        format!("{} {plural}", tally.affected)
    };
    let mut item = candidate(
        kind,
        phrase,
        why,
        tally.affected,
        Some(eligible),
        Unit::Pages,
        tally.sample.clone(),
        target,
        query,
    );
    item.urls = tally.urls.clone();
    out.push(item);
}

#[allow(clippy::too_many_arguments)]
fn push_field(
    out: &mut Vec<ReviewCandidate>,
    kind: ReviewKind,
    singular: &str,
    plural: &str,
    why: &'static str,
    tally: &Tally,
    eligible: usize,
    target: ReviewTarget,
    query: Option<&'static str>,
) {
    if tally.affected == 0 {
        return;
    }
    let phrase = if tally.affected == 1 {
        format!("1 {singular}")
    } else {
        format!("{} {plural}", tally.affected)
    };
    let mut item = candidate(
        kind,
        phrase,
        why,
        tally.affected,
        Some(eligible),
        Unit::Pages,
        tally.sample.clone(),
        target,
        query,
    );
    item.urls = tally.urls.clone();
    out.push(item);
}

#[allow(clippy::too_many_arguments)]
fn check_rows(
    oc: &OverviewCounts,
    counts: Counts,
    title: &FieldTally,
    description: &FieldTally,
    heading: &H1Tally,
    server: &Tally,
    client: &Tally,
    fetch: &Tally,
    homepage: &Tally,
    noindex: &Tally,
    canonical_elsewhere: &Tally,
    canonical_review: &Tally,
    images: &Tally,
    links: &Tally,
    content_partial: usize,
) -> Vec<CheckRow> {
    let response_note = if homepage.affected > 0 {
        "Homepage error"
    } else if server.affected > 0 {
        "Server errors"
    } else if fetch.affected > 0 {
        "Fetch failures"
    } else if client.affected > 0 {
        "Client errors"
    } else if oc.response_redirect > 0 {
        "Redirects"
    } else {
        ""
    };
    let indexing_note = if noindex.affected > 0 {
        "Noindex"
    } else if canonical_elsewhere.affected > 0 {
        "Canonical elsewhere"
    } else if canonical_review.affected > 0 {
        "Review canonical"
    } else {
        ""
    };
    let image_note = if oc.pages > 0 && oc.images_eligible == 0 {
        "No images"
    } else if images.affected > 0 {
        "Missing alt"
    } else {
        ""
    };
    let link_note = if links.affected > 0 {
        "Broken links"
    } else {
        ""
    };

    let response_signal =
        if homepage.affected + server.affected + fetch.affected + client.affected > 0 {
            Signal::Red
        } else if oc.response_redirect > 0 {
            Signal::Amber
        } else {
            Signal::Muted
        };
    let indexing_signal = if noindex.affected > 0 {
        Signal::Red
    } else if canonical_elsewhere.affected + canonical_review.affected > 0 || content_partial > 0 {
        Signal::Amber
    } else {
        Signal::Muted
    };
    let status_signal = |status: CheckStatus| match status {
        CheckStatus::Findings | CheckStatus::Partial => Signal::Amber,
        CheckStatus::Clean | CheckStatus::NotRun => Signal::Muted,
    };

    let titles_status = check_status(counts.title, oc.titles_eligible, content_partial);
    let descriptions_status = check_status(counts.meta, oc.descriptions_eligible, content_partial);
    let headings_status = check_status(counts.h1, oc.headings_eligible, content_partial);
    let images_status = if oc.pages > 0 && oc.images_eligible == 0 {
        CheckStatus::Clean
    } else {
        check_status(counts.images, oc.images_eligible, content_partial)
    };
    let links_status = check_status(counts.links, oc.links_eligible, content_partial);

    let rows = vec![
        CheckRow {
            group: OverviewGroup::Response,
            status: check_status(counts.response, counts.pages, 0),
            signal: response_signal,
            affected: counts.response,
            eligible: counts.pages,
            partial: 0,
            unit: Unit::Pages,
            note: response_note.into(),
        },
        CheckRow {
            group: OverviewGroup::Indexability,
            status: check_status(oc.indexability, counts.pages, content_partial),
            signal: indexing_signal,
            affected: oc.indexability,
            eligible: counts.pages,
            partial: content_partial,
            unit: Unit::Pages,
            note: indexing_note.into(),
        },
        CheckRow {
            group: OverviewGroup::Titles,
            status: titles_status,
            signal: status_signal(titles_status),
            affected: counts.title,
            eligible: oc.titles_eligible,
            partial: content_partial,
            unit: Unit::Pages,
            note: title.note(),
        },
        CheckRow {
            group: OverviewGroup::Descriptions,
            status: descriptions_status,
            signal: status_signal(descriptions_status),
            affected: counts.meta,
            eligible: oc.descriptions_eligible,
            partial: content_partial,
            unit: Unit::Pages,
            note: description.note(),
        },
        CheckRow {
            group: OverviewGroup::Headings,
            status: headings_status,
            signal: status_signal(headings_status),
            affected: counts.h1,
            eligible: oc.headings_eligible,
            partial: content_partial,
            unit: Unit::Pages,
            note: heading.note(),
        },
        CheckRow {
            group: OverviewGroup::Images,
            status: images_status,
            signal: status_signal(images_status),
            affected: counts.images,
            eligible: oc.images_eligible,
            partial: content_partial,
            unit: Unit::Pages,
            note: image_note.into(),
        },
        CheckRow {
            group: OverviewGroup::Links,
            status: links_status,
            signal: status_signal(links_status),
            affected: counts.links,
            eligible: oc.links_eligible,
            partial: content_partial,
            unit: Unit::Pages,
            note: link_note.into(),
        },
    ];
    rows
}

fn check_status(affected: usize, eligible: usize, partial: usize) -> CheckStatus {
    if affected > 0 {
        CheckStatus::Findings
    } else if partial > 0 {
        CheckStatus::Partial
    } else if eligible == 0 {
        CheckStatus::NotRun
    } else {
        CheckStatus::Clean
    }
}

fn optional_rows(
    state: &State,
    oc: &OverviewCounts,
    accessibility_enabled: bool,
) -> Vec<OptionalRow> {
    let mut rows = Vec::new();
    let status_signal = |status: CheckStatus| match status {
        CheckStatus::Findings | CheckStatus::Partial => Signal::Amber,
        CheckStatus::Clean | CheckStatus::NotRun => Signal::Muted,
    };
    let sf_status = check_status(oc.sitemap_file_findings, oc.sitemap_file_total, 0);
    let sitemap_files = OptionalRow {
        key: "overview-sitemap-files",
        label: "Sitemap files",
        status: sf_status,
        signal: status_signal(sf_status),
        affected: oc.sitemap_file_findings,
        eligible: oc.sitemap_file_total,
        partial: 0,
        unit: Unit::Files,
        note: if oc.sitemap_file_findings > 0 {
            "Could not read".into()
        } else if oc.sitemap_file_total > 0 {
            "Readable".into()
        } else {
            "No sitemap files".into()
        },
        target: (oc.sitemap_file_findings > 0).then_some(ReviewTarget::SitemapFilesFindings),
    };
    rows.push(sitemap_files);

    let su_status = check_status(
        oc.sitemap_url_findings,
        oc.sitemap_checked,
        oc.sitemap_checked_incomplete,
    );
    let sitemap_urls = OptionalRow {
        key: "overview-sitemap-urls",
        label: "Sitemap URLs",
        status: su_status,
        signal: status_signal(su_status),
        affected: oc.sitemap_url_findings,
        eligible: oc.sitemap_checked,
        partial: oc.sitemap_checked_incomplete,
        unit: Unit::Pages,
        note: "Also counted in page checks".into(),
        target: (oc.sitemap_url_findings > 0).then_some(ReviewTarget::SitemapUrlsFindings),
    };
    rows.push(sitemap_urls);

    let sd_status = check_status(
        oc.structured_urls,
        oc.structured_eligible,
        oc.structured_incomplete,
    );
    let structured = OptionalRow {
        key: "overview-structured",
        label: "JSON-LD",
        status: sd_status,
        signal: status_signal(sd_status),
        affected: oc.structured_urls,
        eligible: oc.structured_eligible,
        partial: oc.structured_incomplete,
        unit: Unit::Pages,
        note: if oc.structured_urls > 0 {
            "Syntax or duplicate key".into()
        } else if oc.structured_incomplete > 0 {
            "Inspection incomplete".into()
        } else if oc.structured_eligible > 0 {
            "No findings".into()
        } else {
            "Not run".into()
        },
        target: (oc.structured_urls > 0).then_some(ReviewTarget::StructuredFindings),
    };
    rows.push(structured);

    let accessibility = if accessibility_enabled {
        let note = if oc.accessibility_review_urls > 0 {
            format!("{} need review", oc.accessibility_review_urls)
        } else if oc.accessibility_urls > 0 {
            "Violations".into()
        } else if oc.accessibility_incomplete > 0 {
            "Coverage incomplete".into()
        } else {
            "No automated violations".into()
        };
        let a11y_status = check_status(
            oc.accessibility_urls,
            oc.accessibility_eligible,
            oc.accessibility_incomplete,
        );
        OptionalRow {
            key: "overview-accessibility",
            label: "Accessibility",
            status: a11y_status,
            signal: if oc.accessibility_urls > 0 {
                Signal::Red
            } else {
                status_signal(a11y_status)
            },
            affected: oc.accessibility_urls,
            eligible: oc.accessibility_eligible,
            partial: oc.accessibility_incomplete,
            unit: Unit::Pages,
            note,
            target: (oc.accessibility_urls > 0).then_some(ReviewTarget::AccessibilityFindings),
        }
    } else {
        OptionalRow {
            key: "overview-accessibility",
            label: "Accessibility",
            status: CheckStatus::NotRun,
            signal: Signal::Muted,
            affected: 0,
            eligible: 0,
            partial: 0,
            unit: Unit::Pages,
            note: if state
                .run
                .as_ref()
                .is_some_and(|run| run.rendering == RenderMode::Browser)
            {
                "Off in this run".into()
            } else {
                "Requires Browser capture".into()
            },
            target: None,
        }
    };
    rows.push(accessibility);

    let content_status = |affected: usize, eligible: usize, note: &str| match state.content_phase {
        ContentPhase::Ready => {
            if affected > 0 {
                (CheckStatus::Findings, "Review pairs".to_string())
            } else if eligible > 0 {
                (CheckStatus::Clean, "No pairs".to_string())
            } else {
                (CheckStatus::NotRun, "Not enough text".to_string())
            }
        }
        ContentPhase::Preparing | ContentPhase::Running => {
            (CheckStatus::Partial, "Running".to_string())
        }
        ContentPhase::Cancelled | ContentPhase::Failed => {
            (CheckStatus::Partial, "Did not finish".to_string())
        }
        ContentPhase::Idle => (CheckStatus::NotRun, note.to_string()),
    };
    let (same_status, same_note) =
        content_status(oc.content_same_urls, oc.content_exact_eligible, "Not run");
    rows.push(OptionalRow {
        key: "overview-content-same",
        label: "Same-text pages",
        status: same_status,
        signal: status_signal(same_status),
        affected: oc.content_same_urls,
        eligible: oc.content_exact_eligible,
        partial: 0,
        unit: Unit::Pages,
        note: same_note,
        target: (oc.content_same_urls > 0).then_some(ReviewTarget::DuplicateSame),
    });
    let (similar_status, similar_note) =
        content_status(oc.content_similar_urls, oc.content_near_eligible, "Not run");
    rows.push(OptionalRow {
        key: "overview-content-similar",
        label: "Similar pages",
        status: similar_status,
        signal: status_signal(similar_status),
        affected: oc.content_similar_urls,
        eligible: oc.content_near_eligible,
        partial: 0,
        unit: Unit::Pages,
        note: similar_note,
        target: (oc.content_similar_urls > 0).then_some(ReviewTarget::DuplicateSimilar),
    });

    let link_checks = if state.run.as_ref().is_some_and(|run| run.check_links) {
        let total = state.link_check_total;
        let status = if oc.link_findings > 0 {
            CheckStatus::Findings
        } else if oc.link_incomplete > 0 {
            CheckStatus::Partial
        } else if total == 0 {
            CheckStatus::NotRun
        } else {
            CheckStatus::Clean
        };
        OptionalRow {
            key: "overview-optional-link-checks",
            label: "Link checks",
            status,
            signal: status_signal(status),
            affected: oc.link_findings,
            eligible: 0,
            partial: oc.link_incomplete,
            unit: Unit::Occurrences,
            note: if oc.link_incomplete > 0 {
                format!("{} unchecked", oc.link_incomplete)
            } else if total > 0 {
                format!("{} destinations", total)
            } else {
                "No destinations".into()
            },
            target: if oc.link_findings > 0 {
                Some(ReviewTarget::LinkEvidenceFindings)
            } else if oc.link_incomplete > 0 {
                Some(ReviewTarget::LinkEvidenceIncomplete)
            } else {
                None
            },
        }
    } else {
        OptionalRow {
            key: "overview-optional-link-checks",
            label: "Link checks",
            status: CheckStatus::NotRun,
            signal: Signal::Muted,
            affected: 0,
            eligible: 0,
            partial: 0,
            unit: Unit::Occurrences,
            note: "Off in this run".into(),
            target: None,
        }
    };
    rows.push(link_checks);

    let aeo_files = if state.robots_txt.is_some() || state.llms_txt.is_some() {
        let mut parts = Vec::new();
        let mut findings = 0usize;
        let mut primary_issue = None;
        let mut blocked_training = 0usize;
        let mut blocked_user_fetch = 0usize;
        if let Some(robots_txt) = state.robots_txt.as_deref() {
            let report = audit_robots_for_state(state, robots_txt);
            let blocked = report.blocked_search_bots().len();
            blocked_training = report.blocked_training_bots().len();
            let matrix = audit_robots_matrix_for_state(state, robots_txt);
            blocked_user_fetch = matrix
                .blocked_in_group(calmtoad::ai_checks::BotPurposeGroup::UserFetch)
                .len();
            if blocked > 0 {
                findings += 1;
                primary_issue = Some(ReviewKind::AiSearchBotsBlocked);
                parts.push(format!(
                    "{blocked} AI search {} blocked",
                    if blocked == 1 { "bot" } else { "bots" }
                ));
            } else {
                parts.push("AI search bots allowed".into());
            }
            if blocked_training > 0 {
                parts.push(format!(
                    "{blocked_training} AI training {} blocked",
                    if blocked_training == 1 { "bot" } else { "bots" }
                ));
            }
            if blocked_user_fetch > 0 {
                parts.push(format!(
                    "{blocked_user_fetch} AI user-fetch {} blocked",
                    if blocked_user_fetch == 1 {
                        "bot"
                    } else {
                        "bots"
                    }
                ));
            }
        }
        if let Some(llms) = state.llms_txt.as_ref() {
            match llms {
                calmtoad::aeo::LlmsTxtStatus::Present { bytes } => {
                    parts.push(format!("/llms.txt present ({bytes} B)"));
                }
                calmtoad::aeo::LlmsTxtStatus::Missing => {
                    findings += 1;
                    primary_issue.get_or_insert(ReviewKind::LlmsTxt);
                    parts.push("/llms.txt missing".into());
                }
                calmtoad::aeo::LlmsTxtStatus::Error { status } => {
                    findings += 1;
                    primary_issue.get_or_insert(ReviewKind::LlmsTxt);
                    parts.push(format!("/llms.txt HTTP {status}"));
                }
            }
        }
        let status = if findings > 0 {
            CheckStatus::Findings
        } else {
            CheckStatus::Clean
        };
        let target = primary_issue
            .or_else(|| (blocked_training > 0).then_some(ReviewKind::AiTrainingBotsBlocked))
            .or_else(|| (blocked_user_fetch > 0).then_some(ReviewKind::AiUserFetchBotsBlocked))
            .map(ReviewTarget::Issue);
        OptionalRow {
            key: "overview-aeo-files",
            label: "AI crawler files",
            status,
            signal: status_signal(status),
            affected: findings,
            eligible: usize::from(state.robots_txt.is_some())
                + usize::from(state.llms_txt.is_some()),
            partial: 0,
            unit: Unit::Files,
            note: parts.join(" · "),
            target,
        }
    } else {
        OptionalRow {
            key: "overview-aeo-files",
            label: "AI crawler files",
            status: CheckStatus::NotRun,
            signal: Signal::Muted,
            affected: 0,
            eligible: 0,
            partial: 0,
            unit: Unit::Files,
            note: "Not probed in this run".into(),
            target: None,
        }
    };
    rows.push(aeo_files);

    let ai_directive_status = check_status(
        oc.ai_directive_pages,
        oc.ai_snippet_eligible,
        oc.ai_snippet_partial,
    );
    let mut directive_parts = Vec::new();
    if oc.ai_snippet_blocked > 0 {
        directive_parts.push(format!(
            "{} {} AI snippets",
            oc.ai_snippet_blocked,
            if oc.ai_snippet_blocked == 1 {
                "page blocks"
            } else {
                "pages block"
            }
        ));
    }
    if oc.ai_copilot_limited > 0 {
        directive_parts.push(format!(
            "{} {} AI answers or archiving",
            oc.ai_copilot_limited,
            if oc.ai_copilot_limited == 1 {
                "page limits"
            } else {
                "pages limit"
            }
        ));
    }
    let ai_directive_note = if !directive_parts.is_empty() {
        directive_parts.join(" · ")
    } else if oc.ai_snippet_partial > 0 {
        "Coverage incomplete".into()
    } else if oc.ai_snippet_eligible > 0 {
        "No blocking directives".into()
    } else {
        "Not run".into()
    };
    let ai_directive_target = if oc.ai_snippet_blocked > 0 {
        Some(ReviewTarget::Issue(ReviewKind::AiSnippetBlocked))
    } else if oc.ai_copilot_limited > 0 {
        Some(ReviewTarget::Issue(ReviewKind::AiCopilotLimited))
    } else {
        None
    };
    rows.push(OptionalRow {
        key: "overview-ai-directives",
        label: "AI snippet & archive directives",
        status: ai_directive_status,
        signal: status_signal(ai_directive_status),
        affected: oc.ai_directive_pages,
        eligible: oc.ai_snippet_eligible,
        partial: oc.ai_snippet_partial,
        unit: Unit::Pages,
        note: ai_directive_note,
        target: ai_directive_target,
    });

    let ai_injection_status = check_status(
        oc.ai_injection_pages,
        oc.ai_injection_eligible,
        oc.ai_injection_partial,
    );
    let ai_injection_note = if oc.ai_injection_pages > 0 {
        format!(
            "{} {} hidden AI instruction-like text",
            oc.ai_injection_pages,
            if oc.ai_injection_pages == 1 {
                "page with"
            } else {
                "pages with"
            }
        )
    } else if oc.ai_injection_partial > 0 {
        "Coverage incomplete".into()
    } else if oc.ai_injection_eligible > 0 {
        "No hidden instructions detected".into()
    } else {
        "Not run".into()
    };
    rows.push(OptionalRow {
        key: "overview-ai-injection",
        label: "Hidden AI instructions",
        status: ai_injection_status,
        signal: status_signal(ai_injection_status),
        affected: oc.ai_injection_pages,
        eligible: oc.ai_injection_eligible,
        partial: oc.ai_injection_partial,
        unit: Unit::Pages,
        note: ai_injection_note,
        target: (oc.ai_injection_pages > 0)
            .then_some(ReviewTarget::Issue(ReviewKind::AiHiddenPromptInjection)),
    });
    rows
}

/// Evaluate `robots.txt` AI search and training bot access using `KEY_PATHS` plus unique
/// top-level paths discovered in the current crawl.
pub(super) fn audit_robots_for_state(
    state: &State,
    robots_txt: &str,
) -> calmtoad::aeo::RobotsAiReport {
    let paths = calmtoad::aeo::ai_bot_audit_paths(state.pages.iter().map(|p| p.url.as_str()));
    calmtoad::aeo::audit_robots_ai_bots(robots_txt, &paths)
}

/// Per-bot robots.txt AI matrix (search & answers, user-fetch, model training) with deciding
/// rules, evaluated on the key paths plus crawled top-level paths.
pub(super) fn audit_robots_matrix_for_state(
    state: &State,
    robots_txt: &str,
) -> calmtoad::ai_checks::RobotsMatrix {
    let paths = calmtoad::aeo::ai_bot_audit_paths(state.pages.iter().map(|p| p.url.as_str()));
    calmtoad::ai_checks::audit_robots_matrix(robots_txt, &paths)
}

fn coverage_rows(state: &State, oc: &OverviewCounts, content_partial: usize) -> Vec<CoverageRow> {
    let mut rows = Vec::new();
    let page_limit = state
        .run
        .as_ref()
        .map(|run| run.limits.max_pages)
        .unwrap_or(state.max_pages);
    let reason = match state.phase {
        RunPhase::Limited => "page limit",
        RunPhase::Stopped => "crawl stopped",
        RunPhase::Failed | RunPhase::Blocked => "crawl ended early",
        _ if state.phase.active() => "crawl still running",
        _ => "not reached",
    };
    if oc.sitemap_not_reached > 0 {
        rows.push(CoverageRow {
            key: "overview-sitemap-not-reached",
            label: if oc.sitemap_total > 0 {
                format!(
                    "{} of {} sitemap URLs not reached",
                    oc.sitemap_not_reached, oc.sitemap_total
                )
            } else {
                format!("{} sitemap URLs not reached", oc.sitemap_not_reached)
            },
            reason: reason.into(),
            target: Some(ReviewTarget::SitemapUrlsIncomplete),
            adjust_limit: matches!(state.phase, RunPhase::Limited),
            signal: Signal::Amber,
        });
    } else if matches!(state.phase, RunPhase::Limited) {
        rows.push(CoverageRow {
            key: "overview-page-limit",
            label: format!("Crawl stopped at the {page_limit}-page limit"),
            reason: "later URLs were not reached".into(),
            target: None,
            adjust_limit: true,
            signal: Signal::Amber,
        });
    }
    if oc.response_rate_limited > 0 {
        let pages = if oc.response_rate_limited == 1 {
            "page".to_string()
        } else {
            format!("{} pages", oc.response_rate_limited)
        };
        rows.push(CoverageRow {
            key: "overview-rate-limited",
            label: format!("{pages} rate limited by the server (HTTP 429)"),
            reason: format!(
                "{pages} rate limited by the server (HTTP 429) and could not be checked; the URL is unverified, not broken"
            ),
            target: Some(ReviewTarget::Response),
            adjust_limit: false,
            signal: Signal::Amber,
        });
    }
    if oc.sitemap_blocked > 0 {
        rows.push(CoverageRow {
            key: "overview-sitemap-blocked",
            label: format!(
                "{} sitemap {} blocked by robots.txt",
                oc.sitemap_blocked,
                if oc.sitemap_blocked == 1 {
                    "URL"
                } else {
                    "URLs"
                }
            ),
            reason: "robots.txt".into(),
            target: Some(ReviewTarget::SitemapUrlsIncomplete),
            adjust_limit: false,
            signal: Signal::Amber,
        });
    }
    if oc.sitemap_skipped > 0 {
        rows.push(CoverageRow {
            key: "overview-sitemap-skipped",
            label: format!(
                "{} sitemap {} skipped",
                oc.sitemap_skipped,
                if oc.sitemap_skipped == 1 {
                    "URL"
                } else {
                    "URLs"
                }
            ),
            reason: "out of scope or invalid".into(),
            target: Some(ReviewTarget::SitemapUrlsIncomplete),
            adjust_limit: false,
            signal: Signal::Muted,
        });
    }
    if oc.sitemap_checked_incomplete > 0 {
        rows.push(CoverageRow {
            key: "overview-sitemap-incomplete",
            label: format!(
                "{} checked sitemap {} incomplete evidence",
                oc.sitemap_checked_incomplete,
                if oc.sitemap_checked_incomplete == 1 {
                    "URL has"
                } else {
                    "URLs have"
                }
            ),
            reason: "capture did not finish".into(),
            target: Some(ReviewTarget::SitemapUrlsIncomplete),
            adjust_limit: false,
            signal: Signal::Amber,
        });
    }
    if content_partial > 0 {
        rows.push(CoverageRow {
            key: "overview-incomplete",
            label: format!(
                "{} {} did not finish capture or read",
                content_partial,
                if content_partial == 1 {
                    "page"
                } else {
                    "pages"
                }
            ),
            reason: "content checks withheld".into(),
            target: Some(ReviewTarget::InternalIncomplete),
            adjust_limit: false,
            signal: Signal::Amber,
        });
    }
    if oc.structured_incomplete > 0 && !state.phase.active() {
        rows.push(CoverageRow {
            key: "overview-structured-incomplete",
            label: format!(
                "{} {} incomplete JSON-LD coverage",
                oc.structured_incomplete,
                if oc.structured_incomplete == 1 {
                    "URL has"
                } else {
                    "URLs have"
                }
            ),
            reason: "inspection did not finish".into(),
            target: Some(ReviewTarget::StructuredIncomplete),
            adjust_limit: false,
            signal: Signal::Amber,
        });
    }
    if oc.accessibility_incomplete > 0 && !state.phase.active() {
        rows.push(CoverageRow {
            key: "overview-accessibility-incomplete",
            label: format!(
                "{} {} incomplete accessibility coverage",
                oc.accessibility_incomplete,
                if oc.accessibility_incomplete == 1 {
                    "URL has"
                } else {
                    "URLs have"
                }
            ),
            reason: "audit did not finish".into(),
            target: Some(ReviewTarget::AccessibilityIncomplete),
            adjust_limit: false,
            signal: Signal::Amber,
        });
    }
    if matches!(state.phase, RunPhase::Stopped) && oc.sitemap_not_reached == 0 {
        rows.push(CoverageRow {
            key: "overview-stopped",
            label: "Crawl stopped before it finished".into(),
            reason: "later URLs were not reached".into(),
            target: None,
            adjust_limit: false,
            signal: Signal::Amber,
        });
    }
    if matches!(state.phase, RunPhase::Failed | RunPhase::Blocked) {
        rows.push(CoverageRow {
            key: "overview-failed",
            label: "The crawl ended before its checks finished".into(),
            reason: "results are partial".into(),
            target: None,
            adjust_limit: false,
            signal: Signal::Amber,
        });
    }
    if let Some(partial) = &state.sitemap.partial {
        rows.push(CoverageRow {
            key: "overview-sitemap-partial",
            label: "Sitemap discovery stopped early".into(),
            reason: partial.clone(),
            target: Some(ReviewTarget::SitemapUrlsAll),
            adjust_limit: false,
            signal: Signal::Amber,
        });
    }
    match state.content_phase {
        ContentPhase::Cancelled | ContentPhase::Failed => rows.push(CoverageRow {
            key: "overview-content-incomplete",
            label: "Content comparison did not finish".into(),
            reason: "duplicate-content coverage is partial".into(),
            target: Some(ReviewTarget::DuplicateNotCompared),
            adjust_limit: false,
            signal: Signal::Amber,
        }),
        ContentPhase::Ready
            if state
                .content_analysis
                .as_deref()
                .is_some_and(|analysis| !analysis.coverage.limited_reasons.is_empty()) =>
        {
            rows.push(CoverageRow {
                key: "overview-content-limited",
                label: "Content comparison hit a limit".into(),
                reason: state
                    .content_analysis
                    .as_deref()
                    .and_then(|analysis| analysis.coverage.limited_reasons.first())
                    .cloned()
                    .unwrap_or_else(|| "documented bound".into()),
                target: Some(ReviewTarget::DuplicateNotCompared),
                adjust_limit: false,
                signal: Signal::Amber,
            });
        }
        _ => {}
    }
    if state.run.as_ref().is_some_and(|run| run.check_links)
        && !state.phase.active()
        && state.link_check_total > state.link_check_done
    {
        let remaining = state.link_check_total - state.link_check_done;
        rows.push(CoverageRow {
            key: "overview-link-checks",
            label: format!(
                "{} of {} link destinations not checked",
                remaining, state.link_check_total
            ),
            reason: "optional checks did not finish".into(),
            target: Some(ReviewTarget::LinkEvidenceIncomplete),
            adjust_limit: false,
            signal: Signal::Muted,
        });
    }
    rows
}

#[cfg(test)]
mod tests {
    use super::*;

    fn page(url: &str, title: &str, meta: &str, h1: &str) -> Page {
        let mut page = crawl::sample_pages()
            .into_iter()
            .nth(3)
            .expect("clean sample page");
        page.url = url.into();
        page.title = title.into();
        page.meta_description = meta.into();
        page.h1s = vec![h1.into()];
        page.canonical = url.into();
        page.links = Arc::new(Vec::new());
        page.images = 0;
        page.images_missing_alt = 0;
        page.indexability = super::super::scene_complete_assessment(&page);
        page
    }

    fn title(n: usize) -> String {
        format!("Page {n} of the calm crawl guide")
    }

    fn meta(n: usize) -> String {
        format!(
            "Page {n} explains how the crawl reads titles, links, images and responses without guessing."
        )
    }

    fn capped_fixture() -> State {
        let mut state = init();
        let mut pages = Vec::new();
        for n in 1..=40 {
            let url = if n == 1 {
                "https://example.com/".to_string()
            } else {
                format!("https://example.com/page-{n}")
            };
            let page_title = if n <= 11 { String::new() } else { title(n) };
            let page_meta = if (12..=13).contains(&n) {
                String::new()
            } else {
                meta(n)
            };
            pages.push(page(
                &url,
                &page_title,
                &page_meta,
                &format!("Page {n}: what this crawl found"),
            ));
        }
        install_sample_content(&mut pages);
        state.pages = pages;
        state.audit = Arc::new(Audit::from_pages(&state.pages));
        state.run = Some(RunContext {
            seed: "https://example.com/".into(),
            host: "example.com".into(),
            limits: Limits {
                max_pages: 40,
                max_depth: 3,
            },
            rendering: RenderMode::Html,
            sitemaps: true,
            check_links: false,
            accessibility: false,
            started_utc: String::new(),
            extraction_rules: Vec::new(),
            list_total: 0,
        });
        state.phase = RunPhase::Limited;
        state.max_pages = 40;
        state.sitemap.discovery_done = true;
        for n in 1..=40 {
            state.sitemap.insert_url(SitemapUrl {
                url: format!("https://example.com/page-{n}"),
                state: UrlState::Checked,
                ..SitemapUrl::default()
            });
        }
        for n in 1..=81 {
            state.sitemap.insert_url(SitemapUrl {
                url: format!("https://example.com/later-{n}"),
                state: UrlState::NotChecked,
                ..SitemapUrl::default()
            });
        }
        state
    }

    #[test]
    fn capped_fixture_has_truthful_counts_and_denominators() {
        let state = capped_fixture();
        let (_, counts, model) = build(&state, false);
        assert_eq!(counts.pages, 40);
        assert_eq!(counts.titles, 11);
        assert_eq!(counts.descriptions, 2);
        assert_eq!(counts.titles_eligible, 40);
        assert_eq!(counts.sitemap_not_reached, 81);
        assert_eq!(counts.sitemap_total, 121);
        assert_eq!(model.review[0].kind, ReviewKind::MissingTitle);
        assert_eq!(model.review[0].count_text(), "11 of 40 pages");
        assert_eq!(model.review[1].kind, ReviewKind::MissingMeta);
        assert_eq!(model.review[1].count_text(), "2 of 40 pages");
        assert_eq!(
            model.coverage[0].label,
            "81 of 121 sitemap URLs not reached"
        );
        assert_eq!(model.coverage[0].reason, "page limit");
        assert!(model.coverage[0].adjust_limit);
    }

    #[test]
    fn homepage_server_error_outranks_title_and_meta_findings() {
        let mut state = capped_fixture();
        state.phase = RunPhase::Completed;
        if let Some(page) = state.pages.first_mut() {
            page.status = 500;
            page.indexability = super::super::scene_complete_assessment(page);
        }
        state.audit = Arc::new(Audit::from_pages(&state.pages));
        let (_, counts, model) = build(&state, false);
        assert_eq!(counts.response, 1);
        assert_eq!(model.review[0].kind, ReviewKind::HomepageError);
        assert_eq!(model.review[0].title, "Homepage returned a 500");
        assert_eq!(model.review[1].kind, ReviewKind::MissingTitle);
        assert_eq!(model.review[2].kind, ReviewKind::MissingMeta);
        assert!(model.review[0].priority > model.review[1].priority);
        assert!(model.review[1].priority > model.review[2].priority);
    }

    #[test]
    fn rate_limited_pages_are_coverage_not_client_errors() {
        let mut state = capped_fixture();
        state.phase = RunPhase::Completed;
        for page in state.pages.iter_mut().take(2) {
            page.status = 429;
            page.indexability = super::super::scene_complete_assessment(page);
        }
        state.audit = Arc::new(Audit::from_pages(&state.pages));
        let (_, counts, model) = build(&state, false);
        assert_eq!(counts.response, 0, "429 pages are not client errors");
        assert!(
            !model
                .review
                .iter()
                .any(|item| item.kind == ReviewKind::ClientError),
            "a throttled page must not be a fix-first client error"
        );
        let row = model
            .coverage
            .iter()
            .find(|row| row.key == "overview-rate-limited")
            .expect("rate-limited pages appear in coverage");
        assert!(
            row.reason
                .contains("2 pages rate limited by the server (HTTP 429)"),
            "unexpected reason: {:?}",
            row.reason
        );
        assert!(!model.coverage_complete);
    }

    #[test]
    fn clean_crawl_distinguishes_clean_from_not_run() {
        let mut state = capped_fixture();
        state.phase = RunPhase::Completed;
        for (index, page) in state.pages.iter_mut().enumerate() {
            let n = index + 1;
            page.title = title(n);
            page.meta_description = meta(n);
            page.images = 1;
            page.images_missing_alt = 0;
        }
        state.audit = Arc::new(Audit::from_pages(&state.pages));
        state.sitemap.urls.clear();
        state.content_phase = ContentPhase::Ready;
        let (_, counts, model) = build(&state, false);
        assert_eq!(counts.titles, 0);
        assert_eq!(counts.descriptions, 0);
        assert!(model.review.is_empty());
        assert_eq!(model.finding_checks, 0);
        assert!(model.clean_checks >= 7);
        let accessibility = model
            .optional
            .iter()
            .find(|row| row.label == "Accessibility")
            .expect("accessibility row");
        assert_eq!(accessibility.status, CheckStatus::NotRun);
        let link_checks = model
            .optional
            .iter()
            .find(|row| row.label == "Link checks")
            .expect("link checks row");
        assert_eq!(link_checks.status, CheckStatus::NotRun);
    }

    #[test]
    fn coverage_labels_agree_with_a_single_sitemap_url() {
        let mut state = capped_fixture();
        state.sitemap.insert_url(SitemapUrl {
            url: "https://example.com/blocked".into(),
            state: UrlState::Blocked,
            ..SitemapUrl::default()
        });
        state.sitemap.insert_url(SitemapUrl {
            url: "https://example.com/skipped".into(),
            state: UrlState::Skipped,
            ..SitemapUrl::default()
        });
        let (_, _, model) = build(&state, false);
        assert!(
            model
                .coverage
                .iter()
                .any(|row| row.label == "1 sitemap URL blocked by robots.txt")
        );
        assert!(
            model
                .coverage
                .iter()
                .any(|row| row.label == "1 sitemap URL skipped")
        );
    }

    #[test]
    fn affected_counts_never_print_a_smaller_denominator() {
        let candidate = candidate(
            ReviewKind::Structured,
            "3 pages have a JSON-LD finding".into(),
            "Malformed JSON-LD cannot be parsed.",
            3,
            Some(2),
            Unit::Pages,
            None,
            ReviewTarget::StructuredFindings,
            None,
        );
        assert_eq!(candidate.count_text(), "3 pages");

        let check = CheckRow {
            group: OverviewGroup::Titles,
            status: CheckStatus::Findings,
            signal: Signal::Amber,
            affected: 3,
            eligible: 2,
            partial: 1,
            unit: Unit::Pages,
            note: "Missing".into(),
        };
        assert_eq!(check.count_text(), "3 pages");

        let optional = OptionalRow {
            key: "overview-structured",
            label: "JSON-LD",
            status: CheckStatus::Findings,
            signal: Signal::Amber,
            affected: 3,
            eligible: 2,
            partial: 1,
            unit: Unit::Pages,
            note: String::new(),
            target: Some(ReviewTarget::StructuredFindings),
        };
        assert_eq!(optional.count_text(), "3 pages");
    }

    #[test]
    fn coverage_separates_not_reached_from_sitemap_findings() {
        let mut state = capped_fixture();
        state.sitemap.files.push(SitemapFile {
            url: "https://example.com/broken-sitemap.xml".into(),
            state: FileState::Error,
            status: 404,
            issue: "Not found".into(),
            ..SitemapFile::default()
        });
        let mut listed = SitemapUrl {
            url: "https://example.com/listed-with-finding".into(),
            state: UrlState::Checked,
            status: 500,
            content_type: "text/html".into(),
            ..SitemapUrl::default()
        };
        listed
            .assessment
            .findings
            .push(calmtoad::indexability::Finding {
                code: FindingCode::HttpError,
                severity: Severity::Issue,
                text: "500 Server error".into(),
                guidance: String::new(),
            });
        listed.assessment.label = Label::HttpError;
        state.sitemap.insert_url(listed);
        let (_, counts, model) = build(&state, false);
        assert_eq!(counts.sitemap_file_findings, 1);
        assert_eq!(counts.sitemap_url_findings, 1);
        assert!(
            model
                .coverage
                .iter()
                .all(|row| row.key != "overview-sitemap-files"),
            "file findings are observed issues, not coverage gaps"
        );
        assert!(
            model
                .optional
                .iter()
                .any(|row| row.label == "Sitemap files" && row.status == CheckStatus::Findings)
        );
        assert!(
            model
                .coverage
                .iter()
                .any(|row| row.key == "overview-sitemap-not-reached")
        );
    }

    fn issue(kind: ReviewKind, affected: usize, eligible: usize) -> ReviewCandidate {
        candidate(
            kind,
            format!("{affected} pages"),
            "why",
            affected,
            Some(eligible),
            Unit::Pages,
            None,
            ReviewTarget::H1,
            None,
        )
    }

    #[test]
    fn a_finding_on_nearly_every_page_reads_as_one_template_fix() {
        assert!(issue(ReviewKind::MultipleH1, 30, 31).site_wide());
        assert!(issue(ReviewKind::TitleTooLong, 8, 10).site_wide());
        assert!(
            !issue(ReviewKind::MultipleH1, 7, 10).site_wide(),
            "70% is not site-wide"
        );
        assert!(
            !issue(ReviewKind::MultipleH1, 4, 4).site_wide(),
            "too few pages to call it"
        );
        assert!(
            !issue(ReviewKind::ServerError, 40, 40).site_wide(),
            "server failures are not fixed in a page template"
        );
    }

    #[test]
    fn issue_tiers_follow_signal_and_priority() {
        assert_eq!(ReviewKind::HomepageError.tier(), IssueTier::FixFirst);
        assert_eq!(ReviewKind::Noindex.tier(), IssueTier::FixFirst);
        assert_eq!(ReviewKind::DuplicateTitle.tier(), IssueTier::FixNext);
        assert_eq!(ReviewKind::MultipleH1.tier(), IssueTier::FixNext);
        assert_eq!(ReviewKind::TitleTooLong.tier(), IssueTier::Polish);
        assert_eq!(ReviewKind::MissingAlt.tier(), IssueTier::Polish);
        assert_eq!(ReviewKind::Redirect.tier(), IssueTier::Polish);
    }

    #[test]
    fn every_review_kind_has_fix_steps() {
        for kind in [
            ReviewKind::HomepageError,
            ReviewKind::ServerError,
            ReviewKind::FetchFailure,
            ReviewKind::ClientError,
            ReviewKind::SitemapFile,
            ReviewKind::Noindex,
            ReviewKind::Accessibility,
            ReviewKind::CanonicalElsewhere,
            ReviewKind::CanonicalReview,
            ReviewKind::MissingTitle,
            ReviewKind::DuplicateTitle,
            ReviewKind::MissingMeta,
            ReviewKind::DuplicateMeta,
            ReviewKind::BrokenLinks,
            ReviewKind::MissingH1,
            ReviewKind::MultipleH1,
            ReviewKind::DuplicateH1,
            ReviewKind::Structured,
            ReviewKind::ContentSame,
            ReviewKind::ContentSimilar,
            ReviewKind::LinkFinding,
            ReviewKind::TitleTooLong,
            ReviewKind::TitleTooShort,
            ReviewKind::MetaTooLong,
            ReviewKind::MetaTooShort,
            ReviewKind::MissingAlt,
            ReviewKind::Redirect,
        ] {
            assert!(!kind.fix().is_empty(), "{kind:?} has no fix steps");
        }
    }

    #[test]
    fn check_row_note_names_every_contributing_subtype() {
        assert_eq!(
            subtype_note(&[(14, "Too long"), (5, "Too short")]),
            "Too long +1 more"
        );
        assert_eq!(
            subtype_note(&[(0, "Missing"), (3, "Duplicate")]),
            "Duplicate"
        );
        assert_eq!(subtype_note(&[(0, "Missing")]), "");
    }

    #[test]
    fn review_items_carry_their_affected_urls() {
        let mut state = init();
        load_sample(&mut state);
        let (_, _, model) = build(&state, false);
        let duplicate = model
            .review
            .iter()
            .find(|item| item.kind == ReviewKind::DuplicateTitle)
            .expect("the sample shares a title");
        assert_eq!(duplicate.urls.len(), duplicate.affected);
        assert!(
            duplicate
                .urls
                .iter()
                .any(|url| url == "https://example.com/pricing")
        );
    }

    #[test]
    fn check_row_signals_distinguish_blocking_warnings_and_clean() {
        let mut state = init();
        load_sample(&mut state);
        let (_, _, model) = build(&state, false);
        let signal_of = |group: OverviewGroup| {
            model
                .checks
                .iter()
                .find(|row| row.group == group)
                .expect("core check row exists")
                .signal
        };
        assert_eq!(
            signal_of(OverviewGroup::Response),
            Signal::Red,
            "server/client errors make Response red"
        );
        assert_eq!(
            signal_of(OverviewGroup::Indexability),
            Signal::Red,
            "noindex makes Indexing and canonical red"
        );
        assert_eq!(
            signal_of(OverviewGroup::Titles),
            Signal::Amber,
            "title findings stay amber"
        );

        let mut clean = init();
        super::super::scene_overview_clean(&mut clean);
        let (_, _, clean_model) = build(&clean, false);
        assert!(
            clean_model
                .checks
                .iter()
                .all(|row| row.signal == Signal::Muted),
            "clean checks carry a muted signal"
        );
    }

    #[test]
    fn route_cluster_detects_shared_prefix_when_not_site_wide() {
        let item = ReviewCandidate {
            kind: ReviewKind::MissingTitle,
            title: "4 pages have no title".into(),
            why: "Search results show a title the crawler could not read.",
            affected: 4,
            eligible: Some(20),
            unit: Unit::Pages,
            sample: Some("https://example.com/blog/one".into()),
            signal: Signal::Amber,
            target: ReviewTarget::Titles,
            query: Some("Missing"),
            priority: 65,
            urls: vec![
                "https://example.com/blog/one".into(),
                "https://example.com/blog/two".into(),
                "https://example.com/blog/three".into(),
                "https://example.com/pricing".into(),
            ],
        };
        assert!(!item.site_wide());
        let cluster = item.route_cluster().expect("3 of 4 URLs share /blog/*");
        assert_eq!(cluster.prefix, "/blog/*");
        assert_eq!(cluster.count, 3);
        assert_eq!(cluster.total, 4);
    }

    fn orphan_run_state(seed: &str, pages: Vec<Page>, sitemap_entries: Vec<SitemapUrl>) -> State {
        let mut state = init();
        state.pages = pages;
        state.audit = Arc::new(Audit::from_pages(&state.pages));
        let host = url::Url::parse(seed)
            .ok()
            .and_then(|u| u.host_str().map(str::to_string))
            .unwrap_or_else(|| "example.com".into());
        state.run = Some(RunContext {
            seed: seed.into(),
            host,
            limits: Limits {
                max_pages: 40,
                max_depth: 3,
            },
            rendering: RenderMode::Html,
            sitemaps: true,
            check_links: false,
            accessibility: false,
            started_utc: String::new(),
            extraction_rules: Vec::new(),
            list_total: 0,
        });
        state.phase = RunPhase::Completed;
        state.sitemap.discovery_done = true;
        for entry in sitemap_entries {
            state.sitemap.insert_url(entry);
        }
        state
    }

    #[test]
    fn orphan_check_flags_sitemap_only_page_and_ignores_linked_and_unvisited() {
        let mut home = page("https://example.com/", &title(1), &meta(1), "Home");
        home.depth = 0;
        home.links = Arc::new(vec!["https://example.com/about".into()]);

        let mut about = page("https://example.com/about", &title(2), &meta(2), "About");
        about.depth = 1;
        about.links = Arc::new(vec!["https://example.com/".into()]);

        // Sitemap-only pages enter the crawl queue at depth 0.
        let mut orphan = page("https://example.com/orphan", &title(3), &meta(3), "Orphan");
        orphan.depth = 0;

        let sitemap = vec![
            SitemapUrl {
                url: "https://example.com/".into(),
                state: UrlState::Checked,
                ..SitemapUrl::default()
            },
            SitemapUrl {
                url: "https://example.com/about".into(),
                state: UrlState::Checked,
                ..SitemapUrl::default()
            },
            SitemapUrl {
                url: "https://example.com/orphan".into(),
                state: UrlState::Checked,
                ..SitemapUrl::default()
            },
            // Unvisited sitemap URL when the crawl hits the page limit.
            SitemapUrl {
                url: "https://example.com/over-limit".into(),
                state: UrlState::NotChecked,
                issue: "Page limit".into(),
                ..SitemapUrl::default()
            },
        ];

        let state = orphan_run_state("https://example.com/", vec![home, about, orphan], sitemap);
        let (_, _, model) = build(&state, false);
        let item = model
            .review
            .iter()
            .find(|item| item.kind == ReviewKind::OrphanPage)
            .expect("sitemap-only page at depth 0 should be flagged as an orphan");
        assert_eq!(item.affected, 1);
        assert_eq!(item.urls, vec!["https://example.com/orphan".to_string()]);
    }

    #[test]
    fn orphan_check_excludes_seed_url_even_with_zero_inbound_links() {
        let mut home = page("https://example.com/", &title(1), &meta(1), "Home");
        home.depth = 0;
        home.links = Arc::new(vec!["https://example.com/about".into()]);

        // About does not link back to the homepage, so the homepage has 0 inbound links.
        let mut about = page("https://example.com/about", &title(2), &meta(2), "About");
        about.depth = 1;

        let sitemap = vec![
            SitemapUrl {
                url: "https://example.com/".into(),
                state: UrlState::Checked,
                ..SitemapUrl::default()
            },
            SitemapUrl {
                url: "https://example.com/about".into(),
                state: UrlState::Checked,
                ..SitemapUrl::default()
            },
        ];

        // Even an unnormalized seed without a trailing slash matches the normalized homepage URL.
        let state = orphan_run_state("https://example.com", vec![home, about], sitemap);
        let (_, _, model) = build(&state, false);
        assert!(
            !model
                .review
                .iter()
                .any(|item| item.kind == ReviewKind::OrphanPage),
            "start URL must not be flagged as an orphan"
        );
    }

    #[test]
    fn orphan_check_excludes_redirected_seed_landing_page() {
        let mut http_apex = page("http://example.com/", "", "", "");
        http_apex.depth = 0;
        http_apex.status = 301;
        http_apex.redirect_to = "https://example.com/".into();
        http_apex.indexability = super::super::scene_complete_assessment(&http_apex);

        let mut https_apex = page("https://example.com/", "", "", "");
        https_apex.depth = 0;
        https_apex.status = 301;
        https_apex.redirect_to = "https://www.example.com/".into();
        https_apex.indexability = super::super::scene_complete_assessment(&https_apex);

        let mut www_home = page("https://www.example.com/", &title(1), &meta(1), "Home");
        www_home.depth = 0;
        www_home.links = Arc::new(vec!["https://www.example.com/about".into()]);

        let mut about = page(
            "https://www.example.com/about",
            &title(2),
            &meta(2),
            "About",
        );
        about.depth = 1;

        let sitemap = vec![
            SitemapUrl {
                url: "https://www.example.com/".into(),
                state: UrlState::Checked,
                ..SitemapUrl::default()
            },
            SitemapUrl {
                url: "https://www.example.com/about".into(),
                state: UrlState::Checked,
                ..SitemapUrl::default()
            },
        ];

        let state = orphan_run_state(
            "http://example.com",
            vec![http_apex, https_apex, www_home, about],
            sitemap,
        );
        let (_, _, model) = build(&state, false);
        assert!(
            !model
                .review
                .iter()
                .any(|item| item.kind == ReviewKind::OrphanPage),
            "redirected start URL landing page must not be flagged as an orphan"
        );
    }

    #[test]
    fn orphan_check_flags_non_seed_redirect_target_with_zero_inbound_links() {
        let mut home = page("https://example.com/", &title(1), &meta(1), "Home");
        home.depth = 0;
        home.links = Arc::new(vec!["https://example.com/old".into()]);

        let mut old = page("https://example.com/old", "", "", "");
        old.depth = 1;
        old.status = 301;
        old.redirect_to = "https://example.com/new".into();
        old.indexability = super::super::scene_complete_assessment(&old);

        let mut new_page = page("https://example.com/new", &title(2), &meta(2), "New");
        new_page.depth = 1;

        let sitemap = vec![
            SitemapUrl {
                url: "https://example.com/".into(),
                state: UrlState::Checked,
                ..SitemapUrl::default()
            },
            SitemapUrl {
                url: "https://example.com/new".into(),
                state: UrlState::Checked,
                ..SitemapUrl::default()
            },
        ];

        let state = orphan_run_state("https://example.com/", vec![home, old, new_page], sitemap);
        let (_, _, model) = build(&state, false);
        let item = model
            .review
            .iter()
            .find(|item| item.kind == ReviewKind::OrphanPage)
            .expect("non-seed redirect target with 0 inbound links should be flagged as an orphan");
        assert_eq!(item.affected, 1);
        assert_eq!(item.urls, vec!["https://example.com/new".to_string()]);
    }
}
