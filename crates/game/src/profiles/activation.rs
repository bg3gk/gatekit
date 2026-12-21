//! A single bounded receipt per profile, separate from eligibility at the
//! next launch. Session identity comes from the launcher, not package code.
use super::*;
use crate::player::{self, Ready};
use std::os::windows::fs::OpenOptionsExt;
use windows_sys::Win32::Storage::FileSystem::{
    FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_DELETE, FILE_SHARE_READ,
};

#[derive(Serialize, Deserialize, Debug)]
pub struct Activation {
    pub profile_id: String,
    pub launch: String,
    pub build: u32,
    pub renderer: String,
    pub image: String,
    pub expected: Vec<(String, String)>,
    pub approved: bool,
    pub diagnostic: Option<String>,
    #[serde(flatten)]
    pub ready: Ready,
}

pub(crate) fn digest(renderer: &str) -> io::Result<&'static str> {
    player::renderer_digest(Path::new(match renderer {
        "dx11" => "bg3_dx11.exe",
        "vulkan" => "bg3.exe",
        _ => return Err(fail("Unknown renderer")),
    }))
}

// A catalog refresh can overlap the next launch. Allow the launcher to
// replace the previous receipt while this handle reads its stable contents.
fn snapshot(path: &Path) -> io::Result<File> {
    let file = File::options()
        .read(true)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_DELETE)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)?;
    crate::validate_private_handle(&file, path)?;
    Ok(file)
}

impl Activation {
    pub(crate) fn new(
        ready: Ready,
        launch: &str,
        renderer: &str,
        profile: &str,
        expected: &[(String, String)],
        error: Option<&io::Error>,
    ) -> io::Result<Self> {
        Ok(Self {
            profile_id: profile.into(),
            launch: launch.into(),
            build: player::BUILD,
            renderer: renderer.into(),
            image: digest(renderer)?.into(),
            expected: expected.to_vec(),
            approved: error.is_none(),
            diagnostic: error.map(ToString::to_string),
            ready,
        })
    }

    /// Corrupt, incomplete or copied records do not describe this workspace.
    pub fn read(root: &Path) -> Option<Self> {
        let state = root.join("GateKit/Player");
        let _route = player::hold_route(&state).ok()?;
        let file = snapshot(&state.join("last-run.json")).ok()?;
        if file.metadata().ok()?.len() > 8 << 20 {
            return None;
        }
        let record: Self = serde_json::from_reader(io::BufReader::new(file)).ok()?;
        (record.profile_id == player::inspector_profile_id(root).ok()?).then_some(record)
    }

    pub fn matches_image(&self, renderer: &str) -> bool {
        self.renderer == renderer
            && self.build == player::BUILD
            && digest(renderer).is_ok_and(|digest| digest == self.image)
    }

    /// Compare the receipt with the independent plan pinned by the launcher.
    /// Never resolve any path supplied by a stored receipt or plan.
    fn matches_plan(&self, view: &Path) -> io::Result<bool> {
        let token = &self.ready.session;
        if token.len() != 32 || !token.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Ok(false);
        }
        let state = view.join("GateKit/Player");
        let _route = player::hold_route(&state)?;
        let file = snapshot(&state.join(format!("{token}.plan")))?;
        if file.metadata()?.len() > 4 << 20 {
            return Ok(false);
        }
        let plan: player::Plan = serde_json::from_reader(io::BufReader::new(file))?;
        Ok(plan.state == state
            && plan.session == *token
            && plan.startup.profile_id == self.profile_id
            && plan.selected == self.expected
            && plan.exe.parent() == Some(view.join("Game/bin").as_path())
            && player::renderer_digest(&plan.exe)? == self.image)
    }

    pub fn current(&self, root: &Path) -> bool {
        view(root).is_ok_and(|view| {
            crate::launch::status(&view).is_ok_and(|live| self.confirmed_in(&view, &live))
        })
    }

    pub(super) fn confirmed_in(&self, view: &Path, live: &Value) -> bool {
        self.confirmed(live) && self.matches_plan(view).unwrap_or(false)
    }

    /// The status resolver has verified process creation, executable identity,
    /// the workspace, and the launcher's immutable session record.
    fn confirmed(&self, live: &Value) -> bool {
        self.approved
            && self.diagnostic.is_none()
            && matches!(live["state"].as_str(), Some("running" | "menu"))
            && self.matches_image(live["renderer"].as_str().unwrap_or_default())
            && live["session"] == self.launch
            && live["pid"] == self.ready.pid
            && live["player_session"] == self.ready.session
            && self
                .ready
                .verify(self.ready.pid, &self.ready.session, &self.expected)
                .is_ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture() -> io::Result<PathBuf> {
        let parent = Path::new(env!("CARGO_MANIFEST_DIR"))
            .ancestors()
            .nth(2)
            .unwrap()
            .join(env::var_os("CARGO_TARGET_DIR").unwrap_or_else(|| "target".into()));
        let dir = profile::resolve(&parent)?.join(format!("receipt-{}", profile::unique()?));
        fs::create_dir(&dir)?;
        Ok(dir)
    }

    #[test]
    fn catalog_snapshot_allows_atomic_replacement() -> io::Result<()> {
        let dir = fixture()?;
        let path = dir.join("last-run.json");
        write_json(&path, &"previous")?;
        let previous = snapshot(&path)?;
        let result = write_json(&path, &"new");
        assert_eq!(serde_json::from_reader::<_, String>(previous)?, "previous");
        if result.is_ok() {
            assert_eq!(
                serde_json::from_reader::<_, String>(snapshot(&path)?)?,
                "new"
            );
        }
        assert_eq!(profile::resolve(&dir)?, dir);
        crate::validate_tree(&dir, true)?;
        fs::remove_dir_all(&dir)?;
        result
    }

    #[test]
    fn an_old_launch_changed_image_or_different_package_cannot_confirm_a_session() {
        let host = Ready {
            session: "token".into(),
            pid: 123,
            achievements_status: String::new(),
            loaded: vec!["demo/one".into()],
            sha256: vec!["ab".repeat(32)],
            errors: vec![],
            startup_error: None,
            sdl_entry_unix_us: 1,
            first_poll_unix_us: 2,
        };
        let live = json!({"session":"launch","pid":123,"player_session":"token","renderer":"dx11","state":"running"});
        let mut record = Activation::new(
            host,
            "launch",
            "dx11",
            "profile",
            &[("demo/one".into(), "ab".repeat(32))],
            None,
        )
        .unwrap();
        assert!(record.confirmed(&live));
        for field in ["session", "pid", "player_session", "renderer", "state"] {
            let mut changed = live.clone();
            changed[field] = json!("different");
            assert!(!record.confirmed(&changed));
        }
        record.approved = false;
        assert!(!record.confirmed(&live));
        record.approved = true;
        record.expected[0].1 = "cd".repeat(32);
        assert!(!record.confirmed(&live));
        record.expected[0].1 = "ab".repeat(32);
        record.image = digest("vulkan").unwrap().into();
        assert!(!record.confirmed(&live));
        record.image = digest("dx11").unwrap().into();
        record.build += 1;
        assert!(!record.confirmed(&live));
    }

    #[test]
    fn developer_access_belongs_to_one_explicit_launch() -> io::Result<()> {
        use gatekit_session::inspector::{Channel, identify};
        let dir = fixture()?;
        let state = dir.join("GateKit/Player");
        let mods = dir.join("GateKitMods");
        fs::create_dir_all(&state)?;
        fs::create_dir(&mods)?;
        for renderer in ["bg3_dx11.exe", "bg3.exe"] {
            let mut previous = None;
            for enabled in [true, false] {
                let mut plan = player::prepare(
                    dir.join("Game/bin").join(renderer),
                    state.clone(),
                    mods.clone(),
                    &[],
                )?;
                assert!(!plan.startup.developer);
                plan.startup.profile_id = "fixture".into();
                plan.startup.developer = enabled;
                let composition = identify(&plan, Channel::Composition)?;
                assert_ne!(previous.as_ref(), Some(&composition.session));
                previous = Some(composition.session);
                assert_eq!(identify(&plan, Channel::Developer).is_ok(), enabled);
            }
        }
        fs::remove_dir_all(dir)
    }

    #[test]
    fn a_consistent_receipt_still_requires_the_same_pinned_launch_plan() -> io::Result<()> {
        let dir = fixture()?;
        let state = dir.join("GateKit/Player");
        let mods = dir.join("GateKitMods");
        fs::create_dir_all(&state)?;
        fs::create_dir(&mods)?;
        let mut plan = player::prepare(dir.join("Game/bin/bg3_dx11.exe"), state, mods, &[])?;
        plan.startup.profile_id = "abc-1".into();
        plan.selected.push(("demo/one".into(), "ab".repeat(32)));
        write_json(&plan.file(), &plan)?;
        let host = Ready {
            session: plan.session.clone(),
            pid: 123,
            achievements_status: String::new(),
            loaded: vec!["demo/one".into()],
            sha256: vec!["ab".repeat(32)],
            errors: vec![],
            startup_error: None,
            sdl_entry_unix_us: 1,
            first_poll_unix_us: 2,
        };
        let live = json!({"session":"launch","pid":123,"player_session":plan.session,"renderer":"dx11","state":"menu"});
        let mut record = Activation::new(host, "launch", "dx11", "abc-1", &plan.selected, None)?;
        assert!(record.confirmed_in(&dir, &live));
        record.profile_id = "abc-2".into();
        assert!(!record.confirmed_in(&dir, &live));
        record.profile_id = "abc-1".into();
        record.ready.sha256[0] = "cd".repeat(32);
        record.expected[0].1 = "cd".repeat(32);
        assert!(record.confirmed(&live));
        assert!(!record.confirmed_in(&dir, &live));
        drop(plan);
        assert_eq!(profile::resolve(&dir)?, dir);
        crate::validate_tree(&dir, true)?;
        fs::remove_dir_all(dir)
    }
}
