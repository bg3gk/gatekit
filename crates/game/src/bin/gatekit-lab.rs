//! Reproduce the pre-Player research without launching BG3 or changing a store.
#[path = "gatekit-lab/depots.rs"]
mod depots;
#[path = "gatekit-lab/graphics.rs"]
mod graphics;
#[path = "gatekit-lab/history.rs"]
mod history;
#[cfg(feature = "frame-research")]
#[path = "gatekit-lab/performance.rs"]
mod performance;
#[path = "gatekit-lab/replay.rs"]
mod replay;
#[path = "gatekit-lab/resources.rs"]
mod resources;
#[path = "gatekit-lab/session.rs"]
mod session;
#[path = "gatekit-lab/usage.rs"]
mod usage;

use clap::Parser;
use serde_json::{Value, json};
use std::{
    env, fs, io,
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
const ROOT: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../..");

#[derive(Parser)]
#[command(about = "Local engineering fixtures. No game launch or store changes.")]
struct Options {
    /// Verify JSON values against a saved report. Graphics compares the observations across all repeats.
    #[arg(long)]
    expect: Option<PathBuf>,
    #[command(subcommand)]
    experiment: Experiment,
}

#[derive(clap::Subcommand)]
enum Experiment {
    /// Verify installed retail PAKs against pinned Steam manifests and emit a SHA-256 catalog.
    Depots {
        game: PathBuf,
        depotcache: PathBuf,
        output: PathBuf,
    },
    /// Measure NTFS trees in argument order, including ignored files. Skip reparse points.
    ///
    /// Use distinct, non-overlapping roots and stop writers for repeatable results.
    /// logicalBytes counts names, uniqueLogicalBytes counts files, and allocatedBytes
    /// sums default-stream allocations once per file. The combined row deduplicates
    /// across roots. hardLinks.externalAllocatedBytes includes files with names
    /// outside the measured scope. Directory metadata and alternate streams are excluded.
    Usage {
        #[arg(required = true)]
        roots: Vec<PathBuf>,
    },
    /// Inspect an orphaned Windows profile. Supply its exact folder ID to retire it.
    Registration {
        profile: PathBuf,
        #[arg(long)]
        retire: Option<String>,
    },
    /// Compare native Vulkan and D3D11 using the project's Vulkan canary.
    Graphics,
    /// Locate DXGI methods on a local, unattached D3D11 composition surface.
    Dxgi,
    /// Decode composited GIF frames and measure timeline and pixel changes.
    Gif {
        #[arg(required = true)]
        files: Vec<PathBuf>,
    },
    /// Compare a series --gif replay with its lossless frames and source clock.
    Replay {
        manifest: PathBuf,
        /// Trace a rectangle of output pixels over time. Repeat for distinct areas.
        #[arg(long, value_name = "X,Y,WIDTH,HEIGHT")]
        region: Vec<replay::Region>,
    },
    /// Audit the requested intervals and actual presentations of a timed renderer series.
    Cadence {
        manifest: PathBuf,
        /// The requested window, required when only the playback duration was saved.
        #[arg(long)]
        duration_ms: Option<u64>,
        /// Decode the numbered PNGs and identify repeated RGB content.
        #[arg(long)]
        pixels: bool,
    },
    /// Bound live developer observations by verified renderer samples.
    Correlate(replay::correlate::Options),
    #[cfg(feature = "frame-research")]
    /// Verify a triggered still against local callback markers and optional Host events.
    Edge(replay::correlate::edge::Options),
    /// Extract unscaled PNG pixels and their GIF counterpart from one series.
    Fragment(replay::fragment::Options),
    /// Run direct, delegated, ambiguous and orphaned process fixtures.
    Sessions,
    #[cfg(feature = "frame-research")]
    /// Sample one verified renderer. No input. Media work requires --capture.
    Performance(performance::Options),
    #[cfg(feature = "frame-research")]
    /// Recompute saved measurements or compare matched, alternating runs.
    PerformanceAudit(performance::audit::Options),
    #[cfg(feature = "frame-research")]
    /// Validate warmed, alternating pairs from a local TOML study plan.
    PerformanceStudy {
        plan: PathBuf,
        /// Also decode the series frames and any replay GIF.
        #[arg(long)]
        pixels: bool,
    },
    #[cfg(feature = "frame-research")]
    /// Measure a timed series manifest or a single shot receipt, optionally inside a performance window.
    PerformanceCapture(replay::overhead::Options),
    /// Compare discovery of a private renderer with an earlier capture's HWND.
    Surface {
        workspace: PathBuf,
        session: String,
        pid: u32,
        window: usize,
        /// Request a non-activating restore only for this minimized private renderer.
        #[arg(long)]
        restore: bool,
    },
    /// Aggregate closed groups from a supplied gameprocess_log.txt copy.
    History { log: PathBuf },
    /// Compare honour.lsv and reloads/*.lsv against campaigns.txt (one UUID per line).
    Saves { tools: PathBuf, revision: PathBuf },
    /// Read Toolkit assemblies, game manifests, script resources and story headers.
    Toolkit {
        tools: PathBuf,
        game: PathBuf,
        toolkit: PathBuf,
    },
    #[command(hide = true)]
    Fixture { role: String, count: Option<usize> },
}

/// A fresh, private child of the checkout's existing build directory.
struct Scratch(PathBuf);
impl Scratch {
    fn create() -> Result<Self> {
        // Keep the native drive path. Several external loaders do not parse
        // the extended path prefix returned by Windows canonicalization.
        let root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .ancestors()
            .nth(2)
            .ok_or("Missing workspace root")?
            .join("target");
        for part in root.ancestors() {
            gatekit_game::checked(part)?;
        }
        let path = root.join(format!("gatekit-lab-{}", std::process::id()));
        fs::create_dir(&path)?;
        Ok(Self(path))
    }
}
impl Drop for Scratch {
    fn drop(&mut self) {
        if let Err(e) =
            gatekit_game::validate_tree(&self.0, true).and_then(|()| fs::remove_dir_all(&self.0))
        {
            eprintln!("Inspect retained fixture at {} ({e})", self.0.display());
        }
    }
}

fn fixture(role: &str) -> Result<Command> {
    let mut cmd = Command::new(env::current_exe()?);
    cmd.args(["fixture", role]).stdin(Stdio::null());
    Ok(cmd)
}

fn output(cmd: &mut Command) -> Result<String> {
    let result = cmd.stdin(Stdio::null()).stderr(Stdio::inherit()).output()?;
    if !result.status.success() {
        return Err(format!(
            "{} exited with {}",
            cmd.get_program().to_string_lossy(),
            result.status
        )
        .into());
    }
    Ok(String::from_utf8(result.stdout)?)
}

fn main() -> Result<()> {
    let options = Options::parse();
    let report = match options.experiment {
        Experiment::Depots {
            game,
            depotcache,
            output,
        } => depots::verify(&game, &depotcache, &output)?,
        Experiment::Usage { roots } => usage::measure(&roots)?,
        Experiment::Registration { profile, retire } => {
            gatekit_game::appcontainer::Container::orphan(&profile, retire.as_deref())?
        }
        Experiment::Graphics => graphics::run(&Scratch::create()?.0)?,
        Experiment::Dxgi => graphics::dxgi()?,
        Experiment::Gif { files } => graphics::inspect_gifs(&files)?,
        Experiment::Replay { manifest, region } => replay::compare(&manifest, region)?,
        Experiment::Cadence {
            manifest,
            duration_ms,
            pixels,
        } => replay::cadence::inspect(&manifest, duration_ms, pixels)?,
        Experiment::Correlate(options) => replay::correlate::run(options)?,
        #[cfg(feature = "frame-research")]
        Experiment::Edge(options) => replay::correlate::edge::run(options)?,
        Experiment::Fragment(options) => replay::fragment::run(options)?,
        Experiment::Sessions => session::run(&Scratch::create()?.0)?,
        #[cfg(feature = "frame-research")]
        Experiment::Performance(options) => performance::run(options)?,
        #[cfg(feature = "frame-research")]
        Experiment::PerformanceAudit(options) => performance::audit::run(options)?,
        #[cfg(feature = "frame-research")]
        Experiment::PerformanceStudy { plan, pixels } => performance::study::run(&plan, pixels)?,
        #[cfg(feature = "frame-research")]
        Experiment::PerformanceCapture(options) => replay::overhead::run(options)?,
        Experiment::Surface {
            workspace,
            session,
            pid,
            window,
            restore,
        } => session::surface(&workspace, &session, pid, window, restore)?,
        Experiment::History { log } => history::read(io::BufReader::new(fs::File::open(log)?))?,
        Experiment::Saves { tools, revision } => {
            resources::saves(&tools, &revision, &Scratch::create()?.0)?
        }
        Experiment::Toolkit {
            tools,
            game,
            toolkit,
        } => resources::toolkit(&tools, &game, &toolkit, &Scratch::create()?.0)?,
        Experiment::Fixture { role, count } => {
            if matches!(role.as_str(), "vk" | "dx") {
                println!("{}", graphics::probe(&role)?);
                return Ok(());
            }
            return session::role(&role, count.unwrap_or(1));
        }
    };
    let text = serde_json::to_string_pretty(&report)?;
    println!("{text}");
    if report.get("complete").is_some_and(|v| v == false) {
        return Err("Incomplete measurement. See the report for details.".into());
    }
    if let Some(baseline) = options.expect
        && !matches_baseline(&report, &text, &fs::read(&baseline)?)?
    {
        return Err(format!("Measurements differ from {}", baseline.display()).into());
    }
    Ok(())
}

fn matches_baseline(report: &Value, text: &str, baseline: &[u8]) -> Result<bool> {
    // A saved decimal pixel metric can round to the adjacent f64 on
    // parsing. Exact serialized output already proves equality.
    if baseline.trim_ascii() == text.as_bytes() {
        return Ok(true);
    }
    let expected: Value = serde_json::from_slice(baseline)?;
    Ok(match expected.as_array() {
        Some(runs) if report.get("results").is_some() => {
            !runs.is_empty() && runs.iter().all(|run| run["results"] == report["results"])
        }
        _ => expected == *report,
    })
}

#[test]
fn exact_serialized_pixel_metrics_match_and_changed_digests_fail() -> Result<()> {
    let report = json!({"error":1.9895270543981483,"rms":2.7928010081394654,"sha256":"abc"});
    let text = serde_json::to_string_pretty(&report)?;
    assert!(matches_baseline(
        &report,
        &text,
        format!("{text}\r\n").as_bytes()
    )?);
    assert!(!matches_baseline(
        &report,
        &text,
        text.replace("abc", "def").as_bytes()
    )?);
    Ok(())
}
