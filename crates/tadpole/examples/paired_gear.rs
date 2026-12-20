//! Read-only client-side counterpart of story-catalog's paired dagger replay.
//! No injection, process suspension, function calls in BG3 or package dependency.
use clap::Parser;
use gatekit_game::{player, profile, profiles};
use gatekit_tadpole::{Result, error, memory::Process};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    cell::Cell,
    fs,
    io::Read,
    path::{Path, PathBuf},
    time::Instant,
};
#[path = "paired_gear/compare.rs"]
mod compare;
// Compile the same role, selector and rotation checks into both offline
// research tools. Neither the game nor an installed SDK is a runtime dependency.
#[path = "../../../sdk/examples/story-probe/src/actors.rs"]
mod actors;
#[path = "../../../sdk/examples/story-probe/src/conversation.rs"]
mod conversation;
#[path = "../../../sdk/examples/story-probe/src/dialogs.rs"]
mod dialogs;
#[path = "paired_gear/ecs.rs"]
mod ecs;
#[path = "support/fixed_strings.rs"]
mod fixed_strings;
#[path = "../../../sdk/examples/story-probe/catalog/src/replay/export/journal.rs"]
mod journal;
#[path = "paired_gear/players.rs"]
mod players;
#[cfg(test)]
#[path = "paired_gear/tests.rs"]
mod tests;
#[path = "paired_gear/visual.rs"]
mod visual;
#[path = "../../../sdk/examples/story-probe/src/volo.rs"]
mod volo;
use fixed_strings::{FixedStrings, wide, word};

#[derive(Parser)]
struct Options {
    /// Absolute named profile directory, not the projected game view.
    #[arg(required_unless_present_any = ["compare","players_check"])]
    profile: Option<PathBuf>,
    /// Full story-catalog replay JSON, or the opening Host results for --players.
    #[arg(required_unless_present_any = ["compare","players_check"])]
    replay: Option<PathBuf>,
    /// Inspect dialogue answer candidates instead of the paired daggers.
    #[arg(long, conflicts_with = "compare")]
    dialogue: bool,
    /// Read local-player and input-manager registrations without a story package.
    #[arg(long, conflicts_with_all = ["compare","dialogue","players_check"])]
    players: bool,
    /// Offline only. Opening Host results, --players output and closing results.
    #[arg(long,num_args=3, conflicts_with_all = ["profile","replay","compare","dialogue"])]
    players_check: Vec<PathBuf>,
    /// Offline only. Equipped report followed by observations in acquisition order.
    #[arg(long, num_args = 3..=65, conflicts_with_all = ["profile","replay"])]
    compare: Vec<PathBuf>,
    /// Full daggers report for a final post-reload observation.
    #[arg(long, requires = "compare")]
    restored: Option<PathBuf>,
}

struct Roots {
    client: u64,
    running: u64,
    pose: u64,
    components: [u64; 6],
}
impl Roots {
    fn image(name: &str) -> Result<Self> {
        match name {
            "bg3_dx11.exe" => Ok(Self {
                client: 0x5fdb270,
                running: 0x591a050,
                pose: 0x3a1f540,
                components: [
                    0x60514ec, 0x60a646c, 0x6053f8c, 0x6053f7c, 0x607e634, 0x607e64c,
                ],
            }),
            "bg3.exe" => Ok(Self {
                client: 0x6264c10,
                running: 0x5b9adc0,
                pose: 0x3a1f310,
                components: [
                    0x62dac9c, 0x632fc1c, 0x62dd73c, 0x62dd72c, 0x6307de4, 0x6307dfc,
                ],
            }),
            _ => Err(error("Unknown renderer")),
        }
    }
}

fn small(data: &[u8], at: usize) -> u16 {
    u16::from_le_bytes(data[at..at + 2].try_into().unwrap())
}
fn check(ok: bool, reason: &str) -> Result<()> {
    if ok { Ok(()) } else { Err(error(reason)) }
}
use gatekit_session::client::Source;
struct Live<'a> {
    process: &'a Process,
    names: Option<FixedStrings<'a>>,
    bytes: Cell<usize>,
    calls: Cell<usize>,
}
impl Source for Live<'_> {
    fn read(&self, at: u64, len: usize) -> Result<Vec<u8>> {
        self.bytes
            .set(self.bytes.get().checked_add(len).ok_or("read overflow")?);
        self.calls.set(self.calls.get() + 1);
        check(
            self.bytes.get() <= 128 << 20 && self.calls.get() <= 300_000,
            "ECS observation budget exhausted",
        )?;
        self.process.read(at, len)
    }
    fn label(&self, id: u32) -> Option<String> {
        (id != u32::MAX)
            .then(|| self.names.as_ref()?.text(id).ok())
            .flatten()
    }
}

fn text<'a>(row: &'a Value, key: &str) -> Result<&'a str> {
    row[key]
        .as_str()
        .filter(|s| !s.is_empty())
        .ok_or_else(|| error(format!("Missing {key}")))
}
type Uuid = [u8; 16];
fn uuid(value: &str) -> Result<Uuid> {
    check(
        value.len() == 36
            && value.bytes().enumerate().all(|(i, b)| {
                if matches!(i, 8 | 13 | 18 | 23) {
                    b == b'-'
                } else {
                    b.is_ascii_hexdigit()
                }
            }),
        "Invalid UUID",
    )?;
    let mut id = u128::from_str_radix(&value.replace('-', ""), 16)?.to_be_bytes();
    check(id != [0; 16], "Empty UUID")?;
    id[..4].reverse();
    for pair in id[4..].as_chunks_mut::<2>().0 {
        pair.reverse();
    }
    Ok(id)
}
struct Pair<'a> {
    ids: [Uuid; 4],
    labels: [&'a str; 4],
    restored: bool,
}
impl<'a> Pair<'a> {
    fn from(replay: &'a Value) -> Result<Self> {
        let pair = &replay["temporary_actor"];
        let daggers = &pair["daggers"];
        let restored = match replay["verified"].as_str() {
            Some("daggers-equipped") => false,
            Some("daggers") => true,
            _ => return Err(error("Expected an equipped or restored comparison replay")),
        };
        check(
            replay["generations"] == if restored { 2 } else { 1 }
                && pair["restored"] == restored
                && replay["reload_observed"] == restored
                && replay["armed"]["build"] == player::BUILD,
            "Unexpected comparison generation or build",
        )?;
        let labels = [
            text(&replay["staging"], "anchor")?,
            text(daggers, "control")?,
            text(pair, "instance")?,
            text(daggers, "temporary")?,
        ];
        let mut ids = [[0; 16]; 4];
        for (i, label) in labels.iter().enumerate() {
            let id = uuid(label)?;
            check(
                !ids.contains(&id)
                    && id != uuid(text(daggers, "template")?)?
                    && id != uuid(text(pair, "template")?)?,
                "Aliased entity or template",
            )?;
            ids[i] = id;
        }
        Ok(Self {
            ids,
            labels,
            restored,
        })
    }
}

fn credentials(root: &Path, armed: &Value) -> Result<PathBuf> {
    let status = profiles::status(root)?;
    let view = profiles::view(root)?;
    let image = text(armed, "image")?;
    let expected = match image {
        "bg3_dx11.exe" => "dx11",
        "bg3.exe" => "vulkan",
        _ => return Err(error("Unexpected image")),
    };
    let token = text(armed, "session")?;
    check(
        status["pid"] == armed["pid"]
            && status["player_session"] == token
            && status["renderer"] == expected
            && status["state"] == "running"
            && token.len() == 32
            && token.bytes().all(|c| c.is_ascii_hexdigit())
            && fs::read_to_string(root.join("workspace.id"))?.trim() == text(armed, "profile")?,
        "Launch identity or selected profile changed",
    )?;
    verify_image(armed)?;
    Ok(view.join("Game/bin").join(image))
}

fn verify_image(armed: &Value) -> Result<()> {
    let image = text(armed, "image")?;
    check(
        include_str!("../../session/fixtures/stock-bin-27290467.sha256")
            .lines()
            .filter_map(|l| l.split_once(' '))
            .any(|(hash, name)| name == image && armed["sha256"] == hash),
        "Renderer digest mismatch",
    )
}

fn document(path: &Path) -> Result<(Value, String)> {
    let mut bytes = Vec::new();
    fs::File::open(path)?
        .take((1 << 20) + 1)
        .read_to_end(&mut bytes)?;
    check(bytes.len() <= 1 << 20, "Oversized JSON input")?;
    let data = serde_json::from_slice(bytes.strip_prefix(&[0xef, 0xbb, 0xbf]).unwrap_or(&bytes))?;
    Ok((data, format!("{:x}", Sha256::digest(&bytes))))
}

fn observe(profile: &Path, report: &Path, dialogue: bool, players: bool) -> Result<Value> {
    check(profile.is_absolute(), "Expected an absolute named profile")?;
    let (replay, digest) = document(report)?;
    let context = players.then(|| players::context(&replay)).transpose()?;
    let pair = (!dialogue && !players)
        .then(|| Pair::from(&replay))
        .transpose()?;
    let armed = context.as_ref().map_or(&replay["armed"], |c| &c.armed);
    let name = text(armed, "image")?;
    let roots = Roots::image(name)?;
    let root = profiles::resolve_workspace(profile)?;
    let _pins = player::hold_route(&root)?;
    let image = credentials(&root, armed)?;
    let scene = dialogue
        .then(|| ecs::dialogue::Scene::open(&root, &replay))
        .transpose()?;
    player::verify_renderer(&image)?;
    let process = Process::open(
        armed["pid"].as_u64().ok_or("Missing PID")?.try_into()?,
        false,
    )?;
    check(
        armed["born"] == process.creation_filetime,
        "Process lifetime changed",
    )?;
    let modules = process.modules()?;
    let renderer = modules
        .iter()
        .find(|m| m.name == name)
        .ok_or("Missing renderer")?;
    check(
        profile::resolve(Path::new(&renderer.path))? == profile::resolve(&image)?,
        "Wrong private game view",
    )?;
    let base = renderer.base;
    let names = (!players)
        .then(|| FixedStrings::open(&process, base, fixed_strings::Roots::for_image(name)?))
        .transpose()?;
    let live = Live {
        process: &process,
        names,
        bytes: Cell::new(0),
        calls: Cell::new(0),
    };
    let start = Instant::now();
    let result = match (pair, scene, &context) {
        (Some(pair), None, None) => ecs::stable(&live, base, &roots, &pair)?,
        (None, Some(scene), None) => scene.observe(&live, base, &roots)?,
        (None, None, Some(context)) => players::observe(&live, base, &roots, context)?,
        _ => return Err(error("Expected one experiment")),
    };
    let elapsed = start.elapsed();
    check(
        credentials(&root, armed)? == image,
        "Profile changed during observation",
    )?;
    Ok(json!({"armed":armed,"replay_sha256":digest,
        "mapping":context.as_ref().map_or_else(||replay["generations"].clone(),|c|json!(c.world)),"samples":2,"atomic":false,"elapsed_us":elapsed.as_micros(),
        "ecs_reads":live.calls.get(),"ecs_bytes":live.bytes.get(),"client":result}))
}

fn main() -> Result<()> {
    let options = Options::parse();
    let result = match (options.profile, options.replay) {
        (Some(root), Some(report)) => observe(&root, &report, options.dialogue, options.players)?,
        _ if !options.players_check.is_empty() => players::check_window(&options.players_check)?,
        _ => compare::run(&options.compare, options.restored.as_deref())?,
    };
    println!("{}", serde_json::to_string_pretty(&result)?);
    Ok(())
}
