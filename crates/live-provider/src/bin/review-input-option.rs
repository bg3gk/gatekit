//! Compare the observed Input Mode row with a packaged declarative selection.
use gatekit_candlekeep::research::Operation;
use gatekit_live_provider::review::{
    Reviews,
    frame::{
        Frame, INPUT_OPTION, KEYBOARD_SELECTION, KEYBOARD_SUPERSESSION, OPEN_CONTROLLER_OPTIONS,
    },
};
use gatekit_live_provider::{
    decoder::{Decoder, digest, locked},
    frame_files::{lock_frame, text},
};
use std::{
    env,
    error::Error,
    fs,
    path::Path,
    time::{SystemTime, UNIX_EPOCH},
};

#[path = "review-ui-action/evidence.rs"]
mod evidence;
use evidence::{check_order, check_pair, report_binding, verify_frames};
use gatekit_live_provider::recording::{field, frame_session};

type Result<T> = std::result::Result<T, Box<dyn Error>>;
const BOUNDED: &str = "74dd41aa6baea292a50a4b58332d23c2b445e0a7e343c371b9e5e059c008c200";
const KEYBOARD: &str = "27c5901a2d27eeee3cacc472dd53e258d7e374fe60f8a9f6a5ace7cd1549c8df";
const CONTROLLER: &str = "ddb4c1aad892f229f0e5283d75f12c652b2ee5edb84a3dc8c41bae824d03102a";

fn main() -> Result<()> {
    let args: Vec<String> = env::args().skip(1).collect();
    if args.first().is_some_and(|s| s == "controller-route") {
        return controller_route(&args[1..]);
    }
    let [
        profile,
        first,
        second,
        third,
        package,
        trial,
        divine,
        output,
        extra @ ..,
    ] = args.as_slice()
    else {
        return Err("Expected PROFILE FIRST SECOND THIRD PAK VALUE_OR_TRIAL LSLIB_DIR WORK [AFTER_DEADLINE_FRAME]".into());
    };
    let keys = match (trial.as_str(), extra) {
        ("bounded-superseded", [last]) => vec![first, second, third, last],
        ("bounded-return" | "Automatic" | "Controller" | "Keyboard", []) => {
            vec![first, second, third]
        }
        _ => {
            return Err(
                "Expected one late sample only for bounded-superseded, or a known trial".into(),
            );
        }
    };
    let profile = gatekit_live_provider::recording::view(Path::new(profile))?;
    let db = Reviews::open(&profile)?;
    let frames = keys
        .iter()
        .map(|key| db.reviewed_frame(key))
        .collect::<std::result::Result<Vec<_>, _>>()?;
    let _captures = frames
        .iter()
        .map(|frame| lock_frame(&profile, frame))
        .collect::<Result<Vec<_>>>()?;
    let package = fs::canonicalize(package)?;
    let guard = locked(&package)?;
    let package_digest = digest(&guard)?;
    let tick = SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos();
    let work =
        fs::canonicalize(output)?.join(format!("option-review-{}-{tick}", std::process::id()));
    fs::create_dir(&work)?;
    let resource = work.join("OptionTemplates.xaml");
    Decoder::open(Path::new(divine))?.extract(
        &package,
        "Public/Game/GUI/Library/OptionTemplates.xaml",
        &resource,
    )?;
    let declaration = locked(&resource)?;
    let resource_digest = digest(&declaration)?;
    let xml = text(&resource, 1024 * 1024)?;
    let (subject, operation) = check_trial(&frames, trial, &resource_digest, &xml)?;
    verify_frames(&db, &frames)?;
    report_binding(
        &db,
        subject,
        operation,
        &frames[0],
        &package_digest,
        frames
            .iter()
            .map(|f| f.key.as_str())
            .chain([resource_digest.as_str()]),
    )?;
    println!(
        "Trial {trial}\nPAK {package_digest}\nOptionTemplates.xaml {resource_digest}\nOnly the visible row is compared.\nExtraction {}",
        work.display()
    );
    Ok(())
}

fn check_trial(
    frames: &[Frame],
    trial: &str,
    resource: &str,
    xml: &str,
) -> Result<(&'static str, Operation)> {
    match (trial, resource, frames) {
        ("bounded-return", BOUNDED, [ready, owned, returned]) => {
            check_pair(ready, owned)?;
            check_pair(owned, returned)?;
            check_caption(ready, "Automatic", "caption is ready.")?;
            check_caption(owned, "Keyboard", "caption is owned.")?;
            check_caption(returned, "Automatic", "caption is releasing.")?;
            Ok((KEYBOARD_SELECTION, Operation::Action))
        }
        ("bounded-superseded", BOUNDED, [owned, manual, restored, late]) => {
            check_pair(owned, manual)?;
            check_pair(manual, restored)?;
            check_order(restored, late)?;
            check_caption(owned, "Keyboard", "is owned.")?;
            check_caption(manual, "Automatic", "is superseded.")?;
            check_caption(restored, "Keyboard", "is superseded.")?;
            check_caption(late, "Keyboard", "remains superseded.")?;
            // The declaration acquires at four seconds and schedules release at fourteen.
            // A later capture may have identical pixels after a manual selection.
            if late.timestamp - owned.timestamp < 10_000_000_000 {
                return Err("No independent observation covering the release interval".into());
            }
            Ok((KEYBOARD_SUPERSESSION, Operation::Read))
        }
        (
            "Automatic" | "Keyboard" | "Controller",
            KEYBOARD | CONTROLLER,
            [first, selected, reopened],
        ) => {
            check_pair(first, selected)?;
            check_order(selected, reopened)?;
            let (index, requested) = if resource == KEYBOARD {
                ("1", "Keyboard")
            } else {
                ("2", "Controller")
            };
            let doc = roxmltree::Document::parse(xml)?;
            let selectors = doc.descendants().filter(|node| {
                node.tag_name().name() == "ChangePropertyAction"
                    && node.attribute("TargetName") == Some("comboBox")
                    && node.attribute("PropertyName") == Some("SelectedIndex")
                    && node.attribute("Value") == Some(index)
                    && node.ancestors().any(|n| {
                        n.tag_name().name() == "TimerTrigger"
                            && n.attribute("EventName") == Some("Loaded")
                            && n.attribute("TotalTicks") == Some("1")
                    })
            });
            if selectors.count() != 1 {
                return Err("Expected one reviewed native selector action".into());
            }
            if !first.observed.ends_with("reads Automatic.")
                || !selected.observed.ends_with(&format!("reads {requested}."))
                || !reopened.observed.ends_with(&format!("reads {trial}."))
                || (requested != trial && selected.digest == reopened.digest)
            {
                return Err(
                    "The reviewed field values disagree with the request or reopened state".into(),
                );
            }
            Ok((INPUT_OPTION, Operation::Read))
        }
        _ => Err("The option resource or frame count does not match this trial".into()),
    }
}

fn check_caption(frame: &Frame, value: &str, suffix: &str) -> Result<()> {
    if !frame.observed.contains(&format!("reads {value}.")) || !frame.observed.ends_with(suffix) {
        return Err(format!("Expected the {value} field with caption ending in '{suffix}'").into());
    }
    Ok(())
}

fn check_gamepad_session(record: &str, view: &Frame, later: &Frame) -> Result<()> {
    check_pair(view, later)?;
    let launcher = field(record, "launcher_pid")?.parse::<u32>()?;
    let prefix = format!(r"WinSta0\GateKit-Private-{launcher}-");
    if launcher == 0
        || !field(record, "desktop")?
            .strip_prefix(&prefix)
            .is_some_and(|epoch| epoch.parse::<u128>().is_ok_and(|n| n > 0))
        || field(record, "requested_initial_layout")? != "gamepad"
        || field(record, "desktop_input_at_launch")? != "false"
    {
        return Err("Session did not establish private gamepad startup".into());
    }
    let core = view.observed.contains("GateKit Core: Controller");
    let clairmont = view.observed.contains("GateKit Clairmont: Controller");
    if core == clairmont {
        return Err("Expected one visible controller option caption".into());
    }
    Ok(())
}

fn controller_route(args: &[String]) -> Result<()> {
    let [profile, view_key, later_key, package, route, divine, output] = args else {
        return Err("Expected controller-route PROFILE CONTROLLER_ROW_FRAME FOLLOWUP_FRAME PAK title|world LSLIB_DIR WORK".into());
    };
    let root = gatekit_live_provider::recording::view(Path::new(profile))?;
    let db = Reviews::open(&root)?;
    let view = db.reviewed_frame(view_key)?;
    let later = db.reviewed_frame(later_key)?;
    let _captures = [lock_frame(&root, &view)?, lock_frame(&root, &later)?];
    let session = frame_session(&root, &view)?;
    check_gamepad_session(&session, &view, &later)?;
    let decoder = Decoder::open(Path::new(divine))?;
    let tick = SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos();
    let out =
        fs::canonicalize(output)?.join(format!("controller-route-{}-{tick}", std::process::id()));
    fs::create_dir(&out)?;
    let package = fs::canonicalize(package)?;
    let pak = locked(&package)?;
    let hash = digest(&pak)?;
    let mut required = vec![
        (
            "Public/Game/GUI/Library/OptionTemplates_c.xaml",
            "78183cde3ea64c790e68d6b63a2176a369fb46db4d16a02a3ab9293dcc250444",
        ),
        (
            "Public/Game/GUI/Override/Clairmont/Library/OptionTemplates_c.xaml",
            "4f83ff03f82a3d589b2c84d05647a62b2a7cd0cdfa466a9b30b0ff648bab477a",
        ),
    ];
    match route.as_str() {
        "title" => required.extend([
            (
                "Mods/MainUI/GUI/Pages/MainMenu_c.xaml",
                "db844fa946a1ba9e666a3c86c4e9fce02d317da2ea311055d746096a11b97fc5",
            ),
            (
                "Mods/MainUI/GUI/Override/Clairmont/Pages/MainMenu_c.xaml",
                "d4e9fad8df07667c5168d5cede57c38e31f8597a9c52ecea1ec6ba3a031a5434",
            ),
            (
                "Mods/MainUI/GUI/Pages/SplashScreen.xaml",
                "aae16260560fc5faaaa93cbdc7009c73470f65bfcca47843db3e1a9d9124d540",
            ),
            (
                "Mods/MainUI/GUI/Override/Clairmont/Pages/SplashScreen.xaml",
                "d651e1d7c095a5ac30ea1bdd13ffee2388ff1f2673fb8798347b507e41bc82ea",
            ),
        ]),
        "world" => required.push((
            "Mods/GateKitEffect/GUI/Resources/Resources.xaml",
            "11b0f0396277cc8e45da18e7a438ce33fe58955923fe2ca45bfb1aa73f08734a",
        )),
        _ => return Err("Unknown controller route".into()),
    }
    let mut bounded = None;
    for (member, expected) in required {
        let file = out.join(member.replace('/', "_"));
        decoder.extract(&package, member, &file)?;
        let actual = digest(locked(&file)?)?;
        let alternate = match member {
            "Public/Game/GUI/Library/OptionTemplates_c.xaml" => {
                Some("d02b625145eb4102a4ea62b8dc8e96984393475994a599d41e0b21dea9a5af7d")
            }
            "Public/Game/GUI/Override/Clairmont/Library/OptionTemplates_c.xaml" => {
                Some("178ac6c4a47926c0fda8e0e2bd41cb9f185f74707494cd7480e587a98c39999c")
            }
            _ => None,
        };
        if actual != expected && Some(actual.as_str()) != alternate {
            return Err(format!("Unreviewed controller resource {member}").into());
        }
        if alternate.is_some()
            && bounded
                .replace(actual != expected)
                .is_some_and(|earlier| earlier != (actual != expected))
        {
            return Err("Core and Clairmont resources describe different trials".into());
        }
        println!("{member} {actual}");
    }
    verify_frames(&db, [&view, &later])?;
    report_binding(
        &db,
        OPEN_CONTROLLER_OPTIONS,
        Operation::Action,
        &view,
        &hash,
        [view.key.as_str(), later.key.as_str(), route.as_str()],
    )?;
    println!(
        "Controller route {route}\nPAK {hash}\nExtraction {}",
        out.display()
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use evidence::sample;

    #[test]
    fn manual_supersession_requires_a_separate_sample_covering_release() {
        let mut frames = [
            sample(1, "Native row reads Keyboard. Caption is owned."),
            sample(2, "Native row reads Automatic. Caption is superseded."),
            sample(3, "Native row reads Keyboard. Caption is superseded."),
            sample(
                10_000_000_000,
                "Native row reads Keyboard. Caption remains superseded.",
            ),
        ];
        let review = |frames: &[Frame]| check_trial(frames, "bounded-superseded", BOUNDED, "");
        assert!(review(&frames[..3]).is_err());
        assert!(review(&frames).is_err());
        frames[3].timestamp += 1;
        frames[3].digest = frames[2].digest.clone();
        assert_eq!(
            review(&frames).unwrap(),
            (KEYBOARD_SUPERSESSION, Operation::Read)
        );
        frames[1].observed = "Native row reads Keyboard. Caption is superseded.".into();
        assert!(review(&frames).is_err());
    }

    #[test]
    fn bounded_release_requires_actual_field_restoration() {
        let mut frames = [
            sample(1, "Input Mode reads Automatic. The caption is ready."),
            sample(2, "Input Mode reads Keyboard. The caption is owned."),
            sample(3, "Input Mode reads Automatic. The caption is releasing."),
        ];
        assert_eq!(
            check_trial(&frames, "bounded-return", BOUNDED, "").unwrap(),
            (KEYBOARD_SELECTION, Operation::Action)
        );
        assert!(check_trial(&frames, "bounded-return", KEYBOARD, "").is_err());
        frames[2].observed = "Input Mode reads Keyboard. The caption is releasing.".into();
        assert!(check_trial(&frames, "bounded-return", BOUNDED, "").is_err());
    }

    #[test]
    fn reopened_value_is_an_independent_observation() {
        let xml = r#"<TimerTrigger EventName="Loaded" TotalTicks="1"><ChangePropertyAction TargetName="comboBox" PropertyName="SelectedIndex" Value="2"/></TimerTrigger>"#;
        let frames = [
            sample(1, "Before reads Automatic."),
            sample(2, "Selection reads Controller."),
            sample(3, "Reopened reads Automatic."),
        ];
        assert_eq!(
            check_trial(&frames, "Automatic", CONTROLLER, xml).unwrap(),
            (INPUT_OPTION, Operation::Read)
        );
        assert!(check_trial(&frames, "Controller", CONTROLLER, xml).is_err());
        assert!(check_trial(&frames, "Automatic", KEYBOARD, xml).is_err());
        assert!(
            check_trial(
                &frames,
                "Automatic",
                CONTROLLER,
                &xml.replace("Loaded", "Unloaded")
            )
            .is_err()
        );
    }

    #[test]
    fn controller_row_requires_private_gamepad_start_and_one_process() {
        let row = sample(1, "GateKit Core: Controller");
        let mut later = sample(2, "Keyboard menu");
        let record = "launcher_pid=9\ndesktop=WinSta0\\GateKit-Private-9-15\nrequested_initial_layout=gamepad\ndesktop_input_at_launch=false\n";
        check_gamepad_session(record, &row, &later).unwrap();
        for bad in [
            record.replace("9-15", "8-15"),
            record.replace("false", "true"),
            record.replace("gamepad", "keyboard"),
        ] {
            assert!(check_gamepad_session(&bad, &row, &later).is_err());
        }
        later.session.push('1');
        assert!(check_gamepad_session(record, &row, &later).is_err());
    }
}
