# Calm Toad

Rust 2024 desktop SEO spider on the rune UI framework.

- Before any UI change, read `DESIGN.md` (rules and checklist) and `PRODUCT.md` (audience and scope).
- Verify UI offline with scenes: `cargo run -- --scene <name> --snap shots/<name>.png --size 1180x740 --theme dark`. `shots/` and `docs/plans/` are gitignored.
- Before a PR: `cargo fmt --check`, `cargo clippy --all-targets -- -D warnings`, `CALMTOAD_REQUIRE_BROWSER=1 cargo test`.
- Desktop scope: CSV and HTML report export only. No save/reopen or crawl history (reserved for the cloud product).
- No em dashes in user-facing copy.
