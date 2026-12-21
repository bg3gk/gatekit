use gatekit_host::{FixtureVisibility, Host, Visibility};
use std::{
    env,
    error::Error,
    ffi::OsString,
    io::{self, BufRead, Write},
    path::PathBuf,
};
#[path = "gatekit-inspect/preferences.rs"]
mod preferences;
use preferences::{Preferences, Scope};

#[path = "../../../../examples/parade-gear/lib.rs"]
mod parade_gear;
#[path = "../../../../examples/quiet-helm/lib.rs"]
mod quiet_helm;

const QUIET: &str = include_str!("../../../../examples/quiet-helm/lib.rs");
const PARADE: &str = include_str!("../../../../examples/parade-gear/lib.rs");

const USAGE: &str = "Offline helmet visibility fixture
Usage: gatekit-inspect <fixture-directory> [COMMAND ...]
       gatekit-inspect --help
Without commands the inspector reads interactive input.
Commands: agree, quiet, parade, release, equal, opposed, game-hidden, game-visible, quit";

enum Command {
    Rule(&'static str),
    Opposed(bool),
    Write(bool),
    Quit,
}

fn command(text: &str) -> Result<Command, String> {
    match text.trim() {
        "agree" => Ok(Command::Rule("agree")),
        "quiet" => Ok(Command::Rule("quiet")),
        "parade" => Ok(Command::Rule("parade")),
        "release" => Ok(Command::Rule("release")),
        "equal" => Ok(Command::Opposed(false)),
        "opposed" => Ok(Command::Opposed(true)),
        "game-hidden" => Ok(Command::Write(false)),
        "game-visible" => Ok(Command::Write(true)),
        "quit" => Ok(Command::Quit),
        _ => Err(format!("Unknown command {text}")),
    }
}

struct Packages {
    quiet: u64,
    parade: u64,
    opposed: bool,
}

fn preview(rule: &str, opposed: bool) -> &'static str {
    match (rule, opposed) {
        ("release", _) => "Release withdraws both packages' helmet claims.",
        ("quiet", false) => {
            "Both request hidden now. If they disagree, Parade Gear loses its requested effect."
        }
        ("parade", false) => {
            "Both request hidden now. If they disagree, Quiet Helm loses its requested effect."
        }
        (_, false) => "Both packages request hidden. Neither loses this effect.",
        ("quiet", true) => "Quiet Helm wins. Parade Gear loses its request to show the helmet.",
        ("parade", true) => "Parade Gear wins. Quiet Helm loses its request to hide the helmet.",
        _ => "The requests conflict. Agreement awards neither package control.",
    }
}

fn apply(
    host: &mut Host,
    fixture: &mut FixtureVisibility,
    active: &mut Option<Packages>,
    rule: &str,
    parade: bool,
) -> Result<(), String> {
    if rule == "release" {
        if let Some(packages) = active.take() {
            host.unload("Quiet Helm", packages.quiet);
            host.unload("Parade Gear", packages.parade);
        }
    } else if let Some(packages) = active {
        if packages.opposed != parade {
            packages.parade = host.load("Parade Gear", parade_gear::visible(parade))?;
            packages.opposed = parade;
        }
    } else {
        *active = Some(Packages {
            quiet: host.load("Quiet Helm", quiet_helm::visible())?,
            parade: host.load("Parade Gear", parade_gear::visible(parade))?,
            opposed: parade,
        });
    }
    let preference = match rule {
        "quiet" => Some("Quiet Helm"),
        "parade" => Some("Parade Gear"),
        "agree" | "release" => None,
        _ => return Err("Unsupported saved preference".into()),
    };
    println!("{}", host.reconcile(fixture, preference).explain());
    Ok(())
}

fn main() -> Result<(), Box<dyn Error>> {
    run(env::args_os().skip(1))
}

fn run(mut args: impl Iterator<Item = OsString>) -> Result<(), Box<dyn Error>> {
    let first = args.next().ok_or(USAGE)?;
    if matches!(first.to_str(), Some("--help" | "-h" | "/?")) {
        println!("{USAGE}");
        return Ok(());
    }
    if first.is_empty() || matches!(first.as_encoded_bytes().first(), Some(b'-' | b'/')) {
        return Err(format!("Expected a fixture directory, got {first:?}\n{USAGE}").into());
    }
    let profile = PathBuf::from(first);
    // Validate every command before SQLite can create or update the fixture.
    let commands = args
        .map(|s| command(s.to_str().ok_or("Invalid command encoding")?))
        .collect::<Result<Vec<_>, _>>()?;
    let db = Preferences::open(&profile)?;
    let scope = Scope::helmet();
    let saved = db.get(&scope)?;
    if saved.is_none() {
        println!("Agreement is the default for this package set and policy. Review any override.");
    }
    let mut rule = saved.unwrap_or_else(|| "agree".to_owned());
    let mut host = Host::new("fixture.helmet.visibility".into());
    let mut fixture = FixtureVisibility::new(true);
    let mut parade = true;
    let mut active = None;

    println!(
        "Offline helmet fixture. Preferences are stored in {}.",
        profile
            .join("GateKit-inspector-fixture")
            .join(preferences::FILE_NAME)
            .display()
    );
    println!(
        "Capability {} on {}. Policy version {}.",
        scope.capability, scope.target, scope.policy_version
    );
    println!(
        "Quiet Helm {} SHA-256 {}\nParade Gear {} SHA-256 {}",
        scope.quiet_id, scope.quiet_digest, scope.parade_id, scope.parade_digest
    );
    println!(
        "Choose agree, quiet, parade or release. Use equal or opposed to change the proposals. Use game-hidden or game-visible for a separate writer. Type quit to exit."
    );
    println!("Active rule: {rule}. {}", preview(&rule, parade));
    apply(&mut host, &mut fixture, &mut active, &rule, parade)?;
    let interactive = commands.is_empty();
    let mut batch = commands.into_iter();
    let mut input = io::stdin().lock().lines();
    loop {
        let action = if interactive {
            print!("gatekit> ");
            io::stdout().flush()?;
            let Some(text) = input.next().transpose()? else {
                break;
            };
            match command(&text) {
                Ok(action) => action,
                Err(error) => {
                    println!("{error}\n{USAGE}");
                    continue;
                }
            }
        } else if let Some(action) = batch.next() {
            action
        } else {
            break;
        };
        match action {
            Command::Quit => break,
            Command::Rule(choice) => {
                println!("Choice preview: {}", preview(choice, parade));
                db.save(&scope, choice)?;
                rule = choice.into();
                println!("Saved rule: {rule}");
            }
            Command::Opposed(value) => parade = value,
            Command::Write(visible) => {
                let observation = fixture.compare_write(fixture.sample(), visible)?;
                println!(
                    "Independent fixture write: visible={} at revision {}.",
                    observation.visible, observation.revision
                );
                continue;
            }
        }
        apply(&mut host, &mut fixture, &mut active, &rule, parade)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        fs,
        os::windows::fs::OpenOptionsExt,
        path::Path,
        time::{SystemTime, UNIX_EPOCH},
    };

    pub(super) fn profile() -> PathBuf {
        use std::sync::atomic::{AtomicU64, Ordering};
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let serial = NEXT.fetch_add(1, Ordering::Relaxed);
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        env::current_exe().unwrap().parent().unwrap().join(format!(
            "inspector-scope-{}-{stamp}-{serial}",
            std::process::id()
        ))
    }

    // The tests own a newly created directory. Retire only the exact fixtures
    // they created after SQLite and any child process have closed all handles.
    pub(super) fn retire(path: &Path) {
        use windows_sys::Win32::Storage::FileSystem::{
            DELETE, FILE_FLAG_OPEN_REPARSE_POINT, FILE_GENERIC_READ,
        };
        let file = fs::File::options()
            .access_mode(FILE_GENERIC_READ | DELETE)
            .share_mode(0)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
            .open(path)
            .unwrap();
        gatekit_game::validate_private_handle(&file, path).unwrap();
        gatekit_game::profiles::remove_artifact(file).unwrap();
    }

    pub(super) fn finish(profile: &Path) {
        let directory = profile.join("GateKit-inspector-fixture");
        retire(&directory.join(preferences::FILE_NAME));
        fs::remove_dir(directory).unwrap();
        fs::remove_dir(profile).unwrap();
    }

    #[test]
    fn parse_help_and_reject_invalid_batches_before_opening_preferences() {
        let directory = profile();
        for help in ["-h", "--help", "/?"] {
            assert!(run([help.into()].into_iter()).is_ok());
        }
        for flag in ["--bad-flag", "-x", "/bad-flag", ""] {
            assert!(run([flag.into()].into_iter()).is_err());
        }
        for unknown in ["--bad-flag", "unknown", ""] {
            let args = [
                directory.clone().into_os_string(),
                "quiet".into(),
                unknown.into(),
            ];
            assert!(run(args.into_iter()).is_err());
            assert!(!directory.try_exists().unwrap());
        }
    }

    #[test]
    fn preference_reopens_only_for_reviewed_scope_and_leaves_old_file_intact() {
        let path = profile();
        fs::create_dir(&path).unwrap();
        let historical = path.join("gatekit-inspector.sqlite");
        fs::write(&historical, b"historical evidence").unwrap();
        let mut scope = Scope::helmet();
        let db = Preferences::open(&path).unwrap();
        assert!(db.get(&scope).unwrap().is_none());
        db.save(&scope, "quiet").unwrap();
        drop(db);
        let db = Preferences::open(&path).unwrap();
        assert_eq!(db.get(&scope).unwrap().as_deref(), Some("quiet"));
        scope.quiet_id = "independent.publisher.quiet";
        assert!(db.get(&scope).unwrap().is_none());
        scope = Scope::helmet();
        scope.parade_digest = "0".repeat(64);
        assert!(db.get(&scope).unwrap().is_none());
        db.save(&scope, "parade").unwrap();
        scope = Scope::helmet();
        scope.policy_version += 1;
        assert!(db.get(&scope).unwrap().is_none());
        scope = Scope::helmet();
        scope.target = "fixture.second-player.helmet";
        assert!(db.get(&scope).unwrap().is_none());
        scope = Scope::helmet();
        scope.capability = "other.visibility";
        assert!(db.get(&scope).unwrap().is_none());
        assert_eq!(db.get(&Scope::helmet()).unwrap().as_deref(), Some("quiet"));
        assert_eq!(fs::read(&historical).unwrap(), b"historical evidence");
        drop(db);
        retire(&historical);
        finish(&path);
    }

    #[test]
    fn choosing_a_winner_explains_the_loser_and_release_preserves_external_write() {
        assert!(preview("quiet", true).contains("Parade Gear loses its request to show"));
        assert!(preview("parade", true).contains("Quiet Helm loses its request to hide"));
        let mut host = Host::new("fixture.helmet.visibility".into());
        let mut fixture = FixtureVisibility::new(true);
        let mut active = None;
        apply(&mut host, &mut fixture, &mut active, "quiet", true).unwrap();
        assert!(!fixture.sample().visible);
        let intervention = fixture.compare_write(fixture.sample(), false).unwrap();
        apply(&mut host, &mut fixture, &mut active, "release", true).unwrap();
        assert_eq!(fixture.sample(), intervention);
    }
}
