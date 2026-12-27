---
name: on-page-seo
description: Audit crawl-captured titles, descriptions, headings, canonicals, images, and content findings with URL-level evidence.
---

# On-page SEO

1. Read the summary counts, finding breakdown, and coverage notes (including `coverage.status` and `outcome`). Identify the important page types or URL patterns the user wants to improve; page-limited results are a partial sample.
2. Use `list_findings` for `titles`, `meta_descriptions`, and `h1` first. Add `canonicals`, `images`, and `content` where relevant, and check `filter: all` for overlaps or findings outside the on-page categories. Some findings (for example blocked bots) are not on-page issues; keep them labeled correctly.
3. Use `get_finding_evidence` with each finding `id` to inspect affected URLs and captured fields. Facts include the finding's own measurements where available (title/meta description length, limit, overage; every retained H1 and the H1 count; duplicate-title/description/H1 page counts; tag-by-tag Open Graph presence; image counts; html lang; invalid hreflang entries when that finding exists; canonical declarations and target status) plus the captured page snapshot. Page through `next_cursor` while `has_more` is true.
4. Use `list_pages` for the full captured-page inventory, including clean pages: title, meta description, H1s and count, canonical, words, indexability, Open Graph tags, html lang, images and missing alt counts, custom extraction outcomes, and accessibility summary. Use `list_links` when link targets matter.
5. Deliver a prioritized set of page or template fixes with sample URLs and the affected field. Treat length flags as review cues and prioritize missing fields, material duplicate patterns, and high-value pages.

## Limits

The HTML crawl supports assessment of captured fields; Browser capture reflects rendered DOM. Editorial intent, rendered changes, and search performance need additional evidence.
