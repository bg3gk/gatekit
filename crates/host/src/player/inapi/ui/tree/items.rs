//! Steam 27290467. The effective ItemsSource is independent of presentation.
//! Retain only comparison data. Every dereference starts at a fresh owner.
use super::*;
use gatekit_sdk::inapi::{
    UI_MAX_ITEMS, UiItem, UiItemKey, UiItemScope, UiItemSource, UiItemVisual, UiItems, UiViewport,
    format_uuid,
};
pub(in crate::player::inapi::ui) mod viewport;

const MAX_MODELS: usize = 64;
const MAX_SLOTS: usize = 512;
const MAX_VISUALS: usize = 192;

#[derive(PartialEq, Eq)]
struct Binding {
    source: usize,
    context: usize,
    scope: UiItemScope,
    order: Vec<usize>,
}

pub(super) struct Model {
    binding: Binding,
    generation: u64,
    seen: BTreeMap<u32, ([u8; 16], u64, Option<u32>)>,
    indices: BTreeMap<[u8; 16], u32>,
}

impl Tree {
    pub(in crate::player::inapi::ui) fn bag(
        &mut self,
        ui: &Ui,
        list: usize,
        actor: usize,
        key: UiItemKey,
        check_key: bool,
    ) -> Result<(usize, Vec<super::super::action::movement::Entry>)> {
        use super::super::action::movement::Entry;
        // SAFETY: the caller resolves the live list on the predicate thread.
        let binding = unsafe { source(ui, list)? };
        let bag = ui.word(actor, 0x388)?;
        if binding.context != actor || ui.word(bag, 0)? != ui.peer(0x55ae550, 0x5599988) {
            return Err(Error::NotControlled);
        }
        let slots = ui.word(bag, 0xc0)?;
        if ui.word(slots, 0)? != ui.peer(0x55ae3d0, 0x5599840) {
            return Err(Error::Unavailable);
        }
        match binding.scope {
            UiItemScope::Source if binding.source == slots => {}
            UiItemScope::View => {
                let raw = order(slots, UiItemScope::Source)?;
                if !complete_view(&raw, &binding.order) {
                    return Err(Error::Unavailable);
                }
            }
            _ => return Err(Error::NotControlled),
        }
        let binding = if check_key {
            self.revision = self.revision.checked_add(1).ok_or(Error::Capacity)?;
            let model = self.bind(key.owner, binding, key.generation)?;
            let slot = *model
                .binding
                .order
                .get(key.index as usize)
                .ok_or(Error::Stale)?;
            model.check(key.index, &inventory(ui, slot)?, Some(key.uuid))?;
            &model.binding
        } else {
            &binding
        };
        let rows = binding
            .order
            .iter()
            .map(|&slot| {
                let row = inventory(ui, slot)?;
                Ok(Entry {
                    uuid: row.uuid,
                    count: row.count,
                    slot: row.slot.ok_or(Error::Unavailable)?,
                    instance: row.instance as usize,
                })
            })
            .collect::<Result<Vec<_>>>()?;
        Ok((ui.word(bag, 0x100)?, rows))
    }

    pub(in crate::player::inapi::ui) fn invalidate_bag(&mut self, actor: usize) {
        self.models
            .retain(|_, model| model.binding.context != actor);
    }

    fn bind(&mut self, owner: UiKey, binding: Binding, expected: u64) -> Result<&mut Model> {
        if !self.models.contains_key(&owner.id) && self.models.len() >= MAX_MODELS {
            self.models.clear();
        }
        let model = self.models.entry(owner.id);
        let current = match model {
            std::collections::btree_map::Entry::Occupied(entry)
                if entry.get().binding == binding =>
            {
                entry.into_mut()
            }
            other => {
                let mut unique = std::collections::BTreeSet::new();
                if !binding.order.iter().all(|slot| unique.insert(*slot)) {
                    if let std::collections::btree_map::Entry::Occupied(entry) = other {
                        entry.remove();
                    }
                    return Err(Error::Ambiguous);
                }
                other
                    .insert_entry(Model {
                        binding,
                        generation: self.revision,
                        seen: BTreeMap::new(),
                        indices: BTreeMap::new(),
                    })
                    .into_mut()
            }
        };
        if expected != 0 && current.generation != expected {
            return Err(Error::Stale);
        }
        Ok(current)
    }

    pub(super) fn items(
        &mut self,
        ui: &Ui,
        owner: UiKey,
        expected: u64,
        offset: u32,
        uuid: Option<[u8; 16]>,
        batch: &mut UiBatch,
    ) -> Result<()> {
        let list = self.resolve(ui, owner)?.0;
        let (items, _) = self.read_items(ui, list, owner, expected, offset, uuid)?;
        let end = offset + items.rows.len() as u32;
        if uuid.is_none() && items.total.is_some_and(|total| end < total) {
            batch.complete = false;
            batch.next = Some(end);
        }
        batch.items = Some(items);
        Ok(())
    }

    fn read_items(
        &mut self,
        ui: &Ui,
        list: usize,
        owner: UiKey,
        expected: u64,
        offset: u32,
        uuid: Option<[u8; 16]>,
    ) -> Result<(UiItems, bool)> {
        // SAFETY: current visual from the locked ContentRoot traversal.
        let binding = unsafe { source(ui, list) };
        let binding = match binding {
            Ok(binding) => binding,
            Err(e) => {
                self.models.remove(&owner.id);
                return Err(if expected != 0 { Error::Stale } else { e });
            }
        };
        let model = self.bind(owner, binding, expected)?;
        let total = model.binding.order.len() as u32;
        let range = range(offset, total, uuid.is_some())?;
        let mut rows = Vec::with_capacity(range.len());
        for i in range.clone() {
            let slot = model.binding.order[i as usize];
            let item = inventory(ui, slot)?;
            if let Err(e) = model.check(i, &item, uuid) {
                if e == Error::Changed {
                    self.models.remove(&owner.id);
                    return Err(Error::Stale);
                }
                return Err(e);
            }
            rows.push(UiItem {
                key: UiItemKey {
                    owner,
                    generation: model.generation,
                    index: i,
                    uuid: item.uuid,
                },
                count: item.count,
                slot: item.slot,
                visual: UiItemVisual::Unknown,
                viewport: UiViewport::Unknown,
            });
        }
        // SAFETY: this callback still owns the same list. Presentation loss
        // must not turn a successful model read into an absence claim.
        let mut scrollable = false;
        if !rows.is_empty()
            && let Ok(map) = unsafe { containers(ui, list) }
        {
            if let Some(&(_, presenter)) = map.values().next() {
                scrollable = presenter != 0
                    && map.values().all(|&(_, p)| p == presenter)
                    // SAFETY: the traversal verified a common live presenter.
                    && unsafe { ui.visible(presenter) && ui.enabled(presenter) }
                    && viewport::size(presenter).is_ok();
            }
            for (row, i) in rows.iter_mut().zip(range.clone()) {
                if let Some(&(node, presenter)) = map.get(&model.binding.order[i as usize]) {
                    // SAFETY: containers checked this row and its live ancestry.
                    let id = unsafe { identity::visual(ui, node, true) }.ok();
                    row.visual = UiItemVisual::Present(id);
                    row.viewport = unsafe { viewport::read(ui, node, presenter) }
                        .unwrap_or(UiViewport::Unknown);
                } else {
                    row.visual = UiItemVisual::Unrealized;
                }
            }
        }
        Ok((
            UiItems {
                owner,
                generation: model.generation,
                source: UiItemSource::Inventory,
                scope: model.binding.scope,
                total: Some(total),
                rows,
            },
            scrollable,
        ))
    }

    pub(in crate::player::inapi::ui) fn reveal(
        &mut self,
        ui: &Ui,
        list: usize,
        key: UiItemKey,
    ) -> Result<Reveal> {
        // A rebind detected by an action must invalidate older cursors too.
        self.revision = self.revision.checked_add(1).ok_or(Error::Capacity)?;
        let (page, scrollable) = self.read_items(
            ui,
            list,
            key.owner,
            key.generation,
            key.index,
            Some(key.uuid),
        )?;
        let row = page.rows.first().ok_or(Error::Stale)?;
        let model = self.models.get(&key.owner.id).ok_or(Error::Stale)?;
        let slot = model.binding.order[key.index as usize];
        if !scrollable {
            return Err(Error::Unavailable);
        }
        Ok(Reveal {
            context: model.binding.context,
            source: model.binding.source,
            scope: model.binding.scope,
            slot,
            inside: viewport::inside(row.visual, row.viewport)?,
        })
    }
}

// Local to one owner callback. All pointer fields are comparison tokens.
pub(in crate::player::inapi::ui) struct Reveal {
    context: usize,
    source: usize,
    scope: UiItemScope,
    slot: usize,
    inside: bool,
}

impl Reveal {
    pub(in crate::player::inapi::ui) fn verify(
        self,
        ui: &Ui,
        actor: usize,
    ) -> Result<(usize, bool)> {
        if self.context != actor || !owned(ui, actor, &self)? {
            return Err(Error::NotControlled);
        }
        Ok((self.slot, self.inside))
    }
}

// ck:543, 545, 606. A mod can bind another actor's slots while retaining
// the correct CharacterPanel DataContext. Require actual bag membership.
fn owned(ui: &Ui, actor: usize, binding: &Reveal) -> Result<bool> {
    let bags = ui.word(actor, 0x1e8)?;
    let header = copy::<16>(bags, 0x18)?;
    let data = usize::from_le_bytes(header[..8].try_into().unwrap());
    let count = u32::from_le_bytes(header[8..12].try_into().unwrap());
    let capacity = u32::from_le_bytes(header[12..].try_into().unwrap());
    if count > capacity || count > 8 {
        return Err(Error::Capacity);
    }
    let mut matches = 0;
    for i in 0..count {
        let bag = ui.word(data, i as usize * 8)?;
        if ui.word(bag, 0)? != ui.peer(0x55ae550, 0x5599988) {
            return Err(Error::Unavailable);
        }
        let slots = ui.word(bag, 0xc0)?;
        if binding.scope == UiItemScope::Source {
            matches += usize::from(slots == binding.source);
        } else if ui.word(slots, 0)? == ui.peer(0x55ae3d0, 0x5599840) {
            matches += order(slots, UiItemScope::Source)?
                .iter()
                .filter(|&&x| x == binding.slot)
                .count();
        } else {
            return Err(Error::Unavailable);
        }
    }
    Ok(matches == 1)
}

fn range(first: u32, total: u32, one: bool) -> Result<std::ops::Range<u32>> {
    if one && first >= total {
        return Err(Error::Stale);
    }
    if first > total {
        return Err(Error::Invalid);
    }
    Ok(first..total.min(first.saturating_add(if one { 1 } else { UI_MAX_ITEMS as u32 })))
}

// ck:748–749 and ck:547–548. A single bounded copy compares the order
// exactly, including changes outside this page. Decode only requested rows.
unsafe fn source(ui: &Ui, list: usize) -> Result<Binding> {
    if unsafe { ui.class_name(list)? } != "ListBox" {
        return Err(Error::Unavailable);
    }
    let property = unsafe { ui.prop(list, ui.peer(0x6203be0, 0x5f7a8d0), 8)? };
    let source = ui.word(property, 0)?;
    let table = source_table(source, |ptr| ui.word(ptr, 0))?;
    let scope = if table == ui.peer(0x55ae3d0, 0x5599840) {
        UiItemScope::Source
    } else if table == ui.peer(0x55a4f00, 0x5590330) {
        UiItemScope::View
    } else {
        return Err(Error::Unavailable);
    };
    let order = order(source, scope)?;
    if scope == UiItemScope::View && ui.word(order[0], 0)? != ui.peer(0x55ae5c8, 0x5599a08) {
        return Err(Error::Unavailable);
    }
    let context = unsafe { ui.data_context(list)? };
    Ok(Binding {
        source,
        context,
        scope,
        order,
    })
}

fn complete_view(raw: &[usize], view: &[usize]) -> bool {
    let mut members = raw
        .iter()
        .copied()
        .collect::<std::collections::BTreeSet<_>>();
    members.len() == raw.len() && raw.len() == view.len() && view.iter().all(|p| members.remove(p))
}

pub(in crate::player::inapi) fn order(source: usize, scope: UiItemScope) -> Result<Vec<usize>> {
    let header = copy::<16>(source, 0x18)?;
    let data = usize::from_le_bytes(header[..8].try_into().unwrap());
    let count = u32::from_le_bytes(header[8..12].try_into().unwrap());
    let capacity = u32::from_le_bytes(header[12..].try_into().unwrap());
    check_size(scope, count, capacity)?;
    let mut raw = vec![0u8; count as usize * 8];
    if count != 0
        && (data < 65536
            || data.checked_add(raw.len()).is_none()
            || !crate::player::world::local(data, &mut raw))
    {
        return Err(Error::Unavailable);
    }
    let order = raw
        .as_chunks::<8>()
        .0
        .iter()
        .map(|x| usize::from_le_bytes(*x))
        .collect::<Vec<_>>();
    Ok(order)
}

fn source_table(source: usize, read: impl FnOnce(usize) -> Result<usize>) -> Result<usize> {
    if source == 0 {
        return Err(Error::Unavailable);
    }
    read(source)
}

fn check_size(scope: UiItemScope, count: u32, capacity: u32) -> Result<()> {
    if count > capacity || count as usize > MAX_SLOTS {
        return Err(Error::Capacity);
    }
    // ObservableCollection<T> alone cannot prove the projected row type.
    if count == 0 && scope == UiItemScope::View {
        return Err(Error::Unavailable);
    }
    Ok(())
}

pub(in crate::player::inapi) struct Inventory {
    pub(in crate::player::inapi) uuid: [u8; 16],
    pub(in crate::player::inapi) instance: u64,
    pub(in crate::player::inapi) count: u32,
    pub(in crate::player::inapi) slot: Option<u32>,
}

impl Model {
    fn check(&mut self, i: u32, row: &Inventory, expected: Option<[u8; 16]>) -> Result<()> {
        let identity = (row.uuid, row.instance, row.slot);
        if self.seen.get(&i).is_some_and(|old| *old != identity) {
            return Err(Error::Changed);
        }
        if expected.is_some_and(|uuid| uuid != row.uuid) {
            return Err(Error::Stale);
        }
        if self.indices.get(&row.uuid).is_some_and(|&index| index != i) {
            return Err(Error::Ambiguous);
        }
        self.indices.insert(row.uuid, i);
        self.seen.insert(i, identity);
        Ok(())
    }
}

pub(in crate::player::inapi) fn inventory(ui: &Ui, slot: usize) -> Result<Inventory> {
    if ui.word(slot, 0)? != ui.peer(0x55ae5c8, 0x5599a08) {
        return Err(Error::Unavailable);
    }
    let item = ui.word(slot, 0x48)?;
    if ui.word(item, 0)? != ui.peer(0x55a91c0, 0x5594600) || ui.word(item, 0x460)? != item {
        return Err(Error::Unavailable);
    }
    let index = u16::from_le_bytes(copy(slot, 0x68)?);
    let uuid = model_uuid(item)?;
    let count = i32::from_le_bytes(copy(item, 0x468)?);
    if count <= 0 {
        return Err(Error::Unavailable);
    }
    Ok(Inventory {
        uuid,
        instance: ui.word(item, 0xa8)? as u64,
        count: count as u32,
        slot: (index != u16::MAX).then_some(index as u32),
    })
}

pub(in crate::player::inapi) fn model_uuid(item: usize) -> Result<[u8; 16]> {
    let header = copy::<16>(item, 0x70)?;
    if u32::from_le_bytes(header[..4].try_into().unwrap()) != 36
        || header[7] != 0
        || u32::from_le_bytes(header[4..8].try_into().unwrap()) < 36
    {
        return Err(Error::Unavailable);
    }
    let text = copy::<37>(usize::from_le_bytes(header[8..].try_into().unwrap()), 0)?;
    let value = std::str::from_utf8(&text[..36]).map_err(|_| Error::Unavailable)?;
    let uuid = u128::from_str_radix(&value.replace('-', ""), 16)
        .map_err(|_| Error::Unavailable)?
        .to_be_bytes();
    if uuid == [0; 16] || text[36] != 0 || value != format_uuid(uuid) {
        return Err(Error::Unavailable);
    }
    Ok(uuid)
}

// Walk only the control template down to the container frontier. Never
// enter a row's own template or consume containers belonging to nested lists.
pub(in crate::player::inapi::ui) unsafe fn containers(
    ui: &Ui,
    list: usize,
) -> Result<BTreeMap<usize, (usize, usize)>> {
    // ck:1370. Do not call the initializing getter to observe an empty list.
    let generator = ui.word(list, 0x278)?;
    if generator == 0 || ui.word(generator, 0x18)? != list {
        return Err(Error::Unavailable);
    }
    // ck:1369 checks the attached item and the generator's owning host.
    let item: unsafe extern "C" fn(usize, usize) -> usize =
        unsafe { std::mem::transmute(ui.peer(0x46515d0, 0x46371b0)) };
    let mut pending = vec![(list, 0)];
    let mut remaining = MAX_VISUALS;
    let mut found = BTreeMap::new();
    while let Some((node, mut presenter)) = pending.pop() {
        if node != list {
            let kind = unsafe { ui.class_name(node)? };
            if kind == "ScrollContentPresenter" {
                if presenter != 0 {
                    return Err(Error::Ambiguous);
                }
                presenter = node;
            }
            if kind == "ListBoxItem" {
                let slot = unsafe { ui.data_context(node)? };
                // SAFETY: live list generator and actual ListBoxItem from
                // this template. Unset values are never dereferenced.
                if slot == 0 || unsafe { item(generator, node) } != slot {
                    return Err(Error::Changed);
                }
                if found.insert(slot, (node, presenter)).is_some() {
                    return Err(Error::Ambiguous);
                }
                continue;
            }
            if role(&kind) == Some("list") {
                continue;
            }
        }
        let (n, child) = unsafe { ui.visual_slots(node)? };
        remaining = remaining.checked_sub(n as usize).ok_or(Error::Capacity)?;
        for i in 0..n {
            let child = unsafe { child(node, i) };
            if child == 0 || ui.word(child, 0xa8)? != node {
                return Err(Error::Changed);
            }
            pending.push((child, presenter));
        }
    }
    if found.is_empty() {
        return Err(Error::Unavailable);
    }
    Ok(found)
}

#[cfg(test)]
mod tests {
    use super::*;
    fn binding(order: &[usize]) -> Binding {
        Binding {
            source: 1,
            context: 2,
            scope: UiItemScope::Source,
            order: order.to_vec(),
        }
    }
    #[test]
    fn complete_projection_may_reorder_but_never_hide_or_duplicate_slots() {
        assert!(complete_view(&[11, 12], &[12, 11]));
        assert!(!complete_view(&[11, 12], &[11]));
        assert!(!complete_view(&[11, 12], &[11, 11]));
        assert!(!complete_view(&[11, 12], &[11, 13]));
    }
    #[test]
    fn order_source_and_owner_bound_the_cursor() {
        let (mut tree, _, owner) = super::super::tests::pair();
        let old = tree.bind(owner, binding(&[10, 20]), 0).unwrap().generation;
        tree.revision += 1;
        assert_eq!(
            tree.bind(owner, binding(&[10, 20]), old)
                .unwrap()
                .generation,
            old
        );
        assert!(matches!(
            tree.bind(owner, binding(&[20, 10]), old),
            Err(Error::Stale)
        ));
        let next = tree.revision;
        tree.revision += 1;
        assert!(matches!(
            tree.bind(
                owner,
                Binding {
                    source: 3,
                    ..binding(&[20, 10])
                },
                next
            ),
            Err(Error::Stale)
        ));
        assert!(matches!(
            tree.bind(owner, binding(&[20, 20]), 0),
            Err(Error::Ambiguous)
        ));
        assert!(!tree.models.contains_key(&owner.id));
    }

    #[test]
    fn same_slot_cannot_alias_another_item_or_instance() {
        let (mut tree, _, owner) = super::super::tests::pair();
        let model = tree.bind(owner, binding(&[10, 20]), 0).unwrap();
        let mut row = Inventory {
            uuid: [1; 16],
            instance: 5,
            count: 1,
            slot: Some(7),
        };
        assert_eq!(model.check(0, &row, None), Ok(()));
        assert_eq!(model.check(1, &row, None), Err(Error::Ambiguous));
        assert_eq!(model.check(0, &row, Some([2; 16])), Err(Error::Stale));
        row.count = 2;
        assert_eq!(model.check(0, &row, Some(row.uuid)), Ok(()));
        row.slot = Some(8);
        assert_eq!(model.check(0, &row, Some(row.uuid)), Err(Error::Changed));
        row.slot = Some(7);
        row.instance += 1;
        assert_eq!(model.check(0, &row, Some(row.uuid)), Err(Error::Changed));
    }

    #[test]
    fn end_of_page_does_not_imply_presence() {
        assert_eq!(
            source_table(0, |_| panic!("missing model")),
            Err(Error::Unavailable)
        );
        assert_eq!(check_size(UiItemScope::Source, 0, 0), Ok(()));
        assert_eq!(check_size(UiItemScope::View, 0, 0), Err(Error::Unavailable));
        assert_eq!(
            check_size(UiItemScope::Source, 513, 1024),
            Err(Error::Capacity)
        );
        assert_eq!(check_size(UiItemScope::Source, 5, 4), Err(Error::Capacity));
        assert_eq!(range(0, 33, false), Ok(0..32));
        assert_eq!(range(32, 33, true), Ok(32..33));
        assert_eq!(range(33, 33, false), Ok(33..33));
        assert_eq!(range(33, 33, true), Err(Error::Stale));
        assert_eq!(range(u32::MAX, 33, false), Err(Error::Invalid));
    }
}
