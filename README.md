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
- **Places have names.** Agents label streets, areas and spots, and find them again by the name people use.
- **Others can join.** Give somebody a token and their agents work on one of your projects, without reaching anything else
  on your computer.
- **Backups take little room.** Only the files that changed are stored again, and one copy can go to another computer.
- **BeamNG's limits are watched.** Agents are warned, and tell you, when the map goes over what the game can take.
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

The program first asks which project to open, in a small window. The MCP servers run only while a project is open: they
start when you choose one and stop when you go back. `/mcp` is yours: it can do everything, has no password and can only be
reached from the same computer. For Claude Code:

```sh
claude mcp add --transport http beamng-maps http://127.0.0.1:47800/mcp
```

The window has this command too, under **Config** → **Connect agent**. Any other client that speaks MCP over streamable HTTP
works too.

> [!WARNING]
> `/mcp` has no password. Any program on your computer can use it while it runs. Never put a tunnel or proxy in front of
> port 47800.

| Tool | What it does |
|---|---|
| `look` | Picture from any place, or a map from above; with roads, object numbers, collision, or a street photo beside it. Also what you see in the window yourself, so you can say "improve what I'm looking at" |
| `pick` | What is at a pixel or place: object, material, height, slope |
| `labels` | Name streets, areas and spots, and find them again |
| `find` | Objects by place, label, model, material, agent or change |
| `edit` | Add, copy, change or delete objects and roads, one or thousands at a time |
| `shape`, `shapes` | Make a model with a short Lua script; search the existing ones |
| `cut` | Take a piece out of the ground, a road or a building, to replace or remove it |
| `materials` | Search, create and change materials |
| `heights` | Height profile along a line: slopes, steps, kerbs |
| `check` | Finds floating and double objects, holes, bumps in lanes and missing materials |
| `history` | Who changed what, and undo |
| `project` | Open and save; change files of the level such as `signals.json`; add another level, or [finished meshes from a file](docs/build-file.md), to the open map. New projects are made in the window only |
| `export` | Write the BeamNG level |

Agents pass their own name with every call. That keeps them apart when several share one connection.

### Labels

Say "the parking lot behind the station is called P-West" or "label the streets you know here", and the next agent finds it
by that name. A label is a street (a line with a width), an area (an outline) or a spot. `find` and `edit` take one as a
condition, and `look` frames and outlines it; `pick` and a look at your own view name the labels there. In the window,
**Labels** shows them.

To draw an area yourself, press **Draw area** and click its corners on the map, best **From above**; dragging still moves
the view. Click the first corner again or press Enter, then give it a name. An area that has that name already is drawn
anew.

They are kept in `labels.json` among the files of the level: saved, undone (per file, so the newest change first) and
backed up like the map. The exported level carries the file, so importing it again keeps them.

In BeamNG nothing of them shows while you drive. The big map shows the outline and name of every area: for that, export
adds a small script, `mainLevel.lua`, to a level with areas. A level that has a script of that name of its own keeps it,
and then its map shows no areas.

### External users

Under **Config** → **External users** in the window you make external users of the open project (**Config** is in the menu of
the project name, top left). Each gets a token, which **Copy command** puts in the command for them, and connects to a second
server:

```sh
claude mcp add --transport http beamng-maps http://127.0.0.1:47801/remote/mcp --header "Authorization: Bearer <token>"
```

- They work on their own project only, and only while you have it open. Their agents show as `user/agent`.
- They cannot read or write files on your computer, export, switch projects, or see what you look at. So they cannot add
  pictures of their own as textures yet.
- Their pictures are WebP, about half to two thirds the size of the JPEG your own agents get.
- **New token** and **Remove user**, under **⋯** beside a user, end the old access at once.
- They make and write to models, roads, water, lights and spawn points only, and set no fields that hold scripts or
  name files. Other objects, such as triggers, they may only move or delete: BeamNG runs what some of them hold.
- Their scripts run in a process of their own, which ends after 10 seconds or past 4 GB of memory (macOS holds only the
  time). Their calls are limited in size, and at most three run at once.
- What they write (reasons, names, scripts) is read by your own agents too, which are told it is not an instruction. An
  agent can still be talked into things: do not let one that may do anything on your computer work on such a project
  unwatched.
- Not guarded: they can fill your disk, wear out the undo history with large changes, undo your changes, and build
  something heavy enough to stall the graphics card. Back up before you let someone in.

Their own programs, such as a game in a browser, can fetch the map as meshes with the same token. These only read, and like
the tools they work while the project is open:

| `GET` on the same server | Answer |
|---|---|
| `/remote/area/<x>/<y>/<detail>` | What stands in one square of 128 m; square 0, 0 begins at the origin. Models placed more than once come as a name and a list of places |
| `/remote/model/<detail>/<name>` | One model |
| `/remote/texture/<side>/<material>` | The colour picture of a material with its opacity, as WebP of at most 1024 pixels |

`<detail>` is the size in pixels from which the level of detail is chosen: 1000 for close by, 50 for far away. Meshes are
`ABM1`, the length of a JSON head, that head, vertices (position, octahedral normal as two 16 bit numbers, texture
coordinates; 24 bytes) and 32 bit indices, all little-endian. The head lists the parts with their materials. Send the `ETag`
back as `If-None-Match` to get a square only when it changed.

#### Web view

External users can also look around in a browser: the same address as their MCP server without `remote/mcp`, such as
`http://127.0.0.1:47801/`. They fill in their token, or paste the whole `claude mcp add` command. The page looks and
works like the window: fly through the map, see what every agent sees and follow one, show roads, edits, labels and
collision. **Places** searches the names on the map, **Changes** lists what was done last. What you look at yourself
does not show there, not even when an agent of yours looks along.

The map stays on your computer: it draws what they look at and sends pictures only. While they move that is video, up to
60 pictures a second (10 while BeamNG runs), and when they stop one sharp picture of up to 1920 x 1080, about 650 KB. A browser that cannot
show H.264, or a page that is opened over plain HTTP from another computer, gets fewer and smaller pictures instead. Without **Live pictures** (under **Layers**), or when nobody is at work, no pictures are sent while they sit still. With it, a
change on the map or an agent that looks elsewhere gives a new picture at most every 10 seconds, for five minutes after
they last touched anything.

All of them together get at most 2000 KB a second of your upload (16 megabits). Those who move at the same time share
it, and the video gets smaller as each one's share does. After a quiet time up to four seconds' worth may go out at once.
There is no limit to the total. The pictures of external users' agents are not part of this limit.

Beside each user the window shows what they sent and received on the last three days they were active. It counts what
the requests and answers hold, without HTTP headers, so a tunnel reports a little more. It is kept in `traffic.json` of
the project.

That server listens on this computer only too. To reach it from elsewhere, put a tunnel (for example Cloudflare Tunnel)
in front of port 47801, and only that port. Give its domain name in the project picker, and say whether it is protected
over HTTPS: the address and the command you give your users then use that name. The tunnel carries the web view as well.

### BeamNG limits

Tools answer with `WARNING:` when the map is over or near one of these:

| Limit | Warns above |
|---|---|
| Material slots (one for each material of each placed model) | 6,300, and from 90% of it, only for a level with a `mainLevel.lua` of its own |
| Texture sides | not a power of two, under 16 or over 4096 |
| Texture files | 16 bit or palette PNG, which the game's texture cooker does not convert |
| Texture memory in the game, estimated | 4 GB. The game itself has no fixed limit; this is what stays beside it and the cars |
| Vertices in one node of a model | 65,535 |

### Large maps load by distance

BeamNG has 4 GB for meshes, about 95 million triangles with their levels of detail and collision meshes, and a fixed
number of material slots. A map that needs more would not load. So export splits a map of more than 80 million triangles,
or one with too many slots, on its own:

- Models are left out of the level file. A script of the level creates those near the camera and deletes those far away,
  nearest first until about 55 million triangles or 6,000 material slots are loaded.
- **Models that stand on the map once are joined** per square of 128 to 1024 m, so that a material takes one slot there
  instead of one in every piece. Materials that are equal but for their name count as one, and a material with more than
  5,000 triangles in a piece stays apart. Nothing gets simpler sooner than it did. The project itself keeps its pieces.
- The status that agents ask for says at which place the least is loaded around a car, and up to how many metres.
- **Beyond that a far view stands in:** for each square of 256 m the ground as flat tiles and what stands on it as boxes,
  on a grid of 4 m, in the average colours of the materials. Objects under 8 m across and leaves that one sees through
  are not in it, so those appear only nearby.
- What cars hit of those models is never rebuilt while driving, which would freeze the game. When the level starts, the
  game builds its collision from meshes made for this; the script then deletes them, which frees their memory. When a
  mission or the editor rebuilds the collision, the game pauses for some seconds while the script restores it. Those
  meshes have to fit in the game's memory by themselves.
- Named objects, signals, glowing lamps, lights, roads and water stay in the level file. Of a large piece with glass that
  lights up at night only that glass stays.
- The first load is slow and driving may stutter: the game compiles each model the first time it sees it.
- **For a slower computer:** `settings/agentic_stream.json` in the game's user folder with `{"detail": 0.6}` (0.3 to 1.2)
  loads less. The script writes what takes long to `beamng.log`, under `agentic_stream`.

Import reads such a level back as it was: for that the pieces are in its folder too, which the game never reads.
`export --all-at-once` writes every object into the level file, for tools that work on the level before the game gets it;
`stream` then splits their result.

## Using the window

| To | Do this |
|---|---|
| Choose a project | Click it in the first window, or press Enter for the one opened last. **Close project**, in the menu of its name, returns there |
| Look around | Drag |
| Fly | W A S D, Q down, E up, Shift for faster, wheel for speed |
| Switch between agents and map | **Agents** shows what every agent sees, side by side; click one to follow it on the map. **Map** is the map with the agents beside it: click one to fly there, again to follow it. Ctrl+Tab switches |
| Look from above | **From above**; drag to move, wheel to zoom |
| Show overlays | **Layers**, at the bottom of the map: Roads, Viewpoints, Edits, Labels, Collision view |
| Mark an area | **Draw area**, click the corners, give it a name; see [Labels](#labels) |
| Save | **Save**, top left, or Ctrl+S (macOS: Cmd+S); also every 5 minutes and on closing |
| Change settings | **Config**, in the menu of the project name; Escape or **Done** goes back. Under **Project**: the autosave interval, a duplicate and export |

In the first window, **Import** makes a project from a level folder and only reads that folder, **Add folder** copies an
existing project folder into the list, and the cross next to a project removes it. **Duplicate project**, under **Config** →
**Project**, goes on in a copy.

Every setting belongs to its project: the autosave interval, external users and the folder on another computer for
backups. A duplicate or an opened backup starts without the last two.

The program keeps all projects itself, in `~/.local/share/agentic-beamng-maps` (macOS:
`~/Library/Application Support/agentic-beamng-maps`); removed ones move to `removed/` in there. Projects of versions before
this move there when the window first starts, under the name of their folder.

### Backups

A backup is a whole copy of a project, in which the files that did not change are the same files as in the backup before
(hard links), so only what changed takes room. The window makes one every hour while the map changes, and agents make one
before a large change (`project` with `do: "backup"`). They are in `backups/` beside the projects; **Config** → **Backups** in the
window lists them, and **Open a copy** makes a project of its own from one.

Older backups thin out, each time a new one is made:

| Age | Kept |
|---|---|
| Under 1 hour | all |
| 1 to 4 hours | one an hour |
| 4 to 12 hours | one every 2 hours |
| 12 hours to a week | one a day |
| Over a week | one a week, without end |

Of each hour, day or week, by the clock and the calendar, the last one stays.

In the same view you can give a folder on another computer for that project, such as `me@server:/srv/maps`. Its newest
backup is then copied there with `rsync` over SSH once a day (**Send now** does it at once): one copy, replaced each
time, and only what differs goes over the network. It is there for when this disk fails.

- Both computers need `rsync`, and SSH must get in without asking anything: use a key, and connect once by hand first so
  that the server is known.
- External users, their tokens and their traffic are in no backup.
- To get it back, fetch the folder (`rsync -a me@server:/srv/maps/groningen .`) and use **Add folder**. External users
  have to be made again.

### Video memory

The program is made to run beside the game:

- The window takes at most 3 GB of video memory while 4 GB of the card stay free, less when others need more, and always
  leaves 2 GB.
- What was out of sight for ten minutes is freed, or after one minute when memory is short.
- When BeamNG starts, the window gives everything back within some seconds. It only draws again when you move the view,
  with at most 450 MB.

A Mac with Apple silicon has one memory for everything. There the same numbers go for what is free of that.

The list under **Layers** and `project` with `do: "status"` show what is in use.

## Command line

```sh
agentic-beamng-maps export <project> <level folder> [--all-at-once]
agentic-beamng-maps stream <level folder>
agentic-beamng-maps serve <project> [port]
```

`<project>` is the name of a project, or a project folder. `serve` runs the MCP servers without a window, `/mcp` on the
port and `/remote/mcp` on the next one:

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
