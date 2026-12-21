use super::{Result, modules::one};
use gatekit_live_provider::review::{Reviews, SESSION};
use gatekit_live_provider::{decoder::digest, frame_files::private, recording::verify_generation};
use roxmltree::Document;
use std::{collections::BTreeSet, fs, path::Path};

const NS: u128 = 1_000_000_000;
const SCOPE: &str =
    "Game-written save time correlated with one recorded private-profile process lifetime";

pub(super) use gatekit_live_provider::recording::{field, session_file};

fn interval(start: u128, end: u128, second: u64) -> (bool, bool) {
    let lo = u128::from(second) * NS;
    let hi = lo + NS - 1;
    (start <= lo && hi <= end, start <= hi && lo <= end)
}

pub(super) struct Join {
    session: String,
    pub(super) pid: u32,
    pub(super) time: u64,
    pub(super) start: u128,
    pub(super) end: u128,
    hashes: [String; 3],
}

pub(super) fn join(
    profile: &Path,
    wanted: &str,
    renderer: &str,
    build: &str,
    xml: &str,
) -> Result<Join> {
    if !wanted.starts_with("gatekit-run-")
        || !wanted
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-')
    {
        return Err("Expected a private session identifier".into());
    }
    let doc = Document::parse(xml)?;
    let region = one(doc.root_element(), "region", Some("MetaData"))?;
    let root = one(region, "node", Some("MetaData"))?;
    let meta = one(one(root, "children", None)?, "node", Some("MetaData"))?;
    let stamp = one(meta, "attribute", Some("SaveTime"))?;
    if stamp.attribute("type") != Some("uint64") {
        return Err("Unknown SaveTime representation".into());
    }
    let time = stamp
        .attribute("value")
        .ok_or("Missing save time")?
        .parse::<u64>()?;
    let directory = private(profile, "Sessions")?;
    let mut ids = BTreeSet::new();
    for entry in fs::read_dir(&directory)? {
        let path = entry?.path();
        if !matches!(
            path.extension().and_then(|e| e.to_str()),
            Some("start" | "game" | "exit")
        ) {
            continue;
        }
        let session = path
            .file_stem()
            .and_then(|s| s.to_str())
            .ok_or("Invalid start filename")?;
        ids.insert(session.to_owned());
    }
    let mut matched = None;
    for id in ids {
        let session = id.as_str();
        let start = session_file(profile, session, "start")?;
        let lower: u128 = field(&start, "started_unix_ns")?.parse()?;
        if session != wanted && lower > (u128::from(time) + 1) * NS - 1 {
            continue;
        }
        let exit = directory.join(format!("{session}.exit"));
        let end_record = if exit.try_exists()? {
            Some(session_file(profile, session, "exit")?)
        } else {
            None
        };
        let upper = match &end_record {
            Some(e) => {
                for key in [
                    "renderer",
                    "executable_sha256",
                    "launcher_pid",
                    "started_unix_ns",
                ] {
                    if field(&start, key)? != field(e, key)? {
                        return Err(format!(
                            "Session {key} differs between start and exit records"
                        )
                        .into());
                    }
                }
                field(e, "ended_unix_ns")?.parse()?
            }
            None => u128::MAX,
        };
        if upper < lower {
            return Err("Reversed private process interval".into());
        }
        let (inside, overlaps) = interval(lower, upper, time);
        if session != wanted {
            if overlaps {
                return Err("Another private session can account for this save time".into());
            }
            continue;
        }
        let end_record = end_record.ok_or("Origin session has no completed exit record")?;
        if !inside {
            return Err("Save-time second is outside or crosses a session boundary".into());
        }
        let game = session_file(profile, session, "game")?;
        let pid: u32 = field(&game, "game_pid")?.parse()?;
        if pid == 0
            || field(&end_record, "game_pid")? != pid.to_string()
            || field(&game, "renderer")? != renderer
            || field(&game, "executable_sha256")? != build
        {
            return Err("Renderer, executable or game PID differs from the private session".into());
        }
        let created = verify_generation(profile, &start, &game, &end_record)?;
        if created > u128::from(time) * NS {
            return Err("Save-time second crosses process creation".into());
        }
        matched = Some(Join {
            session: session.into(),
            pid,
            time,
            start: lower,
            end: upper,
            hashes: [
                digest(start.as_bytes())?,
                digest(game.as_bytes())?,
                digest(end_record.as_bytes())?,
            ],
        });
    }
    matched.ok_or_else(|| "No matching private session".into())
}

impl Join {
    pub(super) fn report(
        &self,
        db: Option<&Reviews>,
        renderer: &str,
        build: &str,
        module_trace: &str,
        archive: &str,
    ) -> Result<()> {
        let body = format!(
            "{SCOPE}\nSession {}\nPID {}\nRenderer {}\nBuild {}\nArchive {archive}\nModule receipt {module_trace}\nSaveTime {}\nProcess interval {}..{} ns UTC\nStart/game/exit SHA-256 {} {} {}\nScope: recorded sessions in this profile. Timing cannot authenticate external copies or unrecorded writers.",
            self.session,
            self.pid,
            renderer,
            build,
            self.time,
            self.start,
            self.end,
            self.hashes[0],
            self.hashes[1],
            self.hashes[2]
        );
        let hash = digest(body.as_bytes())?;
        let trace = format!("save-session-v1-{hash}");
        if let Some(db) = db
            && db.recorded(SESSION, &trace)?
        {
            if db.session_receipt(renderer, build, &trace)? != Some(body.as_str()) {
                return Err("Conflicting or withdrawn save-session receipt".into());
            }
            println!("Recorded session correlation {trace}");
        }
        println!("Computed session correlation {trace}\n{body}");
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn subsecond_overlap_is_ambiguous_unless_entire_second_fits() {
        assert_eq!(interval(100, 2 * NS, 1), (true, true));
        assert_eq!(interval(NS + 1, 2 * NS, 1), (false, true));
        assert_eq!(interval(0, NS, 1), (false, true));
        assert_eq!(interval(2 * NS, 3 * NS, 1), (false, false));
    }

    #[test]
    fn overlapping_or_inconsistent_process_records_cannot_attribute_a_save() -> Result<()> {
        let root = std::env::current_exe()?.with_file_name(format!(
            "session-join-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)?
                .as_nanos()
        ));
        fs::create_dir(&root)?;
        let root = root.canonicalize()?;
        let sessions = root.join("Sessions");
        fs::create_dir(&sessions)?;
        let xml = r#"<save><region id="MetaData"><node id="MetaData"><children><node id="MetaData"><attribute id="SaveTime" type="uint64" value="2"/></node></children></node></region></save>"#;
        let id = "gatekit-run-1000000000-7";
        fs::write(root.join("workspace.id"), b"fixture")?;
        fs::write(root.join("shared-install.txt"), b"fixture")?;
        let sha = digest(b"fixture".as_slice())?;
        let common = format!(
            "schema=gatekit.session\nsession={id}\nrenderer=dx11\nexecutable_sha256=test\nlauncher_pid=7\nlauncher_creation_filetime=116444736000000001\nstarted_unix_ns=1000000000\nworkspace_sha256={sha}\ninstallation_sha256={sha}\nimage_identity=file\n"
        );
        let start = format!("{common}record_complete=true\n");
        let game = format!(
            "{common}game_pid=10\nprocess_creation_filetime=116444736011000000\nrecord_complete=true\n"
        );
        let exit = format!(
            "{common}game_pid=10\nprocess_creation_filetime=116444736011000000\nended_unix_ns=4000000000\nrecord_complete=true\n"
        );
        fs::write(sessions.join(format!("{id}.start")), &start)?;
        fs::write(sessions.join(format!("{id}.game")), &game)?;
        fs::write(sessions.join(format!("{id}.exit")), &exit)?;
        assert_eq!(join(&root, id, "dx11", "test", xml)?.pid, 10);
        assert!(join(&root, id, "vulkan", "test", xml).is_err());
        let other = "gatekit-run-1000000000-9";
        let other_path = sessions.join(format!("{other}.start"));
        fs::write(&other_path, start.replace(id, other))?;
        assert!(join(&root, id, "dx11", "test", xml).is_err());
        fs::remove_file(other_path)?;
        fs::write(
            sessions.join(format!("{id}.exit")),
            exit.replace("game_pid=10", "game_pid=11"),
        )?;
        assert!(join(&root, id, "dx11", "test", xml).is_err());
        for ext in ["start", "game", "exit"] {
            fs::remove_file(sessions.join(format!("{id}.{ext}")))?;
        }
        fs::remove_dir(sessions)?;
        fs::remove_file(root.join("workspace.id"))?;
        fs::remove_file(root.join("shared-install.txt"))?;
        fs::remove_dir(root)?;
        Ok(())
    }
}
