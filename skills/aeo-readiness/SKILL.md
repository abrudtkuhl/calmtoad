---
name: aeo-readiness
description: Review crawl-captured structured data, headings, content, and technical answer-engine readiness signals.
---

# AEO technical readiness

1. Identify the public pages intended to answer important questions, then read the crawl summary and check whether those pages are represented in the available evidence. `list_pages` shows every captured page's indexability, headings, Open Graph tags, and word count.
2. Check `response`, `indexing`, and `canonicals` for access and discoverability signals. Look for reported AI search bot blocks and keep them distinct from training bot choices; evidence includes blocked bot names, disallowed paths, and the matching robots.txt user-agent groups.  Review any reported `/llms.txt` finding in context. Check `h1`, `titles`, and `content` for missing headings, duplicated text, or thin raw HTML.
3. Check `structured_data` for reported JSON-LD syntax or duplicate-key findings. Use `get_finding_evidence` for block-level diagnostics (syntax error line/column, duplicate key and path, literal @type values). Zero `structured_data` findings does not mean structured data is valid or present, only that no supported JSON-LD finding was reported on captured pages; `list_pages` shows blocks only indirectly through findings, and the desktop Structured Data view holds the full literal-type and block inventory.
4. MCP crawls run in HTML mode by default and do not run the accessibility audit. To run it, start a crawl with `capture: "browser"` and `check_accessibility: true`; the desktop app must already have a Chrome/Chromium chosen. Accessibility findings then appear under the `accessibility` category with axe rule facts, and `list_pages` shows each page's accessibility state and violation/needs-review counts. An accessibility check that was not requested is not a pass; say so.
5. Browser capture also renders JavaScript-injected markup and content. Report observed issues with representative URLs, suggested fixes, and checks that still need separate evidence.

## Limits

Treat this as a technical readiness review. Measure answer-engine visibility with a separate baseline for the target queries and engines. Zero automated accessibility violations only means no axe violation within the declared scope, never WCAG conformance.
