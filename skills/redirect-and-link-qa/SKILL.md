---
name: redirect-and-link-qa
description: Review crawl-observed response and link findings in Calm Toad and prioritize broken destinations, redirect behavior, and internal link issues.
---

# Redirect and link QA

1. For a migration or release, identify the key entry pages and the intended destinations before reviewing the crawl coverage. Note that redirects consume the page limit, so redirected URLs can leave fewer HTML pages audited; single-hop redirects are reported as `redirect` and multi-hop or loop redirects as `redirect_chain`, each URL once.
2. Query `list_findings` for `response`, `links`, and `sitemaps` (and `filter: all` to catch overlaps). Use `get_finding_evidence` with each finding `id` to see redirect destinations, hop counts, final URLs, final statuses, loop flags, broken outbound targets, and for link-check findings the anchor-level facts (source page, anchor text, href, destination, HTTP status, final URL, redirect chain, reason).
3. To inspect anchor-level link evidence or external link checks, start the crawl with `check_external_links: true`, then use `list_links` (optionally `findings_only: true`) for observed occurrences, check states, statuses, and reasons, and `list_pages` for page-level facts (status, canonical, indexability). `list_links` reports a same-host destination that was crawled as Checked with its HTTP status; unchecked external rows keep an empty `final_url` until a check runs. Non-HTTP anchors (`mailto:`, `tel:`, `javascript:`, `data:`) are retained as Invalid evidence, not findings. When an external destination is blocked, rate-limited, or unchecked, report it as unverified rather than broken.
4. Prioritize failed key entry pages and broken internal targets. For captured redirects, recommend updating internal links to the intended working destination once it has been verified; call out ordinary single-hop trailing-slash redirects separately from chains or loops rather than treating every redirect as an error.
5. Report the affected URL, observed status, intended destination if supplied, and next action. The desktop app's Redirect map workflow for a supplied CSV of old and expected URLs remains the right tool for validating a whole migration map; MCP covers captured redirects and optional link checks only.

## Limits

A found redirect chain or destination is only what the crawl observed; correct one unverified. External link checks are bounded and respect robots.txt and per-origin pacing; MCP crawls run in HTML or Browser mode but never crawl other hosts.
