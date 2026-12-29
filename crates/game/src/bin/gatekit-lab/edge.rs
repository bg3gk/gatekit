//! Verify a single event receipt locally, retaining gaps elsewhere in the run.
use super::*;
#[cfg(test)]
#[path = "edge/tests.rs"]
mod tests;

#[derive(clap::Args)]
pub(crate) struct Options {
    /// Saved published dev.captureStatus response. Its path is never opened.
    receipt: PathBuf,
    /// Simultaneous performance --frames report from this game process.
    frames: PathBuf,
    /// Require independent Host event records from the same developer connection.
    #[arg(long)]
    events: Option<PathBuf>,
    /// Require the exact PNG bound by the receipt, even if relocated.
    #[arg(long)]
    png: Option<PathBuf>,
}

impl Binding for Identity {
    fn confirm(&self, id: &Identity) -> Result<()> {
        if id != self {
            return Err(
                "Developer observations belong to another Player, image or world source".into(),
            );
        }
        Ok(())
    }
}

fn hex(text: &str, length: usize) -> bool {
    text.len() == length && text.bytes().all(|b| b.is_ascii_hexdigit())
}

fn number_text(v: &Value, key: &str) -> Result<u64> {
    let text = v[key]
        .as_str()
        .ok_or_else(|| format!("Missing decimal text {key}"))?;
    let n = text.parse::<u64>()?;
    if n.to_string() != text {
        return Err(format!("Invalid {key}").into());
    }
    Ok(n)
}

fn identity(receipt: &Value, report: &Value) -> Result<Identity> {
    let launch = &report["identity"];
    let result = &receipt["result"];
    let edge = &result["trigger"];
    let session = edge["player_session"]
        .as_str()
        .ok_or("Missing Player session")?;
    let (owner, serial) = receipt["ticket"]
        .as_str()
        .and_then(|s| s.split_once('.'))
        .ok_or("Invalid receipt ticket")?;
    let (source, executable) = match launch["image"]["variant"].as_str() {
        Some("vulkan") => ("Vulkan swapchain", "bg3.exe"),
        Some("dx11") => ("DXGI swapchain", "bg3_dx11.exe"),
        _ => return Err("Unexpected renderer".into()),
    };
    if launch["image"]["sha256"]
        != gatekit_game::player::renderer_digest(std::path::Path::new(executable))?
    {
        return Err("Unrecognized renderer digest in the measurement report".into());
    }
    let profile = edge["profile_id"]
        .as_str()
        .ok_or("Missing profile identity")?;
    let created = number_text(edge, "process_creation_filetime")?;
    if receipt["state"] != "published"
        || result["stage"] != "present"
        || result["source"] != source
        || result["pid"] != launch["pid"]
        || result["session"] != launch["session"]
        || result["renderer"] != launch["image"]["variant"]
        || result["source_qpc_100ns"] != edge["presentation_qpc_100ns"]
        || created == 0
        || launch["created_filetime"] != created
        || edge["image_sha256"] != launch["image"]["sha256"]
        || edge["event"] != "world.leave"
        || edge["phase"] != "first_qualified_capture_scan"
        || profile.is_empty()
        || !hex(session, 32)
        || owner != session
        || !hex(serial, 16)
        || !u64::from_str_radix(serial, 16).is_ok_and(|v| v != 0 && v & 7 == 0)
        || number(edge, "world")? == 0
        || number(result, "bytes")? == 0
    {
        return Err("Receipt and measured process, surface or event differ".into());
    }
    Ok(Identity {
        profile: profile.into(),
        session: session.into(),
        created,
        pid: number(result, "pid")?.try_into()?,
        image: edge["image_sha256"]
            .as_str()
            .ok_or("Missing executable digest")?
            .into(),
        renderer: result["renderer"]
            .as_str()
            .ok_or("Missing renderer")?
            .into(),
        build: gatekit_game::player::BUILD,
    })
}

fn host(events: &Events, edge: &Value) -> Result<Value> {
    let mut same = events.by_sequence.values().filter(|e| {
        e["qpc_100ns"] == edge["event_qpc_100ns"]
            && e["event"] == "Host"
            && e["details"]["kind"] == gatekit_sdk::WORLD_LEAVE
    });
    let Some(signal) = same.next() else {
        return Err("No matching Host WORLD_LEAVE observation".into());
    };
    if same.next().is_some()
        || signal["world"] != edge["world"]
        || signal["details"]["generation"] != edge["world"]
        || signal["details"]["value"] != 0
        || signal["token"] != ""
    {
        return Err("Ambiguous Host world or repeated event".into());
    }
    let mut resets = events
        .by_sequence
        .values()
        .filter(|e| e["qpc_100ns"] == signal["qpc_100ns"] && e["event"] == "world");
    let Some(reset) = resets.next() else {
        return Err("Missing matching world retirement".into());
    };
    if resets.next().is_some()
        || reset["details"]["generation"] != 0
        || reset["world"] != 0
        || reset["thread"] != signal["thread"]
        || reset["token"] != ""
        || number(reset, "sequence")? <= number(signal, "sequence")?
    {
        return Err("Different Host thread, world or observation order".into());
    }
    Ok(
        json!({"event":signal,"retirement":reset,"snapshots":events.snapshots,
        "dropped":events.dropped,"command_errors":events.errors,"repeated_records":events.repeated}),
    )
}

fn markers(receipt: &Value, report: &Value) -> Result<Value> {
    let result = &receipt["result"];
    let edge = &result["trigger"];
    let frame = number(result, "frame")?;
    let generation = number(result, "surface_generation")?;
    if frame < 2 || generation == 0 {
        return Err("No prior presentation on this surface".into());
    }
    let submitted = number(edge, "submitted_qpc_100ns")?;
    let armed = number(edge, "armed_qpc_100ns")?;
    let observed = number(edge, "armed_through_qpc_100ns")?;
    let deadline = number(edge, "deadline_qpc_100ns")?;
    let signal = number(edge, "event_qpc_100ns")?;
    let scan = number(edge, "presentation_qpc_100ns")?;
    if submitted == 0
        || submitted > armed
        || armed > observed
        || observed >= signal
        || signal >= deadline
        || deadline - submitted > 300_000_000
        || signal >= scan
        || scan - signal >= 17_000_000
    {
        return Err("Event deadline or counter order invalid".into());
    }
    let frames = &report["frames"];
    let rows: Vec<[u64; 8]> = serde_json::from_value(frames["rows"].clone())?;
    let calls = rows.iter().filter(|row| row[0] == 1).collect::<Vec<_>>();
    let unique = |f: u64| -> Result<usize> {
        let mut found = calls
            .iter()
            .enumerate()
            .filter(|(_, r)| r[2] == generation && r[3] == f);
        let (i, r) = found
            .next()
            .ok_or("Callback missing beside the selected event")?;
        if found.next().is_some()
            || r[7] & 2 == 0
            || r[4] == 0
            || r[4] > r[5]
            || r[5] > r[6]
            || frames["duplicates"]
                .as_array()
                .is_some_and(|list| list.contains(&json!([generation, f])))
        {
            return Err("Conflicting or failed callback beside event".into());
        }
        Ok(i)
    };
    let before = unique(frame - 1)?;
    let index = unique(frame)?;
    let prior = calls[before];
    let candidate = calls[index];
    if index != before + 1
        || prior[6] > candidate[4]
        || candidate[7] & 1 == 0
        || !(candidate[4]..=candidate[5]).contains(&scan)
        || (observed != armed && !(prior[4]..=prior[5]).contains(&observed))
        || (observed == armed && armed < prior[4])
        || calls
            .iter()
            .enumerate()
            .any(|(i, r)| i != before && i != index && r[4] < candidate[6] && r[6] > prior[4])
    {
        return Err("Missing first copy or inconsistent adjacent capture phases".into());
    }
    let ordering = if signal == prior[6] || signal == candidate[4] {
        "same_counter"
    } else if signal <= prior[6] || signal >= candidate[4] {
        "inside_callback"
    } else {
        "between_callbacks"
    };
    Ok(json!({
        "scope":"local presentation timing only, no display or pixel verification",
        "receipt": receipt, "previous_callback":prior,"callback":candidate,
        "status":ordering,"complete":ordering=="between_callbacks",
        "event_to_scan_100ns":scan-signal,"scan_to_forward_100ns":candidate[5]-scan,
        "window_complete":report["complete"], "window_missing_callbacks":frames["missing_callbacks"],
        "window_overwritten":frames["overwritten"], "window_contended":frames["contended"],
        "window_failed_or_invalid":frames["failed_or_invalid"],"timing_sha256":report["sha256"]
    }))
}

fn verify_png(result: &Value, bytes: &[u8]) -> Result<Value> {
    let expected = result["trigger"]["png_sha256"]
        .as_str()
        .ok_or("No PNG digest in this receipt")?;
    let sha = format!("{:x}", Sha256::digest(bytes));
    if expected != sha || result["bytes"] != bytes.len() {
        return Err("PNG digest or length mismatch".into());
    }
    let mut decoder = png::Decoder::new(io::Cursor::new(bytes)).read_info()?;
    let info = decoder.info();
    let (w, h) = (info.width, info.height);
    if !(1..=8192).contains(&w)
        || !(1..=8192).contains(&h)
        || w * h > 4096 * 2160
        || result["width"] != w
        || result["height"] != h
        || info.srgb != Some(png::SrgbRenderingIntent::Perceptual)
        || info.color_type != png::ColorType::Rgb
        || info.bit_depth != png::BitDepth::Eight
        || info.animation_control.is_some()
    {
        return Err("Expected a bounded sRGB RGB8 still at the recorded dimensions".into());
    }
    let mut rgb = vec![0; w as usize * h as usize * 3];
    if decoder.next_frame(&mut rgb)?.buffer_size() != rgb.len() {
        return Err("Unexpected decoded PNG extent".into());
    }
    decoder.finish()?;
    Ok(
        json!({"sha256":sha,"rgb_sha256":format!("{:x}",Sha256::digest(&rgb)),
        "bytes":bytes.len(),"width":w,"height":h,"space":"sRGB"}),
    )
}

pub(crate) fn run(options: Options) -> Result<Value> {
    let mut bytes = Vec::new();
    open(&options.receipt, 65536)?.read_to_end(&mut bytes)?;
    let value: Value = serde_json::from_slice(&bytes)?;
    let receipt = if value.get("state").is_none() {
        &value["result"]
    } else {
        &value
    };
    let report = crate::performance::audit::inspect(&options.frames, true)?;
    let id = identity(receipt, &report)?;
    let mut out = markers(receipt, &report)?;
    out["receipt_sha256"] = json!(format!("{:x}", Sha256::digest(&bytes)));
    out["host_verified"] = json!(false);
    out["png_verified"] = json!(false);
    if let Some(path) = options.png {
        let absolute = std::path::absolute(&path)?;
        let _pins =
            gatekit_game::player::hold_route(absolute.parent().ok_or("Missing PNG directory")?)?;
        let mut data = Vec::new();
        open(&absolute, 64 << 20)?.read_to_end(&mut data)?;
        out["png"] = verify_png(&receipt["result"], &data)?;
        out["png_verified"] = json!(true);
        out["scope"] =
            json!("local presentation timing and exact sRGB pixels, no display verification");
    }
    if let Some(path) = options.events {
        let (events, digest) = Events::read(&path, &id)?;
        out["host"] = host(&events, &receipt["result"]["trigger"])?;
        out["host_verified"] = json!(true);
        out["events_sha256"] = json!(digest);
    }
    Ok(out)
}
