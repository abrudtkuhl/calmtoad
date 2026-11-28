//! A single-file HTML report of one crawl, for sharing with a client or teammate who does not
//! have the app.
//!
//! It is built from the same cached [`OverviewModel`] the Overview and Issues views read, so the
//! report never says more than the app does: the same ranked findings, fixes, coverage gaps and
//! check states. The file is self-contained (inline CSS, no scripts, no remote assets) and every
//! crawled value is HTML-escaped.

use super::*;
use overview::{IssueTier, ReviewKind};

/// Affected URLs listed per finding in the report; the count stays exact.
const REPORT_URLS_PER_ISSUE: usize = 50;

/// Escape text for HTML element content and double-quoted attributes.
pub(super) fn escape(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for ch in value.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            _ => out.push(ch),
        }
    }
    out
}

/// Whether there is a finished or running crawl to report on.
pub(super) fn report_available(state: &State) -> bool {
    state.run.is_some() && !state.pages.is_empty()
}

/// Render the report for the current run. `generated` is a preformatted timestamp so tests stay
/// deterministic.
pub(super) fn render(state: &State, generated: &str) -> String {
    let model = &state.overview_model;
    let host = state
        .run
        .as_ref()
        .map_or_else(String::new, |run| run.host.clone());
    let seed = state
        .run
        .as_ref()
        .map_or_else(String::new, |run| run.seed.clone());
    let mut html = String::with_capacity(16 * 1024);
    html.push_str("<!doctype html>\n<html lang=\"en\">\n<head>\n<meta charset=\"utf-8\">\n");
    html.push_str("<meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">\n");
    html.push_str("<meta name=\"generator\" content=\"Calm Toad\">\n");
    html.push_str(&format!(
        "<title>{} · Calm Toad report</title>\n<style>{}</style>\n</head>\n<body>\n<main>\n",
        escape(&host),
        STYLE
    ));

    // Heading and run facts.
    html.push_str(&format!(
        "<header>\n<p class=\"eyebrow\">Site check</p>\n<h1>{}</h1>\n<p class=\"facts\">{}</p>\n",
        escape(&host),
        escape(&overview_run_facts(state))
    ));
    html.push_str(&format!(
        "<p class=\"meta\">Start URL <a href=\"{0}\">{0}</a> · {1} · Generated {2} by Calm Toad {3}</p>\n</header>\n",
        escape(&seed),
        escape(&run_report_reason(state)),
        escape(generated),
        escape(env!("CARGO_PKG_VERSION")),
    ));
    if state.phase.active() {
        html.push_str("<p class=\"notice\">This report was saved while the crawl was still running. Counts cover the pages checked so far.</p>\n");
    }

    // One summary line, like the app's facts line: counts, not KPI tiles.
    let mut summary = IssueTier::ALL
        .into_iter()
        .map(|tier| {
            format!(
                "<strong>{}</strong> {}",
                issues::tier_items(&model.review, tier).len(),
                escape(&tier.label().to_lowercase())
            )
        })
        .collect::<Vec<_>>();
    summary.push(format!(
        "<strong>{}</strong> pages checked",
        state.counts.pages
    ));
    html.push_str(&format!(
        "<p class=\"summary\">{}</p>\n",
        summary.join(" · ")
    ));

    // Issues.
    html.push_str("<section>\n<h2>Issues</h2>\n");
    if model.review.is_empty() {
        html.push_str("<p class=\"muted\">No confirmed findings in the checks that completed. This covers this crawl only, not the whole site.</p>\n");
    }
    for tier in IssueTier::ALL {
        let items = issues::tier_items(&model.review, tier);
        if items.is_empty() {
            continue;
        }
        html.push_str(&format!(
            "<h3 class=\"tier {}\">{} <span class=\"muted\">· {}</span></h3>\n",
            tier_class(tier),
            escape(tier.label()),
            escape(tier.help())
        ));
        for item in items {
            push_issue(&mut html, item);
        }
    }
    html.push_str("</section>\n");

    // Coverage.
    html.push_str("<section>\n<h2>Coverage</h2>\n");
    if model.coverage.is_empty() {
        html.push_str(if model.coverage_complete {
            "<p class=\"muted\">Every captured page finished its checks. This covers this crawl only, not the whole site.</p>\n"
        } else {
            "<p class=\"muted\">Coverage was still being assessed when this report was saved.</p>\n"
        });
    } else {
        html.push_str("<ul class=\"coverage\">\n");
        for row in &model.coverage {
            html.push_str(&format!(
                "<li><strong>{}</strong> <span class=\"muted\">· {}</span></li>\n",
                escape(&row.label),
                escape(&row.reason)
            ));
        }
        html.push_str("</ul>\n");
    }
    html.push_str("</section>\n");

    // All checks.
    html.push_str("<section>\n<h2>All checks</h2>\n<table>\n<thead><tr><th>Check</th><th>Finding</th><th class=\"num\">Pages</th><th>Status</th></tr></thead>\n<tbody>\n");
    for row in &model.checks {
        html.push_str(&format!(
            "<tr><td>{}</td><td class=\"muted\">{}</td><td class=\"num\">{}</td><td class=\"status {}\">{}</td></tr>\n",
            escape(row.group.label()),
            escape(&row.note),
            escape(&row.count_text()),
            status_class(row.status),
            escape(check_status_label(row.status))
        ));
    }
    html.push_str("</tbody>\n</table>\n<p class=\"muted small\">Counts are per check and can overlap, so they are not added into a total.</p>\n</section>\n");

    html.push_str("<footer>Made with Calm Toad. Findings describe what this crawl observed; they do not say how a search engine indexed the site.</footer>\n");
    html.push_str("</main>\n</body>\n</html>\n");
    html
}

fn push_issue(html: &mut String, item: &ReviewCandidate) {
    html.push_str(&format!(
        "<article class=\"issue\">\n<div class=\"issue-head\"><span class=\"dot {}\"></span><h4>{}</h4><span class=\"count\">{}</span></div>\n",
        tier_class(item.tier()),
        escape(&item.title),
        escape(&item.count_text())
    ));
    if item.site_wide() {
        html.push_str(&format!(
            "<p class=\"callout\"><span class=\"label\">Probably one template</span> {} of {} pages have this, so it most likely comes from a shared template or layout. Fixing it there should clear most of these pages at once.</p>\n",
            item.affected,
            item.eligible.unwrap_or(item.affected)
        ));
    }
    html.push_str(&format!(
        "<p><span class=\"label\">Why it matters</span> {}</p>\n",
        escape(item.why)
    ));
    html.push_str("<p class=\"label\">How to fix</p>\n<ol>\n");
    for step in item.kind.fix() {
        html.push_str(&format!("<li>{}</li>\n", escape(step)));
    }
    html.push_str("</ol>\n");
    if !item.urls.is_empty() {
        let shown = item.urls.len().min(REPORT_URLS_PER_ISSUE);
        html.push_str(&format!(
            "<details{}><summary>Affected {} ({})</summary>\n<ul class=\"urls\">\n",
            if item.kind == ReviewKind::HomepageError || item.affected <= 5 {
                " open"
            } else {
                ""
            },
            if item.affected == 1 { "page" } else { "pages" },
            item.affected
        ));
        for url in item.urls.iter().take(shown) {
            html.push_str(&format!("<li><a href=\"{0}\">{0}</a></li>\n", escape(url)));
        }
        html.push_str("</ul>\n");
        if item.affected > shown {
            html.push_str(&format!(
                "<p class=\"muted small\">Showing {shown} of {}. The app's tables and CSV exports list every affected URL.</p>\n",
                item.affected
            ));
        }
        html.push_str("</details>\n");
    }
    html.push_str("</article>\n");
}

fn tier_class(tier: IssueTier) -> &'static str {
    match tier {
        IssueTier::FixFirst => "first",
        IssueTier::FixNext => "next",
        IssueTier::Polish => "polish",
    }
}

fn status_class(status: CheckStatus) -> &'static str {
    match status {
        CheckStatus::Findings => "findings",
        CheckStatus::Clean => "clean",
        CheckStatus::Partial => "partial",
        CheckStatus::NotRun => "notrun",
    }
}

/// Save the report through the native save panel. The document is small (the review model is
/// bounded), so it is written synchronously through a temporary file like the CSV exports.
pub(super) fn export_report(state: &mut State, tx: &mut Tx) {
    if !report_available(state) || export_lifecycle_busy(state) {
        return;
    }
    let generated = httpdate::fmt_http_date(std::time::SystemTime::now());
    let html = render(state, &generated);
    let host = state
        .run
        .as_ref()
        .map_or_else(|| "site".to_string(), |run| run.host.clone());
    let file_name = format!(
        "calmtoad-report-{}.html",
        host.chars()
            .map(
                |ch| if ch.is_ascii_alphanumeric() || ch == '.' || ch == '-' {
                    ch
                } else {
                    '-'
                }
            )
            .collect::<String>()
    );
    let options = FileDialogOptions {
        title: "Save report as HTML".into(),
        file_name: Some(file_name),
        ..Default::default()
    }
    .filter("HTML files", &["html"]);
    state.export_notice = None;
    tx.save_file(
        options,
        move |state: &mut State, result, _tx| match result {
            Ok(Some(path)) => {
                let path = if path.extension().is_some() {
                    path
                } else {
                    path.with_extension("html")
                };
                let cancel = AtomicBool::new(false);
                state.export_notice = Some(
                    match write_inventory_file(html.as_bytes(), &path, &cancel) {
                        InventoryWriteOutcome::Complete(name) => {
                            Ok(format!("Saved report to {name}"))
                        }
                        InventoryWriteOutcome::Failed(error) => Err(error.replace("CSV", "report")),
                        InventoryWriteOutcome::Cancelled => Err("The report was not saved.".into()),
                    },
                );
            }
            Ok(None) => {}
            Err(error) => {
                state.export_notice = Some(Err(format!("Could not save report: {error}")))
            }
        },
    );
}

const STYLE: &str = r#"
:root{--bg:#fafafa;--fg:#111;--muted:#6b6b6b;--line:#e4e4e4;--red:#cf222e;--amber:#9a6700;--green:#1a7f37;--faint:#8a8a8a}
@media (prefers-color-scheme:dark){:root{--bg:#0a0a0a;--fg:#ededed;--muted:#8a8a8a;--line:#1f1f1f;--red:#f85149;--amber:#d29922;--green:#3fb950;--faint:#6b6b6b}}
*{box-sizing:border-box}
body{margin:0;background:var(--bg);color:var(--fg);font:15px/1.55 -apple-system,BlinkMacSystemFont,"SF Pro Text","Segoe UI",Roboto,sans-serif;-webkit-font-smoothing:antialiased}
main{max-width:820px;margin:0 auto;padding:40px 20px 64px}
a{color:inherit;text-underline-offset:2px}
h1{font-size:26px;line-height:1.2;margin:4px 0 6px;overflow-wrap:anywhere}
h2{font-size:15px;margin:36px 0 8px;padding-top:18px;border-top:1px solid var(--line)}
h3{font:500 11px/1.4 ui-monospace,"SF Mono",Menlo,monospace;letter-spacing:.08em;text-transform:uppercase;margin:22px 0 4px}
h4{font-size:15px;margin:0;flex:1}
.eyebrow,.label{font:500 11px/1.4 ui-monospace,"SF Mono",Menlo,monospace;letter-spacing:.08em;text-transform:uppercase;color:var(--muted);margin:0}
.label{display:block;margin:12px 0 4px}
p .label{display:inline;margin-right:6px}
.facts,.summary{font-family:ui-monospace,"SF Mono",Menlo,monospace;font-size:13px;color:var(--muted);margin:0}
.summary{margin-top:18px}.summary strong{color:var(--fg);font-weight:600}
.meta{font-size:13px;color:var(--muted);margin:6px 0 0;overflow-wrap:anywhere}
.notice{color:var(--amber);font-size:14px}
.tier.first{color:var(--red)}.tier.next{color:var(--amber)}.tier.polish{color:var(--muted)}
.tier .muted{text-transform:none;letter-spacing:0;font-family:-apple-system,BlinkMacSystemFont,"SF Pro Text","Segoe UI",Roboto,sans-serif;font-weight:400}
.issue{border-top:1px solid var(--line);padding:14px 0 10px;break-inside:avoid}
.issue-head{display:flex;align-items:center;gap:10px}
.issue p{margin:8px 0}
.issue ol{margin:4px 0 8px;padding-left:22px}
.dot{width:6px;height:6px;border-radius:50%;background:var(--faint);flex:none}
.dot.first{background:var(--red)}.dot.next{background:var(--amber)}
.count{font:13px ui-monospace,"SF Mono",Menlo,monospace;color:var(--muted);white-space:nowrap}
details{margin-top:6px}summary{cursor:pointer;font-size:14px;color:var(--muted)}
.urls{margin:6px 0;padding-left:20px;font-size:14px;line-height:1.7;overflow-wrap:anywhere}
.coverage{padding-left:20px}
table{width:100%;border-collapse:collapse;font-size:14px}
th,td{text-align:left;padding:7px 0;border-bottom:1px solid var(--line)}
th{font:500 11px ui-monospace,"SF Mono",Menlo,monospace;letter-spacing:.06em;text-transform:uppercase;color:var(--muted)}
.num{text-align:right;font:13px ui-monospace,"SF Mono",Menlo,monospace;white-space:nowrap;padding-right:16px}
.status{font:13px ui-monospace,"SF Mono",Menlo,monospace}
.status.findings{color:var(--amber)}.status.clean{color:var(--green)}.status.partial,.status.notrun{color:var(--muted)}
.muted{color:var(--muted)}.small{font-size:12px}
footer{margin-top:48px;padding-top:16px;border-top:1px solid var(--line);font-size:12px;color:var(--muted)}
@media print{body{background:#fff;color:#000}main{padding:0}details>summary{list-style:none}}
@media (max-width:600px){main{padding:24px 16px 48px}h1{font-size:22px}.issue-head{flex-wrap:wrap}}
"#;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn escape_neutralizes_markup_and_attribute_breaks() {
        assert_eq!(
            escape(r#"<script>"x" & 'y'</script>"#),
            "&lt;script&gt;&quot;x&quot; &amp; &#39;y&#39;&lt;/script&gt;"
        );
    }

    #[test]
    fn the_report_lists_every_issue_with_its_fix_and_stays_self_contained() {
        let mut state = init();
        load_sample(&mut state);
        let _ = refresh_counts(&mut state, true);
        assert!(report_available(&state));
        let html = render(&state, "Sat, 28 Nov 2026 12:00:00 GMT");
        assert!(html.starts_with("<!doctype html>"));
        let issues = html.matches("<article class=\"issue\">").count();
        assert_eq!(issues, state.overview_model.review.len());
        assert!(html.contains("Give each page a title that says what is different about it."));
        assert!(html.contains("https://example.com/pricing"));
        assert!(html.contains("Sat, 28 Nov 2026 12:00:00 GMT"));
        // No scripts or remote assets: the file opens anywhere, offline.
        assert!(!html.contains("<script"));
        assert!(!html.contains("<link"));
        assert!(!html.contains("src=\""));
    }

    #[test]
    fn crawled_text_is_escaped_in_the_report() {
        let mut state = init();
        load_sample(&mut state);
        let _ = refresh_counts(&mut state, true);
        state.overview_model.review[0].urls = vec!["https://example.com/?q=<b>\"x\"".into()];
        let html = render(&state, "now");
        assert!(html.contains("https://example.com/?q=&lt;b&gt;&quot;x&quot;"));
        assert!(!html.contains("<b>\"x\""));
    }

    #[test]
    fn a_url_list_run_reports_its_issues_and_renders_issues_view() {
        let mut state = init();
        scene_url_list(&mut state);
        // The scene carries list coverage only; with nothing checked there is no report.
        assert!(!report_available(&state));
        state.pages = crawl::sample_pages().into_iter().take(3).collect();
        state.audit = Arc::new(Audit::from_pages(&state.pages));
        state.counts_dirty = true;
        let _ = refresh_counts(&mut state, true);
        assert!(report_available(&state));
        let html = render(&state, "now");
        assert_eq!(
            html.matches("<article class=\"issue\">").count(),
            state.overview_model.review.len()
        );
        switch_tab(&mut state, Tab::Issues);
        let mut rt = rune::Runtime::new(
            state,
            view,
            (1180.0, 740.0),
            rune::Env {
                system_dark: true,
                scale: 1.0,
            },
        );
        rt.frame(0.016);
        assert!(rt.find("issues").is_some());
        assert!(rt.find("issues-browse").is_some());
    }

    #[test]
    fn a_report_before_any_crawl_is_unavailable() {
        assert!(!report_available(&init()));
    }
}
