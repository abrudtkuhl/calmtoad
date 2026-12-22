# Contributing

Thanks for helping improve Calm Toad. Keep changes focused and describe the user-visible effect in your pull request.

## Development setup

Install a stable Rust toolchain that supports edition 2024. On Linux, install `libxkbcommon-dev` before building.

```sh
cargo run
```

To crawl a public site from the terminal and print the first ten results:

```sh
cargo run --release --example crawl -- https://pmprompt.com/
```

## Checks

Run these before opening a pull request:

```sh
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test
```

Run the performance gate locally when changing crawl, parsing, or audit performance:

```sh
scripts/perf-gate.sh
```

The benchmark uses a synthetic site and does not make network requests. CI runs formatting, Clippy, and tests on Ubuntu, macOS, and Windows. Benchmarks run locally and do not block CI or releases.

Browser mode has a real-browser integration suite against loopback fixtures:

```sh
cargo test --test browser_render -- --nocapture
```

It launches a locally installed Chrome or Chromium, never downloads one, and reports a skip when no supported browser is found. Keep these tests on loopback fixtures; do not point them at a live site.

The app finds a browser from the usual per-platform locations. Set `CALMTOAD_BROWSER_PATH` to point at a specific executable or app bundle when the browser lives elsewhere. An explicit path chosen in the app is used exactly and is never silently replaced.

CI sets `CALMTOAD_REQUIRE_BROWSER=1`, which turns the suite's skip into a failure if no browser can launch. The GitHub runner images provide Chrome; if a runner image stops doing so, install Chrome there or set `CALMTOAD_BROWSER_PATH` for that job. Set the variable locally when you want to verify that the real-browser tests actually ran.

The desktop MCP skill test runs the built executable over stdio without opening a window. To test a live audit and verify a fix through the desktop app, run this on a machine with an interactive desktop:

```sh
cargo test --test desktop_mcp_skill_e2e
cargo build --bin calmtoad
python3 scripts/test-desktop-mcp-live.py target/debug/calmtoad
```

The live test opens a temporary Calm Toad window with isolated settings and crawls a loopback fixture. On Windows, pass `target/debug/calmtoad.exe`.

## Vendored accessibility engine

Accessibility checks use a pinned browser engine under `assets/axe/4.14.1/`. `axe.min.js`, its MPL-2.0 license and third-party notices are embedded in the binary; there is no runtime CDN, npm or Node.js dependency. `PROVENANCE.md` records the official source tag, npm tarball, integrity values, SHA-256 hashes and reproduction steps. Do not replace the bundle silently or load an unversioned download. If the engine is updated, update the constants and hashes in `src/accessibility.rs`, run the offline provenance test, and rerun the real-browser fixtures because rule selection and result shape can change. Preserve the license and third-party notices in every distribution.

## Performance

The harness reports the median time per page (or per parse) for each scenario, and can emit JSON or compare against the committed baseline:

```sh
cargo bench --bench crawl                     # human-readable table
cargo bench --bench crawl -- --json           # machine-readable report
scripts/perf-gate.sh                          # exit 1 if a gated scenario regresses >15%
scripts/update-baseline.sh                    # refresh benches/perf-baseline.json
scripts/profile.sh                            # flamegraph (needs cargo-flamegraph)
scripts/profile.sh audit --seconds 5          # profile one phase
```

The baseline also stores a calibration run and the platform it came from. `--compare` scales the baseline by the calibration ratio, so a slower machine does not read as a code regression, and warns when the platform differs. The gate compares the fastest sample (best of nine) to resist scheduler noise. The multi-threaded crawl is reported but not gated, because its throughput depends on the runner's core count. Refresh the baseline on the local machine that will run the gate:

```sh
scripts/update-baseline.sh --samples 9
```

The profiling example uses the same synthetic pages:

```sh
cargo flamegraph --example profile
cargo flamegraph --example profile -- counts --seconds 5
```

## UI changes and screenshots

Read `DESIGN.md` first; it holds the design rules and a checklist every UI change should pass. Update it in the same pull request when a rule or component changes.

The `sample` scene is an offline fixture and can render a local screenshot:

```sh
cargo run -- --scene sample --snap shots/sample.png --size 1180x740 --scale 1 --theme dark --at 0.4
```

The `browser`, `browser-details`, `browser-evidence` (expanded details), and `browser-unavailable` scenes show Browser capture provenance, staged evidence, incomplete renders, and a machine without a usable browser. They need no network or browser.

The workflow scenes are offline. `desktop-mcp` shows the AI tools connection panel over a captured crawl. `structured-data-pages` and `structured-data-blocks` show the JSON-LD Pages/Blocks views, findings, literal types, incomplete coverage and the raw block inspector. `filter-empty`, `filter-findings` and `filter-incomplete` cover search/check-state outcomes; `titles-duplicate`, `h1-multiple`, `links-detail`, `response-redirect`, `canonical-detail` and `images-detail` open the contextual inspectors; `run-details`, `invalid-input`, `preparing`, `stopping`, `limited` and `failed` show run/setup state. `update-with-results` and `update-ready-with-results` keep an update strip over a populated table. `issues` and `issues-sample` show the Issues view (a homepage error first; a selected duplicate-title finding). `empty` shows the first-run welcome and `preparing` the live crawl panel. Render the views plus Sitemap Files at 880x560 and 1180x740 in both themes, e.g.:

`redirect-map` shows an offline redirect-map preview with passed, warning, attention, timeout and invalid rows, plus the selected row's chain details.

```sh
for size in 880x560 1180x740; do for theme in light dark; do
  for scene in sample issues issues-sample titles meta h1 response canonical images links sitemaps sitemap-files redirect-map; do
    cargo run -- --scene "$scene" --snap "shots/${scene}-${size}-${theme}.png" --size "$size" --theme "$theme"
  done
done; done
```

Keyboard: `Cmd/Ctrl+F` focuses result search, `Cmd/Ctrl+L` focuses the site URL, and Escape closes the inspector or an open disclosure. Table arrow keys move the visible selection. The `Run` button opens the current run's seed, limits, capture mode and coverage.

The `live` scene crawls any site with default limits (requires network access). `CALMTOAD_LIVE_TAB=issues` opens Issues and `CALMTOAD_LIVE_REPORT=path.html` also writes the shareable report:

```sh
CALMTOAD_LIVE_URL=https://example.com/ CALMTOAD_LIVE_TAB=issues cargo run -- --scene live --snap shots/live.png --size 1180x740
```

The `pmprompt` scene runs a live crawl and regenerates the README screenshot (requires network access):

```sh
cargo run --release -- --scene pmprompt --snap assets/pmprompt-crawl.png --size 1180x740 --scale 2 --theme dark --at 0.4
```

Use `assets/` for screenshots intended to be committed. The generated `shots/` directory is ignored.

## Pull requests

- Keep the change focused and explain how you verified it.
- Include or update a screenshot when a UI change materially affects the app.
- Keep machine-specific Codex and Impeccable settings out of commits; `.codex/hooks.json` and `.impeccable/` are ignored.
- CI runs on pushes and pull requests. Resolve failed checks before merging.
- For each user-visible change, including work prepared by agents, update the
  upcoming version in `CHANGELOG.md` in the same change (use `## [Unreleased]`
  until the next version is chosen). Write concise bullets
  under `### Added`, `### Improved`, or `### Fixed`, describing what users can do
  or what now works. Omit empty categories and internal-only maintenance. Use git
  history and the actual implementation as evidence; do not invent older entries.

## Releases

Agents handling this work can also load
[`calmtoad-release`](.agents/skills/calmtoad-release/SKILL.md); this contributor
guide and the checked-in GitHub Actions workflows remain the source of truth.

1. Update the version in `Cargo.toml` and the matching `Cargo.lock` entry. Prepare
   a matching `## [X.Y.Z]` section in `CHANGELOG.md` (optionally dated
   `## [X.Y.Z] - YYYY-MM-DD`), moving the entries being shipped out of `Unreleased`.
   Review the entries against the changes being shipped.
   Complete and commit these notes before creating a tag or dispatching a release.
2. Validate the extractor and preview exactly the user-facing notes:

   ```sh
   python3 -m unittest discover -s scripts -p 'test_release_notes.py'
   python3 scripts/release_notes.py X.Y.Z
   ```

   Use the actual Cargo version. The dependency-free extractor fails for missing,
   duplicate, or empty version sections; headings and comments alone are empty.
3. Push the version and notes commit to `main`. Confirm CI for that commit passes.
   Calm Toad uses trunk-based releases; owner-authorized changes go directly to
   `main`, while outside contributions use PRs.
4. In GitHub Actions, run **Release** from `main` and enter the Cargo version without
   a `v` prefix. With `gh`, the equivalent is:

   ```sh
   gh workflow run .github/workflows/release.yml --ref main \
     --field version=X.Y.Z --repo abrudtkuhl/calmtoad
   ```

5. Watch the run through the **Publish release** job. A green platform build alone
   does not mean the release is public; the final publish job verifies and publishes
   the GitHub Release and GitHub Packages artifact.

The workflow validates the requested version and changelog before creating a tag.
It publishes the reviewed notes plus a compare link to the previous reachable
version tag. CI needs no AI credentials or note-generation service. Missing notes
stop publication rather than falling back to commit messages.

Release runs are serialized by a single workflow concurrency group, and the
requested version must not be older than the latest published release. Each run
that publishes promotes its release with `--latest`, so publishing an older
version would move `latest` (and the updater manifest URL) backwards. The
workflow rejects that before it creates a tag. If the latest release cannot be
determined (any API failure other than a confirmed 404 for no releases), the run
stops rather than guessing.

For a failed **draft** release, rerun the workflow on the same version. An
existing tag on the selected `main` history is reused and downloads still build
from that tag. Notes come from the selected dispatch commit, so a notes-only
correction can update the notes of the latest published release. A rerun for the
latest published version takes a notes-only path: it edits release notes and
leaves the tag, every asset, `latest.json`, and the `latest` pointer untouched.
Do not include changes newer than the tag in that version's notes. Retries resume
a draft release and replace its assets; an already-published release is never
given new assets, and its tag is never moved.

Before creating a tag, the workflow requires `MINISIGN_SECRET_KEY`, signs a small
probe with it, and verifies that signature against the committed
`assets/updater.pub`. A missing secret or a key pair that does not match fails
before the tag exists, leaving no half-configured release behind.

Retries of an existing **tag** build from that tag, not from the dispatch commit.
The workflow therefore checks that the tag's `assets/updater.pub` and
`scripts/release-manifest.sh` match the selected `main` commit. If the tag
predates the updater signing tooling (or carries a different public key), a
retry cannot repair it: delete and recreate that tag deliberately, or ship a new
version. Do not retag a published release just to pick up newer release tooling.

The workflow creates the matching `vX.Y.Z` tag, builds downloads for Linux x86_64,
macOS Apple silicon, macOS Intel, and Windows x86_64, then publishes them to a
GitHub Release and GitHub Packages. The Apple silicon executable targets
`aarch64-apple-darwin` and is cross-compiled on the `macos-26-intel` runner; the
Intel executable targets `x86_64-apple-darwin`. The runner architecture does not
change the architecture inside the Apple silicon package. Keep the target, binary
path, package name, and updater manifest platform key aligned when changing this
matrix.

After a successful run, confirm the release is public, `releases/latest` resolves to
`vX.Y.Z`, and the release contains both macOS DMGs and updater ZIPs, the Windows ZIP,
Linux archive, `install.sh`, `latest.json`, and `latest.json.minisig`. The workflow
verifies package checksums and the manifest before publication. You can independently
check the latest pointer and signature with:

```sh
gh api repos/abrudtkuhl/calmtoad/releases/latest --jq .tag_name
mkdir -p /tmp/calmtoad-release-check
gh release download vX.Y.Z --repo abrudtkuhl/calmtoad \
  --pattern latest.json --pattern latest.json.minisig \
  --dir /tmp/calmtoad-release-check
minisign -Vm /tmp/calmtoad-release-check/latest.json \
  -x /tmp/calmtoad-release-check/latest.json.minisig -p assets/updater.pub
```

Marketing-site changelog sync is required release closeout. After the GitHub
Release publishes, run the website repository's **Build marketing site** workflow
on `main` (or wait for its hourly sync). Confirm its release data and the live
`/changelog/` both show `vX.Y.Z` as the newest entry. If the workflow fails or the
website is stale, fix or rerun it before reporting the release complete. The
desktop release workflow does not sync the website.

To pull the OCI package, install ORAS and run:

```sh
oras pull ghcr.io/abrudtkuhl/calmtoad:vX.Y.Z
```

### Downloads, packaging, and the one-line installer

`scripts/package-macos.sh` builds the macOS downloads from the selected target binary:
the `.app` bundle, the `.zip` the in-app updater consumes, and a `.dmg` that opens
with the app and an **Applications** drop link. For example, build the Apple silicon
target locally with a macOS toolchain, then package it:

```sh
rustup target add aarch64-apple-darwin
cargo build --release --locked --target aarch64-apple-darwin
scripts/package-macos.sh \
  --binary target/aarch64-apple-darwin/release/calmtoad \
  --version X.Y.Z --name Calm-Toad-Mac-Apple-Silicon --out dist
```

For an Intel Mac binary, use target `x86_64-apple-darwin` and the matching
`target/x86_64-apple-darwin/release/calmtoad` path. Release packaging is performed
on macOS because the script uses Apple signing and disk-image tools.

`scripts/install.sh` is the user-facing installer
(`curl -fsSL …/scripts/install.sh | sh`). It detects macOS/Linux and the processor,
downloads `latest.json`, verifies its minisign signature against the committed
`assets/updater.pub`, then verifies the download's size and SHA-256 against that
signed manifest before installing. When `minisign` is not installed it fetches the
official verifier into a temporary directory and checks the archive against a
pinned SHA-256; a bad or missing signature fails closed. On macOS it prefers
`/Applications`, falls back to `~/Applications` without asking for an administrator
password, and clears `com.apple.quarantine` so a fresh install never hits a
Gatekeeper dialog. It needs POSIX sh plus curl or wget, a SHA-256 tool, `tar`
(and `zipinfo`/`unzip` on macOS), `mktemp`, `find`, `sed`, `awk`, `wc`, `tr`,
`chmod`, `mv`, `ln`, `mkdir`, `rm`, `cat`, and platform `xattr`/`open`/`pgrep`
on macOS. `minisign` is optional; otherwise the installer fetches a pinned
verifier. The manifest parser is awk, not jq or python. `CALMTOAD_PREFIX`,
`CALMTOAD_VERSION`, `CALMTOAD_NO_LAUNCH` and `CALMTOAD_RELEASES_URL` override
defaults; `CALMTOAD_RELEASES_URL` is for tests and mirrors. Production signing
and verifier trust anchors cannot be overridden by environment variables.
`CALMTOAD_TEST_MODE=1` enables test-only injection and must not be used for a
real installation. The release also uploads it as the `install.sh` asset.

Both are tested offline and run in CI:

```sh
scripts/test-install.sh        # signed fixtures, tampered manifests, rollback, Linux prefixes
scripts/test-package-macos.sh  # sealed bundle, updater zip, dmg layout, signing order (macOS)
```

### Apple signing and notarization

Without credentials the bundle is **ad-hoc signed**, which seals `Info.plist` into
the signature. That matters: the old downloads shipped a bare linker-signed binary
with an unsealed `Info.plist`, and Gatekeeper reported those as "damaged" rather
than as an ordinary unverified app. Ad-hoc signing does not remove the warning for a
quarantined browser download; the installer avoids it, and a Developer ID build
removes it.

To publish signed and notarized downloads, add these repository secrets:

- `MACOS_CERT_P12` — base64 of the exported Developer ID Application certificate.
- `MACOS_CERT_PASSWORD` — the export password.
- `MACOS_SIGN_IDENTITY` — for example `Developer ID Application: Name (TEAMID)`.
- `APPLE_ID`, `APPLE_APP_PASSWORD`, and `APPLE_TEAM_ID` — used by `notarytool` on
  each CI runner. Do not rely on an `APPLE_KEYCHAIN_PROFILE` secret: the profile
  would not exist on a fresh runner.

Locally you may instead set `APPLE_KEYCHAIN_PROFILE` to a profile created with
`xcrun notarytool store-credentials`. A build with `MACOS_SIGN_IDENTITY` but no
notarization credentials fails unless `CALMTOAD_ALLOW_UNNOTARIZED=1` is set
explicitly.

The workflow imports the certificate into a temporary keychain and signs with the
hardened runtime and `assets/entitlements.plist`. It notarizes and staples the app
**before** building the zip and dmg, then signs the dmg with Developer ID,
notarizes it, staples it, and validates it. Both the app and the dmg therefore carry
their own stapled ticket. `assets/entitlements.plist` is intentionally empty; add a
key only with the feature that needs it.

### Windows signing with SignPath

Without Windows signing credentials, `Calm-Toad-Windows.zip` ships an unsigned
`Calm Toad.exe` so forks and local builds continue to work without private keys.

To publish Authenticode-signed Windows downloads through SignPath Foundation, add
these repository secrets:

- `SIGNPATH_API_TOKEN` - API token for the SignPath GitHub Actions connector.
- `SIGNPATH_ORGANIZATION_ID` - your SignPath organization ID.

Optional repository variables override the default SignPath slugs if needed:

- `SIGNPATH_PROJECT_SLUG` (defaults to `calmtoad`).
- `SIGNPATH_SIGNING_POLICY_SLUG` (defaults to `release-signing`).
- `SIGNPATH_ARTIFACT_CONFIGURATION_SLUG` (optional; omit to use the project default).

When `SIGNPATH_API_TOKEN` is configured, the Windows release job uploads the
staged `Calm Toad.exe` as a short-lived GitHub Actions artifact, submits a
signing request to SignPath, waits up to 30 minutes for manual approval in the
SignPath dashboard, verifies the returned Authenticode signature and timestamp
with `Get-AuthenticodeSignature`, and then packs `Calm-Toad-Windows.zip`.

### Update signing key

The app downloads `latest.json` from `releases/latest/download/` and verifies its
minisign signature before trusting any download. The public key is committed at
`assets/updater.pub`; the private key is not in the repository.

Generate a key pair once (minisign or the compatible `rsign`):

```sh
rsign generate -p calmtoad.pub -s calmtoad.key --unencrypted \
  -c "Calm Toad update signing key"
```

Keep the private key offline and add its full contents as the
`MINISIGN_SECRET_KEY` repository secret. Put the public key in
`assets/updater.pub`, embed the same key in `scripts/install.sh`, and commit both
with the release that starts using it. `test-install.sh` verifies they match.
Rotate by adding a second public key to `PUBLIC_KEY` handling in
`src/update/mod.rs` for one release before removing the old key, and update the
one-line installer's embedded key atomically with `assets/updater.pub`.

The release workflow builds `latest.json` with `scripts/release-manifest.sh`,
signs it with `minisign -Sm`, verifies the signature, uploads the manifest and
`latest.json.minisig` to the draft release, re-downloads every asset from the
draft and checks its SHA-256, and only then publishes the release. A missing
secret or a key that does not match `assets/updater.pub` stops the run before a
tag is created. A later verification failure leaves the release as a draft, so
the `releases/latest` URL keeps pointing at the previous version.

Users who installed a build from before in-app updates existed need one manual
upgrade; later versions update themselves.

The Linux build needs the `libxkbcommon` runtime and glibc 2.35 or newer (Ubuntu 22.04 or later). Release and CI build it in an `ubuntu:22.04` container (`.github/workflows/linux-build.yml`), fail if the binary needs a newer glibc symbol, and open it on Ubuntu 22.04, Ubuntu 24.04, and Debian 13 before publishing. Building on a newer system, as v0.6.0 did on Ubuntu 26.04, produces a download that only starts on that system or newer. macOS downloads are ad-hoc signed and unnotarized unless the Apple signing secrets above are configured.
