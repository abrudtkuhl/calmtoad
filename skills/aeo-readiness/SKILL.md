---
name: aeo-readiness
description: Review crawl-captured structured data, headings, content, and technical accessibility signals as technical answer-engine readiness.
---

# AEO technical readiness

1. Identify the public pages intended to answer important questions, then read the crawl summary and check whether those pages are represented in the available evidence.
2. Check `response`, `indexing`, and `canonicals` for access and discoverability signals. Look for reported AI search bot blocks and keep them distinct from training bot choices. Review any reported `llms.txt` finding in context. Check `h1`, `titles`, and `content` for missing headings, duplicated text, or thin raw HTML.
3. Check `structured_data` for reported JSON-LD syntax or duplicate-key findings. Use `get_finding_evidence` for examples and use the desktop Structured Data view if the MCP response only contains aggregate findings. If a page injects markup or the main content with JavaScript, request a Browser mode check in the desktop app.
4. Report observed issues with representative URLs, suggested fixes, and checks that still need separate evidence. Use **Issues** in the desktop app for crawler-specific robots details when MCP provides only a summary.

## Limits

Treat this as a technical readiness review. Measure answer-engine visibility with a separate baseline for the target queries and engines.
