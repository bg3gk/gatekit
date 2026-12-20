//! Study acquired registrations on an explicitly selected live Host. The
//! caller brackets both copies using the existing developer connection.
//! A switch or assignment can describe a different phase from the visible UI.
use super::*;
use gatekit_session::{
    capture::transport::timing::stamp,
    client::{World, array, dialogue::Layout},
    inspector::Identity,
};

#[path = "players/roster.rs"]
mod roster;
#[cfg(test)]
#[path = "players/tests.rs"]
mod tests;
#[path = "players/ui.rs"]
pub(super) mod ui;

pub(super) struct Context {
    pub armed: Value,
    pub world: u64,
    sequence: u64,
    qpc: u64,
    dropped: u64,
}

fn result(v: &Value) -> &Value {
    v.get("result").unwrap_or(v)
}
fn number(v: &Value, key: &str) -> Result<u64> {
    v[key]
        .as_u64()
        .ok_or_else(|| error(format!("Missing numeric {key}")))
}
pub(super) fn context(input: &Value) -> Result<Context> {
    let v = result(input);
    let identity: Identity = serde_json::from_value(v["identity"].clone())?;
    let image = match identity.renderer.as_str() {
        "dx11" => "bg3_dx11.exe",
        "vulkan" => "bg3.exe",
        _ => return Err(error("Unsupported renderer")),
    };
    let armed = json!({"image":image,"build":identity.build,"sha256":identity.image,
    "born":identity.created,"pid":identity.pid,"profile":identity.profile,"session":identity.session});
    verify_image(&armed)?;
    let world = number(v, "world")?;
    let sequence = number(v, "sequence")?;
    let marker = v["events"]
        .as_array()
        .and_then(|rows| rows.last())
        .ok_or("Missing Host mark")?;
    let qpc = number(marker, "qpc_100ns")?;
    check(
        identity.pid != 0
            && identity.created != 0
            && identity.build == player::BUILD
            && !identity.profile.is_empty()
            && identity.session.len() == 32
            && identity.session.bytes().all(|b| b.is_ascii_hexdigit())
            && world != 0
            && sequence != 0
            && qpc != 0
            && marker["world"] == world
            && marker["sequence"] == sequence
            && marker["event"] == "mark"
            && marker["details"]["label"] == "players",
        "Expected current Host results immediately after dev.mark('players') in a loaded world",
    )?;
    Ok(Context {
        armed,
        world,
        sequence,
        qpc,
        dropped: number(v, "dropped")?,
    })
}

fn validate(before: &Value, sha: &str, report: &Value, after: &Value) -> Result<()> {
    let a = context(before)?;
    let b = context(after)?;
    let view = &report["client"];
    let opened = number(view, "begin_qpc_100ns")?;
    let closed = number(view, "end_qpc_100ns")?;
    check(
        a.armed == b.armed
            && a.armed == report["armed"]
            && a.world == b.world
            && report["mapping"] == a.world
            && report["replay_sha256"] == sha
            && report["samples"] == 2
            && report["atomic"] == false
            && view["scope"] == "local player registrations"
            && view["action_permission"] == false
            && a.dropped == b.dropped
            && a.qpc < opened
            && opened <= closed
            && closed < b.qpc
            && a.sequence < b.sequence,
        "Mismatched process, generation, request order or missed observations",
    )?;
    let rows = result(after)["events"]
        .as_array()
        .ok_or("Missing closing history")?;
    let len = usize::try_from(b.sequence - a.sequence)?
        .checked_add(1)
        .ok_or("Invalid sequence")?;
    check(len <= rows.len(), "Opening Host mark aged out")?;
    let retained = &rows[rows.len() - len..];
    check(
        Some(&retained[0]) == result(before)["events"].as_array().unwrap().last()
            && retained.iter().enumerate().all(|(i, row)| {
                row["world"] == a.world
                    && row["sequence"] == a.sequence + i as u64
                    && !matches!(row["event"].as_str(), Some("world" | "Ready"))
            }),
        "Host generation changed or marker sequence is incomplete",
    )
}
pub(super) fn check_window(paths: &[PathBuf]) -> Result<Value> {
    let [first, sample, last] = paths else {
        return Err(error("Expected three player observations"));
    };
    let (before, sha) = document(first)?;
    let (report, digest) = document(sample)?;
    let (after, end) = document(last)?;
    validate(&before, &sha, &report, &after)?;
    Ok(
        json!({"verified":"Host world window","world":report["mapping"],"armed":report["armed"],
        "before_sha256":sha,"sample_sha256":digest,"after_sha256":end,
        "input_ownership":"unverified","action_permission":false}),
    )
}

#[derive(Clone, Copy)]
pub(super) struct Input {
    pub(super) manager: usize,
    pub(super) switch: usize,
    pub(super) server: usize,
    pub(super) ui: ui::Ui,
}
impl Input {
    fn image(name: &str) -> Result<Self> {
        match name {
            "bg3_dx11.exe" => Ok(Self {
                manager: 0x604c1e0,
                switch: 0x6150c08,
                server: 0x5ff13f0,
                ui: ui::Ui {
                    resources: 0x6048958,
                    players: 0x60497a8,
                },
            }),
            "bg3.exe" => Ok(Self {
                manager: 0x62d5990,
                switch: 0x63da3e8,
                server: 0x627ad40,
                ui: ui::Ui {
                    resources: 0x62d20b0,
                    players: 0x62d2ef8,
                },
            }),
            _ => Err(error("Unknown input image")),
        }
    }
    fn sample(&self, w: &World<impl Source>, roots: &mut Vec<u64>) -> Result<Value> {
        let m = w.m;
        let switch = m.at(w.base, self.switch, 1)?[0];
        check(switch <= 1, "Unrecognized mode switch")?;
        let manager = m.ptr(w.base, self.manager)?;
        let links = m.ptr(w.anchor[0], 0x98)?;
        let server = m.ptr(w.base, self.server)?;
        let network = m.ptr(server, 0xa8)?;
        roots.extend([manager, links, server, network]);
        let users = word(&m.at(network, 0x69c, 4)?, 0);
        let clients = word(&m.at(links, 0x56c, 4)?, 0);
        let table = m.at(manager, 0x190, 64)?;
        let state = m.at(manager, 0x388, 24)?;
        let mut slots = Vec::new();
        for i in 0..4 {
            let (ptr, n) = array(&table, i * 16, 16)?;
            roots.push(ptr);
            let mut members = Vec::new();
            if n > 0 {
                let list = m.at(ptr, 0, n * 2)?;
                members.extend(
                    list.as_chunks::<2>()
                        .0
                        .iter()
                        .map(|p| i16::from_le_bytes(*p)),
                );
            }
            slots.push(json!({"index":i,"mode_code":word(&state,4*i) as i32,
                "device_code":small(&state,16+i*2) as i16,"members":members}));
        }
        Ok(
            json!({"switch":switch,"slots":slots,"server_user_count":users,"client_link_count":clients,
                "ui":self.ui.sample(w,roots)?}),
        )
    }
}

pub(super) fn stable(
    m: &impl Source,
    base: u64,
    roots: &Roots,
    layout: &Layout,
    input: Input,
) -> Result<Value> {
    let sample = || -> Result<_> {
        let w = World::open(m, base, roots.client, roots.running)?;
        let mut identity = w.anchor.to_vec();
        let devices = input.sample(&w, &mut identity)?;
        let roster = roster::read(&w, layout, &mut identity)?;
        check(
            w.anchor == World::anchor(m, base, roots.client, roots.running)?,
            "World changed while reading local players",
        )?;
        Ok((identity, devices, roster))
    };
    let first = sample()?;
    check(
        first == sample()?,
        "Player, input, dialogue or world changed between copies",
    )?;
    Ok(
        json!({"scope":"local player registrations","input":first.1,"roster":first.2,
        "layout_presented":"unverified","input_ownership":"unverified","action_permission":false}),
    )
}

pub(super) fn observe(
    m: &impl Source,
    base: u64,
    roots: &Roots,
    context: &Context,
) -> Result<Value> {
    let name = text(&context.armed, "image")?;
    let start = stamp();
    check(context.qpc < start, "Host mark did not precede observation")?;
    let mut view = stable(
        m,
        base,
        roots,
        &Layout::for_image(name)?,
        Input::image(name)?,
    )?;
    let end = stamp();
    check(start <= end, "Clock unavailable")?;
    view["begin_qpc_100ns"] = json!(start);
    view["end_qpc_100ns"] = json!(end);
    Ok(view)
}
