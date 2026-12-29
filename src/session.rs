//! What the window and all agents share: the open project, who is where, and the renderer.

use std::collections::{BTreeMap, VecDeque};
use std::fs::File;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use glam::Vec3;
use parking_lot::{Mutex, RwLock};
use serde::{Deserialize, Serialize};

use crate::assemble::{self, Assembled};
use crate::files::{self, Edited};
use crate::level;
use crate::merge::{self, Merged, Plan};
use crate::model::{Draft, World};
use crate::render::{Camera, Mode, Picture, Renderer, Role, Shown, View};
use crate::store::{Project, Settings, Snapshot};

/// An agent that did nothing for this long is no longer shown as present.
pub const PRESENT: Duration = Duration::from_secs(600);

/// Enough of an earlier picture to find out what is at one of its pixels.
#[derive(Clone, Copy)]
pub struct Sight {
    pub number: u64,
    pub camera: Camera,
    /// Of the picture as the agent got it.
    pub width: f32,
    pub height: f32,
    /// Left, top, right and bottom of what it shows, as parts of the whole view.
    pub part: [f32; 4],
}

impl Sight {
    pub fn ray(&self, x: f32, y: f32) -> (Vec3, Vec3) {
        let [l, t, r, b] = self.part;
        let (whole_w, whole_h) = (self.width / (r - l), self.height / (b - t));
        self.camera.ray(
            x + 0.5 + l * whole_w,
            y + 0.5 + t * whole_h,
            whole_w,
            whole_h,
        )
    }
}

pub struct Seen {
    pub camera: Camera,
    pub aspect: f32,
    pub width: u32,
    pub height: u32,
    /// Blue, green, red, alpha.
    pub pixels: Arc<Vec<u8>>,
    pub number: u64,
}

/// What the person at the window has on the screen.
#[derive(Clone, Copy)]
pub struct Eyes {
    pub camera: Camera,
    pub aspect: f32,
    pub mode: Mode,
    pub roads: bool,
    /// False while the agents fill the window and this is where the map was left.
    pub on_map: bool,
}

#[derive(Clone)]
pub struct Agent {
    pub name: String,
    pub color: [f32; 3],
    pub seen: Option<Arc<Seen>>,
    /// Latest last.
    pub sights: VecDeque<Sight>,
    /// Where it last looked or edited.
    pub focus: Option<Vec3>,
    pub doing: String,
    /// Reason given with its latest edit.
    pub purpose: Option<String>,
    pub last: Instant,
    pub edits: usize,
}

#[derive(Default, Serialize, Deserialize)]
struct Registry {
    projects: Vec<PathBuf>,
    last: Option<PathBuf>,
}

pub struct Known {
    pub dir: PathBuf,
    pub settings: Option<Settings>,
}

pub struct Session {
    pub role: Role,
    last_request: Mutex<Instant>,
    shown: Shown,
    project: Mutex<Option<Project>>,
    pub renderer: Renderer,
    agents: Mutex<BTreeMap<String, Agent>>,
    /// None without a window.
    pub person: Mutex<Option<Eyes>>,
    registry: Mutex<Registry>,
    status: Mutex<String>,
    pub busy: AtomicBool,
    /// The project folder must stay the same meanwhile.
    merging: AtomicBool,
    last_save: Mutex<Instant>,
    /// Keeps a second copy of the program from writing to the same project.
    held: Mutex<Option<File>>,
    counter: AtomicU64,
    /// Tool calls that have no answer yet.
    calls: AtomicUsize,
    /// No new work any more.
    closing: AtomicBool,
    /// Saved, and the drawing is over. Locked while that goes on.
    ended: Mutex<bool>,
    /// After the end the installed version takes over.
    again: AtomicBool,
}

/// A tool call at work. The end waits a moment for its answer.
pub struct Call(Arc<Session>);

impl Drop for Call {
    fn drop(&mut self) {
        self.0.calls.fetch_sub(1, Ordering::SeqCst);
    }
}

/// What `Session::build` puts in.
pub struct BuildFile<'a> {
    pub file: &'a Path,
    /// Files with what gives way.
    pub clear: &'a [PathBuf],
    /// Also takes the place of what others changed.
    pub replace: bool,
    /// Folder with changed files of the level, handed out by `Session::read_files`.
    pub level_files: Option<&'a Path>,
}

/// A flag that goes down again by itself, also after a crash of the work.
struct Raised<'a>(&'a AtomicBool);

impl<'a> Raised<'a> {
    fn raise(flag: &'a AtomicBool) -> Option<Self> {
        (!flag.swap(true, Ordering::AcqRel)).then_some(Self(flag))
    }
}

impl Drop for Raised<'_> {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

fn hold(dir: &Path) -> Result<File> {
    let file = File::create(dir.join(".lock"))?;
    if file.try_lock().is_err() {
        bail!("{} is open in another copy of this program", dir.display());
    }
    Ok(file)
}

fn registry_path() -> PathBuf {
    let base = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")));
    base.unwrap_or_default()
        .join("agentic-beamng-maps/projects.json")
}

const COLORS: [[f32; 3]; 10] = [
    [1.0, 0.45, 0.1],
    [0.15, 0.65, 1.0],
    [1.0, 0.25, 0.55],
    [0.3, 0.85, 0.35],
    [0.75, 0.45, 1.0],
    [1.0, 0.85, 0.15],
    [0.1, 0.85, 0.8],
    [1.0, 0.6, 0.6],
    [0.65, 0.8, 0.2],
    [0.6, 0.7, 1.0],
];

impl Session {
    pub fn start(role: Role) -> Result<Arc<Self>> {
        let shown: Shown = Default::default();
        let registry = std::fs::read(registry_path())
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default();
        let session = Arc::new(Self {
            role,
            last_request: Mutex::new(Instant::now()),
            renderer: Renderer::start(shown.clone(), role)?,
            shown,
            project: Mutex::new(None),
            agents: Mutex::new(BTreeMap::new()),
            person: Mutex::new(None),
            registry: Mutex::new(registry),
            status: Mutex::new(String::new()),
            busy: AtomicBool::new(false),
            merging: AtomicBool::new(false),
            last_save: Mutex::new(Instant::now()),
            held: Mutex::new(None),
            counter: AtomicU64::new(0),
            calls: AtomicUsize::new(0),
            closing: AtomicBool::new(false),
            ended: Mutex::new(false),
            again: AtomicBool::new(false),
        });
        let weak = Arc::downgrade(&session);
        std::thread::Builder::new()
            .name("autosave".into())
            .spawn(move || {
                let mut given_back = Instant::now();
                loop {
                    std::thread::sleep(Duration::from_secs(5));
                    let Some(session) = weak.upgrade() else {
                        return;
                    };
                    session.autosave();
                    let used = *session.last_request.lock() > given_back;
                    if used && given_back.elapsed() > Duration::from_secs(20) {
                        given_back = Instant::now();
                        crate::memory::give_back();
                    }
                }
            })?;
        Ok(session)
    }

    fn autosave(&self) {
        /// So many bytes of edited meshes do not wait for the next autosave.
        const MANY: usize = 256 << 20;
        let since = self.last_save.lock().elapsed();
        let settings = self
            .project
            .lock()
            .as_ref()
            .map(|p| (p.settings.autosave_minutes, p.saved_rev));
        let due = settings.is_some_and(|(minutes, saved)| {
            let many = || {
                let world = self.world();
                world.is_ok_and(|w| w.read().only_in_memory(saved) > MANY)
            };
            minutes > 0
                && (since >= Duration::from_secs(minutes as u64 * 60)
                    || (since >= Duration::from_secs(30) && many()))
        });
        if due
            && !self.closing()
            && self.unsaved()
            && let Err(e) = self.save()
        {
            self.say(format!("Autosave failed: {e:#}"));
        }
    }

    /// Somebody uses the tools.
    pub fn asked(&self) {
        *self.last_request.lock() = Instant::now();
    }

    /// Since the last use of the tools.
    pub fn quiet(&self) -> Duration {
        self.last_request.lock().elapsed()
    }

    pub fn call(self: &Arc<Self>) -> Result<Call> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        let call = Call(self.clone());
        if self.closing() {
            bail!("the program is closing");
        }
        Ok(call)
    }

    fn closing(&self) -> bool {
        self.closing.load(Ordering::SeqCst)
    }

    /// GPUI and the process may go now.
    pub fn ended(&self) -> bool {
        self.ended.try_lock().is_some_and(|e| *e)
    }

    pub fn starts_again(&self) -> bool {
        self.again.load(Ordering::SeqCst)
    }

    /// Takes no new work, saves in the window, finishes the picture in progress and lets the graphics card go. An error means
    /// that saving failed and all goes on as before; false that the drawing did not end in time. Use `desktop::end`.
    pub fn end(&self, patience: Duration) -> Result<bool> {
        let mut ended = self.ended.lock();
        if *ended {
            return Ok(true);
        }
        self.closing.store(true, Ordering::SeqCst);
        let save = || match self.role == Role::Window && self.unsaved() {
            true => self.save().map(|_| ()),
            false => Ok(()),
        };
        self.say("Closing");
        if let Err(e) = save() {
            self.closing.store(false, Ordering::SeqCst);
            let e = e.context("not closed, because saving failed");
            self.say(format!("{e:#}"));
            return Err(e);
        }
        let drawn = self.renderer.close(patience);
        let answers = Instant::now();
        let busy = || self.calls.load(Ordering::SeqCst) > 0;
        if busy() {
            while busy() && answers.elapsed() < Duration::from_secs(2) {
                std::thread::sleep(Duration::from_millis(5));
            }
            // They still have to go over the network.
            std::thread::sleep(Duration::from_millis(100));
        }
        // What calls that were already at work changed meanwhile.
        if let Err(e) = save() {
            crate::desktop::tell(format!("the last changes were not saved: {e:#}"));
        }
        if self.role == Role::Server && self.unsaved() {
            crate::desktop::tell("some changes were not saved");
        }
        *ended = drawn;
        Ok(drawn)
    }

    /// The project that opens by itself, when another copy of the program has it.
    pub fn taken(&self) -> Option<PathBuf> {
        let dir = self.last_project()?;
        let file = File::open(dir.join(".lock")).ok()?;
        matches!(file.try_lock(), Err(std::fs::TryLockError::WouldBlock)).then_some(dir)
    }

    /// Saves and becomes the installed version of the program, a moment after this returns so that the answer still goes out.
    pub fn restart(self: &Arc<Self>) -> Result<()> {
        if self.role != Role::Window {
            bail!("only the window restarts itself; stop this server and start it again");
        }
        crate::desktop::installed()?;
        let (tell, told) = std::sync::mpsc::channel();
        let session = self.clone();
        std::thread::spawn(move || {
            // Nothing else may begin until the end.
            session.exclusive(|| {
                let saved = match session.unsaved() {
                    true => session.save().map(|_| ()),
                    false => Ok(()),
                };
                let go_on = saved.is_ok();
                tell.send(saved).ok();
                if !go_on {
                    return Ok(());
                }
                session.again.store(true, Ordering::SeqCst);
                // The process is replaced when GPUI has let the card go too.
                crate::desktop::end(&session)
                    .inspect_err(|_| session.again.store(false, Ordering::SeqCst))
            })
        });
        told.recv().unwrap_or_else(|_| {
            bail!("an import, export, merge or build is still running; try again when it is done")
        })
    }

    pub fn say(&self, text: impl Into<String>) {
        *self.status.lock() = text.into();
    }

    pub fn status(&self) -> String {
        self.status.lock().clone()
    }

    pub fn world(&self) -> Result<Arc<RwLock<World>>> {
        let shown = self.shown.read();
        shown
            .as_ref()
            .map(|s| s.0.clone())
            .context("no project is open; open one with the tool `project`")
    }

    pub fn dir(&self) -> Option<PathBuf> {
        self.shown.read().as_ref().map(|s| s.1.clone())
    }

    pub fn settings(&self) -> Option<Settings> {
        self.project
            .try_lock()
            .and_then(|p| p.as_ref().map(|p| p.settings.clone()))
    }

    pub fn unsaved(&self) -> bool {
        let Ok(world) = self.world() else {
            return false;
        };
        // Recursive: a caller may hold the world already, and a plain read then waits forever as soon as a writer is in line.
        let rev = world.read_recursive().rev;
        // While a save runs the project is locked; what it writes counts as unsaved until then.
        self.project
            .try_lock()
            .is_none_or(|p| p.as_ref().is_some_and(|p| p.saved_rev != rev))
    }

    pub fn known(&self) -> Vec<Known> {
        let dirs = self.registry.lock().projects.clone();
        dirs.into_iter()
            .map(|dir| Known {
                settings: Project::settings_at(&dir).ok(),
                dir,
            })
            .collect()
    }

    pub fn last_project(&self) -> Option<PathBuf> {
        self.registry
            .lock()
            .last
            .clone()
            .filter(|d| Project::is_project(d))
    }

    /// What the person had open. A server must not change which project the window starts with.
    fn remember(&self, dir: &Path) {
        if self.role == Role::Server {
            return;
        }
        let mut r = self.registry.lock();
        if !r.projects.iter().any(|p| p == dir) {
            r.projects.push(dir.to_owned());
        }
        r.last = Some(dir.to_owned());
        self.write_registry(&r);
    }

    /// Only takes it off the list; the files stay.
    pub fn forget(&self, dir: &Path) {
        let mut r = self.registry.lock();
        r.projects.retain(|p| p != dir);
        self.write_registry(&r);
    }

    fn write_registry(&self, r: &Registry) {
        let path = registry_path();
        let write = || -> Result<()> {
            std::fs::create_dir_all(path.parent().context("no config folder")?)?;
            Ok(std::fs::write(&path, serde_json::to_vec_pretty(r)?)?)
        };
        if let Err(e) = write() {
            eprintln!("cannot write {}: {e:#}", path.display());
        }
    }

    /// Saves what is open, then shows another project.
    pub fn open(&self, dir: &Path) -> Result<()> {
        let dir = std::fs::canonicalize(dir)
            .with_context(|| format!("{} does not exist", dir.display()))?;
        if self.dir().as_ref() == Some(&dir) {
            return Ok(());
        }
        self.not_merging()?;
        if self.unsaved() {
            self.save()?;
        }
        let start = Instant::now();
        let held = hold(&dir)?;
        let (project, world) = Project::open(&dir)?;
        let name = project.settings.name.clone();
        let mut slot = self.project.lock();
        *slot = Some(project);
        *self.shown.write() = Some((Arc::new(RwLock::new(world)), dir.clone()));
        drop(slot);
        *self.held.lock() = Some(held);
        self.agents
            .lock()
            .values_mut()
            .for_each(|a| (a.seen, a.focus) = (None, None));
        *self.last_save.lock() = Instant::now();
        self.remember(&dir);
        self.say(format!(
            "Opened {name} in {:.1} s",
            start.elapsed().as_secs_f32()
        ));
        Ok(())
    }

    pub fn save(&self) -> Result<f32> {
        let world = self.world()?;
        let mut slot = self.project.lock();
        let project = slot.as_mut().context("no project is open")?;
        let start = Instant::now();
        self.look_outside_in(project)?;
        let snapshot = Snapshot::of(&world.read());
        let saved = project.save(snapshot)?;
        world.write().read_from_pack(&saved);
        *self.last_save.lock() = Instant::now();
        let took = start.elapsed().as_secs_f32();
        self.say(format!("Saved in {took:.1} s"));
        Ok(took)
    }

    fn not_merging(&self) -> Result<()> {
        if self.merging.load(Ordering::Acquire) {
            bail!("a level is being merged into this project; wait until that is done");
        }
        Ok(())
    }

    pub fn save_as(&self, dir: &Path) -> Result<()> {
        self.not_merging()?;
        let world = self.world()?;
        let mut slot = self.project.lock();
        let project = slot.as_mut().context("no project is open")?;
        let start = Instant::now();
        self.look_outside_in(project)?;
        let snapshot = Snapshot::of(&world.read());
        let saved = project.save_as(dir, snapshot)?;
        world.write().read_from_pack(&saved);
        let dir = std::fs::canonicalize(dir)?;
        project.dir = dir.clone();
        *self.held.lock() = Some(hold(&dir)?);
        *self.shown.write() = Some((world, dir.clone()));
        drop(slot);
        *self.last_save.lock() = Instant::now();
        self.remember(&dir);
        self.say(format!(
            "Saved as {} in {:.1} s",
            dir.display(),
            start.elapsed().as_secs_f32()
        ));
        Ok(())
    }

    pub fn set_autosave(&self, minutes: u32) -> Result<()> {
        let mut slot = self.project.lock();
        let project = slot.as_mut().context("no project is open")?;
        project.settings.autosave_minutes = minutes;
        project.write_settings()
    }

    /// Makes a project from a BeamNG level and opens it.
    pub fn import(&self, from: &Path, to: &Path) -> Result<()> {
        self.exclusive(|| {
            level::import(from, to, &|s| self.say(format!("Importing: {s}")))?;
            self.open(to)
        })
    }

    pub fn export(&self, out: &Path, level: Option<&str>) -> Result<level::Exported> {
        self.exclusive(|| {
            self.say("Exporting");
            self.look_outside()?;
            let world = self.world()?;
            let dir = self.dir().context("no project is open")?;
            let start = Instant::now();
            // A copy of the lists, so that agents can go on editing.
            let frozen = world.read().frozen();
            let done = level::export(&frozen, &dir, out, level.unwrap_or(&frozen.level))?;
            self.say(format!(
                "Exported to {} in {:.1} s",
                out.display(),
                start.elapsed().as_secs_f32()
            ));
            Ok(done)
        })
    }

    /// Adds a BeamNG level to the open project as one change; with `dry_run` it only counts.
    pub fn merge(&self, by: &str, from: &Path, dry_run: bool) -> Result<Merged> {
        let say = |s| self.say(format!("Merging: {s}"));
        self.put_in(by, dry_run, |_, dir| {
            let level = merge::read(from, dir, &say)?;
            Ok(move |world: &World, dir: &Path| merge::plan(world, dir, &level))
        })
    }

    /// Adds the meshes and placements of a build file, in the place of what an earlier version of it added.
    pub fn build(&self, by: &str, what: &BuildFile, dry_run: bool) -> Result<Assembled> {
        let BuildFile { file, clear, .. } = *what;
        let say = |s| self.say(format!("Building: {s}"));
        let edited = what.level_files.map(Edited::read).transpose()?;
        self.put_in(by, dry_run, |world, dir| {
            let scene = assemble::read(file)?;
            scene.missing(world)?;
            let clearing = assemble::Clearing::read(clear)?;
            let made = scene.shapes(dir, &say)?;
            Ok(move |world: &World, dir: &Path| {
                let plan = clearing.around(world, |w| {
                    assemble::plan(w, dir, &scene, &made, what.replace)
                })?;
                match &edited {
                    Some(e) => plan.with_files(world, e),
                    None => Ok(plan),
                }
            })
        })
    }

    /// Takes over what other programs wrote in `level/` meanwhile.
    pub fn look_outside(&self) -> Result<()> {
        let mut slot = self.project.lock();
        self.look_outside_in(slot.as_mut().context("no project is open")?)
    }

    fn look_outside_in(&self, project: &mut Project) -> Result<()> {
        let both = project.look_outside(&*self.world()?)?;
        if !both.is_empty() {
            crate::desktop::tell(format!(
                "{} changed here and in the project folder; the one from there is kept as outside-* in {}",
                both.join(", "),
                project.dir.display()
            ));
        }
        Ok(())
    }

    /// Writes the files of the level as they are now, saved or not, to an own folder. Gives their names.
    pub fn read_files(&self, folder: &Path) -> Result<Vec<String>> {
        self.look_outside()?;
        let files = self.world()?.read().files.clone();
        files::hand_out(&files, folder)?;
        Ok(files.keys().map(|k| k.to_string()).collect())
    }

    /// Takes the changed files of such a folder, as one change. Gives its number, 0 when nothing changed, and their names.
    pub fn write_files(
        &self,
        by: &str,
        why: &str,
        folder: &Path,
        dry_run: bool,
    ) -> Result<(u64, Vec<String>)> {
        let edited = Edited::read(folder)?;
        self.look_outside()?;
        let world = self.world()?;
        let mut world = world.write();
        let files = edited.changes(&world.files)?;
        let names: Vec<String> = files.iter().map(|(k, _)| k.to_string()).collect();
        if dry_run || files.is_empty() {
            return Ok((0, names));
        }
        let draft = Draft {
            files,
            ..Default::default()
        };
        Ok((world.commit(by, why, draft).rev, names))
    }

    /// `prepare` does the long work and gives what makes a plan of it, again when others changed something meanwhile. None of
    /// this holds the world or the project: the window, the agents and saving go on.
    fn put_in<P: Plan, F: Fn(&World, &Path) -> Result<P>>(
        &self,
        by: &str,
        dry_run: bool,
        prepare: impl FnOnce(&World, &Path) -> Result<F>,
    ) -> Result<P::Done> {
        self.exclusive(|| {
            let _merging = Raised::raise(&self.merging).context("another merge is running")?;
            let world = self.world()?;
            let dir = self.dir().context("no project is open")?;
            let start = Instant::now();
            self.look_outside()?;
            let frozen = world.read().frozen();
            let plan = prepare(&frozen, &dir)?;
            for _ in 0..5 {
                let frozen = world.read().frozen();
                let plan = plan(&frozen, &dir)?;
                if dry_run {
                    self.say("Counted, nothing was changed");
                    return Ok(plan.count());
                }
                // Before the change itself, so that nobody sees a surface without its picture.
                merge::copy_files(&dir, plan.copies())?;
                if !self.world().is_ok_and(|w| Arc::ptr_eq(&w, &world)) {
                    bail!("another project was opened meanwhile; nothing was added");
                }
                let why = plan.why();
                let done = plan.commit(&mut world.write(), by, &why);
                if let Some(done) = done {
                    let took = start.elapsed().as_secs_f32();
                    self.say(format!("Done in {took:.1} s: {why}"));
                    return Ok(done);
                }
            }
            bail!("others keep changing the same models or materials; nothing was added, try again")
        })
    }

    fn exclusive<T>(&self, work: impl FnOnce() -> Result<T>) -> Result<T> {
        if self.closing() {
            bail!("the program is closing");
        }
        let running =
            Raised::raise(&self.busy).context("an import, export or merge is still running")?;
        let done = work();
        drop(running);
        if let Err(e) = &done {
            self.say(format!("Failed: {e:#}"));
        }
        done
    }

    /// Notes that an agent is at work; `focus` is where.
    pub fn touch(
        &self,
        name: &str,
        doing: impl Into<String>,
        focus: Option<Vec3>,
        edits: usize,
    ) -> [f32; 3] {
        let mut agents = self.agents.lock();
        let color = COLORS[agents.len() % COLORS.len()];
        let a = agents.entry(name.to_owned()).or_insert_with(|| Agent {
            name: name.to_owned(),
            color,
            seen: None,
            sights: VecDeque::new(),
            focus: None,
            doing: String::new(),
            purpose: None,
            last: Instant::now(),
            edits: 0,
        });
        a.doing = doing.into();
        if edits > 0 {
            a.purpose = Some(a.doing.clone());
        }
        a.focus = focus.or(a.focus);
        a.last = Instant::now();
        a.edits += edits;
        a.color
    }

    /// Returns the number of the picture.
    pub fn saw(&self, name: &str, view: &View, picture: &Picture, part: [f32; 4]) -> u64 {
        let number = self.counter.fetch_add(1, Ordering::Relaxed);
        let seen = Arc::new(Seen {
            camera: view.camera,
            aspect: view.width as f32 / view.height as f32,
            width: picture.width,
            height: picture.height,
            pixels: Arc::new(picture.pixels.clone()),
            number,
        });
        if let Some(a) = self.agents.lock().get_mut(name) {
            a.seen = Some(seen);
            a.sights.push_back(Sight {
                number,
                camera: view.camera,
                width: picture.width as f32,
                height: picture.height as f32,
                part,
            });
            if a.sights.len() > 30 {
                a.sights.pop_front();
            }
        }
        number
    }

    pub fn agents(&self) -> Vec<Agent> {
        self.agents
            .lock()
            .values()
            .filter(|a| a.last.elapsed() < PRESENT)
            .cloned()
            .collect()
    }

    pub fn agent(&self, name: &str) -> Option<Agent> {
        self.agents.lock().get(name).cloned()
    }

    /// One line per other agent that was busy near `at` lately.
    pub fn neighbours(&self, name: &str, at: Vec3, radius: f32) -> Vec<String> {
        self.agents()
            .into_iter()
            .filter(|a| a.name != name && a.last.elapsed() < Duration::from_secs(300))
            .filter_map(|a| {
                let d = a
                    .focus
                    .map(|f| (f - at).truncate().length())
                    .filter(|d| *d < radius)?;
                Some(format!(
                    "note: agent {} is working {d:.0} m from here ({}, {} s ago)",
                    a.name,
                    a.purpose.as_ref().unwrap_or(&a.doing),
                    a.last.elapsed().as_secs()
                ))
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;

    fn view() -> View {
        View {
            camera: Camera::above(0.0, 0.0, 0.0, 10.0),
            width: 16,
            height: 16,
            mode: Mode::Game,
            marked: vec![],
            lines: vec![],
            flats: vec![],
            on_top: false,
        }
    }

    /// Without a project the drawing thread works, but never touches a graphics card.
    #[test]
    fn the_end_waits_for_the_picture_in_progress_and_answers_the_rest() {
        for role in [Role::Server, Role::Window] {
            let s = Session::start(role).unwrap();
            let (tell, told) = mpsc::channel();
            let (begun, begin) = mpsc::channel();
            let first = tell.clone();
            s.renderer.request(view(), false, move |_| {
                begun.send(()).unwrap();
                std::thread::sleep(Duration::from_millis(300));
                first.send("drawn".to_owned()).unwrap();
            });
            begin.recv().unwrap();
            for for_window in [false, true] {
                let tell = tell.clone();
                s.renderer.request(view(), for_window, move |p| {
                    tell.send(p.err().unwrap().to_string()).unwrap()
                });
            }
            // The picture in progress takes longer than this.
            assert!(!s.end(Duration::from_millis(20)).unwrap());
            assert!(!s.ended());
            assert!(s.call().is_err(), "no new work");
            assert!(s.end(Duration::from_secs(5)).unwrap());
            assert!(s.ended());
            let said: Vec<_> = told.try_iter().collect();
            let closing = "the program is closing";
            assert_eq!(said, [closing, closing, "drawn"]);
            assert!(s.renderer.draw(view()).err().unwrap().to_string() == closing);
            assert!(
                s.end(Duration::ZERO).unwrap(),
                "a second end changes nothing"
            );
        }
    }

    #[test]
    fn the_end_waits_for_answers_on_their_way() {
        let s = Session::start(Role::Server).unwrap();
        let call = s.call().unwrap();
        let answer = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(200));
            drop(call);
        });
        assert!(s.end(Duration::from_secs(5)).unwrap());
        assert!(answer.is_finished());
    }

    #[test]
    fn a_restart_waits_for_nothing_and_refuses_during_long_work() {
        let server = Session::start(Role::Server).unwrap();
        assert!(server.restart().is_err());
        let s = Session::start(Role::Window).unwrap();
        s.exclusive(|| {
            assert!(s.restart().is_err());
            Ok(())
        })
        .unwrap();
        assert!(!s.closing() && !s.ended() && !s.starts_again());
    }
}
