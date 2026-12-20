//! Locate a Noesis binding in a retail PAK without materializing the game UI.
use clap::Parser;
use gatekit_game::content::Archive;
use serde_json::json;
use std::{io, path::PathBuf};

#[derive(Parser)]
struct Options {
    /// Game.pak or another Larian archive with XAML resources.
    archive: PathBuf,
    /// Case-sensitive text in a binding, converter definition or resource key.
    #[arg(default_value = "ParameterizedTranslatedStringConverter")]
    needle: String,
    /// Inspect only members containing this path fragment.
    #[arg(long, default_value = "")]
    member: String,
    /// Include this many lines before and after a match.
    #[arg(long, default_value_t = 0, value_parser = clap::value_parser!(u32).range(0..=16))]
    context: u32,
    #[arg(long, default_value_t = 64, value_parser = clap::value_parser!(u32).range(1..=1024))]
    limit: u32,
}

fn main() -> io::Result<()> {
    let args = Options::parse();
    if args.needle.trim().is_empty() {
        return Err(io::Error::other("Expected a non-empty XAML search string"));
    }
    let mut archive = Archive::open(&args.archive)?;
    let mut names: Vec<_> = archive
        .names()
        .filter(|s| s.ends_with(".xaml") && s.contains(&args.member))
        .map(str::to_owned)
        .collect();
    names.sort_unstable();
    let mut remaining = args.limit;
    let mut budget = 256usize << 20;
    for path in names {
        let bytes = archive.read_bounded(&path, budget.min(8 << 20))?;
        budget -= bytes.len();
        let text = std::str::from_utf8(&bytes).map_err(io::Error::other)?;
        if !text.contains(&args.needle) {
            continue;
        }
        let lines: Vec<_> = text.lines().collect();
        let radius = args.context as usize;
        for (index, line) in lines.iter().enumerate() {
            if !line.contains(&args.needle) {
                continue;
            }
            let start = index.saturating_sub(radius);
            let end = lines.len().min(index + radius + 1);
            let excerpt: Vec<_> = lines[start..end]
                .iter()
                .map(|s| s.trim().chars().take(1024).collect::<String>())
                .collect();
            println!(
                "{}",
                json!({"file":path,"line":index+1,"start":start+1,"excerpt":excerpt})
            );
            remaining -= 1;
            if remaining == 0 {
                return Ok(());
            }
        }
    }
    Ok(())
}
