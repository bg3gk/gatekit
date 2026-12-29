use super::super::{container_ui::copy, reaction};
use super::{Error, Result, Scope, Ui, identity};
use gatekit_sdk::inapi::{
    UI_FIND_MAX_MATCHES, UI_MAX_NODES, UI_MAX_TEXT, UI_TEXT_BUDGET, UiBatch, UiKey, UiNode,
    UiQuery, UiVisibility,
};
use std::collections::BTreeMap;

pub(super) mod field;
mod find;
mod hotbar;
pub(in crate::player::inapi) mod items;
mod tabs;
use super::action::TabIdentity;

const MAX_ROUTES: usize = 8192;
const DEPTH: usize = 64;

#[derive(Clone, Copy)]
struct Step {
    parent: Option<u64>,
    index: u32,
    cookie: u64,
}
#[derive(Clone, Copy, PartialEq, Eq)]
struct Epoch {
    scope: Scope,
    collection: u64,
    changes: u64,
}

pub(super) struct Tree {
    epoch: Option<Epoch>,
    generation: u64,
    revision: u64,
    routes: Vec<Step>,
    tabs: BTreeMap<u64, TabIdentity>,
    models: BTreeMap<u64, items::Model>,
    positions: BTreeMap<(Option<u64>, u32), u64>,
}
impl Tree {
    pub(super) const fn new() -> Self {
        Self {
            epoch: None,
            generation: 0,
            revision: 0,
            routes: Vec::new(),
            tabs: BTreeMap::new(),
            models: BTreeMap::new(),
            positions: BTreeMap::new(),
        }
    }

    fn begin(&mut self, epoch: Epoch, session: u64, query: &UiQuery) -> Result<()> {
        self.revision = self.revision.checked_add(1).ok_or(Error::Capacity)?;
        // A match can require its entire route. Rotate before issuing any
        // keys in the response. An exact read never needs another route.
        let reserve = match query {
            UiQuery::Find(_) => UI_FIND_MAX_MATCHES * DEPTH,
            UiQuery::Read { .. }
            | UiQuery::Items { .. }
            | UiQuery::Item { .. }
            | UiQuery::Slot { .. } => 0,
            _ => UI_MAX_NODES,
        };
        if self.epoch != Some(epoch) || self.routes.len() + reserve > MAX_ROUTES {
            self.generation = if self.generation == 0 {
                session
            } else {
                self.generation.checked_add(1).ok_or(Error::Capacity)?
            };
            self.epoch = Some(epoch);
            self.routes.clear();
            self.tabs.clear();
            self.models.clear();
            self.positions.clear();
        }
        Ok(())
    }

    fn issue(&mut self, parent: Option<u64>, index: u32, cookie: u64) -> Result<UiKey> {
        let position = (parent, index);
        let id = if let Some(&id) = self.positions.get(&position)
            && self.routes[id as usize - 1].cookie == cookie
        {
            id
        } else {
            if self.routes.len() == MAX_ROUTES {
                return Err(Error::Capacity);
            }
            self.routes.push(Step {
                parent,
                index,
                cookie,
            });
            let id = self.routes.len() as u64;
            self.positions.insert(position, id);
            id
        };
        Ok(UiKey {
            generation: self.generation,
            id,
            player: 0,
        })
    }

    fn route(&self, key: UiKey) -> Result<Vec<Step>> {
        if key.generation != self.generation || self.epoch.is_none() {
            return Err(Error::Stale);
        }
        let mut id = Some(key.id);
        let mut steps = Vec::new();
        while let Some(next) = id {
            if steps.len() == DEPTH {
                return Err(Error::Capacity);
            }
            let step = self
                .routes
                .get(next.checked_sub(1).ok_or(Error::Invalid)? as usize)
                .ok_or(Error::Stale)?;
            if self.positions.get(&(step.parent, step.index)) != Some(&next) {
                return Err(Error::Stale);
            }
            steps.push(*step);
            id = step.parent;
        }
        Ok(steps)
    }

    fn resolve(&mut self, ui: &Ui, key: UiKey) -> Result<(usize, Option<u64>)> {
        self.visit(ui, key, |_| {})
    }

    fn visit(
        &mut self,
        ui: &Ui,
        key: UiKey,
        mut record: impl FnMut(usize),
    ) -> Result<(usize, Option<u64>)> {
        self.follow(key, ui.root(), |current, index| {
            // SAFETY: start at the current root and follow only current children.
            let (count, child) = unsafe { ui.visual_slots(current)? };
            if index >= count {
                return Err(Error::Stale);
            }
            let node = unsafe { child(current, index) };
            if node == 0 {
                return Err(Error::Stale);
            }
            let cookie = unsafe { identity::visual(ui, node, false)? };
            record(node);
            Ok((node, cookie))
        })
    }

    /// Never resolve against a saved pointer or a new collection at an old index.
    pub(super) fn action_path(&mut self, ui: &Ui, scope: Scope, key: UiKey) -> Result<Vec<usize>> {
        let epoch = Epoch {
            scope,
            collection: identity::collection(ui)?,
            changes: identity::changes(),
        };
        if self.epoch != Some(epoch) || key.player != 0 {
            return Err(Error::Stale);
        }
        let mut path = Vec::new();
        self.visit(ui, key, |node| path.push(node))?;
        if identity::changes() != epoch.changes {
            return Err(Error::Changed);
        }
        Ok(path)
    }

    fn follow(
        &mut self,
        key: UiKey,
        mut current: usize,
        mut child: impl FnMut(usize, u32) -> Result<(usize, u64)>,
    ) -> Result<(usize, Option<u64>)> {
        let route = self.route(key)?;
        for step in route.iter().rev() {
            match child(current, step.index) {
                Ok((node, cookie)) if cookie == step.cookie => current = node,
                Err(Error::Stale) | Ok(_) => {
                    self.positions.remove(&(step.parent, step.index));
                    return Err(Error::Stale);
                }
                Err(e) => return Err(e),
            }
        }
        Ok((current, route[0].parent))
    }

    pub(super) fn sample(&mut self, ui: &Ui, scope: Scope, query: UiQuery) -> Result<UiBatch> {
        let epoch = Epoch {
            scope,
            collection: identity::collection(ui)?,
            changes: identity::changes(),
        };
        // Process creation time only seeds the first generation. All later
        // rotations advance the counter, even if the same world returns.
        let seed = if self.generation == 0 {
            reaction::session()?
        } else {
            self.generation
        };
        self.begin(epoch, seed, &query)?;
        let mut batch = UiBatch {
            items: None,
            slot: None,
            revision: self.revision,
            ui_micros: 0,
            queue_micros: 0,
            next: None,
            complete: true,
            nodes: Vec::new(),
        };
        let mut budget = UI_TEXT_BUDGET;
        match query {
            UiQuery::Find(ref filter) => self.find(ui, filter, &mut batch)?,
            UiQuery::Slot { owner, bar, index } => self.slot(ui, owner, bar, index, &mut batch)?,
            UiQuery::Tabs { panel } => self.tabs(ui, panel, &mut batch, &mut budget)?,
            UiQuery::Items {
                owner,
                generation,
                offset,
            } => self.items(ui, owner, generation, offset, None, &mut batch)?,
            UiQuery::Item { key } => self.items(
                ui,
                key.owner,
                key.generation,
                key.index,
                Some(key.uuid),
                &mut batch,
            )?,
            UiQuery::Read { key } => {
                let (node, parent) = self.resolve(ui, key)?;
                // SAFETY: resolved on the owning UI thread in this traversal.
                let mut row =
                    unsafe { describe(ui, node, key, parent, &mut budget, &mut batch.complete)? };
                if row.parent.is_some()
                    && let Some(kind) = &row.type_name
                {
                    // SAFETY: type and node come from the same locked traversal.
                    row.field = unsafe { field::read(ui, node, kind)? };
                }
                batch.nodes.push(row);
            }
            _ => {
                let (root, parent, offset) = match query {
                    UiQuery::Children { key, offset } => {
                        (self.resolve(ui, key)?.0, Some(key.id), offset)
                    }
                    _ => (ui.root(), None, 0),
                };
                // SAFETY: root is either ContentRoot or a freshly resolved visual.
                let (n, child) = unsafe { ui.visual_slots(root)? };
                if offset > n {
                    return Err(Error::Invalid);
                }
                let end = n.min(offset.saturating_add(UI_MAX_NODES as u32));
                if end < n {
                    batch.complete = false;
                    if parent.is_some() {
                        batch.next = Some(end);
                    }
                }
                let mut seen = [0; UI_MAX_NODES];
                for i in offset..end {
                    // SAFETY: i is in the verified visual range. No collection
                    // indices, stale pointers or model rows enter this path.
                    let visual = unsafe { child(root, i) };
                    if visual == 0 {
                        batch.complete = false;
                        continue;
                    }
                    let cookie = match unsafe { identity::visual(ui, visual, true) } {
                        Ok(id) => id,
                        Err(Error::Unavailable | Error::Capacity) => {
                            batch.complete = false;
                            continue;
                        }
                        Err(e) => return Err(e),
                    };
                    if seen[..batch.nodes.len()].contains(&cookie) {
                        return Err(Error::Ambiguous);
                    }
                    seen[batch.nodes.len()] = cookie;
                    let key = self.issue(parent, i, cookie)?;
                    let row = unsafe {
                        describe(ui, visual, key, parent, &mut budget, &mut batch.complete)?
                    };
                    batch.nodes.push(row);
                }
            }
        }
        if epoch.changes != identity::changes() {
            return Err(Error::Changed);
        }
        if !batch.valid(&query) {
            return Err(Error::Ambiguous);
        }
        Ok(batch)
    }
}

fn role(kind: &str) -> Option<&'static str> {
    Some(match kind {
        "Button" | "ls.LSButton" | "RepeatButton" => "button",
        "ToggleButton" | "ls.LSToggleButton" => "toggle",
        "TextBlock" => "text",
        kind if field::is_text_box(kind) => "textbox",
        "CheckBox" => "checkbox",
        "RadioButton" | "ls.LSRadioButton" => "radio",
        "ComboBox" => "combobox",
        "ListBox" | "ListView" | "ItemsControl" => "list",
        "ListBoxItem" | "ListViewItem" => "listitem",
        "Image" => "image",
        "Slider" => "slider",
        "ScrollViewer" => "scroll",
        "Grid" | "Border" | "StackPanel" | "DockPanel" | "Canvas" | "WrapPanel" => "container",
        _ => return None,
    })
}

pub(super) fn visibility(value: u32) -> Option<UiVisibility> {
    match value {
        0 => Some(UiVisibility::Collapsed),
        1 => Some(UiVisibility::Hidden),
        2 => Some(UiVisibility::Visible),
        _ => None,
    }
}

#[cfg(test)]
mod tests;

/// # Safety
/// node belongs to the current locked traversal.
unsafe fn describe(
    ui: &Ui,
    node: usize,
    key: UiKey,
    parent: Option<u64>,
    budget: &mut usize,
    complete: &mut bool,
) -> Result<UiNode> {
    let mut text = |s: String| {
        if s.len() > UI_MAX_TEXT || s.len() > *budget {
            *complete = false;
            None
        } else {
            *budget -= s.len();
            Some(s)
        }
    };
    let kind = unsafe { ui.class_name(node)? };
    let role = if parent.is_none() {
        Some("surface")
    } else {
        role(&kind)
    };
    let mut row = UiNode {
        tab: None,
        field: None,
        key,
        parent,
        name: None,
        type_name: text(kind),
        role: role.and_then(|s| text(s.to_owned())),
        visibility: None,
        visible: None,
        enabled: None,
        children: Some(unsafe { ui.visual_slots(node)? }.0),
    };
    if let Some(fe) = unsafe { ui.framework(node)? } {
        if let Some(name) =
            unsafe { ui.with_name(fe, UI_MAX_TEXT, |s| String::from_utf8_lossy(s).into_owned()) }
        {
            row.name = text(name);
        } else {
            *complete = false;
        }
        row.enabled = Some(unsafe { ui.enabled(fe) });
        row.visible = Some(unsafe { ui.visible(fe) });
        let property = unsafe { ui.prop(fe, ui.peer(0x6203588, 0x5f7a278), 4)? };
        row.visibility = visibility(u32::from_le_bytes(copy(property, 0)?));
    }
    Ok(row)
}
