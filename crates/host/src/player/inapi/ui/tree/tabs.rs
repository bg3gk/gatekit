use super::super::action;
use super::*;

impl Tree {
    pub(in crate::player::inapi::ui) fn tab_identity(&self, key: UiKey) -> Option<TabIdentity> {
        (key.generation == self.generation)
            .then(|| self.tabs.get(&key.id).cloned())
            .flatten()
    }

    // A previous visual-only query must never authorize a new binding.
    // Allocate a fresh id when a visual gains or changes semantic identity.
    pub(super) fn issue_tab(
        &mut self,
        parent: u64,
        index: u32,
        cookie: u64,
        identity: TabIdentity,
    ) -> Result<UiKey> {
        let position = (Some(parent), index);
        if let Some(&id) = self.positions.get(&position)
            && self.tabs.get(&id) != Some(&identity)
        {
            self.positions.remove(&position);
        }
        let key = self.issue(Some(parent), index, cookie)?;
        self.tabs.insert(key.id, identity);
        Ok(key)
    }

    pub(super) fn tabs(
        &mut self,
        ui: &Ui,
        panel: UiKey,
        batch: &mut UiBatch,
        budget: &mut usize,
    ) -> Result<()> {
        let (root, parent) = self.resolve(ui, panel)?;
        if parent.is_some() {
            return Err(Error::Unavailable);
        }
        for row in action::tabs::read(ui, root)? {
            if row.path.is_empty() || row.path.len() >= DEPTH {
                return Err(Error::Capacity);
            }
            let mut path = vec![root];
            let mut key = panel;
            let mut parent = panel.id;
            for (i, &index) in row.path.iter().enumerate() {
                // SAFETY: descend from the verified live surface, and
                // create cookies only on verified visual routes.
                let (node, cookie) = unsafe {
                    let current = *path.last().ok_or(Error::Stale)?;
                    let (n, child) = ui.visual_slots(current)?;
                    if index >= n {
                        return Err(Error::Changed);
                    }
                    let node = child(current, index);
                    if node == 0 {
                        return Err(Error::Changed);
                    }
                    (node, identity::visual(ui, node, true)?)
                };
                path.push(node);
                parent = key.id;
                key = if i + 1 == row.path.len() {
                    if node != row.node {
                        return Err(Error::Changed);
                    }
                    self.issue_tab(parent, index, cookie, TabIdentity::from(&row))?
                } else {
                    self.issue(Some(parent), index, cookie)?
                };
            }
            let mut visual =
                unsafe { describe(ui, row.node, key, Some(parent), budget, &mut batch.complete)? };
            let mut tab = row.tab;
            tab.available &= action::interactive(ui, &path)?;
            visual.tab = Some(tab);
            batch.nodes.push(visual);
        }
        Ok(())
    }
}
