//! Walk realized visual slots in breadth-first order. A deep subtree on
//! an early page should not obscure shallow matches on later pages.
use super::*;
use gatekit_sdk::inapi::{UI_FIND_MAX_VISITS, UiFind};

trait Visual: Copy {
    fn children(self) -> Result<impl ExactSizeIterator<Item = Option<Self>>>;
    fn named(self, name: &str) -> Result<bool>;
    fn role(self) -> Result<Option<&'static str>>;
    fn cookie(self) -> Result<u64>;
    fn describe(
        self,
        key: UiKey,
        parent: Option<u64>,
        budget: &mut usize,
        complete: &mut bool,
    ) -> Result<UiNode>;
}

// SAFETY: constructed only from ContentRoot or a non-null visual child
// under the same lock. The iterator, node and vtable slot expire together.
#[derive(Clone, Copy)]
struct Live<'a>(&'a Ui, usize);

impl Visual for Live<'_> {
    fn children(self) -> Result<impl ExactSizeIterator<Item = Option<Self>>> {
        let (n, child) = unsafe { self.0.visual_slots(self.1)? };
        Ok((0..n).map(move |index| {
            let node = unsafe { child(self.1, index) };
            (node != 0).then_some(Self(self.0, node))
        }))
    }

    fn named(self, name: &str) -> Result<bool> {
        let Some(fe) = (unsafe { self.0.framework(self.1)? }) else {
            // Only a FrameworkElement has the Name property.
            return Ok(false);
        };
        Ok(unsafe { self.0.with_name(fe, name.len(), |s| s == name.as_bytes()) } == Some(true))
    }

    fn role(self) -> Result<Option<&'static str>> {
        Ok(role(&unsafe { self.0.class_name(self.1)? }))
    }

    fn cookie(self) -> Result<u64> {
        unsafe { identity::visual(self.0, self.1, true) }
    }

    fn describe(
        self,
        key: UiKey,
        parent: Option<u64>,
        budget: &mut usize,
        complete: &mut bool,
    ) -> Result<UiNode> {
        unsafe { describe(self.0, self.1, key, parent, budget, complete) }
    }
}

struct Link<V> {
    parent: usize,
    node: V,
    index: u32,
    key: Option<UiKey>,
}

impl<V: Visual> Link<V> {
    fn issue(&mut self, tree: &mut Tree, parent: Option<u64>) -> Result<UiKey> {
        if let Some(key) = self.key {
            return Ok(key);
        }
        let key = tree.issue(parent, self.index, self.node.cookie()?)?;
        self.key = Some(key);
        Ok(key)
    }
}

fn matches(node: impl Visual, page: bool, filter: &UiFind) -> Result<bool> {
    if !filter.name().is_empty() && !node.named(filter.name())? {
        return Ok(false);
    }
    if filter.role().is_empty() {
        return Ok(true);
    }
    let observed = if page { Some("surface") } else { node.role()? };
    Ok(observed == Some(filter.role()))
}

impl Tree {
    pub(super) fn find(&mut self, ui: &Ui, filter: &UiFind, batch: &mut UiBatch) -> Result<()> {
        self.search(Live(ui, ui.root()), filter, batch)
    }

    fn search<V: Visual>(&mut self, root: V, filter: &UiFind, batch: &mut UiBatch) -> Result<()> {
        // Retain one iterator per visited branch, never per advertised slot.
        // Entry zero (ContentRoot) has no public key and no parent.
        let mut branches = vec![(root.children()?.enumerate(), None::<Link<V>>, 0)];
        let mut current = 0;
        let mut visits = 0;
        let mut hits = 0;
        let mut budget = UI_TEXT_BUDGET;
        while let Some((slots, _, depth)) = branches.get_mut(current) {
            if slots.len() == 0 {
                current += 1;
                continue;
            }
            // Charge the slot before calling the getter, even for a null child.
            if visits == UI_FIND_MAX_VISITS {
                batch.complete = false;
                break;
            }
            visits += 1;
            let (index, child) = slots.next().ok_or(Error::Changed)?;
            let Some(node) = child else {
                batch.complete = false;
                continue;
            };
            let depth = *depth + 1;
            let page = current == 0;
            if page && !filter.page().is_empty() && !node.named(filter.page())? {
                continue;
            }
            let mut link = Link {
                parent: current,
                node,
                index: index as u32,
                key: None,
            };
            if matches(node, page, filter)? {
                // Bound failed identity attempts as well as successful rows.
                if hits == UI_FIND_MAX_MATCHES {
                    batch.complete = false;
                    break;
                }
                hits += 1;
                // Materialize only matching paths. Reuse shared prefixes
                // within this locked sample, never between observations.
                let row = (|| {
                    let mut route = [0; DEPTH];
                    let mut at = current;
                    for slot in route[..depth - 1].iter_mut().rev() {
                        *slot = at;
                        at = branches[at].1.as_ref().ok_or(Error::Internal)?.parent;
                    }
                    let mut parent = None;
                    for &index in &route[..depth - 1] {
                        let ancestor = branches[index].1.as_mut().ok_or(Error::Internal)?;
                        parent = Some(ancestor.issue(self, parent)?.id);
                    }
                    let key = link.issue(self, parent)?;
                    node.describe(key, parent, &mut budget, &mut batch.complete)
                })();
                match row {
                    Ok(row) => batch.nodes.push(row),
                    Err(Error::Unavailable | Error::Capacity) => batch.complete = false,
                    Err(e) => return Err(e),
                }
            }
            if filter.role() == "surface" {
                continue;
            }
            let children = node.children()?;
            if children.len() != 0 {
                if depth == DEPTH {
                    batch.complete = false;
                } else {
                    branches.push((children.enumerate(), Some(link), depth));
                }
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests;
