#!/bin/sh
set -eu

VERSION="${1:?usage: write-source-code-notice.sh VERSION OUTPUT_PATH}"
OUTPUT="${2:?usage: write-source-code-notice.sh VERSION OUTPUT_PATH}"
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
COMMIT="${GITHUB_SHA:-$(git -C "$ROOT" rev-parse HEAD)}"
REPOSITORY="https://github.com/abrudtkuhl/calmtoad"

cat >"$OUTPUT" <<EOF
Corresponding Source for Calm Toad $VERSION

Calm Toad's desktop application and MCP adapter are licensed under GPL-3.0-only.
The exact source commit used for this download is:

  $REPOSITORY/tree/$COMMIT

Download the source archive:

  $REPOSITORY/archive/$COMMIT.tar.gz

The source includes Cargo.lock, vendored axe-core files and notices, release and
packaging scripts, and the GitHub Actions build workflow. Build instructions are
in CONTRIBUTING.md. The build does not require private keys; without Apple's
Developer ID credentials it produces an ad-hoc-signed Mac app.

The application does not require a key or password to install modified builds.
EOF
