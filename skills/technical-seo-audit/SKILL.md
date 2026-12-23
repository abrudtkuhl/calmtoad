---
name: technical-seo-audit
description: Run and interpret a Calm Toad desktop crawl to identify technical SEO issues across response, indexing, links, sitemaps, and page signals.
---

# Technical SEO audit

1. Start or reuse a scoped crawl and read `get_crawl_summary` for counts, the per-finding breakdown, and coverage notes. Ask which templates or URLs matter most if the requested scope is ambiguous. A new crawl keeps the previous run readable by `run_id` (up to three replaced runs), so finish with a run before starting another.
2. Review `list_findings` with `filter: all` for a general audit, or use the relevant filters for a scoped question. Use each finding's `priority` and `fix_steps`. Start with failed requests, unintended `noindex` on important pages, canonical conflicts, and sitemap file errors. Then triage broken links and on-page issues.
3. Use `get_finding_evidence` for the findings that drive the report; check `evidence_mode` so summary-only findings are described as totals, not URL samples. Group URLs by recurring pattern where the evidence supports a shared fix. Check unexpected directives against intentionally excluded pages.
4. Deliver a scope summary and a prioritized list with the observed issue, affected count, representative URLs, proposed fix, and a way to verify each fix. `get_audit_report` returns a ready-to-share Markdown draft of the same findings when the user wants a report file inline.

## Outputs and limits

Report what the crawl observed. Traffic, rankings, and actual search-engine index status require independent evidence.
