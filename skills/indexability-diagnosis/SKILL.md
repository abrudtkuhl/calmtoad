---
name: indexability-diagnosis
description: Diagnose crawl-observed indexability and canonical signals in Calm Toad desktop evidence, with URL-level support.
---

# Indexability diagnosis

1. Identify the pages intended for indexing, then read the crawl's coverage notes and `coverage.status`. A URL outside coverage needs a direct check. If a site renders directives or canonicals with JavaScript, use `capture: "browser"` to audit the rendered DOM while keeping source evidence distinct.
2. Query `list_findings` for `response`, `indexing`, `canonicals`, `sitemaps`, and `links`; also check `filter: all` so overlapping findings are not missed. `indexing` includes both robots/indexability findings (`noindex`, AI-crawler rules) and AEO-adjacent checks such as `/llms.txt`; treat them separately in your report.
3. Use `get_finding_evidence` with each finding `id` to capture the affected URL, observed robots directives, indexability label and reasons, canonical declarations, canonical target status, and for redirects the chain, hop count, final URL, final status, and loop flag. Page through `next_cursor` while `has_more` is true.
4. Use `list_pages` for the full captured-page inventory (sorted by URL) to check indexability labels, canonical values, and pages with no findings. Some sitemap findings are aggregate: affected counts can count sitemap entries or sitemap files while evidence lists a sample; `list_pages` shows which captured pages were listed in the sitemap.
5. Check whether each finding is expected. A `noindex` on a public landing page and the same directive on a private utility page have different implications. Treat a canonical pointing elsewhere as a signal to compare with the intended target; when the target was not fetched, mark its status unverified.
6. Report findings by URL pattern with an observed signal, the intended behavior, and the next check. The redirect-map workflow and the URL-list coverage table for blocked rows remain desktop-app features.

## Limits

Use Search Console URL Inspection or equivalent search-engine data for actual index status and search-engine canonical selection.
