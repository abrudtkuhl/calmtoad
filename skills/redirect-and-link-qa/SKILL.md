---
name: redirect-and-link-qa
description: Review crawl-observed response and link findings in Calm Toad and prioritize broken destinations, redirect behavior, and internal link issues.
---

# Redirect and link QA

1. For a migration or release, identify the key entry pages and the intended destinations before reviewing the crawl coverage.
2. Query `list_findings` for `response` and `links`. Use `get_finding_evidence` to identify representative affected URLs and statuses. A `links` finding may need the desktop Links view to identify the referring page, anchor, and destination.
3. Prioritize failed key entry pages and broken internal targets. For captured redirects, recommend updating internal links to the intended working destination once it has been verified.
4. Report the affected URL, observed status, intended destination if supplied, and next action. Use the desktop app's Redirect map workflow for a supplied list of old and expected new URLs.

## Limits

A response status alone gives no redirect chain or final destination. Record those details as unverified until directly observed.
