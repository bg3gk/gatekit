//! Compare completed renderer generations without opening a process by PID.
use crate::review::frame::Frame;
use crate::{
    decoder::{digest, locked},
    frame_files::{private, text},
};
use std::{
    error::Error,
    path::{Path, PathBuf},
};

type Result<T> = std::result::Result<T, Box<dyn Error>>;
const COMPLETE: &str = "record_complete=true\n";

pub fn view(profile: &Path) -> Result<PathBuf> {
    let root = gatekit_game::profile::resolve(profile)?;
    if root.join("AC").try_exists()? {
        Ok(gatekit_game::profiles::view(&root)?)
    } else {
        Ok(root)
    }
}

pub fn field<'a>(record: &'a str, name: &str) -> Result<&'a str> {
    let mut values = record
        .lines()
        .filter_map(|line| line.split_once('='))
        .filter_map(|(key, value)| (key == name).then_some(value));
    let first = values
        .next()
        .ok_or_else(|| format!("Missing session field {name}"))?;
    if first.is_empty() || values.next().is_some() {
        return Err(format!("Ambiguous session field {name}").into());
    }
    Ok(first)
}

pub fn session_file(profile: &Path, id: &str, extension: &str) -> Result<String> {
    if !id.starts_with("gatekit-run-")
        || id.len() > 96
        || !id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
        || !matches!(extension, "game" | "start" | "exit")
    {
        return Err("Invalid private session record".into());
    }
    let path = private(profile, &format!("Sessions/{id}.{extension}"))?;
    let record = text(&path, 32 * 1024)?;
    if !record.ends_with(COMPLETE)
        || field(&record, "record_complete")? != "true"
        || field(&record, "schema")? != "gatekit.session"
        || field(&record, "session")? != id
    {
        return Err("Incomplete or mismatched private session record".into());
    }
    Ok(record)
}

fn unix_ns(filetime: &str) -> Result<u128> {
    let ticks = filetime
        .parse::<u64>()?
        .checked_sub(116_444_736_000_000_000)
        .ok_or("Process creation predates Unix epoch")?;
    Ok(u128::from(ticks) * 100)
}

/// Session records append process facts to the exact launch context.
/// A second process with the same PID must not inherit the first one's captures.
pub fn verify_generation(root: &Path, start: &str, game: &str, exit: &str) -> Result<u128> {
    let created = check_generation(start, game, exit)?;
    for (label, file) in [
        ("workspace_sha256", "workspace.id"),
        ("installation_sha256", "shared-install.txt"),
    ] {
        if field(game, label)? != digest(locked(&private(root, file)?)?)? {
            return Err(format!("Recorded {label} differs from this profile").into());
        }
    }
    Ok(created)
}

fn check_generation(start: &str, game: &str, exit: &str) -> Result<u128> {
    for (earlier, later) in [(start, game), (game, exit)] {
        if !later.starts_with(
            earlier
                .strip_suffix(COMPLETE)
                .ok_or("Incomplete process context")?,
        ) {
            return Err("Session files have different process generations".into());
        }
    }
    let launched = field(game, "started_unix_ns")?.parse::<u128>()?;
    let launcher = field(game, "launcher_pid")?.parse::<u32>()?;
    let created = unix_ns(field(game, "process_creation_filetime")?)?;
    let ended = field(exit, "ended_unix_ns")?.parse::<u128>()?;
    if launcher == 0
        || field(game, "game_pid")?.parse::<u32>()? == 0
        || field(game, "session")? != format!("gatekit-run-{launched}-{launcher}")
        || unix_ns(field(game, "launcher_creation_filetime")?)? > launched
        || !(launched..=ended).contains(&created)
    {
        return Err("Process timestamps or launcher do not match the selected generation".into());
    }
    for key in [
        "session",
        "launcher_pid",
        "launcher_creation_filetime",
        "started_unix_ns",
        "renderer",
        "executable_sha256",
        "workspace_sha256",
        "installation_sha256",
        "image_identity",
        "game_pid",
        "process_creation_filetime",
    ] {
        if field(game, key)? != field(exit, key)? {
            return Err(format!("Mismatched {key} in session exit").into());
        }
    }
    Ok(created)
}

pub fn game_record(root: &Path, id: &str, time: u128) -> Result<String> {
    let start = session_file(root, id, "start")?;
    let game = session_file(root, id, "game")?;
    let exit = session_file(root, id, "exit")?;
    let created = verify_generation(root, &start, &game, &exit)?;
    if !(created..=field(&exit, "ended_unix_ns")?.parse::<u128>()?).contains(&time) {
        return Err("Observation outside the selected renderer lifetime".into());
    }
    Ok(game)
}

pub fn frame_session(root: &Path, frame: &Frame) -> Result<String> {
    let record = game_record(root, &frame.session, frame.timestamp)?;
    if field(&record, "renderer")? != frame.renderer
        || field(&record, "executable_sha256")? != frame.build
        || field(&record, "game_pid")?.parse::<u32>()? != frame.pid
    {
        return Err("Capture belongs to another game process".into());
    }
    Ok(record)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn same_pid_cannot_stand_in_for_another_generation() -> Result<()> {
        let stamp = 1_800_000_000_000_000_000u128;
        let created = 134444736000000001u64;
        let base = format!(
            "schema=gatekit.session\nsession=gatekit-run-{stamp}-5\nrenderer=dx11\nexecutable_sha256=fixture\nlauncher_pid=5\nlauncher_creation_filetime={}\nstarted_unix_ns={stamp}\nworkspace_sha256=workspace\ninstallation_sha256=installation\nimage_identity=file\n",
            created - 2
        );
        let start = format!("{base}{COMPLETE}");
        let game = format!("{base}game_pid=7\nprocess_creation_filetime={created}\n{COMPLETE}");
        let exit = game.replace(
            COMPLETE,
            &format!("ended_unix_ns={}\n{COMPLETE}", stamp + 1000),
        );
        assert_eq!(check_generation(&start, &game, &exit)?, stamp + 100);
        for other in [
            exit.replace(&created.to_string(), &(created + 1).to_string()),
            exit.replace("workspace_sha256=workspace", "workspace_sha256=other"),
            exit.replace("game_pid=7", "game_pid=8"),
            exit.replace("image_identity=file", "image_identity=other"),
            exit.replace("dx11", "vulkan"),
            exit.replace("game_pid=7", "game_pid=7\ngame_pid=7"),
            exit.replace(&(stamp + 1000).to_string(), &(stamp + 99).to_string()),
        ] {
            assert!(check_generation(&start, &game, &other).is_err())
        }
        Ok(())
    }
}
