//! The UI thread swaps complete catalogues. Rendering never searches the disk.
use gatekit_i18n::Catalog;
use gatekit_manager::desktop;
use serde_json::Value;
use std::{
    cell::RefCell,
    collections::{BTreeMap, BTreeSet},
    io,
    path::Path,
};

const OWNER: &str = "gatekit/manager";
#[cfg(test)]
const EN: &str = include_str!("../Locales/en.json");
#[cfg(test)]
const RU: &str = include_str!("../Locales/ru.json");

thread_local! {
    static CURRENT: RefCell<Option<Messages>> = const { RefCell::new(None) };
}

pub struct Messages {
    catalog: Catalog,
    languages: BTreeSet<String>,
    ages: BTreeMap<(&'static str, i64), String>,
}

impl Messages {
    pub fn locale(&self) -> &str {
        self.catalog.locale()
    }

    pub fn activate(self) {
        CURRENT.with_borrow_mut(|slot| *slot = Some(self));
    }

    fn embedded(locale: &str) -> Self {
        Self {
            catalog: desktop::embedded_messages(locale),
            languages: BTreeSet::from(["en".into(), "ru".into()]),
            ages: BTreeMap::new(),
        }
    }

    fn extend(&mut self, dir: &Path) -> io::Result<()> {
        if !dir.try_exists()? {
            return Ok(());
        }
        self.languages.extend(
            gatekit_i18n::locale_files(dir)
                .map_err(io::Error::other)?
                .into_keys(),
        );
        self.catalog.add_dir(OWNER, dir).map_err(io::Error::other)?;
        if let Some(issue) = self.catalog.diagnostics().into_iter().next() {
            return Err(io::Error::other(issue));
        }
        Ok(())
    }
}

fn current<T>(f: impl FnOnce(&mut Messages) -> T) -> T {
    CURRENT.with_borrow_mut(|slot| f(slot.get_or_insert_with(|| Messages::embedded("en"))))
}

pub fn load(selection: &str, external: bool) -> io::Result<()> {
    prepare(selection, external).map(Messages::activate)
}

pub fn prepare(selection: &str, external: bool) -> io::Result<Messages> {
    prepare_with(selection, |next| {
        if external {
            next.extend(&desktop::locales()?)
        } else {
            Ok(())
        }
    })
}

fn prepare_with(
    selection: &str,
    extend: impl FnOnce(&mut Messages) -> io::Result<()>,
) -> io::Result<Messages> {
    let locale = if selection.is_empty() {
        desktop::system_language()
    } else {
        selection.to_owned()
    };
    let mut next = Messages::embedded(&locale);
    if let Err(e) = extend(&mut next) {
        CURRENT.with_borrow_mut(|slot| {
            if slot.is_none() {
                *slot = Some(Messages::embedded(&locale));
            }
        });
        return Err(e);
    }
    Ok(next)
}

pub fn locale() -> String {
    current(|m| m.catalog.locale().to_owned())
}

pub fn languages() -> Vec<String> {
    current(|m| m.languages.iter().cloned().collect())
}

/// At most 59 minute, 23 hour and 6 day labels per catalogue. Relative
/// dates are redrawn frequently while scrolling or decoding thumbnails.
pub fn age(key: &'static str, count: i64) -> String {
    current(|m| {
        m.ages
            .entry((key, count))
            .or_insert_with(|| {
                m.catalog
                    .format(OWNER, key, &serde_json::json!({"count":count}))
            })
            .clone()
    })
}

pub fn tr(key: &str) -> String {
    current(|m| m.catalog.text(OWNER, key))
}

/// Manager commands also serve an English CLI. Decode their fixed state
/// identifiers here while preserving unknown names from saves and mods.
pub fn field(value: &str) -> String {
    if let Some(key) = module_status(value) {
        return tr(key);
    }
    let key = match value {
        "Barbarian" => "class.barbarian",
        "Bard" => "class.bard",
        "Cleric" => "class.cleric",
        "Druid" => "class.druid",
        "Fighter" => "class.fighter",
        "Monk" => "class.monk",
        "Paladin" => "class.paladin",
        "Ranger" => "class.ranger",
        "Rogue" => "class.rogue",
        "Sorcerer" => "class.sorcerer",
        "Warlock" => "class.warlock",
        "Wizard" => "class.wizard",
        "Unavailable" => "state.offline",
        "Starting" => "state.starting",
        "In use" => "state.busy",
        "Timed out" => "state.timeout",
        "Stopping" => "state.stopping",
        "Isolated desktop" => "state.isolated",
        "Hidden" => "state.hidden",
        "Running" => "state.running",
        "Forced stop" => "state.forced",
        "Last run timed out" => "state.last_timeout",
        "Last run crashed" => "state.last_crash",
        "Crashed" => "state.crash",
        "Interrupted" => "state.interrupted",
        "Closed normally" => "state.graceful",
        "Off" => "state.off",
        "On" => "state.on",
        "Inactive" => "state.inactive",
        "Enabled" => "state.enabled",
        "Missing" => "state.missing",
        "Modified" => "state.modified",
        "Vanilla" => "state.vanilla",
        "Ready" => "state.ready",
        "Session started" => "state.running_game",
        "Close requested" => "state.closing",
        "No profiles yet" => "state.new",
        "No matching profiles" => "state.not_found",
        "Loaded" | "loaded" => "state.loaded",
        "Not detected" => "state.absent",
        "Version mismatch" => "state.version",
        "Active" => "state.active",
        "Required" => "state.required",
        "Controlled by BG3 and external loaders" => "state.vanilla_achievements",
        "Use the game's normal rules" => "state.normal_achievements",
        "Requested for modded play. Steam availability is checked separately." => {
            "state.modded_achievements"
        }
        "Not loaded" => "state.unloaded",
        "Unknown" => "date.unknown",
        "manual" => "game.manual",
        "quick" => "game.quick",
        "auto" => "game.auto",
        "honour" => "game.honour",
        "required" => "state.required",
        "enabled" => "state.enabled",
        "profile" => "state.profile",
        "excluded" => "overview.excluded",
        "crash" => "state.crash",
        "timeout" => "state.timeout",
        "forced" => "state.forced",
        "abnormal_exit" => "state.abnormal",
        "pak" => return "PAK".to_owned(),
        "loader" => "kind.loader",
        "loose" => "kind.loose",
        "override" => "kind.override",
        "BG3 Mods" => "overview.bg3",
        "GateKit Mods" => "overview.gatekit",
        _ => return value.to_owned(),
    };
    tr(key)
}

pub fn module_status(status: &str) -> Option<&'static str> {
    Some(match status {
        "base" => "game.base",
        "active" => "state.active",
        "version mismatch" => "state.version",
        "ambiguous provider" => "compat.ambiguous",
        "disabled" => "overview.disabled",
        "missing" => "state.missing",
        _ => return None,
    })
}

pub fn progress(label: String) -> String {
    if let Some((phase, count)) = label.rsplit_once(' ')
        && let Some((done, total)) = count.split_once('/')
        && done.parse::<u64>().is_ok()
        && total.parse::<u64>().is_ok()
    {
        let key = match phase {
            "Verifying archive" => "phase.verify_archive",
            "Checking files" => "phase.check_files",
            "Verifying tools" => "phase.check_tools",
            "Installing files" => "phase.install_files",
            "Recovering files" => "phase.recover_files",
            "Removing files" => "phase.remove_files",
            _ => return label,
        };
        return message(key, serde_json::json!({"count":count}));
    }
    let key = match label.as_str() {
        gatekit_manager::storage::SAVE_WARNING => "inspect.warning",
        gatekit_manager::BUILD_WARNING => "settings.build_warning",
        "Checking the installation" => "phase.installation",
        "Creating profile icon" => "phase.icon",
        "Saving profile settings" => "phase.save",
        "Reserving profile folder" => "phase.reserve",
        "Moving private files" => "phase.move",
        "Copying settings" => "phase.settings",
        "Copying mods and load order" => "phase.mods",
        "Copying save slots" => "phase.slots",
        "Verifying profile" => "phase.verify",
        "Committing profile move" => "phase.commit",
        "Reading BG3 mods" => "phase.read_mods",
        "Reading save slots" => "phase.read_saves",
        "Downloading release archive" => "phase.download",
        "Verifying SHA-256" => "phase.hash",
        "Removing tools" => "phase.remove",
        "Verifying tools" => "phase.verify_tools",
        "Preparing manager replacement" => "phase.update",
        "Reading configuration" => "phase.configuration",
        "Preparing private game files" => "phase.game",
        "Saving content order" => "phase.order",
        "Installing package" => "phase.install",
        "Applying package update" => "phase.apply",
        "Publishing save slot" => "phase.publish",
        "Restoring compatible content" => "inspect.restoring",
        "Deleting reviewed saves" => "phase.delete",
        "Saving mod selection" => "phase.selection",
        "Removing reviewed imports" => "phase.remove_mods",
        _ => {
            return if let Some(size) = label
                .strip_prefix("Downloading ")
                .and_then(|s| s.strip_suffix(" MiB"))
            {
                message("phase.transfer", serde_json::json!({"mib":size}))
            } else {
                label
            };
        }
    };
    tr(key)
}

pub fn diagnostic(issue: &str) -> String {
    if let Some((cause, manifest)) = issue.split_once(". Partial series: ") {
        return format!("{}\n{manifest}", diagnostic(cause));
    }
    let key = match issue {
        "Profile overlaps the game installation" => "relink.overlap",
        "Container view belongs to a different installation" => "relink.mismatch",
        "Interrupted installation change. Relink the profile to recover." => "relink.recover",
        "Conflicting changes during installation recovery" => "relink.conflict",
        "Invalid shared installation record" => "relink.invalid",
        text if text.starts_with("Invalid BG3 ")
            || text.starts_with("Invalid Data/Game.pak")
            || text == "Truncated Data/Game.pak" =>
        {
            return message("relink.check", serde_json::json!({"error":text}));
        }
        "The selected profile has been replaced. Review the new profile before continuing." => {
            "relink.replaced"
        }
        "No native module list was recorded" => "inspect.no_modules",
        "Save changed since preview" => "inspect.save_changed",
        "Choose an unused profile name" => "inspect.unused_name",
        "The game build differs" => "inspect.game_changed",
        "No confirmed package selection. Kept current packages." => "inspect.kept",
        "Retained other packages. Review field choices in the resulting queue." => {
            "inspect.retained"
        }
        "No active session for this profile" | "The selected capture session changed" => {
            "capture.changed"
        }
        "A series must contain 1..1000 samples" => "capture.samples_error",
        "Series exceeds the 512 MiB frame budget" => "capture.budget",
        "Capture task disconnected" => "capture.failed",
        "Capture publication queue full" => "errors.capture_busy",
        "Limited preview. Source range and presentation freshness are unverified." => {
            "errors.capture_limited"
        }
        "Extended gamut or HDR range mapped to SDR"
        | "HDR highlights and BT.2020 gamut mapped to SDR" => "errors.capture_range",
        "The interrupted update restored a different executable. Restart GateKit." => {
            "update.restart"
        }
        "This PAK contains only metadata. BG3 may reset the module list." => "errors.metadata",
        "No module metadata. This PAK may override existing assets." => "errors.no_module",
        "Missing or ambiguous module in this bundle" => "errors.module_lookup",
        "Launch timed out. The game may still be running." => "errors.timeout_game",
        "The game was forcibly stopped." => "state.forced",
        "Unknown campaign" => "library.unknown",
        "This package has no settings folder in the selected profile" => "library.no_settings",
        text if text.starts_with("BG3 reset the module list.") => {
            if text.contains("mod policy") {
                "errors.reset_policy"
            } else if text.contains("Public profile") {
                "errors.reset_public"
            } else {
                "errors.reset"
            }
        }
        "GateKit runtime is off" | "runtime off" => "errors.runtime",
        "Disabled in this profile" => "overview.disabled",
        "Host-only package. GateKit cannot yet confirm whether this player is the game host." => {
            "errors.host"
        }
        "Native preview row limit reached" => "errors.preview_limit",
        "Archive member preview limit reached" => "errors.archive_limit",
        "Conflict display limit reached" => "errors.conflict_limit",
        "Unsupported game language" => "errors.language",
        "Selected mod is missing" => "errors.missing_mod",
        "The deployed module list changed. Review modsettings.lsx before replacing it." => {
            "errors.vanished"
        }
        "Network setup was cancelled" => "network.cancelled",
        "Remove the opposing GateKit firewall rules for this profile first" => "network.opposing",
        "Windows policy overrides the requested firewall rules" => "network.policy",
        "Firewall setup requires administrator consent" => "network.admin",
        "Container changed during firewall confirmation"
        | "Selected profile changed during network setup" => "network.changed",
        "Invalid network preferences" => "network.invalid",
        "Check GateKit Network Service before launching this profile." => "network.check_service",
        "Network preferences saved. Launch this profile to prepare and verify both game images." => {
            "network.pending"
        }
        "Cannot read network settings. Disable networking to preserve the damaged file and reset the selection." => {
            "network.reset"
        }
        "Verify the Manager installation before network setup" => "network.verify",
        "GateKit Network Service is not running" | "GateKit Network Service is not installed" => {
            "network.setup"
        }
        "Network service changed during verification"
        | "Network reply belongs to another profile"
        | "GateKit Network Service maintenance failed. Check the installation and remaining profile rules." => {
            "network.service_error"
        }
        "Network policy is incomplete. Repair the profile network settings."
        | "Could not verify the requested firewall changes"
        | "Firewall rule verification failed" => "network.incomplete",
        "Windows could not apply both profile firewall rules. Check firewall status and local policy." => {
            "network.apply_error"
        }
        "Cancelled" => "job.cancelled",
        "No newer stable version" => "update.ready",
        "No stable release" => "update.stable",
        "No update repository configured" => "update.config",
        "The latest release tag is not a semantic version" => "update.version",
        "Missing release assets" => "update.missing",
        "Missing or ambiguous ZIP asset" => "update.ambiguous",
        "Missing or ambiguous GKM asset" => "update.gkm_ambiguous",
        "Choose a local GKM or package folder" => "forms.local_gkm",
        "Invalid archive size" => "update.size",
        "Missing SHA-256" => "update.hash",
        "Release checksum or size mismatch" => "update.invalid",
        "Expected a public https://github.com/OWNER/REPOSITORY URL" => "update.repo",
        "Oversized metadata" => "update.metadata",
        "Archive version differs from release tag" => "update.tag",
        "Use a separate tools directory" => "update.directory",
        "Missing insertion anchor" => "errors.anchor",
        "Ambiguous insertion anchor" => "errors.ambiguous",
        "A list must be declared before editing" => "errors.list",
        _ => {
            if let Some(error) = issue.strip_prefix("Resource choices unavailable. ") {
                return message(
                    "inspect.choices_unavailable",
                    serde_json::json!({"error":error}),
                );
            }
            if let Some((reason, pair)) = issue.split_once(". Installed ")
                && let Some((installed, candidate)) = pair
                    .strip_suffix('.')
                    .and_then(|s| s.split_once(". Candidate "))
            {
                let cause = match reason {
                    "An update requires a newer version" => tr("compat.newer"),
                    "Redeployment requires the same version" => tr("compat.same_version"),
                    "Package ID mismatch" => tr("compat.id_mismatch"),
                    "Manager can only replace an unmodified package that it installed" => {
                        tr("library.local")
                    }
                    _ => reason.to_owned(),
                };
                return message(
                    "compat.candidates",
                    serde_json::json!({
                        "error":cause, "installed":installed,"candidate":candidate
                    }),
                );
            }
            for (prefix, key) in [
                ("Recommended directory: ", "errors.directory_hint"),
                ("Recommended archive: ", "errors.archive_hint"),
                ("Recommended native entry: ", "errors.native_hint"),
            ] {
                if let Some((name, id)) = issue
                    .strip_prefix(prefix)
                    .and_then(|s| s.strip_suffix(')'))
                    .and_then(|s| s.split_once(" (found "))
                {
                    return message(key, serde_json::json!({"name":name,"id":id}));
                }
            }
            if let Some(id) = issue
                .strip_prefix("Same suggested directory for ")
                .and_then(|s| s.strip_suffix(". Use distinct folder and DLL names."))
            {
                return message("errors.shared_directory", serde_json::json!({"id":id}));
            }
            if let Some(id) = issue.strip_prefix("Game crash ") {
                return message(
                    "errors.crash",
                    serde_json::json!({"id":id.replace(" in ", " · ")}),
                );
            }
            if let Some(id) = issue
                .strip_prefix("The game exited unexpectedly (code ")
                .and_then(|s| s.strip_suffix(")."))
            {
                return message("errors.abnormal", serde_json::json!({"id":id}));
            }
            for (prefix, suffix, key) in [
                (
                    "Host and BG3 module declarations differ at position ",
                    ". Using the archive's native requirements.",
                    "inspect.module_choice",
                ),
                (
                    "Module ",
                    " has a different version",
                    "inspect.module_version",
                ),
                (
                    "Packaged module ",
                    " has a different version",
                    "inspect.module_version",
                ),
                (
                    "Package ",
                    " has unresolved requirements",
                    "inspect.requirements",
                ),
                ("", " was not confirmed active", "inspect.inactive"),
            ] {
                if let Some(id) = issue
                    .strip_prefix(prefix)
                    .and_then(|s| s.strip_suffix(suffix))
                {
                    return message(key, serde_json::json!({"id":id}));
                }
            }
            for (prefix, key) in [
                ("Profile already in use: ", "relink.busy"),
                ("Missing module ", "errors.missing"),
                ("Missing package ", "inspect.missing_package"),
                ("Different variant for ", "inspect.different_variant"),
                ("Different build for ", "inspect.different_build"),
                (
                    "Different native projection for ",
                    "inspect.different_projection",
                ),
                ("Different schemas for ", "inspect.different_types"),
                ("Verify options for ", "inspect.verify_options"),
                ("Stale field choice for ", "inspect.stale_choice"),
                (
                    "Resource reload was not confirmed for ",
                    "inspect.unconfirmed_reload",
                ),
                ("Field result changed for ", "inspect.field_changed"),
                (
                    "Ambiguous package providers for module ",
                    "inspect.ambiguous_module",
                ),
                ("Ambiguous or generated module ", "inspect.generated_module"),
                (
                    "Conflicting bundle for module ",
                    "inspect.conflicting_bundle",
                ),
                ("Duplicate package ID ", "errors.duplicate_package"),
                ("Duplicate package ", "inspect.duplicate_package"),
                ("Conflicting DLL name: ", "errors.dll"),
                ("Blocked dependency ", "errors.blocked"),
                ("Missing or disabled dependency ", "errors.unavailable"),
                ("Dependency cycle: ", "errors.cycle"),
                ("Dependency cycle containing ", "errors.cycle_long"),
                (
                    "Conflicting resource types or spelling for ",
                    "errors.resource",
                ),
                ("Enabled: ", "changes.enabled"),
                ("Deployed: ", "changes.deployed"),
                ("Loaded GateKit package: ", "changes.loaded"),
                ("Unrecognized loader: ", "changes.unknown"),
                ("Profile override: ", "changes.profile"),
                ("Undeclared field: ", "errors.field"),
                ("Incompatible field type: ", "errors.incompatible"),
                ("Duplicate module: ", "errors.duplicate"),
                ("Missing module: ", "errors.missing"),
                ("Missing file: ", "errors.file"),
                ("Missing dependency: ", "errors.dependency"),
                ("Conflicts with ", "errors.conflict"),
                ("Inactive translation target: ", "errors.target"),
            ] {
                if let Some(id) = issue.strip_prefix(prefix) {
                    return message(key, serde_json::json!({"id":id}));
                }
            }
            if let Some(version) = issue.strip_prefix("Unknown game build. Requires one of ") {
                return message(
                    "errors.unknown_build",
                    serde_json::json!({"version":version}),
                );
            }
            if let Some(name) =
                issue.strip_prefix("Private media requires the original supporting libraries: ")
            {
                return message("settings.game_limits", serde_json::json!({"name":name}));
            }
            if let Some(version) = issue.strip_prefix("Requires GateKit API ") {
                return message(
                    "errors.requires_api",
                    serde_json::json!({"version":version}),
                );
            }
            if let Some(version) = issue.strip_prefix("Incompatible with game build ") {
                return message(
                    "errors.requires_build",
                    serde_json::json!({"version":version}),
                );
            }
            if let Some((id, version)) = issue
                .strip_prefix("Requires ")
                .and_then(|s| s.split_once(", found "))
            {
                return message(
                    "errors.requires_version",
                    serde_json::json!({"id":id,"version":version}),
                );
            }
            if let Some((name, state)) = issue.rsplit_once(": ")
                && matches!(
                    state,
                    "disabled" | "missing" | "version mismatch" | "ambiguous provider"
                )
            {
                return format!("{name} · {}", field(state));
            }
            return issue.to_owned();
        }
    };
    tr(key)
}

pub fn change(line: &str) -> String {
    if let Some((name, state)) = line.strip_suffix(')').and_then(|s| s.split_once(" (")) {
        if let Some(path) = name.strip_prefix("Profile bin/") {
            let reason = match state {
                "loader" => tr("kind.loader"),
                "changed binary" => tr("changes.binary"),
                "unrecognized" => tr("changes.unrecognized"),
                other => other.to_owned(),
            };
            return format!("bin/{path} · {reason}");
        }
        if name.starts_with("GateKit: ") {
            return format!("{name} · {}", diagnostic(state));
        }
    }
    diagnostic(line)
}

pub fn message(key: &str, args: Value) -> String {
    current(|m| m.catalog.format(OWNER, key, &args))
}

#[cfg(test)]
mod tests {
    use super::*;
    use gatekit_i18n::Source;
    use serde_json::json;

    #[test]
    fn reload_is_atomic_and_new_locales_need_no_build() -> io::Result<()> {
        use std::fs;
        let dir = std::env::current_exe()?
            .with_file_name(format!("desktop-locale-{}", std::process::id()));
        fs::create_dir(&dir)?;
        let file = dir.join("fr.json");
        let guide = include_str!("../README.md").replace("\r\n", "\n");
        let french = guide
            .split_once("## Translating Manager")
            .and_then(|(_, section)| section.split_once("```json\n"))
            .and_then(|(_, example)| example.split_once("\n```"))
            .expect("French catalogue example")
            .0;
        fs::write(&file, french)?;
        let reload = || prepare_with("fr-CA", |next| next.extend(&dir)).map(Messages::activate);
        reload()?;
        assert!(languages().iter().any(|tag| tag == "fr"));
        assert_eq!(tr("nav.overview"), "Aperçu");
        assert_eq!(tr("nav.saves"), "Sauvegardes");
        assert_eq!(tr("nav.mods"), "Mods");
        for (count, text) in [(1, "Il y a 1 heure"), (2, "Il y a 2 heures")] {
            assert_eq!(message("date.hours", json!({"count": count})), text);
        }
        fs::write(&file, r#"{"nav":{"overview":"#)?;
        assert!(reload().is_err());
        assert_eq!(tr("nav.overview"), "Aperçu");
        fs::write(&file, r#"{"nav":{"overview":"Accueil","mods":"{wrong}"}}"#)?;
        let error = reload().unwrap_err();
        assert!(error.to_string().contains("parameter mismatch"));
        assert_eq!(tr("nav.overview"), "Aperçu");
        assert_eq!(tr("nav.mods"), "Mods");
        fs::write(&file, r#"{"nav":{"overview":"Accueil"}}"#)?;
        reload()?;
        assert_eq!(tr("nav.overview"), "Accueil");
        fs::write(&file, r#"{"nav":{"overview":""}}"#)?;
        reload()?;
        assert_eq!(tr("nav.overview"), "");
        fs::remove_file(file)?;
        reload()?;
        assert!(!languages().iter().any(|tag| tag == "fr"));
        assert_eq!(tr("nav.overview"), "Overview");
        fs::remove_dir(dir)?;
        Ok(())
    }

    #[test]
    fn manager_contract_is_complete() {
        let en = Source::parse(EN).unwrap();
        let ru = Source::parse(RU).unwrap();
        assert_eq!(en.keys().collect::<Vec<_>>(), ru.keys().collect::<Vec<_>>());
        for locale in ["en", "ru"] {
            let m = Messages::embedded(locale);
            assert_eq!(m.catalog.diagnostics(), Vec::<String>::new());
            let sample = json!({
                "count":23,"id":"demo","error":"example","field":"example","operation":"demo",
                "width":1920,"height":1080,"path":"example","sessions":10,"mib":50,"missed":3,
                "name":"demo","page":"Mods","group":"example","mods":"demo",
                "version":"1.0.0","generations":"v1, v2","level":4,"hours":2,"minutes":"10",
                "installed":"a/b 1.0.0","candidate":"a/b 1.1.0"
            });
            for key in en.keys() {
                let text = m
                    .catalog
                    .try_format(OWNER, key, &sample)
                    .unwrap_or_else(|| panic!("Invalid {locale}/{key}"));
                assert!(!text.is_empty() && text != key, "{locale}/{key}");
            }
        }
    }

    #[test]
    fn first_frame_and_switch_have_complete_translations() {
        load("ru-RU", false).unwrap();
        assert_eq!(tr("nav.mods"), "Моды");
        assert_eq!(
            diagnostic("Network setup was cancelled"),
            tr("network.cancelled")
        );
        assert_eq!(
            diagnostic("Stale field choice for Target_Arrow"),
            "Устарело решение по полю для Target_Arrow"
        );
        assert_eq!(
            diagnostic("Resource reload was not confirmed for sample/other/color"),
            "Моды не подтвердили обновление sample/other/color. Текущие решения для этого типа сохранятся."
        );
        assert_eq!(
            progress(gatekit_manager::storage::SAVE_WARNING.into()),
            tr("inspect.warning")
        );
        assert_eq!(
            diagnostic("Different variant for example/patch"),
            "Другой вариант пакета example/patch"
        );
        assert_eq!(
            progress("Restoring compatible content".into()),
            tr("inspect.restoring")
        );
        assert_eq!(
            progress("Installing files 24/36".into()),
            "Установка файлов 24/36"
        );
        assert_eq!(progress("demo/identity".into()), "demo/identity");
        assert_eq!(
            progress("Recovering files 3/4".into()),
            "Восстановление файлов 3/4"
        );
        assert_eq!(
            diagnostic("The interrupted update restored a different executable. Restart GateKit."),
            tr("update.restart")
        );
        assert_eq!(field("loaded"), "Загружен");
        assert_eq!(
            diagnostic(
                "An update requires a newer version. Installed demo/lamp 1.0.0. Candidate demo/lamp 1.0.0."
            ),
            "Для обновления нужна более новая версия. Установлено demo/lamp 1.0.0. Выбрано demo/lamp 1.0.0."
        );
        assert_eq!(
            diagnostic("Recommended directory: Demo_Library (found resources)"),
            "Рекомендуемая папка — Demo_Library (сейчас resources)"
        );
        for (count, expected) in [
            (0, "часов"),
            (1, "час"),
            (2, "часа"),
            (5, "часов"),
            (11, "часов"),
            (14, "часов"),
            (21, "час"),
            (22, "часа"),
            (25, "часов"),
            (101, "час"),
            (111, "часов"),
        ] {
            assert_eq!(
                message("date.hours", json!({"count":count})),
                format!("{count} {expected} назад")
            );
        }
        assert_eq!(age("date.hours", 1), "1 час назад");
        assert_eq!(age("date.hours", 1), "1 час назад");
        assert_eq!(current(|m| m.ages.len()), 1);
        load("es-419", false).unwrap();
        assert!(current(|m| m.ages.is_empty()));
        assert_eq!(age("date.hours", 1), "1 hour ago");
        assert_eq!(tr("nav.mods"), "Mods");
        assert_eq!(message("date.hours", json!({"count":1})), "1 hour ago");
    }
}
