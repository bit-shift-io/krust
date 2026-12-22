# Tasks

## Performance (deferred from the 2026-12 audit)

- [ ] Draw only what changed (`render()` and `repaint()` are both full redraws).
- [ ] Repaint on blink only when `blink_tick()` says so (`js/screen.js`).
- [ ] Rebuild WebGL only when the context is lost, not on every return to the
      tab (`repaintOnReturn` in `js/screen.js`).
- [ ] A size-optimised release profile.
