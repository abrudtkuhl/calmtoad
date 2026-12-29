//! The Issues view: every ranked finding, grouped by what to fix first, with why it matters,
//! how to fix it and the affected URLs.
//!
//! It reads the cached [`OverviewModel`] review that the throttled count refresh rebuilds, so it
//! never scans pages per frame. Each item still opens the exact table, filter and row that the
//! Overview used to jump to directly; Issues adds the explanation in between.

use super::*;
use overview::{IssueTier, REVIEW_URL_CAP, ReviewKind};

/// Fluid width bounds for the ranked list beside the detail pane.
const ISSUES_LIST_MIN_WIDTH: f32 = 280.0;
const ISSUES_LIST_MAX_WIDTH: f32 = 440.0;
/// Affected URLs shown before "Show more"; each step adds the same amount.
pub(super) const ISSUES_URL_STEP: usize = 25;

/// One group's items in display order: site-wide findings first, since one template change
/// clears them, then the existing deterministic priority. The sort is stable.
pub(super) fn tier_items(review: &[ReviewCandidate], tier: IssueTier) -> Vec<&ReviewCandidate> {
    let mut items: Vec<_> = review.iter().filter(|item| item.tier() == tier).collect();
    items.sort_by_key(|item| !item.site_wide());
    items
}

/// Every item in display order: Fix first, Fix next, Polish, site-wide first within each.
pub(super) fn display_order(review: &[ReviewCandidate]) -> Vec<&ReviewCandidate> {
    IssueTier::ALL
        .into_iter()
        .flat_map(|tier| tier_items(review, tier))
        .collect()
}

/// The first item in display order, which the detail pane shows until a person picks one.
fn first_issue(review: &[ReviewCandidate]) -> Option<&ReviewCandidate> {
    IssueTier::ALL
        .into_iter()
        .find_map(|tier| tier_items(review, tier).into_iter().next())
}

/// The review item the detail pane shows: the selected kind when it is still present, or the
/// highest-ranked item.
pub(super) fn selected_issue(state: &State) -> Option<&ReviewCandidate> {
    let review = &state.overview_model.review;
    state
        .issue_selected
        .and_then(|kind| review.iter().find(|item| item.kind == kind))
        .or_else(|| first_issue(review))
}

/// Open Issues with one finding selected. Used by Overview's review rows.
pub(super) fn open_issue(state: &mut State, kind: Option<ReviewKind>) {
    if kind.is_some() {
        state.issue_selected = kind;
    }
    state.issue_url_limit = ISSUES_URL_STEP;
    switch_tab(state, Tab::Issues);
}

fn select_issue(state: &mut State, kind: ReviewKind) {
    if state.issue_selected != Some(kind) {
        state.issue_url_limit = ISSUES_URL_STEP;
    }
    state.issue_selected = Some(kind);
}

pub(super) fn issues_view(k: &Kit, state: &State) -> El {
    let body = if state.run.is_none() || state.pages.is_empty() {
        issues_message(k, state)
    } else if state.overview_model.review.is_empty() {
        issues_all_clear(k, state)
    } else {
        row()
            .w_full()
            .grow(1.0)
            .min_h(0.0)
            .child(issues_list(k, state))
            .child(vrule(k))
            .child(issue_detail(k, state))
    };
    col()
        .key("issues")
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .child(body)
        .child(el().w_full().h(1.0).fill(k.c.border_weak).a11y_hidden())
}

fn issues_message(k: &Kit, state: &State) -> El {
    let (title, note) = if state.run.is_none() {
        (
            "No crawl yet",
            "Enter a site URL above and start a crawl. Every finding will be listed here with why it matters and how to fix it.",
        )
    } else if state.phase.active() {
        (
            "Checking pages…",
            "Findings appear here as pages are checked.",
        )
    } else {
        (
            "Nothing to review",
            "No pages completed in this crawl, so there are no findings to list.",
        )
    };
    col()
        .w_full()
        .grow(1.0)
        .px(GUTTER)
        .py(20.0)
        .gap(6.0)
        .child(
            text(title)
                .font(overview_title_style())
                .color(k.c.text_base)
                .key("issues-title"),
        )
        .child(
            text(note)
                .font(k.ty.text_small)
                .color(k.c.text_muted)
                .wrap()
                .w_full()
                .max_w(620.0),
        )
}

fn issues_all_clear(k: &Kit, state: &State) -> El {
    let model = &state.overview_model;
    let mut note = if state.phase.active() {
        "No confirmed findings so far. The crawl is still running.".to_string()
    } else if matches!(
        state.content_phase,
        ContentPhase::Preparing | ContentPhase::Running
    ) {
        "No confirmed findings yet. Content comparison is still running.".to_string()
    } else {
        "No confirmed findings in the checks that completed.".to_string()
    };
    if !model.coverage.is_empty() {
        note.push_str(" Some checks did not finish; Overview lists what was not covered.");
    }
    col()
        .w_full()
        .grow(1.0)
        .px(GUTTER)
        .py(20.0)
        .gap(6.0)
        .child(
            text("No issues found")
                .font(overview_title_style())
                .color(k.c.text_base)
                .key("issues-title"),
        )
        .child(
            text(note)
                .font(k.ty.text_small)
                .color(k.c.text_muted)
                .wrap()
                .w_full()
                .max_w(620.0)
                .key("issues-all-clear"),
        )
        .child(browse_by_check(k, state))
}

fn issues_list(k: &Kit, state: &State) -> El {
    let review = &state.overview_model.review;
    let selected = selected_issue(state).map(|item| item.kind);
    let mut list = col().w_full().min_w(0.0).gap(2.0).px(8.0).py(14.0);
    list = list.child(
        row()
            .w_full()
            .px(12.0)
            .pb(6.0)
            .gap(8.0)
            .center_y()
            .child(
                text(issues_summary(state))
                    .font(k.ty.mono)
                    .color(k.c.text_muted)
                    .truncate()
                    .grow(1.0)
                    .min_w(0.0)
                    .key("issues-summary"),
            )
            .child(
                Button::new("Share report")
                    .variant(ButtonVariant::Outline)
                    .control_size(ControlSize::Small)
                    .disabled(export_lifecycle_busy(state))
                    .help("Save every issue, fix and coverage gap as one HTML file anyone can open")
                    .on_press_tx(report::export_report)
                    .build(k)
                    .key("issues-share-report"),
            ),
    );
    for tier in IssueTier::ALL {
        let items = tier_items(review, tier);
        if items.is_empty() {
            continue;
        }
        list = list.child(
            row()
                .w_full()
                .px(12.0)
                .pt(12.0)
                .pb(4.0)
                .gap(8.0)
                .center_y()
                .child(micro(k, tier.label()).grow(1.0))
                .child(micro(k, items.len().to_string()))
                .help(tier.help())
                .key(format!("issues-tier-{}", tier_slug(tier))),
        );
        for item in items {
            list = list.child(issue_list_item(k, item, selected == Some(item.kind)));
        }
    }
    col()
        .w_frac(0.32)
        .min_w(ISSUES_LIST_MIN_WIDTH)
        .max_w(ISSUES_LIST_MAX_WIDTH)
        .h_full()
        .min_h(0.0)
        .child(
            col()
                .w_full()
                .grow(1.0)
                .min_h(0.0)
                .scroll(ScrollSpec {
                    stick_bottom: false,
                })
                .child(list)
                .key("issues-list"),
        )
        .child(browse_by_check(k, state))
}

/// Every per-check table, reachable even when it has no finding to link from.
fn browse_by_check(k: &Kit, state: &State) -> El {
    col()
        .w_full()
        .gap(6.0)
        .px(12.0)
        .py(10.0)
        .border_sides([1.0, 0.0, 0.0, 0.0], k.c.border_weak)
        .child(micro(k, "Browse by check"))
        .child(check_table_links(k, state, "issues-table"))
        .key("issues-browse")
}

fn issues_summary(state: &State) -> String {
    let review = &state.overview_model.review;
    let count = review.len();
    let mut summary = format!("{count} {}", if count == 1 { "issue" } else { "issues" });
    let site_wide = review.iter().filter(|item| item.site_wide()).count();
    if site_wide > 0 {
        summary.push_str(&format!(" · {site_wide} site-wide"));
    }
    if state.phase.active() {
        summary.push_str(" · crawl running");
    }
    summary
}

fn tier_slug(tier: IssueTier) -> &'static str {
    match tier {
        IssueTier::FixFirst => "fix-first",
        IssueTier::FixNext => "fix-next",
        IssueTier::Polish => "polish",
    }
}

fn issue_list_item(k: &Kit, item: &ReviewCandidate, selected: bool) -> El {
    let kind = item.kind;
    let title = item.title.clone();
    // Polish items keep a quiet dot so the three groups read at a glance.
    let signal = if item.tier() == IssueTier::Polish {
        k.c.text_faint
    } else {
        signal_color(k, item.signal)
    };
    let site_wide = item.site_wide();
    let count = short_count(item);
    let muted = k.c.text_muted;
    let faint = k.c.text_faint;
    let item_font = k.ty.text_small_medium;
    let mono = k.ty.mono;
    let small = k.ty.small;
    Button::new(format!("{title} · {}", item.count_text()))
        .variant(if selected {
            ButtonVariant::Neutral
        } else {
            ButtonVariant::Ghost
        })
        .control_size(ControlSize::Regular)
        .label_with(move |_, ink| {
            let mut line = row()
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
                );
            if site_wide {
                line = line.child(
                    text("SITE-WIDE")
                        .font(small)
                        .color(faint)
                        .text_case(TextCase::Uppercase),
                );
            }
            line.child(
                text(count.clone())
                    .font(mono)
                    .color(muted)
                    .align(Align::End),
            )
        })
        .help(item.why)
        .on_press(move |state: &mut State| select_issue(state, kind))
        .build(k)
        .w_full()
        .key(format!("issues-item-{kind:?}"))
}

/// The list column has room for a count, not a sentence: "11/40".
fn short_count(item: &ReviewCandidate) -> String {
    match item
        .eligible
        .filter(|eligible| *eligible >= item.affected && *eligible > 0)
    {
        Some(eligible) => format!("{}/{}", item.affected, eligible),
        None => item.affected.to_string(),
    }
}

fn issue_detail(k: &Kit, state: &State) -> El {
    let Some(item) = selected_issue(state) else {
        return el().grow(1.0);
    };
    let mut detail = col()
        .w_full()
        .min_w(0.0)
        .max_w(920.0)
        .gap(0.0)
        .child(issue_heading(k, state, item));
    if item.site_wide() {
        detail = detail.child(site_wide_callout(k, item));
    } else if let Some(cluster) = item.route_cluster() {
        detail = detail.child(route_cluster_callout(k, &cluster));
    }
    detail = detail
        .child(detail_section(
            k,
            "Why it matters",
            text(item.why)
                .font(k.ty.body)
                .color(k.c.text_base)
                .wrap()
                .w_full()
                .key("issue-why"),
        ))
        .child(detail_section(k, "How to fix", fix_steps(k, item.kind)))
        .child(affected_section(k, state, item));
    col()
        .grow(1.0)
        .h_full()
        .min_w(0.0)
        .min_h(0.0)
        .scroll(ScrollSpec {
            stick_bottom: false,
        })
        .child(col().w_full().px(GUTTER + 4.0).py(20.0).child(detail))
        .key(format!("issue-detail-{:?}", item.kind))
}

fn issue_heading(k: &Kit, state: &State, item: &ReviewCandidate) -> El {
    let signal = signal_color(k, item.signal);
    let kind = item.kind;
    let mcp_enabled = state.desktop_mcp.service.is_some();
    let header_actions = row()
        .gap(6.0)
        .center_y()
        .child(
            Button::new("Copy ticket")
                .variant(ButtonVariant::Outline)
                .control_size(ControlSize::Small)
                .help("Copy a Markdown ticket with affected URLs, observed values and acceptance criteria")
                .on_press_tx(move |state: &mut State, tx: &mut Tx| {
                    copy_issue_ticket(state, kind, tx);
                })
                .build(k)
                .key("issue-copy-ticket"),
        )
        .child(
            Button::new(if mcp_enabled {
                "Copy AI fix prompt"
            } else {
                "Copy agent prompt"
            })
            .variant(ButtonVariant::Ghost)
            .control_size(ControlSize::Small)
            .help("Copy a concise prompt with this issue's evidence for a coding assistant")
            .on_press_tx(move |state: &mut State, tx: &mut Tx| {
                copy_issue_agent_prompt(state, kind, tx);
            })
            .build(k)
            .key("issue-copy-agent-prompt"),
        );
    col()
        .w_full()
        .min_w(0.0)
        .gap(6.0)
        .pb(14.0)
        .child(
            row()
                .w_full()
                .gap(8.0)
                .center_y()
                .child(
                    row()
                        .gap(8.0)
                        .center_y()
                        .grow(1.0)
                        .child(dot(signal))
                        .child(micro(k, item.tier().label())),
                )
                .child(header_actions),
        )
        .child(
            text(item.title.clone())
                .font(overview_section_style())
                .color(k.c.text_base)
                .wrap()
                .w_full()
                .key("issue-title"),
        )
        .child(
            text(item.count_text())
                .font(k.ty.mono)
                .color(k.c.text_muted)
                .key("issue-count"),
        )
}

/// A plain hairline section, like the others: the app has no raised surfaces.
fn site_wide_callout(k: &Kit, item: &ReviewCandidate) -> El {
    let eligible = item.eligible.unwrap_or(item.affected);
    detail_section(
        k,
        "Probably one template",
        text(format!(
            "{} of {} pages have this, so it most likely comes from a shared template or layout. Fixing it there should clear most of these pages at once.",
            item.affected, eligible
        ))
        .font(k.ty.body)
        .color(k.c.text_base)
        .wrap()
        .w_full()
        .key("issue-site-wide"),
    )
}

fn route_cluster_callout(k: &Kit, cluster: &overview::RouteCluster) -> El {
    detail_section(
        k,
        "Likely one route template",
        text(format!(
            "{} of {} affected pages are under {}, so this likely comes from one shared template or layout.",
            cluster.count, cluster.total, cluster.prefix
        ))
        .font(k.ty.body)
        .color(k.c.text_base)
        .wrap()
        .w_full()
        .key("issue-route-cluster"),
    )
}

fn detail_section(k: &Kit, title: &'static str, content: El) -> El {
    col()
        .w_full()
        .min_w(0.0)
        .gap(8.0)
        .pt(14.0)
        .pb(14.0)
        .border_sides([1.0, 0.0, 0.0, 0.0], k.c.border_weak)
        .child(
            text(title)
                .font(overview_section_style())
                .color(k.c.text_base),
        )
        .child(content)
}

fn fix_steps(k: &Kit, kind: ReviewKind) -> El {
    let mut steps = col().w_full().gap(7.0).key("issue-fix");
    for (index, step) in kind.fix().iter().enumerate() {
        steps = steps.child(
            row()
                .w_full()
                .min_w(0.0)
                .gap(10.0)
                .child(
                    text(format!("{}", index + 1))
                        .font(k.ty.mono)
                        .color(k.c.text_faint)
                        .w(14.0)
                        .align(Align::End),
                )
                .child(
                    text(*step)
                        .font(k.ty.body)
                        .color(k.c.text_base)
                        .wrap()
                        .grow(1.0)
                        .min_w(0.0),
                ),
        );
    }
    steps
}

fn affected_section(k: &Kit, state: &State, item: &ReviewCandidate) -> El {
    let target = item.target;
    let query = item.query;
    let sample = item.sample.clone();
    let open_label = match item.unit {
        overview::Unit::Pages => "Open in table",
        overview::Unit::Files => "Open sitemap files",
        overview::Unit::Urls => "Open sitemap URLs",
        overview::Unit::Occurrences => "Open link evidence",
        overview::Unit::Bots => "Open pages",
    };
    let header = row()
        .w_full()
        .gap(12.0)
        .center_y()
        .child(
            text(affected_heading(item))
                .font(overview_section_style())
                .color(k.c.text_base)
                .grow(1.0),
        )
        .child(
            Button::new(open_label)
                .variant(ButtonVariant::Neutral)
                .control_size(ControlSize::Small)
                .help("Show every affected row with its full evidence and inspector")
                .on_press(move |state: &mut State| {
                    open_review_target(state, target, query, sample.as_deref())
                })
                .build(k)
                .key("issue-open-table"),
        );
    let mut section = col()
        .w_full()
        .min_w(0.0)
        .gap(4.0)
        .pt(14.0)
        .pb(14.0)
        .border_sides([1.0, 0.0, 0.0, 0.0], k.c.border_weak)
        .child(header.pb(4.0));
    if item.urls.is_empty() {
        section = section.child(
            text(match item.unit {
                overview::Unit::Pages => {
                    "Open the table to see each affected page with its evidence."
                }
                overview::Unit::Files => {
                    "Open the sitemap files view to see each file and its error."
                }
                overview::Unit::Urls => {
                    "Open the sitemap URLs view to inspect the listed URLs and their freshness."
                }
                overview::Unit::Occurrences => {
                    "Open link evidence to see each link occurrence and its destination."
                }
                overview::Unit::Bots => {
                    "Review /robots.txt to see which AI search crawlers are disallowed."
                }
            })
            .font(k.ty.text_small)
            .color(k.c.text_muted)
            .wrap()
            .w_full(),
        );
        return section;
    }
    let shown = state
        .issue_url_limit
        .max(ISSUES_URL_STEP)
        .min(item.urls.len());
    for (index, url) in item.urls.iter().take(shown).enumerate() {
        let open_url = url.clone();
        let label = url.clone();
        let evidence = inline_evidence(state, item.kind, url);
        // URLs are the site's own words: sans, never mono (the two-voice rule).
        let sans = k.ty.text_small;
        let muted = k.c.text_muted;
        let mono = k.ty.mono;
        let is_mono_evidence = matches!(
            item.kind,
            ReviewKind::HomepageError
                | ReviewKind::ServerError
                | ReviewKind::ClientError
                | ReviewKind::FetchFailure
                | ReviewKind::Redirect
                | ReviewKind::RedirectChain
                | ReviewKind::Noindex
                | ReviewKind::CanonicalTargetBroken
                | ReviewKind::MissingFromSitemap
                | ReviewKind::MissingAlt
                | ReviewKind::MissingOpenGraph
                | ReviewKind::InvalidOpenGraphImage
                | ReviewKind::MissingHtmlLang
                | ReviewKind::InvalidHreflang
                | ReviewKind::MixedContent
                | ReviewKind::MissingViewport
                | ReviewKind::OrphanPage
                | ReviewKind::DeepPage
                | ReviewKind::AiSearchBotsBlocked
                | ReviewKind::AiTrainingBotsBlocked
                | ReviewKind::AiUserFetchBotsBlocked
                | ReviewKind::AiSnippetBlocked
                | ReviewKind::AiCopilotLimited
                | ReviewKind::AiHiddenPromptInjection
                | ReviewKind::ThinRawHtmlForAi
                | ReviewKind::SitemapLastmodHygiene
                | ReviewKind::LlmsTxt
                | ReviewKind::Accessibility
                | ReviewKind::Structured
        );
        let url_button = Button::new(url.clone())
            .variant(ButtonVariant::GhostMuted)
            .control_size(ControlSize::Small)
            .label_with(move |_, ink| {
                text(label.clone())
                    .font(sans)
                    .color(ink)
                    .truncate()
                    .w_full()
                    .min_w(0.0)
            })
            .help("Open this page in the table with its inspector")
            .on_press(move |state: &mut State| {
                open_review_target(state, target, query, Some(&open_url))
            })
            .build(k)
            .grow(1.0)
            .min_w(0.0)
            .key(format!("issue-url-{index}"));
        let copy_url = url.clone();
        let browser_url = url.clone();
        let can_open = browser_url.starts_with("http://") || browser_url.starts_with("https://");
        let url_row = row()
            .w_full()
            .min_w(0.0)
            .gap(4.0)
            .center_y()
            .child(url_button)
            .child(
                Button::new("Copy")
                    .variant(ButtonVariant::GhostMuted)
                    .control_size(ControlSize::Small)
                    .help("Copy this URL to the clipboard")
                    .on_press_tx(move |state: &mut State, tx: &mut Tx| {
                        tx.copy(copy_url.clone());
                        state.action_notice = Some("URL copied to clipboard.".into());
                    })
                    .build(k)
                    .key(format!("issue-url-copy-{index}")),
            )
            .children(can_open.then(|| {
                Button::new("Open")
                    .variant(ButtonVariant::GhostMuted)
                    .control_size(ControlSize::Small)
                    .help("Open this URL in your default browser")
                    .on_press_tx(move |_state: &mut State, tx: &mut Tx| {
                        let _ = tx.open_url(&browser_url);
                    })
                    .build(k)
                    .key(format!("issue-url-open-{index}"))
            }));
        let mut entry = col()
            .w_full()
            .min_w(0.0)
            .gap(1.0)
            .pb(if evidence.is_some() { 6.0 } else { 0.0 })
            .child(url_row);
        if let Some(ev) = evidence {
            entry = entry.child(
                text(ev)
                    .font(if is_mono_evidence {
                        mono
                    } else {
                        k.ty.text_xsmall
                    })
                    .color(muted)
                    .truncate()
                    .w_full()
                    .min_w(0.0)
                    .pl(8.0)
                    .key(format!("issue-url-evidence-{index}")),
            );
        }
        section = section.child(entry);
    }
    let mut footer = row().w_full().gap(12.0).center_y().pt(6.0);
    let listed = item.urls.len();
    let note = if item.affected > listed && shown == listed {
        format!(
            "Showing the first {listed} of {}. The table lists all of them.",
            item.affected
        )
    } else {
        format!("Showing {shown} of {}", item.affected)
    };
    footer = footer.child(
        text(note)
            .font(k.ty.text_xsmall)
            .color(k.c.text_faint)
            .grow(1.0)
            .key("issue-url-note"),
    );
    if shown < listed {
        footer = footer.child(
            Button::new("Show more")
                .variant(ButtonVariant::Ghost)
                .control_size(ControlSize::Small)
                .on_press(|state: &mut State| {
                    state.issue_url_limit =
                        (state.issue_url_limit + ISSUES_URL_STEP).min(REVIEW_URL_CAP);
                })
                .build(k)
                .key("issue-url-more"),
        );
    }
    section.child(footer)
}

fn affected_heading(item: &ReviewCandidate) -> String {
    match item.unit {
        overview::Unit::Pages => format!(
            "Affected {}",
            if item.affected == 1 { "page" } else { "pages" }
        ),
        overview::Unit::Files => format!(
            "Affected {}",
            if item.affected == 1 { "file" } else { "files" }
        ),
        overview::Unit::Urls => "Affected sitemaps".to_string(),
        overview::Unit::Occurrences => "Affected links".to_string(),
        overview::Unit::Bots => "Affected robots.txt".to_string(),
    }
}

fn truncate_inline(value: &str, max_chars: usize) -> String {
    let mut out = String::new();
    for (i, ch) in value.chars().enumerate() {
        if i >= max_chars {
            out.push('…');
            break;
        }
        out.push(ch);
    }
    out
}

/// Concise offending value for one affected URL so a person can read what is wrong without
/// opening the raw table first.
pub(super) fn inline_evidence(state: &State, kind: ReviewKind, url: &str) -> Option<String> {
    if kind == ReviewKind::AiSearchBotsBlocked {
        let robots_txt = state.robots_txt.as_deref()?;
        let report = overview::audit_robots_for_state(state, robots_txt);
        let blocked: Vec<&str> = report
            .blocked_search_bots()
            .into_iter()
            .map(|r| r.agent.as_str())
            .collect();
        return (!blocked.is_empty()).then(|| format!("Blocked: {}", blocked.join(", ")));
    }
    if kind == ReviewKind::AiTrainingBotsBlocked {
        let robots_txt = state.robots_txt.as_deref()?;
        let report = overview::audit_robots_for_state(state, robots_txt);
        let blocked: Vec<&str> = report
            .blocked_training_bots()
            .into_iter()
            .map(|r| r.agent.as_str())
            .collect();
        return (!blocked.is_empty()).then(|| format!("Blocked: {}", blocked.join(", ")));
    }
    if kind == ReviewKind::AiUserFetchBotsBlocked {
        let robots_txt = state.robots_txt.as_deref()?;
        let matrix = overview::audit_robots_matrix_for_state(state, robots_txt);
        let blocked: Vec<&str> = matrix
            .blocked_in_group(calmtoad::ai_checks::BotPurposeGroup::UserFetch)
            .into_iter()
            .map(|entry| entry.agent.as_str())
            .collect();
        return (!blocked.is_empty()).then(|| format!("Blocked: {}", blocked.join(", ")));
    }
    if kind == ReviewKind::SitemapLastmodHygiene {
        let hygiene = calmtoad::aeo::audit_sitemap_lastmod(
            state.sitemap.urls.iter().map(|u| u.lastmod.as_deref()),
        );
        return match hygiene {
            calmtoad::aeo::LastmodHygiene::Healthy { .. } => None,
            calmtoad::aeo::LastmodHygiene::MissingAll { total } => {
                Some(format!("0 of {total} URLs have <lastmod>"))
            }
            calmtoad::aeo::LastmodHygiene::MostlyMissing {
                with_lastmod,
                total,
            } => Some(format!("{with_lastmod} of {total} URLs have <lastmod>")),
            calmtoad::aeo::LastmodHygiene::UniformDate { date, count, total } => {
                Some(format!("{count} of {total} URLs stamped {date}"))
            }
        };
    }
    if kind == ReviewKind::LlmsTxt {
        return match state.llms_txt.as_ref()? {
            calmtoad::aeo::LlmsTxtStatus::Present { .. } => None,
            calmtoad::aeo::LlmsTxtStatus::Missing => {
                Some("Not found (404 or HTML fallback)".into())
            }
            calmtoad::aeo::LlmsTxtStatus::Error { status } => Some(format!("HTTP {status}")),
        };
    }
    let page = state.pages.iter().find(|page| page.url == url)?;
    match kind {
        ReviewKind::HomepageError | ReviewKind::ServerError | ReviewKind::ClientError => {
            if page.status > 0 {
                Some(format!("HTTP {}", page.status))
            } else if !page.error.is_empty() {
                Some(truncate_inline(&page.error, 80))
            } else {
                None
            }
        }
        ReviewKind::FetchFailure => {
            (!page.error.is_empty()).then(|| truncate_inline(&page.error, 80))
        }
        ReviewKind::RedirectChain => {
            let by_url: std::collections::HashMap<&str, &Page> =
                state.pages.iter().map(|p| (p.url.as_str(), p)).collect();
            let (hops, is_loop) = overview::trace_redirect_chain(page, &by_url)?;
            let short = |raw: &str| -> String {
                url::Url::parse(raw)
                    .map(|u| u.path().to_string())
                    .unwrap_or_else(|_| raw.to_string())
            };
            let chain = hops
                .iter()
                .map(|u| short(u))
                .collect::<Vec<_>>()
                .join(" -> ");
            if is_loop {
                Some(format!("Loop: {}", truncate_inline(&chain, 72)))
            } else {
                Some(format!(
                    "{} hops: {}",
                    hops.len().saturating_sub(1),
                    truncate_inline(&chain, 68)
                ))
            }
        }
        ReviewKind::CanonicalTargetBroken => {
            let target = state.pages.iter().find(|p| p.url == page.canonical)?;
            let reason = if !target.error.is_empty() {
                "fetch failed".to_string()
            } else if (300..400).contains(&target.status) {
                format!("{} redirect", target.status)
            } else if target.status >= 400 {
                format!("HTTP {}", target.status)
            } else if target.noindex {
                "noindex".to_string()
            } else {
                return None;
            };
            Some(format!(
                "canonical -> {} ({})",
                truncate_inline(&page.canonical, 56),
                reason
            ))
        }
        ReviewKind::MissingFromSitemap => Some("200 indexable · not in sitemap".into()),
        ReviewKind::Redirect => {
            if !page.redirect_to.is_empty() {
                Some(format!(
                    "{} -> {}",
                    page.status,
                    truncate_inline(&page.redirect_to, 72)
                ))
            } else if page.status > 0 {
                Some(format!("HTTP {}", page.status))
            } else {
                None
            }
        }
        ReviewKind::Noindex => {
            let reason = page
                .indexability
                .findings
                .first()
                .map(|f| f.text.as_str())
                .unwrap_or("noindex directive");
            Some(truncate_inline(reason, 80))
        }
        ReviewKind::CanonicalElsewhere | ReviewKind::CanonicalReview => {
            if !page.canonical.is_empty() {
                Some(format!(
                    "canonical -> {}",
                    truncate_inline(&page.canonical, 72)
                ))
            } else {
                page.indexability
                    .findings
                    .first()
                    .map(|f| truncate_inline(&f.text, 80))
            }
        }
        ReviewKind::DuplicateTitle | ReviewKind::TitleTooLong | ReviewKind::TitleTooShort => {
            (!page.title.is_empty()).then(|| {
                format!(
                    "\"{}\" ({} chars)",
                    truncate_inline(&page.title, 64),
                    page.title.chars().count()
                )
            })
        }
        ReviewKind::DuplicateMeta | ReviewKind::MetaTooLong | ReviewKind::MetaTooShort => {
            (!page.meta_description.is_empty()).then(|| {
                format!(
                    "\"{}\" ({} chars)",
                    truncate_inline(&page.meta_description, 72),
                    page.meta_description.chars().count()
                )
            })
        }
        ReviewKind::MultipleH1 | ReviewKind::DuplicateH1 => {
            (!page.h1s.is_empty()).then(|| format!("\"{}\"", truncate_inline(&page.h1(), 64)))
        }
        ReviewKind::MissingAlt => (page.images_missing_alt > 0).then(|| {
            format!(
                "{} of {} {} missing alt",
                page.images_missing_alt,
                page.images,
                if page.images == 1 { "image" } else { "images" }
            )
        }),
        ReviewKind::MissingOpenGraph => {
            let mut missing = Vec::new();
            if page.og_title.is_empty() {
                missing.push("og:title");
            }
            if page.og_description.is_empty() {
                missing.push("og:description");
            }
            if page.og_image.is_empty() {
                missing.push("og:image");
            }
            (!missing.is_empty()).then(|| format!("Missing {}", missing.join(", ")))
        }
        ReviewKind::InvalidOpenGraphImage => (!page.og_image.is_empty()
            && !crawl::is_valid_og_image_url(&page.og_image))
        .then(|| format!("og:image = \"{}\"", truncate_inline(&page.og_image, 72))),
        ReviewKind::InvalidHreflang => page.hreflangs.iter().find_map(|alt| {
            if !crawl::is_valid_hreflang(&alt.lang) {
                Some(format!(
                    "hreflang=\"{}\" (invalid code)",
                    truncate_inline(&alt.lang, 32)
                ))
            } else if alt.href.is_empty() {
                Some(format!(
                    "hreflang=\"{}\" (missing href)",
                    truncate_inline(&alt.lang, 32)
                ))
            } else {
                None
            }
        }),
        ReviewKind::MixedContent => (page.mixed_content > 0).then(|| {
            format!(
                "{} insecure http:// {}",
                page.mixed_content,
                if page.mixed_content == 1 {
                    "asset"
                } else {
                    "assets"
                }
            )
        }),
        ReviewKind::MissingViewport => {
            (!page.has_viewport).then(|| "Missing <meta name=\"viewport\">".into())
        }
        ReviewKind::OrphanPage => Some("In sitemap · 0 internal inbound links".into()),
        ReviewKind::DeepPage => Some(format!("{} clicks from start URL", page.depth)),
        ReviewKind::MissingHtmlLang => page
            .html_lang
            .is_empty()
            .then(|| "Missing <html lang>".into()),
        ReviewKind::ThinRawHtmlForAi => Some(if page.js_app_shell {
            format!(
                "{} {} in HTML · JS app shell",
                page.words,
                if page.words == 1 { "word" } else { "words" }
            )
        } else {
            format!(
                "{} {} in HTML",
                page.words,
                if page.words == 1 { "word" } else { "words" }
            )
        }),
        ReviewKind::AiSnippetBlocked => {
            let report = &page.ai.snippet;
            report.google_snippet_blocked.then(|| {
                let raw = report
                    .directives
                    .iter()
                    .find(|directive| {
                        (directive.nosnippet || directive.max_snippet_zero)
                            && directive
                                .agent
                                .as_deref()
                                .is_none_or(|agent| agent == "googlebot")
                    })
                    .map(|directive| directive.raw.as_str())
                    .unwrap_or("nosnippet / max-snippet:0");
                format!("Blocks AI snippets: {}", truncate_inline(raw, 80))
            })
        }
        ReviewKind::AiCopilotLimited => {
            let report = &page.ai.snippet;
            let mut reasons = Vec::new();
            if let Some(limit) = report.copilot_limit {
                reasons.push(limit.label().to_string());
            }
            if report.google_noimageindex {
                reasons.push("noimageindex".to_string());
            }
            (!reasons.is_empty()).then(|| format!("Limits AI answers: {}", reasons.join(", ")))
        }
        ReviewKind::AiHiddenPromptInjection => page.ai.injection.findings.first().map(|finding| {
            format!(
                "{}: {}",
                finding.carrier.label(),
                truncate_inline(&finding.excerpt, 80)
            )
        }),
        ReviewKind::AiSearchBotsBlocked
        | ReviewKind::AiTrainingBotsBlocked
        | ReviewKind::AiUserFetchBotsBlocked
        | ReviewKind::SitemapLastmodHygiene
        | ReviewKind::LlmsTxt => None,
        ReviewKind::BrokenLinks => page.links.iter().find_map(|target| {
            let dest = state.pages.iter().find(|p| &p.url == target)?;
            (crate::crawl::is_broken_status(dest.status) || !dest.error.is_empty()).then(|| {
                if dest.status >= 400 {
                    format!(
                        "broken link -> {} ({})",
                        truncate_inline(target, 56),
                        dest.status
                    )
                } else {
                    format!(
                        "broken link -> {} (fetch failed)",
                        truncate_inline(target, 56)
                    )
                }
            })
        }),
        ReviewKind::Accessibility => {
            let violations = page.accessibility.violation_occurrences();
            (violations > 0).then(|| {
                format!(
                    "{violations} {}",
                    if violations == 1 {
                        "violation"
                    } else {
                        "violations"
                    }
                )
            })
        }
        ReviewKind::Structured => page
            .structured
            .has_confirmed_finding()
            .then(|| "JSON-LD syntax or duplicate key".to_string()),
        ReviewKind::MissingTitle
        | ReviewKind::MissingMeta
        | ReviewKind::MissingH1
        | ReviewKind::SitemapFile
        | ReviewKind::ContentSame
        | ReviewKind::ContentSimilar
        | ReviewKind::LinkFinding => None,
    }
}

fn copy_issue_ticket(state: &mut State, kind: ReviewKind, tx: &mut Tx) {
    let Some(item) = state
        .overview_model
        .review
        .iter()
        .find(|item| item.kind == kind)
        .cloned()
    else {
        return;
    };
    tx.copy(format_issue_ticket(state, &item));
    state.action_notice = Some("Copied ticket brief to clipboard".into());
}

fn copy_issue_agent_prompt(state: &mut State, kind: ReviewKind, tx: &mut Tx) {
    let Some(item) = state
        .overview_model
        .review
        .iter()
        .find(|item| item.kind == kind)
        .cloned()
    else {
        return;
    };
    tx.copy(format_agent_prompt(state, &item));
    state.action_notice = Some("Copied coding-agent prompt to clipboard".into());
}

/// Format a crisp, ready-to-file Markdown ticket for one ranked issue.
pub(super) fn format_issue_ticket(state: &State, item: &ReviewCandidate) -> String {
    let host = state
        .run
        .as_ref()
        .map(|run| run.host.as_str())
        .unwrap_or("site");
    let mut out = String::new();
    out.push_str(&format!("## {}: {}\n\n", host, item.title));
    out.push_str(&format!(
        "**Priority:** {} · **Scope:** {}\n",
        item.tier().label(),
        item.count_text()
    ));
    if item.site_wide() {
        out.push_str("**Pattern:** Site-wide (likely one shared template or layout)\n");
    } else if let Some(cluster) = item.route_cluster() {
        out.push_str(&format!(
            "**Pattern:** {} of {} affected pages are under `{}` (likely one route template)\n",
            cluster.count, cluster.total, cluster.prefix
        ));
    }
    out.push_str(&format!("\n### Why it matters\n{}\n", item.why));
    out.push_str("\n### How to fix\n");
    for (index, step) in item.kind.fix().iter().enumerate() {
        out.push_str(&format!("{}. {}\n", index + 1, step));
    }
    if !item.urls.is_empty() {
        out.push_str("\n### Affected URLs\n");
        let sample_cap = 20;
        for url in item.urls.iter().take(sample_cap) {
            if let Some(ev) = inline_evidence(state, item.kind, url) {
                out.push_str(&format!("- `{url}` ({ev})\n"));
            } else {
                out.push_str(&format!("- `{url}`\n"));
            }
        }
        if item.affected > sample_cap {
            out.push_str(&format!("- ...and {} more\n", item.affected - sample_cap));
        }
    }
    out.push_str(&format!(
        "\n### Acceptance criteria\n- Re-crawl `{host}` in Calm Toad and confirm \"{}\" is resolved with 0 affected pages.\n",
        item.title
    ));
    out
}

/// Format a concise, evidence-packed prompt for a coding assistant (OpenCode, Claude Code, Cursor).
pub(super) fn format_agent_prompt(state: &State, item: &ReviewCandidate) -> String {
    let host = state
        .run
        .as_ref()
        .map(|run| run.host.as_str())
        .unwrap_or("this site");
    let mut out = String::new();
    out.push_str(&format!(
        "Fix this technical SEO issue on {host}: {} ({}, {}).\n\n",
        item.title,
        item.tier().label(),
        item.count_text()
    ));
    if item.site_wide() {
        out.push_str("Scope note: This affects most crawled pages, so look for a shared layout or template first.\n\n");
    } else if let Some(cluster) = item.route_cluster() {
        out.push_str(&format!(
            "Scope note: {} of {} affected pages are under {}, so look for the template or route handler for that section first.\n\n",
            cluster.count, cluster.total, cluster.prefix
        ));
    }
    out.push_str(&format!("Why it matters: {}\n", item.why));
    if let Some(first_step) = item.kind.fix().first() {
        out.push_str(&format!("Recommended fix: {first_step}\n"));
    }
    if !item.urls.is_empty() {
        out.push_str("\nObserved URLs and values:\n");
        let sample_cap = 15;
        for url in item.urls.iter().take(sample_cap) {
            if let Some(ev) = inline_evidence(state, item.kind, url) {
                out.push_str(&format!("- {url} -> {ev}\n"));
            } else {
                out.push_str(&format!("- {url}\n"));
            }
        }
        if item.affected > sample_cap {
            out.push_str(&format!("(+{} more)\n", item.affected - sample_cap));
        }
    }
    if state.desktop_mcp.service.is_some() {
        out.push_str("\nCalm Toad MCP is connected if you want to inspect additional pages or re-crawl after making the change.\n");
    }
    out
}
