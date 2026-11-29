//! The Issues view: every ranked finding, grouped by what to fix first, with why it matters,
//! how to fix it and the affected URLs.
//!
//! It reads the cached [`OverviewModel`] review that the throttled count refresh rebuilds, so it
//! never scans pages per frame. Each item still opens the exact table, filter and row that the
//! Overview used to jump to directly; Issues adds the explanation in between.

use super::*;
use overview::{IssueTier, REVIEW_URL_CAP, ReviewKind};

/// Width of the ranked list beside the detail pane.
const ISSUES_LIST_WIDTH: f32 = 360.0;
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
    list = list.child(browse_by_check(k, state));
    col()
        .w(ISSUES_LIST_WIDTH)
        .h_full()
        .min_h(0.0)
        .scroll(ScrollSpec {
            stick_bottom: false,
        })
        .child(list)
        .key("issues-list")
}

/// Every per-check table, reachable even when it has no finding to link from.
fn browse_by_check(k: &Kit, state: &State) -> El {
    col()
        .w_full()
        .gap(6.0)
        .px(12.0)
        .pt(18.0)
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
        .max_w(720.0)
        .gap(0.0)
        .child(issue_heading(k, item));
    if item.site_wide() {
        detail = detail.child(site_wide_callout(k, item));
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

fn issue_heading(k: &Kit, item: &ReviewCandidate) -> El {
    let signal = signal_color(k, item.signal);
    col()
        .w_full()
        .min_w(0.0)
        .gap(6.0)
        .pb(14.0)
        .child(
            row()
                .gap(8.0)
                .center_y()
                .child(dot(signal))
                .child(micro(k, item.tier().label())),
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
        overview::Unit::Occurrences => "Open link evidence",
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
                overview::Unit::Occurrences => {
                    "Open link evidence to see each link occurrence and its destination."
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
        // URLs are the site's own words: sans, never mono (the two-voice rule).
        let sans = k.ty.text_small;
        section = section.child(
            Button::new(url.clone())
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
                .w_full()
                .key(format!("issue-url-{index}")),
        );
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
        overview::Unit::Occurrences => "Affected links".to_string(),
    }
}
