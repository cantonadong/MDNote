# Patched crates

Local copies of crates.io releases, wired in via `[patch.crates-io]` in `../Cargo.toml`.
Each change is marked `MDNote patch` in the source.

- `blitz-paint` 0.3.0-beta.4 — `src/render.rs`, `src/text.rs`: paint every inline element's
  background and border per line-box fragment (nested `<mark><span>`, gradient backgrounds such
  as dotted underlines, inline padding/border slicing). Upstream only filled the innermost run's
  background colour. Debug env vars: `BLITZ_DEBUG_RUNS=<file>`, `BLITZ_DEBUG_FRAGMENTS=1`.
- `blitz-dom` 0.3.0-beta.4 — `src/layout/construct.rs`, `src/layout/inline.rs`,
  `src/node/node.rs`: non-atomic inline elements reserve their inline-start/end
  margin + border + padding with zero-height Parley inline boxes (id = node id | bit 63), which
  layout and hit testing skip. Upstream ignored that space, so a padded inline `<code>` overlapped
  the neighbouring spaces. Known gap: the spacer is a line-break opportunity, which Chromium's
  padding is not.
- `fontique` 0.12.0 — `src/matching.rs`: on Windows, match font weight like DirectWrite /
  Chromium (nearest weight, heavier face on ties above 400), so Segoe UI 500 resolves to
  Semibold.

When upgrading Blitz/Parley, re-diff these against the registry sources and drop patches that
upstream has absorbed.
