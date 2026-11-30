#!/bin/sh
set -eu

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
TMP="$(mktemp "${TMPDIR:-/tmp}/calmtoad-rust-licenses.XXXXXX")"
trap 'rm -f "$TMP"' EXIT HUP INT TERM
cd "$ROOT"
cargo about generate about.hbs >"$TMP"
{
  cat "$TMP"
  printf '\n\n## Bundled axe-core 4.14.1\n\n'
  printf 'Calm Toad includes Deque axe-core 4.14.1 under the Mozilla Public License 2.0. '
  printf 'The unminified source form, license and third-party notices are included in the downloads.\n\n'
  printf '### axe-core license\n\n'
  cat assets/axe/4.14.1/LICENSE
  printf '\n\n### axe-core third-party notices\n\n'
  cat assets/axe/4.14.1/LICENSE-3RD-PARTY.txt
} >THIRD-PARTY-NOTICES.md
