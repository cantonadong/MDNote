# Patched crates

Local copies of crates.io releases, wired in via `[patch.crates-io]` in `../Cargo.toml`.
Each change is marked `MDNote patch` in the source.

- `blitz-paint` 0.3.0-beta.4 — `src/render.rs`, `src/text.rs`: paint every inline element's
  background and border per line-box fragment (nested `<mark><span>`, gradient backgrounds such
  as dotted underlines, inline padding/border slicing). Upstream only filled the innermost run's
  background colour. Debug env vars: `BLITZ_DEBUG_RUNS=<file>`, `BLITZ_DEBUG_FRAGMENTS=1`.
  `src/fluent_scrollbar.rs`, `src/render.rs`: Chromium's classic Windows 11 (Fluent) scrollbars
  painted into the layout gutters (thumb/track colours, Segoe Fluent Icons arrows, whole-pixel
  geometry measured against WebView2), plus `paint_vertical_scrollbar` for the host-scrolled
  editor pane; hovered/pressed states (`BarState`, `set_document_scrollbar_state` for the one
  in-document bar being used) and hit testing (`document_scrollbar_at`, `document_scrollbar`)
  that share the paint geometry. `src/render/border.rs`: collapsed table borders snapped to device pixels from the
  table's unrounded position. `src/render.rs`: inline text drawn at its unrounded (subpixel)
  position. `src/lib.rs`, `src/render.rs`, `src/text.rs`: selected text in Chromium's colours, white
  with its decorations, grey while the editor has no focus (`SELECTION_ACTIVE`), with a space at the
  end of a block the selection goes beyond. `src/render.rs`: elements above the viewport are culled
  (upstream counted their position twice and painted all of them). `src/gradient.rs`: the
  lengths of a radial gradient's stops scaled to device pixels.
- `blitz-dom` 0.3.0-beta.4 — `src/layout/construct.rs`, `src/layout/inline.rs`,
  `src/node/node.rs`: non-atomic inline elements reserve their inline-start/end
  margin + border + padding with zero-height Parley inline boxes (id = node id | bit 63), which
  layout and hit testing skip. Upstream ignored that space, so a padded inline `<code>` overlapped
  the neighbouring spaces. Known gap: the spacer is a line-break opportunity, which Chromium's
  padding is not.
  `src/resolve.rs`: relayout until `overflow: auto` boxes that overflow have their scrollbar
  gutter (`LayoutData::scrollbars`); layout rounded to the device pixel grid with LayoutUnit-like
  (1/64 px) truncation instead of whole CSS px, recording the subpixel remainder for text;
  borders are whole device pixels wide wherever they are.
  `src/node/node.rs`: collapsed-border table cells flagged so their borders are not counted twice.
  `src/document.rs`: recascade on scale change (border widths snap to device pixels).
- `stylo_taffy` 0.3.0-beta.4 — `src/wrapper.rs`: `overflow: auto` only reserves a gutter once
  flagged; gutters are `round(15 * dpr) / dpr` (upstream: overlay scrollbars, no gutter);
  collapsed cells report zero border.
- `blitz-paint` `src/render.rs` `draw_marker`: disc, circle and square list markers are drawn as
  Blink's ListMarkerPainter does, instead of as glyphs.
- `fontique` 0.12.0 — `src/matching.rs`: on Windows, match font weight like DirectWrite /
  Chromium (nearest weight, heavier face on ties above 400), so Segoe UI 500 resolves to
  Semibold.

When upgrading Blitz/Parley, re-diff these against the registry sources and drop patches that
upstream has absorbed.
