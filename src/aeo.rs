//! Honest, zero-API-key AI Search / AEO (Answer Engine Optimization) checks.
//!
//! Covers the deterministic site-level checks that actually change whether AI search engines
//! and coding assistants can read a site:
//! 1. `robots.txt` AI search/retrieval vs. training bot matrix.
//! 2. Raw-HTML text availability (pages where non-JS AI crawlers see an empty shell).
//! 3. Sitemap `lastmod` hygiene (missing dates or fake "every URL updated on the same day").
//! 4. `/llms.txt` availability check.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BotCategory {
    /// Powers live AI search answers & citations. Blocking removes the site from answers.
    Search,
    /// Model training (note: Google-Extended also governs Gemini grounding). Blocking is a choice.
    Training,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AiBotSpec {
    pub agent: &'static str,
    pub vendor: &'static str,
    pub category: BotCategory,
}

pub const AI_BOTS: &[AiBotSpec] = &[
    AiBotSpec {
        agent: "OAI-SearchBot",
        vendor: "OpenAI Search",
        category: BotCategory::Search,
    },
    AiBotSpec {
        agent: "ChatGPT-User",
        vendor: "ChatGPT Browsing",
        category: BotCategory::Search,
    },
    AiBotSpec {
        agent: "PerplexityBot",
        vendor: "Perplexity Search",
        category: BotCategory::Search,
    },
    AiBotSpec {
        agent: "Perplexity-User",
        vendor: "Perplexity Browsing",
        category: BotCategory::Search,
    },
    AiBotSpec {
        agent: "Claude-SearchBot",
        vendor: "Claude Search",
        category: BotCategory::Search,
    },
    AiBotSpec {
        agent: "Claude-User",
        vendor: "Claude Browsing",
        category: BotCategory::Search,
    },
    AiBotSpec {
        agent: "Googlebot",
        vendor: "Google Search & AI Overviews",
        category: BotCategory::Search,
    },
    AiBotSpec {
        agent: "Bingbot",
        vendor: "Bing & Copilot",
        category: BotCategory::Search,
    },
    AiBotSpec {
        agent: "DuckAssistBot",
        vendor: "DuckDuckGo AI",
        category: BotCategory::Search,
    },
    AiBotSpec {
        agent: "MistralAI-User",
        vendor: "Mistral Browsing",
        category: BotCategory::Search,
    },
    AiBotSpec {
        agent: "GPTBot",
        vendor: "OpenAI Training",
        category: BotCategory::Training,
    },
    AiBotSpec {
        agent: "ClaudeBot",
        vendor: "Anthropic Training",
        category: BotCategory::Training,
    },
    AiBotSpec {
        agent: "Google-Extended",
        vendor: "Gemini Grounding & Training",
        category: BotCategory::Training,
    },
    AiBotSpec {
        agent: "Meta-ExternalAgent",
        vendor: "Meta AI",
        category: BotCategory::Training,
    },
    AiBotSpec {
        agent: "Amazonbot",
        vendor: "Amazon",
        category: BotCategory::Training,
    },
    AiBotSpec {
        agent: "Applebot-Extended",
        vendor: "Apple Intelligence",
        category: BotCategory::Training,
    },
];

pub const KEY_PATHS: &[&str] = &["/", "/blog/", "/docs/", "/pricing"];

/// Maximum number of additional top-level paths discovered from crawled URLs to test
/// alongside `KEY_PATHS` during the `robots.txt` AI-bot audit.
pub const MAX_CRAWLED_TOP_LEVEL_PATHS: usize = 16;

/// Build the deterministic list of paths to test in the `robots.txt` AI-bot audit:
/// the 4 baseline `KEY_PATHS` (`/`, `/blog/`, `/docs/`, `/pricing`) plus up to
/// `MAX_CRAWLED_TOP_LEVEL_PATHS` unique top-level paths discovered during the crawl
/// (sorted lexicographically).
pub fn ai_bot_audit_paths<'a, I>(crawled_urls: I) -> Vec<String>
where
    I: IntoIterator<Item = &'a str>,
{
    let mut paths: Vec<String> = KEY_PATHS.iter().map(|p| (*p).to_string()).collect();
    let mut discovered: BTreeMap<String, (String, bool)> = BTreeMap::new();
    for raw in crawled_urls {
        let path_str = if let Ok(parsed) = url::Url::parse(raw) {
            parsed.path().to_string()
        } else if raw.starts_with('/') {
            raw.split(['?', '#']).next().unwrap_or("").to_string()
        } else {
            continue;
        };
        let trimmed = path_str.trim_start_matches('/');
        if trimmed.is_empty() {
            continue;
        }
        let (seg, rest) = match trimmed.split_once('/') {
            Some((head, tail)) => (head, Some(tail)),
            None => (trimmed, None),
        };
        if seg.is_empty() {
            continue;
        }
        let lower = seg.to_ascii_lowercase();
        if matches!(
            lower.as_str(),
            "blog" | "docs" | "pricing" | "robots.txt" | "sitemap.xml" | "llms.txt"
        ) {
            continue;
        }
        let is_section = rest.is_some();
        discovered
            .entry(lower)
            .and_modify(|(_, section)| *section |= is_section)
            .or_insert_with(|| (seg.to_string(), is_section));
    }
    for (_, (seg, is_section)) in discovered.into_iter().take(MAX_CRAWLED_TOP_LEVEL_PATHS) {
        if is_section {
            paths.push(format!("/{seg}/"));
        } else {
            paths.push(format!("/{seg}"));
        }
    }
    paths
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BotAccessResult {
    pub agent: String,
    pub vendor: String,
    pub category: BotCategory,
    pub blocked_paths: Vec<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RobotsAiReport {
    pub results: Vec<BotAccessResult>,
}

impl RobotsAiReport {
    pub fn blocked_search_bots(&self) -> Vec<&BotAccessResult> {
        self.results
            .iter()
            .filter(|r| r.category == BotCategory::Search && !r.blocked_paths.is_empty())
            .collect()
    }

    pub fn blocked_training_bots(&self) -> Vec<&BotAccessResult> {
        self.results
            .iter()
            .filter(|r| r.category == BotCategory::Training && !r.blocked_paths.is_empty())
            .collect()
    }
}

struct RuleGroup {
    agents: Vec<String>,
    rules: Vec<(bool, String)>, // (is_allow, path_prefix)
}

/// Evaluate `robots.txt` against all tracked AI search and training bots on the given paths.
pub fn audit_robots_ai_bots<S: AsRef<str>>(robots_txt: &str, paths: &[S]) -> RobotsAiReport {
    let groups = parse_robots_groups(robots_txt);
    let results = AI_BOTS
        .iter()
        .map(|spec| {
            let blocked_paths = paths
                .iter()
                .filter(|path| !is_path_allowed(&groups, spec.agent, path.as_ref()))
                .map(|path| path.as_ref().to_string())
                .collect();
            BotAccessResult {
                agent: spec.agent.to_string(),
                vendor: spec.vendor.to_string(),
                category: spec.category,
                blocked_paths,
            }
        })
        .collect();
    RobotsAiReport { results }
}

fn parse_robots_groups(robots_txt: &str) -> Vec<RuleGroup> {
    let mut groups: Vec<RuleGroup> = Vec::new();
    let mut current: Option<RuleGroup> = None;
    let mut seen_rule = false;

    for raw_line in robots_txt.lines() {
        let line = raw_line.split('#').next().unwrap_or("").trim();
        if line.is_empty() {
            continue;
        }
        let Some((field, value)) = line.split_once(':') else {
            continue;
        };
        let field = field.trim().to_ascii_lowercase();
        let value = value.trim();
        match field.as_str() {
            "user-agent" => {
                if seen_rule {
                    if let Some(group) = current.take() {
                        groups.push(group);
                    }
                    seen_rule = false;
                }
                let group = current.get_or_insert_with(|| RuleGroup {
                    agents: Vec::new(),
                    rules: Vec::new(),
                });
                group.agents.push(value.to_ascii_lowercase());
            }
            "disallow" => {
                if let Some(group) = current.as_mut() {
                    seen_rule = true;
                    if !value.is_empty() {
                        group.rules.push((false, value.to_string()));
                    }
                }
            }
            "allow" => {
                if let Some(group) = current.as_mut() {
                    seen_rule = true;
                    if !value.is_empty() {
                        group.rules.push((true, value.to_string()));
                    }
                }
            }
            _ => {}
        }
    }
    if let Some(group) = current {
        groups.push(group);
    }
    groups
}

fn is_path_allowed(groups: &[RuleGroup], agent: &str, path: &str) -> bool {
    let agent_lower = agent.to_ascii_lowercase();
    let specific: Vec<&RuleGroup> = groups
        .iter()
        .filter(|g| g.agents.iter().any(|a| a == &agent_lower))
        .collect();
    let active: Vec<&RuleGroup> = if !specific.is_empty() {
        specific
    } else {
        groups
            .iter()
            .filter(|g| g.agents.iter().any(|a| a == "*"))
            .collect()
    };

    let mut best: Option<(usize, bool)> = None;
    for group in active {
        for (is_allow, pattern) in &group.rules {
            if !crate::crawl::robots_pattern_matches(pattern, path) {
                continue;
            }
            let len = pattern.len();
            let replace = match best {
                None => true,
                Some((best_len, best_allow)) => {
                    len > best_len || (len == best_len && *is_allow && !best_allow)
                }
            };
            if replace {
                best = Some((len, *is_allow));
            }
        }
    }
    best.is_none_or(|(_, allowed)| allowed)
}

/// True when raw HTML has almost no readable text, meaning non-JS AI crawlers see an empty shell.
pub fn is_thin_raw_html_for_ai(status: u16, content_type: &str, raw_words: usize) -> bool {
    status == 200 && content_type.to_ascii_lowercase().contains("html") && raw_words < 40
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum LastmodHygiene {
    Healthy {
        with_lastmod: usize,
        total: usize,
    },
    MissingAll {
        total: usize,
    },
    MostlyMissing {
        with_lastmod: usize,
        total: usize,
    },
    UniformDate {
        date: String,
        count: usize,
        total: usize,
    },
}

/// Check sitemap `lastmod` dates for missing values or fake freshness (every URL stamped with the same date).
pub fn audit_sitemap_lastmod<'a, I>(dates: I) -> LastmodHygiene
where
    I: IntoIterator<Item = Option<&'a str>>,
{
    let mut total = 0usize;
    let mut with_lastmod = 0usize;
    let mut counts: BTreeMap<String, usize> = BTreeMap::new();

    for raw in dates {
        total += 1;
        if let Some(date) = raw.map(str::trim).filter(|s| !s.is_empty()) {
            with_lastmod += 1;
            let day = date.get(..10).unwrap_or(date).to_string();
            *counts.entry(day).or_default() += 1;
        }
    }

    if total == 0 {
        return LastmodHygiene::Healthy {
            with_lastmod: 0,
            total: 0,
        };
    }
    if with_lastmod == 0 {
        return LastmodHygiene::MissingAll { total };
    }
    if with_lastmod * 100 < total * 50 {
        return LastmodHygiene::MostlyMissing {
            with_lastmod,
            total,
        };
    }
    if with_lastmod >= 5
        && let Some((date, count)) = counts.into_iter().max_by_key(|(_, count)| *count)
        && count * 100 >= with_lastmod * 90
    {
        return LastmodHygiene::UniformDate { date, count, total };
    }

    LastmodHygiene::Healthy {
        with_lastmod,
        total,
    }
}

/// Availability of `/llms.txt` at the crawled origin.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum LlmsTxtStatus {
    /// `/llms.txt` returned 200 with non-HTML text content.
    Present { bytes: usize },
    /// `/llms.txt` was not found (404/410) or returned an HTML fallback page.
    Missing,
    /// `/llms.txt` returned an error response (for example 5xx).
    Error { status: u16 },
}

/// Classify a fetched `/llms.txt` response without mistaking an HTML SPA fallback for a real file.
pub fn classify_llms_txt(status: u16, content_type: &str, body: &str) -> LlmsTxtStatus {
    if status == 200 {
        let trimmed = body.trim();
        let is_html = content_type.to_ascii_lowercase().contains("html")
            || trimmed.starts_with("<!")
            || trimmed.starts_with("<html")
            || trimmed.starts_with("<HTML");
        if trimmed.is_empty() || is_html {
            LlmsTxtStatus::Missing
        } else {
            LlmsTxtStatus::Present {
                bytes: trimmed.len(),
            }
        }
    } else if matches!(status, 404 | 410 | 301 | 302 | 303 | 307 | 308) {
        LlmsTxtStatus::Missing
    } else {
        LlmsTxtStatus::Error { status }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn robots_audit_distinguishes_search_bots_from_training_bots() {
        let robots = "\
User-agent: GPTBot
Disallow: /

User-agent: OAI-SearchBot
Disallow: /pricing

User-agent: *
Allow: /
";
        let report = audit_robots_ai_bots(robots, KEY_PATHS);
        let search_blocked = report.blocked_search_bots();
        assert_eq!(search_blocked.len(), 1);
        assert_eq!(search_blocked[0].agent, "OAI-SearchBot");
        assert_eq!(search_blocked[0].blocked_paths, vec!["/pricing"]);

        let training_blocked = report.blocked_training_bots();
        assert_eq!(training_blocked.len(), 1);
        assert_eq!(training_blocked[0].agent, "GPTBot");
        assert_eq!(training_blocked[0].blocked_paths.len(), KEY_PATHS.len());
    }

    #[test]
    fn robots_audit_respects_specific_allow_over_wildcard_disallow() {
        let robots = "\
User-agent: *
Disallow: /

User-agent: PerplexityBot
Allow: /
";
        let report = audit_robots_ai_bots(robots, &["/"]);
        let perplexity = report
            .results
            .iter()
            .find(|r| r.agent == "PerplexityBot")
            .unwrap();
        assert!(perplexity.blocked_paths.is_empty());

        let bing = report
            .results
            .iter()
            .find(|r| r.agent == "Bingbot")
            .unwrap();
        assert_eq!(bing.blocked_paths, vec!["/"]);
    }

    #[test]
    fn sitemap_lastmod_detects_missing_and_uniform_fake_dates() {
        assert_eq!(
            audit_sitemap_lastmod([None, None, None]),
            LastmodHygiene::MissingAll { total: 3 }
        );
        assert_eq!(
            audit_sitemap_lastmod([
                Some("2026-12-13T00:00:00Z"),
                Some("2026-12-13T01:00:00Z"),
                Some("2026-12-13T02:00:00Z"),
                Some("2026-12-13T03:00:00Z"),
                Some("2026-12-13T04:00:00Z"),
            ]),
            LastmodHygiene::UniformDate {
                date: "2026-12-13".to_string(),
                count: 5,
                total: 5
            }
        );
        assert_eq!(
            audit_sitemap_lastmod([
                Some("2026-10-01"),
                Some("2026-11-12"),
                Some("2026-12-01"),
                Some("2026-12-05"),
                Some("2026-12-10"),
            ]),
            LastmodHygiene::Healthy {
                with_lastmod: 5,
                total: 5
            }
        );
    }

    #[test]
    fn thin_raw_html_check_flags_js_shells_only_on_200_html() {
        assert!(is_thin_raw_html_for_ai(200, "text/html; charset=utf-8", 12));
        assert!(!is_thin_raw_html_for_ai(200, "text/html", 250));
        assert!(!is_thin_raw_html_for_ai(404, "text/html", 5));
        assert!(!is_thin_raw_html_for_ai(200, "application/json", 5));
    }

    #[test]
    fn robots_audit_honors_wildcards_anchors_specific_overrides_and_allow_precedence() {
        let wildcard_all = "User-agent: *\nDisallow: /*\n";
        let report = audit_robots_ai_bots(wildcard_all, KEY_PATHS);
        assert_eq!(report.blocked_search_bots().len(), 10);
        assert_eq!(report.blocked_training_bots().len(), 6);

        let pdf_rule = "User-agent: *\nDisallow: /*.pdf$\n";
        let pdf_report = audit_robots_ai_bots(
            pdf_rule,
            &["/", "/guide.pdf", "/docs/a.pdf/b.pdf", "/guide.pdf?v=2"],
        );
        let oai = pdf_report
            .results
            .iter()
            .find(|r| r.agent == "OAI-SearchBot")
            .unwrap();
        assert_eq!(
            oai.blocked_paths,
            vec!["/guide.pdf".to_string(), "/docs/a.pdf/b.pdf".to_string()]
        );

        let specific_override =
            "User-agent: *\nDisallow: /*\n\nUser-agent: OAI-SearchBot\nAllow: /\n";
        let report = audit_robots_ai_bots(specific_override, KEY_PATHS);
        assert!(
            !report
                .blocked_search_bots()
                .iter()
                .any(|r| r.agent == "OAI-SearchBot"),
            "OAI-SearchBot has its own Allow group overriding User-agent: *"
        );
        assert_eq!(report.blocked_search_bots().len(), 9);

        let allow_precedence = "User-agent: *\nDisallow: /docs/*\nAllow: /docs/public/*\nDisallow: /pricing\nAllow: /pricing\n";
        let report = audit_robots_ai_bots(
            allow_precedence,
            &["/", "/docs/private", "/docs/public/intro", "/pricing"],
        );
        let perplexity = report
            .results
            .iter()
            .find(|r| r.agent == "PerplexityBot")
            .unwrap();
        assert_eq!(perplexity.blocked_paths, vec!["/docs/private".to_string()]);
    }

    #[test]
    fn ai_bot_audit_paths_merges_key_paths_and_crawled_top_level_paths() {
        assert_eq!(
            ai_bot_audit_paths(std::iter::empty()),
            vec!["/", "/blog/", "/docs/", "/pricing"]
        );

        let paths = ai_bot_audit_paths([
            "https://example.com/",
            "https://example.com/blog/post-1",
            "https://example.com/docs/getting-started",
            "https://example.com/pricing",
            "https://example.com/guides/audit-sitemap/",
            "https://example.com/guides/broken-links/",
            "https://example.com/about",
            "https://example.com/products",
            "https://example.com/products/widget",
        ]);
        assert_eq!(
            paths,
            vec![
                "/",
                "/blog/",
                "/docs/",
                "/pricing",
                "/about",
                "/guides/",
                "/products/",
            ]
        );

        let many: Vec<String> = (0..30)
            .map(|i| format!("https://example.com/sec-{i:02}/page"))
            .collect();
        let capped = ai_bot_audit_paths(many.iter().map(String::as_str));
        assert_eq!(capped.len(), KEY_PATHS.len() + MAX_CRAWLED_TOP_LEVEL_PATHS);
        assert_eq!(capped[4], "/sec-00/");
        assert_eq!(capped.last().unwrap(), "/sec-15/");
    }

    #[test]
    fn llms_txt_classification_rejects_html_fallbacks_and_flags_errors() {
        assert_eq!(
            classify_llms_txt(200, "text/plain; charset=utf-8", "# Acme\n- /docs\n"),
            LlmsTxtStatus::Present { bytes: 14 }
        );
        assert_eq!(
            classify_llms_txt(
                200,
                "text/html; charset=utf-8",
                "<!doctype html><html></html>"
            ),
            LlmsTxtStatus::Missing
        );
        assert_eq!(
            classify_llms_txt(200, "text/plain", "   \n  "),
            LlmsTxtStatus::Missing
        );
        assert_eq!(
            classify_llms_txt(404, "text/plain", "not found"),
            LlmsTxtStatus::Missing
        );
        assert_eq!(
            classify_llms_txt(503, "text/plain", "unavailable"),
            LlmsTxtStatus::Error { status: 503 }
        );
    }
}
