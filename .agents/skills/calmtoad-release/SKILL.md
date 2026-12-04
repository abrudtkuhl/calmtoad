---
name: calmtoad-release
description: Prepare, dispatch, recover, and verify releases of the Calm Toad desktop app using its signed GitHub Actions pipeline.
---

# Calm Toad releases

Use this skill when asked to prepare or ship a Calm Toad desktop release. The
repository is the source of truth; never rely on remembered version numbers or
assume a workflow run succeeded because some platform jobs are green.

## Read first

- `CONTRIBUTING.md` → **Releases** for the maintainer procedure, verification
  commands, packaging details, and signing notes.
- `.github/workflows/release.yml` for current job dependencies, runner labels,
  target triples, retries, and publication gates.
- `.github/workflows/release-dispatch.yml` when investigating workflow-call
  permissions or secret inheritance.
- `scripts/release_notes.py` and `scripts/release-manifest.sh` when investigating
  release notes or updater manifest contents.

## Release procedure

1. Confirm the user explicitly asked to ship a release. Preparing notes alone
   does not authorize pushing a release commit, creating a tag, or publishing.
   If authorization is absent, prepare and report without dispatching.
2. Inspect the worktree, current `main`, Cargo version, changelog, latest published
   release, and reachable version tags. Preserve unrelated work. Use an isolated
   worktree if the current checkout is dirty or on another task branch.
3. Set the stable `X.Y.Z` version in `Cargo.toml` and the root package entry in
   `Cargo.lock`. Move only shipped `Unreleased` entries into a matching
   `## [X.Y.Z]` section, optionally dated `## [X.Y.Z] - YYYY-MM-DD`. Keep notes
   grounded in the actual changes.
4. Run the release-notes unit tests and preview the generated notes:

   ```sh
   python3 -m unittest discover -s scripts -p 'test_release_notes.py'
   python3 scripts/release_notes.py X.Y.Z
   ```

   Fix missing, duplicate, or empty notes sections before proceeding. Follow the
   user's trunk-based preference for owner work: push authorized owner changes
   directly to `main`; outside contributions go through PRs. Confirm CI for the
   exact version/notes commit passes before dispatching.
5. Dispatch **Release** from `main` with the Cargo version and no `v` prefix. For
   example:

   ```sh
   gh workflow run .github/workflows/release.yml --ref main \
     --field version=X.Y.Z --repo abrudtkuhl/calmtoad
   ```

   Track every job through the final `publish` job. A tag or successful platform
   build is not a completed release.
6. If a job fails, inspect its logs and identify whether it is a code/configuration
   failure or a GitHub service/runner issue. Check GitHub Status before retrying a
   queued or canceled runner job. Retry the same version after the cause is
   addressed; do not create a new tag just to retry a build.
7. Apple silicon builds target `aarch64-apple-darwin` on the `macos-26-intel`
   runner. Intel macOS targets `x86_64-apple-darwin`. Preserve the target triple
   and artifact paths in the matrix, packaging step, and manifest. The binary
   architecture is determined by the Rust target, not the runner CPU.
8. Confirm the workflow and `publish` job succeeded, the GitHub Release is public,
   and `releases/latest` resolves to `vX.Y.Z`. Check all expected archives and
   installers, `install.sh`, `latest.json`, and `latest.json.minisig`. Verify the
   manifest signature with `assets/updater.pub`; the workflow also checks asset
   hashes before publication. Confirm the GitHub Packages publish step succeeded.
9. Sync the marketing site as required release closeout. Run the website
   repository's **Build marketing site** workflow on `main` (or wait for its
   hourly sync). Verify the newest release-data entry and live
   `https://calmtoad.com/changelog/` both show `vX.Y.Z`. The desktop release
   workflow does not sync the site. If the website workflow fails or the
   changelog is stale, fix or rerun it before reporting the release complete.

## Retry invariants

- Release runs serialize and reject versions older than the latest published
  release. Do not work around this check by changing the latest pointer manually.
- The tag preflight checks the minisign key pair before creating a new tag. Never
  print or expose signing secrets.
- Retrying an existing tag builds source from that tag. It cannot pick up later
  packaging or updater changes; the workflow rejects mismatched release tooling.
- A failed draft release can be resumed on the same version; its assets are
  replaced by the workflow. A published release is immutable: a rerun for the
  latest published version is notes-only and does not replace assets or move its
  tag. Do not delete or move a published tag to repair a release.
- The release workflow creates the public GitHub Release and GitHub Packages
  artifact only after artifacts and the signed updater manifest verify.
