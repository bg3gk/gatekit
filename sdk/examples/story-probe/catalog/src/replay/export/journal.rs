//! Recover a complete launch from the Host's bounded two-file log.
//! Never write to the selected projection or hold a file across rotation.
use serde_json::Value;
use std::{
    fs::File,
    io::{self, Read},
    os::windows::fs::OpenOptionsExt,
    path::Path,
};

fn require(valid: bool, message: &str) -> io::Result<()> {
    if valid {
        Ok(())
    } else {
        Err(io::Error::other(message))
    }
}

const LIMIT: usize = 1 << 20;

fn load(path: &Path) -> io::Result<String> {
    let mut s = String::new();
    // FILE_FLAG_OPEN_REPARSE_POINT prevents following a swapped final link.
    let file = File::options()
        .read(true)
        .custom_flags(0x0020_0000)
        .open(path)?;
    gatekit_game::validate_private_handle(&file, path)?;
    file.take((LIMIT + 8192 + 2) as u64)
        .read_to_string(&mut s)?;
    require(
        s.len() <= LIMIT + 8192 && (s.is_empty() || s.ends_with('\n')),
        "Partial or oversized Host log",
    )?;
    Ok(s)
}

fn collect(previous: &str, current: &str, want: &Value) -> io::Result<String> {
    let token = &want["session"];
    let mut out = String::new();
    let mut n = 0usize;
    let mut stopped = false;
    for line in previous.lines().chain(current.lines()) {
        let row = serde_json::from_str::<Value>(line.trim_start_matches('\u{feff}'));
        if out.is_empty() || stopped {
            let Ok(row) = row else { continue };
            if row["armed"]["session"] != *token {
                require(
                    row["session"] != *token && row["stopped"] != *token,
                    "Missing start or data after stop",
                )?;
                continue;
            }
            require(
                !stopped && row["armed"] == *want,
                "Wrong or duplicate launch identity",
            )?;
        } else {
            let row = row?;
            if row["stopped"] == *token {
                stopped = true;
            } else {
                n += 1;
                require(
                    row["session"] == *token && row["seq"] == n,
                    "Gap, duplicate or foreign story record",
                )?;
            }
        }
        require(out.len() + line.len() < LIMIT, "Oversized export")?;
        out.push_str(line.trim_start_matches('\u{feff}'));
        out.push('\n');
    }
    require(!out.is_empty(), "No matching launch in either Host log")?;
    Ok(out)
}

pub(crate) fn read(dir: &Path, want: &Value) -> io::Result<String> {
    let _hold = gatekit_game::player::hold_route(dir)?;
    let older = dir.join("plugin.previous.log");
    let current = dir.join("plugin.log");
    let previous = match load(&older) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => String::new(),
        other => other?,
    };
    let active = load(&current)?;
    collect(&previous, &active, want)
}

#[cfg(test)]
use serde_json::json;

#[test]
fn one_stamp_followed_by_consecutive_rows_across_rotation() {
    let stamp = json!({"session":"t","pid":3,"born":4});
    let start = json!({"armed":stamp}).to_string();
    let first = json!({"session":"t","seq":1}).to_string();
    let next = json!({"session":"t","seq":2}).to_string();
    let end = json!({"stopped":"t"}).to_string();
    let prior = format!("another launch\n{start}\n{first}\n");
    let rest = format!("{next}\n{end}\n");
    let together = format!("{start}\n{first}\n{rest}");
    assert_eq!(collect(&prior, &rest, &stamp).unwrap(), together);
    assert_eq!(collect("", &together, &stamp).unwrap(), together);
    for corrupt in [&first, &start, "bad", r#"{"session":"z","seq":2}"#] {
        assert!(collect(&prior, corrupt, &stamp).is_err());
    }
    assert!(collect("", &rest, &stamp).is_err());
    assert!(collect(&together, &start, &stamp).is_err());
    assert!(collect(&prior, &rest, &json!({"session":"t","pid":3,"born":5})).is_err());
}
