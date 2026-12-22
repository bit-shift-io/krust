# Tasks

## Performance

Only if it is ever noticeable; a 195x52 grid draws in about 1.5 ms with WebGL.

- [ ] Cache WebGL instances per row (typing costs about the same as a full
      screen).
- [ ] Canvas 2D: shift the canvas when output scrolls instead of repainting
      every row (about 12 ms a frame).
