---
name: indexability-diagnosis
description: Diagnose crawl-observed indexability and canonical signals in Calm Toad desktop evidence, with URL-level support.
---

# Indexability diagnosis

1. Identify the pages intended for indexing, then read the crawl's coverage notes. A URL outside coverage needs a direct check.
2. Query `list_findings` for `response`, `indexing`, `canonicals`, and `sitemaps`. Use `get_finding_evidence` to capture the affected URL, observed status, indexability label, and declared canonical where available.
3. Check whether each finding is expected. A `noindex` on a public landing page and the same directive on a private utility page have different implications. Treat a canonical pointing elsewhere as a signal to compare with the intended target.
4. Report findings by URL pattern with an observed signal, the intended behavior, and the next check. Use the desktop Sitemaps tab for file- or URL-level details when MCP returns only a summary.

## Limits

Use Search Console URL Inspection or equivalent search-engine data for actual index status and search-engine canonical selection.
