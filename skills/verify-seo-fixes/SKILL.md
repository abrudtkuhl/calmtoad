---
name: verify-seo-fixes
description: Recheck SEO changes with Calm Toad desktop crawl evidence and compare against prior evidence supplied or saved by the user.
---

# Verify SEO fixes

1. Record the expected result and baseline evidence for each affected URL before the change: save the baseline `run_id`, the finding `id`s (their `key` after the run id is stable), and their evidence from `list_findings`, `get_finding_evidence`, and `list_pages`. A replaced run stays readable by `run_id` (current run plus the three most recent replaced runs; `list_runs` lists them).
2. Run the follow-up crawl with the same seed URL, page limit, depth, capture mode, and options where practical (`start_crawl` accepts explicit `capture`, `depth`, `use_sitemaps`, `check_external_links`, `check_accessibility`, `extraction_rules`). Read `get_crawl_summary` for both runs and account for any difference in coverage (`coverage.status`, `stop_reason`) and sampling before comparing.
3. Call `compare_runs` with the baseline and current `run_id`s to get added/removed/changed findings by key, affected-count deltas, and added/removed URL sets. Treat differences caused by coverage, page-limit sampling, or concurrent site changes as unverified rather than confirmed fixes. Then confirm important URLs with `get_finding_evidence` and `list_pages` (for example the page's title/H1/meta/Open Graph values or indexability label) on both runs; use `list_links` when verifying link or redirect fixes.
4. Report each URL's before and after evidence and mark it verified, still present, changed, or unverified. Mark the result unverified when the URL or signal is missing from the follow-up evidence, or when a crawl was partial.
5. For saved deliverables, use `export_crawl` on the current run with an absolute `destination` path to write without a dialog (replaced runs use `get_audit_report` inline Markdown).

## Limits

Verification applies to the observed change. Search-engine responses require separate evidence.
