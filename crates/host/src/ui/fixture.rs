//! Offline contract fixture with a base menu and an independently named add-on.
use super::*;

pub struct Menu {
    pub frame: u64,
    pub revision: u64,
    pub generation: u64,
    pub player: u32,
    pub mode: String,
    panels: BTreeSet<String>,
    pending: Option<String>,
}
impl Default for Menu {
    fn default() -> Self {
        Self {
            frame: 1,
            revision: 1,
            generation: 1,
            player: 0,
            mode: "keyboard_mouse".into(),
            panels: BTreeSet::new(),
            pending: None,
        }
    }
}
impl Menu {
    pub fn advance(&mut self) {
        self.frame += 1;
        if let Some(panel) = self.pending.take() {
            self.panels.insert(panel);
            self.revision += 1;
        }
    }
}
fn node(id: u64, parent: Option<u64>, role: &str, key: &str) -> Node {
    Node {
        id,
        parent,
        role: role.into(),
        key: Some(key.into()),
        text: None,
        command: None,
        command_parameter: None,
        parameter_binding: None,
        visible: Some(true),
        enabled: Some(true),
        selected: None,
        bounds: None,
        actions: BTreeSet::new(),
    }
}
impl Adapter for Menu {
    fn active_surface(&self, player: u32) -> Result<Snapshot, Failure> {
        if player != self.player {
            return Err(Failure::Missing);
        }
        self.snapshot()
    }
    fn snapshot(&self) -> Result<Snapshot, Failure> {
        let surface = Surface {
            profile: "fixture".into(),
            process_instance: "offline-fixture".into(),
            build: "contract-fixture-v1".into(),
            surface: "menu".into(),
            player: self.player,
            input_mode: self.mode.clone(),
            generation: self.generation,
        };
        let mut nodes = vec![
            node(1, None, "Menu", "base.menu"),
            node(2, Some(1), "Button", "base.settings"),
            node(3, Some(1), "Group", "mod.tools"),
            node(4, Some(3), "Button", "mod.journal"),
        ];
        for index in [1, 3] {
            nodes[index].actions.insert("activate".into());
        }
        for (id, key) in [(5, "base.settings.panel"), (6, "mod.journal.panel")] {
            if self.panels.contains(key) {
                nodes.push(node(id, Some(1), "Panel", key));
            }
        }
        Snapshot::new(
            surface,
            self.revision,
            self.frame,
            Authority::Fixture,
            None,
            nodes,
        )
    }
    fn apply_checked(&mut self, h: &Handle, action: &str) -> Result<(), Failure> {
        let tree = self.snapshot()?;
        let control = tree.inspect(h)?;
        if !control.actions.contains(action) {
            return Err(Failure::Unsupported(action.into()));
        }
        if self.pending.is_some() {
            return Err(Failure::Unsupported("fixture has a pending update".into()));
        }
        self.pending = Some(
            match control.key.as_deref() {
                Some("mod.journal") => "mod.journal.panel",
                Some("base.settings") => "base.settings.panel",
                _ => return Err(Failure::Missing),
            }
            .into(),
        );
        Ok(())
    }
}
