<img src="assets/icon.svg" width="96" align="right" alt="">

# Agentic BeamNG Maps

A live 3D workspace in which many AI agents build a [BeamNG.drive](https://www.beamng.com) map together, while you look
around in it and watch them work.

![The window: four agents at work in a model of Groningen, each with its own colour, viewpoint and latest picture](docs/window.jpg)

Building a map with agents usually means scripts, long builds and slow test renders. Here the whole map stays loaded in
one program. An agent changes something, looks at the result a moment later, and everyone else sees it too. The BeamNG
level is only written when you want to play it.

[Features](#features) · [Status](#status) · [Install](#install) · [Connect your agents](#connect-your-agents) ·
[Using the window](#using-the-window) · [Command line](#command-line) · [Development](#development)

## Features

- **One shared world.** All agents work in the same map and may change each other's work. They get a note when somebody
  else is busy at the same spot, and every change can be undone. Undo keeps up to 4 GB of replaced geometry (`undo_gb`
  in the project's `project.json`); older changes are forgotten.
- **Looking is cheap.** A picture from any place takes milliseconds, with the textures, sun and level of detail of the
  game. No build or export is needed to check something.
- **You see who does what.** Every agent has a colour, a live picture and an outline of its viewpoint in the map. Click
  one to fly there, or look through its eyes.
- **Light on the computer.** Nothing is drawn while nothing changes, and saving only writes what is new.

![Map view with the road network that traffic follows: green is two-way, blue is one-way](docs/map.jpg)

Measured with a city of 82,633 objects and 3,036 models, on a PC with an RTX 5080:

| Action | Time |
|---|---|
| Open the project | 0.2 s |
| Save | 0.1 s |
| Picture for an agent | about 40 ms, up to 1 s in an area seen for the first time |
| Export the complete level | 6 s, or 0.5 s when nothing changed |

## Status

Early, and made for one map: a model of the Dutch city of Groningen. Know this before you try it on something else:

- **Linux with Wayland, or macOS.** macOS is new and tried on Apple silicon only.
- **Import reads one style of level.** Models must be Collada files (`.dae`) laid out like those of the exporter this
  was made for, with positions, normals and one set of texture coordinates. `.cdae` models, terrain blocks and forests
  are not supported, so most levels made in the BeamNG editor will not import properly.
- **No map included.** The Groningen map is not part of this repository.

## Install

You need:

- on Linux a graphics card with Vulkan; on macOS any Mac with Metal
- [Rust](https://rustup.rs) (the right version is picked automatically)
- a C and C++ compiler, and on Linux the development files of libxkbcommon

```sh
sudo dnf install gcc-c++ libxkbcommon-devel        # Fedora
sudo apt install build-essential libxkbcommon-dev  # Debian, Ubuntu
xcode-select --install                             # macOS
```

Then, in a clone of this repository:

```sh
cargo build --release
./target/release/agentic-beamng-maps --install
```

On Linux this copies the program to `~/.local/bin` and adds **Agentic BeamNG Maps** to the application menu. On macOS it
makes `~/Applications/Agentic BeamNG Maps.app`. Run both lines again to update; a window that is open then offers to
restart.

## Connect your agents

The MCP server starts and stops with the window, and can only be reached from the same computer. For Claude Code:

```sh
claude mcp add --transport http beamng-maps http://127.0.0.1:47800/mcp
```

Any other client that speaks MCP over streamable HTTP works too.

> [!WARNING]
> The server has no password. Any program on your computer can use it while it runs.

| Tool | What it does |
|---|---|
| `look` | Picture from any place, or a map from above; with roads, object numbers, collision, or a street photo beside it. Also what you see in the window yourself, so you can say "improve what I'm looking at" |
| `pick` | What is at a pixel or place: object, material, height, slope |
| `find` | Objects by place, model, material, agent or change |
| `edit` | Add, copy, change or delete objects and roads, one or thousands at a time |
| `shape`, `shapes` | Make a model with a short Lua script; search the existing ones |
| `cut` | Take a piece out of the ground, a road or a building, to replace or remove it |
| `materials` | Search, create and change materials |
| `heights` | Height profile along a line: slopes, steps, kerbs |
| `check` | Finds floating and double objects, holes, bumps in lanes and missing materials |
| `history` | Who changed what, and undo |
| `project` | Open, save and import; change files of the level such as `signals.json`; add another level, or [finished meshes from a file](docs/build-file.md), to the open map |
| `export` | Write the BeamNG level |

Agents pass their own name with every call. That keeps them apart when several share one connection.

## Using the window

| To | Do this |
|---|---|
| Look around | Drag |
| Fly | W A S D, Q down, E up, Shift for faster, wheel for speed |
| Switch between agents and map | **Agents** shows what every agent sees, side by side; click one to follow it on the map. **Map** is the map with the agents beside it. Ctrl+Tab switches |
| Look from above | **From above**; drag to move, wheel to zoom |
| Show overlays | **Roads**, **Viewpoints**, **Edits**, **Collision** |
| Save | **Save** or Ctrl+S (macOS: Cmd+S); also every 5 minutes and on closing. Click **Autosave** for another interval |

**Import** makes a project from a level folder and only reads that folder. A project is a folder of its own: **Save as…**
makes a copy you can keep or move elsewhere.

### Video memory

The program is made to run beside the game:

- The window takes at most 3 GB of video memory while 4 GB of the card stay free, less when others need more, and always
  leaves 2 GB.
- What was out of sight for ten minutes is freed, or after one minute when memory is short.
- When BeamNG starts, the window gives everything back within some seconds. It only draws again when you move the view,
  with at most 450 MB.

A Mac with Apple silicon has one memory for everything. There the same numbers go for what is free of that.

The bottom line of the window and `project` with `do: "status"` show what is in use.

## Command line

```sh
agentic-beamng-maps import <level folder> <project folder>
agentic-beamng-maps export <project folder> <level folder>
agentic-beamng-maps serve <project folder> [port]
```

`serve` runs the MCP server without a window:

- On Linux it draws on the processor, with Mesa's lavapipe (Fedora: `mesa-vulkan-drivers`). It never opens the driver of the
  graphics card and takes no video memory.
- On macOS it draws on the graphics card, with at most 900 MB.
- On the processor it is slow: a picture takes seconds, the first one 10 to 20. Any number of servers can run beside the window, but
  only one draws at a time, and none while BeamNG runs.
- It stops after half an hour without requests, or five minutes when the program that started it is gone.
- It does **not** save when it stops.

SIGTERM, SIGINT and SIGHUP end a server and the window in order: the picture in progress is finished first, and the
window saves. Never use SIGKILL while a picture is being made.

## Development

```sh
cargo test --lib
```

[CLAUDE.md](CLAUDE.md) describes how the code is organised. The window is made with [GPUI](https://www.gpui.rs), the 3D
view with [wgpu](https://wgpu.rs), and the tone curve is the ACES fit by Stephen Hill.

## License

[WTFPL](LICENSE): do what the fuck you want.

This project is not affiliated with BeamNG GmbH.
