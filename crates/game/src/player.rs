//! Shared launch contract between the manager worker and game runtime.
mod app;
mod library;
mod port;
mod projection;
mod shortcut;
use crate::{fail, packages, profile, profiles, validate_writable_file};
pub use app::deploy;
pub(crate) use app::worker;
pub use gatekit_session::{
    BUILD, Plan, Ready, SDL_HASH, Startup, hold_route, inspector_profile_id, renderer_digest,
    verify_renderer,
};
pub use library::Library;
pub use shortcut::{manager_shortcut, shortcut};
use std::{
    env, fs, io,
    path::{Path, PathBuf},
};
/// Inspect the pinned image before launching BG3. This check does not
/// replace the independent readiness receipt from inside the renderer.
pub fn verify_runtime(path: &Path) -> io::Result<()> {
    let mut pe = gatekit_binary::pe::PeFile::open(path).map_err(io::Error::other)?;
    let exports = pe.exports().map_err(io::Error::other)?;
    for required in ["SDL_DYNAPI_entry", "vkNegotiateLoaderLayerInterfaceVersion"] {
        if !exports
            .iter()
            .any(|s| s.forwarded.is_none() && s.names.iter().any(|n| n == required))
        {
            return Err(io::Error::other(format!("GateKit.dll has no {required}")));
        }
    }
    Ok(())
}
pub use gatekit_session::packages::directory;
pub fn prepare(
    exe: PathBuf,
    state: PathBuf,
    mods: PathBuf,
    active: &[packages::Package],
) -> io::Result<Plan> {
    let priority = crate::content::package_priority(&state)?;
    prepare_for(exe, state, mods, active, None, priority, Startup::default())
}
fn prepare_for(
    exe: PathBuf,
    state: PathBuf,
    mods: PathBuf,
    active: &[packages::Package],
    container_sid: Option<String>,
    priority: Vec<String>,
    startup: Startup,
) -> io::Result<Plan> {
    let locale = if container_sid.is_some() {
        let game = exe
            .parent()
            .and_then(Path::parent)
            .ok_or_else(|| fail("Missing game directory"))?;
        crate::installation::active_locale(&game.join("Data"))?
    } else {
        "en"
    };
    let selected = active
        .iter()
        .map(|p| (p.manifest.id.clone(), p.sha256.clone()))
        .collect();
    let mut plan = Plan::new(exe, state, mods, startup, selected, priority, container_sid)?;
    plan.locale = locale.into();
    profiles::write_json(&plan.file(), &plan)?;
    Ok(plan)
}
