use std::fs;
use std::io::{Read as _, Write as _};
use std::os::fd::{AsRawFd as _, IntoRawFd as _};
use std::os::unix::process::CommandExt as _;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicI32, Ordering};
use std::sync::{Arc, mpsc};
use std::time::Duration;

use anyhow::{Context as _, Result, anyhow, bail};

use crate::render::Role;
use crate::session::Session;

pub const APP_ID: &str = "app.agenticbeamngmaps.AgenticBeamngMaps";
const ICON: &str = include_str!("../assets/icon.svg");

fn program() -> Result<PathBuf> {
    let home = std::env::var_os("HOME").context("HOME is not set")?;
    Ok(PathBuf::from(home).join(".local/bin/agentic-beamng-maps"))
}

/// Copies the program to ~/.local/bin and puts it in the application menu.
pub fn install() -> Result<PathBuf> {
    let program = program()?;
    let current = std::env::current_exe()?;
    if current != program {
        // A running program cannot be overwritten, but it can be replaced.
        let temp = program.with_extension("new");
        fs::create_dir_all(program.parent().context("no folder to install to")?)?;
        fs::copy(&current, &temp)
            .and_then(|_| fs::rename(&temp, &program))
            .with_context(|| format!("cannot write {}", program.display()))?;
    }
    let data = match std::env::var_os("XDG_DATA_HOME") {
        Some(dir) if !dir.is_empty() => PathBuf::from(dir),
        _ => {
            PathBuf::from(std::env::var_os("HOME").context("HOME is not set")?).join(".local/share")
        }
    };
    write_launcher(&data, &program)?;
    Ok(program)
}

fn write_launcher(data: &Path, program: &Path) -> Result<()> {
    let program = program.display();
    let entry = format!(
        "[Desktop Entry]\n\
         Type=Application\n\
         Name=Agentic BeamNG Maps\n\
         Comment=Look around in a BeamNG map while agents work on it\n\
         TryExec={program}\n\
         Exec=\"{program}\"\n\
         Icon={APP_ID}\n\
         Categories=Development;\n\
         Keywords=beamng;map;groningen;agents;claude;mcp;\n\
         StartupWMClass={APP_ID}\n"
    );
    let icon = data.join(format!("icons/hicolor/scalable/apps/{APP_ID}.svg"));
    let launcher = data.join(format!("applications/{APP_ID}.desktop"));
    for (path, content) in [(icon, ICON), (launcher, entry.as_str())] {
        path.parent()
            .map_or(Ok(()), fs::create_dir_all)
            .and_then(|()| fs::write(&path, content))
            .with_context(|| format!("cannot write {}", path.display()))?;
    }
    Ok(())
}

/// Whether `install` replaced the file this process was started from.
pub fn replaced() -> bool {
    let running = fs::read_link("/proc/self/exe").unwrap_or_default();
    running.to_string_lossy().ends_with(" (deleted)") && program().is_ok_and(|p| p.is_file())
}

pub fn installed() -> Result<PathBuf> {
    let program = program()?;
    if !program.is_file() {
        bail!("{} is not there", program.display());
    }
    Ok(program)
}

/// Becomes the installed version, which frees the port and the project on the way. Returns only when that fails.
/// All other threads stop at once, so nothing may use the graphics card any more, GPUI neither.
pub fn restart() -> anyhow::Error {
    match installed() {
        Ok(p) => anyhow!(Command::new(&p).exec()).context(format!("cannot start {}", p.display())),
        Err(e) => e,
    }
}

/// `eprintln` panics when the terminal is gone, which is just when this is needed.
pub fn tell(text: impl std::fmt::Display) {
    writeln!(std::io::stderr(), "{text}").ok();
}

/// For what the user must know while there is no window: started from the menu, nobody sees stderr.
pub fn notify(text: &str) {
    let sent = Command::new("notify-send")
        .args(["--app-name=Agentic BeamNG Maps", "--icon", APP_ID])
        .args(["Agentic BeamNG Maps", text])
        .status();
    if let Err(e) = sent {
        tell(format!("cannot show a notification: {e}"));
    }
}

/// More than any picture takes. A server draws on the processor: slow, and no danger to the graphics card.
fn patience(role: Role) -> Duration {
    Duration::from_secs(match role {
        Role::Window => 20,
        Role::Server => 50,
    })
}
const HANGS: &str = "the drawing did not end in time; left without the driver's exit handlers";

/// Ends the process without the exit handlers of the graphics driver, which crash while another thread is still in the driver.
fn leave_now(why: &str) -> ! {
    tell(why);
    // Sound: runs nothing of this program any more.
    unsafe { libc::_exit(1) }
}

/// Leaves at once when it is not dropped in time.
pub struct Deadline(mpsc::Sender<()>);

impl Deadline {
    pub fn new(time: Duration, why: &'static str) -> Self {
        let (stop, stopped) = mpsc::channel();
        std::thread::spawn(move || {
            if stopped.recv_timeout(time) == Err(mpsc::RecvTimeoutError::Timeout) {
                leave_now(why);
            }
        });
        Self(stop)
    }

    pub fn keep(self) {
        std::mem::forget(self.0);
    }
}

/// The one way out: every end of the program goes through here before anything else is taken down. With a window GPUI ends after
/// this, because `Session::ended` says so. An error means that the work could not be saved and the program goes on.
pub fn end(session: &Session) -> Result<()> {
    let limit = Deadline::new(
        Duration::from_secs(60),
        "saving and ending took over a minute; left without waiting any longer",
    );
    if !session.end(patience(session.role))? {
        leave_now(HANGS);
    }
    drop(limit);
    Deadline::new(
        Duration::from_secs(10),
        "the drawing ended, but the rest of the program did not; left without waiting any longer",
    )
    .keep();
    Ok(())
}

/// For when there is no window to go on with: ends also when saving fails.
pub fn end_anyway(session: &Session) -> Result<()> {
    let done = end(session);
    if done.is_err() && !session.renderer.close(patience(session.role)) {
        leave_now(HANGS);
    }
    done
}

const SIGNALS: [libc::c_int; 3] = [libc::SIGTERM, libc::SIGINT, libc::SIGHUP];
static SIGNALLED: AtomicI32 = AtomicI32::new(-1);

extern "C" fn note(_: libc::c_int) {
    // Sound: only `write`, which a signal handler may use, and errno is put back.
    unsafe {
        let errno = libc::__errno_location();
        let before = *errno;
        libc::write(SIGNALLED.load(Ordering::Relaxed), [1u8].as_ptr().cast(), 1);
        *errno = before;
    }
}

/// From here on a signal ends the program in order instead of in the middle of a picture. More signals change nothing.
pub fn end_on_signals(session: Arc<Session>, then: fn()) -> Result<()> {
    let (mut signals, to) = std::io::pipe()?;
    // Sound: plain calls with a valid descriptor and a zeroed, then filled in, sigaction.
    unsafe {
        libc::fcntl(to.as_raw_fd(), libc::F_SETFL, libc::O_NONBLOCK);
        SIGNALLED.store(to.into_raw_fd(), Ordering::Relaxed);
        for signal in SIGNALS {
            let mut old: libc::sigaction = std::mem::zeroed();
            libc::sigaction(signal, std::ptr::null(), &mut old);
            // Started with `nohup` or in the background of a script: that one is meant to be ignored.
            if signal != libc::SIGTERM && old.sa_sigaction == libc::SIG_IGN {
                continue;
            }
            let mut new: libc::sigaction = std::mem::zeroed();
            new.sa_sigaction = note as extern "C" fn(libc::c_int) as usize;
            new.sa_flags = libc::SA_RESTART;
            if libc::sigaction(signal, &new, std::ptr::null_mut()) != 0 {
                return Err(std::io::Error::last_os_error().into());
            }
        }
    }
    std::thread::Builder::new()
        .name("signals".into())
        .spawn(move || {
            while signals.read_exact(&mut [0]).is_ok() {
                match end(&session) {
                    Ok(()) => return then(),
                    Err(e) => tell(format!("{e:#}")),
                }
            }
        })?;
    Ok(())
}
