---
name: technical-seo-audit
description: Run and interpret a Calm Toad desktop crawl to identify technical SEO issues across response, indexing, links, sitemaps, and page signals.
---

# Technical SEO audit

1. Start or reuse a scoped crawl and read `get_crawl_summary` for counts and coverage notes. Ask which templates or URLs matter most if the requested scope is ambiguous.
2. Review `list_findings` with `filter: all` for a general audit, or use the relevant filters for a scoped question. Start with failed requests, unintended `noindex` on important pages, canonical conflicts, and sitemap file errors. Then triage broken links and on-page issues.
3. Use `get_finding_evidence` for the findings that drive the report. Group URLs by recurring pattern where the evidence supports a shared fix. Check unexpected directives against intentionally excluded pages.
4. Deliver a scope summary and a prioritized list with the observed issue, affected count, representative URLs, proposed fix, and a way to verify each fix.

## Outputs and limits

Report what the crawl observed. Traffic, rankings, and actual search-engine index status require independent evidence.
