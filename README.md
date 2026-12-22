# Calm Toad

Calm Toad checks a website for common SEO, accessibility, and AI-search readiness problems — broken links, missing titles and Open Graph tags, `<html lang>`, `robots.txt` AI crawler blocks, `/llms.txt`, sitemap `<lastmod>` hygiene, and thin client-rendered HTML.

[![Watch Calm Toad crawl pmprompt.com](assets/pmprompt-crawl.png)](https://cdn2.48web.com/assets/frogvtoad%202026-11-10%20at%2013.40.39.mp4)

[Watch the side-by-side demo](https://cdn2.48web.com/assets/frogvtoad%202026-11-10%20at%2013.40.39.mp4)

## Install Calm Toad

**Mac or Linux — one command.** Paste this into Terminal and press Return:

```sh
curl -fsSL https://raw.githubusercontent.com/abrudtkuhl/calmtoad/main/scripts/install.sh | sh
```

That is the whole install. It finds the right download for your computer, verifies the release's signature and checksum, installs it, and opens Calm Toad.

- No admin password. It uses `/Applications` when it can and `~/Applications` otherwise.
- No "damaged" or "unidentified developer" dialog, and no right-click-Open workaround: the installer clears the quarantine flag itself.
- No guessing between Apple silicon and Intel, and no extracting folders by hand.
- Safe to re-run: it upgrades an existing copy, refuses a download whose signature or checksum does not match, and never replaces a copy that is still running.

**Want a computer-use assistant to install it?** Paste this:

```text
Please install Calm Toad on this Mac using its official installer:
curl -fsSL https://raw.githubusercontent.com/abrudtkuhl/calmtoad/main/scripts/install.sh | sh
Run it in Terminal, then tell me whether it opened and where it was installed.
```

Useful variations:

```sh
# Install without opening the app, or pick where it goes.
curl -fsSL https://raw.githubusercontent.com/abrudtkuhl/calmtoad/main/scripts/install.sh | sh -s -- --no-launch
curl -fsSL https://raw.githubusercontent.com/abrudtkuhl/calmtoad/main/scripts/install.sh | sh -s -- --prefix ~/Applications

# Install a specific version instead of the latest.
curl -fsSL https://raw.githubusercontent.com/abrudtkuhl/calmtoad/main/scripts/install.sh | sh -s -- --version 0.13.0
```

**Windows:** [Download Calm Toad for Windows](https://github.com/abrudtkuhl/calmtoad/releases/latest/download/Calm-Toad-Windows.zip). In Downloads, right-click the file, choose **Extract All**, open the new folder, and double-click **Calm Toad**.

### Download it yourself instead

| Computer | Download | What to do |
| --- | --- | --- |
| Mac with an Apple chip | [Calm-Toad-Mac-Apple-Silicon.dmg](https://github.com/abrudtkuhl/calmtoad/releases/latest/download/Calm-Toad-Mac-Apple-Silicon.dmg) | Open the disk image and drag **Calm Toad** onto **Applications**. |
| Mac with an Intel processor | [Calm-Toad-Mac-Intel.dmg](https://github.com/abrudtkuhl/calmtoad/releases/latest/download/Calm-Toad-Mac-Intel.dmg) | Same: open, drag to **Applications**. Not sure which Mac you have? Apple menu → **About This Mac**, or just use the command above. |
| Windows | [Calm-Toad-Windows.zip](https://github.com/abrudtkuhl/calmtoad/releases/latest/download/Calm-Toad-Windows.zip) | Right-click → **Extract All**, then double-click **Calm Toad**. |
| Linux | [Calm-Toad-Linux.tar.gz](https://github.com/abrudtkuhl/calmtoad/releases/latest/download/Calm-Toad-Linux.tar.gz) | Extract and run **Calm Toad**, or use the command above to get a launcher and a `calmtoad` command. Needs Ubuntu 22.04, Debian 12, or newer (glibc 2.35+). |

Each Mac download is also available as a `.zip` with the same name; that is the package the in-app updater uses, and most people do not need it.

The Mac downloads are ad-hoc signed unless the release is built with an Apple Developer ID identity (see [Apple signing and notarization](CONTRIBUTING.md#apple-signing-and-notarization)). If you download the disk image by hand and macOS warns about an unverified developer, the install command above avoids that entirely. Windows releases are Authenticode-signed via SignPath Foundation when signing credentials are configured (see [Code signing policy](#code-signing-policy) and [Windows signing with SignPath](CONTRIBUTING.md#windows-signing-with-signpath)).


### Updates

Calm Toad checks for a new version when it opens and every 24 hours after that.
When one is available, a strip offers the download; nothing installs until you
choose **Restart and install**, so an active crawl is never interrupted.
Downloads are verified against a signed manifest before they are used. If Calm
Toad lives somewhere it cannot write to (or macOS is running it from a temporary
location), it explains that instead of installing.

Versions installed before this updater existed need one manual upgrade. After
that, updates are handled inside the app. You can also choose **Check for
Updates…** from the app menu at any time.

To try it, open Calm Toad, enter `https://pmprompt.com/`, and press **Crawl**.

The **Links** tab has **Pages** and **Link evidence** views. Link evidence keeps every observed anchor occurrence, including repeated destinations, fragments, invalid schemes and links skipped by robots or budgets. Turn on **Check external links and documents** in the crawl options disclosure to check external anchors and document downloads such as PDFs without downloading their contents or crawling further. Checks are bounded and respect robots.txt and per-origin pacing; a restricted or rate-limited response is labeled as such, not guessed as deleted.

**Pages** uses one compact view menu for **URLs**, **Duplicate content**, **Structured data** and **Accessibility**, and its inspector and CSV exports include Open Graph tags (`og:title`, `og:description`, `og:image`) and `<html lang>`. Duplicate content's Same text finds normalized exact groups; Similar shows verified near-pair evidence from a bounded MinHash/LSH search; Not compared explains short, oversized, incomplete or resource-limited pages. Results are comparisons of captured pages only, with no extra requests; “No similar pairs found” never means that no duplicate content exists anywhere.

**Structured data** inventories JSON-LD `script` blocks in the selected capture and shows JSON syntax problems, duplicate-object-key review findings and literal `@type`/`@id` values with JSON Pointer paths. Pages lists every captured URL; Blocks opens individual retained blocks with their raw evidence and block-relative line/column positions. A normal schema.org `@context` is not treated as a failure. Contexts, aliases and value payloads are not expanded, no `src` or remote context is fetched, and the app does not claim schema.org validation or Google rich-result eligibility. Incomplete, limited, cancelled or unavailable inspection stays visible instead of becoming “No JSON-LD blocks found.” Large Pages and Blocks result sets index, search and sort in the background; the view keeps its previous rows and labels a refresh, and derived caches share the same bounded run ledger as the captured evidence.

**Accessibility** is an opt-in Browser-mode audit of the same rendered document used for capture. Turn on **Check accessibility** in the crawl options; HTML mode disables it with **Requires Browser mode** and never audits static HTML as though it were rendered. The app bundles Deque axe-core 4.14.1 with its license and third-party notices, runs the explicit `wcag2a`, `wcag2aa`, `wcag21a`, `wcag21aa` and `wcag22aa` tag profile in an isolated execution world, and never uses a page-owned `window.axe`. Pages lists every captured URL with execution state, retained violation and needs-review counts, maximum known impact and coverage; Rules groups by stable rule ID and outcome, separating unique affected URLs from repeated occurrences. Violations and axe's `incomplete` needs-review results stay distinct, and needs review is never a pass. The declared scope is the main document and supported open shadow roots; frame contents, closed shadow roots, responsive states and interactive journeys are excluded, including same-origin frames. Zero automated violations says exactly that within the declared scope, not WCAG conformance, legal compliance or a score. The audit adds at most ten seconds under the existing 25-second job ceiling and makes no second navigation, CDN or engine download. A failed, timed-out, limited or partial audit remains visible and never erases successful SEO evidence or becomes a clean all-clear. Pages coverage and Rules occurrence evidence have separate CSV exports with frozen run context. Limits are 64 MiB of retained accessibility evidence per run, 20,000 preflight elements, 128 rule groups and 200 occurrences per page, 10,000 occurrences per run, and a 512 KiB projected payload per page; every cap is reported.

**Overview** is the crawl dashboard. It ranks the top three findings by impact — a homepage 5xx comes before title and meta findings — names the actual subtype and says why it matters. **Issues** lists every finding grouped into Fix first, Fix next and Polish, with inline evidence, one-click **Copy** and **Open** URL actions, concrete fix steps, and a pinned **Browse by check** footer, and flags site-wide problems that one template change should fix. Alongside classic SEO checks, **Issues** surfaces zero-API-key AI search readiness (AEO) findings: `robots.txt` rules blocking AI search crawlers (`OAI-SearchBot`, `PerplexityBot`, `Claude-SearchBot`), missing or erroring `/llms.txt`, sitemap `<lastmod>` hygiene (missing or uniform build-date stamps), thin raw HTML (`<40` readable words / JS app shells), missing Open Graph preview tags, and missing `<html lang>`. **Share report** saves it all as one HTML file anyone can open. Coverage lists only what was not reached or not run, **Crawl remaining** resumes a page-limited crawl from unreached URLs without re-fetching already-crawled pages, and **Adjust page limit** sets the next limit without starting a crawl. **All checks** keeps the seven core families visible with Findings, Clean, Partial or Not run, and a nested optional-checks group; **Open URL table** and the **Export** menu stay together.

![Overview of a 40-page crawl capped by the page limit, with title and meta findings and 81 sitemap URLs not reached](assets/overview.png)

![Issues grouped into Fix first, Fix next and Polish, with why a shared title matters, how to fix it and the affected pages](assets/issues.png)

Leave **Use sitemap URLs** on (under **Options**) and Calm Toad also adds URLs from sitemap files to the crawl. It uses the `Sitemap:` declarations in robots.txt; if there are none, it tries `/sitemap.xml` and then `/sitemap_index.xml`. A guessed file that is missing is not reported as a problem, but a declared sitemap that fails is. URLs from a sitemap join the crawl as entry points and share its page limit, so a large sitemap does not quietly crawl forever. Turning **Use sitemap URLs** off still follows page links and respects robots.txt rules.

The **Sitemaps** tab shows the URLs the sitemaps list (including their `<lastmod>` timestamps) and the files that were read. Switch between **URLs** and **Files** above the table. Each URL says whether it was checked, blocked by robots.txt, skipped, or left by the page limit, and checked URLs carry the same response, canonical, and noindex findings as the other tabs. **Findings** narrows either view to rows that need attention.

By default Calm Toad reads the HTML the server sends without running JavaScript. Choose **Browser** in the command bar to render each page in a Chrome or Chromium that is already installed on your computer before auditing it. Browser mode uses a temporary profile of its own, leaves the browser sandbox and certificate checks on, renders at most two pages at a time, and gives each page 15 seconds to load. It never downloads a browser or attaches to your everyday browser profile, and the machine must already have Chrome or Chromium installed. Use **Choose browser…** to select an application; on macOS the picker starts in Applications and accepts the browser’s `.app` directly. The choice is remembered between launches. If the browser cannot start, use **Retry**, **Choose browser…**, or **Use HTML**; raw diagnostics are available under **Details**. HTML remains the default and needs no browser.

Choose **URL list** in the command bar to check an inventory from a CMS, spreadsheet, or QA checklist instead of following links. Paste newline-separated URLs, load a UTF-8 TXT file, or load a CSV with one case-insensitive **URL** column. The preview counts eligible, duplicate, invalid, and out-of-scope rows before any request; **Start** stays disabled until at least one row is eligible. Input is limited to 5 MiB, 50,000 rows, and 8 KiB per URL field. The **Coverage** tab keeps one row per submitted URL with its source row, original value, normalized URL, outcome, reason, HTTP status, final URL, and duplicate-of row. Checked rows open their existing page diagnostics, and the visible filtered table exports with the same CSV escaping as other views. List mode uses the normal HTTP or Browser capture, robots, redirect, throttling, cancellation, extraction, and evidence paths; it never schedules discovered links or sitemaps, and redirect destinations must stay on the seed host and permitted ports.

![URL list coverage with one checked, one failed, and one robots-blocked row](assets/url-list-audits.png)

After a site move, choose **Redirects** to check a CSV with **old_url** and **expected_url** columns. Calm Toad checks the old addresses in your file, follows each redirect, and compares the final destination with the expected one. The preview flags invalid URLs, repeated sources and conflicting destinations before requests begin. Results show the redirect chain, status and any rows that need attention; export keeps every input row in the original order. Redirect destinations can be on another host. This check does not discover or crawl other URLs.

![Redirect map validation with a mismatched destination and its redirect chain](assets/redirect-map.png)

Browser mode applies the same host, robots.txt, page and depth limits, sitemap seeding, and redirect rules as an HTML crawl. It audits the rendered document for titles, descriptions, headings, links, and image alt text. The drawer and CSV also keep the capture provenance: whether the source HTML, the rendered DOM, or both were captured, the browser version, request count, elapsed time, the URL the browser actually observed when it differs from the requested one, and any navigation that was refused or queued for another page. Robots and canonical declarations are labeled with the capture stage that produced them, so a source `noindex` that a script removes stays visible as source evidence while a rule still present after rendering is labeled as rendered.

A render that times out, is blocked, or is cut short is reported as an incomplete capture, not as a clean page: its indexability reads Not assessed or keeps a stronger finding, and its row, drawer, and CSV say what was missing. Browser mode never quietly repeats a failed job as HTML and calls it rendered.

The **Internal** tab answers a narrower question than “is this indexed?”: **what did this crawl observe that may prevent or discourage indexing, and where did the signal come from?** The **INDEXABILITY** column uses one of eight labels: Fetch failed, HTTP error, Redirect, Noindex, Review canonical, Canonical elsewhere, Not assessed, or No indexing block detected. A noindex rule is a hard signal, while a canonical pointing elsewhere, a redirect, or incomplete evidence is an advisory. Not assessed means the HTML check did not apply or could not complete, for example a successful PDF, a 304, or a body cut off at the size limit. A plain successful non-HTML response is context, not an issue: it stays out of Findings and sitemap issue counts, while the drawer, CSV, and Sitemaps row still explain why it was not assessed. No indexing block detected means the supported checks found no noindex directive or canonical issue; Google may still choose a different canonical or leave the URL out of its index.

Select a row to open the page details drawer. It lists every finding and its source, the raw robots meta and `X-Robots-Tag` declarations, each canonical declaration with its resolved target and whether that target was fetched or left unchecked, and the read state. Robots rules are applied only when they are generic or scoped to Googlebot; other agent rules stay visible but are marked as scoped. When more directives or canonicals were present than the evidence cap retains, the drawer, CSV, and Sitemaps evidence say so, and an applicable noindex or nofollow in the omitted tail still decides the label. The Internal **Findings** filter uses the same assessment, so advisories and confirmed issues are included; informational context and clean rows are not.

Use **Export inventory CSV…** from Overview or Internal for one self-contained row per captured URL, or choose **Visible Internal URLs** to use that table's saved search, filter and sort. The export can run during a crawl: it uses a labeled immutable snapshot and prepares the CSV in the background. The inventory includes response, capture, content, indexability, link coverage, snapshot/run context and custom-extraction columns; unknown measurements stay empty rather than becoming zero.

**Custom extraction…** opens up to 20 named CSS-selector rules. Each rule returns normalized **Text** or a literal attribute value, using **First** or **All** matches. Rules are validated, stored locally and frozen into each crawl; **Test on URL** previews one page without crawling further. Browser crawls extract from the rendered DOM and report an unavailable rendered document instead of silently using source HTML.

Structured data's Pages and Blocks views also switch between All, Findings and Incomplete, keep their own search/sort/selection, and export the exact visible snapshot as CSV. Raw JSON stays in the block inspector and is not duplicated into default CSV rows.

Use **Export CSV** above the results to save the active tab or Sitemaps view. The file includes the columns and rows currently shown, so the current search, sort, and All/Findings/Incomplete filter are applied. On Internal, the export adds a **CAPTURE** column plus **REASONS** and **EVIDENCE** so the row label can be traced back to the exact declarations. The Sitemaps URLs export also includes **CAPTURE** after **SOURCE**.

## Workflows and guides

- Find and fix broken links: https://calmtoad.com/guides/find-and-fix-broken-links/
- Validate redirects after a site migration: https://calmtoad.com/guides/validate-redirects-after-a-site-migration/
- Audit an XML sitemap and find orphan pages: https://calmtoad.com/guides/audit-xml-sitemap-and-find-orphan-pages/
- Check AI search readiness: https://calmtoad.com/guides/check-ai-search-readiness/

## Building or improving Calm Toad

Developers: see [CONTRIBUTING.md](CONTRIBUTING.md) for setup, checks, pull requests, and releases.

For automated installs, the downloads are also available through [GitHub Packages](https://github.com/abrudtkuhl/calmtoad/pkgs/container/calmtoad).

### Connect an AI assistant

Calm Toad includes a local [Model Context Protocol (MCP)](https://modelcontextprotocol.io/) server over stdio. Choose **Tools → AI Connections…** and enable AI access once. Select OpenCode, Claude Code, Cursor, VS Code, or another local stdio client, then copy the setup prompt into your assistant. It will add Calm Toad to that client and verify the connection. You can also open **Manual setup** to copy a config snippet.

OpenCode and Claude Code can register Calm Toad from a terminal:

```sh
opencode mcp add calmtoad --global -- "/Applications/Calm Toad.app/Contents/MacOS/calmtoad" --mcp-stdio
claude mcp add --scope user --transport stdio calmtoad -- "/Applications/Calm Toad.app/Contents/MacOS/calmtoad" --mcp-stdio
```

For Linux or Windows, use the path to the installed `calmtoad` executable instead. While Calm Toad is open, a connected assistant can start crawls without a separate approval prompt. Crawls use Calm Toad's current depth and crawl options; stop one from the main **Stop** button. **Disconnect** turns off the local listener and stops an active AI crawl. Calm Toad only accepts authenticated local connections while the app is open. See the client setup docs for [OpenCode](https://opencode.ai/docs/mcp-servers/), [Claude Code](https://code.claude.com/docs/en/mcp), [Cursor](https://cursor.com/docs/mcp), and [VS Code](https://code.visualstudio.com/docs/agent-customization/mcp-servers).

### SEO workflow skills

Calm Toad ships six guides for technical SEO audits, indexability diagnosis, redirect and link QA, on-page SEO, AEO readiness, and fix verification. Try asking your assistant, “Use Calm Toad’s technical SEO audit skill to review `https://example.com` and show the findings with URL evidence.”

Agents can call `get_seo_skill` with no arguments to list the guides, then pass a name such as `technical-seo-audit` to load one. Clients that expose [MCP resources](https://modelcontextprotocol.io/specification/2025-06-18/server/resources) can also read the bundled Markdown at URIs such as `calmtoad://skills/technical-seo-audit/SKILL.md`. The guides are available through the installed executable, even while the app window is closed. Open the app and enable AI access to run crawls or read crawl results.

### Code signing policy

Free code signing provided by [SignPath.io](https://signpath.io/), certificate by [SignPath Foundation](https://signpath.org/).

- **Project roles:** Committer, Reviewer, and Approver: Andy Brudtkuhl (`@abrudtkuhl`).
- **Build provenance:** Signed Windows binaries are built exclusively from this public repository by `.github/workflows/release.yml` on GitHub Actions and require manual approval in SignPath before release publication.
- **Privacy:** Calm Toad runs locally and collects no telemetry, analytics, or crash reports. It only sends network requests to websites you choose to crawl and, when update checks are enabled, to GitHub Releases to check for new versions.

### License and project name

Copyright © 2026 Andy Brudtkuhl. The Calm Toad desktop application and MCP adapter are licensed under [GNU GPL version 3 only](LICENSE). Third-party components keep their own licenses; see [THIRD-PARTY-NOTICES.md](THIRD-PARTY-NOTICES.md). The Calm Toad name and toad logo are reserved project branding; the code license does not grant rights to use them. Forks may use and modify the code under GPL-3.0-only, but should choose their own name and artwork and must not imply that they are the official Calm Toad project.

Release downloads include the license, third-party notices, and a `SOURCE-CODE.txt` link to the exact source revision and build scripts used for that release.
