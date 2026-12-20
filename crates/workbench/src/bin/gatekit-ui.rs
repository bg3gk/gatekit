use gatekit_host::ui::{self, Adapter, Failure, PackageResult, PackageStep, PackageView};
use std::{
    collections::BTreeSet,
    env, fs,
    io::{self, Read, Write},
    path::Path,
};
#[path = "../../../host/examples/mod-menu/command.rs"]
mod command;
#[path = "gatekit-ui/controller.rs"]
mod controller;
#[path = "gatekit-ui/layout.rs"]
mod layout;

fn inspect(view: &mut PackageView<'_>) -> Result<PackageResult, Failure> {
    let tree = view.snapshot();
    let root = tree.nodes().next().ok_or(Failure::Missing)?;
    Ok(PackageResult::Inspection(format!(
        "{:?} {} {}",
        tree.authority,
        root.role,
        root.key.as_deref().unwrap_or("(unnamed)")
    )))
}

fn changes(view: &mut PackageView<'_>) -> Result<PackageResult, Failure> {
    use std::fmt::Write;
    let delta = view.diff()?;
    let tree = view.snapshot();
    let root = tree.nodes().next().ok_or(Failure::Missing)?;
    let mut result = format!(
        "{:?} {} {:?} frame={} entries={}",
        tree.authority,
        root.key.as_deref().unwrap_or(&root.role),
        delta.status,
        delta.frame,
        delta.entries.len()
    );
    for entry in delta.entries {
        write!(
            result,
            "\n{:?} {} {}",
            entry.kind,
            entry.id,
            entry.key.or(entry.previous_key).unwrap_or_default()
        )
        .unwrap();
    }
    Ok(PackageResult::Inspection(result))
}

fn save_receipt(path: &Path, report: &[u8]) -> io::Result<()> {
    let path = gatekit_session::drive_path(path)?;
    let name = path
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| io::Error::other("Expected a receipt filename"))?;
    gatekit_packages::path::component(name)?;
    let _parents = gatekit_session::hold_route(path.parent().unwrap())?;
    gatekit_session::write_new(&path, |file| file.write_all(report))
}

fn main() -> Result<(), String> {
    let args: Vec<_> = env::args_os().skip(1).collect();
    if let [command, options @ ..] = args.as_slice()
        && (command == "controller-fixture" || command == "layout-fixture")
    {
        let path = match options {
            [] => None,
            [flag, path] if flag == "--receipt" => Some(Path::new(path)),
            _ => return Err("Expected controller-fixture|layout-fixture [--receipt FILE]".into()),
        };
        let receipt = if command == "controller-fixture" {
            controller::run()?
        } else {
            layout::run()?
        };
        let report = format!("{receipt}\n");
        if let Some(path) = path {
            save_receipt(path, report.as_bytes())
                .map_err(|e| format!("{}: {e}", path.display()))?;
        }
        return io::stdout()
            .write_all(report.as_bytes())
            .map_err(|e| e.to_string());
    }
    let [mode, arg] = args.as_slice() else {
        return Err(
            "Supply fixture mod-menu|inspect|changes|watch|REQUEST.json or retail dx11|vulkan"
                .into(),
        );
    };
    if mode == "retail" {
        if arg != "dx11" && arg != "vulkan" {
            return Err("Unknown renderer".into());
        }
        let error = ui::Unavailable(ui::RETAIL_UNAVAILABLE)
            .snapshot()
            .unwrap_err();
        return Err(format!("Retail {}: {error:?}", arg.to_string_lossy()));
    }
    if mode != "fixture" {
        return Err("Unknown UI command".into());
    }
    let name = arg.to_str().ok_or("Package name must be Unicode")?;
    let mut adapter = ui::fixture::Menu::default();
    let snapshot = adapter.snapshot().map_err(|e| format!("{e:?}"))?;
    println!(
        "Offline semantic UI fixture. Package {name}. Surface {:?}.",
        snapshot.surface
    );
    let mut session = ui::PackageSession::new(name.into(), 1, BTreeSet::from(["activate".into()]));
    let result = match name {
        "mod-menu" => session.run(&mut adapter, |view| command::open_journal(view.snapshot())),
        "inspect" => session.run(&mut adapter, inspect),
        "changes" => {
            let first = session
                .run(&mut adapter, changes)
                .map_err(|e| format!("{e:?}"))?;
            let PackageStep::Inspection(text) = first else {
                return Err("Expected an initial snapshot".into());
            };
            println!("Inspection: {text}");
            session.run(&mut adapter, |view| command::open_journal(view.snapshot()))
        }
        "watch" => session.run(&mut adapter, |_| {
            Ok(PackageResult::WaitActive(ui::ActiveRequest {
                mode: "gamepad".into(),
                surface: Some("menu".into()),
                generation: None,
                frames: 4,
            }))
        }),
        path => {
            let mut bytes = Vec::new();
            fs::File::open(path)
                .map_err(|e| e.to_string())?
                .take(ui::ActionRequest::MAX_BYTES as u64 + 1)
                .read_to_end(&mut bytes)
                .map_err(|e| e.to_string())?;
            let request = ui::ActionRequest::from_json(&bytes)?;
            session.run(&mut adapter, |view| request.resolve(view.snapshot()))
        }
    };
    match result.map_err(|e| format!("Package {name}: {e:?}"))? {
        PackageStep::Inspection(text) => println!("Inspection: {text}"),
        PackageStep::Watch(id) => {
            session.poll_active(&adapter);
            println!("Active surface watch {id}: {:?}", session.watch(id));
            adapter.mode = "gamepad".into();
            adapter.generation += 1;
            adapter.advance();
            session.poll_active(&adapter);
            println!("Controller surface watch {id}: {:?}", session.watch(id));
            if !session
                .watch(id)
                .is_some_and(|watch| watch.state() == &ui::WatchState::ModeTransitionObserved)
            {
                return Err("Controller transition was not observed".into());
            }
        }
        PackageStep::Ticket(id) => {
            println!("Submitted ticket {id}: {:?}", session.ticket(id));
            adapter.advance();
            session.observe(&adapter.snapshot().map_err(|e| format!("{e:?}"))?);
            println!("Receipt {id}: {:?}", session.ticket(id));
            if !matches!(
                session.ticket(id).and_then(|t| t.events().last()),
                Some((_, ui::Outcome::Observed))
            ) {
                return Err("UI action has no observed result".into());
            }
            if name == "changes" {
                let latest = session
                    .run(&mut adapter, changes)
                    .map_err(|e| format!("{e:?}"))?;
                let PackageStep::Inspection(text) = latest else {
                    return Err("Expected a change report".into());
                };
                println!("Inspection: {text}");
            }
        }
    }
    Ok(())
}

#[test]
fn fixture_export_preserves_existing_files_and_refuses_streams() {
    let exe = env::current_exe().unwrap();
    let path = exe.with_file_name(format!("ui-receipt-{}.json", std::process::id()));
    let report = layout::run().unwrap();
    let bytes = serde_json::to_vec(&report).unwrap();
    save_receipt(&path, &bytes).unwrap();
    assert!(save_receipt(&path, b"replacement").is_err());
    let stream = path.with_file_name("report.json:receipt");
    assert!(save_receipt(&stream, &bytes).is_err());
    let saved = fs::read(&path).unwrap();
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&saved).unwrap(),
        report
    );
    fs::remove_file(path).unwrap();
}
