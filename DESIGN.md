---
name: Calm Toad
description: A near-black crawl ledger for one host, set in hairlines and mono measurements.
colors:
  ground: "#0a0a0a"
  ground-light: "#fafafa"
  ink: "#ededed"
  ink-light: "#111111"
  field: "#0d0d0d"
  field-light: "#ffffff"
  raised: "#121212"
  raised-light: "#f2f2f2"
  control-neutral: "#161616"
  control-neutral-light: "#ececec"
  hairline-weak: "#1f1f1f"
  hairline-weak-light: "#e4e4e4"
  hairline: "#2a2a2a"
  hairline-light: "#d4d4d4"
  hairline-strong: "#3a3a3a"
  hairline-strong-light: "#b8b8b8"
  text-faint: "#8a8a8a"
  text-faint-light: "#6b6b6b"
  signal-green: "#3fb950"
  signal-green-light: "#1a7f37"
  signal-amber: "#d29922"
  signal-amber-light: "#9a6700"
  signal-red: "#f85149"
  signal-red-light: "#cf222e"
typography:
  body:
    fontFamily: "SF Pro Text, -apple-system, BlinkMacSystemFont, sans-serif"
    fontSize: "12.5px"
    fontWeight: 400
    lineHeight: "18px"
  label:
    fontFamily: "SF Mono, ui-monospace, Menlo, monospace"
    fontSize: "10px"
    fontWeight: 500
    lineHeight: "14px"
    letterSpacing: "0.6px"
  data:
    fontFamily: "SF Mono, ui-monospace, Menlo, monospace"
    fontSize: "11.5px"
    fontWeight: 400
    lineHeight: "15.5px"
    letterSpacing: "0px"
  title:
    fontFamily: "SF Mono, ui-monospace, Menlo, monospace"
    fontSize: "13px"
    fontWeight: 500
    lineHeight: "17px"
    letterSpacing: "1.2px"
rounded:
  sm: "2px"
  md: "4px"
  dot: "999px"
spacing:
  xxs: "2px"
  xs: "4px"
  sm: "8px"
  md: "12px"
  lg: "16px"
  gutter: "20px"
  xl: "24px"
  xxl: "28px"
  topbar: "44px"
  command: "40px"
  table-row: "30px"
  table-header: "32px"
  footer: "30px"
components:
  command-bar:
    backgroundColor: "{colors.field}"
    textColor: "{colors.ink}"
    rounded: "{rounded.md}"
    height: "40px"
  crawl-primary:
    backgroundColor: "{colors.ink}"
    textColor: "{colors.ground}"
    rounded: "{rounded.md}"
    height: "40px"
  crawl-stop:
    backgroundColor: "{colors.field}"
    textColor: "{colors.signal-red}"
    rounded: "{rounded.md}"
    height: "40px"
  tab-active:
    backgroundColor: "{colors.control-neutral}"
    textColor: "{colors.ink}"
    rounded: "{rounded.sm}"
  table-row:
    backgroundColor: "{colors.ground}"
    textColor: "{colors.ink}"
---

# Design System: Calm Toad

## How to use this file

Read this file and `PRODUCT.md` before changing any UI. `PRODUCT.md` says who the app is for and what it will not do; this file says how it looks and behaves.

1. Start from the rules below, not from a screenshot of another tool. If a change needs a card, a tile, a fill or a second accent, it is probably the wrong change.
2. Render the affected scenes offline (`cargo run -- --scene <name> --snap shots/<name>.png --size 1180x740 --theme dark`, see `CONTRIBUTING.md`) in both themes and at 880x560 and 1180x740, and look at them before calling the work done.
3. Run `cargo fmt --check`, `cargo clippy --all-targets -- -D warnings` and `cargo test`. UI behavior (tab switches, links into Issues, disabled states) has runtime tests; add one for any new interaction.
4. Update this file in the same pull request when a rule or component changes.

### Design rules checklist

Check each of these before shipping UI:

- No cards, KPI tiles, shadows, gradients or raised surfaces. Group with a 1px hairline and spacing.
- Two voices: sans for anything the crawled page says (URLs, titles, descriptions); mono for anything the tool measures or names (counts, labels, status codes, tab names).
- Color is status only: green, amber and red. Healthy rows stay quiet. The only filled control is CRAWL (STOP while crawling).
- One 20px gutter, 30px rows, 32px headers. Overview is one readable column.
- Missing values show a faint em dash, never an invented zero.
- No em dashes in user-facing copy, and no keyboard tips on Overview.
- Placeholder text hides when the input is focused.
- Every finding says what is wrong, why it matters and how to fix it. Counts always link to the thing they count.
- Desktop scope: export (CSV, HTML report) yes; save/reopen or crawl history no. Those belong to the future cloud product.

## Overview

**Creative North Star: "The Crawl Ledger"**

The app should feel like a crawl written directly onto the window: a dark sheet ruled by hairlines, with the measurements set in mono and the site's own words set in sans. There are no cards, no panels, and no decoration competing with the rows. The page is the instrument. Every element sits on one grid, separated by a single-pixel rule, so the eye moves from URL to status to issue without re-learning the surface on each tab.

The world is near-black in dark mode and off-white in light mode, both derived from the same seed. That keeps the window native to macOS while preserving one identity: ink on ground, with the same hairline rhythm either way. Type does the explaining. Mono marks anything the tool measures or names — labels, tab names, counts, status codes, the footer state. Sans is reserved for the site's content — URLs, titles, meta descriptions, H1s, canonicals — so the crawled page never sounds like the interface.

The only filled area on a resting screen is the CRAWL button. Color otherwise appears as a functional signal: a green dot when the crawl is healthy, amber for redirects and soft warnings, red for failures and broken pages. The restraint is the point. A user should trust the screen immediately and spend their attention on the crawl, not the chrome.

**Key Characteristics:**
- Hairline-separated regions instead of cards or shadows.
- One full-bleed table aligned to a single 20px gutter.
- Mono for instrument data; sans for page content.
- One white primary action; every other control is a flat ghost with a 1px ring.
- Status color only where it carries meaning; healthy rows stay quiet.
- No logo or wordmark in the header; the tabs are the first thing at the left gutter.

## Colors

A two-ground system: carbon black or warm off-white, with a narrow neutral ladder and three functional signals. Nothing is tinted for decoration.

### Primary
- **Carbon Ground** (`#0a0a0a`): The dark-mode page. Also the fill behind the detail strip and the area outside the table.
- **Paper Ground** (`#fafafa`): The light-mode page. The same system inverted, not a second theme.
- **Bone Ink** (`#ededed`): Dark-mode text, the CRAWL button fill, and the brand square. The brightest thing on a dark screen is the action, not a heading.
- **Carbon Ink** (`#111111`): Light-mode text and the light-mode CRAWL fill.

### Secondary
- **Signal Green** (`#3fb950` / `#1a7f37`): A completed crawl, a healthy status dot, a finished footer. Never used for non-state decoration.
- **Signal Amber** (`#d29922` / `#9a6700`): Redirects, soft audit issues, and the crawling state.
- **Signal Red** (`#f85149` / `#cf222e`): 4xx/5xx responses, fetch errors, and hard audit failures.

### Neutral
- **Field** (`#0d0d0d` / `#ffffff`): The command bar and text inputs. One step above the page, never a card.
- **Raised** (`#121212` / `#f2f2f2`): The selected table row wash and the active tab ground.
- **Control Neutral** (`#161616` / `#ececec`): The active tab's button fill.
- **Hairline Weak** (`#1f1f1f` / `#e4e4e4`): Row rules, the top-bar rule, the footer rule, and vertical column dividers.
- **Hairline** (`#2a2a2a` / `#d4d4d4`): The command-bar outline and the neutral button ring.
- **Hairline Strong** (`#3a3a3a` / `#b8b8b8`): Focus rings and the command bar's focus-within outline.
- **Faint Ink** (`#8a8a8a` / `#6b6b6b`): Placeholders and em dashes. Still readable, never a whisper.
- **Muted Ink** (derived, ≥4.5:1): Secondary copy, inactive tabs, table headers, and footer text. Derived by the kit rather than fixed, so it stays legible on both grounds.

### Named Rules
**The One White Action Rule.** Only the primary crawl action is filled. If two elements are filled at rest, one of them is wrong.

**The Signal Only Rule.** Color is a factual status, never emphasis. A 200 stays muted; only a redirect, a failure, or a soft issue earns a dot or a colored word.

## Typography

**Display Font:** none — this is an instrument, not an editorial surface
**Body Font:** SF Pro Text (system sans fallback)
**Label/Mono Font:** SF Mono (system monospace fallback)

**Character:** Two voices, strictly divided. Mono reports what the tool measured or named; sans shows what the site actually says. The split is the hierarchy, so the interface never needs display type or oversized headings.

### Hierarchy
- **Body** (400, 12.5px/18): URLs, page titles, meta descriptions, H1s, canonicals, and empty-state copy. This is the content the user came to read.
- **Data** (400, 11.5px/15.5, tabular numerals): Status codes, counts, word totals, lengths, and the detail-strip URL.
- **Label** (500, 10px/14, 0.6px tracking, uppercase): Tab names, column headers, section titles, field labels, and the footer's right-hand note.
- **Title** (500, 13px/17, 1.2px tracking, uppercase): Empty-state titles only. The screen has no marketing headline.
- **Brand** (500, 12px, 3px tracking, uppercase): The wordmark only.

### Overview dashboard scale
The Overview is the one dashboard surface, so it gets one fixed, slightly stronger scale. It is not a fluid scale and no other view may add sizes.
- **Site title** (600, 23px/29): the host only.
- **Section** (600, 13.5px/19): Review, Coverage and All checks.
- **Finding** (500, 13px/18): a ranked finding or coverage label.
- **Body** (400, 12.5px/18): why a finding matters and empty-state copy.
- **Meta / mono** (400, 11.5px/16, tabular): counts, denominators, statuses, URLs and reasons.

### Named Rules
**The Two-Voice Rule.** If it is a measurement or an instrument label, it is mono. If it is a word from the crawled page, it is sans. Do not set a URL in mono for style, and do not set a count in sans for warmth.

**The Quiet Scale Rule.** Table views stay inside 10–13px. The Overview uses only its fixed dashboard scale above. Hierarchy elsewhere comes from case, tracking, color, and spacing, not from size jumps.

## Layout

The window is one column, top to bottom, with no outer container and no page margin beyond a 20px gutter.

1. **Top bar** — 44px: the existing small toad mark and five tabs, after the platform titlebar inset. Tabs carry bare uppercase labels with no numeric suffix; counts belong to Overview and each view's summary. Crawl and update status stay in the footer or update strip rather than competing with the tabs. AI connections live under **Tools → AI Connections…**, not beside the tabs.
2. **Native menus** — File contains New Site Crawl, New URL List Crawl, and Export Current View; Edit contains search, URL focus, and details actions; Tools contains AI Connections; Help contains the site, GitHub, and update links.
3. **AI Connections** — a one-time opt-in remembered between launches, with client choices and a copyable setup prompt as the primary action. Manual client config stays collapsed by default. A connected assistant can start a crawl without a per-crawl prompt; the main crawl control remains the way to stop it.
4. **Progress line** — 2px, only while crawling: a hairline track with an ink fill for pages found against the cap.
5. **Command bar** — 12px above and 8px below a 40px strip: mode picker, URL, **Options** and CRAWL/STOP (URL-list mode keeps Pages and HTML/Browser inline since it has no site Options panel). **Options** is a ghost button with a mono summary of the hidden settings ("40 pages · HTML"); it opens a compact panel with Pages, Depth, HTML/Browser, **Use sitemap URLs**, **Check external links and documents**, **Check accessibility** and **Custom extraction…**, so optional work never becomes a second toolbar or a permanent strip. After a site crawl finishes cleanly, the command bar collapses into a quiet 36px summary strip (crawled URL, mono settings summary, **Edit** and **Re-crawl**) and expands back on click, **Edit**, **Adjust page limit**, validation error or `Cmd/Ctrl+L`. An invalid page limit or depth tints the summary red and opens the panel. In Browser mode a quiet line names the detected browser and offers **Choose browser…**. Paths and diagnostics stay behind **Details**; an unavailable browser keeps Crawl disabled but never blocks retained results. Settings remain disabled during a crawl.
6. **Results toolbar** — 40px, on table views: one visible-versus-total count with findings and incomplete checks, a compact search field, All/Findings/Incomplete filters, **Run** details, Export, Copy visible URLs and the details toggle. Overview is not a table and has no search, sort or copy toolbar. Do not repeat the active tab as a second heading. Sitemaps adds compact URLs/Files controls; the full sitemap coverage breakdown and filter basis are available on hover, and Partial stays visible. Search and filter state is stored per tab and per Sitemaps view.
7. **Results** — grows to fill the window: a full-bleed table and optional 320px details drawer. Both page and sitemap details have a bounded scroll region.
8. **Status footer** — 30px: the crawl outcome and elapsed time, update status and version. Preserve the actual stopped/limit/error reason; truncate long text with the complete message available on hover. Do not replace coverage information with a generic completion message.

Tables never sit inside a padded card. Header and cell text begin on the same 20px gutter as the section header, so every region shares one left edge. Columns use flex for content and fixed widths for counts and statuses; numeric columns are right-aligned. Row height is 30px, header height 32px. At 880×560 the layout holds: results and details scroll independently rather than reflowing into cards.

Overview is the one exception to the full-bleed table: it is a single fluid readable column (up to 1240px) aligned to the same 20px gutter. It scrolls as one composition; it never becomes cards, split panes or a grid of KPI tiles.

### Named Rules
**The Nameless Header Rule.** The header begins with the first tab after the traffic-light inset. No logo, wordmark, or product name sits in the window, so the name can change without touching the layout.

**The Full-Bleed Rule.** Tables touch the window edge. The 20px gutter aligns the first and last cell; it does not become container padding.

**The One Column Rule.** No sidebars, no split panes, no floating panels. The crawl is one vertical reading order.

## Elevation & Depth

There are no shadows and no raised surfaces. Depth is expressed with three tools only: a one-step tonal lift for fields, selected rows, and the active tab; 1px hairlines that separate regions; and spacing that groups. The kit's neutral button "shadow" is a 1px spread ring used as an outline, not as elevation. The primary button's elevation is cleared, so it is perfectly flat.

**The Flat-By-Default Rule.** If a surface appears to float, remove the shadow. Reach for a hairline or a tonal step first.

## Shapes

Corners are nearly square. Fields, the command bar, and the primary action use a 4px radius; tabs use 2px. Status dots are perfect circles at 5px. The only silhouettes that recur are the rectangle and the hairline. There are no pills, no capsules, and no decorative geometry.

There is no logo, wordmark, or monogram. The first element in the header is the Overview tab, aligned to the gutter.

**The Near-Square Rule.** Radii stay at 4px or below. If a shape needs to feel softer, it is probably too large for this system.

## Components

### Buttons
- **Shape:** 4px radius for the command action; 2px for tabs. No pill buttons.
- **Primary — CRAWL:** bone ink fill on carbon ground (inverted in light), ground-colored mono label at 10.5px with 1.2px tracking, 40px tall. It is the only filled control on a resting screen.
- **Crawling — STOP:** the same geometry, but a field ground with signal red text and a hairline ring. The action changes role, not size.
- **Active tab:** a neutral fill one step above the page, ink label.
- **Idle tab:** transparent ground, muted label, no ring until hover.
- **Hover / Focus:** a 1px ring in hairline or hairline strong. No glow, no lift, no scale.

### Rendering Picker
A two-segment HTML/Browser control inside the command strip (matching the Site/URL list mode picker on the left), fitted to its labels rather than filling the bar. The selected segment is a crisp field-tone surface inside a subtle hairline track; the other is transparent muted ink. It sits between Pages and Options and carries the accessible name "Page rendering". It is visible in both modes, so HTML stays the obvious default and Browser is one click away. While a crawl runs it is disabled, because the run's capture mode was fixed when Crawl was pressed.

### Browser Setup Strip
Only in Browser mode, directly under the command bar: a small neutral dot, a readable short browser name and **Retry**, **Use HTML**, **Choose browser…**, **Details** as appropriate. No LOCAL BROWSER label or permanently displayed filesystem path. The chosen application path, version and raw diagnostics stay behind **Details** with copy access. Checking says “Finding a browser…”. Unavailable gives a short truthful summary, including when the controlled launch failed after discovery; the disabled Crawl action and one-click HTML recovery remain available, while retained results stay inspectable and exportable. There is no install wizard or repeated disclaimer.
### Chips
Not used. Status is a dot plus a mono code, not a badge.

### Cards / Containers
Not used. The command bar is the only enclosed rectangle, and it is a control group, not a card. The detail strip is separated by a top hairline and no background fill.

### Inputs / Fields
- **Style:** transparent within the 40px command strip, 12.5px sans for the URL and 11.5px mono for the numeric limits. The group carries the 1px hairline and 4px radius.
- **Focus:** a 1px ring on the whole command bar (focus-within), not a glow on the individual field.
- **Disabled:** the text dims to muted while preparing, crawling or stopping; the strip keeps its geometry.
- **Validation:** URL, Pages and Depth are validated together by the shared start action, including keyboard submit. Invalid values mark the field, show one concise line beneath the strip and keep the previous results; the first invalid field takes focus. Intermediate text is allowed while editing.
- **Placeholder:** faint ink at reading contrast, never lighter than necessary.

### Navigation
Five tabs in one row: Overview, Issues, Internal, Links, and Sitemaps. The per-check tables (Titles, Meta, H1, Response, Canonical, Images) are reached from Issues and Overview; while one is open, Issues keeps the neutral fill and a quiet **All issues ▸ Page titles** breadcrumb sits above the results toolbar. Each is a ghost button containing only an uppercase mono label; the old numeric suffixes mixed crawled URLs, findings and listed URLs under one unexplained style. The active tab alone gets a 2px-radius neutral fill. Tabs never wrap; at narrow widths the row compresses rather than becoming a menu. Tab labels are authored in normal case and uppercased visually.

### Link evidence

Links keeps its existing Pages table and adds a compact **Pages / Link evidence** switch in the results toolbar. Link evidence is a flat occurrence table: source, destination, anchor, HTTP and state, with the same All/Findings/Incomplete filter, search, sort, bounded rows, CSV export and copy behavior as other tables. Its inspector shows stage, raw href, fragment, truncation, check reason, redirect chain and source/destination actions; long values stay copyable. The counts are occurrence counts, not unique destinations. A URL bounded for evidence is labeled and never presented as a request that happened.

### Inventory

Overview and Internal expose a compact **Export inventory…** action. A temporary scope row offers **All captured URLs** (default) or **Visible Internal URLs**, then a notice says the immutable snapshot is being prepared and the native save dialog follows when it is ready. The export may run during a crawl; its snapshot column says **in-progress** and records the capture time. The inventory is one repeated-context row per captured URL; it is not a second table or a permanent export toolbar.

### Duplicate content

Internal uses one compact view menu for **URLs**, **Duplicate content**, **Structured data** and **Accessibility** in the results toolbar; it is not a new top-level tab. Duplicate content has **Same text / Similar / Not compared** controls with counts, a short coverage/status summary, its own search, sort, selection and export. Same-text rows show a representative URL, matching URL count, selected-text length and capture stage; select a row to inspect the hash, scope and a bounded member list with pagination and page actions. Similar rows show two URLs, verified overlap and exact-member counts; the inspector shows stage, scope, token counts, side-by-side excerpts, expandable exact memberships and the approximate-candidate caveat. Not compared explains the URL-specific eligibility or limit reason. The table stays full-bleed and 30px rows at 880px; long URLs truncate but copy/open retain the full value.

### Structured data

Internal's view menu opens Structured data with **Pages** and **Blocks** views. Pages is one row per captured URL: observed block count, literal type count, syntax state and inspection coverage; unknown counts are an em dash, never an invented zero. Blocks is one row per retained JSON-LD block: URL, ordinal, syntax, type and duplicate-key counts, and inspection coverage; root shape stays in the inspector and CSV so the six columns fit at 880px. Both views keep their own search, All/Findings/Incomplete filter, sort, selection and CSV export. Search covers URL, literal type or `@id`, JSON Pointer path, diagnostic text and script ID; it never concatenates raw JSON. The inspector shows capture provenance, block-relative syntax line/byte-column, literal values with paths, duplicate-key paths, limitations, a bounded monospace raw viewer, and copy actions for the page URL and retained JSON. Context aliases, remote contexts and value payloads are stated as not evaluated; a routine schema.org context is not a warning. The section uses the 30px ledger rows and remains usable at 880px; long block/type/diagnostic lists are windowed rather than mounted cumulatively. Above a small fixture size, indexing, search and sort run on a worker; the header says “refreshing…” while it runs, the previous rows remain until the new result is applied, and export waits for the visible snapshot. A reservation failure labels the view “index limited” and the tooltip/CSV carry the reason.

### Accessibility

**Check accessibility** is an off-by-default crawl option available only with **Browser** capture; in HTML mode it is disabled with the short reason **Requires Browser mode**. The audit runs after the rendered DOM is settled and captured, before the page is closed, and uses the locally bundled axe-core 4.14.1 in a named isolated execution world. The page's own `window.axe` is never called, and no CDN, script element, iframe content, CSS preload or second navigation is added. The permanent scope line names the main document and supported open shadow roots while stating that frame contents and closed shadow roots are excluded.

Internal's menu opens Accessibility with **Pages** and **Rules**. Pages is one row per captured URL: execution state, retained violations, needs review, maximum known impact and coverage. Rules is one row per rule/result-kind group with title, impact, unique affected URLs and retained occurrences; needs review is visually distinct from a confirmed violation and is never a pass. Both keep independent search, All/Findings/Incomplete filter, sort, selection and export. Search is field-wise across URL, state, rule, title, impact, selector, bounded HTML, failure summary and coverage text. The inspector shows engine/profile/viewport, execution and identity facts, outcome and coverage counts, every retained rule group, and for a rule the affected pages plus bounded occurrence evidence with structured selectors. A page action returns to Pages with that URL selected. Both fit the 880px minimum window with the same 30px ledger rows; grouping/filtering runs on a worker and the header says “refreshing…” until the new result is applied.

**Pages coverage** and **Rules occurrences** are separate CSV actions over the exact visible order. Coverage includes URLs with no retained node and explicit unavailable/limited states; Rules expands each visible group into occurrence rows and preserves nested target arrays. Repeated context, JSON selector escaping and CSV escaping are reserved conservatively, and the export lease stays with the worker, save dialog and writer. The 64 MiB accessibility ledger is separate from structured data and exports; every preflight, rule, node, payload or run cap is reported rather than silently reducing the claim.

### Custom extraction

**Custom extraction…** opens a compact scrolling rule editor under the command bar: name, selector, Text/Attribute and First/All, with an attribute field when needed, errors beside the rule, and a one-page **Test on URL** preview with Stop. It is a disclosure, not a new tab or modal. Once a crawl starts, an idle editor collapses and its drafts remain for the next run. A completed preview names the mode actually captured and the rule definitions actually used; editing drafts afterward marks the old preview stale rather than changing its labels. The Internal inspector shows a **Custom extraction** disclosure with retained rule values, stage and state. Values are monospaced measurements only where numeric; extracted page text remains sans.

### Overview

The default view is the crawl dashboard, not a URL table. One 820px readable column sits on the 20px gutter. The host is the one large title with one mono facts line below it (captured page count, actual capture mode and elapsed time); the action row (**See all N issues**, **Share report**, **Copy summary**, **Open URL table** and **Export**) sits right-aligned beside the host/facts header. When an HTML crawl detects a client-rendered JavaScript app shell, a hairline notice offers one-click **Re-crawl in Browser**. When re-crawling the same host in the same session, an ephemeral in-memory **Since last crawl** delta line reports fixed, remaining and new issues without saving history to disk. The seed URL, page cap and terminal warning are not repeated in the body; the footer keeps the run outcome. No inline keyboard tip appears in the composition; Cmd/Ctrl+F remains a menu shortcut that moves to Internal search.

Before a first crawl the URL field is empty with a hint ("Enter a website, like yoursite.com") that disappears when the field is focused, and the body is a welcome: the title **Check a website**, one muted sentence, three numbered steps in a row (enter a website, press Crawl, fix what matters first; faint mono numerals, medium sans titles, muted detail), a hairline, a two-column list of what gets checked, and a faint trust line (runs on this computer, stays on the site, follows robots.txt, options live under Options). It carries no keyboard tip.

After a crawl, one 14.5px sans verdict sentence sits under the header row and answers "how is this site doing?" from the cached review; it names site-wide findings and an incomplete crawl and never claims an all-clear. Directly under the verdict sits a hairline-ruled triage strip with tabular mono counts separated by vertical hairlines (**Fix first**, **Fix next**, **Polish**, and **Unreached** / **Coverage gaps** / **Checks clean**), each opening its tier in Issues, the active coverage gap, or **All checks**. While a crawl runs, a live panel sits under the facts line and adds only what the facts line and the 2px progress line do not: **Crawling**, a mono "17 remaining under the 40-page limit · 7.4 pages/s" (or "3 of 6 submitted rows finished" for a URL list), the page just checked in faint sans, and a ghost "5 issues so far · See them" link. Review, Coverage and All checks wait until the first page lands.

**Start here** (formerly Review) is the focal section. It uses the Issues display order (groups, then site-wide first), separates items with hairlines, marks blocking or template-wide rows with inline **FIX FIRST** / **SITE-WIDE** micro-labels, pairs each count with a 48×3px tier-colored meter, and adds a **NEXT** or **TEMPLATE** step line plus a sample URL ("+N more") under each item's why; a ghost "+N more · X fix next · Y polish" opens Issues. It ranks up to three findings with deterministic priority: homepage 4xx/5xx/fetch first, then other server/fetch/client failures, sitemap file errors, indexing blocks and accessibility violations; title and meta-description findings and lower-confidence advisories fill the remaining slots. Ties break by affected count, then kind, then title, never by page order. Each item names the actual subtype, says why it matters, and gives a truthful affected count with its eligible population (“11 of 40 pages”) or a count and unit when no denominator exists. Clicking the item opens its guided entry in Issues. With no confirmed finding, Review says so and still points to coverage when a check did not finish; it never claims an all-clear the crawl did not earn.

**Coverage** is separate and lists what was not reached or not run, and why: sitemap URLs not reached (page limit or stopped), blocked and skipped sitemap URLs, checked sitemap URLs with incomplete evidence, pages whose capture or read did not finish, partial sitemap discovery, unfinished or bounded content comparison, and link destinations left unchecked. Observed findings — sitemap file errors, link findings, structured-data findings, accessibility violations and duplicate-content pairs — stay in Review or All checks; they are not coverage gaps. A page-limit gap offers **Adjust page limit**, which sets the Pages field to cover the known gap and focuses it without starting a crawl. A completed run with no gaps collapses to one quiet **Coverage complete** line with a green dot stating that all captured pages finished checks for this crawl only.

**All checks** is a compact disclosure, open by default once the first page lands, with a `CHECK / TOP FINDING / PAGES / STATUS` column header and the seven core families: response and fetch, indexing and canonical, titles, meta descriptions, H1, image alt, and broken links. Every family is shown even at zero, with Findings, Clean, Partial or Not run, an affected/eligible count, a 64×3px meter of the affected share (signal-colored fill on a hairline track; red for blocking findings, amber for soft warnings; no track when nothing is affected) and the dominant subtype; the collapsed header still summarizes the counts. **Optional checks** is a nested disclosure that preserves sitemap URLs and files, JSON-LD, accessibility, same-text and similar content, and link checks, including their not-run and partial states. Counts are per check and may overlap; they are never summed into a unique-page claim.

### Issues

Two panes under the command bar, divided by a vertical hairline. The left list is 360px and scrolls: a mono summary ("11 issues · 1 site-wide") with an outline **Share report** button, then micro-label group headers **FIX FIRST**, **FIX NEXT** and **POLISH** with counts. Each row is a ghost button with a 5px signal dot (red, amber, or faint for Polish), the finding title in medium sans, a faint **SITE-WIDE** micro-label when it applies, and a compact mono count ("30/31"). The selected row takes the neutral fill. The right pane is a readable column up to 720px: the group micro-label with its dot alongside **Copy ticket** and **Copy agent prompt** actions, the finding in the 13.5px section title style, the full count in mono, then hairline-separated sections: an optional **Probably one template** or **Likely one route template** callout (no fill or box; the app has no raised surfaces), **Why it matters**, **How to fix** (numbered steps with faint mono numerals) and **Affected pages** with a neutral **Open in table** button and sans URL rows showing inline offending evidence that open their table row on click. "Show more" adds 25 URLs at a time. Under the list, a **BROWSE BY CHECK** micro-label leads to small ghost buttons for the six per-check tables, so a table with no finding is still one click away; the same buttons sit at the right of the breadcrumb row.

Overview caches all of this in the existing throttled count refresh; it never rescans pages per frame. With no run it invites a URL and Crawl.

Sitemaps carries URLs and Files views in the section header rather than as extra tabs. The URLs view lists each address, its state, status, source file, and issue; the Files view lists each document, its origin (robots.txt, index, or guessed), state, status, URL count, and issue. Both use the same table geometry, sorting, selection, per-view search and All/Findings/Incomplete filter, and CSV export as the other tabs.

Internal uses an **INDEXABILITY** column instead of a yes/no answer. The primary label is one of Fetch failed, HTTP error, Redirect, Noindex, Review canonical, Canonical elsewhere, Not assessed, or No indexing block detected. The full reasons and raw evidence live in the drawer and the Internal CSV; the row keeps only the label so the address stays readable at 880px. The Internal CSV adds **CAPTURE** after **INDEXABILITY**, and the Sitemaps URLs CSV adds **CAPTURE** after **SOURCE**, using the drawer's state wording and appending the renderer's stop reason when a Browser capture is incomplete.

### Table
- **Header:** 32px tall, 10px mono uppercase labels in muted ink, sortable with an arrow on the active column.
- **Rows:** 30px, no zebra striping, a hairline rule between rows only. The selected row uses an 8% ink wash in dark mode and 6% in light.
- **Cells:** sans for content, mono and right-aligned for status codes and counts. Long URLs and titles truncate with an ellipsis rather than wrapping.
- **Default order:** Internal sorts by indexability severity, with fetch failures, HTTP errors, and noindex first. Other tabs sort rows with findings first, incomplete checks next, and clean rows last; sortable headers let users choose a different order.
- **Issues:** empty issues read "OK" in muted ink; hard failures are red; soft issues are amber. Findings may include a confirmed noindex, error or broken link even when the same row is also incomplete; completed content checks remain withheld. A non-auditable page shows a faint em dash, because a 404 has no title to judge. Indexability follows the same three-level signal: Fetch failed, HTTP error, and Noindex are red; Redirect, Review canonical, and Canonical elsewhere are amber; Not assessed is muted; No indexing block detected is green. Missing canonicals and other informational absences stay amber or muted, never red. A successful non-HTML response is informational context: it reads Not assessed in muted ink and does not join Findings or sitemap issue counts.

### Contextual Inspector
The 320px inspector starts hidden and opens when a visible result is selected or the details control is pressed. Its fixed header names the active view, with Previous/Next visible-result controls, a close control, and copy/open actions for the selected URL. The scrollable body leads with the selected tab's finding, not generic indexability:

- Internal leads with the evidence-backed assessment and its primary reason, keeping staged evidence and capture provenance in disclosures.
- Titles and Meta show the full value, measured character count, the existing Duplicate/Too long/Too short result, and clickable duplicate peers. The length ranges are named as this tool's heuristic.
- H1 lists every captured H1 in order and duplicate peers; a Multiple finding is never reduced to the joined row text.
- Response shows the actual status or error, redirect destination and known chain, with fetched targets inspectable and unchecked targets openable/copyable.
- Canonical shows the assessed declaration, staged changes, and the target's observed status when fetched.
- Images shows observed counts only when the capture completed; element-level image data is explicitly left for a future data change.
- Links lists observed incoming sources, outgoing targets and broken targets/statuses, bounded with totals and labeled as crawl-observed rather than a site-wide backlink map.
- Sitemaps keeps state/reason and next actions first: inspect the fetched page, inspect the source sitemap, or open/copy the target.

Related in-dataset URLs are selected in the table and update the inspector without a network request; if the active search or filter would hide one, the inspector clears only the conflicting state and says so. Previous/Next follow the same visible order as the table and CSV. Long H1, duplicate and inbound/outbound relation lists mount only one 25-row window at a time, with Previous/Show next controls and a visible Showing X–Y of N label; every retained item remains reachable without cumulative mounting. Outgoing targets keep broken destinations first, and full-value copy actions remain available. Each new selection starts at the top of the inspector. Full values and evidence have copy actions; a disclosure collapsed with the triangle can also be closed with Escape, but Escape never stops a crawl. Ordinary page fields follow below one hairline, with an em dash for unknown counts rather than an invented zero. Sitemaps keeps its state, source, response, evidence and target fields in a separate bounded scroll region.
Completed-run reporting reads the saved run snapshot, not the next-run controls: changing Sitemaps, URL or limits, or rejecting a next-run start, never rewrites the coverage, settings, units or terminal reason of the results already shown.

**The Honest Capture Rule.** A browser capture that did not finish never reads as a clean page. Its capture state, missing document, and reason stay visible in the drawer, row label, sitemap entry, and CSV, and a timed-out or blocked render is Not assessed rather than “No indexing block detected”. A source restriction removed by script remains visible as source evidence; a rule still present after rendering is labeled rendered. A required script that fails to load also makes the capture incomplete: the shell may be valid HTML while the content that script would have hydrated is missing.

### Status Footer
30px tall with a hairline above. The 5px status dot and 10.5px mono message stay quiet. The actual crawl outcome, including a stop or page-limit reason, remains beside elapsed time. Long messages truncate with full hover help. Update status and the installed version sit at the right; neither is repeated in the tab bar.
### Empty State
Centered in the results area. A 13px uppercase mono title ("Crawl a site", "Preparing", "Fetching pages", "Couldn't crawl", "Blocked", "Page limit", "Stopped", "No matches", "No findings in this view") over one line of 12.5px sans copy. Filtered-empty states offer Clear search and Show all. No illustration, no oversized icon. Zero findings is described as this view's result, not proof that the site is clean.

### Progress
A 2px full-width track in hairline weak with an ink fill for pages found against the cap. It appears only while preparing, crawling or stopping and disappears without animation when the crawl ends.

### Keyboard
`Cmd/Ctrl+F` focuses the results search (from Overview it opens Internal search), `Cmd/Ctrl+L` focuses the site URL, and Escape closes the inspector, run details or an open evidence disclosure. `Cmd/Ctrl+F` and `Cmd/Ctrl+L` are menu equivalents marked keys-first so typing and text editing keep their normal behavior. Table arrow keys move the visible selection and the inspector follows it.

## Do's and Don'ts

### Do:
- **Do** align every region to the same 20px gutter.
- **Do** use mono for anything the tool counts, names, or measures, and sans for anything the crawled page says.
- **Do** let healthy rows stay muted; reserve green, amber, and red for state that changes a decision.
- **Do** express grouping with a 1px hairline and spacing before considering a fill.
- **Do** keep one filled action on screen: CRAWL at rest, STOP while crawling. An open disclosure may take the active-tab neutral wash as a state, not a second action.
- **Do** keep row and header heights fixed at 30px and 32px so the table reads as a ledger.
- **Do** keep Overview to one readable column with Review as the focal section; use spacing and a single hairline-bounded composition before any fill.
- **Do** use the fixed Overview dashboard scale for its title, sections, findings and metadata; table views keep the quiet 10–13px scale.
- **Do** use an em dash in faint ink for missing values instead of inventing a zero or a blank cell.
- **Do** derive the light theme from the same seed so the window follows macOS without becoming a different product.

### Don't:
- **Don't** add cards, shadows, glows, gradients, or floating panels.
- **Don't** use a display face, an oversized heading, or a fluid type scale. Only the fixed Overview site title may exceed the quiet table scale.
- **Don't** turn Overview into a grid of KPI tiles or add decorative scores.
- **Don't** repeat the host, page cap or terminal warning in the Overview body; the footer owns the run outcome.
- **Don't** use pills, large radii, or rounded containers.
- **Don't** fill a second button, tint a whole row for status, or use green/amber/red as decoration.
- **Don't** wrap a table in padding or center it inside a max-width container.
- **Don't** set URLs or page content in mono just to look technical.
- **Don't** add icons, illustrations, empty-state art, or a wordmark. The header is nameless while the product name is provisional.
- **Don't** animate page-load sequences or add motion that does not report state.

## Decisions and why

A short log so future work does not re-litigate settled choices.

- **Overview is a hairline-ruled triage strip, not tiles.** Fix first, Fix next and Polish are tabular mono counts separated by vertical hairlines, each opening its tier in Issues. Tiles read as a marketing dashboard and break the one-column ledger.
- **Issues are tiered and guided.** Severity ordering, a plain-language reason and numbered fix steps answer the main complaint against incumbent crawlers: a wall of data with no priority. Site-wide findings are collapsed into one entry instead of one row per page.
- **The rendering mode is a segmented control in the command bar.** HTML is the obvious default and Browser is one click away, so the choice is visible without opening Options. It is disabled during a run because capture mode is fixed when Crawl starts.
- **The first-run empty state teaches one action.** A single input and a Crawl button, with the placeholder clearing on focus, rather than a feature tour.
- **A shareable single-file HTML report, plus CSV.** Sharing results does not need saved crawls.
- **No save, reopen or history on desktop.** Persistence and collaboration are reserved for the paid cloud product; do not add them here.
- **Structured data that does not apply is not a failure.** Pages with no JSON-LD where none is expected report as not applicable, so the score does not punish normal sites.
