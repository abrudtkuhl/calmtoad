---
name: verify-seo-fixes
description: Recheck SEO changes with Calm Toad desktop crawl evidence and compare against prior evidence supplied or saved by the user.
---

# Verify SEO fixes

1. Record the expected result and baseline evidence for each affected URL. Retrieve and retain evidence from the current run before starting the follow-up or use a saved baseline. If the baseline is unavailable, report current observations only.
2. Use the same seed, page limit, depth, and crawl options where practical. Read `get_crawl_summary` and account for any difference in coverage.
3. Query the matching finding categories with `list_findings` and look up available URL facts with `get_finding_evidence`. When an issue disappears from the findings, look for positive evidence of the corrected URL and signal in the desktop page details or the inventory export if it contains the needed field.
4. Report each URL's before and after evidence and mark it verified, still present, changed, or unverified. Mark the result unverified when the URL or signal is missing from the follow-up evidence.

## Limits

Verification applies to the observed change. Search-engine responses require separate evidence.
