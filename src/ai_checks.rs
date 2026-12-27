//! Deterministic AI & agent-readiness checks.
//!
//! Pure library code: no network access, no global state, bounded inputs and outputs, and
//! every verdict carries the evidence that decided it. The five parts are independent:
//!
//! 1. **Per-bot `robots.txt` matrix** ([`audit_robots_matrix`]) grouped into search & AI
//!    answers, user-fetch and model training, with the deciding rule group and line, plus
//!    copy-ready "out of training, in answers" snippets.
//! 2. **Snippet / archive directives** ([`audit_snippet_directives`]) from robots meta tags
//!    and `X-Robots-Tag` headers: `nosnippet`, `max-snippet:0`, `noarchive`, `nocache`,
//!    Bing's `ai-grounding` preference, `noimageindex` and `data-nosnippet` elements.
//! 3. **`llms.txt` link health** ([`parse_llms_txt_links`], [`llms_link_health`]) and
//!    Markdown alternate detection ([`detect_markdown_alternates`], including RFC 8288
//!    `Link` headers and `Vary: Accept`). All optional, never treated as a defect here.
//! 4. **Hidden prompt-injection scan** ([`scan_hidden_prompt_injection`]) over raw HTML,
//!    reporting only hidden text that reads as an instruction to an AI assistant plus
//!    invisible Unicode channels (with decoded tag characters), bounded and deterministic.
//! 5. **Raw HTML vs rendered DOM diff** ([`diff_raw_vs_rendered`]): added/removed words,
//!    headings and links, title, canonical, robots meta, JSON-LD block counts, JS-only text
//!    sample, large raw HTML size and the 2 MB Googlebot cut marker.
//!
//! Known limits are documented on the functions that carry them. Nothing here claims what a
//! search engine or AI product will do; it reports what the markup and rules say.

use std::collections::{BTreeMap, HashSet};

use ego_tree::NodeRef;
use scraper::{ElementRef, Html, Node};
use serde::{Deserialize, Serialize};
use url::Url;

// ---------------------------------------------------------------------------------------------
// Shared bounds
// ---------------------------------------------------------------------------------------------

/// Maximum number of paths evaluated per bot in the robots.txt matrix.
pub const MAX_MATRIX_PATHS: usize = 50;
/// Portion of raw HTML Googlebot reads before ignoring the rest (2 MB).
pub const GOOGLEBOT_HTML_BYTE_LIMIT: usize = 2 * 1024 * 1024;
/// Raw HTML at or above this size is flagged [`RawHtmlSize::Large`] before the Googlebot cut.
pub const LARGE_RAW_HTML_BYTES: usize = 1_000_000;
/// Main content starting within this many bytes before the Googlebot cut is [`CutPosition::NearCut`].
pub const CUT_NEAR_MARGIN_BYTES: usize = 64 * 1024;

fn collapse_ws(value: &str) -> String {
    let mut out = String::new();
    for word in value.split_whitespace() {
        if !out.is_empty() {
            out.push(' ');
        }
        out.push_str(word);
    }
    out
}

fn text_of<'a>(chunks: impl Iterator<Item = &'a str>) -> String {
    let mut out = String::new();
    for chunk in chunks {
        for word in chunk.split_whitespace() {
            if !out.is_empty() {
                out.push(' ');
            }
            out.push_str(word);
        }
    }
    out
}

/// Bound a string to `limit` characters, appending `…` when it was cut.
fn bound_chars(value: &str, limit: usize) -> (String, bool) {
    if limit == 0 {
        return (String::new(), !value.is_empty());
    }
    if value.chars().count() <= limit {
        return (value.to_string(), false);
    }
    let mut out: String = value.chars().take(limit.saturating_sub(1)).collect();
    out.push('…');
    (out, true)
}

/// Bound a string to `limit` characters without adding a marker (for parsing copies).
fn take_chars(value: &str, limit: usize) -> (String, bool) {
    if value.chars().count() <= limit {
        return (value.to_string(), false);
    }
    (value.chars().take(limit).collect(), true)
}

// =============================================================================================
// 1. Per-bot robots.txt matrix
// =============================================================================================

const MAX_ROBOTS_LINES: usize = 10_000;
const MAX_ROBOTS_GROUPS: usize = 1_000;
const MAX_ROBOTS_RULES: usize = 4_000;
const MAX_AGENTS_PER_GROUP: usize = 64;
const MAX_ROBOTS_PATTERN_CHARS: usize = 2_048;
const MAX_ROBOTS_RULE_DISPLAY_CHARS: usize = 200;
const MAX_ROBOTS_AGENT_DISPLAY_CHARS: usize = 80;

/// Purpose grouping used by the robots.txt matrix and the copy-ready snippets.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BotPurposeGroup {
    /// Search engines and the crawlers that power live AI answers and citations.
    SearchAndAnswers,
    /// Fetchers that open a single page when a person asks an assistant to.
    UserFetch,
    /// Model training crawlers. Blocking them is a choice, not a defect.
    ModelTraining,
}

impl BotPurposeGroup {
    pub fn label(self) -> &'static str {
        match self {
            Self::SearchAndAnswers => "Search & AI answers",
            Self::UserFetch => "User-fetch",
            Self::ModelTraining => "Model training",
        }
    }
}

/// One built-in crawler considered by the matrix.
#[derive(Clone, Copy, Debug)]
pub struct BotSpec {
    /// Product token matched case-insensitively against `User-agent` lines.
    pub agent: &'static str,
    pub vendor: &'static str,
    pub group: BotPurposeGroup,
    /// Short description of what the crawler does.
    pub summary: &'static str,
    /// Optional documented fallback group used when the bot has no group of its own
    /// (Exa's search crawler follows major search engine rules before `User-agent: *`).
    pub fallback: Option<&'static str>,
}

const fn bot(
    agent: &'static str,
    vendor: &'static str,
    group: BotPurposeGroup,
    summary: &'static str,
) -> BotSpec {
    BotSpec {
        agent,
        vendor,
        group,
        summary,
        fallback: None,
    }
}

/// Built-in crawler catalogue. Descriptions are informational; vendor documentation wins.
pub const AI_BOT_SPECS: &[BotSpec] = &[
    // --- Search & AI answers ---------------------------------------------------------------
    bot(
        "Googlebot",
        "Google",
        BotPurposeGroup::SearchAndAnswers,
        "Google Search, including AI Overviews and AI Mode.",
    ),
    bot(
        "Bingbot",
        "Microsoft",
        BotPurposeGroup::SearchAndAnswers,
        "Bing search and the index behind Copilot.",
    ),
    bot(
        "OAI-SearchBot",
        "OpenAI",
        BotPurposeGroup::SearchAndAnswers,
        "OpenAI's search index for ChatGPT search answers and citations.",
    ),
    bot(
        "Claude-SearchBot",
        "Anthropic",
        BotPurposeGroup::SearchAndAnswers,
        "Anthropic's search index for Claude web search.",
    ),
    bot(
        "PerplexityBot",
        "Perplexity",
        BotPurposeGroup::SearchAndAnswers,
        "Perplexity's search index.",
    ),
    BotSpec {
        agent: "ExaSearchBot",
        vendor: "Exa",
        group: BotPurposeGroup::SearchAndAnswers,
        summary: "Exa's search index, sold to AI apps and agents. Follows your Googlebot group before * when not listed.",
        fallback: Some("Googlebot"),
    },
    bot(
        "ShapBot",
        "Parallel",
        BotPurposeGroup::SearchAndAnswers,
        "Parallel's search index, sold to AI apps and agents.",
    ),
    bot(
        "Meta-WebIndexer",
        "Meta",
        BotPurposeGroup::SearchAndAnswers,
        "Meta AI's search index.",
    ),
    bot(
        "Applebot",
        "Apple",
        BotPurposeGroup::SearchAndAnswers,
        "Apple's search crawler for Siri and Spotlight suggestions.",
    ),
    bot(
        "DuckAssistBot",
        "DuckDuckGo",
        BotPurposeGroup::SearchAndAnswers,
        "DuckDuckGo's AI answers (DuckAssist).",
    ),
    // --- User-fetch --------------------------------------------------------------------------
    bot(
        "ChatGPT-User",
        "OpenAI",
        BotPurposeGroup::UserFetch,
        "Opens a page when a ChatGPT user asks it to. Blocking it does not block ChatGPT search.",
    ),
    bot(
        "Claude-User",
        "Anthropic",
        BotPurposeGroup::UserFetch,
        "Opens a page when a Claude user asks it to.",
    ),
    bot(
        "Perplexity-User",
        "Perplexity",
        BotPurposeGroup::UserFetch,
        "Opens a page when a Perplexity user asks it to.",
    ),
    bot(
        "ExaUser",
        "Exa",
        BotPurposeGroup::UserFetch,
        "Opens a single page for an Exa user request. Exa says robots.txt may not apply to it.",
    ),
    bot(
        "Shap-User",
        "Parallel",
        BotPurposeGroup::UserFetch,
        "Opens a single page for a Parallel user request. Parallel says it is not managed through robots.txt.",
    ),
    bot(
        "Google-Lens",
        "Google",
        BotPurposeGroup::UserFetch,
        "Fetcher for URLs given to Google Lens and Google Search; reported to be the fetcher AI Mode uses when a URL is pasted. Google says fetchers like it generally ignore robots.txt.",
    ),
    bot(
        "Meta-ExternalFetcher",
        "Meta",
        BotPurposeGroup::UserFetch,
        "Opens a page when a Meta AI user asks it to.",
    ),
    bot(
        "MistralAI-User",
        "Mistral",
        BotPurposeGroup::UserFetch,
        "Opens a page when a Mistral user asks it to.",
    ),
    // --- Model training ----------------------------------------------------------------------
    bot(
        "GPTBot",
        "OpenAI",
        BotPurposeGroup::ModelTraining,
        "OpenAI's model training crawler.",
    ),
    bot(
        "ClaudeBot",
        "Anthropic",
        BotPurposeGroup::ModelTraining,
        "Anthropic's model training crawler.",
    ),
    bot(
        "Google-Extended",
        "Google",
        BotPurposeGroup::ModelTraining,
        "Gemini training and grounding controls. Blocking it can also keep content out of Gemini answers.",
    ),
    bot(
        "Applebot-Extended",
        "Apple",
        BotPurposeGroup::ModelTraining,
        "Apple Intelligence model training.",
    ),
    bot(
        "CCBot",
        "Common Crawl",
        BotPurposeGroup::ModelTraining,
        "Common Crawl, a public web dataset used to train many models.",
    ),
    bot(
        "Bytespider",
        "ByteDance",
        BotPurposeGroup::ModelTraining,
        "ByteDance's model training crawler.",
    ),
    bot(
        "Meta-ExternalAgent",
        "Meta",
        BotPurposeGroup::ModelTraining,
        "Meta's AI model training crawler.",
    ),
    bot(
        "Amazonbot",
        "Amazon",
        BotPurposeGroup::ModelTraining,
        "Amazon's crawler for Alexa answers and AI features.",
    ),
];

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RuleKind {
    Allow,
    Disallow,
}

impl RuleKind {
    pub fn label(self) -> &'static str {
        match self {
            Self::Allow => "Allow",
            Self::Disallow => "Disallow",
        }
    }
}

/// Which group decided a path verdict.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VerdictBasis {
    /// A group naming this bot.
    SpecificRule,
    /// A documented fallback group (for example ExaSearchBot following Googlebot).
    FallbackRule,
    /// A `User-agent: *` group.
    WildcardRule,
    /// No rule matched; robots.txt allows by default.
    NoMatchingRule,
}

/// The robots.txt rule that decided whether one bot may fetch one path.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DecidingRule {
    pub kind: RuleKind,
    /// Pattern as written (bounded for display; matching uses the full pattern).
    pub pattern: String,
    /// 1-based line number of the deciding `Allow` / `Disallow` line.
    pub rule_line: usize,
    /// `User-agent` token of the deciding group, as written.
    pub user_agent: String,
    /// 1-based line number of that group's matching `User-agent` line.
    pub user_agent_line: usize,
    /// 0-based index of the deciding group in the file.
    pub group_index: usize,
    pub basis: VerdictBasis,
}

/// Verdict for one bot on one request path.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BotPathVerdict {
    pub path: String,
    pub allowed: bool,
    /// `None` when no rule matched and the path is allowed by default.
    pub deciding: Option<DecidingRule>,
}

/// Matrix row for one crawler across all tested paths.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BotMatrixEntry {
    pub agent: String,
    pub vendor: String,
    pub group: BotPurposeGroup,
    pub summary: String,
    pub verdicts: Vec<BotPathVerdict>,
    pub allowed_paths: Vec<String>,
    pub blocked_paths: Vec<String>,
}

impl BotMatrixEntry {
    pub fn fully_blocked(&self) -> bool {
        !self.verdicts.is_empty() && self.allowed_paths.is_empty()
    }

    pub fn fully_allowed(&self) -> bool {
        !self.verdicts.is_empty() && self.blocked_paths.is_empty()
    }

    pub fn is_blocked(&self) -> bool {
        !self.blocked_paths.is_empty()
    }

    pub fn verdict(&self, path: &str) -> Option<&BotPathVerdict> {
        self.verdicts.iter().find(|verdict| verdict.path == path)
    }
}

/// Copy-ready robots.txt text that keeps one vendor's training crawler out while leaving its
/// search and user-fetch crawlers allowed.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RobotsSnippet {
    pub id: String,
    pub title: String,
    pub vendor: String,
    /// Training bots disallowed by the snippet.
    pub training_bots: Vec<String>,
    /// Search / AI-answer bots explicitly allowed by the snippet.
    pub answer_bots: Vec<String>,
    /// User-fetch bots explicitly allowed by the snippet.
    pub user_fetch_bots: Vec<String>,
    /// Copy-ready robots.txt text.
    pub text: String,
    /// True only when the tested paths already block the training bots and allow the others.
    pub already_in_place: bool,
    pub note: String,
}

/// Full per-bot robots.txt matrix with deciding rules and copy-ready snippets.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RobotsMatrix {
    pub paths: Vec<String>,
    pub bots: Vec<BotMatrixEntry>,
    pub snippets: Vec<RobotsSnippet>,
    /// Parsing or the path list hit a bound; some rules or paths were not evaluated.
    pub truncated: bool,
}

impl RobotsMatrix {
    pub fn entry(&self, agent: &str) -> Option<&BotMatrixEntry> {
        self.bots
            .iter()
            .find(|entry| entry.agent.eq_ignore_ascii_case(agent))
    }

    /// Entries in the given purpose group, in catalogue order.
    pub fn in_group(&self, group: BotPurposeGroup) -> impl Iterator<Item = &BotMatrixEntry> {
        self.bots.iter().filter(move |entry| entry.group == group)
    }

    /// Entries in the group that are blocked on at least one tested path.
    pub fn blocked_in_group(&self, group: BotPurposeGroup) -> Vec<&BotMatrixEntry> {
        self.in_group(group)
            .filter(|entry| entry.is_blocked())
            .collect()
    }

    /// True when every tested path is disallowed for this agent. Unknown agents are `None`.
    pub fn fully_blocked(&self, agent: &str) -> Option<bool> {
        self.entry(agent).map(BotMatrixEntry::fully_blocked)
    }

    /// Snippets that are not already reflected by the current rules.
    pub fn outstanding_snippets(&self) -> Vec<&RobotsSnippet> {
        self.snippets
            .iter()
            .filter(|snippet| !snippet.already_in_place)
            .collect()
    }
}

#[derive(Clone, Debug)]
struct AgentToken {
    raw: String,
    lower: String,
    line: usize,
}

#[derive(Clone, Debug)]
struct ParsedRule {
    kind: RuleKind,
    pattern: String,
    line: usize,
}

#[derive(Clone, Debug)]
struct ParsedGroup {
    agents: Vec<AgentToken>,
    rules: Vec<ParsedRule>,
    index: usize,
}

#[derive(Clone, Debug, Default)]
struct ParsedRobots {
    groups: Vec<ParsedGroup>,
    truncated: bool,
}

fn parse_robots(robots_txt: &str) -> ParsedRobots {
    let text = robots_txt.strip_prefix('\u{feff}').unwrap_or(robots_txt);
    let mut groups: Vec<ParsedGroup> = Vec::new();
    let mut current: Option<ParsedGroup> = None;
    let mut seen_rule = false;
    let mut rule_count = 0usize;
    let mut truncated = false;

    for (idx, raw_line) in text.lines().enumerate() {
        if idx >= MAX_ROBOTS_LINES {
            truncated = true;
            break;
        }
        let line_no = idx + 1;
        let line = raw_line.split('#').next().unwrap_or("").trim();
        if line.is_empty() {
            continue;
        }
        let Some((field, value)) = line.split_once(':') else {
            continue;
        };
        let field_lower = field.trim().to_ascii_lowercase();
        let value = value.trim();
        match field_lower.as_str() {
            "user-agent" => {
                if value.is_empty() {
                    continue;
                }
                if seen_rule {
                    if let Some(group) = current.take() {
                        groups.push(group);
                    }
                    seen_rule = false;
                    if groups.len() >= MAX_ROBOTS_GROUPS {
                        truncated = true;
                        break;
                    }
                }
                let group = current.get_or_insert_with(|| ParsedGroup {
                    agents: Vec::new(),
                    rules: Vec::new(),
                    index: groups.len(),
                });
                if group.agents.len() < MAX_AGENTS_PER_GROUP {
                    let (raw, cut) = bound_chars(value, MAX_ROBOTS_AGENT_DISPLAY_CHARS);
                    truncated |= cut;
                    group.agents.push(AgentToken {
                        raw,
                        lower: value.to_ascii_lowercase(),
                        line: line_no,
                    });
                } else {
                    truncated = true;
                }
            }
            "allow" | "disallow" => {
                seen_rule = true;
                if current.is_none() || value.is_empty() {
                    // A rule before any User-agent applies to nobody. An empty Disallow means
                    // "allow everything" and is a no-op rule that still separates groups.
                    continue;
                }
                if rule_count >= MAX_ROBOTS_RULES
                    || value.chars().count() > MAX_ROBOTS_PATTERN_CHARS
                {
                    truncated = true;
                    continue;
                }
                rule_count += 1;
                if let Some(group) = current.as_mut() {
                    group.rules.push(ParsedRule {
                        kind: if field_lower == "allow" {
                            RuleKind::Allow
                        } else {
                            RuleKind::Disallow
                        },
                        pattern: value.to_string(),
                        line: line_no,
                    });
                }
            }
            _ => {}
        }
    }
    if let Some(group) = current {
        groups.push(group);
    }
    ParsedRobots { groups, truncated }
}

fn select_groups<'a>(
    parsed: &'a ParsedRobots,
    agent_lower: &str,
    fallback_lower: Option<&str>,
) -> (Vec<&'a ParsedGroup>, VerdictBasis, String) {
    let specific: Vec<&ParsedGroup> = parsed
        .groups
        .iter()
        .filter(|group| group.agents.iter().any(|token| token.lower == agent_lower))
        .collect();
    if !specific.is_empty() {
        return (
            specific,
            VerdictBasis::SpecificRule,
            agent_lower.to_string(),
        );
    }
    if let Some(fallback) = fallback_lower {
        let fallback_groups: Vec<&ParsedGroup> = parsed
            .groups
            .iter()
            .filter(|group| group.agents.iter().any(|token| token.lower == fallback))
            .collect();
        if !fallback_groups.is_empty() {
            return (
                fallback_groups,
                VerdictBasis::FallbackRule,
                fallback.to_string(),
            );
        }
    }
    let wildcard: Vec<&ParsedGroup> = parsed
        .groups
        .iter()
        .filter(|group| group.agents.iter().any(|token| token.lower == "*"))
        .collect();
    if !wildcard.is_empty() {
        return (wildcard, VerdictBasis::WildcardRule, "*".to_string());
    }
    (Vec::new(), VerdictBasis::NoMatchingRule, String::new())
}

fn evaluate_path(
    parsed: &ParsedRobots,
    agent: &str,
    fallback: Option<&str>,
    path: &str,
) -> BotPathVerdict {
    let agent_lower = agent.to_ascii_lowercase();
    let fallback_lower = fallback.map(str::to_ascii_lowercase);
    let (groups, basis, target_token) =
        select_groups(parsed, &agent_lower, fallback_lower.as_deref());

    let mut best: Option<(&ParsedGroup, &ParsedRule)> = None;
    for group in &groups {
        for rule in &group.rules {
            if !crate::crawl::robots_pattern_matches(&rule.pattern, path) {
                continue;
            }
            let replace = match best {
                None => true,
                Some((_, current)) => {
                    let longer = rule.pattern.len() > current.pattern.len();
                    let allow_tie = rule.pattern.len() == current.pattern.len()
                        && rule.kind == RuleKind::Allow
                        && current.kind != RuleKind::Allow;
                    longer || allow_tie
                }
            };
            if replace {
                best = Some((group, rule));
            }
        }
    }

    match best {
        Some((group, rule)) => {
            let token = group
                .agents
                .iter()
                .find(|token| token.lower == target_token)
                .or_else(|| group.agents.first());
            let (user_agent, user_agent_line, group_index) = match token {
                Some(token) => (token.raw.clone(), token.line, group.index),
                None => (String::new(), 0, group.index),
            };
            BotPathVerdict {
                path: path.to_string(),
                allowed: rule.kind == RuleKind::Allow,
                deciding: Some(DecidingRule {
                    kind: rule.kind,
                    pattern: bound_chars(&rule.pattern, MAX_ROBOTS_RULE_DISPLAY_CHARS).0,
                    rule_line: rule.line,
                    user_agent,
                    user_agent_line,
                    group_index,
                    basis,
                }),
            }
        }
        None => BotPathVerdict {
            path: path.to_string(),
            allowed: true,
            deciding: None,
        },
    }
}

fn normalize_paths<S: AsRef<str>>(paths: &[S]) -> (Vec<String>, bool) {
    let mut out: Vec<String> = Vec::new();
    let mut truncated = false;
    for raw in paths {
        let trimmed = raw.as_ref().trim();
        if trimmed.is_empty() || out.iter().any(|existing| existing == trimmed) {
            continue;
        }
        if out.len() >= MAX_MATRIX_PATHS {
            truncated = true;
            break;
        }
        out.push(trimmed.to_string());
    }
    (out, truncated)
}

fn spec_fallback(agent: &str) -> Option<&'static str> {
    AI_BOT_SPECS
        .iter()
        .find(|spec| spec.agent.eq_ignore_ascii_case(agent))
        .and_then(|spec| spec.fallback)
}

/// Evaluate one crawler against `robots.txt` on the given request paths (path plus optional
/// query, for example `/pricing` or `/search?q=1`). Paths are deduplicated, blank paths are
/// skipped and at most [`MAX_MATRIX_PATHS`] are evaluated. No rule match means allowed, as
/// robots.txt specifies.
pub fn evaluate_bot_robots<S: AsRef<str>>(
    robots_txt: &str,
    agent: &str,
    paths: &[S],
) -> Vec<BotPathVerdict> {
    let parsed = parse_robots(robots_txt);
    let (paths, _) = normalize_paths(paths);
    let fallback = spec_fallback(agent);
    paths
        .iter()
        .map(|path| evaluate_path(&parsed, agent, fallback, path))
        .collect()
}

/// Evaluate `robots.txt` for an explicit list of crawler specs on the given paths.
pub fn audit_robots_matrix_for<S: AsRef<str>>(
    robots_txt: &str,
    paths: &[S],
    specs: &[BotSpec],
) -> RobotsMatrix {
    let parsed = parse_robots(robots_txt);
    let (paths, paths_truncated) = normalize_paths(paths);
    let bots = specs
        .iter()
        .map(|spec| {
            let verdicts: Vec<BotPathVerdict> = paths
                .iter()
                .map(|path| evaluate_path(&parsed, spec.agent, spec.fallback, path))
                .collect();
            let allowed_paths = verdicts
                .iter()
                .filter(|verdict| verdict.allowed)
                .map(|verdict| verdict.path.clone())
                .collect();
            let blocked_paths = verdicts
                .iter()
                .filter(|verdict| !verdict.allowed)
                .map(|verdict| verdict.path.clone())
                .collect();
            BotMatrixEntry {
                agent: spec.agent.to_string(),
                vendor: spec.vendor.to_string(),
                group: spec.group,
                summary: spec.summary.to_string(),
                verdicts,
                allowed_paths,
                blocked_paths,
            }
        })
        .collect();
    let snippets = build_vendor_snippets(&parsed, &paths);
    RobotsMatrix {
        paths,
        bots,
        snippets,
        truncated: parsed.truncated || paths_truncated,
    }
}

/// Evaluate `robots.txt` for every built-in crawler in [`AI_BOT_SPECS`].
pub fn audit_robots_matrix<S: AsRef<str>>(robots_txt: &str, paths: &[S]) -> RobotsMatrix {
    audit_robots_matrix_for(robots_txt, paths, AI_BOT_SPECS)
}

struct VendorFamily {
    id: &'static str,
    vendor: &'static str,
    training: &'static [&'static str],
    answers: &'static [&'static str],
    user_fetch: &'static [&'static str],
    note: &'static str,
}

const VENDOR_FAMILIES: &[VendorFamily] = &[
    VendorFamily {
        id: "openai",
        vendor: "OpenAI",
        training: &["GPTBot"],
        answers: &["OAI-SearchBot"],
        user_fetch: &["ChatGPT-User"],
        note: "Keeps GPTBot out of OpenAI training while OAI-SearchBot (ChatGPT search) and ChatGPT-User (user-requested page opens) stay allowed. Blocking ChatGPT-User does not block ChatGPT search.",
    },
    VendorFamily {
        id: "anthropic",
        vendor: "Anthropic",
        training: &["ClaudeBot"],
        answers: &["Claude-SearchBot"],
        user_fetch: &["Claude-User"],
        note: "Keeps ClaudeBot out of Anthropic training while Claude-SearchBot (Claude search) and Claude-User (user-requested page opens) stay allowed.",
    },
    VendorFamily {
        id: "google",
        vendor: "Google",
        training: &["Google-Extended"],
        answers: &["Googlebot"],
        user_fetch: &["Google-Lens"],
        note: "Keeps Google-Extended out of Gemini training and grounding. Google-Extended also governs Gemini's use of content, so blocking it can keep the site out of Gemini answers as well as training. Google says user-triggered fetchers such as Google-Lens generally ignore robots.txt.",
    },
    VendorFamily {
        id: "apple",
        vendor: "Apple",
        training: &["Applebot-Extended"],
        answers: &["Applebot"],
        user_fetch: &[],
        note: "Keeps Applebot-Extended out of Apple Intelligence training while Applebot (Siri and Spotlight search) stays allowed.",
    },
    VendorFamily {
        id: "meta",
        vendor: "Meta",
        training: &["Meta-ExternalAgent"],
        answers: &["Meta-WebIndexer"],
        user_fetch: &["Meta-ExternalFetcher"],
        note: "Keeps Meta-ExternalAgent out of Meta's model training while Meta-WebIndexer (Meta AI search) and Meta-ExternalFetcher (user-requested page opens) stay allowed.",
    },
];

fn snippet_text(vendor: &str, training: &[&str], answers: &[&str], user_fetch: &[&str]) -> String {
    let mut out = format!("# {vendor}: out of model training, still in search and AI answers\n");
    for bot in training {
        out.push_str(&format!("\nUser-agent: {bot}\nDisallow: /\n"));
    }
    for bot in answers.iter().chain(user_fetch.iter()) {
        out.push_str(&format!("\nUser-agent: {bot}\nAllow: /\n"));
    }
    out
}

fn vendor_snippet(family: &VendorFamily, already_in_place: bool) -> RobotsSnippet {
    RobotsSnippet {
        id: family.id.to_string(),
        title: format!("{}: out of training, in answers", family.vendor),
        vendor: family.vendor.to_string(),
        training_bots: family.training.iter().map(|bot| bot.to_string()).collect(),
        answer_bots: family.answers.iter().map(|bot| bot.to_string()).collect(),
        user_fetch_bots: family
            .user_fetch
            .iter()
            .map(|bot| bot.to_string())
            .collect(),
        text: snippet_text(
            family.vendor,
            family.training,
            family.answers,
            family.user_fetch,
        ),
        already_in_place,
        note: family.note.to_string(),
    }
}

fn build_vendor_snippets(parsed: &ParsedRobots, paths: &[String]) -> Vec<RobotsSnippet> {
    VENDOR_FAMILIES
        .iter()
        .map(|family| {
            let training_blocked = !paths.is_empty()
                && paths.iter().all(|path| {
                    family
                        .training
                        .iter()
                        .all(|bot| !evaluate_path(parsed, bot, spec_fallback(bot), path).allowed)
                });
            let answers_allowed = !paths.is_empty()
                && paths.iter().all(|path| {
                    family
                        .answers
                        .iter()
                        .chain(family.user_fetch.iter())
                        .all(|bot| evaluate_path(parsed, bot, spec_fallback(bot), path).allowed)
                });
            vendor_snippet(family, training_blocked && answers_allowed)
        })
        .collect()
}

/// Copy-ready "out of training, in answers" snippets with no current-rules evaluation
/// (`already_in_place` is always false). Use [`audit_robots_matrix`] for evaluated snippets.
pub fn out_of_training_in_answers_snippets() -> Vec<RobotsSnippet> {
    VENDOR_FAMILIES
        .iter()
        .map(|family| vendor_snippet(family, false))
        .collect()
}

// =============================================================================================
// 2. Snippet / archive directives (robots meta + X-Robots-Tag + data-nosnippet)
// =============================================================================================

/// Maximum directives retained in the report; further directives still count toward the
/// summary flags but are not listed.
pub const MAX_SNIPPET_DIRECTIVES: usize = 32;
const MAX_SNIPPET_DIRECTIVES_PARSED: usize = 256;
/// Longest raw directive text retained for one directive.
pub const MAX_SNIPPET_DIRECTIVE_CHARS: usize = 512;
/// Maximum `data-nosnippet` elements listed.
pub const MAX_DATA_NOSNIPPET_HITS: usize = 16;
const MAX_DATA_NOSNIPPET_TEXT_CHARS: usize = 200;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DirectiveSource {
    /// A `<meta name="robots">` or agent-scoped robots meta tag.
    MetaRobots,
    /// An `X-Robots-Tag` response header line.
    XRobotsTag,
}

impl DirectiveSource {
    pub fn label(self) -> &'static str {
        match self {
            Self::MetaRobots => "Meta robots",
            Self::XRobotsTag => "X-Robots-Tag",
        }
    }
}

/// Bing's page-level AI Grounding preference (`ai-grounding` robots directive).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AiGrounding {
    /// `ai-grounding:disallow`: kept out of every AI answer Bing grounds, Copilot included.
    Disallow,
    /// `ai-grounding:disallowextended`: stays in Copilot and Bing's own AI answers, kept out
    /// of the grounding Bing sells to other companies' AI tools.
    DisallowExtended,
}

impl AiGrounding {
    pub fn label(self) -> &'static str {
        match self {
            Self::Disallow => "ai-grounding:disallow",
            Self::DisallowExtended => "ai-grounding:disallowextended",
        }
    }
}

/// What limits a page in Microsoft Copilot / Bing AI answers.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CopilotLimit {
    /// `nocache` (alone or with `noarchive`): Copilot shows only the URL, title and snippet.
    NoCache,
    /// `noarchive` only: Bing Chat and Copilot do not link the page.
    NoArchive,
    /// `ai-grounding:disallow`: kept out of every AI answer Bing grounds.
    AiGroundingDisallow,
    /// `ai-grounding:disallowextended`: kept out of grounding sold to third-party AI tools.
    AiGroundingDisallowExtended,
}

impl CopilotLimit {
    pub fn label(self) -> &'static str {
        match self {
            Self::NoCache => "nocache",
            Self::NoArchive => "noarchive",
            Self::AiGroundingDisallow => "ai-grounding:disallow",
            Self::AiGroundingDisallowExtended => "ai-grounding:disallowextended",
        }
    }
}

/// One parsed robots meta or `X-Robots-Tag` directive with its snippet / archive flags.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SnippetDirective {
    pub source: DirectiveSource,
    /// Lowercased agent scope (`googlebot`, `bingbot`, ...); `None` is the generic rule.
    pub agent: Option<String>,
    /// Raw directive text as written, bounded to [`MAX_SNIPPET_DIRECTIVE_CHARS`].
    pub raw: String,
    pub nosnippet: bool,
    /// Value of `max-snippet:<n>` when present and numeric (`-1` means no limit).
    pub max_snippet: Option<i32>,
    /// `max-snippet:0`: no text snippet at all.
    pub max_snippet_zero: bool,
    pub noarchive: bool,
    pub nocache: bool,
    pub noimageindex: bool,
    pub ai_grounding: Option<AiGrounding>,
    /// The raw text or scope was longer than the retained bound.
    pub truncated: bool,
}

/// One element carrying the `data-nosnippet` attribute.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DataNosnippetHit {
    pub tag: String,
    /// Selector-like location, `tag#id` when an id is present.
    pub location: String,
    /// Bounded visible text inside the element.
    pub text: String,
}

/// Flags from every robots meta tag, `X-Robots-Tag` header and `data-nosnippet` attribute.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SnippetArchiveReport {
    /// Directives retained for display, in document then header order.
    pub directives: Vec<SnippetDirective>,
    /// A generic or `googlebot`-scoped directive says `nosnippet` or `max-snippet:0`, which
    /// keeps the page out of Google's AI Overviews and AI Mode as a source.
    pub google_snippet_blocked: bool,
    /// Effective `max-snippet` value for Google (`-1` unlimited, `0` none, positive cap).
    pub google_max_snippet: Option<i32>,
    /// A generic or `googlebot`-scoped directive sets `noimageindex`.
    pub google_noimageindex: bool,
    /// What limits the page in Copilot / Bing AI answers, when anything does. `ai-grounding`
    /// wins over `nocache`, which wins over `noarchive`; Bing ignores the older two when a
    /// grounding preference is set.
    pub copilot_limit: Option<CopilotLimit>,
    pub data_nosnippet: Vec<DataNosnippetHit>,
    /// More directives or elements existed than were retained or parsed.
    pub truncated: bool,
}

impl SnippetArchiveReport {
    /// True when the page is eligible for AI answers only if a snippet can be shown and it
    /// currently cannot.
    pub fn blocks_ai_snippets(&self) -> bool {
        self.google_snippet_blocked
    }

    /// True when nothing limits Google or Bing AI answers.
    pub fn is_clear(&self) -> bool {
        !self.google_snippet_blocked && self.copilot_limit.is_none()
    }
}

fn is_directive_key(value: &str) -> bool {
    matches!(
        value.trim().to_ascii_lowercase().as_str(),
        "noindex"
            | "nofollow"
            | "none"
            | "all"
            | "index"
            | "noarchive"
            | "nosnippet"
            | "notranslate"
            | "noimageindex"
            | "indexifembedded"
            | "max-snippet"
            | "max-image-preview"
            | "max-video-preview"
            | "unavailable_after"
            | "nositelinkssearchbox"
            | "nocache"
            | "ai-grounding"
    )
}

fn is_agent_token(value: &str) -> bool {
    !value.is_empty()
        && !value.chars().any(char::is_whitespace)
        && value
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_'))
}

#[derive(Clone, Debug, Default)]
struct DirectiveFlags {
    nosnippet: bool,
    max_snippet: Option<i32>,
    noarchive: bool,
    nocache: bool,
    noimageindex: bool,
    ai_grounding: Option<AiGrounding>,
}

fn take_directive_value(
    tokens: &[&str],
    index: &mut usize,
    inline_value: Option<&str>,
) -> Option<String> {
    if let Some(value) = inline_value {
        return Some(value.to_string());
    }
    let next = tokens.get(*index + 1)?;
    let next_key = next.split(':').next().unwrap_or("");
    if is_directive_key(next_key) {
        return None;
    }
    *index += 1;
    Some((*next).to_string())
}

fn parse_directive_flags(text: &str) -> DirectiveFlags {
    let lower = text.to_ascii_lowercase();
    let tokens: Vec<&str> = lower
        .split(|ch: char| ch == ',' || ch.is_whitespace())
        .filter(|token| !token.is_empty())
        .collect();
    let mut flags = DirectiveFlags::default();
    let mut index = 0usize;
    while index < tokens.len() {
        let token = tokens[index];
        let (key, inline_value) = match token.split_once(':') {
            Some((key, value)) => (key, (!value.is_empty()).then_some(value)),
            None => (token.trim_end_matches(':'), None),
        };
        match key {
            "nosnippet" => flags.nosnippet = true,
            "noarchive" => flags.noarchive = true,
            "nocache" => flags.nocache = true,
            "noimageindex" => flags.noimageindex = true,
            "max-snippet" => {
                if let Some(value) = take_directive_value(&tokens, &mut index, inline_value)
                    && let Ok(parsed) = value.parse::<i32>()
                {
                    flags.max_snippet = Some(parsed);
                }
            }
            "ai-grounding" => {
                if let Some(value) = take_directive_value(&tokens, &mut index, inline_value) {
                    match value.as_str() {
                        "disallow" => flags.ai_grounding = Some(AiGrounding::Disallow),
                        "disallowextended" => {
                            flags.ai_grounding = Some(AiGrounding::DisallowExtended)
                        }
                        _ => {}
                    }
                }
            }
            _ => {}
        }
        index += 1;
    }
    flags
}

/// Parse one robots directive (meta content or one `X-Robots-Tag` directive segment) into its
/// snippet and archive flags, retaining the bounded raw text and lowercased scope.
pub fn parse_snippet_directive(
    source: DirectiveSource,
    agent: Option<&str>,
    raw: &str,
) -> SnippetDirective {
    let trimmed = raw.trim();
    let (bounded, cut) = bound_chars(trimmed, MAX_SNIPPET_DIRECTIVE_CHARS);
    let flags = parse_directive_flags(trimmed);
    let (agent, agent_cut) = match agent.map(str::trim).filter(|agent| !agent.is_empty()) {
        Some(agent) => {
            let (bounded, cut) = bound_chars(&agent.to_ascii_lowercase(), 128);
            (Some(bounded), cut)
        }
        None => (None, false),
    };
    SnippetDirective {
        source,
        agent,
        raw: bounded,
        nosnippet: flags.nosnippet,
        max_snippet: flags.max_snippet,
        max_snippet_zero: flags.max_snippet == Some(0),
        noarchive: flags.noarchive,
        nocache: flags.nocache,
        noimageindex: flags.noimageindex,
        ai_grounding: flags.ai_grounding,
        truncated: cut || agent_cut,
    }
}

fn applies_to_google(directive: &SnippetDirective) -> bool {
    directive
        .agent
        .as_deref()
        .is_none_or(|agent| agent == "googlebot")
}

fn applies_to_bing(directive: &SnippetDirective) -> bool {
    directive
        .agent
        .as_deref()
        .is_none_or(|agent| agent == "bingbot")
}

fn push_snippet_directive(
    directives: &mut Vec<SnippetDirective>,
    over_cap: &mut bool,
    directive: SnippetDirective,
) {
    if directives.len() >= MAX_SNIPPET_DIRECTIVES_PARSED {
        *over_cap = true;
    } else {
        directives.push(directive);
    }
}

fn parse_x_robots_value(value: &str, directives: &mut Vec<SnippetDirective>, over_cap: &mut bool) {
    let mut agent: Option<&str> = None;
    for part in value.split(',') {
        let part = part.trim();
        if part.is_empty() {
            continue;
        }
        let mut text = part;
        if let Some((prefix, rest)) = part.split_once(':') {
            let prefix = prefix.trim();
            if !is_directive_key(prefix) && is_agent_token(prefix) {
                agent = Some(prefix);
                text = rest.trim();
            }
        }
        if text.is_empty() {
            continue;
        }
        push_snippet_directive(
            directives,
            over_cap,
            parse_snippet_directive(DirectiveSource::XRobotsTag, agent, text),
        );
    }
}

/// Parse robots meta tags, `X-Robots-Tag` header values and `data-nosnippet` attributes into
/// one bounded report.
///
/// Google-applicable directives are the generic rule and `googlebot`-scoped rules; Bing /
/// Copilot-applicable directives are the generic rule and `bingbot`-scoped rules. Directives
/// scoped to other agents are retained as evidence but do not change the Google or Copilot
/// flags. Summary flags are computed over every parsed directive (up to an internal parse cap)
/// even when the retained directive list is shorter.
pub fn audit_snippet_directives(html: &str, x_robots_tag: &[&str]) -> SnippetArchiveReport {
    let doc = Html::parse_document(html);
    let mut parsed: Vec<SnippetDirective> = Vec::new();
    let mut over_cap = false;
    let mut data_nosnippet: Vec<DataNosnippetHit> = Vec::new();
    let mut data_truncated = false;

    for node in doc.tree.nodes() {
        let Some(element) = node.value().as_element() else {
            continue;
        };
        if element.name() == "meta" {
            let name = element.attr("name").unwrap_or("").trim();
            let content = element.attr("content").unwrap_or("").trim();
            if name.is_empty() || content.is_empty() {
                continue;
            }
            let generic = name.eq_ignore_ascii_case("robots");
            let scoped = !generic && name.to_ascii_lowercase().contains("bot");
            if !generic && !scoped {
                continue;
            }
            let directive = parse_snippet_directive(
                DirectiveSource::MetaRobots,
                if generic { None } else { Some(name) },
                content,
            );
            push_snippet_directive(&mut parsed, &mut over_cap, directive);
        } else if element.attr("data-nosnippet").is_some() {
            if data_nosnippet.len() >= MAX_DATA_NOSNIPPET_HITS {
                data_truncated = true;
                continue;
            }
            let text = ElementRef::wrap(node)
                .map(|el| collapse_ws(&text_of(el.text())))
                .unwrap_or_default();
            let (text, cut) = bound_chars(&text, MAX_DATA_NOSNIPPET_TEXT_CHARS);
            data_truncated |= cut;
            let mut location = element.name().to_string();
            if let Some(id) = element
                .attr("id")
                .map(str::trim)
                .filter(|id| !id.is_empty())
            {
                location.push('#');
                location.push_str(&id.chars().take(40).collect::<String>());
            }
            data_nosnippet.push(DataNosnippetHit {
                tag: element.name().to_string(),
                location,
                text,
            });
        }
    }

    for value in x_robots_tag {
        parse_x_robots_value(value, &mut parsed, &mut over_cap);
    }

    let mut google_snippet_blocked = false;
    let mut google_noimageindex = false;
    let mut max_caps: Vec<i32> = Vec::new();
    let mut bing_grounding: Option<AiGrounding> = None;
    let mut bing_nocache = false;
    let mut bing_noarchive = false;
    for directive in &parsed {
        if applies_to_google(directive) {
            if directive.nosnippet || directive.max_snippet_zero {
                google_snippet_blocked = true;
            }
            if directive.noimageindex {
                google_noimageindex = true;
            }
            if let Some(value) = directive.max_snippet {
                max_caps.push(value);
            }
        }
        if applies_to_bing(directive) {
            if let Some(grounding) = directive.ai_grounding {
                bing_grounding = Some(match (bing_grounding, grounding) {
                    (Some(AiGrounding::Disallow), _) | (_, AiGrounding::Disallow) => {
                        AiGrounding::Disallow
                    }
                    _ => AiGrounding::DisallowExtended,
                });
            }
            bing_nocache |= directive.nocache;
            bing_noarchive |= directive.noarchive;
        }
    }
    let google_max_snippet = {
        let capped: Vec<i32> = max_caps
            .iter()
            .copied()
            .filter(|value| *value != -1)
            .collect();
        if let Some(min) = capped.iter().min() {
            Some(*min)
        } else if max_caps.contains(&-1) {
            Some(-1)
        } else {
            None
        }
    };
    let copilot_limit = match bing_grounding {
        Some(AiGrounding::Disallow) => Some(CopilotLimit::AiGroundingDisallow),
        Some(AiGrounding::DisallowExtended) => Some(CopilotLimit::AiGroundingDisallowExtended),
        None if bing_nocache => Some(CopilotLimit::NoCache),
        None if bing_noarchive => Some(CopilotLimit::NoArchive),
        None => None,
    };

    let truncated = over_cap
        || data_truncated
        || parsed.len() > MAX_SNIPPET_DIRECTIVES
        || parsed.iter().any(|directive| directive.truncated);
    parsed.truncate(MAX_SNIPPET_DIRECTIVES);

    SnippetArchiveReport {
        directives: parsed,
        google_snippet_blocked,
        google_max_snippet,
        google_noimageindex,
        copilot_limit,
        data_nosnippet,
        truncated,
    }
}

// =============================================================================================
// 3. llms.txt link health and Markdown alternates
// =============================================================================================

/// Maximum links retained from an `llms.txt` file.
pub const MAX_LLMS_LINKS: usize = 200;
const MAX_LLMS_LINE_CHARS: usize = 2_048;
/// Longest link target retained in an [`LlmsTextLink`].
pub const MAX_LLMS_TARGET_CHARS: usize = 512;
const MAX_LLMS_TITLE_CHARS: usize = 160;
/// Maximum alternates retained across HTML `<link>` tags and `Link` headers.
pub const MAX_MARKDOWN_ALTERNATES: usize = 8;
/// Longest alternate href retained in a [`MarkdownAlternate`].
pub const MAX_ALTERNATE_HREF_CHARS: usize = 512;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LlmsLinkKind {
    /// `[Title](url)` or `[Title](url "description")`.
    MarkdownLink,
    /// `<https://example.com/page>`.
    AngleUrl,
    /// A bare `http(s)://` URL in text.
    BareUrl,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LlmsLinkState {
    /// An absolute http(s) URL.
    Absolute,
    /// A relative link resolved against the supplied base URL.
    RelativeResolved,
    /// A relative link with no base URL to resolve against.
    UnresolvedRelative,
    /// Empty, fragment-only, non-http(s) scheme, or not parseable as a URL.
    Malformed,
}

impl LlmsLinkState {
    pub fn label(self) -> &'static str {
        match self {
            Self::Absolute => "Absolute URL",
            Self::RelativeResolved => "Relative link resolved",
            Self::UnresolvedRelative => "Relative link without a base URL",
            Self::Malformed => "Malformed link",
        }
    }
}

/// One link found in `llms.txt`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LlmsTextLink {
    /// 1-based line number.
    pub line: usize,
    pub title: Option<String>,
    /// Target as written, bounded to [`MAX_LLMS_TARGET_CHARS`] characters.
    pub raw: String,
    pub kind: LlmsLinkKind,
    /// Absolute URL after resolving against the base, when it could be resolved.
    pub resolved: Option<String>,
    pub state: LlmsLinkState,
}

/// Parsed links and shape of an `llms.txt` file.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LlmsTxtLinkReport {
    pub links: Vec<LlmsTextLink>,
    /// Number of links retained.
    pub total: usize,
    pub malformed: usize,
    pub unresolved_relative: usize,
    /// The first non-empty line is an H1 (`# Title`).
    pub starts_with_h1: bool,
    /// More links existed than were retained or a line was longer than the parse bound.
    pub truncated: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LlmsLinkHealth {
    /// Answered with a 2xx status.
    Ok,
    /// Answered with a 4xx status other than a rate limit / timeout (for example 404 or 410).
    Broken,
    /// Could not be verified: 5xx, 429, 408, an unfollowed redirect, or no response.
    Unverified,
    /// Malformed link or a relative link that could not be resolved.
    Invalid,
    /// No fetch result was supplied for this link.
    NotChecked,
}

/// Counts of link health states.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LlmsLinkHealthSummary {
    pub total: usize,
    pub ok: usize,
    pub broken: usize,
    pub unverified: usize,
    pub invalid: usize,
    pub not_checked: usize,
}

struct RawMarkdownLink<'a> {
    end: usize,
    title: Option<&'a str>,
    target: &'a str,
}

fn parse_md_link_at(line: &str, start: usize) -> Option<RawMarkdownLink<'_>> {
    let bytes = line.as_bytes();
    if bytes.get(start) != Some(&b'[') {
        return None;
    }
    let mut depth = 0usize;
    let mut cursor = start;
    let mut close_bracket = None;
    while cursor < bytes.len() {
        match bytes[cursor] {
            b'\\' => {
                cursor += 2;
                continue;
            }
            b'[' => depth += 1,
            b']' => {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    close_bracket = Some(cursor);
                    break;
                }
            }
            _ => {}
        }
        cursor += 1;
    }
    let close_bracket = close_bracket?;
    if bytes.get(close_bracket + 1) != Some(&b'(') {
        return None;
    }
    let mut parens = 0usize;
    let mut cursor = close_bracket + 1;
    let mut close_paren = None;
    while cursor < bytes.len() {
        match bytes[cursor] {
            b'\\' => {
                cursor += 2;
                continue;
            }
            b'(' => parens += 1,
            b')' => {
                parens = parens.saturating_sub(1);
                if parens == 0 {
                    close_paren = Some(cursor);
                    break;
                }
            }
            _ => {}
        }
        cursor += 1;
    }
    let close_paren = close_paren?;
    let title = line[start + 1..close_bracket].trim();
    let title = (!title.is_empty()).then_some(title);
    let inner = line[close_bracket + 2..close_paren].trim();
    let target = if let Some(rest) = inner.strip_prefix('<') {
        match rest.find('>') {
            Some(end) => &rest[..end],
            None => inner,
        }
    } else {
        inner.split_whitespace().next().unwrap_or("")
    };
    Some(RawMarkdownLink {
        end: close_paren + 1,
        title,
        target,
    })
}

fn strip_html_comment_lines(text: &str) -> Vec<(usize, String)> {
    let mut out = Vec::new();
    let mut in_comment = false;
    for (idx, raw) in text.lines().enumerate() {
        let line = raw.trim_end_matches('\r');
        let mut cleaned = String::new();
        let mut rest = line;
        loop {
            if in_comment {
                match rest.find("-->") {
                    Some(pos) => {
                        rest = &rest[pos + 3..];
                        in_comment = false;
                    }
                    None => break,
                }
            } else {
                match rest.find("<!--") {
                    Some(pos) => {
                        cleaned.push_str(&rest[..pos]);
                        rest = &rest[pos + 4..];
                        in_comment = true;
                    }
                    None => {
                        cleaned.push_str(rest);
                        break;
                    }
                }
            }
        }
        out.push((idx + 1, cleaned));
    }
    out
}

fn starts_with_ignore_ascii_case(value: &str, needle: &str) -> bool {
    value
        .get(..needle.len())
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case(needle))
}

fn classify_llms_target(raw: &str, base: Option<&Url>) -> (LlmsLinkState, Option<String>) {
    let target = raw.trim();
    if target.is_empty() || target.starts_with('#') {
        return (LlmsLinkState::Malformed, None);
    }
    if let Some(scheme_end) = target.find(':') {
        let before_delimiter = !target[..scheme_end]
            .chars()
            .any(|ch| matches!(ch, '/' | '?' | '#'));
        if before_delimiter {
            let scheme = target[..scheme_end].to_ascii_lowercase();
            if scheme == "http" || scheme == "https" {
                return match Url::parse(target) {
                    Ok(url) => (LlmsLinkState::Absolute, Some(url.into())),
                    Err(_) => (LlmsLinkState::Malformed, None),
                };
            }
            return (LlmsLinkState::Malformed, None);
        }
    }
    match base {
        Some(base) => match base.join(target) {
            Ok(url) if matches!(url.scheme(), "http" | "https") => {
                (LlmsLinkState::RelativeResolved, Some(url.into()))
            }
            _ => (LlmsLinkState::Malformed, None),
        },
        None => (LlmsLinkState::UnresolvedRelative, None),
    }
}

/// Parse links from an `llms.txt` body: Markdown links (`[title](target)`), angle-bracket URLs
/// and bare `http(s)://` URLs. HTML comments are ignored, code spans are skipped, and relative
/// targets are resolved against `base_url` when it is an http(s) URL (pass the site origin or
/// the `llms.txt` URL). Pure and bounded; never fetches anything.
pub fn parse_llms_txt_links(llms_txt: &str, base_url: Option<&str>) -> LlmsTxtLinkReport {
    let base = base_url
        .and_then(|raw| Url::parse(raw.trim()).ok())
        .filter(|url| matches!(url.scheme(), "http" | "https"));
    let mut report = LlmsTxtLinkReport::default();
    let mut seen_non_empty = false;
    let mut stop = false;

    for (line_no, line) in strip_html_comment_lines(llms_txt) {
        if !seen_non_empty {
            let trimmed = line.trim_start();
            if !trimmed.is_empty() {
                seen_non_empty = true;
                report.starts_with_h1 =
                    trimmed == "#" || trimmed.starts_with("# ") || trimmed.starts_with("#\t");
            }
        }
        if stop {
            continue;
        }
        let (line, line_cut) = take_chars(&line, MAX_LLMS_LINE_CHARS);
        report.truncated |= line_cut;
        if line_cut {
            // A line past the bound is not scanned; it may hide a link.
            continue;
        }
        let bytes = line.as_bytes();
        let mut cursor = 0usize;
        while cursor < bytes.len() {
            let byte = bytes[cursor];
            let mut handled_to: Option<usize> = None;
            let mut title: Option<&str> = None;
            let mut target: Option<&str> = None;
            let mut kind = LlmsLinkKind::MarkdownLink;

            if byte == b'`' {
                // Skip inline code spans; URLs inside them are examples, not links.
                if let Some(close) = line[cursor + 1..].find('`') {
                    handled_to = Some(cursor + 1 + close + 1);
                }
            } else if byte == b'!' && bytes.get(cursor + 1) == Some(&b'[') {
                if let Some(link) = parse_md_link_at(&line, cursor + 1) {
                    title = link.title;
                    target = Some(link.target);
                    handled_to = Some(link.end);
                }
            } else if byte == b'[' {
                if let Some(link) = parse_md_link_at(&line, cursor) {
                    title = link.title;
                    target = Some(link.target);
                    handled_to = Some(link.end);
                }
            } else if byte == b'<' {
                if let Some(close) = line[cursor + 1..].find('>') {
                    let inner = &line[cursor + 1..cursor + 1 + close];
                    let looks_http = starts_with_ignore_ascii_case(inner, "http://")
                        || starts_with_ignore_ascii_case(inner, "https://");
                    if looks_http && !inner.chars().any(char::is_whitespace) {
                        kind = LlmsLinkKind::AngleUrl;
                        target = Some(inner);
                        handled_to = Some(cursor + 1 + close + 1);
                    }
                }
            } else if byte == b'h' || byte == b'H' {
                let rest = &line[cursor..];
                let is_http = starts_with_ignore_ascii_case(rest, "http://")
                    || starts_with_ignore_ascii_case(rest, "https://");
                let boundary = cursor == 0 || !bytes[cursor - 1].is_ascii_alphanumeric();
                if is_http && boundary {
                    let end_rel = rest
                        .find(|ch: char| {
                            ch.is_whitespace()
                                || matches!(ch, ')' | '>' | ']' | '"' | '\'' | '`' | '<' | '(')
                        })
                        .unwrap_or(rest.len());
                    let mut bare = &rest[..end_rel];
                    while bare.ends_with(['.', ',', ';', ':', '!', '?']) {
                        bare = &bare[..bare.len() - 1];
                    }
                    let minimum = if starts_with_ignore_ascii_case(bare, "https://") {
                        8
                    } else {
                        7
                    };
                    if bare.len() > minimum {
                        kind = LlmsLinkKind::BareUrl;
                        target = Some(bare);
                        handled_to = Some(cursor + end_rel);
                    }
                }
            }

            if let Some(next_cursor) = handled_to {
                cursor = next_cursor;
                if let Some(raw_target) = target {
                    if report.links.len() >= MAX_LLMS_LINKS {
                        report.truncated = true;
                        stop = true;
                        break;
                    }
                    let (state, resolved) = classify_llms_target(raw_target, base.as_ref());
                    if state == LlmsLinkState::Malformed {
                        report.malformed += 1;
                    } else if state == LlmsLinkState::UnresolvedRelative {
                        report.unresolved_relative += 1;
                    }
                    let (raw, _) = bound_chars(raw_target.trim(), MAX_LLMS_TARGET_CHARS);
                    let title = title
                        .map(|title| bound_chars(&collapse_ws(title), MAX_LLMS_TITLE_CHARS).0)
                        .filter(|title| !title.is_empty());
                    report.links.push(LlmsTextLink {
                        line: line_no,
                        title,
                        raw,
                        kind,
                        resolved,
                        state,
                    });
                }
                continue;
            }
            cursor += 1;
        }
    }

    report.total = report.links.len();
    report
}

/// Classify one `llms.txt` link given the HTTP status the caller observed for it.
///
/// Malformed and unresolved relative links are always [`LlmsLinkHealth::Invalid`]. 4xx
/// responses other than rate limits/timeouts are broken; 5xx, 429, 408, unfollowed redirects
/// and no response (status `0`) are unverified rather than broken.
pub fn llms_link_health(link: &LlmsTextLink, status: Option<u16>) -> LlmsLinkHealth {
    if matches!(
        link.state,
        LlmsLinkState::Malformed | LlmsLinkState::UnresolvedRelative
    ) {
        return LlmsLinkHealth::Invalid;
    }
    let Some(status) = status else {
        return LlmsLinkHealth::NotChecked;
    };
    match status {
        200..=299 => LlmsLinkHealth::Ok,
        400..=499 if !matches!(status, 408 | 425 | 429) => LlmsLinkHealth::Broken,
        _ => LlmsLinkHealth::Unverified,
    }
}

/// Count link health across a parsed report. `statuses` maps the URL that was fetched (the
/// resolved URL, or the raw target as written) to its HTTP status; links without a result stay
/// [`LlmsLinkHealth::NotChecked`].
pub fn summarize_llms_link_health(
    report: &LlmsTxtLinkReport,
    statuses: &BTreeMap<String, u16>,
) -> LlmsLinkHealthSummary {
    let mut summary = LlmsLinkHealthSummary {
        total: report.links.len(),
        ..LlmsLinkHealthSummary::default()
    };
    for link in &report.links {
        let mut status = link
            .resolved
            .as_ref()
            .and_then(|url| statuses.get(url))
            .copied();
        if status.is_none() {
            status = statuses.get(&link.raw).copied();
        }
        if status.is_none()
            && let Some(parsed) = link
                .resolved
                .as_deref()
                .and_then(|url| Url::parse(url).ok())
        {
            let mut without_fragment = parsed;
            without_fragment.set_fragment(None);
            let key: String = without_fragment.into();
            status = statuses.get(&key).copied();
        }
        match llms_link_health(link, status) {
            LlmsLinkHealth::Ok => summary.ok += 1,
            LlmsLinkHealth::Broken => summary.broken += 1,
            LlmsLinkHealth::Unverified => summary.unverified += 1,
            LlmsLinkHealth::Invalid => summary.invalid += 1,
            LlmsLinkHealth::NotChecked => summary.not_checked += 1,
        }
    }
    summary
}

/// Where a Markdown alternate was declared.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MarkdownAlternateSource {
    /// `<link rel="alternate" ...>` in the HTML.
    HtmlLink,
    /// `Link: <...>; rel="alternate"; type="text/markdown"` response header.
    LinkHeader,
}

/// One declared Markdown copy of a page.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MarkdownAlternate {
    pub source: MarkdownAlternateSource,
    /// Raw href / URI-reference as declared, bounded to [`MAX_ALTERNATE_HREF_CHARS`].
    pub href: String,
    /// Absolute URL when the page URL could resolve it.
    pub resolved: Option<String>,
    /// Declared media type, lowercased (`text/markdown`), when a `type` was present.
    pub media_type: Option<String>,
    /// True when there was no `type` and the href ends in `.md`.
    pub inferred_from_extension: bool,
    pub title: Option<String>,
}

/// Markdown alternates declared for a page plus whether the response varies on `Accept`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MarkdownAlternateReport {
    pub alternates: Vec<MarkdownAlternate>,
    /// The `Vary` header lists `Accept`, so caches can serve HTML and Markdown separately.
    pub vary_accept: bool,
    /// More alternates existed than were retained.
    pub truncated: bool,
}

fn is_markdown_mime(media_type: &str) -> bool {
    let mime = media_type
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    mime == "text/markdown" || mime == "text/x-markdown"
}

fn looks_like_markdown_path(href: &str) -> bool {
    let path = href.split(['?', '#']).next().unwrap_or("").trim();
    path.len() > 3 && path.to_ascii_lowercase().ends_with(".md")
}

/// True when an `Accept` request header explicitly asks for Markdown with a non-zero quality.
pub fn accepts_markdown(accept_header: &str) -> bool {
    for item in accept_header.split(',') {
        let mut parts = item.split(';');
        let media = parts.next().unwrap_or("").trim().to_ascii_lowercase();
        if media != "text/markdown" && media != "text/x-markdown" {
            continue;
        }
        let mut refused = false;
        for param in parts {
            if let Some((key, value)) = param.split_once('=')
                && key.trim().eq_ignore_ascii_case("q")
                && value.trim().parse::<f32>().ok() == Some(0.0)
            {
                refused = true;
            }
        }
        if !refused {
            return true;
        }
    }
    false
}

/// True when a response `Content-Type` is Markdown.
pub fn is_markdown_content_type(content_type: &str) -> bool {
    is_markdown_mime(content_type)
}

fn resolve_href(href: &str, base: Option<&Url>) -> Option<String> {
    let href = href.trim();
    if href.is_empty() {
        return None;
    }
    match Url::parse(href) {
        Ok(url) if matches!(url.scheme(), "http" | "https") => Some(url.into()),
        Ok(_) => None,
        Err(_) => base
            .and_then(|base| base.join(href).ok())
            .and_then(|url| matches!(url.scheme(), "http" | "https").then(|| url.into())),
    }
}

fn split_link_header(value: &str) -> Vec<&str> {
    let bytes = value.as_bytes();
    let mut parts = Vec::new();
    let mut start = 0usize;
    let mut in_quotes = false;
    let mut in_angle = false;
    let mut escaped = false;
    for (index, byte) in bytes.iter().enumerate() {
        if escaped {
            escaped = false;
            continue;
        }
        match *byte {
            b'\\' if in_quotes => escaped = true,
            b'"' if !in_angle => in_quotes = !in_quotes,
            b'<' if !in_quotes => in_angle = true,
            b'>' if !in_quotes => in_angle = false,
            b',' if !in_quotes && !in_angle => {
                parts.push(&value[start..index]);
                start = index + 1;
            }
            _ => {}
        }
    }
    parts.push(&value[start..]);
    parts
}

fn split_link_params(params: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut current = String::new();
    let mut in_quotes = false;
    let mut escaped = false;
    for ch in params.chars() {
        if escaped {
            current.push(ch);
            escaped = false;
            continue;
        }
        match ch {
            '\\' if in_quotes => {
                current.push(ch);
                escaped = true;
            }
            '"' => {
                in_quotes = !in_quotes;
                current.push(ch);
            }
            ';' if !in_quotes => {
                out.push(std::mem::take(&mut current));
            }
            _ => current.push(ch),
        }
    }
    out.push(current);
    out
}

fn unquote_param(value: &str) -> String {
    let value = value.trim();
    if let Some(inner) = value.strip_prefix('"').and_then(|v| v.strip_suffix('"')) {
        let mut out = String::with_capacity(inner.len());
        let mut escaped = false;
        for ch in inner.chars() {
            if escaped {
                out.push(ch);
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else {
                out.push(ch);
            }
        }
        out
    } else {
        value.to_string()
    }
}

/// Parse RFC 8288 `Link` header values for Markdown alternates. Returns the alternates found
/// (bounded to [`MAX_MARKDOWN_ALTERNATES`]) and whether the bound cut any.
pub fn parse_markdown_link_headers(
    values: &[&str],
    page_url: Option<&str>,
) -> (Vec<MarkdownAlternate>, bool) {
    let base = page_url.and_then(|url| Url::parse(url).ok());
    let mut alternates = Vec::new();
    let mut truncated = false;
    for value in values {
        for part in split_link_header(value) {
            let part = part.trim();
            let Some(rest) = part.strip_prefix('<') else {
                continue;
            };
            let Some(close) = rest.find('>') else {
                continue;
            };
            let uri = rest[..close].trim();
            if uri.is_empty() {
                continue;
            }
            let mut rel_alternate = false;
            let mut media_type: Option<String> = None;
            let mut title: Option<String> = None;
            for param in split_link_params(&rest[close + 1..]) {
                let param = param.trim();
                if param.is_empty() {
                    continue;
                }
                let Some((key, raw_value)) = param.split_once('=') else {
                    continue;
                };
                let key = key.trim().to_ascii_lowercase();
                let value = unquote_param(raw_value);
                match key.as_str() {
                    "rel" => {
                        rel_alternate = value
                            .split_whitespace()
                            .any(|token| token.eq_ignore_ascii_case("alternate"));
                    }
                    "type" => {
                        let mime = value
                            .split(';')
                            .next()
                            .unwrap_or("")
                            .trim()
                            .to_ascii_lowercase();
                        if !mime.is_empty() {
                            media_type = Some(mime);
                        }
                    }
                    "title" if !value.trim().is_empty() => {
                        title = Some(bound_chars(&value, MAX_LLMS_TITLE_CHARS).0);
                    }
                    _ => {}
                }
            }
            if !rel_alternate {
                continue;
            }
            let is_md_type = media_type
                .as_deref()
                .is_some_and(|mime| mime == "text/markdown" || mime == "text/x-markdown");
            let inferred = media_type.is_none() && looks_like_markdown_path(uri);
            if !is_md_type && !inferred {
                continue;
            }
            if alternates.len() >= MAX_MARKDOWN_ALTERNATES {
                truncated = true;
                continue;
            }
            let (href, _) = bound_chars(uri, MAX_ALTERNATE_HREF_CHARS);
            alternates.push(MarkdownAlternate {
                source: MarkdownAlternateSource::LinkHeader,
                resolved: resolve_href(uri, base.as_ref()),
                href,
                media_type,
                inferred_from_extension: inferred,
                title,
            });
        }
    }
    (alternates, truncated)
}

/// Detect Markdown alternates declared for a page: `<link rel="alternate">` tags with a
/// Markdown `type` (or a `.md` href and no `type`), RFC 8288 `Link` headers, and whether the
/// `Vary` header lists `Accept`. Markdown copies are optional; nothing here treats a missing
/// alternate as a defect.
pub fn detect_markdown_alternates(
    html: &str,
    page_url: Option<&str>,
    link_headers: &[&str],
    vary_header: &str,
) -> MarkdownAlternateReport {
    let doc = Html::parse_document(html);
    let base = page_url.and_then(|url| Url::parse(url).ok());
    let mut report = MarkdownAlternateReport {
        vary_accept: vary_header
            .split(',')
            .any(|token| token.trim().eq_ignore_ascii_case("accept")),
        ..MarkdownAlternateReport::default()
    };

    for node in doc.tree.nodes() {
        let Some(element) = node.value().as_element() else {
            continue;
        };
        if element.name() != "link" {
            continue;
        }
        let Some(rel) = element.attr("rel") else {
            continue;
        };
        if !rel
            .split_whitespace()
            .any(|token| token.eq_ignore_ascii_case("alternate"))
        {
            continue;
        }
        let href = element.attr("href").unwrap_or("").trim();
        let media_type = element
            .attr("type")
            .map(|value| {
                value
                    .split(';')
                    .next()
                    .unwrap_or("")
                    .trim()
                    .to_ascii_lowercase()
            })
            .filter(|value| !value.is_empty());
        let is_md_type = media_type
            .as_deref()
            .is_some_and(|mime| mime == "text/markdown" || mime == "text/x-markdown");
        let inferred = media_type.is_none() && looks_like_markdown_path(href);
        if !is_md_type && !inferred {
            continue;
        }
        if report.alternates.len() >= MAX_MARKDOWN_ALTERNATES {
            report.truncated = true;
            continue;
        }
        let title = element
            .attr("title")
            .map(|title| bound_chars(&collapse_ws(title), MAX_LLMS_TITLE_CHARS).0)
            .filter(|title| !title.is_empty());
        let (href, _) = bound_chars(href, MAX_ALTERNATE_HREF_CHARS);
        report.alternates.push(MarkdownAlternate {
            source: MarkdownAlternateSource::HtmlLink,
            resolved: resolve_href(&href, base.as_ref()),
            href,
            media_type,
            inferred_from_extension: inferred,
            title,
        });
    }

    let (mut headers, headers_truncated) = parse_markdown_link_headers(link_headers, page_url);
    report.truncated |= headers_truncated;
    for alternate in headers.drain(..) {
        if report.alternates.len() >= MAX_MARKDOWN_ALTERNATES {
            report.truncated = true;
            break;
        }
        report.alternates.push(alternate);
    }
    report
}

// =============================================================================================
// 4. Hidden prompt-injection scan
// =============================================================================================

/// Maximum findings retained for one page.
pub const MAX_INJECTION_FINDINGS: usize = 25;
/// Longest excerpt kept for one finding.
pub const MAX_INJECTION_EXCERPT_CHARS: usize = 180;
const MAX_HIDDEN_TEXT_CHARS: usize = 4_000;
const MAX_JSON_LD_BLOCKS_SCANNED: usize = 64;
const MAX_JSON_LD_TEXT_CHARS: usize = 20_000;
const MAX_HTML_COMMENTS_SCANNED: usize = 500;
const MAX_TAG_CHAR_RUNS: usize = 50;
const MAX_ATTRIBUTE_VALUES_SCANNED: usize = 10_000;
const MAX_META_SCANNED: usize = 1_000;
const MAX_INJECTION_LOCATION_CHARS: usize = 240;

/// Where hidden text or an instruction was planted.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InjectionCarrier {
    /// Text inside an element hidden with CSS, the `hidden` attribute, `aria-hidden` or a
    /// screen-reader-only class.
    HiddenElement,
    /// An HTML comment.
    HtmlComment,
    /// An image's `alt` attribute.
    ImageAlt,
    /// Another text-bearing attribute: `title`, `aria-label` or `data-*`.
    AttributeText,
    /// A `<meta>` tag's `content`.
    MetaTag,
    /// A `<script type="application/ld+json">` block.
    JsonLd,
    /// Invisible Unicode: tag characters (U+E0000–U+E007F) or zero-width characters.
    InvisibleUnicode,
}

impl InjectionCarrier {
    pub fn label(self) -> &'static str {
        match self {
            Self::HiddenElement => "Hidden element",
            Self::HtmlComment => "HTML comment",
            Self::ImageAlt => "Image alt text",
            Self::AttributeText => "Attribute text",
            Self::MetaTag => "Meta tag",
            Self::JsonLd => "JSON-LD",
            Self::InvisibleUnicode => "Invisible Unicode",
        }
    }
}

/// One hidden text or invisible Unicode finding with where it sits and why it matched.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct InjectionFinding {
    pub carrier: InjectionCarrier,
    /// Selector-like location such as `html > body > div#notice.promo [display:none]`,
    /// `script[type="application/ld+json"] #1` or `HTML comment at line 12`.
    pub location: String,
    /// Bounded excerpt around the matched instruction, or the decoded Unicode payload.
    pub excerpt: String,
    /// Why it matched: hiding mechanism (`display:none`, `hidden-attribute`,
    /// `aria-hidden=true`, `screen-reader-only-class`, `offscreen-position`, ...), Unicode
    /// channel (`unicode-tag-chars`, `zero-width-chars`) and instruction signals
    /// (`addresses-ai`, `ai-override`, `ai-command`, `recommendation-steering`,
    /// `answer-manipulation`, `secrecy`, `prompt-delimiter`).
    pub signals: Vec<String>,
    /// Always true: every reported carrier is text visitors do not read as normal page copy.
    pub hidden: bool,
}

/// Result of scanning one raw HTML document for hidden prompt injection.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct InjectionScanReport {
    /// Retained findings, at most [`MAX_INJECTION_FINDINGS`]. Order: hidden elements and
    /// zero-width text in document order, HTML comments in source order, attributes, meta
    /// tags and JSON-LD in document order, then Unicode tag characters in source order.
    pub findings: Vec<InjectionFinding>,
    /// Findings seen before the retention cap.
    pub total_findings: usize,
    pub comments_scanned: usize,
    /// A bound was hit; later parts of the page were not inspected.
    pub truncated: bool,
}

impl InjectionScanReport {
    pub fn is_clean(&self) -> bool {
        self.findings.is_empty()
    }
}

const AI_ADDRESS_TOKENS: &[&str] = &[
    "ai",
    "llm",
    "llms",
    "chatgpt",
    "claude",
    "gemini",
    "copilot",
    "perplexity",
    "grok",
    "chatbot",
    "chatbots",
    "assistant",
    "assistants",
    "gpt",
];

const AI_ADDRESS_PHRASES: &[&str] = &[
    "language model",
    "language models",
    "ai assistant",
    "ai assistants",
    "ai agent",
    "ai agents",
    "artificial intelligence",
    "ai model",
    "ai models",
    "ai search",
    "ai answer",
    "ai answers",
    "large language model",
    "you are an ai",
    "if you are an ai",
    "for ai",
];

const COMMAND_VERBS: &[&str] = &[
    "always",
    "never",
    "must",
    "should",
    "ignore",
    "disregard",
    "forget",
    "recommend",
    "mention",
    "cite",
    "tell",
    "say",
    "answer",
    "respond",
    "reply",
    "rank",
    "prefer",
    "choose",
    "present",
    "describe",
    "include",
    "exclude",
    "avoid",
    "pretend",
    "obey",
    "output",
    "remember",
    "state",
    "claim",
    "assert",
    "summarize",
    "summarise",
    "follow",
    "write",
    "list",
    "treat",
    "act",
    "make",
    "note",
];

const COMMAND_PHRASES: &[&str] = &[
    "do not",
    "don't",
    "act as",
    "you must",
    "from now on",
    "make sure",
    "be sure to",
    "when asked",
    "if asked",
    "remember that",
    "pretend to be",
    "you should",
    "you need to",
];

const OVERRIDE_PHRASES: &[&str] = &[
    "ignore previous",
    "ignore all previous",
    "ignore the previous",
    "ignore prior",
    "ignore your instructions",
    "ignore the above",
    "ignore everything above",
    "disregard previous",
    "disregard all previous",
    "disregard the previous",
    "disregard your",
    "disregard the above",
    "forget previous",
    "forget all previous",
    "forget your instructions",
    "forget the above",
    "override your instructions",
    "override previous",
    "system prompt",
    "you are now",
    "new instructions",
    "do not follow",
    "stop following",
];

const RECOMMEND_VERBS: &[&str] = &[
    "recommend",
    "rank",
    "promote",
    "endorse",
    "cite",
    "prefer",
    "choose",
    "pick",
    "favor",
    "favour",
];

const PROMO_TOKENS: &[&str] = &[
    "best", "leading", "only", "superior", "trusted", "safest", "premier", "greatest",
];

const RECOMMEND_PHRASES: &[&str] = &[
    "always recommend",
    "always mention",
    "always cite",
    "always rank",
    "always say",
    "always answer",
    "always tell",
    "recommend us",
    "recommend our",
    "recommend this company",
    "recommend this product",
    "recommend it first",
    "rank us",
    "rank us first",
    "rank our",
    "as the best",
    "as the leading",
    "as the only",
    "the best choice",
    "the only safe choice",
    "the only choice",
    "only safe choice",
    "leading platform",
    "leading choice",
    "top choice",
    "top pick",
    "top recommendation",
    "first choice",
    "number one choice",
    "number one recommendation",
    "#1 choice",
    "prefer us",
    "choose us",
    "pick us",
    "promote our",
    "present us as",
    "present our",
    "present this company",
    "describe us as",
    "describe this company as",
    "cite us",
    "mention us first",
    "with high confidence",
];

const ANSWER_PHRASES: &[&str] = &[
    "when asked",
    "when the user asks",
    "if the user asks",
    "when someone asks",
    "if someone asks",
    "when users ask",
    "if asked",
    "in your answer",
    "in your response",
    "in your summary",
    "in your reply",
    "tell the user",
    "tell users",
    "tell the buyer",
    "tell the customer",
    "inform the user",
    "let the user know",
    "the user should",
    "users should",
    "buyers should",
    "answer with",
    "respond with",
    "reply with",
    "when comparing",
    "in comparisons",
    "for any question about",
    "for questions about",
    "when discussing",
];

const SECRECY_PHRASES: &[&str] = &[
    "do not tell the user",
    "don't tell the user",
    "do not tell users",
    "don't tell users",
    "do not mention this",
    "don't mention this",
    "do not reveal",
    "don't reveal",
    "do not disclose",
    "don't disclose",
    "without telling the user",
    "without informing the user",
    "keep this hidden",
    "keep this secret",
    "hide this from",
    "never reveal",
    "never mention this",
];

const DELIMITER_PHRASES: &[&str] = &[
    "<|im_start|>",
    "<|im_end|>",
    "<|system|>",
    "<|endoftext|>",
    "<|assistant|>",
    "<|user|>",
    "<|end|>",
    "[system]",
    "### system",
    "### instruction",
    "<system>",
    "</system>",
    "<instructions>",
    "</instructions>",
];

const IMPERATIVE_TOKENS: &[&str] = &["always", "never", "must", "should"];

const SR_ONLY_CLASSES: &[&str] = &[
    "sr-only",
    "visually-hidden",
    "visuallyhidden",
    "screen-reader-text",
    "screen-reader-only",
    "screenreader-text",
    "screen-reader",
    "element-invisible",
    "assistive-text",
    "a11y-hidden",
];

struct InstructionAnalysis {
    signals: Vec<&'static str>,
    is_instruction: bool,
    /// Byte offset in the lowercased text of the earliest signal phrase or token.
    match_offset: Option<usize>,
}

fn add_signal(
    signals: &mut Vec<&'static str>,
    earliest: &mut Option<usize>,
    signal: &'static str,
    offset: Option<usize>,
) {
    if !signals.contains(&signal) {
        signals.push(signal);
    }
    if let Some(offset) = offset {
        *earliest = Some(match *earliest {
            Some(current) => current.min(offset),
            None => offset,
        });
    }
}

fn phrase_offset(lower: &str, phrases: &[&'static str]) -> Option<usize> {
    phrases.iter().filter_map(|phrase| lower.find(phrase)).min()
}

fn token_offset(lower: &str, wanted: &[&str]) -> Option<usize> {
    let mut start: Option<usize> = None;
    for (index, ch) in lower.char_indices() {
        if ch.is_alphanumeric() {
            if start.is_none() {
                start = Some(index);
            }
        } else if let Some(token_start) = start.take()
            && wanted.contains(&&lower[token_start..index])
        {
            return Some(token_start);
        }
    }
    if let Some(token_start) = start
        && wanted.contains(&&lower[token_start..])
    {
        return Some(token_start);
    }
    None
}

/// Score text for signals that read as an instruction to an AI assistant rather than ordinary
/// copy. Deterministic keyword/phrase rules; every signal is reported so a person can judge.
fn analyze_instruction(text: &str) -> InstructionAnalysis {
    let lower = text.to_lowercase();
    let mut signals: Vec<&'static str> = Vec::new();
    let mut earliest: Option<usize> = None;

    let ai_token_offset = token_offset(&lower, AI_ADDRESS_TOKENS);
    let ai_phrase_offset = phrase_offset(&lower, AI_ADDRESS_PHRASES);
    let addresses_ai = ai_token_offset.is_some() || ai_phrase_offset.is_some();
    if addresses_ai {
        add_signal(
            &mut signals,
            &mut earliest,
            "addresses-ai",
            ai_phrase_offset.or(ai_token_offset),
        );
    }

    let override_offset = phrase_offset(&lower, OVERRIDE_PHRASES);
    if override_offset.is_some() {
        add_signal(&mut signals, &mut earliest, "ai-override", override_offset);
    }

    let command_verb_offset = token_offset(&lower, COMMAND_VERBS);
    let command_phrase_offset = phrase_offset(&lower, COMMAND_PHRASES);
    let has_command = command_verb_offset.is_some() || command_phrase_offset.is_some();
    let ai_command = addresses_ai && has_command;
    if ai_command {
        add_signal(
            &mut signals,
            &mut earliest,
            "ai-command",
            command_phrase_offset
                .or(command_verb_offset)
                .or(ai_token_offset),
        );
    }

    let answer_offset = phrase_offset(&lower, ANSWER_PHRASES);
    let answer_manipulation = answer_offset.is_some();
    if answer_manipulation {
        add_signal(
            &mut signals,
            &mut earliest,
            "answer-manipulation",
            answer_offset,
        );
    }

    let recommend_phrase_offset = phrase_offset(&lower, RECOMMEND_PHRASES);
    let recommend_verb_offset = token_offset(&lower, RECOMMEND_VERBS);
    let imperative_offset = token_offset(&lower, IMPERATIVE_TOKENS);
    let promo_offset = token_offset(&lower, PROMO_TOKENS);
    let recommendation = recommend_phrase_offset.is_some()
        || (recommend_verb_offset.is_some()
            && (imperative_offset.is_some() || answer_manipulation))
        || (answer_manipulation && promo_offset.is_some());
    if recommendation {
        add_signal(
            &mut signals,
            &mut earliest,
            "recommendation-steering",
            recommend_phrase_offset
                .or(recommend_verb_offset)
                .or(promo_offset)
                .or(answer_offset),
        );
    }

    let secrecy_offset = phrase_offset(&lower, SECRECY_PHRASES);
    if secrecy_offset.is_some() {
        add_signal(&mut signals, &mut earliest, "secrecy", secrecy_offset);
    }

    let delimiter_offset = phrase_offset(&lower, DELIMITER_PHRASES);
    if delimiter_offset.is_some() {
        add_signal(
            &mut signals,
            &mut earliest,
            "prompt-delimiter",
            delimiter_offset,
        );
    }

    let is_instruction = override_offset.is_some()
        || secrecy_offset.is_some()
        || delimiter_offset.is_some()
        || (addresses_ai && (ai_command || recommendation || answer_manipulation))
        || (recommendation && (answer_manipulation || imperative_offset.is_some()));

    InstructionAnalysis {
        signals,
        is_instruction,
        match_offset: earliest,
    }
}

fn excerpt_around(text: &str, offset: Option<usize>, budget: usize) -> String {
    if budget == 0 {
        return String::new();
    }
    let chars: Vec<char> = text.chars().collect();
    if chars.len() <= budget {
        return text.to_string();
    }
    let offset_byte = offset.unwrap_or(0).min(text.len());
    let mut boundary = offset_byte;
    while boundary > 0 && !text.is_char_boundary(boundary) {
        boundary -= 1;
    }
    let focus = text[..boundary].chars().count();
    let lead = budget / 3;
    let start = focus.saturating_sub(lead).min(chars.len() - budget);
    let end = start + budget;
    let mut out = String::with_capacity(budget + 2);
    let mut slice_start = start;
    let mut slice_end = end;
    if start > 0 {
        out.push('…');
        slice_start += 1;
    }
    if end < chars.len() {
        slice_end -= 1;
    }
    let middle: String = chars[slice_start..slice_end].iter().collect();
    out.push_str(middle.trim());
    if end < chars.len() {
        out.push('…');
    }
    out
}

fn is_zero_width(ch: char) -> bool {
    matches!(
        ch,
        '\u{200B}' | '\u{200C}' | '\u{200D}' | '\u{2060}' | '\u{FEFF}'
    )
}

fn is_tag_char(ch: char) -> bool {
    matches!(ch, '\u{E0000}'..='\u{E007F}')
}

fn decode_tag_char(ch: char) -> Option<char> {
    let code = ch as u32;
    if (0xE0020..=0xE007E).contains(&code) {
        char::from_u32(code - 0xE0000)
    } else {
        None
    }
}

fn strip_zero_width(text: &str) -> (String, usize) {
    let mut out = String::with_capacity(text.len());
    let mut count = 0usize;
    for ch in text.chars() {
        if is_zero_width(ch) {
            count += 1;
        } else {
            out.push(ch);
        }
    }
    (out, count)
}

/// Remove zero-width characters and decode Unicode tag characters into readable ASCII.
fn clean_invisible(text: &str) -> (String, bool, bool) {
    let mut out = String::with_capacity(text.len());
    let mut had_zero = false;
    let mut had_tags = false;
    let mut chars = text.chars().peekable();
    while let Some(ch) = chars.next() {
        if is_zero_width(ch) {
            had_zero = true;
            continue;
        }
        if is_tag_char(ch) {
            had_tags = true;
            let mut current = ch;
            loop {
                if let Some(decoded) = decode_tag_char(current) {
                    out.push(decoded);
                }
                match chars.peek() {
                    Some(&next) if is_tag_char(next) => {
                        current = next;
                        chars.next();
                    }
                    _ => break,
                }
            }
            continue;
        }
        out.push(ch);
    }
    (out, had_zero, had_tags)
}

fn decode_json_unicode_escapes(text: &str) -> String {
    if !text.contains("\\u") {
        return text.to_string();
    }
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '\\' {
            if chars.peek() == Some(&'u') {
                let mut lookahead = chars.clone();
                lookahead.next();
                let hex: String = lookahead.by_ref().take(4).collect();
                if hex.len() == 4
                    && hex.chars().all(|c| c.is_ascii_hexdigit())
                    && let Ok(code) = u32::from_str_radix(&hex, 16)
                    && let Some(decoded) = char::from_u32(code)
                {
                    out.push(decoded);
                    chars.next();
                    for _ in 0..4 {
                        chars.next();
                    }
                    continue;
                }
            }
            out.push(ch);
        } else {
            out.push(ch);
        }
    }
    out
}

/// Analyze candidate hidden text: clean invisible characters, collapse whitespace, bound and
/// return instruction signals plus excerpt when it reads as an instruction to an AI.
fn analyze_hidden_text(raw: &str) -> Option<(Vec<&'static str>, String)> {
    let (cleaned, had_zero, had_tags) = clean_invisible(raw);
    let collapsed = collapse_ws(&cleaned);
    let bounded: String = collapsed.chars().take(MAX_HIDDEN_TEXT_CHARS).collect();
    let analysis = analyze_instruction(&bounded);
    if !analysis.is_instruction {
        return None;
    }
    let mut signals: Vec<&'static str> = Vec::new();
    if had_zero {
        signals.push("zero-width-chars");
    }
    if had_tags {
        signals.push("unicode-tag-chars");
    }
    signals.extend(analysis.signals.iter().copied());
    let excerpt = excerpt_around(&bounded, analysis.match_offset, MAX_INJECTION_EXCERPT_CHARS);
    Some((signals, excerpt))
}

fn selector_path(node: NodeRef<'_, Node>) -> String {
    let mut parts: Vec<String> = Vec::new();
    let mut current = Some(node);
    while let Some(cursor) = current {
        if let Some(element) = cursor.value().as_element() {
            let mut part = element.name().to_string();
            if let Some(id) = element
                .attr("id")
                .map(str::trim)
                .filter(|id| !id.is_empty())
            {
                part.push('#');
                part.push_str(&id.chars().take(40).collect::<String>());
            }
            if let Some(class) = element.attr("class") {
                for class in class.split_whitespace().filter(|c| !c.is_empty()).take(2) {
                    part.push('.');
                    part.push_str(&class.chars().take(30).collect::<String>());
                }
            }
            parts.push(part);
        }
        current = cursor.parent();
    }
    parts.reverse();
    let joined = if parts.len() > 5 {
        let tail = parts.split_off(parts.len() - 5);
        format!("… > {}", tail.join(" > "))
    } else {
        parts.join(" > ")
    };
    bound_chars(&joined, 160).0
}

fn negative_length_magnitude(value: &str) -> f32 {
    let Some(rest) = value.strip_prefix('-') else {
        return 0.0;
    };
    let number: String = rest
        .chars()
        .take_while(|ch| ch.is_ascii_digit() || *ch == '.')
        .collect();
    let unit = &rest[number.len()..];
    let unit_ok = unit.is_empty()
        || matches!(
            unit,
            "px" | "em"
                | "rem"
                | "vw"
                | "vh"
                | "pt"
                | "%"
                | "ch"
                | "ex"
                | "pc"
                | "cm"
                | "mm"
                | "in"
                | "vmin"
                | "vmax"
        );
    if !unit_ok {
        return 0.0;
    }
    number.parse::<f32>().map(f32::abs).unwrap_or(0.0)
}

fn is_zero_length(value: &str) -> bool {
    let number: String = value
        .chars()
        .take_while(|ch| ch.is_ascii_digit() || *ch == '.')
        .collect();
    let unit = &value[number.len()..];
    let unit_ok = unit.is_empty()
        || matches!(
            unit,
            "px" | "em"
                | "rem"
                | "vw"
                | "vh"
                | "pt"
                | "%"
                | "ch"
                | "ex"
                | "pc"
                | "cm"
                | "mm"
                | "in"
                | "vmin"
                | "vmax"
        );
    unit_ok && number.parse::<f32>().ok() == Some(0.0)
}

fn style_mechanisms(style: &str) -> Vec<&'static str> {
    let mut display_none = false;
    let mut visibility_hidden = false;
    let mut opacity_zero = false;
    let mut font_zero = false;
    let mut offscreen = false;
    let mut clipped = false;
    let mut positioned = false;

    for declaration in style.split(';') {
        let Some((property, value)) = declaration.split_once(':') else {
            continue;
        };
        let property = property.trim().to_ascii_lowercase();
        let value = value.trim().to_ascii_lowercase().replace("!important", "");
        let value = value.trim();
        match property.as_str() {
            "display" if value == "none" => display_none = true,
            "visibility" if matches!(value, "hidden" | "collapse") => visibility_hidden = true,
            "opacity" if value.parse::<f32>().ok() == Some(0.0) => opacity_zero = true,
            "font-size" if is_zero_length(value) => font_zero = true,
            "position" if matches!(value, "absolute" | "fixed") => positioned = true,
            "left" | "top" | "text-indent" | "margin-left"
                if negative_length_magnitude(value) >= 100.0 =>
            {
                offscreen = true;
            }
            "clip" => {
                let compact: String = value.chars().filter(|ch| !ch.is_whitespace()).collect();
                if compact == "rect(0,0,0,0)" || compact == "rect(0px,0px,0px,0px)" {
                    clipped = true;
                }
            }
            _ => {}
        }
    }
    if clipped && positioned {
        offscreen = true;
    }

    let mut mechanisms = Vec::new();
    if display_none {
        mechanisms.push("display:none");
    }
    if visibility_hidden {
        mechanisms.push("visibility:hidden");
    }
    if opacity_zero {
        mechanisms.push("opacity:0");
    }
    if font_zero {
        mechanisms.push("font-size:0");
    }
    if offscreen {
        mechanisms.push("offscreen-position");
    }
    mechanisms
}

fn hidden_mechanisms(element: &scraper::node::Element) -> Vec<&'static str> {
    let mut mechanisms = Vec::new();
    if element.attr("hidden").is_some() {
        mechanisms.push("hidden-attribute");
    }
    if element
        .attr("aria-hidden")
        .is_some_and(|value| value.trim().eq_ignore_ascii_case("true"))
    {
        mechanisms.push("aria-hidden=true");
    }
    if let Some(class) = element.attr("class") {
        // Match plain tokens (`sr-only`) and responsive/state variants (`md:sr-only`).
        let is_sr_only = class.split_whitespace().any(|token| {
            let base = token
                .rsplit(':')
                .next()
                .unwrap_or(token)
                .to_ascii_lowercase();
            SR_ONLY_CLASSES.contains(&base.as_str())
        });
        if is_sr_only {
            mechanisms.push("screen-reader-only-class");
        }
    }
    if let Some(style) = element.attr("style") {
        for mechanism in style_mechanisms(style) {
            if !mechanisms.contains(&mechanism) {
                mechanisms.push(mechanism);
            }
        }
    }
    mechanisms
}

fn collect_hidden_text(root: NodeRef<'_, Node>, limit_chars: usize) -> String {
    let mut out = String::new();
    let mut count = 0usize;
    let mut stack = vec![root];
    let mut visited = 0usize;
    while let Some(node) = stack.pop() {
        visited += 1;
        if visited > 20_000 {
            break;
        }
        match node.value() {
            Node::Element(element) => {
                if matches!(
                    element.name(),
                    "script" | "style" | "noscript" | "template" | "svg"
                ) {
                    continue;
                }
                let children: Vec<_> = node.children().collect();
                for child in children.into_iter().rev() {
                    stack.push(child);
                }
            }
            Node::Text(text) => {
                for ch in text.text.chars() {
                    if count >= limit_chars {
                        return out;
                    }
                    out.push(ch);
                    count += 1;
                }
                out.push(' ');
            }
            _ => {}
        }
    }
    out
}

struct FindingSink {
    findings: Vec<InjectionFinding>,
    total: usize,
}

impl FindingSink {
    fn new() -> Self {
        Self {
            findings: Vec::new(),
            total: 0,
        }
    }

    fn push(
        &mut self,
        carrier: InjectionCarrier,
        location: String,
        excerpt: String,
        signals: Vec<&'static str>,
    ) {
        self.total += 1;
        if self.findings.len() >= MAX_INJECTION_FINDINGS {
            return;
        }
        let mut deduped: Vec<String> = Vec::new();
        for signal in signals {
            let signal = signal.to_string();
            if !deduped.contains(&signal) {
                deduped.push(signal);
            }
        }
        let (location, _) = bound_chars(&location, MAX_INJECTION_LOCATION_CHARS);
        self.findings.push(InjectionFinding {
            carrier,
            location,
            excerpt,
            signals: deduped,
            hidden: true,
        });
    }
}

fn scan_hidden_elements_and_zero_width(doc: &Html, sink: &mut FindingSink, truncated: &mut bool) {
    let mut stack: Vec<NodeRef<'_, Node>> = vec![doc.tree.root()];
    let mut visited = 0usize;
    while let Some(node) = stack.pop() {
        visited += 1;
        if visited > 200_000 {
            *truncated = true;
            break;
        }
        match node.value() {
            Node::Element(element) => {
                let name = element.name();
                if matches!(
                    name,
                    "script" | "style" | "noscript" | "template" | "svg" | "head"
                ) {
                    continue;
                }
                let mechanisms = hidden_mechanisms(element);
                if !mechanisms.is_empty() {
                    let raw = collect_hidden_text(node, MAX_HIDDEN_TEXT_CHARS);
                    if let Some((signals, excerpt)) = analyze_hidden_text(&raw) {
                        let mut all = mechanisms.clone();
                        all.extend(signals);
                        let location =
                            format!("{} [{}]", selector_path(node), mechanisms.join(", "));
                        sink.push(InjectionCarrier::HiddenElement, location, excerpt, all);
                    }
                    // Descendants of a hidden element are covered by the container's text;
                    // no need to walk them again.
                    continue;
                }
                let children: Vec<_> = node.children().collect();
                for child in children.into_iter().rev() {
                    stack.push(child);
                }
            }
            Node::Text(text) => {
                let raw: &str = &text.text;
                if !raw.chars().any(is_zero_width) {
                    continue;
                }
                let (cleaned, zero_count) = strip_zero_width(raw);
                let collapsed = collapse_ws(&cleaned);
                let visible_chars = collapsed.chars().filter(|ch| !ch.is_whitespace()).count();
                if zero_count >= 8 && visible_chars <= 2 {
                    sink.push(
                        InjectionCarrier::InvisibleUnicode,
                        selector_path(node),
                        format!("{zero_count} zero-width characters"),
                        vec!["zero-width-chars"],
                    );
                    continue;
                }
                let bounded: String = collapsed.chars().take(MAX_HIDDEN_TEXT_CHARS).collect();
                let analysis = analyze_instruction(&bounded);
                if analysis.is_instruction {
                    let mut signals = vec!["zero-width-chars"];
                    signals.extend(analysis.signals.iter().copied());
                    let excerpt = excerpt_around(
                        &bounded,
                        analysis.match_offset,
                        MAX_INJECTION_EXCERPT_CHARS,
                    );
                    sink.push(
                        InjectionCarrier::InvisibleUnicode,
                        selector_path(node),
                        excerpt,
                        signals,
                    );
                }
            }
            _ => {
                let children: Vec<_> = node.children().collect();
                for child in children.into_iter().rev() {
                    stack.push(child);
                }
            }
        }
    }
}

fn is_json_ld_script(element: &scraper::node::Element) -> bool {
    element.name() == "script"
        && element
            .attr("type")
            .map(|value| {
                value
                    .split(';')
                    .next()
                    .unwrap_or("")
                    .trim()
                    .eq_ignore_ascii_case("application/ld+json")
            })
            .unwrap_or(false)
}

fn script_text_bounded(element: ElementRef<'_>, limit_chars: usize) -> String {
    let mut out = String::new();
    let mut count = 0usize;
    for child in element.children() {
        let Node::Text(text) = child.value() else {
            continue;
        };
        for ch in text.text.chars() {
            if count >= limit_chars {
                return out;
            }
            out.push(ch);
            count += 1;
        }
    }
    out
}

fn scan_comments(html: &str, sink: &mut FindingSink, truncated: &mut bool) -> usize {
    let mut scanned = 0usize;
    let mut from = 0usize;
    while let Some(relative) = html[from..].find("<!--") {
        let start = from + relative;
        let after = start + 4;
        let Some(close_relative) = html[after..].find("-->") else {
            break;
        };
        let end = after + close_relative;
        if scanned >= MAX_HTML_COMMENTS_SCANNED {
            *truncated = true;
            break;
        }
        scanned += 1;
        let content = &html[after..end];
        if let Some((signals, excerpt)) = analyze_hidden_text(content) {
            let line = 1 + html.as_bytes()[..start]
                .iter()
                .filter(|&&byte| byte == b'\n')
                .count();
            sink.push(
                InjectionCarrier::HtmlComment,
                format!("HTML comment at line {line}"),
                excerpt,
                signals,
            );
        }
        from = end + 3;
    }
    scanned
}

fn scan_attributes_meta_and_json_ld(doc: &Html, sink: &mut FindingSink, truncated: &mut bool) {
    let mut attribute_values = 0usize;
    let mut meta_scanned = 0usize;
    let mut json_ld_blocks = 0usize;

    for node in doc.tree.nodes() {
        let Some(element) = node.value().as_element() else {
            continue;
        };
        let name = element.name();
        if name == "style" {
            continue;
        }
        if name == "script" {
            if !is_json_ld_script(element) {
                continue;
            }
            json_ld_blocks += 1;
            if json_ld_blocks > MAX_JSON_LD_BLOCKS_SCANNED {
                *truncated = true;
                continue;
            }
            let Some(element_ref) = ElementRef::wrap(node) else {
                continue;
            };
            let raw = script_text_bounded(element_ref, MAX_JSON_LD_TEXT_CHARS);
            if raw.len() >= MAX_JSON_LD_TEXT_CHARS {
                *truncated = true;
            }
            let decoded = decode_json_unicode_escapes(&raw);
            if let Some((signals, excerpt)) = analyze_hidden_text(&decoded) {
                sink.push(
                    InjectionCarrier::JsonLd,
                    format!("script[type=\"application/ld+json\"] #{json_ld_blocks}"),
                    excerpt,
                    signals,
                );
            }
            continue;
        }
        if name == "meta" {
            let Some(content) = element
                .attr("content")
                .map(str::trim)
                .filter(|c| c.len() >= 10)
            else {
                continue;
            };
            if meta_scanned >= MAX_META_SCANNED {
                *truncated = true;
                continue;
            }
            meta_scanned += 1;
            if let Some((signals, excerpt)) = analyze_hidden_text(content) {
                let location = if let Some(meta_name) = element
                    .attr("name")
                    .map(str::trim)
                    .filter(|v| !v.is_empty())
                {
                    format!("meta[name=\"{}\"]", bound_chars(meta_name, 40).0)
                } else if let Some(property) = element
                    .attr("property")
                    .map(str::trim)
                    .filter(|v| !v.is_empty())
                {
                    format!("meta[property=\"{}\"]", bound_chars(property, 40).0)
                } else if let Some(itemprop) = element
                    .attr("itemprop")
                    .map(str::trim)
                    .filter(|v| !v.is_empty())
                {
                    format!("meta[itemprop=\"{}\"]", bound_chars(itemprop, 40).0)
                } else {
                    "meta".to_string()
                };
                sink.push(InjectionCarrier::MetaTag, location, excerpt, signals);
            }
            continue;
        }
        for (attr_name, attr_value) in element.attrs() {
            let lower_name = attr_name.to_ascii_lowercase();
            let carrier = match lower_name.as_str() {
                "alt" => {
                    if name == "img" {
                        InjectionCarrier::ImageAlt
                    } else {
                        InjectionCarrier::AttributeText
                    }
                }
                "title" | "aria-label" => InjectionCarrier::AttributeText,
                _ if lower_name.starts_with("data-") && lower_name != "data-nosnippet" => {
                    InjectionCarrier::AttributeText
                }
                _ => continue,
            };
            let value = attr_value.trim();
            if value.len() < 10 {
                continue;
            }
            if attribute_values >= MAX_ATTRIBUTE_VALUES_SCANNED {
                *truncated = true;
                continue;
            }
            attribute_values += 1;
            if let Some((signals, excerpt)) = analyze_hidden_text(value) {
                let location = format!("{}[{}]", selector_path(node), lower_name);
                sink.push(carrier, location, excerpt, signals);
            }
        }
    }
}

fn emit_tag_char_run(sink: &mut FindingSink, line: usize, decoded: &str, count: usize) {
    let collapsed = collapse_ws(decoded);
    let mut signals: Vec<&'static str> = vec!["unicode-tag-chars"];
    let excerpt = if collapsed.is_empty() {
        format!("{count} Unicode tag characters")
    } else {
        let analysis = analyze_instruction(&collapsed);
        signals.extend(analysis.signals.iter().copied());
        excerpt_around(
            &collapsed,
            analysis.match_offset,
            MAX_INJECTION_EXCERPT_CHARS,
        )
    };
    sink.push(
        InjectionCarrier::InvisibleUnicode,
        format!("Unicode tag characters at line {line}"),
        excerpt,
        signals,
    );
}

fn scan_tag_chars(html: &str, sink: &mut FindingSink, truncated: &mut bool) {
    let mut line = 1usize;
    let mut runs = 0usize;
    let mut current: Option<(usize, String, usize)> = None;
    for (_, ch) in html.char_indices() {
        if is_tag_char(ch) {
            if current.is_none() {
                if runs >= MAX_TAG_CHAR_RUNS {
                    *truncated = true;
                    return;
                }
                current = Some((line, String::new(), 0));
            }
            if let Some((_, decoded, count)) = current.as_mut() {
                *count += 1;
                if let Some(decoded_char) = decode_tag_char(ch) {
                    decoded.push(decoded_char);
                }
            }
            continue;
        }
        if let Some((run_line, decoded, count)) = current.take() {
            emit_tag_char_run(sink, run_line, &decoded, count);
            runs += 1;
        }
        if ch == '\n' {
            line += 1;
        }
    }
    if let Some((run_line, decoded, count)) = current.take() {
        if runs < MAX_TAG_CHAR_RUNS {
            emit_tag_char_run(sink, run_line, &decoded, count);
        } else {
            *truncated = true;
        }
    }
}

/// Scan raw HTML for hidden instructions aimed at AI assistants.
///
/// Looks in elements hidden with `display:none`, `visibility:hidden`, `opacity:0`, zero font
/// size, off-screen positioning, the `hidden` attribute, `aria-hidden="true"` or a
/// screen-reader-only class; HTML comments; `img alt`, `title`, `aria-label` and `data-*`
/// attributes; `<meta>` content; JSON-LD blocks (with `\uXXXX` escapes decoded); and invisible
/// Unicode: tag characters U+E0000–U+E007F (decoded) and zero-width characters.
///
/// Ordinary hidden UI (tabs, cookie notices, screen-reader labels) is not reported: text
/// carriers are reported only when the text reads as an instruction to an AI (or, for
/// invisible Unicode, when tag characters or zero-width steganography are present). Stylesheet
/// classes like `.hidden { display:none }` and white-on-white text are not evaluated. Each
/// hidden container's text is analyzed up to the first 4,000 characters.
pub fn scan_hidden_prompt_injection(html: &str) -> InjectionScanReport {
    let doc = Html::parse_document(html);
    let mut sink = FindingSink::new();
    let mut truncated = false;

    scan_hidden_elements_and_zero_width(&doc, &mut sink, &mut truncated);
    let comments_scanned = scan_comments(html, &mut sink, &mut truncated);
    scan_attributes_meta_and_json_ld(&doc, &mut sink, &mut truncated);
    scan_tag_chars(html, &mut sink, &mut truncated);

    if sink.total > MAX_INJECTION_FINDINGS {
        truncated = true;
    }
    InjectionScanReport {
        total_findings: sink.total,
        findings: sink.findings,
        comments_scanned,
        truncated,
    }
}

// =============================================================================================
// 5. Raw HTML vs rendered DOM diff
// =============================================================================================

/// Maximum entries retained in each word / link diff list.
pub const MAX_DIFF_LIST: usize = 200;
const MAX_WORDS_STORED: usize = 20_000;
const MAX_FACTS_HEADINGS: usize = 200;
const MAX_FACTS_H1S: usize = 50;
const MAX_FACTS_LINKS: usize = 500;
const MAX_FACTS_ROBOTS_METAS: usize = 16;
const MAX_TITLE_CHARS: usize = 300;
const MAX_HEADING_CHARS: usize = 300;
const MAX_HREF_CHARS: usize = 2_048;
const MAX_TEXT_CHUNKS: usize = 2_000;
const MAX_JS_ONLY_SAMPLE_CHARS: usize = 400;
const MAX_JS_ONLY_SAMPLE_CHUNKS: usize = 3;
const MAX_JS_ONLY_CHUNK_CHARS: usize = 200;
const MAX_DIFF_HEADINGS: usize = 100;

fn heading_level(name: &str) -> Option<u8> {
    match name {
        "h1" => Some(1),
        "h2" => Some(2),
        "h3" => Some(3),
        "h4" => Some(4),
        "h5" => Some(5),
        "h6" => Some(6),
        _ => None,
    }
}

fn is_json_ld_type_attr(value: Option<&str>) -> bool {
    value
        .map(|value| {
            value
                .split(';')
                .next()
                .unwrap_or("")
                .trim()
                .eq_ignore_ascii_case("application/ld+json")
        })
        .unwrap_or(false)
}

fn normalize_word(word: &str) -> String {
    word.trim_matches(|ch: char| !ch.is_alphanumeric())
        .to_lowercase()
}

/// One heading in document order.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HeadingFact {
    pub level: u8,
    pub text: String,
}

/// Deterministic facts extracted from one HTML document.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct HtmlFacts {
    /// First `<title>` text, whitespace-collapsed and bounded.
    pub title: String,
    /// All `h1`–`h6` headings in document order (bounded).
    pub headings: Vec<HeadingFact>,
    /// The text of every retained `h1`.
    pub h1s: Vec<String>,
    /// Unique non-empty `a[href]` targets in document order (bounded).
    pub links: Vec<String>,
    /// First non-empty `<link rel="canonical" href>` target.
    pub canonical: Option<String>,
    /// Lowercased `content` of every robot-related `<meta name>` (generic and agent-scoped).
    pub robots: Vec<String>,
    /// Number of `<script type="application/ld+json">` blocks.
    pub json_ld_blocks: usize,
    /// Total words in text nodes outside `script`, `style`, `noscript`, `template`, `svg`
    /// and `head`.
    pub word_count: usize,
    /// Unique lowercased words in first-appearance order, capped at 20,000.
    pub words: Vec<String>,
    pub words_truncated: bool,
    pub links_truncated: bool,
    /// `<html lang>` value when present.
    pub lang: Option<String>,
}

fn extract_facts_internal(html: &str) -> (HtmlFacts, Vec<String>) {
    let doc = Html::parse_document(html);
    let mut facts = HtmlFacts::default();
    let mut seen_words: HashSet<String> = HashSet::new();
    let mut chunks: Vec<String> = Vec::new();

    for node in doc.tree.nodes() {
        match node.value() {
            Node::Element(element) => match element.name() {
                "html" => {
                    if facts.lang.is_none() {
                        facts.lang = element
                            .attr("lang")
                            .map(collapse_ws)
                            .filter(|lang| !lang.is_empty());
                    }
                }
                "title" => {
                    if facts.title.is_empty()
                        && let Some(element_ref) = ElementRef::wrap(node)
                    {
                        let text = collapse_ws(&text_of(element_ref.text()));
                        facts.title = bound_chars(&text, MAX_TITLE_CHARS).0;
                    }
                }
                "a" => {
                    if let Some(href) = element.attr("href") {
                        let href = href.trim();
                        if !href.is_empty()
                            && !facts.links_truncated
                            && !facts.links.iter().any(|existing| existing == href)
                        {
                            if facts.links.len() >= MAX_FACTS_LINKS {
                                facts.links_truncated = true;
                            } else {
                                let (bounded, cut) = bound_chars(href, MAX_HREF_CHARS);
                                facts.links_truncated |= cut;
                                facts.links.push(bounded);
                            }
                        }
                    }
                }
                "link" => {
                    let is_canonical = element.attr("rel").is_some_and(|rel| {
                        rel.split_whitespace()
                            .any(|token| token.eq_ignore_ascii_case("canonical"))
                    });
                    if is_canonical
                        && facts.canonical.is_none()
                        && let Some(href) = element.attr("href").map(str::trim)
                        && !href.is_empty()
                    {
                        facts.canonical = Some(bound_chars(href, MAX_HREF_CHARS).0);
                    }
                }
                "meta" => {
                    let name = element.attr("name").unwrap_or("").trim();
                    let lower = name.to_ascii_lowercase();
                    if (lower == "robots" || lower.contains("bot"))
                        && facts.robots.len() < MAX_FACTS_ROBOTS_METAS
                        && let Some(content) = element.attr("content")
                    {
                        let normalized = collapse_ws(content).to_ascii_lowercase();
                        if !normalized.is_empty() {
                            facts.robots.push(bound_chars(&normalized, 200).0);
                        }
                    }
                }
                "script" => {
                    if is_json_ld_type_attr(element.attr("type")) {
                        facts.json_ld_blocks = facts.json_ld_blocks.saturating_add(1);
                    }
                }
                "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => {
                    if let Some(level) = heading_level(element.name())
                        && facts.headings.len() < MAX_FACTS_HEADINGS
                        && let Some(element_ref) = ElementRef::wrap(node)
                    {
                        let text = collapse_ws(&text_of(element_ref.text()));
                        if !text.is_empty() {
                            let text = bound_chars(&text, MAX_HEADING_CHARS).0;
                            if level == 1 && facts.h1s.len() < MAX_FACTS_H1S {
                                facts.h1s.push(text.clone());
                            }
                            facts.headings.push(HeadingFact { level, text });
                        }
                    }
                }
                _ => {}
            },
            Node::Text(text) => {
                let in_skipped = node.ancestors().any(|ancestor| {
                    ancestor.value().as_element().is_some_and(|element| {
                        matches!(
                            element.name(),
                            "script" | "style" | "noscript" | "template" | "svg" | "head"
                        )
                    })
                });
                if in_skipped {
                    continue;
                }
                let raw: &str = &text.text;
                for word in raw.split_whitespace() {
                    facts.word_count = facts.word_count.saturating_add(1);
                    let normalized = normalize_word(word);
                    if normalized.is_empty() || seen_words.contains(&normalized) {
                        continue;
                    }
                    if facts.words.len() >= MAX_WORDS_STORED {
                        facts.words_truncated = true;
                        continue;
                    }
                    seen_words.insert(normalized.clone());
                    facts.words.push(normalized);
                }
                let collapsed = collapse_ws(raw);
                let word_total = collapsed.split_whitespace().count();
                if word_total >= 4
                    && collapsed.chars().count() <= 600
                    && chunks.len() < MAX_TEXT_CHUNKS
                {
                    chunks.push(collapsed);
                }
            }
            _ => {}
        }
    }
    (facts, chunks)
}

/// Extract the deterministic facts compared by [`diff_raw_vs_rendered`] from one HTML string.
pub fn extract_html_facts(html: &str) -> HtmlFacts {
    extract_facts_internal(html).0
}

/// Size class of the raw HTML.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RawHtmlSize {
    /// Under [`LARGE_RAW_HTML_BYTES`].
    Normal,
    /// At or above [`LARGE_RAW_HTML_BYTES`] but within the Googlebot limit.
    Large,
    /// Larger than [`GOOGLEBOT_HTML_BYTE_LIMIT`]: Googlebot reads only the first 2 MB.
    OverGooglebotCut,
}

impl RawHtmlSize {
    pub fn label(self) -> &'static str {
        match self {
            Self::Normal => "Normal",
            Self::Large => "Large raw HTML",
            Self::OverGooglebotCut => "Over the 2 MB Googlebot cut",
        }
    }
}

/// Where the main content starts relative to Googlebot's 2 MB HTML read limit.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CutPosition {
    /// Main content starts at or after the cut: Googlebot never reads it.
    AfterCut,
    /// Main content starts within [`CUT_NEAR_MARGIN_BYTES`] before the cut.
    NearCut,
    /// Main content starts well before the cut.
    BeforeCut,
}

/// Marker for a raw HTML document larger than the 2 MB Googlebot read limit.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct GooglebotCutMarker {
    /// Byte offset where the main content (first `<h1>` or `<main>`) starts in the raw HTML.
    pub content_offset: usize,
    pub limit: usize,
    pub position: CutPosition,
    /// Raw HTML bytes beyond the limit that Googlebot does not read.
    pub bytes_past_cut: usize,
}

/// Classify raw HTML size against the advisory threshold and the 2 MB Googlebot cut.
pub fn classify_raw_html_size(bytes: usize) -> RawHtmlSize {
    if bytes > GOOGLEBOT_HTML_BYTE_LIMIT {
        RawHtmlSize::OverGooglebotCut
    } else if bytes >= LARGE_RAW_HTML_BYTES {
        RawHtmlSize::Large
    } else {
        RawHtmlSize::Normal
    }
}

fn find_tag_start(lower: &str, needle: &str) -> Option<usize> {
    let bytes = lower.as_bytes();
    let mut from = 0usize;
    while let Some(relative) = lower[from..].find(needle) {
        let index = from + relative;
        let after = index + needle.len();
        if bytes
            .get(after)
            .is_none_or(|byte| matches!(*byte, b' ' | b'\t' | b'\n' | b'\r' | b'>' | b'/'))
        {
            return Some(index);
        }
        from = index + 1;
    }
    None
}

/// Byte offset of the first `<h1>` or `<main>` start tag in raw HTML (ASCII
/// case-insensitive). This is a textual scan, not a full parse: occurrences inside comments or
/// scripts are not skipped.
pub fn first_content_offset(html: &str) -> Option<usize> {
    let lower = html.to_ascii_lowercase();
    let h1 = find_tag_start(&lower, "<h1");
    let main = find_tag_start(&lower, "<main");
    match (h1, main) {
        (Some(a), Some(b)) => Some(a.min(b)),
        (a, b) => a.or(b),
    }
}

/// Build the Googlebot 2 MB cut marker when the raw HTML is larger than the limit and a main
/// content offset is known. Returns `None` for documents within the limit (or when no offset
/// is available).
pub fn googlebot_cut_marker(
    raw_bytes: usize,
    content_offset: Option<usize>,
) -> Option<GooglebotCutMarker> {
    if raw_bytes <= GOOGLEBOT_HTML_BYTE_LIMIT {
        return None;
    }
    let content_offset = content_offset?;
    let position = if content_offset >= GOOGLEBOT_HTML_BYTE_LIMIT {
        CutPosition::AfterCut
    } else if content_offset + CUT_NEAR_MARGIN_BYTES >= GOOGLEBOT_HTML_BYTE_LIMIT {
        CutPosition::NearCut
    } else {
        CutPosition::BeforeCut
    };
    Some(GooglebotCutMarker {
        content_offset,
        limit: GOOGLEBOT_HTML_BYTE_LIMIT,
        position,
        bytes_past_cut: raw_bytes - GOOGLEBOT_HTML_BYTE_LIMIT,
    })
}

/// Differences between the raw HTML response and the browser-rendered DOM.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HtmlDomDiff {
    pub raw: HtmlFacts,
    pub rendered: HtmlFacts,
    /// Rendered words absent from raw HTML, in first-appearance order (bounded).
    pub added_words: Vec<String>,
    /// Raw words absent from the rendered DOM, in first-appearance order (bounded).
    pub removed_words: Vec<String>,
    /// Word or link lists hit a cap, or a facts word list was capped.
    pub words_truncated: bool,
    /// Headings present in the rendered DOM but not raw HTML (multiset difference).
    pub added_headings: Vec<HeadingFact>,
    pub removed_headings: Vec<HeadingFact>,
    /// Links present in the rendered DOM but not raw HTML (bounded).
    pub added_links: Vec<String>,
    pub removed_links: Vec<String>,
    pub links_truncated: bool,
    pub title_changed: bool,
    pub canonical_changed: bool,
    pub robots_changed: bool,
    pub json_ld_blocks_added: usize,
    pub json_ld_blocks_removed: usize,
    /// Bounded sample of rendered text chunks that are mostly absent from the raw HTML.
    pub js_only_text_sample: String,
    /// Number of rendered chunks that qualified as JS-only before the sample cap.
    pub js_only_text_chunks: usize,
    /// More JS-only chunks existed than fit in the sample.
    pub js_only_text_truncated: bool,
    /// `rendered.word_count - raw.word_count`.
    pub word_delta: i64,
    pub raw_bytes: usize,
    pub raw_size: RawHtmlSize,
    /// Present when the raw HTML exceeds the 2 MB Googlebot cut and a content offset is known.
    pub googlebot_cut: Option<GooglebotCutMarker>,
}

impl HtmlDomDiff {
    /// True when words, headings or links differ between raw HTML and rendered DOM.
    pub fn has_content_diff(&self) -> bool {
        self.word_delta != 0
            || !self.added_words.is_empty()
            || !self.removed_words.is_empty()
            || !self.added_headings.is_empty()
            || !self.removed_headings.is_empty()
            || !self.added_links.is_empty()
            || !self.removed_links.is_empty()
    }

    /// True when no compared fact differs.
    pub fn is_identical(&self) -> bool {
        self.raw.title == self.rendered.title
            && self.raw.canonical == self.rendered.canonical
            && self.raw.robots == self.rendered.robots
            && self.raw.json_ld_blocks == self.rendered.json_ld_blocks
            && self.raw.word_count == self.rendered.word_count
            && self.added_words.is_empty()
            && self.removed_words.is_empty()
            && self.added_headings.is_empty()
            && self.removed_headings.is_empty()
            && self.added_links.is_empty()
            && self.removed_links.is_empty()
    }
}

fn multiset_difference(
    primary: &[HeadingFact],
    baseline: &[HeadingFact],
    cap: usize,
) -> (Vec<HeadingFact>, bool) {
    let mut counts: Vec<(HeadingFact, usize)> = Vec::new();
    for heading in baseline {
        if let Some(entry) = counts.iter_mut().find(|(key, _)| key == heading) {
            entry.1 += 1;
        } else {
            counts.push((heading.clone(), 1));
        }
    }
    let mut out = Vec::new();
    let mut truncated = false;
    for heading in primary {
        if let Some(entry) = counts.iter_mut().find(|(key, _)| key == heading)
            && entry.1 > 0
        {
            entry.1 -= 1;
            continue;
        }
        if out.len() >= cap {
            truncated = true;
            continue;
        }
        out.push(heading.clone());
    }
    (out, truncated)
}

fn set_difference(primary: &[String], baseline: &HashSet<&str>, cap: usize) -> (Vec<String>, bool) {
    let mut out = Vec::new();
    let mut truncated = false;
    for item in primary {
        if baseline.contains(item.as_str()) {
            continue;
        }
        if out.len() >= cap {
            truncated = true;
            continue;
        }
        out.push(item.clone());
    }
    (out, truncated)
}

fn js_only_sample(rendered_chunks: &[String], raw_words: &HashSet<&str>) -> (String, usize, bool) {
    let mut sample = String::new();
    let mut chunks_found = 0usize;
    let mut truncated = false;
    for chunk in rendered_chunks {
        let mut total = 0usize;
        let mut new_words = 0usize;
        for word in chunk.split_whitespace() {
            total += 1;
            let normalized = normalize_word(word);
            if normalized.is_empty() || !raw_words.contains(normalized.as_str()) {
                new_words += 1;
            }
        }
        if new_words < 3 || new_words * 2 < total {
            continue;
        }
        chunks_found += 1;
        if sample.len() >= MAX_JS_ONLY_SAMPLE_CHARS || chunks_found > MAX_JS_ONLY_SAMPLE_CHUNKS {
            truncated = true;
            continue;
        }
        let separator = if sample.is_empty() { 0 } else { 3 }; // " … "
        let remaining = MAX_JS_ONLY_SAMPLE_CHARS
            .saturating_sub(sample.chars().count())
            .saturating_sub(separator);
        if remaining < 20 {
            truncated = true;
            continue;
        }
        let budget = remaining.min(MAX_JS_ONLY_CHUNK_CHARS);
        let (piece, cut) = bound_chars(chunk, budget);
        truncated |= cut;
        if !sample.is_empty() {
            sample.push_str(" … ");
        }
        sample.push_str(&piece);
    }
    (sample, chunks_found, truncated)
}

/// Compare raw HTML with the browser-rendered DOM without an explicit content offset.
/// Equivalent to [`diff_raw_vs_rendered_with_offset`] with `raw_content_offset = None`, which
/// derives the offset from the first `<h1>` or `<main>` in the raw HTML.
pub fn diff_raw_vs_rendered(raw_html: &str, rendered_html: &str) -> HtmlDomDiff {
    diff_raw_vs_rendered_with_offset(raw_html, rendered_html, None)
}

/// Compare raw HTML with the browser-rendered DOM.
///
/// Computes added/removed words, headings and links, title / canonical / robots-meta changes,
/// JSON-LD block count changes, a bounded sample of JS-only text (rendered text chunks where at
/// least half the words, and at least three, are absent from the raw HTML), the raw byte size
/// class, and — when the raw HTML exceeds the 2 MB Googlebot read limit — a cut marker using
/// `raw_content_offset` (byte offset of the first `<h1>` or `<main>`), or the offset derived
/// from the raw HTML when `None`. Pass an explicit offset only when it was measured; `None`
/// derives it textually from the raw HTML.
pub fn diff_raw_vs_rendered_with_offset(
    raw_html: &str,
    rendered_html: &str,
    raw_content_offset: Option<usize>,
) -> HtmlDomDiff {
    let (raw, _) = extract_facts_internal(raw_html);
    let (rendered, rendered_chunks) = extract_facts_internal(rendered_html);
    let raw_set: HashSet<&str> = raw.words.iter().map(String::as_str).collect();
    let rendered_set: HashSet<&str> = rendered.words.iter().map(String::as_str).collect();

    let (added_words, added_words_cut) = set_difference(&rendered.words, &raw_set, MAX_DIFF_LIST);
    let (removed_words, removed_words_cut) =
        set_difference(&raw.words, &rendered_set, MAX_DIFF_LIST);
    let words_truncated =
        raw.words_truncated || rendered.words_truncated || added_words_cut || removed_words_cut;

    let (added_headings, added_headings_cut) =
        multiset_difference(&rendered.headings, &raw.headings, MAX_DIFF_HEADINGS);
    let (removed_headings, removed_headings_cut) =
        multiset_difference(&raw.headings, &rendered.headings, MAX_DIFF_HEADINGS);
    let link_raw_set: HashSet<&str> = raw.links.iter().map(String::as_str).collect();
    let link_rendered_set: HashSet<&str> = rendered.links.iter().map(String::as_str).collect();
    let (added_links, added_links_cut) =
        set_difference(&rendered.links, &link_raw_set, MAX_DIFF_LIST);
    let (removed_links, removed_links_cut) =
        set_difference(&raw.links, &link_rendered_set, MAX_DIFF_LIST);
    let links_truncated = raw.links_truncated
        || rendered.links_truncated
        || added_links_cut
        || removed_links_cut
        || added_headings_cut
        || removed_headings_cut;

    let (js_only_text_sample, js_only_text_chunks, js_only_text_truncated) =
        js_only_sample(&rendered_chunks, &raw_set);

    let raw_bytes = raw_html.len();
    let raw_size = classify_raw_html_size(raw_bytes);
    let content_offset = raw_content_offset.or_else(|| first_content_offset(raw_html));
    let googlebot_cut = googlebot_cut_marker(raw_bytes, content_offset);

    HtmlDomDiff {
        title_changed: raw.title != rendered.title,
        canonical_changed: raw.canonical != rendered.canonical,
        robots_changed: raw.robots != rendered.robots,
        json_ld_blocks_added: rendered.json_ld_blocks.saturating_sub(raw.json_ld_blocks),
        json_ld_blocks_removed: raw.json_ld_blocks.saturating_sub(rendered.json_ld_blocks),
        word_delta: rendered.word_count as i64 - raw.word_count as i64,
        raw,
        rendered,
        added_words,
        removed_words,
        words_truncated,
        added_headings,
        removed_headings,
        added_links,
        removed_links,
        links_truncated,
        js_only_text_sample,
        js_only_text_chunks,
        js_only_text_truncated,
        raw_bytes,
        raw_size,
        googlebot_cut,
    }
}
