use std::path::Path;
use std::process::ExitCode;
use std::sync::Arc;
use std::time::{Duration, Instant};

use agentic_beamng_maps::{
    desktop, level, mcp, render::Role, session::Session, store::Project, ui,
};
use anyhow::{Result, anyhow, bail};

const USAGE: &str = "\
Usage: agentic-beamng-maps [command]

Without a command, opens the window and starts the MCP server for agents.
  --install                                add the app to the application menu, or update it
  import <level folder> <project folder>   make a project from a BeamNG level
  export <project folder> <level folder>   write the BeamNG level
  serve <project folder> [port]            MCP server without a window; does not save by itself on exit.
                                           Stops after half an hour without requests, or 5 minutes when
                                           the program that started it is gone

AGENTIC_VIDEO_MB in the environment limits the video memory, AGENTIC_PORT sets the port of the window; both for tests.";

fn main() -> ExitCode {
    agentic_beamng_maps::memory::limit_pools();
    let args: Vec<String> = std::env::args().skip(1).collect();
    match run(&args.iter().map(String::as_str).collect::<Vec<_>>()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            desktop::tell(format!("{e:#}"));
            ExitCode::FAILURE
        }
    }
}

/// A panic in the window must not end the program while the renderer is drawing.
fn guarded(work: impl FnOnce() -> Result<()>) -> Result<()> {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(work))
        .unwrap_or_else(|_| Err(anyhow!("the program crashed; the lines above say where")))
}

/// Runs until the window is closed. A second copy ends here, before GPUI or the renderer touch the graphics card.
fn window(session: &Arc<Session>) -> Result<()> {
    if let Some(dir) = session.taken() {
        bail!(
            "{} is already open in another copy of this program; this one did not start",
            dir.display()
        );
    }
    let port = std::env::var("AGENTIC_PORT").ok();
    let port = port.and_then(|p| p.parse().ok()).unwrap_or(mcp::PORT);
    let server = mcp::serve(session.clone(), port)?;
    if !session.ended() {
        ui::run(session.clone(), server);
    }
    Ok(())
}

/// Ends by itself, so that forgotten servers do not keep memory.
fn serve(session: &Arc<Session>, project: &Path, port: Option<&&str>) -> Result<()> {
    const ALONE: Duration = Duration::from_secs(5 * 60);
    const LONGEST: Duration = Duration::from_secs(30 * 60);
    session.open(project)?;
    let port = port.map_or(Ok(mcp::PORT), |p| p.parse())?;
    println!("{}", mcp::serve(session.clone(), port)?);
    let parent = std::os::unix::process::parent_id();
    loop {
        std::thread::sleep(Duration::from_secs(5));
        let alone = std::os::unix::process::parent_id() != parent;
        let quiet = session.quiet();
        if quiet > LONGEST || (alone && quiet > ALONE) {
            println!(
                "stopped, because nobody asked anything for {} minutes",
                quiet.as_secs() / 60
            );
            return Ok(());
        }
    }
}

fn run(args: &[&str]) -> Result<()> {
    let start = Instant::now();
    match args {
        [] => {
            let session = Session::start(Role::Window)?;
            desktop::end_on_signals(session.clone(), || ())?;
            let done = guarded(|| window(&session));
            desktop::end_anyway(&session)?;
            done.inspect_err(|e| desktop::notify(&format!("{e:#}")))?;
            if session.starts_again() {
                let e = desktop::restart();
                desktop::notify(&format!("{e:#}"));
                return Err(e);
            }
        }
        ["--install"] => println!("Installed {}", desktop::install()?.display()),
        ["import", from, to] => {
            level::import(Path::new(from), Path::new(to), &|s| println!("{s}"))?;
            println!("done in {:.1} s", start.elapsed().as_secs_f32());
        }
        ["export", project, out] => {
            let (project, world) = Project::open(Path::new(project))?;
            let done = level::export(&world, &project.dir, Path::new(out), &world.level)?;
            println!("{done:?} in {:.1} s", start.elapsed().as_secs_f32());
        }
        ["serve", project, rest @ ..] => {
            let session = Session::start(Role::Server)?;
            desktop::end_on_signals(session.clone(), || std::process::exit(0))?;
            let done = guarded(|| serve(&session, Path::new(project), rest.first()));
            desktop::end_anyway(&session)?;
            done?;
        }
        _ => println!("{USAGE}"),
    }
    Ok(())
}
