# Agentic BeamNG Maps

Rust + GPUI program in which agents edit BeamNG maps together over MCP, and the user looks around. See README.md.

## After every change

The user starts the installed copy from the application menu (GNOME, or ~/Applications on macOS), not the one in `target/`, and wants it kept up to
date. So after a change is finished and tested, always run:

```sh
cargo build --release && ./target/release/agentic-beamng-maps --install
```

An open window then offers to restart. Never stop or restart it yourself: agents may be working in it.

## Where things are

- `model.rs` world, objects, shapes, changes and undo; `store.rs` project folder on disk; `level.rs` import and export;
  `merge.rs` adds a level to the open project (long work on `World::frozen()`, only the commit locks the world);
  `assemble.rs` the same for a build file (docs/build-file.md); `simplify.rs` versions for far away
- `files.rs` the JSON files loose in the level (signals, parking): in the history like objects; `level/` has them as last saved
- `render/` own wgpu renderer on its own thread; GPUI on Linux cannot show a GPU surface, so frames are read back.
  A panic outside a picture ends only that thread: `work_off` answers everybody, later requests are refused with the reason.
  `card.rs` how much video memory this program may have, together with other copies, the game and the desktop: a full card froze
  the whole desktop once. `gpu.rs` lists what a picture needs before it loads it: only the drawn level of detail, textures only as
  large as anyone sees
- `session.rs` the open project, agents and autosave; `mcp.rs` the tools; `edit.rs`, `build.rs` (Lua shapes), `check.rs`
- `desktop.rs` installing, restarting and ending, for Linux and macOS; `render/macos.rs` memory and running programs on macOS.
  There GPUI ends the process inside `run`: what must happen at the end goes in `fit_into_macos` in `ui.rs`
- `ui.rs` the window; `overlay.rs` roads, viewpoints and outlines drawn into the world

## Rules

- Light and tone are matched to recorded gameplay: the tone curve is the game's own `ACES.h.hlsl`, material mixing its
  `defaultMat.hlsl`. Compare with a real screenshot before changing them.
- Export must give back what was imported: same objects, fields, materials and triangles.
- The window must use no CPU or GPU while nothing changes, and no video memory it can do without: BeamNG runs beside it.
- End the program only after `Renderer::close()`; the driver crashes when the card is still in use then.
- Test on a copy of a project (`cp -a --reflink=auto`), with `serve <copy> 47899` and another `XDG_CONFIG_HOME`.
