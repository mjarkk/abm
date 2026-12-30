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

- `model.rs` world, objects, shapes, changes and undo; `store.rs` project folder on disk; `library.rs` where the program keeps
  all projects; `users.rs` external users of a project; `backup.rs` backups and their copy on another
  computer; `limits.rs` what BeamNG can take; `level.rs` import and export;
  `stream.rs` splits a map too large for the game, `beamng/stream.lua` loads it by distance, `far.rs` what is seen beyond,
  `join.rs` joins what stands there once per loading square, for material slots run out first;
  `merge.rs` adds a level to the open project (long work on `World::frozen()`, only the commit locks the world);
  `assemble.rs` the same for a build file (docs/build-file.md); `simplify.rs` versions for far away
- `labels.rs` names of streets, areas and spots, kept as one of those files
- `files.rs` the JSON files loose in the level (signals, parking): in the history like objects; `level/` has them as last saved
- `render/` own wgpu renderer on its own thread; GPUI on Linux cannot show a GPU surface, so frames are read back.
  A panic outside a picture ends only that thread: `work_off` answers everybody, later requests are refused with the reason.
  `card.rs` how much video memory this program may have, together with other copies, the game and the desktop: a full card froze
  the whole desktop once. `gpu.rs` lists what a picture needs before it loads it: only the drawn level of detail, textures only as
  large as anyone sees
- `areas.rs` the map as meshes per square, which programs of external users fetch over HTTP
- `session.rs` the open project, agents and autosave; `mcp.rs` the tools, and the two servers (yours, and the one for
  external users); `edit.rs`, `build.rs` (Lua shapes), `check.rs`
- `desktop.rs` installing, restarting and ending, for Linux and macOS; `render/macos.rs` memory and running programs on macOS.
  There GPUI ends the process inside `run`: what must happen at the end goes in `fit_into_macos` in `ui.rs`
- `web.rs` the web view of external users (`web/` is its page): served with their MCP server, pictures only, within the
  fixed limit of upload. Over a WebSocket, where the page sends its token first; `video.rs` makes the H.264 of it
- `picker.rs` the small window that asks for a project; only its choice starts the MCP servers. `ui.rs` the window of the
  open project, `ui/config.rs` its Config page; `overlay.rs` roads, viewpoints and outlines drawn into the world

## Rules

- Light and tone are matched to recorded gameplay: the tone curve is the game's own `ACES.h.hlsl`, material mixing its
  `defaultMat.hlsl`. Compare with a real screenshot before changing them.
- Export must give back what was imported: same objects, fields, materials and triangles.
- The window must use no CPU or GPU while nothing changes, and no video memory it can do without: BeamNG runs beside it.
- End the program only after `Renderer::close()`; the driver crashes when the card is still in use then.
- Test on a copy of a project (`cp -a --reflink=auto`), with `serve <copy> 47899` and another `XDG_CONFIG_HOME` and
  `XDG_DATA_HOME`. Set both before starting a test window: it moves the projects listed in the config into the data folder.
- Projects are made in the window only, never by a tool.
- Settings belong to a project, not to the program. Only `/mcp` is general, and the domain name of external
  users, which is given before there is a project. Both servers listen on 127.0.0.1 and nowhere else.
- External users must reach nothing outside their project. A tool is theirs only when listed in `REMOTE_TOOLS`, but a new
  parameter of such a tool is theirs at once: one that names a file of this computer goes in `NOT_REMOTE`. Their `shape`
  scripts and materials are input from strangers, and what `edit` and `materials` write reaches BeamNG: `guest_may` and
  `guest_material` say what they may write. `tame` bounds every argument of theirs; `sandbox.rs` runs `shape` scripts.
