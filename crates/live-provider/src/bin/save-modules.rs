//! Decode the selected save and compare any matching read-only observations.
use gatekit_game::validate_tree;
use gatekit_live_provider::decoder::{Decoder, Member, digest, locked};
use gatekit_live_provider::review::{MODULES, Reviews};
use std::{
    env,
    error::Error,
    fs,
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

type Result<T> = std::result::Result<T, Box<dyn Error>>;
#[path = "status/modules.rs"]
mod modules;
#[path = "save_modules/session.rs"]
mod session;

struct Stage(PathBuf);

impl Drop for Stage {
    fn drop(&mut self) {
        let _ = fs::remove_file(self.0.join(Member::Meta.lsf()));
        let _ = fs::remove_file(self.0.join(Member::Meta.lsx()));
        let _ = fs::remove_dir(&self.0);
    }
}

fn main() -> Result<()> {
    let args: Vec<_> = env::args_os().skip(1).collect();
    let [profile, renderer, save, tools, options @ ..] = args.as_slice() else {
        return Err(
            "Supply PROFILE dx11|vulkan PRIVATE_SAVE.lsv LSLIB_TOOLS_DIR [--session SESSION_ID]"
                .into(),
        );
    };
    let session_id = match options {
        [] => None,
        [flag, id] if flag == "--session" => Some(id.to_str().ok_or("Invalid session name")?),
        _ => return Err("Expected --session SESSION_ID after LSLIB_TOOLS_DIR".into()),
    };
    let renderer = renderer.to_str().ok_or("Invalid renderer")?;
    let (exe, pin_index) = match renderer {
        "dx11" => ("bg3_dx11.exe", 2),
        "vulkan" => ("bg3.exe", 3),
        _ => return Err("Unknown renderer".into()),
    };
    let workspace = gatekit_game::profile::resolve(Path::new(profile))?;
    let review = modules::ReviewProfile::open(&workspace)?;
    let profile = &review.view;
    let player = if workspace.join("AC").try_exists()? {
        gatekit_game::appcontainer::Container::reopen(&workspace)?.player()
    } else {
        workspace.join("Home/AppData/Local/Larian Studios/Baldur's Gate 3")
    };
    let save = gatekit_game::profile::resolve(Path::new(save))?;
    gatekit_game::validate_writable_file(&save)?;
    let player_root = gatekit_game::profile::resolve(&player.join("PlayerProfiles"))?;
    if !player_root.starts_with(&workspace)
        || !save.starts_with(&player_root)
        || !save
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("lsv"))
    {
        return Err("Expected a save inside this private profile".into());
    }
    let pin = fs::read_to_string(profile.join("shared-install.txt"))?;
    let image = gatekit_game::profile::resolve(&profile.join("Game/bin").join(exe))?;
    let build = digest(locked(&image)?)?;
    if pin.lines().next() != Some(gatekit_game::profile::INSTALL_MARKER)
        || pin.lines().nth(pin_index) != Some(&build)
    {
        return Err("Stale renderer image".into());
    }
    let decoder = Decoder::open(Path::new(tools))?;

    let root = profile.join("GateKit");
    validate_tree(&root, true)?;
    let source = locked(&save)?;
    let save_hash = digest(&source)?;
    let stage = root.join(format!(
        ".save-modules-{}-{}",
        std::process::id(),
        SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos()
    ));
    fs::create_dir(&stage)?;
    let stage = Stage(stage);
    decoder.decode(&save, Member::Meta, &stage.0)?;
    let lsf = digest(locked(&stage.0.join(Member::Meta.lsf()))?)?;
    let xml = fs::read_to_string(stage.0.join(Member::Meta.lsx()))?;
    let lsx = digest(xml.as_bytes())?;
    let rows = modules::table(&xml)?;
    let reading = modules::SaveModules {
        renderer,
        build: &build,
        archive: &save_hash,
        lsf: &lsf,
        lsx: &lsx,
        rows: &rows,
    };
    let key = reading.key();
    let db = Reviews::optional(profile)?;
    if let Some(db) = db.as_ref()
        && db.recorded(MODULES, &key)?
    {
        reading.verify(db)?;
        println!("Recorded module observation {key}");
    }
    println!(
        "Save-time module declarations. Renderer supplied by caller and checked against profile pin.\nArchive {}\nLSV SHA-256 {save_hash}\nRenderer {renderer}\nImage SHA-256 {build}\n{}\nMeta LSF SHA-256 {lsf}\nMeta LSX SHA-256 {lsx}\nUUID\tVersion64\tFolder\tName\n{rows}",
        save.display(),
        decoder.identity
    );
    if let Some(id) = session_id {
        session::join(profile, id, renderer, &build, &xml)?.report(
            db.as_ref(),
            renderer,
            &build,
            &key,
            &save_hash,
        )?;
    }
    Ok(())
}
