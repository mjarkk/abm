use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use glam::Vec3;
use gpui::{prelude::FluentBuilder as _, *};
use parking_lot::Mutex;

use gpui_component::{
    ActiveTheme as _, Disableable as _, Icon, Root, Selectable as _, Sizable as _, Theme,
    ThemeMode, TitleBar,
    button::{Button, ButtonVariants as _},
    h_flex,
    input::{Input, InputEvent, InputState},
    scroll::ScrollableElement as _,
    tooltip::Tooltip,
    v_flex,
};
use gpui_kit_assets::IconName;

use crate::backup;
use crate::desktop;
use crate::labels;
use crate::mcp::{self, Addresses, Servers};
use crate::model::now;
use crate::overlay;
use crate::picker;
use crate::render::{Camera, Mode, Picture, View, game_runs};
use crate::session::{Agent, Eyes, Session};
use crate::users;

/// Often enough to see edits come in, rare enough to cost nothing when nobody works.
pub(crate) const LOOK_FOR_CHANGES: Duration = Duration::from_millis(150);
const WIDEST_IN_MOTION: f32 = 1600.0;
const WIDEST: f32 = 3440.0;
/// The list goes to two columns when it is this many times longer than what fits.
const TWO_COLUMNS_FROM: f32 = 2.5;
const CARD_TEXT: f32 = 74.0;
const CAPTION: f32 = 48.0;
const GAP: f32 = 8.0;
const AUTOSAVE_CHOICES: [u32; 6] = [0, 1, 2, 5, 10, 30];
/// An agent that did something so lately is at work: going back asks first.
const AT_WORK: Duration = Duration::from_secs(120);

#[cfg(target_os = "macos")]
actions!(agentic_beamng_maps, [Quit]);

/// macOS ends the process inside `run`, so all that must happen at the end happens here. It also comes by when the program is
/// quit from the Dock or the user logs out, which cannot be refused any more.
#[cfg(target_os = "macos")]
fn fit_into_macos(session: &Arc<Session>, cx: &mut App) {
    let last = session.clone();
    cx.on_app_quit(move |_| {
        if let Err(e) = desktop::end_anyway(&last) {
            desktop::notify(&format!("{e:#}"));
        }
        std::future::ready(())
    })
    .detach();
    let last = session.clone();
    cx.on_action(move |_: &Quit, _| end_beside(&last));
    cx.bind_keys([KeyBinding::new("cmd-q", Quit, None)]);
    cx.set_menus([Menu::new("Agentic BeamNG Maps")
        .items([MenuItem::action("Quit Agentic BeamNG Maps", Quit)])]);
    cx.activate(true);
}

/// The window waits for the picture in progress; `Editor` quits when all is ended.
fn end_beside(session: &Arc<Session>) {
    let session = session.clone();
    std::thread::spawn(move || desktop::end(&session));
}

pub(crate) fn quit(session: &Session, cx: &mut App) {
    #[cfg(target_os = "macos")]
    if session.starts_again()
        && let Ok(bundle) = desktop::bundle()
    {
        cx.set_restart_path(bundle);
        return cx.restart();
    }
    #[cfg(not(target_os = "macos"))]
    let _ = session;
    cx.quit()
}

/// Asks which project to open, then shows it, until the last window is closed.
pub fn run(session: Arc<Session>, reopen: Option<String>) {
    gpui_platform::application()
        .with_assets(gpui_kit_assets::AllAssets)
        .run(move |cx| {
            gpui_component::init(cx);
            Theme::change(ThemeMode::Dark, None, cx);
            #[cfg(target_os = "macos")]
            fit_into_macos(&session, cx);
            // One window takes the place of the other: the new one is there before the old one goes.
            cx.on_window_closed(|cx, _| {
                if cx.windows().is_empty() {
                    cx.quit();
                }
            })
            .detach();
            let window = picker::open(session, reopen, cx);
            cx.spawn(async move |cx| {
                if let Err(e) = window.await {
                    eprintln!("cannot open a window: {e:#}");
                    cx.update(|cx| cx.quit());
                }
            })
            .detach();
        });
}

pub(crate) fn window_options(
    wanted: Size<Pixels>,
    smallest: Size<Pixels>,
    cx: &App,
) -> WindowOptions {
    WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(Bounds::centered(None, wanted, cx))),
        window_min_size: Some(smallest),
        titlebar: Some(TitleBar::title_bar_options()),
        window_decorations: Some(WindowDecorations::Client),
        app_id: Some(desktop::APP_ID.into()),
        ..Default::default()
    }
}

/// Of every window of the program: closing it ends the program.
pub(crate) fn set_up(session: &Arc<Session>, window: &mut Window, cx: &mut App) {
    window.set_window_title("Agentic BeamNG Maps");
    let last = session.clone();
    window.on_window_should_close(cx, move |_, _| {
        end_beside(&last);
        false
    });
}

/// The window of the open project.
pub(crate) fn open_editor(
    session: Arc<Session>,
    servers: Servers,
    cx: &mut App,
) -> Task<anyhow::Result<WindowHandle<Root>>> {
    let options = window_options(size(px(1600.), px(950.)), size(px(800.), px(500.)), cx);
    cx.open_window(options, move |window, cx| {
        set_up(&session, window, cx);
        let view = cx.new(|cx| Editor::new(session, servers, window, cx));
        cx.new(|cx| Root::new(view, window, cx))
    })
}

/// Everything a picture depends on; the same key means the same picture.
#[derive(Clone, PartialEq)]
struct Key {
    camera: Camera,
    width: u32,
    height: u32,
    world: Option<PathBuf>,
    rev: u64,
    agents: Vec<(String, u64, u64)>,
    show: [bool; 4],
    /// Corners drawn so far, and whether they are closed.
    outline: (usize, bool),
    mode: Mode,
}

struct Label {
    text: String,
    color: [f32; 3],
    x: f32,
    y: f32,
    outside: bool,
}

/// `4.2 MB`.
fn amount(bytes: u64) -> String {
    let (mut n, mut unit) = (bytes as f64, "B");
    for next in ["KB", "MB", "GB", "TB"] {
        if n < 1024.0 {
            break;
        }
        (n, unit) = (n / 1024.0, next);
    }
    match unit {
        "B" | "KB" => format!("{n:.0} {unit}"),
        _ => format!("{n:.1} {unit}"),
    }
}

/// `2026-12-09` -> `9 Dec`.
fn short_day(day: &str) -> String {
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    let number = |at| day.get::<std::ops::Range<usize>>(at)?.parse::<usize>().ok();
    let month = number(5..7).and_then(|m| MONTHS.get(m.checked_sub(1)?));
    match (number(8..10), month) {
        (Some(d), Some(month)) => format!("{d} {month}"),
        _ => day.to_owned(),
    }
}

/// Bars of what a user sent and received on the last three days with any of it, the latest at the right.
fn traffic_graph(
    days: Option<&BTreeMap<String, users::Bytes>>,
    (up, down): (Hsla, Hsla),
    muted: Hsla,
) -> Div {
    const HIGH: f32 = 44.0;
    let graph = v_flex().w(px(240.)).flex_shrink_0().gap_1().text_xs();
    let mut last: Vec<_> = days.into_iter().flatten().rev().take(3).collect();
    last.reverse();
    if last.is_empty() {
        return graph.child(div().text_color(muted).child("No data yet"));
    }
    let both = last.iter().flat_map(|(_, b)| [b.sent, b.received]);
    let most = both.max().unwrap_or_default().max(1) as f32;
    let bar = |bytes: u64, color: Hsla| {
        // What is there at all can be seen.
        let high = match bytes {
            0 => 0.0,
            n => (n as f32 / most * HIGH).max(2.0),
        };
        div().w(px(14.)).h(px(high)).rounded_t_sm().bg(color)
    };
    let columns = last.into_iter().map(|(day, bytes)| {
        v_flex()
            .flex_1()
            .items_center()
            .child(
                h_flex()
                    .h(px(HIGH))
                    .items_end()
                    .gap_1()
                    .child(bar(bytes.sent, up))
                    .child(bar(bytes.received, down)),
            )
            .child(div().text_color(muted).child(short_day(day)))
            .child(div().text_color(up).child(amount(bytes.sent)))
            .child(div().text_color(down).child(amount(bytes.received)))
    });
    graph
        .child(
            h_flex()
                .justify_center()
                .gap_3()
                .child(div().text_color(up).child("sent"))
                .child(div().text_color(down).child("received")),
        )
        .child(h_flex().items_start().children(columns))
}

#[derive(Clone, Copy, PartialEq)]
enum Watching {
    Agents,
    Map,
    Users,
    Backups,
}

struct Editor {
    session: Arc<Session>,
    server: Addresses,
    /// Stopped when the project is left.
    servers: Arc<Mutex<Option<Servers>>>,
    /// The project the fields below are about.
    of: Option<PathBuf>,
    focus: FocusHandle,
    /// Where the name of a new external user is typed.
    name_input: Entity<InputState>,
    /// Where backups are sent to.
    destination_input: Entity<InputState>,
    /// Whether a backup was on its way when the window was last drawn.
    was_sending: bool,
    /// `Session::traffic_written` when the window was last drawn.
    traffic_seen: u64,
    camera: Camera,
    speed: f32,
    keys: HashSet<String>,
    last_step: Option<Instant>,
    drag: Option<Point<Pixels>>,
    moved: Instant,
    /// Place and size of the picture in the window, and pixels per unit.
    area: (Bounds<Pixels>, f32),
    frame: Option<Arc<RenderImage>>,
    drawn: Option<Key>,
    waiting: bool,
    problem: Option<SharedString>,
    roads: bool,
    viewpoints: bool,
    edits: bool,
    labelled: bool,
    /// Corners of an area that is being drawn.
    outline: Option<Vec<[f32; 3]>>,
    /// The outline is closed and waits for its name.
    naming: bool,
    /// Where that name is typed.
    area_input: Entity<InputState>,
    /// Where the button went down, to tell a click from a drag.
    pressed: Option<Point<Pixels>>,
    mode: Mode,
    follow: Option<String>,
    /// Per agent: number of its picture, width it was made for, picture.
    thumbs: HashMap<String, (u64, u32, Arc<RenderImage>)>,
    list_height: f32,
    /// Size of the agents view, and pixels per unit.
    grid: (Size<Pixels>, f32),
    watching: Watching,
    copied: bool,
    outdated: bool,
    _tick: Task<()>,
    _enter: [Subscription; 3],
}

fn image_of(width: u32, height: u32, pixels: Vec<u8>) -> Option<Arc<RenderImage>> {
    // GPUI wants blue first as well, whatever the type says.
    let buffer = image::RgbaImage::from_raw(width, height, pixels)?;
    Some(Arc::new(RenderImage::new(vec![image::Frame::new(buffer)])))
}

fn rgb_of(c: [f32; 3]) -> Rgba {
    Rgba {
        r: c[0],
        g: c[1],
        b: c[2],
        a: 1.0,
    }
}

fn dot(color: [f32; 3]) -> Div {
    div().size_3().flex_none().rounded_full().bg(rgb_of(color))
}

fn purpose_of(a: &Agent) -> String {
    a.purpose.clone().unwrap_or("nothing changed yet".into())
}

/// Icon and explanation of what an agent did last.
fn sign_of(a: &Agent) -> (IconName, String) {
    let sign = |icon, text: &str| (icon, text.to_owned());
    match a.doing.as_str() {
        "looking" => sign(IconName::Eye, "Looking"),
        "searching" => sign(IconName::Search, "Searching objects"),
        "searching models" => sign(IconName::Boxes, "Searching models"),
        "materials" => sign(IconName::Palette, "Working on materials"),
        "measuring" => sign(IconName::MousePointerClick, "Picking a point"),
        "measuring heights" => sign(IconName::Ruler, "Measuring heights"),
        "checking" => sign(IconName::ListChecks, "Checking for faults"),
        "reading history" => sign(IconName::ScrollText, "Reading the history"),
        "exporting" => sign(IconName::Upload, "Exporting"),
        "project" => sign(IconName::FolderOpen, "Working on the project"),
        d if d.starts_with("undid") => sign(IconName::Undo2, "Undoing a change"),
        _ if a.purpose.as_ref() == Some(&a.doing) => sign(IconName::Pencil, "Editing"),
        d => sign(IconName::Pencil, d),
    }
}

fn activity(id: (&'static str, usize), a: &Agent, muted: Hsla) -> impl IntoElement + use<> {
    let (icon, text) = sign_of(a);
    let ago = a.last.elapsed().as_secs();
    let ago = match ago {
        0..60 => format!("{ago} s"),
        _ => format!("{} min", ago / 60),
    };
    let tip = format!("{text}, {ago} ago; {} edits in total", a.edits);
    h_flex()
        .id(id)
        .flex_none()
        .gap_1()
        .text_xs()
        .text_color(muted)
        .child(Icon::new(icon).xsmall())
        .child(ago)
        .child(div().w_1())
        .child(Icon::new(IconName::SquarePen).xsmall())
        .child(a.edits.to_string())
        .tooltip(move |window, cx| Tooltip::new(tip.clone()).build(window, cx))
}

/// Width and height of a tile, so that `n` of them fill `w` by `h` with the largest pictures.
/// Pictures stay between 4:3 and 2:1: agents mostly send 16:9, and more would be cut off.
fn tiles(n: usize, w: f32, h: f32) -> (f32, f32) {
    let n = n.max(1);
    let room = |columns: usize| {
        let (rows, columns) = (n.div_ceil(columns) as f32, columns as f32);
        (
            ((w - GAP * (columns + 1.0)) / columns).max(0.0),
            ((h - GAP * (rows + 1.0)) / rows - CAPTION).max(0.0),
        )
    };
    let seen = |(wide, high): (f32, f32)| high.min(wide * 9.0 / 16.0);
    let (wide, high) = (1..=n)
        .map(room)
        .max_by(|a, b| seen(*a).total_cmp(&seen(*b)))
        .unwrap_or_default();
    // Below this nothing can be seen any more; the view scrolls instead.
    if seen((wide, high)) < 135.0 {
        return (240.0, 135.0 + CAPTION);
    }
    let high = high.min(wide * 0.75);
    (wide.min(high * 2.0).floor(), (high + CAPTION).floor())
}

#[cfg(test)]
mod tests {
    use super::{CAPTION, GAP, tiles};

    #[test]
    fn tiles_fill_the_view_without_running_over() {
        for n in 1..=24 {
            let (w, h) = (1600.0, 900.0);
            let (tw, th) = tiles(n, w, h);
            let columns = ((w - GAP) / (tw + GAP)).floor() as usize;
            let rows = n.div_ceil(columns) as f32;
            assert!(
                rows * (th + GAP) + GAP <= h + 1.0 && th > CAPTION,
                "{n}: {tw} x {th}"
            );
        }
        assert_eq!(tiles(500, 1600.0, 900.0).0, 240.0);
        assert!(tiles(0, 0.0, 0.0).0 > 0.0);
    }
}

impl Editor {
    fn new(
        session: Arc<Session>,
        servers: Servers,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let name_input = cx.new(|cx| InputState::new(window, cx).placeholder("Name of a new user"));
        let enter = cx.subscribe_in(
            &name_input,
            window,
            |this, _, e: &InputEvent, window, cx| {
                if matches!(e, InputEvent::PressEnter { .. }) {
                    this.add_user(window, cx);
                }
            },
        );
        let destination_input =
            cx.new(|cx| InputState::new(window, cx).placeholder("user@server:/folder"));
        let entered = cx.subscribe_in(
            &destination_input,
            window,
            |this, _, e: &InputEvent, _, cx| {
                if matches!(e, InputEvent::PressEnter { .. }) {
                    this.set_destination(cx);
                }
            },
        );
        let area_input = cx.new(|cx| InputState::new(window, cx).placeholder("Name of the area"));
        let named = cx.subscribe_in(
            &area_input,
            window,
            |this, _, e: &InputEvent, window, cx| {
                if matches!(e, InputEvent::PressEnter { .. }) {
                    this.save_area(window, cx);
                }
            },
        );
        let focus = cx.focus_handle();
        window.focus(&focus, cx);
        let tick = cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(LOOK_FOR_CHANGES).await;
                let ended = this.update(cx, |this, cx| {
                    if this.session.ended() {
                        quit(&this.session, cx);
                        return true;
                    }
                    if !this.outdated && desktop::replaced() {
                        this.outdated = true;
                        cx.notify();
                    }
                    let sending = this.watching == Watching::Backups && this.session.sending();
                    let traffic = match this.watching {
                        Watching::Users => this.session.traffic_written(),
                        _ => this.traffic_seen,
                    };
                    if this.key().is_some_and(|k| this.wants(&k))
                        || this.busy()
                        || sending != this.was_sending
                        || traffic != this.traffic_seen
                    {
                        this.was_sending = sending;
                        this.traffic_seen = traffic;
                        cx.notify();
                    }
                    false
                });
                if ended.unwrap_or(true) {
                    return;
                }
            }
        });
        let mut me = Self {
            session,
            server: servers.addresses.clone(),
            servers: Arc::new(Mutex::new(Some(servers))),
            of: None,
            focus,
            name_input,
            destination_input,
            was_sending: false,
            traffic_seen: 0,
            camera: Camera {
                eye: Vec3::new(0., -200., 120.),
                at: Vec3::ZERO,
                fov: 60.,
                flat: None,
            },
            speed: 30.0,
            keys: HashSet::new(),
            last_step: None,
            drag: None,
            moved: Instant::now(),
            area: (Bounds::default(), 1.0),
            frame: None,
            drawn: None,
            waiting: false,
            problem: None,
            roads: false,
            viewpoints: true,
            edits: true,
            labelled: false,
            outline: None,
            naming: false,
            area_input,
            pressed: None,
            mode: Mode::Game,
            follow: None,
            thumbs: HashMap::new(),
            list_height: 0.0,
            grid: Default::default(),
            watching: Watching::Agents,
            copied: false,
            outdated: false,
            _tick: tick,
            _enter: [enter, entered, named],
        };
        me.go_to_start();
        me
    }

    fn busy(&self) -> bool {
        self.session.busy.load(Ordering::Acquire)
    }

    /// Runs slow work beside the window; its outcome shows in the status line.
    fn work(
        &self,
        cx: &mut Context<Self>,
        job: impl FnOnce(&Session) -> anyhow::Result<()> + Send + 'static,
    ) {
        let session = self.session.clone();
        cx.spawn(async move |this, cx| {
            let done = cx.background_spawn(async move {
                let r = job(&session);
                if let Err(e) = &r {
                    session.say(format!("Failed: {e:#}"));
                }
            });
            done.await;
            this.update(cx, |_, cx| cx.notify()).ok();
        })
        .detach();
        cx.notify();
    }

    /// Another project may have taken the place of this one: a copy, or one that an agent opened.
    fn follow_project(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let dir = self.session.dir();
        if dir.is_none() || dir == self.of {
            return;
        }
        self.of = dir;
        (self.outline, self.naming) = (None, false);
        let to = self.session.destination().unwrap_or_default();
        self.destination_input
            .update(cx, |input, cx| input.set_value(to, window, cx));
    }

    fn back(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let agents = self.session.agents();
        if !agents.iter().any(|a| a.last.elapsed() < AT_WORK) {
            return self.leave(window, cx);
        }
        let answer = window.prompt(
            PromptLevel::Warning,
            "Agents are at work",
            Some("Going back stops the MCP server."),
            &["Stay", "Go back"],
            cx,
        );
        cx.spawn_in(window, async move |this, cx| {
            if answer.await == Ok(1) {
                this.update_in(cx, |this, window, cx| this.leave(window, cx))
                    .ok();
            }
        })
        .detach();
    }

    /// Closes the project and goes back to the window that asks for one.
    fn leave(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (session, servers) = (self.session.clone(), self.servers.clone());
        let here = window.window_handle();
        cx.spawn(async move |_, cx| {
            let leaving = session.clone();
            let left =
                cx.background_spawn(
                    async move { leaving.leave(move || drop(servers.lock().take())) },
                );
            let done = match left.await {
                Ok(()) => {
                    let picker = cx.update(|cx| picker::open(session.clone(), None, cx));
                    picker.await.map(|_| ())
                }
                Err(e) => Err(e),
            };
            match done {
                Ok(()) => {
                    here.update(cx, |_, window, _| window.remove_window()).ok();
                }
                Err(e) => session.say(format!("Failed: {e:#}")),
            }
        })
        .detach();
    }

    fn go_to_start(&mut self) {
        let Ok(world) = self.session.world() else {
            return;
        };
        let w = world.read();
        let spawn = w
            .objects
            .values()
            .find(|o| &*o.class == "SpawnSphere")
            .map(|o| o.position());
        let at = spawn.unwrap_or_default();
        self.camera = Camera {
            eye: at + Vec3::new(-60., -90., 55.),
            at,
            fov: 60.,
            flat: None,
        };
        self.follow = None;
    }

    fn pick_new(
        &mut self,
        name: String,
        cx: &mut Context<Self>,
        then: impl FnOnce(&mut Self, PathBuf, &mut Context<Self>) + 'static,
    ) {
        let start = std::env::var_os("HOME")
            .map(PathBuf::from)
            .unwrap_or_default();
        let answer = cx.prompt_for_new_path(&start, Some(&name));
        cx.spawn(async move |this, cx| {
            let picked = answer.await;
            this.update(cx, |this, cx| match picked {
                Ok(Ok(Some(path))) => then(this, path, cx),
                Ok(Err(e)) => this
                    .session
                    .say(format!("Cannot show the file window: {e:#}")),
                _ => {}
            })
            .ok();
        })
        .detach();
    }

    fn moving(&self) -> bool {
        self.drag.is_some()
            || !self.keys.is_empty()
            || self.moved.elapsed() < Duration::from_millis(200)
    }

    fn key(&self) -> Option<Key> {
        let dir = self.session.dir()?;
        // An edit in progress holds the world for a moment; the next tick tries again.
        let rev = self.session.world().ok()?.try_read()?.rev;
        let (bounds, scale) = self.area;
        let (w, h) = (
            f32::from(bounds.size.width) * scale,
            f32::from(bounds.size.height) * scale,
        );
        if w < 16.0 || h < 16.0 {
            return None;
        }
        let shrink = (if self.moving() {
            WIDEST_IN_MOTION
        } else {
            WIDEST
        } / w)
            .min(1.0);
        let agents = self.session.agents();
        Some(Key {
            camera: self.camera,
            width: (w * shrink) as u32,
            height: (h * shrink) as u32,
            world: Some(dir),
            rev,
            // Marks fade slowly: a new picture every ten seconds is enough for that.
            agents: agents
                .iter()
                .map(|a| {
                    (
                        a.name.clone(),
                        a.seen.as_ref().map_or(0, |s| s.number + 1),
                        a.last.elapsed().as_secs() / 10,
                    )
                })
                .collect(),
            show: [self.roads, self.viewpoints, self.edits, self.labelled],
            outline: (self.outline.as_ref().map_or(0, Vec::len), self.naming),
            mode: self.mode,
        })
    }

    /// Beside the running game only what the person does themselves gives a new picture, not the work of the agents.
    fn wants(&self, key: &Key) -> bool {
        let Some(drawn) = &self.drawn else {
            return true;
        };
        let by_person = |k: &Key| (k.camera, k.width, k.height, k.show, k.outline, k.mode);
        match by_person(drawn) == by_person(key) && drawn.world == key.world {
            true => drawn != key && !game_runs(),
            false => true,
        }
    }

    fn request_picture(&mut self, cx: &mut Context<Self>) {
        let Some(key) = self.key().filter(|k| !self.waiting && self.wants(k)) else {
            return;
        };
        let Ok(world) = self.session.world() else {
            return;
        };
        let mut view = View {
            camera: key.camera,
            width: key.width,
            height: key.height,
            mode: key.mode,
            marked: vec![],
            lines: vec![],
            flats: vec![],
            on_top: false,
        };
        {
            let w = world.read();
            let agents = self.session.agents();
            if self.roads {
                let (c, r) = overlay::center_of(&key.camera);
                overlay::roads(&w, c, r.max(500.0), &mut view.lines, &mut view.flats);
            }
            if self.edits {
                overlay::fresh_edits(&w, &agents, 300, &mut view.lines);
            }
            if self.viewpoints {
                overlay::viewpoints(&self.elsewhere(&agents), &mut view.lines);
            }
            if self.labelled {
                let all = labels::read(&w).unwrap_or_default();
                overlay::labelled(&all, &mut view.lines);
                // Lines are all on top or none: from above, roofs would hide the outlines.
                view.on_top = key.camera.flat.is_some();
            }
            if let Some(corners) = &self.outline {
                overlay::drawing(corners, self.naming, &mut view.lines);
                view.on_top = true;
            }
        }
        self.waiting = true;
        self.drawn = Some(key);
        let (tx, rx) = futures::channel::oneshot::channel();
        self.session.renderer.request(view, true, move |p| {
            tx.send(p).ok();
        });
        cx.spawn(async move |this, cx| {
            let picture = rx.await;
            this.update(cx, |this, cx| {
                this.waiting = false;
                match picture {
                    Ok(Ok(Picture {
                        width,
                        height,
                        pixels,
                        ..
                    })) => {
                        this.problem = None;
                        let old =
                            std::mem::replace(&mut this.frame, image_of(width, height, pixels));
                        if let Some(old) = old {
                            cx.drop_image(old, None);
                        }
                    }
                    Ok(Err(e)) => this.problem = Some(format!("{e:#}").into()),
                    Err(_) => {}
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn add_user(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let name = self.name_input.read(cx).value().trim().to_owned();
        if name.is_empty() {
            return;
        }
        match self.session.add_user(&name) {
            Ok(_) => {
                self.name_input
                    .update(cx, |input, cx| input.set_value("", window, cx));
            }
            Err(e) => self.session.say(format!("Failed: {e:#}")),
        }
        cx.notify();
    }

    fn set_destination(&mut self, cx: &mut Context<Self>) {
        let to = self.destination_input.read(cx).value().to_string();
        if let Err(e) = self.session.set_destination(&to) {
            self.session.say(format!("Failed: {e:#}"));
        }
        cx.notify();
    }

    fn map_shown(&self) -> bool {
        self.watching == Watching::Map
    }

    fn tell_view(&self) {
        let size = self.area.0.size;
        let (w, h) = (f32::from(size.width), f32::from(size.height));
        let drawn = w >= 16.0 && h >= 16.0;
        *self.session.person.lock() = self.session.dir().map(|_| Eyes {
            camera: self.camera,
            aspect: if drawn { w / h } else { 16.0 / 9.0 },
            on_map: self.map_shown(),
            mode: self.mode,
            roads: self.roads,
        });
    }

    /// Agents with a viewpoint of their own; one that looks through this window has none to show.
    fn elsewhere(&self, agents: &[Agent]) -> Vec<Agent> {
        let same = |a: &Agent| a.seen.as_ref().is_some_and(|s| s.camera == self.camera);
        agents.iter().filter(|a| !same(a)).cloned().collect()
    }

    fn follow_agent(&mut self) {
        let Some(name) = self.follow.clone() else {
            return;
        };
        if let Some(seen) = self.session.agent(&name).and_then(|a| a.seen) {
            self.camera = seen.camera;
        }
    }

    fn step(&mut self, window: &mut Window) {
        let time = self
            .last_step
            .replace(Instant::now())
            .map_or(0.0, |t| t.elapsed().as_secs_f32().min(0.1));
        if self.keys.is_empty() {
            self.last_step = None;
            return;
        }
        let held = |k: &str| self.keys.contains(k) as i32 as f32;
        let (right, up, forward) = self.camera.axes();
        let fast = if window.modifiers().shift { 4.0 } else { 1.0 };
        let shift = match self.camera.flat {
            Some(size) => {
                (right * (held("d") - held("a")) + up * (held("w") - held("s"))) * size * 0.6
            }
            None => {
                (forward * (held("w") - held("s"))
                    + right * (held("d") - held("a"))
                    + Vec3::Z * (held("e") - held("q")))
                    * self.speed
            }
        };
        self.shift(shift * time * fast);
        window.request_animation_frame();
    }

    fn shift(&mut self, by: Vec3) {
        self.camera.eye += by;
        self.camera.at += by;
        self.moved = Instant::now();
        self.follow = None;
    }

    fn dragged(&mut self, to: Point<Pixels>) {
        let Some(from) = self.drag.replace(to) else {
            return;
        };
        let (dx, dy) = (f32::from(to.x - from.x), f32::from(to.y - from.y));
        let height = f32::from(self.area.0.size.height).max(1.0);
        let (right, up, forward) = self.camera.axes();
        if let Some(size) = self.camera.flat {
            self.shift((up * dy - right * dx) * size / height);
            return;
        }
        let yaw = forward.y.atan2(forward.x) - dx * 0.0035;
        let pitch = (forward.z.clamp(-1.0, 1.0).asin() - dy * 0.0035).clamp(-1.54, 1.54);
        let (sin, cos) = yaw.sin_cos();
        self.camera.at =
            self.camera.eye + Vec3::new(cos * pitch.cos(), sin * pitch.cos(), pitch.sin()) * 10.0;
        self.moved = Instant::now();
        self.follow = None;
    }

    fn scrolled(&mut self, by: f32) {
        match &mut self.camera.flat {
            Some(size) => *size = (*size * (1.0 - by * 0.002)).clamp(10.0, 12_000.0),
            None => self.speed = (self.speed * (1.0 + by * 0.004)).clamp(1.0, 1000.0),
        }
        self.moved = Instant::now();
    }

    fn toggle_map(&mut self) {
        let c = &self.camera;
        self.camera = match c.flat {
            Some(_) => Camera {
                eye: c.at + Vec3::new(0., -80., 60.),
                at: c.at,
                fov: 60.,
                flat: None,
            },
            None => Camera::above(c.eye.x, c.eye.y, 0.0, 700.0),
        };
        self.follow = None;
    }

    /// Where a corner of the outline shows in the picture, in units of the window from its corner.
    fn on_screen(&self, p: [f32; 3]) -> Option<(f32, f32)> {
        let size = self.area.0.size;
        let (w, h) = (f32::from(size.width), f32::from(size.height));
        let (x, y, _) = self.camera.project(p.into(), w, h)?;
        (x >= 0.0 && y >= 0.0 && x <= w && y <= h).then_some((x, y))
    }

    /// A click while drawing: another corner, or back on the first one, which closes the outline.
    fn corner(&mut self, at: Point<Pixels>, window: &mut Window, cx: &mut Context<Self>) {
        let Some(corners) = self.outline.as_ref().filter(|_| !self.naming) else {
            return;
        };
        let bounds = self.area.0;
        let (x, y) = (
            f32::from(at.x - bounds.origin.x),
            f32::from(at.y - bounds.origin.y),
        );
        let first = corners.first().and_then(|p| self.on_screen(*p));
        if corners.len() >= 3 && first.is_some_and(|(a, b)| (x - a).hypot(y - b) < 12.0) {
            return self.close_outline(window, cx);
        }
        let (w, h) = (f32::from(bounds.size.width), f32::from(bounds.size.height));
        let (from, dir) = self.camera.ray(x, y, w, h);
        let Ok(world) = self.session.world() else {
            return;
        };
        // The sky has no place on the map.
        let Some(hit) = mcp::first_hit(&world.read(), from, dir) else {
            return;
        };
        if let Some(corners) = &mut self.outline {
            corners.push(hit.pos.into());
        }
        cx.notify();
    }

    fn close_outline(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.naming || self.outline.as_ref().is_none_or(|c| c.len() < 3) {
            return;
        }
        self.naming = true;
        self.keys.clear();
        self.area_input.update(cx, |input, cx| {
            input.set_value("", window, cx);
            input.focus(window, cx);
        });
        cx.notify();
    }

    fn stop_drawing(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        (self.outline, self.naming) = (None, false);
        window.focus(&self.focus, cx);
        cx.notify();
    }

    /// Makes the label; an area that has this name already is drawn anew.
    fn save_area(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let name = self.area_input.read(cx).value().trim().to_owned();
        let Some(corners) = self.outline.as_ref().filter(|_| self.naming) else {
            return;
        };
        let Ok(world) = self.session.world() else {
            return;
        };
        let area = labels::Set {
            name,
            // Without heights: the outline lies on the ground, also where a roof was clicked.
            area: Some(corners.iter().map(|p| vec![p[0], p[1]]).collect()),
            ..Default::default()
        };
        match labels::change(&world, "person", &[area], &[]) {
            Ok(_) => self.stop_drawing(window, cx),
            Err(e) => {
                self.session.say(format!("Failed: {e:#}"));
                cx.notify();
            }
        }
    }

    fn fly_to(&mut self, agent: &Agent) {
        self.follow = None;
        match (&agent.seen, agent.focus) {
            (_, Some(f)) if self.camera.flat.is_some() => {
                self.shift(Vec3::new(f.x, f.y, 0.0) - self.camera.at)
            }
            (Some(s), _) if s.camera.flat.is_none() => {
                // A little behind, so that the outline of its view is in sight.
                let back = s.camera.axes().2 * 9.0;
                self.camera = Camera {
                    eye: s.camera.eye - back + Vec3::Z * 3.0,
                    fov: 60.0,
                    ..s.camera
                };
            }
            (Some(s), _) => self.camera = s.camera,
            (None, Some(f)) => {
                self.camera = Camera {
                    eye: f + Vec3::new(-20., -30., 22.),
                    at: f,
                    fov: 60.,
                    flat: None,
                };
            }
            _ => {}
        }
    }

    /// Names of streets, areas and spots over the picture.
    fn place_names(&self, w: f32, h: f32) -> Vec<Label> {
        let Some(world) = self.session.world().ok().filter(|_| self.labelled) else {
            return vec![];
        };
        let all = labels::read(&world.read()).unwrap_or_default();
        overlay::names(&all, &self.camera, (w, h), 60)
            .into_iter()
            .map(|(text, x, y)| Label {
                x: (x - text.chars().count() as f32 * 3.5 - 8.0).max(0.0),
                y: (y - 9.0).max(0.0),
                text,
                color: overlay::LABEL,
                outside: false,
            })
            .collect()
    }

    fn labels(&self) -> Vec<Label> {
        let size = self.area.0.size;
        let (w, h) = (f32::from(size.width), f32::from(size.height));
        let mut all = self.place_names(w, h);
        if !self.viewpoints {
            return all;
        }
        let agents = self
            .elsewhere(&self.session.agents())
            .into_iter()
            .filter_map(|a| {
                let place = match &a.seen {
                    Some(s) if s.camera.flat.is_none() => s.camera.eye,
                    _ => a.focus?,
                };
                let (right, up, forward) = self.camera.axes();
                let (x, y) = match self.camera.project(place, w, h) {
                    Some((x, y, _)) => (x, y),
                    None => {
                        // Behind you: show it at the edge on the side to turn to.
                        let d = place
                            - self.camera.eye
                            - forward * (place - self.camera.eye).dot(forward);
                        (w / 2.0 + d.dot(right) * 1e4, h / 2.0 - d.dot(up) * 1e4)
                    }
                };
                let inside = (4.0..w - 4.0).contains(&x) && (4.0..h - 4.0).contains(&y);
                Some(Label {
                    text: format!("{}: {}", a.name, a.purpose.as_ref().unwrap_or(&a.doing)),
                    color: a.color,
                    x: x.clamp(8.0, (w - 180.0).max(8.0)),
                    y: (y - 30.0).clamp(8.0, (h - 34.0).max(8.0)),
                    outside: !inside,
                })
            });
        all.extend(agents);
        all
    }

    fn thumbnail(
        &mut self,
        a: &Agent,
        width: u32,
        cx: &mut Context<Self>,
    ) -> Option<Arc<RenderImage>> {
        let seen = a.seen.as_ref()?;
        let width = width.min(seen.width);
        if let Some((n, w, image)) = self.thumbs.get(&a.name)
            && (*n, *w) == (seen.number, width)
        {
            return Some(image.clone());
        }
        let full = image::RgbaImage::from_raw(seen.width, seen.height, seen.pixels.to_vec())?;
        let height = (width * seen.height / seen.width.max(1)).clamp(1, width * 2);
        let small = if width == seen.width {
            full
        } else {
            image::imageops::thumbnail(&full, width, height)
        };
        let made = image_of(small.width(), small.height(), small.into_raw())?;
        if let Some((_, _, old)) = self
            .thumbs
            .insert(a.name.clone(), (seen.number, width, made.clone()))
        {
            cx.drop_image(old, None);
        }
        Some(made)
    }

    fn overview(&mut self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let me = cx.entity();
        let agents = self.session.agents();
        let (size, scale) = self.grid;
        let (w, h) = (f32::from(size.width), f32::from(size.height));
        let (tile_w, tile_h) = tiles(agents.len(), w, h);
        let sharp = ((tile_w * scale / 320.0).ceil() as u32).clamp(1, 8) * 320;
        let agents: Vec<_> = agents
            .into_iter()
            .map(|a| {
                let picture = self.thumbnail(&a, sharp, cx);
                (a, picture)
            })
            .collect();
        let theme = cx.theme();
        let (muted, border, card) = (theme.muted_foreground, theme.border, theme.group_box);
        let empty = agents.is_empty();
        let shown: Vec<_> = agents
            .into_iter()
            .enumerate()
            .map(|(i, (a, picture))| {
                let busy = a.last.elapsed() < Duration::from_secs(15);
                let name = a.name.clone();
                v_flex()
                    .id(("watch", i))
                    .flex_none()
                    .w(px(tile_w))
                    .h(px(tile_h))
                    .rounded_md()
                    .border_1()
                    .border_color(if busy { rgb_of(a.color).into() } else { border })
                    .bg(card)
                    .overflow_hidden()
                    .cursor_pointer()
                    .child(
                        div()
                            .flex_1()
                            .min_h_0()
                            .flex()
                            .items_center()
                            .justify_center()
                            .bg(rgb(0x15171a))
                            .text_xs()
                            .text_color(muted)
                            .map(|d| match picture {
                                Some(p) => d.child(img(p).size_full().object_fit(ObjectFit::Cover)),
                                None => d.child("Has not looked at the map yet"),
                            }),
                    )
                    .child(
                        h_flex()
                            .flex_none()
                            .h(px(CAPTION))
                            .px_2()
                            .gap_2()
                            .child(dot(a.color))
                            .child(
                                v_flex()
                                    .flex_1()
                                    .min_w_0()
                                    .child(div().text_sm().truncate().child(a.name.clone()))
                                    .child(
                                        div()
                                            .text_xs()
                                            .text_color(muted)
                                            .truncate()
                                            .child(purpose_of(&a)),
                                    ),
                            )
                            .child(activity(("watch-doing", i), &a, muted)),
                    )
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.watching = Watching::Map;
                        this.follow = Some(name.clone());
                        cx.notify();
                    }))
            })
            .collect();
        div()
            .relative()
            .flex_1()
            .min_w_0()
            .h_full()
            .child(
                canvas(
                    move |bounds, window, cx| {
                        let grid = (bounds.size, window.scale_factor());
                        me.update(cx, |this, cx| {
                            if this.grid != grid {
                                this.grid = grid;
                                cx.notify();
                            }
                        });
                    },
                    |_, _, _, _| {},
                )
                .absolute()
                .size_full(),
            )
            .child(
                h_flex()
                    .size_full()
                    .flex_wrap()
                    .items_start()
                    .content_start()
                    .justify_center()
                    .p(px(GAP))
                    .gap(px(GAP))
                    .children(shown)
                    .when(empty, |d| {
                        d.child(
                            div()
                                .text_color(muted)
                                .child("Nobody is working right now."),
                        )
                    })
                    .overflow_y_scrollbar(),
            )
    }

    fn sidebar(&mut self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let agents = self.session.agents();
        let cards: Vec<_> = agents
            .iter()
            .map(|a| (a.clone(), self.thumbnail(a, 480, cx)))
            .collect();
        let theme = cx.theme();
        let (muted, border, card) = (theme.muted_foreground, theme.border, theme.group_box);
        let heading = |t: &'static str| {
            div()
                .text_xs()
                .text_color(muted)
                .font_weight(FontWeight::SEMIBOLD)
                .child(t)
        };
        let preview = (396. / cards.len().max(1) as f32).clamp(56., 132.);
        let fit = self.list_height / (preview + CARD_TEXT + GAP);
        let two = fit > 0.0 && cards.len() as f32 > TWO_COLUMNS_FROM * fit;
        let me = cx.entity();
        let agent_cards: Vec<_> = cards
            .into_iter()
            .enumerate()
            .map(|(i, (a, thumb))| {
                let followed = self.follow.as_ref() == Some(&a.name);
                let name = a.name.clone();
                v_flex()
                    .id(("agent", i))
                    .flex_none()
                    .w(if two { relative(0.485) } else { relative(1.) })
                    .rounded_md()
                    .border_1()
                    .border_color(if followed {
                        rgb_of(a.color).into()
                    } else {
                        border
                    })
                    .bg(card)
                    .overflow_hidden()
                    .cursor_pointer()
                    .when_some(thumb, |d, t| {
                        d.child(img(t).w_full().h(px(preview)).object_fit(ObjectFit::Cover))
                    })
                    .child(
                        h_flex()
                            .p_2()
                            .gap_2()
                            .items_start()
                            .child(
                                v_flex()
                                    .flex_none()
                                    .items_center()
                                    .gap_1()
                                    .pt_1()
                                    .child(dot(a.color))
                                    .child(
                                        Button::new(("follow", i))
                                            .ghost()
                                            .xsmall()
                                            .selected(followed)
                                            .icon(IconName::Crosshair)
                                            .tooltip("Follow: see what this agent sees")
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                cx.stop_propagation();
                                                this.follow =
                                                    match this.follow.as_ref() == Some(&name) {
                                                        true => None,
                                                        false => Some(name.clone()),
                                                    };
                                                cx.notify();
                                            })),
                                    ),
                            )
                            .child(
                                v_flex()
                                    .flex_1()
                                    .min_w_0()
                                    .child(div().text_sm().truncate().child(a.name.clone()))
                                    .child(
                                        div()
                                            .text_xs()
                                            .text_color(muted)
                                            .truncate()
                                            .child(purpose_of(&a)),
                                    )
                                    .child(activity(("doing", i), &a, muted)),
                            ),
                    )
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.fly_to(&a);
                        cx.notify();
                    }))
            })
            .collect();
        v_flex()
            .id("sidebar")
            .w(px(if two { 420. } else { 260. }))
            .flex_none()
            .h_full()
            .border_r_1()
            .border_color(border)
            .p_3()
            .gap_2()
            .child(heading("AGENTS"))
            .when(agent_cards.is_empty(), |d| {
                d.child(
                    div()
                        .text_xs()
                        .text_color(muted)
                        .child("Nobody is working right now."),
                )
            })
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .child(
                        canvas(
                            move |bounds, _, cx| {
                                let height = f32::from(bounds.size.height);
                                me.update(cx, |this, cx| {
                                    if this.list_height != height {
                                        this.list_height = height;
                                        cx.notify();
                                    }
                                });
                            },
                            |_, _, _, _| {},
                        )
                        .absolute()
                        .size_full(),
                    )
                    .child(
                        h_flex()
                            .size_full()
                            .flex_wrap()
                            .items_start()
                            .content_start()
                            .gap(px(GAP))
                            .children(agent_cards)
                            .overflow_y_scrollbar(),
                    ),
            )
    }

    fn toolbar(&mut self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let border = cx.theme().border;
        let muted = cx.theme().muted_foreground;
        let settings = self.session.settings();
        let open = self.session.dir().is_some();
        let unsaved = self.session.unsaved();
        let minutes = settings.as_ref().map_or(5, |s| s.autosave_minutes);
        let busy = self.busy();
        let toggle = |id: &'static str, label: &'static str, on: bool| {
            Button::new(id).small().ghost().selected(on).label(label)
        };
        let fault = self.session.renderer.fault().map(SharedString::from);
        let status = match fault.as_ref().or(self.problem.as_ref()) {
            Some(p) if open => p.to_string(),
            _ => self.session.status(),
        };
        let memory = self.session.renderer.memory().map(|m| {
            let size = |b: u64| format!("{:.1} GB", b as f64 / (1u64 << 30) as f64);
            format!("video memory {}, {} free", size(m.ours), size(m.free))
        });
        h_flex()
            .flex_none()
            .px_3()
            .py_2()
            .gap_2()
            .border_t_1()
            .border_color(border)
            .child(
                Button::new("save")
                    .small()
                    .when(unsaved, |b| b.primary())
                    .disabled(!open || !unsaved)
                    .icon(IconName::Save)
                    .label(if unsaved { "Save" } else { "Saved" })
                    .on_click(
                        cx.listener(|this, _, _, cx| this.work(cx, |s| s.save().map(|_| ()))),
                    ),
            )
            .child(
                Button::new("duplicate")
                    .small()
                    .ghost()
                    .disabled(!open || busy)
                    .label("Duplicate")
                    .tooltip("Go on in a copy of this project; this one stays as last saved")
                    .on_click(cx.listener(|this, _, _, cx| {
                        let name = this.session.name().unwrap_or_default();
                        this.work(cx, move |s| s.duplicate(&format!("{name} copy")));
                    })),
            )
            .child(
                Button::new("autosave")
                    .small()
                    .ghost()
                    .disabled(!open)
                    .label(match minutes {
                        0 => "Autosave off".to_owned(),
                        m => format!("Autosave {m} min"),
                    })
                    .tooltip("Click for another interval")
                    .on_click(cx.listener(move |this, _, _, cx| {
                        let next = AUTOSAVE_CHOICES
                            .iter()
                            .find(|m| **m > minutes)
                            .copied()
                            .unwrap_or(0);
                        this.work(cx, move |s| s.set_autosave(next));
                    })),
            )
            .child(
                Button::new("export")
                    .small()
                    .ghost()
                    .disabled(!open || busy)
                    .label("Export…")
                    .tooltip("Write the BeamNG level to a folder")
                    .on_click(cx.listener(|this, _, _, cx| {
                        let level = this.session.settings().map_or("level".into(), |s| s.level);
                        this.pick_new(level, cx, |this, to, cx| {
                            this.work(cx, move |s| s.export(&to, None, false).map(|_| ()))
                        });
                    })),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_xs()
                    .text_color(muted)
                    .child(status),
            )
            .children(memory.map(|m| div().flex_none().text_xs().text_color(muted).child(m)))
            .when(self.outdated, |d| {
                d.child(
                    Button::new("restart")
                        .small()
                        .primary()
                        .label("Restart to update")
                        .tooltip("A newer version is installed. Saves first; agents can go on right after")
                        .on_click(cx.listener(|this, _, _, cx| {
                            let session = this.session.clone();
                            this.work(cx, move |_| session.restart())
                        })),
                )
            })
            .when(self.map_shown(), |d| {
                d.child(
                toggle("map", "From above", self.camera.flat.is_some()).on_click(cx.listener(
                    |this, _, _, cx| {
                        this.toggle_map();
                        cx.notify();
                    },
                )),
            )
            .child(
                toggle("roads", "Roads", self.roads).on_click(cx.listener(|this, _, _, cx| {
                    this.roads = !this.roads;
                    cx.notify();
                })),
            )
            .child(
                toggle("agents", "Viewpoints", self.viewpoints).on_click(cx.listener(
                    |this, _, _, cx| {
                        this.viewpoints = !this.viewpoints;
                        cx.notify();
                    },
                )),
            )
            .child(
                toggle("edits", "Edits", self.edits).on_click(cx.listener(|this, _, _, cx| {
                    this.edits = !this.edits;
                    cx.notify();
                })),
            )
            .child(
                toggle("labels", "Labels", self.labelled).on_click(cx.listener(|this, _, _, cx| {
                    this.labelled = !this.labelled;
                    cx.notify();
                })),
            )
            .child(
                toggle("draw", "Draw area", self.outline.is_some()).on_click(cx.listener(
                    |this, _, window, cx| {
                        if this.outline.is_some() {
                            this.stop_drawing(window, cx);
                        } else {
                            // What is there already is in sight while drawing.
                            (this.outline, this.labelled) = (Some(vec![]), true);
                            window.focus(&this.focus, cx);
                            cx.notify();
                        }
                    },
                )),
            )
            .child(
                toggle("collision", "Collision", self.mode == Mode::Collision).on_click(
                    cx.listener(|this, _, _, cx| {
                        this.mode = if this.mode == Mode::Collision {
                            Mode::Game
                        } else {
                            Mode::Collision
                        };
                        cx.notify();
                    }),
                ),
            )
            })
    }

    fn switch(&mut self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let choice = |id, label, icon, to: Watching| {
            Button::new(id)
                .small()
                .ghost()
                .selected(self.watching == to)
                .icon(icon)
                .label(label)
                .tooltip("Ctrl+Tab switches between agents and map")
                .on_click(cx.listener(move |this, _, _, cx| {
                    cx.stop_propagation();
                    this.watching = to;
                    cx.notify();
                }))
        };
        h_flex()
            .gap_1()
            .child(choice(
                "mode-agents",
                "Agents",
                IconName::LayoutGrid,
                Watching::Agents,
            ))
            .child(choice("mode-map", "Map", IconName::Map, Watching::Map))
            .child(choice(
                "mode-users",
                "Users",
                IconName::Users,
                Watching::Users,
            ))
            .child(choice(
                "mode-backups",
                "Backups",
                IconName::Archive,
                Watching::Backups,
            ))
    }

    /// The backups of the open project, and the other computer they go to.
    fn backups_view(&mut self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let theme = cx.theme();
        let (muted, border) = (theme.muted_foreground, theme.border);
        let note = |text: String| div().text_sm().text_color(muted).child(text);
        let name = self.session.name().unwrap_or_default();
        let busy = self.busy();
        let sent = self.session.sent();
        let backups = self.session.backups();
        let none = backups.is_empty();
        let state = if self.session.destination().is_none() {
            "Nothing is sent anywhere yet.".to_owned()
        } else if self.session.sending() {
            "Sending…".to_owned()
        } else if let Some(why) = self.session.send_failed() {
            format!("Not sent: {why}")
        } else if let Some(sent) = &sent {
            match backups.first() == Some(sent) {
                true => "The newest backup is there.".to_owned(),
                false => "An older backup is there; the newest is not yet.".to_owned(),
            }
        } else {
            "Nothing of this project is there yet.".to_owned()
        };
        let rows = backups.into_iter().enumerate().map(|(i, path)| {
            let minutes = backup::age(&path).as_secs() / 60;
            let ago = match minutes {
                0..60 => format!("{minutes} min ago"),
                60..1440 => format!("{} h ago", minutes / 60),
                _ => format!("{} days ago", minutes / 1440),
            };
            let when = path.file_name().map_or_else(Default::default, |n| {
                n.to_string_lossy().replacen('_', " ", 1)
            });
            let there = sent.as_ref() == Some(&path);
            h_flex()
                .px_2()
                .py_1()
                .gap_2()
                .rounded_md()
                .border_1()
                .border_color(border)
                .child(div().flex_1().text_sm().child(when))
                .when(there, |d| {
                    d.child(div().text_xs().text_color(muted).child("on the server"))
                })
                .child(div().text_xs().text_color(muted).child(ago))
                .child(
                    Button::new(("restore", i))
                        .ghost()
                        .xsmall()
                        .disabled(busy)
                        .label("Open a copy")
                        .tooltip("Make a project of its own from this backup; this project stays")
                        .on_click(cx.listener(move |this, _, _, cx| {
                            let path = path.clone();
                            this.work(cx, move |s| s.restore(&path));
                        })),
                )
        });
        let rows: Vec<_> = rows.collect();
        div()
            .id("backups")
            .flex_1()
            .min_w_0()
            .h_full()
            .child(
                v_flex()
                    .p_6()
                    .gap_3()
                    .max_w(px(760.))
                    .child(div().text_lg().child(format!("Backups of {name}")))
                    .child(note(
                        "A backup takes room only for the files that changed since the one before. One is made every hour \
                         while the map changes. Older ones thin out: one an hour for 4 hours, then one every 2 hours up to \
                         12, one a day up to a week, and after that one a week."
                            .into(),
                    ))
                    .child(div().text_sm().child("Copy of this project on another computer"))
                    .child(note(
                        "For when this disk fails: once a day the newest backup of this project is copied there over SSH, \
                         in the place of the copy before. It needs rsync on both computers and a login with a key, without a \
                         password question. Leave empty to send nothing."
                            .into(),
                    ))
                    .child(
                        h_flex()
                            .gap_2()
                            .child(div().w(px(420.)).child(Input::new(&self.destination_input)))
                            .child(
                                Button::new("destination")
                                    .outline()
                                    .label("Save")
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.set_destination(cx)
                                    })),
                            )
                            .child(
                                Button::new("send")
                                    .ghost()
                                    .label("Send now")
                                    .disabled(self.session.sending())
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.session.send_in_background();
                                        cx.notify();
                                    })),
                            ),
                    )
                    .child(note(state))
                    .child(
                        h_flex().child(
                            Button::new("back-up")
                                .primary()
                                .icon(IconName::Archive)
                                .label("Back up now")
                                .disabled(busy)
                                .on_click(cx.listener(|this, _, _, cx| {
                                    let session = this.session.clone();
                                    this.work(cx, move |_| session.backup().map(|_| ()))
                                })),
                        ),
                    )
                    .when(none, |d| d.child(note("There are none yet.".into())))
                    .children(rows)
                    .overflow_y_scrollbar(),
            )
    }

    /// The external users of the open project.
    fn users_view(&mut self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let theme = cx.theme();
        let (muted, border) = (theme.muted_foreground, theme.border);
        let (up, down) = (theme.blue, theme.green);
        let note = |text: String| div().text_sm().text_color(muted).child(text);
        let name = self.session.name().unwrap_or_default();
        let traffic = self.session.traffic();
        let public = self.session.library.public();
        // Where their agents connect to.
        let remote = public.url().or_else(|| self.server.remote.clone().ok());
        let address = match (&self.server.remote, public.url()) {
            (Err(why), _) => format!("Their MCP server did not start: {why}."),
            (Ok(local), Some(url)) => {
                let plain = match public.https {
                    true => "",
                    false => " Without HTTPS a token can be read on the way.",
                };
                let local = local
                    .trim_start_matches("http://")
                    .trim_end_matches("/remote/mcp");
                format!(
                    "Their MCP server is {url}, which has to lead to {local} on this computer.{plain}"
                )
            }
            (Ok(local), None) => format!(
                "Their MCP server is {local}. It can be reached from this computer only. With a tunnel in front of its \
                 port, give the tunnel's domain name in the project picker."
            ),
        };
        let users = self.session.users();
        let problem = users.as_ref().err().map(|e| note(format!("{e:#}")));
        let users = users.unwrap_or_default();
        let nobody = users.is_empty();
        let rows = users.into_iter().enumerate().map(|(i, user)| {
            let days = now().saturating_sub(user.since) / 86_400;
            let since = match days {
                0 => "token made today".to_owned(),
                1 => "token made yesterday".to_owned(),
                n => format!("token made {n} days ago"),
            };
            let (again, gone) = (user.name.clone(), user.name.clone());
            let graph = traffic_graph(traffic.get(&user.name), (up, down), muted);
            let copy = |id: &'static str, label: &'static str, text: String| {
                Button::new((id, i))
                    .xsmall()
                    .outline()
                    .icon(IconName::Copy)
                    .label(label)
                    .on_click(move |_, _, cx| {
                        cx.write_to_clipboard(ClipboardItem::new_string(text.clone()))
                    })
            };
            let token = match user.token {
                Some(token) => {
                    let command = remote.as_ref().map(|at| {
                        format!(
                            "claude mcp add --transport http beamng-maps {at} --header \"Authorization: Bearer {token}\""
                        )
                    });
                    v_flex()
                        .gap_2()
                        .child(div().text_xs().child(token.clone()))
                        .child(
                            h_flex()
                                .gap_2()
                                .child(copy("copy-token", "Copy the token", token))
                                .children(command.map(|c| {
                                    copy("copy-command", "Copy the Claude Code command", c)
                                })),
                        )
                }
                None => v_flex().child(note(
                    "This token was made before tokens were kept, so it cannot be shown. New token gives one that can; \
                     the old one then stops working."
                        .into(),
                )),
            };
            let about = v_flex()
                .flex_1()
                .min_w_0()
                .gap_2()
                .child(
                    h_flex()
                        .gap_2()
                        .child(Icon::new(IconName::User).small())
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_sm()
                                .child(user.name),
                        )
                        .child(div().text_xs().text_color(muted).child(since))
                        .child(
                            Button::new(("renew", i))
                                .ghost()
                                .xsmall()
                                .label("New token")
                                .tooltip("The old token stops working")
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    if let Err(e) = this.session.renew_user(&again) {
                                        this.session.say(format!("Failed: {e:#}"));
                                    }
                                    cx.notify();
                                })),
                        )
                        .child(
                            Button::new(("remove", i))
                                .ghost()
                                .xsmall()
                                .icon(IconName::X)
                                .tooltip("Remove; their token stops working at once")
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    if let Err(e) = this.session.remove_user(&gone) {
                                        this.session.say(format!("Failed: {e:#}"));
                                    }
                                    cx.notify();
                                })),
                        ),
                )
                .child(token);
            h_flex()
                .p_3()
                .gap_4()
                .items_start()
                .rounded_md()
                .border_1()
                .border_color(border)
                .child(about)
                .child(graph)
        });
        let rows: Vec<_> = rows.collect();
        div()
            .id("users")
            .flex_1()
            .min_w_0()
            .h_full()
            .child(
                v_flex()
                    .p_6()
                    .gap_3()
                    .max_w(px(960.))
                    .child(div().text_lg().child(format!("External users of {name}")))
                    .child(note(
                        "Each of them can let agents work on this project, and on no other, while it is open here. They \
                         cannot read or write files on this computer, export or switch projects. What they build is part \
                         of your map: look at it before you play it. Beside each is what they sent and received on the last \
                         three days they were active."
                            .into(),
                    ))
                    .child(note(address))
                    .children(problem)
                    .when(nobody, |d| d.child(note("There are none yet.".into())))
                    .children(rows)
                    .child(
                        h_flex()
                            .gap_2()
                            .child(div().w(px(280.)).child(Input::new(&self.name_input)))
                            .child(
                                Button::new("add-user")
                                    .primary()
                                    .icon(IconName::UserPlus)
                                    .label("Add user")
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.add_user(window, cx)
                                    })),
                            ),
                    )
                    .overflow_y_scrollbar(),
            )
    }

    fn server_line(&mut self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let theme = cx.theme();
        let text = self.server.admin.clone();
        let command = format!("claude mcp add --transport http beamng-maps {text}");
        h_flex()
            .gap_2()
            .text_xs()
            .child(div().size_2().rounded_full().bg(theme.success))
            .child(div().text_color(theme.muted_foreground).child(text))
            .child(
                Button::new("copy")
                    .ghost()
                    .xsmall()
                    .icon(if self.copied {
                        IconName::Check
                    } else {
                        IconName::Copy
                    })
                    .tooltip("Copy the command that connects Claude Code")
                    .on_click(cx.listener(move |this, _, _, cx| {
                        cx.write_to_clipboard(ClipboardItem::new_string(command.clone()));
                        this.copied = true;
                        cx.notify();
                    })),
            )
    }

    fn viewport(&mut self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let me = cx.entity();
        let frame = self.frame.clone().filter(|_| self.session.dir().is_some());
        let empty = self.session.dir().is_none();
        let labels = self.labels().into_iter().map(|l| {
            h_flex()
                .absolute()
                .left(px(l.x))
                .top(px(l.y))
                .px_2()
                .py(px(2.))
                .gap_1()
                .max_w(px(260.))
                .rounded_md()
                .bg(rgba(0x000000b0))
                .border_1()
                .border_color(rgb_of(l.color))
                .opacity(if l.outside { 0.6 } else { 1.0 })
                .text_xs()
                .text_color(white())
                .child(div().truncate().child(l.text))
        });
        let labels: Vec<_> = labels.collect();
        let corners = self.outline.iter().flatten().enumerate();
        let corners: Vec<_> = corners
            .filter_map(|(i, p)| {
                let (x, y) = self.on_screen(*p)?;
                // The first one is larger: a click on it closes the outline.
                let size = if i == 0 { 12.0 } else { 8.0 };
                Some(
                    div()
                        .absolute()
                        .left(px(x - size / 2.0))
                        .top(px(y - size / 2.0))
                        .size(px(size))
                        .rounded_full()
                        .border_1()
                        .border_color(white())
                        .bg(rgb_of(overlay::LABEL)),
                )
            })
            .collect();
        let naming = self.naming.then(|| {
            h_flex()
                .absolute()
                .left_3()
                .top_2()
                .p_2()
                .gap_2()
                .rounded_md()
                .bg(cx.theme().background)
                .border_1()
                .border_color(cx.theme().border)
                // Clicks here are not for the map below.
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .child(div().w(px(260.)).child(Input::new(&self.area_input)))
                .child(
                    Button::new("save-area")
                        .small()
                        .primary()
                        .label("Save")
                        .on_click(cx.listener(|this, _, window, cx| this.save_area(window, cx))),
                )
                .child(
                    Button::new("drop-area")
                        .small()
                        .ghost()
                        .label("Cancel")
                        .on_click(cx.listener(|this, _, window, cx| this.stop_drawing(window, cx))),
                )
        });
        let drawing = self.outline.is_some() && !self.naming;
        div()
            .id("viewport")
            .relative()
            .flex_1()
            .min_w_0()
            .h_full()
            .overflow_hidden()
            .bg(rgb(0x15171a))
            .child(
                canvas(
                    move |bounds, window, cx| {
                        let area = (bounds, window.scale_factor());
                        me.update(cx, |this, cx| {
                            if this.area != area {
                                this.area = area;
                                cx.notify();
                            }
                        });
                    },
                    move |bounds, _, window, _| {
                        if let Some(frame) = frame {
                            window.paint_image(bounds, bounds, Corners::default(), frame, 0, false).ok();
                        }
                    },
                )
                .size_full(),
            )
            .children(labels)
            .children(corners)
            .children(naming)
            .when(drawing, |d| {
                d.cursor_crosshair().child(
                    div()
                        .absolute()
                        .left_3()
                        .top_2()
                        .px_2()
                        .rounded_md()
                        .bg(rgba(0x000000b0))
                        .text_xs()
                        .text_color(white())
                        .child("click the corners · click the first one or Enter to finish · Backspace removes one · Esc stops"),
                )
            })
            .when(!empty, |d| {
                d.child(div().absolute().right_3().top_2().text_xs().text_color(rgba(0xffffffa0)).child(
                    match self.camera.flat {
                        Some(size) => format!("drag to move · scroll to zoom · {size:.0} m high"),
                        None => format!(
                            "drag to look · WASD, Q and E to fly · Shift faster · scroll: {:.0} m/s · ({:.0}, {:.0}, {:.0})",
                            self.speed, self.camera.eye.x, self.camera.eye.y, self.camera.eye.z
                        ),
                    },
                ))
            })
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, e: &MouseDownEvent, window, cx| {
                    window.focus(&this.focus, cx);
                    this.drag = Some(e.position);
                    this.pressed = Some(e.position);
                }),
            )
            .on_mouse_move(cx.listener(|this, e: &MouseMoveEvent, _, cx| {
                match e.pressed_button {
                    Some(MouseButton::Left) => this.dragged(e.position),
                    _ => this.drag = None,
                }
                if this.drag.is_some() {
                    cx.notify();
                }
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, e: &MouseUpEvent, window, cx| {
                    this.drag = None;
                    let still = this.pressed.take().is_some_and(|from| {
                        f32::from(e.position.x - from.x).hypot(f32::from(e.position.y - from.y))
                            < 4.0
                    });
                    if still {
                        this.corner(e.position, window, cx);
                    }
                    cx.notify();
                }),
            )
            .on_scroll(cx.listener(|this, e: &ScrollEvent, _, cx| {
                this.scrolled(f32::from(e.delta.pixel_delta(px(40.)).y));
                cx.notify();
            }))
    }
}

impl Render for Editor {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if !self.focus.is_focused(window) {
            self.keys.clear();
        }
        self.follow_project(window, cx);
        self.step(window);
        self.follow_agent();
        self.tell_view();
        if self.map_shown() {
            self.request_picture(cx);
        }
        let theme = cx.theme();
        let (background, foreground) = (theme.background, theme.foreground);
        let title = match self.session.settings() {
            Some(s) => format!("Agentic BeamNG Maps · {}", s.name),
            None => "Agentic BeamNG Maps".into(),
        };
        let back = Button::new("back")
            .ghost()
            .small()
            .icon(IconName::ArrowLeft)
            .label("Back")
            .tooltip("Close this project and choose another")
            .disabled(self.busy())
            .on_click(cx.listener(|this, _, window, cx| this.back(window, cx)));
        v_flex()
            .size_full()
            .bg(background)
            .text_color(foreground)
            .track_focus(&self.focus)
            .on_key_down(cx.listener(|this, e: &KeyDownEvent, window, cx| {
                let k = &e.keystroke;
                let flying =
                    ["w", "a", "s", "d", "q", "e"].contains(&k.key.to_lowercase().as_str());
                // There the letters are typed into a name.
                let typing = (matches!(this.watching, Watching::Users | Watching::Backups)
                    && this.session.dir().is_some())
                    || this.naming;
                let drawing = this.map_shown() && this.outline.is_some();
                if drawing && k.key == "escape" {
                    return this.stop_drawing(window, cx);
                }
                if drawing && !this.naming && k.key == "enter" {
                    return this.close_outline(window, cx);
                }
                if drawing && !this.naming && k.key == "backspace" {
                    if let Some(corners) = &mut this.outline {
                        corners.pop();
                    }
                    return cx.notify();
                }
                if flying
                    && !typing
                    && !k.modifiers.control
                    && !k.modifiers.alt
                    && !k.modifiers.platform
                {
                    this.keys.insert(k.key.to_lowercase());
                    cx.notify();
                } else if k.key == "s" && k.modifiers.secondary(cx) {
                    this.work(cx, |s| s.save().map(|_| ()));
                } else if k.key == "tab" && k.modifiers.control {
                    this.watching = match this.watching {
                        Watching::Map => Watching::Agents,
                        Watching::Agents | Watching::Users | Watching::Backups => Watching::Map,
                    };
                    cx.notify();
                }
            }))
            .on_key_up(cx.listener(|this, e: &KeyUpEvent, _, cx| {
                this.keys.remove(&e.keystroke.key.to_lowercase());
                cx.notify();
            }))
            .child(
                TitleBar::new().child(
                    h_flex()
                        .flex_1()
                        .justify_between()
                        .pr_3()
                        .child(
                            h_flex()
                                .gap_2()
                                .child(back)
                                .child(div().text_sm().child(title)),
                        )
                        .when(self.session.dir().is_some(), |d| d.child(self.switch(cx)))
                        .child(self.server_line(cx)),
                ),
            )
            .child(h_flex().flex_1().min_h_0().items_start().map(|d| {
                match (self.map_shown(), self.watching) {
                    (true, _) => d.child(self.sidebar(cx)).child(self.viewport(cx)),
                    (false, Watching::Users) => d.child(self.users_view(cx)),
                    (false, Watching::Backups) => d.child(self.backups_view(cx)),
                    (false, _) => d.child(self.overview(cx)),
                }
            }))
            .child(self.toolbar(cx))
    }
}
