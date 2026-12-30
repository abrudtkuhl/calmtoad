# Changelog

User-facing changes are recorded here as work ships. Versions without a release
date are being prepared for release.

## [Unreleased]

## [0.31.1] - 2026-12-30

### Improved

- **One handoff action in Issues.** The finding heading now offers **Copy AI fix prompt** (or **Copy agent prompt** when AI access is off) and drops the separate **Copy ticket** button.

## [0.31.0] - 2026-12-29

### Improved

- **Retry and backoff now handle site-wide rate limits.** A 429 or 503 pauses the whole worker pool for the server's `Retry-After` (seconds or HTTP date, honored up to 120 seconds instead of being capped at 10), and retries resume with an adaptive pace between request starts that starts at 250 ms, doubles on each new pushback wave (up to 4 seconds), and halves after 25 clean responses. Retries require a request slot so workers no longer stampede the server together, and Stop interrupts a long `Retry-After` wait promptly. Robots.txt reads retry transient failures too.

### Fixed

- **Rate-limited pages are no longer reported as broken client errors.** HTTP 429 responses are shown in the inventory as "429 Rate limited" and counted as a coverage gap ("N pages rate limited by the server (HTTP 429) and could not be checked") instead of a fix-first client error or a broken internal link, and a throttled homepage is no longer called a homepage error.

## [0.30.0] - 2026-12-27

### Added

- **AI and agent readiness checks in every crawl.** Crawls now evaluate per-bot `robots.txt` access grouped as search and AI answers, user-fetch, and model training with the deciding rule line; flag pages that block AI snippets (`nosnippet`, `max-snippet:0`) or Copilot grounding (`noarchive`, `nocache`, `noimageindex`, `ai-grounding`); scan hidden content and invisible Unicode for prompt-injection instructions as an explicitly low-confidence heuristic; and compute a raw HTML vs Browser-rendered DOM diff whenever both captures are available. Findings appear in Overview and Issues with explicit Complete, Partial, Not applicable, and Unavailable coverage, and evidence is included in JSON export and reports. Incomplete checks never appear as clean.
- **New Desktop MCP tools for agent workflows.** `next_actions` returns the ranked Fix first / Fix next / Polish queue for a run with finding IDs, affected counts, next steps, and coverage gaps. `export_agent_brief` returns a bounded Markdown or JSON brief with run context, coverage gaps, top findings, and next steps. `check_bot_access` evaluates `robots.txt` for all 26 tracked bots from a captured run or supplied text, returning per-purpose allow/block rules and copy-ready snippets. `get_crawl_summary` now reports `ai_readiness`, and `list_pages` adds per-page AI directive and injection fields.
- **Expanded MCP guidance.** Bundled AEO readiness and Desktop MCP skill guides now cover the new AI checks and tools, and `PRODUCT.md` documents the expanded capabilities.

## [0.29.0] - 2026-12-26

### Added

- **New MCP tools for agent workflows.** `list_runs` lists the current run and up to three replaced runs with counts, timestamps, stop reason, and capture options. `list_pages` returns the sorted captured-page inventory (including clean pages): status, title, meta description, H1s, canonical, words, depth, indexability, Open Graph tags, html lang, image counts, sitemap membership, custom extraction outcomes, and accessibility summary. `list_links` exposes anchor-level link occurrences with check state, HTTP status, final URL, redirect chain, reasons, and finding/incomplete flags (`findings_only` filters to link-check findings). `compare_runs` compares a baseline and current retained run: page/finding deltas, coverage, added/removed findings by key, and changed findings with added/removed URL sets plus warnings when sites, crawl options, or coverage differ.
- **Per-crawl MCP options.** `start_crawl` accepts optional `capture` (`html` or `browser`), `depth` (0–10), `use_sitemaps`, `check_external_links`, `check_accessibility` (Browser-only axe WCAG audit), `extraction_rules` (up to 20 custom CSS extraction rules), and `urls` (audit a submitted URL list inside the seed host scope). Browser capture needs a Chrome/Chromium already chosen in the desktop app.
- **Unattended MCP exports.** `export_crawl` accepts an optional absolute `destination` path to write CSV or HTML directly without a save dialog, reports progress states and the saved path, and CSV exports now include one column per custom extraction rule.
- **Finding-specific MCP evidence.** `get_finding_evidence` now returns evidence that proves each finding: title/meta description lengths with limits and overage, every retained H1 and the H1 count, tag-by-tag Open Graph presence, canonical declarations and target status, redirect destination/hop count/final URL/final status/loop, sitemap `lastmod` values and sources per URL, content-similarity score and excerpt, JSON-LD block syntax errors (line/column), duplicate keys and `@type` values, axe rule facts, blocked bot paths with robots.txt user-agent groups, broken-link targets, and anchor-level link-check facts.
- **Typed per-tool MCP output schemas.** Every tool declares a data schema for its `structuredContent` instead of a generic object, including error code enums and new summary fields.
- **Richer MCP summaries and reports.** `get_crawl_summary` now includes `captured_pages`, distinct `unique_counts` alongside summed `counts`, `counts_note`, per-finding `id`/`affected`/`unit`/`affected_urls`, timestamps, `stop_reason`, and all crawl options used. Audit reports show units, finding IDs, distinct versus mention counts, options, and correctly pluralized evidence labels.

### Fixed

- **Trailing-slash redirects are no longer misreported as redirect loops or chains.** URL identity now preserves trailing slashes, so `/page` → `/page/` 301s point at a real destination page that is crawled and audited instead of looking like a self-loop. Single-hop redirects are reported only as `redirect`; multi-hop/loop pages only as `redirect_chain`.
- **MCP text is no longer replaced with `[redacted: html]`.** Tag-like prose such as `<h1>` and `<lastmod>` is HTML-escaped in structured data and Markdown reports while credentials stay redacted; a false credential warning on numeric evidence labels like "Normalized token count" is also fixed.
- **MCP exports work.** `export_crawl` now accepts the desktop's export-status payload instead of failing with an internal payload error.
- **MCP run discovery, errors, and idempotency.** Unknown runs, mixed-up `request_id`/`run_id`, bad finding IDs, unknown exports, and busy crawls now return actionable messages that point at `list_runs` or the right ID. `request_key` retries return the original request (`deduplicated: true`) while its run is retained, and parameter mismatches are rejected. Cursors are bound to their run and filter/finding/findings-only scope with scope-specific errors. Seed URLs with surrounding whitespace are rejected.
- **Refused seed fetches report a failed crawl.** They now show `failed` state, 0 captured pages, one homepage/fetch-failure finding, and no derivative sitemap, llms.txt, or robots findings.
- **External link checks reach MCP evidence.** Options check results are merged into `list_links` and link findings; non-HTTP schemes such as `mailto:` are skipped evidence rather than broken-link findings, and checked rows clear stale queued reasons.
- **Sitemap, accessibility, and structured-data evidence is complete.** Sitemap lastmod findings enumerate the actual affected sitemap URLs; accessibility and structured-data evidence include every affected page, not just the first sample; bot findings count the robots.txt URL with bot counts in `affected`/`unit`.
- **URL-list runs report submitted-row coverage.** Skipped, out-of-scope, invalid, duplicate, and unchecked rows are summarized in coverage notes and make coverage partial, while `external_links_checked` is reported false because list mode does not run optional link checks.
- **Extraction rule validation names reserved columns.** Names colliding with CSV columns (including `H1`) are rejected with the offending name, and reserved names are documented.

### Improved

- **Expanded and corrected MCP guides.** All six bundled SEO workflow skills and the shared MCP guidance now match real tool behavior: new tools and crawl options, evidence limits, export states, failure reporting, counts semantics, cursor binding, run retention, and honest limits for AEO/accessibility, link evidence, and fix verification.
- **Deterministic ordering** for MCP pages, links, URLs, and evidence, and explicit notes when page-limit sampling or coverage can change findings between identical crawls.

## [0.28.0] - 2026-12-22

### Added

- **MCP keeps replaced runs readable.** Starting a new crawl snapshots the current run in memory before its pages are replaced; the current run plus the three most recent replaced runs stay readable by `run_id` for summary, findings, evidence, and reports. `start_crawl` reports `replaces_run_id`, and evicted or unknown runs return actionable `stale_run` or `not_found` errors.
- **Inline Markdown audit report over MCP.** New read-only `get_audit_report` tool returns scope, coverage, category counts, and findings grouped by Fix first / Fix next / Polish with why it matters, concrete fix steps, and example evidence, without opening a save dialog.
- **Long-poll crawl status over MCP.** `get_crawl_status` accepts `wait_seconds` up to 30 so assistants don't have to sleep between status calls; `start_crawl` defaults `page_limit` to 100 when omitted.
- **Findings carry priority, fix steps, and evidence mode.** `list_findings` includes `priority`, `fix_steps`, and `evidence_mode`; `get_finding_evidence` returns `evidence_mode` so summary-only findings are explicit. Duplicate-content findings now include their URLs and `/llms.txt` evidence includes the checked URL and result.
- **MCP tools advertise output schemas** for the shared `{ok, data | error}` envelope, and argument validation errors return a structured tool error with `error.field` so assistants can correct and retry.

### Fixed

- **MCP summary counts reconcile with findings.** `get_crawl_summary` counts are derived from the same review list as `list_findings` and include sitemap, accessibility, structured-data, and content categories, plus a per-finding breakdown.
- **MCP explains unavailable states.** Session discovery now tells `mcp_disabled` (AI access off or app never opened) apart from `app_not_running` (enabled but no running app) with actionable messages instead of a generic `app_unavailable`.
- **Cloudflare email-protection links are no longer crawled.** Synthetic `/cdn-cgi/` paths such as `/cdn-cgi/l/email-protection` stay as link evidence but are not fetched as pages, avoiding false 404 client-error findings.

## [0.27.0] - 2026-12-21

### Added

- **Add six bundled SEO workflow skills to desktop MCP.** Assistants can discover and read guides for technical SEO audits, indexability diagnosis, redirect and link QA, on-page SEO, AEO readiness, and fix verification, including through text-only MCP clients.

## [0.26.0] - 2026-12-21

### Added

- **Detect canonicals pointing to redirects, errors, or `noindex` pages.** Cross-checks declared `rel="canonical"` targets against crawled pages on the same host and shows the target status inline in **Issues**.
- **Detect multi-hop redirect chains and loops.** Surfaces 2+ hop redirect chains and redirect loops during site crawls with the hop path displayed inline (`2 hops: /a -> /b -> /c` or `Loop: ...`).
- **Flag indexable pages missing from XML sitemaps.** When sitemap discovery completes without truncation, surfaces indexable 200 HTML pages that are not listed in any sitemap.
- **Copy all issues as Markdown.** Added **Copy all issues (Markdown)** to the **Share** menu to copy a grouped Fix first / Fix next / Polish checklist ready for GitHub, Linear, Notion, or a PR.

## [0.25.2] - 2026-12-19

### Fixed

- **Honor wildcard `robots.txt` rules in the AI bot check.** The AI crawler audit now shares the crawler's wildcard matcher (`*` and `$` end-anchors, longest-match specificity, and `Allow` tie-breaking), so rules like `User-agent: *` + `Disallow: /*` and `Disallow: /*.pdf$` are caught accurately.
- **Follow redirects on `/llms.txt`.** Redirects (`301`, `302`, `303`, `307`, `308`, relative or absolute) are now followed up to 5 hops with loop protection before classifying `/llms.txt` as present, missing, or an error.
- **Align thin-HTML fix wording to HTML mode.** Updated the **Thin HTML for AI crawlers** fix guidance to reference **HTML mode** instead of the old "Fast mode" label.

### Improved

- **Surface blocked AI training bots separately in the desktop UI.** Blocked training crawlers (`GPTBot`, `ClaudeBot`, `Google-Extended`, `Meta-ExternalAgent`, `Amazonbot`, `Applebot-Extended`) now appear in **Issues** as their own **Polish** card (`robots.txt blocks N AI training bot(s)`, muted signal, with inline `Blocked: ...` evidence) and in **Overview → All checks → AI crawler files** without raising a warning when AI search bots are allowed.
- **Expand AI bot path coverage with crawled top-level paths.** The `robots.txt` AI bot audit now tests the 4 baseline paths (`/`, `/blog/`, `/docs/`, `/pricing`) plus up to 16 unique top-level paths discovered during the crawl.

## [0.25.1] - 2026-12-19

### Fixed

- **Detect sitemap-only orphan pages.** Sitemap-discovered URLs enter the crawl queue at depth 0, so the automatic **Issues** orphan check now excludes the start URL (and any 3xx redirect chain from it) instead of skipping every depth-0 page. Truly unlinked sitemap-only pages are now flagged, while the start URL, linked pages, and unvisited page-limit sitemap URLs stay excluded.

## [0.25.0] - 2026-12-15

### Added

- **Detect orphan & deep pages.** Surfaces sitemap-listed pages with zero internal inbound links (**Orphan pages**) and pages buried 4 or more clicks from the start URL (**Deep pages**) in **Issues** with inline evidence.
- **Audit `<meta name="viewport">` and mixed content.** Flags pages missing a viewport meta tag for mobile indexing and HTTPS pages loading insecure `http://` images, scripts, or stylesheets.

### Improved

- **Clickable AI crawler files row.** Clicking **AI crawler files** in **Overview → All checks** when findings exist now jumps straight to the `robots.txt` AI bot or `/llms.txt` issue in **Issues**.
- **Deterministic macOS integration tests.** Fixed a non-blocking socket inheritance race in `tests/url_list_audit.rs` on macOS/BSD.

## [0.24.0] - 2026-12-15

### Added

- **Flag relative or invalid `og:image` URLs.** Checks that declared `og:image` values are absolute `http://` or `https://` URLs with a host and reports broken relative paths in **Issues** with inline evidence.
- **Extract and validate `hreflang` alternates.** Parses `<link rel="alternate" hreflang="...">` declarations, shows declared codes in the **Pages** inspector, and flags malformed language codes or missing `href` targets in **Issues**.
- **Export issues and pages as JSON.** Added **Issues & pages (JSON)…** to the **Share** menu for scripts and AI agents consuming structured crawl results.

### Improved

- **AI crawler file status in Overview.** Added an **AI crawler files** row in **Overview → All checks** confirming `robots.txt` AI search bot access and `/llms.txt` availability (including file size when present).

## [0.23.0] - 2026-12-14

### Added

- **Audit missing `<html lang>` attributes.** Extracts `<html lang>` during HTML parsing (no extra requests), flags pages missing a language declaration in **Issues**, and displays `HTML lang` in the **Pages** inspector.
- **Show `<lastmod>` in Sitemaps.** Added a sortable **LASTMOD** column to the **Sitemaps → URLs** table and included `LASTMOD` in the Sitemap URLs CSV export.

### Improved

- **Richer Full Inventory & Cloud v2 exports.** Added `HTML LANG`, `OG TITLE`, `OG DESCRIPTION`, and `OG IMAGE` columns to the full inventory CSV export, and enriched Calm Toad Cloud v2 snapshot findings with structured AEO evidence (`blocked_search_bots`, sitemap `hygiene`, and `llms_txt` status).
- **Updated README.** Documented the **Pages** tab, Open Graph and `<html lang>` inspection/exports, zero-API-key AEO checks, **Crawl remaining** resume, and the Sitemaps `LASTMOD` column.

## [0.22.0] - 2026-12-14

### Added

- **Audit sitemap `<lastmod>` hygiene in Issues.** Parses `<lastmod>` dates from XML sitemaps and flags sitemaps that omit `<lastmod>` on most or all URLs or stamp almost every URL with the same build date.
- **Flag thin raw HTML for AI crawlers.** Reports 200 HTML pages with fewer than 40 readable words (including client-rendered JS app shells) so non-JavaScript AI search crawlers do not see empty pages.
- **Detect `/llms.txt` availability.** Probes `{origin}/llms.txt` once at crawl start (rejecting HTML SPA fallback pages) and reports missing or erroring `/llms.txt` responses in **Issues**.

### Improved

- **Inspect and export Open Graph tags.** The **Pages** inspector drawer now shows `Open Graph title`, `Open Graph description`, and `Open Graph image`, and the **Pages** CSV export includes `OG TITLE`, `OG DESCRIPTION`, and `OG IMAGE` columns.
- **Always-visible Browse by check footer.** Pinned **Browse by check** at the bottom of the **Issues** sidebar so per-check tables stay one click away regardless of issue count.
- **More reliable macOS CI.** Switched macOS CI jobs from `macos-latest` to `macos-26-intel` to avoid GitHub arm64 runner queue timeouts.

## [0.21.0] - 2026-12-14

### Added

- **Surface AI search bot blocks in Issues.** Calm Toad retains the site's `robots.txt` during a crawl and flags when AI search crawlers (such as `OAI-SearchBot`, `PerplexityBot`, or `Claude-SearchBot`) are blocked, listing the exact affected bots and fix steps.
- **Audit Open Graph social preview tags.** Extracts `og:title`, `og:description`, and `og:image` from HTML pages and reports pages missing social preview tags with the exact missing fields shown inline.
- **Copy or open affected URLs directly from Issues.** Each affected page row in **Issues** now offers one-click **Copy** and **Open** buttons alongside click-to-inspect.

### Improved

- **Resume page-capped crawls without re-fetching.** Clicking **Crawl remaining** on a page-limited crawl continues from unreached sitemap URLs and unvisited internal links instead of restarting from page 1.
- **Clearer navigation.** Renamed the **Internal** tab to **Pages**.

## [0.20.0] - 2026-12-13

### Added

- **Upload crawl snapshots to Calm Toad Cloud.** Send v2 crawl snapshots directly from the desktop app to Calm Toad Cloud, with per-host connection settings remembered between runs.
- **Pull recheck lists from Calm Toad Cloud.** Fetch targeted URL recheck lists from Calm Toad Cloud to verify fixes on affected pages.
- **Check AI search readiness (AEO).** Evaluate `robots.txt` rules for AI search and training bots alongside sitemap `lastmod` hygiene.

### Improved

- **Faster startup and smoother scrolling.** Deferred macOS app icon decoding to `on_ready`, moved updater disk cleanup off the UI thread, and stopped idle scroll frames from triggering redundant view commits during active crawls.
- **Updated app screenshots.** Refreshed the README screenshots to reflect the streamlined Overview and inline Issues evidence.

## [0.19.0] - 2026-12-11

### Added

- **Detect JavaScript apps automatically.** When a fast HTML crawl hits a client-rendered app shell, Overview surfaces a notice with a one-click **Re-crawl in Browser** button.
- **Copy tickets, AI fix prompts, and summaries.** Every finding in **Issues** adds **Copy ticket** and **Copy agent prompt** (or **Copy AI fix prompt** when connected) with the affected URLs and fix steps, and **Overview → Share** adds **Copy executive summary**.
- **See progress when re-crawling in the same session.** Re-crawling the same host shows an in-memory **Since last crawl** summary of fixed, remaining, and new issues.
- **Spot route-template issues in Issues.** When most affected URLs share a path prefix (such as `/blog/*`), **Issues** highlights the shared route template alongside site-wide template detection.

### Improved

- **A calmer, clearer Overview.** Header actions consolidate into **See all N issues** and **Share**, top priorities show two crisp lines with affected-page percentages, **All checks** starts collapsed, and page-limited scans lead with the checked-vs-total verdict and a one-click **Crawl remaining** button.
- **Inline evidence in Issues.** Affected URLs in **Issues** display their offending value directly underneath each link (such as the actual title length, HTTP status, redirect target, or missing alt count).
- **Less chrome, more room across window sizes.** Site mode folds page limit and HTML/Browser mode into **Options** and collapses the crawl bar into a compact summary strip after a crawl finishes, the **Internal** view bar uses a single compact menu, and Overview, Issues, and the details inspector adapt fluidly from narrow to wide windows.

## [0.18.0] - 2026-12-02

### Added

- **Set up AI connections from the app.** Choose OpenCode, Claude Code, Cursor, VS Code, or another local stdio client, copy a setup prompt for the assistant, or expand a manual configuration snippet.

### Improved

- **Remember AI access and start crawls directly.** Enabling AI access is a one-time opt-in saved between launches. Connected assistants can start crawls without a per-crawl prompt; use the main Stop button to stop one or Disconnect to disable AI access.
- **Use familiar app menus.** File now groups new site crawls, URL-list crawls, and exports; Tools opens AI Connections; Help links to Calm Toad, GitHub, and updates.

## [0.17.0] - 2026-11-30

### Added

- **Connect an AI assistant to Calm Toad.** Pair OpenCode with the desktop app through a local authenticated MCP connection. Approve crawls in the app, then let the assistant read crawl status, findings and page evidence or request an export.
- **License the desktop app for sharing and modification.** Calm Toad's desktop application and MCP adapter are GPL-3.0-only. Downloads include the license, third-party notices and a link to the exact source revision and build scripts.

## [0.16.0] - 2026-11-30

### Added

- **Validate redirects after a site move.** Load a CSV with `old_url` and `expected_url` columns to check that each old address reaches its expected destination. Preview flags invalid URLs, duplicate sources and conflicts; results show the full redirect chain, warnings and rows that need attention. Export keeps every input row.

## [0.15.0] - 2026-11-29

### Improved

- **See what needs attention at a glance.** Overview adds a triage strip that groups findings into **Fix first**, **Fix next** and **Polish**, with counts that open the matching issue list. Empty groups are disabled so they cannot lead to an unrelated issue.
- **Choose how pages are captured.** HTML and Browser modes use a compact segmented picker, with clearer spacing across the crawl controls.

## [0.14.0] - 2026-11-29

### Added

- **See every issue and how to fix it.** A new **Issues** tab lists every finding, not just the top three, grouped into **Fix first**, **Fix next** and **Polish**. Select one to read why it matters, concrete fix steps and the affected URLs; each URL and **Open in table** still opens the exact table, filter, row and inspector.
- **Spot template-wide problems.** When a finding covers 80% or more of eligible pages (at least five), Issues marks it **Site-wide**, lists it first in its group and explains that one change to a shared template should clear most of them.
- **Share a report.** **Export → Shareable report (HTML)…** and **Issues → Share report** save one self-contained HTML file with the issues, fixes, coverage and checks. It has no scripts or remote assets, follows light and dark mode, prints cleanly and fits a phone.
- **Watch the crawl.** While a crawl runs, Overview shows pages checked against the limit, pages per second, the latest URL and a link to the issues found so far.

### Improved

- **Five tabs instead of ten.** The strip is Overview, Issues, Internal, Links and Sitemaps. Titles, Meta, H1, Response, Canonical and Images open from Issues and Overview, keep their own search, sort and exports, and show an **All issues** breadcrumb back.
- **A shorter crawl bar.** URL, Pages, HTML/Browser, **Options** and Crawl. Depth and **Use sitemap URLs** move into the Options panel with the optional checks; the button summarizes them ("Sitemaps · depth 3"), and an invalid depth opens the panel.
- **A first-run welcome.** Before the first crawl, Overview shows three steps from address to fix list, what gets checked and how the crawl behaves. The address field starts empty and its hint disappears when you click it.
- **Overview answers "how is this site doing?"** A one-sentence verdict, a hairline-ruled triage strip (**Fix first**, **Fix next**, **Polish**, and coverage/clean-check counts), header actions (**See all N issues**, **Share report**, **Open URL table**, **Export**), **Start here** items with their first fix step (or template note), inline meter and sample URL, and signal-colored check meters under **All checks**.
- Overview review rows open the guided issue; **See all N issues** replaces the "more findings are reflected below" note.
- All checks names every contributing subtype ("Too long +1 more") so the label matches the count.
- Plainer wording for noindex and title/description length findings.

### Fixed

- JSON-LD coverage no longer reports non-HTML files (for example `.docx` or `.md`) and error responses as "inspection did not finish"; they are **Not applicable**.

## [0.13.0] - 2026-11-27

### Added

- **Install Calm Toad on macOS or Linux with one command.** The installer detects the computer, verifies the signed release manifest and download checksum, installs Calm Toad without an administrator password, and opens it. It can pin a version, choose a location, skip launch, and safely recover interrupted upgrades.
- **Download a macOS disk image.** Apple silicon and Intel releases include a `.dmg` with Calm Toad and an Applications shortcut, alongside the updater `.zip`.
- **Package macOS releases consistently.** CI creates and checks the app bundle, updater archive, and disk image. When Apple Developer ID and notarization credentials are configured, releases are signed, notarized, and stapled.

### Fixed

- Seal the macOS app bundle during signing so Gatekeeper no longer reports the unsealed app as damaged.

## [0.12.0]

### Improved

- **Read the crawl as a dashboard.** Overview leads with the site title and one run-facts line, then ranks up to three findings by deterministic impact; a homepage 5xx ranks above title and meta findings. Each finding names the actual subtype, explains why it matters, shows a truthful affected/eligible count, and opens the exact view and evidence row, applying the subtype query where the table supports one. Coverage lists only what was not reached or not run, with **Adjust page limit** setting the next limit without starting a crawl. **All checks** keeps all seven core families visible with Findings, Clean, Partial or Not run and a nested optional-checks group, while **Open URL table** and one **Export** menu stay together. Counts remain per check and are never summed into a unique-page claim. Starting a crawl collapses an idle Custom Extraction editor and keeps its drafts.

## [0.11.0] - 2026-11-24

### Added

- Check a hand-picked list of URLs by pasting them, loading a TXT file, or importing a CSV. Preview eligible, duplicate, invalid, and out-of-scope rows before starting.
- Review one coverage row per submitted URL, open checked pages in the existing page details, and export the visible results to CSV.

### Improved

- URL-list crawls follow the same robots rules, redirects, throttling, cancellation, and Browser rendering as a regular crawl. They stay within the chosen site and do not add discovered links or sitemaps to the list.
- Large list previews prepare coverage in the background, keeping the app responsive while preserving clear page-limit and redirect results for every submitted URL.

### Fixed

- Failed file imports keep the current draft and last valid preview. Redirects that converge on the same destination retain each source URL's own status.

## [0.10.0] - 2026-11-22

### Added

- **Check accessibility on rendered pages.** Turn on **Check accessibility** in the crawl options with **Browser** mode to run a local, opt-in audit of the captured main document and supported open shadow roots. The app bundles Deque axe-core 4.14.1 and its notices, uses the explicit WCAG A/AA tag profile, and runs the engine in an isolated execution world so a page-owned `window.axe` is never used. HTML mode says **Requires Browser mode** and never audits static HTML as if it were rendered. Frame contents, closed shadow roots, responsive states and interactive journeys stay outside the declared scope; the app never calls a zero-violation result WCAG conformance or an accessibility score.
- **Review accessibility evidence.** **Internal → Accessibility** adds compact **Pages** and **Rules** views. Pages lists every captured URL with execution state, retained violation and needs-review counts, maximum known impact and coverage. Rules groups by stable rule ID and outcome, keeps unique affected URLs separate from repeated occurrences, and opens page and occurrence evidence in the inspector. Search covers retained URL, rule, title, description, tags, impact, selector, HTML, failure and coverage fields. Selected and engine-returned rule inventories are kept separately, and rule-field, tag, selector, HTML and failure truncation carries explicit flags. Overview adds separate violation, needs-review and incomplete-coverage rows.
- **Export accessibility coverage and occurrences.** Separate CSV actions save the visible Pages coverage or Rules occurrence rows in the current order, with execution state, reason, engine/profile/viewport, outcome counts, rule details, nested target arrays, bounded HTML and failure summaries, truncation, scope and frozen run context.

### Improved

- Accessibility evidence has its own 64 MiB run ledger, separate from structured-data evidence. The browser preflight declines documents over 20,000 elements; each page retains at most 128 rule/result groups and 200 occurrences, a run retains at most 10,000 occurrences, and a page's projected browser-to-Rust payload is capped at 512 KiB. Every drop or limit stays visible instead of becoming a clean result.
- The audit gets at most ten additional seconds after a successful render, under the existing 25-second absolute job ceiling. Cancellation and timeout dispose the owned page/context; an audit failure never erases successful SEO capture. The off and HTML paths launch no audit work.
- The bundled engine is embedded in the binary. No CDN, npm, Node.js, runtime download, second navigation or audit-originated iframe/CSS preload request is added. The pinned bundle, license and third-party notices ship with hashes and reproduction steps in `assets/axe/4.14.1/`.
- Accessibility view grouping, filtering and sorting run on a bounded worker with active-view and generation guards. Export preparation and writing use the same frozen-snapshot and shared-lease discipline as other exports, including cancellation while a paused worker still owns projected rows.

### Fixed

- Accessibility export reservations now stay charged through the preparation worker, native save dialog and background writer rather than being released when the visible job is cancelled. Bounded CSV projection refuses to return a silently partial file.
- An accessibility scan whose main-document URL or frame identity changes during the audit discards its findings instead of attributing them to the requested URL.

## [0.9.0] - 2026-11-22

### Added

- **Review JSON-LD on every captured page.** **Internal → Structured data** adds **Pages** and **Blocks** views for JSON-LD block discovery, JSON syntax diagnostics, duplicate-key review findings, and literal `@type`/`@id` values with JSON Pointer paths. HTML uses the server document; Browser uses only the rendered DOM.
- **Export structured-data evidence.** Save the visible Pages or Blocks rows as CSV with capture completeness, syntax outcome, root and inventory state, observed/inspected/retained/skipped counts, literal types and identifiers, duplicate-key diagnostics, block-relative line/column positions, limitations, and frozen run context.
- **See coverage instead of a false all-clear.** Reports keep capture availability, parser limits, literal-inventory coverage and evidence retention separate. Malformed or empty inline JSON and duplicate keys are confirmed findings only on complete captures; unavailable, partial, cancelled or resource-limited inspections stay visible in Overview and the Incomplete filter.

### Improved

- Update banners reflow their actions below the message when the window is narrow, keeping release actions readable and responsive.
- Structured-data inspection reuses the DOM already parsed for the crate's existing audits. It makes no extra requests, does not fetch `src` or remote contexts, executes no scripts, and retains bounded evidence rather than a second JSON tree. A shared 128 MiB run budget covers captured evidence plus the Pages/Blocks index caches, export snapshots and copies; reservation failures are reported as limited coverage instead of allocating past the cap.
- Large Structured data views index, search, filter and sort on a background worker in bounded steps. Refreshes reserve their snapshot before copying, and leaving the view cancels owned work. Search text is computed per page or block when needed instead of being cached per row, so a 100,000-block view stays inside the same ledger. Small result sets keep the immediate projection.
- Structured data still shows its previous rows while a refresh is running, labels the view as refreshing, and refuses an export until the visible snapshot is settled.

### Fixed

- A JSON Pointer path shortened at the 1,024-byte bound no longer splits a multibyte character. A long key followed by an emoji key keeps the page's other audits instead of panicking the crawl worker.
- Cancelling structured-data traversal is reported as **Cancelled** coverage, never as malformed JSON or a confirmed syntax finding. Parser limits remain distinct from syntax errors and cancellation.
- Non-string `@type` and `@id` objects and arrays go through the same duplicate-key, depth, value-count and cancellation checks as every other JSON value, so a duplicate inside `{"@type":{"x":1,"x":2}}` is still diagnosed and a deep container cannot bypass the traversal bound.
- A nested array directly under the document root, including `[[]]`, parses as JSON but reports an unsupported inventory shape instead of a complete literal inventory.
- Non-string `@id` advisories now name `@id` instead of describing the value as a non-string `@type` entry.
- Literal type/ID occurrence caps now apply across every block on a page, and value-object datatype evidence is fully rolled back (counts, bytes and budget) so later real nodes remain retainable.
- Nested arrays inside non-string `@type`/`@id` values are validated without inventorying their inner strings.
- Structured-data search checks every retained supported field instead of an 8 KiB concatenated prefix, so a marker in a later literal type, ID, path or diagnostic still matches. Raw JSON remains excluded.
- Export now reserves its row snapshot plus a per-row context/projection/encoding allowance and keeps that ledger lease through the save dialog and background write.
- A cancelled or inactive structured refresh cannot free bytes still owned by its worker snapshot or overwrite another tab's counts and selection.
- Cancelling a structured-data export keeps its ledger reservation until the preparation worker, save dialog or background writer actually drops the projected rows and encoded CSV; a paused-worker regression covers the cancellation gap.
- Exports whose retained `@type`/`@id` values contain control characters now reserve their JSON-escaped size, so a valid heavily escaped row is not rejected by an underestimate.
- Structured-data Pages CSV exports now reserve every per-block **INVENTORY STATE** label and separator, so a valid multirow export is no longer rejected by an underestimate.

## [0.8.0] - 2026-11-20

### Added

- **Find duplicate and similar page content.** Open **Internal → Duplicate content** to review pages with the same normalized text and similar-page pairs, beyond duplicate titles and descriptions.
- **Inspect the evidence behind each match.** Compare captured text excerpts, matching URLs, text overlap and capture provenance. HTML and Browser captures remain separate, and incomplete or resource-limited comparisons are explained.
- **Export content comparisons.** Save same-text group members, similar-page pairs or URLs that could not be compared as CSV, using the current search and sort order.

### Improved

- Content comparison and CSV preparation run in the background with cancellation and bounded work. Comparisons reuse the pages already captured locally; they make no additional requests and do not require a cloud account.

## [0.7.0] - 2026-11-19

### Added

- **See the exact links behind a finding.** The Links tab now switches between Pages and Link evidence. Evidence keeps repeated anchors, fragments, invalid schemes, robots/budget skips, source/rendered stages and checked destination facts. An opt-in **Check external links and documents** pass checks external anchors and same-host document downloads with bounded robots-aware requests; document contents are never crawled.
- **Export a complete content inventory.** Overview and Internal offer **Export inventory CSV…** for all captured URLs or the visible Internal set. One row per URL carries response, capture, content, indexability, link coverage, run context and custom-extraction columns so the CSV needs no joins.
- **Extract custom CSS fields.** Add up to 20 named Text or Attribute rules with First/All matching, validate and save them locally, preview one URL without crawling further, and see retained values in the Internal inspector and inventory. Browser rules use rendered HTML and report unavailable rather than substituting source HTML.

### Improved

- Link evidence and the inventory remain bounded during streaming and large crawls; existing page-level CSV schemas are unchanged.
- Inventory export can run during a crawl from a labeled immutable snapshot. Heavy page evidence is shared, preparation is chunked across UI frames, and projection, encoding, and writing run in the background.
- Completed extraction previews keep their captured mode and rule definitions; later draft edits mark the preview stale instead of relabeling it.

### Fixed

- The optional link evidence cap no longer shortens ordinary page discovery, and overlong hrefs are declined rather than fetched as truncated destinations.
- Optional link checks treat unreadable robots policy as unknown/blocked for the whole origin, revalidate redirects against internal page limits, and enforce cancellation plus a 30-second chain deadline, including slow robots reads and long crawl delays.
- Extraction reports value truncation and missing attributes honestly, keeps later All-mode matches, and rejects duplicate rule IDs before capture or export.
- Closing the window or installing an update now owns and cancels extraction preview and inventory work. Inventory preparation, save dialog, and file writing are tracked states; updates wait for all of them, and cancelled writes leave an existing destination untouched.
- Oversized robots policies are explicit unknown/blocked, per-origin Retry-After now delays later checks, and shared redirect destinations are fetched once while each source keeps its own chain.
- Cancelling the final optional check now stops the run, and Browser rendered/source evidence shares one 10,000-occurrence page cap without shortening discovery.

## [0.6.1] - 2026-11-18

### Fixed

- The Linux download starts again on Ubuntu 22.04 and newer, Debian 13, and other systems with glibc 2.35 or later. Calm Toad 0.6.0 for Linux needed glibc 2.43 and quit immediately on most current distributions.
- Identify crawl requests as `CalmToad/<version> (+https://calmtoad.com)`, in both HTML and Browser mode, so site owners see the real release and a working contact URL. Earlier versions sent `Calmtoad/0.1` with a placeholder address. Robots.txt groups for `Calmtoad` still apply.

## [0.6.0] - 2026-11-17

### Added

- Start in Overview to see finding groups and crawl coverage, then jump straight to the matching URL tables.
- Choose a browser application directly on macOS from Applications, including `Google Chrome.app`, and remember your choice between launches.

### Improved

- Explain **Use sitemap URLs** where you configure a crawl: sitemap-listed URLs share the page limit, and robots.txt still applies.
- Show the indexability verdict once, remove mixed-meaning tab counts, and identify the capture mode of retained results when next-run settings differ.
- Keep browser startup errors short, with Retry, Choose browser, and Use HTML recovery actions. Raw diagnostics stay under Details and can be copied.

### Fixed

- Treat Stop during browser preparation as a stopped run, preserving the browser selection instead of reporting an installation failure.
- Keep successful Browser captures of PDFs and other non-HTML responses out of incomplete-check counts, while preserving real capture failures and truncation.
- Match Overview coverage counts to the rows they open, and surface failed or skipped sitemap files even when they supplied no URLs.

## [0.5.0] - 2026-11-16

### Added

- **Crawl JavaScript sites.** Choose Browser to render pages in your installed Chrome or Chromium before checking titles, descriptions, headings, links, images, and indexing directives. HTML remains the default and needs no browser.
- **See what the browser captured.** Inspect source and rendered evidence, capture status, browser version, and script-changed robots or canonical declarations. Incomplete captures stay distinct from clean results.
- **Search and focus your results.** Switch between All, Findings, and Incomplete, with separate search, sort, and selection settings for each view. CSV export and Copy visible URLs follow the rows and order on screen.
- **Follow findings to their source.** Inspect duplicate peers, multiple headings, incoming links, outgoing targets, and redirect chains. Navigate to related results or copy a full relation list.
- **Review the run.** Open Run for the crawl's saved settings, coverage, and completion, stop, or limit reason. Use Cmd/Ctrl+F for search and Cmd/Ctrl+L for the site URL.

### Improved

- Make the desktop interface more compact, with less repeated text, simpler browser setup, and expandable evidence and capture details.
- Keep large result sets responsive with bounded event processing, cached relation data, and paged inspector lists. Every retained relation remains accessible.
- Run Browser crawls in an isolated temporary profile, with bounded page rendering and the same host, robots.txt, page, and depth limits as HTML crawls. Calm Toad does not download a browser or use your everyday profile.
- Include capture status in the Internal and Sitemaps URLs CSV exports. Unknown content measurements remain blank instead of appearing as zero or healthy.

### Fixed

- Keep completed-run coverage and stop reasons accurate when settings for the next crawl change or fail validation.
- Preserve confirmed findings on incomplete captures and show skipped sitemap files in Findings.
- Preserve result selection and sorting as pages arrive, and reset inspector paging when changing results or starting a new crawl.
- Clean up owned browser processes on cancellation, startup failure, and app close without signalling an already-collected process.

## [0.4.0] - 2026-11-12

### Added

- Replace the Internal tab's yes/no indexability answer with an evidence-backed assessment: Fetch failed, HTTP error, Redirect, Noindex, Review canonical, Canonical elsewhere, Not assessed, or No indexing block detected.
- Show every applicable robots meta and `X-Robots-Tag` declaration, including repeated and agent-scoped rules, in the page details drawer.
- Show every HTML canonical declaration with its resolved target and whether that target was fetched or left unchecked. Missing, self, repeated, malformed, and conflicting canonicals stay distinct.
- Report a body-read failure or a body truncated at the crawl size limit as an incomplete assessment instead of a clean result.
- Treat a successful non-HTML response as informational Not assessed context rather than an issue, so it stays out of Issues only and sitemap issue counts while its explanation remains visible.
- Keep applicable noindex and nofollow restrictions found beyond the retained evidence cap, and state when raw evidence was truncated.
- Add REASONS and EVIDENCE columns to the Internal CSV export, and use the same assessment for Issues only, sorting, and checked sitemap URLs.

## [0.3.0] - 2026-11-12

### Added

- Read a site's sitemaps during a crawl and audit the URLs they list. The new Sitemaps tab has URLs and Files views, says when a URL was blocked, skipped, or left by the page limit, and exports the active view to CSV.
- Discover sitemaps from robots.txt declarations, falling back to `/sitemap.xml` and then `/sitemap_index.xml`, and read XML urlset/index files including gzip with bounded document, entry, depth, and redirect limits.

### Improved

- Keep the footer clear of the initial ready message when the app opens.

## [0.2.0] - 2026-11-11

### Added

- Export the active results tab to CSV, keeping its current columns, sort order, and issue filter.
- Update Calm Toad from inside the app: it checks when it opens and every 24 hours, verifies each download against a signed manifest, and installs the new version after you confirm a restart.
- Existing installations need one manual download of this version to enable future in-app updates.

### Improved

- Read plain-language release notes on GitHub and the website changelog.

## [0.1.1] - 2026-11-11

### Improved

- Crawl larger sites by setting a page limit above 2,000.

## [0.1.0] - 2026-11-09

### Added

- Initial desktop SEO crawler for Windows, macOS, and Linux.
- Inspect page titles, meta descriptions, H1 headings, response codes, canonicals, images, and internal links.
- Crawl a single host with configurable page and depth limits, streamed results, and a Stop control.
- Read robots.txt and honor X-Robots-Tag: noindex directives.
