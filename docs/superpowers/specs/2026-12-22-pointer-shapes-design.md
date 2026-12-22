# Pointer shapes

## Intent

Stop the text cursor showing over everything, and show a hand over links.

## Behaviour

The first rule that matches decides the pointer:

1. The app asked for a shape other than `default` (OSC 22): that shape.
2. Over a link: a hand.
3. The app is using the mouse: the normal arrow, or the text cursor over text
   while Shift is held (Shift-drag selects).
4. Over text: the text cursor, as now. Elsewhere: the arrow.

- A link is an embedded hyperlink (OSC 8) or an `http://` / `https://` address
  in the text. Addresses that the terminal wrapped onto the next line count as
  one. Trailing punctuation isn't part of the address.
- A click opens either kind in a new tab, including inside apps that use the
  mouse, which are not told about that click. Ctrl+click does the same.
  Dragging from a link, or Shift+click, selects or drags as before. Only
  `http`, `https` and `mailto` links open.
- Pressing or releasing Shift updates the pointer without moving the mouse.

## How

- The WASM client finds the address under a cell and records the app's OSC 22
  request. Only known CSS cursor names are accepted.
- `server.html` applies the rules above on mouse move.
- The requested shape is cleared when the app leaves the alternate screen or the
  terminal is reset.

## Limits

- An app that splits an address across lines itself (drawing each line
  separately) gives only the part on the hovered line.
- After reconnecting, a requested shape is gone until the app sends it again.
- OpenCode doesn't currently ask for a hand over its buttons, so they show the
  arrow.

## Approaches

- **Links, plus arrow in mouse apps and OSC 22 (chosen).** Reliable, but no
  hand on buttons that don't ask for it.
- **Also guess buttons from hover highlighting.** Covers more of OpenCode, but
  is sometimes wrong. Can be added later.

## Testing

- WASM client unit tests: address detection, wrapping, punctuation, OSC 22.
- Browser check for each pointer rule, on a port other than 3000 or 3999.
