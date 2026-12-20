//! Reconcile a bounded debugger read at one stock canvas-owner slot with a private renderer session.
use std::{env, fs, io, path::Path};

fn field<'a>(record: &'a str, name: &str) -> io::Result<&'a str> {
    let mut values = record
        .lines()
        .filter_map(|line| line.split_once('='))
        .filter_map(|(key, value)| (key == name).then_some(value));
    let value = values
        .next()
        .ok_or_else(|| io::Error::other(format!("Missing {name}")))?;
    if values.next().is_some() {
        return Err(io::Error::other(format!("Duplicate {name}")));
    }
    Ok(value)
}

fn hex(value: &str) -> io::Result<u64> {
    u64::from_str_radix(
        value
            .strip_prefix("0x")
            .ok_or_else(|| io::Error::other("Expected hex"))?,
        16,
    )
    .map_err(io::Error::other)
}

fn panel_field(capture: &str, renderer: &str) -> io::Result<()> {
    let (anchor, writer) = match renderer {
        "dx11" => (0x4896d32_u64, 0x45e182d),
        "vulkan" => (0x48b1082, 0x45fbb7d),
        _ => return Err(io::Error::other("Unqualified renderer")),
    };
    let lines: Vec<_> = capture.lines().collect();
    let position = |label: &str| -> io::Result<usize> {
        let mut found = lines.iter().enumerate().filter(|(_, line)| **line == label);
        let (index, _) = found
            .next()
            .ok_or_else(|| io::Error::other("Missing field phase"))?;
        if found.next().is_some() {
            return Err(io::Error::other("Duplicate field phase"));
        }
        Ok(index)
    };
    let base = lines
        .iter()
        .find_map(|s| s.strip_prefix("Hardware assisted breakpoint 1 at "))
        .map(hex)
        .transpose()?
        .and_then(|pc| pc.checked_sub(anchor))
        .ok_or_else(|| io::Error::other("Missing action anchor"))?;
    if !lines.iter().any(|line| {
        line.contains("hit Temporary breakpoint 1,")
            && line
                .split_whitespace()
                .any(|word| hex(word).ok() == Some(base + anchor))
    }) {
        return Err(io::Error::other("Action anchor did not execute"));
    }
    let resolution = position("RESOLVED_OBJECT")?;
    let value = |offset: usize, prefix| {
        let value = lines
            .get(resolution + offset)
            .and_then(|s| s.strip_prefix(prefix))
            .ok_or_else(|| io::Error::other("Incomplete target identity"))?;
        hex(value)
    };
    let object = value(1, "$1 = ")?;
    let property = value(2, "$2 = ")?;
    if object == 0 || property == 0 || value(3, "$3 = ")? != property || value(4, "$4 = ")? != 0 {
        return Err(io::Error::other(
            "Action did not resolve the expected dependency property",
        ));
    }
    let mutated = position("MUTATED")?;
    let restored = position("RESTORED")?;
    if resolution + 5 >= mutated || mutated + 2 >= restored {
        return Err(io::Error::other("Invalid field event order"));
    }
    let mut states = Vec::new();
    for index in [resolution + 5, mutated + 1, restored + 1] {
        let (address, raw) = lines
            .get(index)
            .and_then(|line| line.split_once(':'))
            .ok_or_else(|| io::Error::other("Missing field bytes"))?;
        if hex(address)?
            != object
                .checked_add(0x118)
                .ok_or_else(|| io::Error::other("Address overflow"))?
        {
            return Err(io::Error::other("Field object or offset changed"));
        }
        let bytes = raw
            .split_whitespace()
            .map(|word| u8::try_from(hex(word)?).map_err(io::Error::other))
            .collect::<io::Result<Vec<_>>>()?;
        let bytes: [u8; 4] = bytes
            .try_into()
            .map_err(|_| io::Error::other("Expected four field bytes"))?;
        states.push(bytes);
    }
    for index in [mutated, restored] {
        let pc = lines
            .get(index + 2)
            .and_then(|line| line.strip_prefix("=> "))
            .and_then(|s| s.split_whitespace().next())
            .ok_or_else(|| io::Error::other("No writer"))?;
        if hex(pc)?.checked_sub(base) != Some(writer) {
            return Err(io::Error::other("Unexpected property writer"));
        }
    }
    if u32::from_le_bytes(states[0]) ^ u32::from_le_bytes(states[1]) != 1 << 14
        || states[0] != states[2]
    {
        return Err(io::Error::other("Unexpected IsEnabled field cycle"));
    }
    println!(
        "field=UIElement.IsEnabled\nobject={object:#x}\nfield_offset=0x118\nbit=14\nwriter_return_rva={writer:#x}"
    );
    for (phase, bytes) in ["before", "mutated", "restored"].into_iter().zip(states) {
        println!(
            "{phase}={}",
            bytes.iter().map(|n| format!("{n:02x}")).collect::<String>()
        );
    }
    Ok(())
}

fn main() -> io::Result<()> {
    let args: Vec<_> = env::args_os().skip(1).collect();
    let [capture, game, identity] = args.as_slice() else {
        return Err(io::Error::other(
            "Expected GDB_CAPTURE SESSION_GAME LIVE_IDENTITY",
        ));
    };
    if fs::metadata(capture)?.len() > 256 * 1024 {
        return Err(io::Error::other("Oversized capture"));
    }
    let capture = fs::read_to_string(capture)?;
    let game = fs::read_to_string(Path::new(game))?;
    let id = fs::read_to_string(identity)?;
    let pid = field(&game, "game_pid")?;
    let renderer = field(&game, "renderer")?;
    let (digest, anchor, published, cleared) = match renderer {
        "dx11" => (
            "6fa3cd43e1ade63c49d7ab9d82231f6e60ff5fc906db62c1be76cd926f37af00",
            0x20c27bdu64,
            0x20c282c,
            0x20c2f8a,
        ),
        "vulkan" => (
            "e37dacd2fe5e9b781e44de7220266b9228f23f52c20f73099e9facb2e62ecda0",
            0x20c35dd,
            0x20c364c,
            0x20c3daa,
        ),
        _ => return Err(io::Error::other("Unqualified renderer")),
    };
    let creation: u64 = field(&id, "process_creation_filetime")?
        .parse()
        .map_err(io::Error::other)?;
    let start: u64 = field(&game, "started_unix_ns")?
        .parse()
        .map_err(io::Error::other)?;
    let created_unix_ns = creation
        .checked_sub(116_444_736_000_000_000)
        .and_then(|n| n.checked_mul(100));
    let identity_valid = match field(&id, "schema")? {
        "gatekit-loader-identity-v1" => {
            field(&id, "session")? == field(&game, "session")?
                && field(&id, "executable_sha256")? == digest
                && field(&id, "entrypoint_rva_matches")? == "true"
        }
        "gatekit-vulkan-canary-v3" => {
            renderer == "vulkan"
                && field(&id, "ready")? == "true"
                && field(&id, "phase")? == "vkCreateInstance.success"
        }
        _ => false,
    };
    if !identity_valid
        || !created_unix_ns
            .and_then(|n| n.checked_sub(start))
            .is_some_and(|n| n < 60_000_000_000)
        || field(&id, "pid")? != pid
        || field(&game, "executable_sha256")? != digest
        || !capture
            .lines()
            .any(|line| line == format!("[Inferior 1 (process {pid}) detached]"))
    {
        return Err(io::Error::other("Capture identity mismatch"));
    }
    if capture.lines().any(|line| line == "RESOLVED_OBJECT") {
        println!(
            "renderer={renderer}\npid={pid}\nsession={}\ncreation={creation}\nimage={digest}",
            field(&game, "session")?
        );
        return panel_field(&capture, renderer);
    }
    let anchor_pc = capture
        .lines()
        .find_map(|line| line.strip_prefix("Hardware assisted breakpoint 1 at "))
        .ok_or_else(|| io::Error::other("Missing anchor"))?;
    let base = hex(anchor_pc.trim())?
        .checked_sub(anchor)
        .ok_or_else(|| io::Error::other("Anchor underflow"))?;
    if !capture.lines().any(|line| {
        line.contains("hit Temporary breakpoint 1,")
            && line
                .split_whitespace()
                .any(|word| hex(word).ok() == Some(base + anchor))
    }) {
        return Err(io::Error::other(
            "No execution observation at the publication anchor",
        ));
    }
    let lines: Vec<_> = capture.lines().collect();
    let mut slot = None;
    let mut states = Vec::new();
    let mut last = 0;
    for label in ["BASELINE", "CHANGE_ONE", "CHANGE_TWO"] {
        let indices: Vec<_> = lines
            .iter()
            .enumerate()
            .filter_map(|(i, s)| (*s == label).then_some(i))
            .collect();
        let [i] = indices.as_slice() else {
            return Err(io::Error::other("Missing or duplicate phase"));
        };
        if *i <= last {
            return Err(io::Error::other("Out-of-order phase"));
        }
        last = *i;
        let (address, data) = lines
            .get(i + 1)
            .and_then(|s| s.split_once(':'))
            .ok_or_else(|| io::Error::other("Missing byte sample"))?;
        let address = hex(address)?;
        if slot.replace(address).is_some_and(|old| old != address) {
            return Err(io::Error::other("Object slot changed"));
        }
        let bytes: Vec<_> = data
            .split_whitespace()
            .map(|s| u8::try_from(hex(s)?).map_err(io::Error::other))
            .collect::<io::Result<_>>()?;
        let bytes: [u8; 8] = bytes
            .try_into()
            .map_err(|_| io::Error::other("Expected an eight-byte owner slot"))?;
        if label != "BASELINE" {
            let pc = lines
                .get(i + 2)
                .and_then(|line| line.strip_prefix("=> "))
                .and_then(|s| s.split_whitespace().next())
                .ok_or_else(|| io::Error::other("Missing writer PC"))?;
            if hex(pc)?.checked_sub(base)
                != Some(if label == "CHANGE_ONE" {
                    published
                } else {
                    cleared
                })
            {
                return Err(io::Error::other("Unexpected writer"));
            }
        }
        states.push(bytes);
    }
    if states[0] != [0; 8] || states[1] == [0; 8] || states[2] != states[0] {
        return Err(io::Error::other("Missing publication or restoration"));
    }
    println!(
        "renderer={renderer}\npid={pid}\nsession={}\ncreation={}\nimage={digest}\nfield=canvas-owner+0x60\nowner_slot={:#x}",
        field(&game, "session")?,
        field(&id, "process_creation_filetime")?,
        slot.unwrap()
    );
    for (name, bytes) in ["before", "published", "restored"].into_iter().zip(states) {
        println!(
            "{name}={}",
            bytes.iter().map(|n| format!("{n:02x}")).collect::<String>()
        );
    }
    Ok(())
}
