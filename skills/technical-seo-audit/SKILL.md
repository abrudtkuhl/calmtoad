---
name: technical-seo-audit
description: Run and interpret a Calm Toad desktop crawl to identify technical SEO issues across response, indexing, links, sitemaps, and page signals.
---

# Technical SEO audit

1. If the user refers to an earlier crawl and you have no `run_id`, call `list_runs`. Otherwise start a scoped crawl with `start_crawl` (choose `capture`, `depth`, `use_sitemaps`, `check_external_links`, `urls`, and other options as needed), long-poll `get_crawl_status` until `done`, and read `get_crawl_summary` for outcome, captured pages, counts, the per-finding breakdown (with finding ids and units), coverage, and stop reason. A new crawl replaces the current run (which becomes archived and stays readable); finish with a prior run before starting another. Use `list_pages` for the full captured-page inventory and `list_links` for anchor-level link evidence.
2. Treat a `failed` outcome (for example a refused seed fetch) as a failed crawl, not an audit. Treat page-limited, stopped, or otherwise incomplete coverage as a partial sample: say what was captured and what was not checked. `counts` sum each finding's affected URLs, so overlapping findings can exceed the captured page count; `unique_counts` gives distinct affected URLs per category.
3. Review `list_findings` with `filter: all` for a general audit, or use a category filter for a scoped question. Use each finding's `priority`, `id`, `affected`/`unit`, and `fix_steps`. Start with failed requests, unintended `noindex` on important pages, canonical conflicts, and sitemap file errors, then triage broken links and on-page issues.
4. Use `get_finding_evidence` with the finding `id` for the findings that drive the report; page through `next_cursor` while `has_more` is true. Check `evidence_mode` so summary-only findings are described as totals, not URL samples; aggregate findings can report more affected items than returned evidence. Use `list_pages` to inspect clean pages or confirm what was crawled, and `list_links` for anchor-level links and external link checks. Group URLs by recurring pattern where evidence supports a shared fix.
5. Deliver a scope summary and a prioritized list with the observed issue, affected count (in its unit), representative URLs, proposed fix, and a way to verify each fix. `get_audit_report` returns a ready-to-share Markdown draft (finding ids, fixes, up to three example evidence items per finding) when the user wants a report inline; use `export_crawl` (optionally with a `destination` path) only when they ask for a saved CSV or HTML file. For a follow-up crawl, use `compare_runs` against the baseline run and account for coverage and sampling differences.

## Outputs and limits

Report what the crawl observed. Traffic, rankings, and actual search-engine index status require independent evidence. Parallel crawling with a page limit can sample slightly different frontier URLs between identical crawls; note that when comparing runs.
