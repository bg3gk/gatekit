//! Read a bounded snapshot of test labels from the live BG3 text pools.
//! Use only on an idle screen after loading has finished.
use clap::Parser;
use gatekit_tadpole::{Result, memory::Process};
use serde_json::json;
use std::{collections::BTreeSet, path::Path};

#[path = "support/fixed_strings.rs"]
mod fixed_strings;
use fixed_strings::{FixedStrings, Roots, wide as qword, word as dword};

// Localization.TranslatedStringRepository on build 27290467. The Russian
// control hb9def755g4caeg430agb710g74914feaffa8 has a distinct text per pair.
const GENDERS: [&str; 3] = ["male", "female", "neutral"];
const PAIRS: usize = GENDERS.len() * GENDERS.len();

#[derive(Parser)]
struct Options {
    pid: u32,
    #[arg(default_value = "GateKitProbe")]
    prefix: String,
    /// Filter by the exact byte length of a test string.
    #[arg(long, default_value_t = 17)]
    length: usize,
    /// Look up this exact translation handle. Repeat for more handles.
    /// Handle queries ignore the text prefix and byte length.
    #[arg(long = "handle", value_name = "HANDLE")]
    handles: Vec<String>,
}

impl Options {
    fn filter(&self) -> Result<BTreeSet<&str>> {
        if self.handles.is_empty()
            && (self.prefix.is_empty() || self.length < self.prefix.len() || self.length > 512)
        {
            return Err("Invalid test string filter".into());
        }
        if self
            .handles
            .iter()
            .any(|s| s.is_empty() || s.len() > 512 || s.contains('\0'))
        {
            return Err("Invalid translation handle".into());
        }
        Ok(self.handles.iter().map(String::as_str).collect())
    }
}

fn main() -> Result<()> {
    let options = Options::parse();
    let handles = options.filter()?;
    let pid = options.pid;
    let process = Process::open(pid, false)?;
    let module = process
        .modules()?
        .into_iter()
        .find(|m| matches!(m.name.as_str(), "bg3_dx11.exe" | "bg3.exe"))
        .ok_or("No BG3 renderer")?;
    gatekit_game::player::verify_renderer(Path::new(&module.path))?;
    let strings = FixedStrings::open(&process, module.base, Roots::for_image(&module.name)?)?;
    // Candlekeep Localization.TranslatedStringRepository, build 27290467.
    let slot = module.base
        + if module.name == "bg3.exe" {
            0x62d5a70
        } else {
            0x604c2c0
        };
    let repository = qword(&process.read(slot, 8)?, 0);
    let header = process.read(repository, 8 + 8 * PAIRS)?;
    let mut pools = Vec::new();
    let mut budget = 16usize << 20;
    for i in 0..PAIRS {
        let address = qword(&header, 8 + 8 * i);
        if address == 0 {
            continue;
        }
        let pool = process.read(address, 80)?;
        let count = dword(&pool, 60) as usize;
        if count == 0 {
            continue;
        }
        if count > 1_000_000
            || count > dword(&pool, 56) as usize
            || count > dword(&pool, 72) as usize
        {
            return Err("Unexpected text pool bounds".into());
        }
        let keys = process.read(qword(&pool, 48), 8 * count)?;
        let views = process.read(qword(&pool, 64), 16 * count)?;
        let matching = if handles.is_empty() {
            None
        } else {
            Some(strings.matching(
                keys.as_chunks::<8>().0.iter().map(|k| dword(k, 0)),
                &handles,
            )?)
        };
        let mut labels = Vec::new();
        for (n, view) in views.as_chunks::<16>().0.iter().enumerate() {
            let index = dword(&keys, 8 * n);
            let length = dword(view, 8) as usize;
            let handle = matching.as_ref().and_then(|names| names.get(&index));
            if matching.is_some() && handle.is_none()
                || matching.is_none() && length != options.length
            {
                continue;
            }
            budget = budget
                .checked_sub(length)
                .ok_or("Text inspection budget exceeded")?;
            let text = if length == 0 {
                Vec::new()
            } else {
                process.read(qword(view, 0), length)?
            };
            if matching.is_none() && !text.starts_with(options.prefix.as_bytes()) {
                continue;
            }
            let handle = match handle {
                Some(name) => name.clone(),
                None => strings.text(index)?,
            };
            let version = u16::from_le_bytes(keys[8 * n + 4..8 * n + 6].try_into()?);
            if process.read(qword(&pool, 48) + (8 * n) as u64, 8)? != keys[8 * n..8 * n + 8]
                || process.read(qword(&pool, 64) + (16 * n) as u64, 16)? != *view
            {
                return Err("Translation changed during inspection".into());
            }
            labels.push(json!({"row":n,"fixed_string":index,"handle":handle,"version":version,"text":String::from_utf8(text)?}));
        }
        if pool != process.read(address, 80)? {
            return Err("Text pool changed during inspection".into());
        }
        pools.push(json!({
            "index":i,
            "speaker":GENDERS[i / GENDERS.len()],
            "listener":GENDERS[i % GENDERS.len()],
            "count":count,
            "labels":labels
        }));
    }
    if header != process.read(repository, header.len())?
        || repository != qword(&process.read(slot, 8)?, 0)
    {
        return Err("Repository changed during inspection".into());
    }
    println!(
        "{}",
        json!({"renderer":module.name,"pid":pid,"pools":pools})
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn repeated_handles_bypass_the_legacy_text_filter() {
        let legacy = Options::parse_from(["translated_strings", "34"]);
        assert_eq!(
            (legacy.prefix.as_str(), legacy.length),
            ("GateKitProbe", 17)
        );
        assert!(legacy.filter().unwrap().is_empty());
        let exact = Options::parse_from([
            "translated_strings",
            "34",
            "unused",
            "--length",
            "1",
            "--handle",
            "first",
            "--handle",
            "second",
            "--handle",
            "first",
        ]);
        assert_eq!(exact.filter().unwrap(), BTreeSet::from(["first", "second"]));
    }
}
