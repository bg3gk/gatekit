//! Successful replies echo the exact query. This also binds an empty
//! children page to its parent and offset. Errors carry a single status byte.
use super::*;
mod items;
use items::{ITEM_SIZE, ITEMS_SIZE};

crate::__gatekit_record! {
    Header { revision: u64, queue_micros: u64, ui_micros: u64, next: u32, complete: u8, count: u8 }
}

crate::__gatekit_record! {
    State { parent: u64, children: u32, visibility: u8, visible: u8, enabled: u8 }
}

const TAG_SIZE: usize = 1;
const READ_SIZE: usize = TAG_SIZE + UiKey::SIZE;
const CHILDREN_SIZE: usize = READ_SIZE + size_of::<u32>();
const FIND_HEADER: usize = TAG_SIZE + 3;
const FIND_MAX: usize = FIND_HEADER + 3 * UI_MAX_TEXT;
const ROW: usize = UiKey::SIZE + State::SIZE + 3 * size_of::<u16>();
// Each realized Character Panel tab adds a length, flags and UUID.
const TAB_LIMIT: usize = 4;
const TAB_ROW: usize = ROW + 2 + 16;
#[doc(hidden)]
pub const UI_MAX_BYTES: usize =
    1 + CHILDREN_SIZE + Header::SIZE + UI_MAX_NODES * ROW + UI_TEXT_BUDGET;
// A search echoes longer filters but returns fewer rows.
const _: () = assert!(
    UI_MAX_TEXT <= u8::MAX as usize
        && FIND_MAX + UI_FIND_MAX_MATCHES * ROW <= CHILDREN_SIZE + UI_MAX_NODES * ROW
        && READ_SIZE + TAB_LIMIT * TAB_ROW <= CHILDREN_SIZE + UI_MAX_NODES * ROW
);

impl UiVisibility {
    pub(in crate::inapi) fn tag(value: Option<Self>) -> u8 {
        match value {
            None => 0,
            Some(Self::Visible) => 1,
            Some(Self::Hidden) => 2,
            Some(Self::Collapsed) => 3,
        }
    }

    pub(in crate::inapi) fn parse(tag: u8) -> Option<Option<Self>> {
        Some(match tag {
            0 => None,
            1 => Some(Self::Visible),
            2 => Some(Self::Hidden),
            3 => Some(Self::Collapsed),
            _ => return None,
        })
    }
}

impl UiKey {
    /// Check address shape. Only Host can verify ownership and lifetime.
    pub fn valid(self) -> bool {
        self.generation != 0 && self.id != 0
    }
}

impl UiQuery {
    /// Check the buffer length before inspecting the request tag or payload.
    #[doc(hidden)]
    pub const fn accepts_len(len: usize) -> bool {
        len == TAG_SIZE || (len > FIND_HEADER && len <= FIND_MAX)
    }

    pub fn valid(&self) -> bool {
        match self {
            Self::Surfaces | Self::Find(_) => true,
            Self::Read { key } | Self::Children { key, .. } | Self::Tabs { panel: key } => {
                key.valid()
            }
            Self::Items { owner, .. } | Self::Slot { owner, .. } => owner.valid(),
            Self::Item { key } => key.valid(),
        }
    }

    pub fn encode(&self) -> Result<Vec<u8>, Error> {
        if !self.valid() {
            return Err(Error::Invalid);
        }
        let mut bytes = Vec::with_capacity(match self {
            Self::Find(q) => FIND_HEADER + q.page.len() + q.name.len() + q.role.len(),
            Self::Children { .. } => CHILDREN_SIZE,
            Self::Slot { .. } => CHILDREN_SIZE + 1,
            Self::Read { .. } | Self::Tabs { .. } => READ_SIZE,
            Self::Surfaces => TAG_SIZE,
            Self::Items { .. } => ITEMS_SIZE,
            Self::Item { .. } => ITEM_SIZE,
        });
        match self {
            Self::Surfaces => bytes.push(0),
            Self::Slot { owner, bar, index } => {
                bytes.push(7);
                owner
                    .encode(slot(&mut bytes, UiKey::SIZE))
                    .ok_or(Error::Internal)?;
                bytes.push(*bar);
                bytes.extend(index.to_le_bytes());
            }
            Self::Children { key, offset } => {
                bytes.push(1);
                key.encode(slot(&mut bytes, UiKey::SIZE))
                    .ok_or(Error::Internal)?;
                bytes.extend(offset.to_le_bytes());
            }
            Self::Read { key } => {
                bytes.push(2);
                key.encode(slot(&mut bytes, UiKey::SIZE))
                    .ok_or(Error::Internal)?;
            }
            Self::Find(q) => {
                bytes.push(3);
                for field in [q.page(), q.name(), q.role()] {
                    bytes.push(field.len() as u8);
                    bytes.extend_from_slice(field.as_bytes());
                }
            }
            Self::Tabs { panel } => {
                bytes.push(4);
                panel
                    .encode(slot(&mut bytes, UiKey::SIZE))
                    .ok_or(Error::Internal)?;
            }
            Self::Items {
                owner,
                generation,
                offset,
            } => {
                bytes.push(5);
                items::address(&mut bytes, *owner, *generation, *offset)?;
            }
            Self::Item { key } => {
                bytes.push(6);
                items::address(&mut bytes, key.owner, key.generation, key.index)?;
                bytes.extend(key.uuid);
            }
        }
        Ok(bytes)
    }

    pub fn decode(input: &[u8]) -> Option<Self> {
        let query = match input {
            [0] => Self::Surfaces,
            [7, tail @ ..] => {
                let (owner, rest) = tail.split_at_checked(UiKey::SIZE)?;
                let (&bar, index) = rest.split_first()?;
                Self::Slot {
                    owner: UiKey::decode(owner)?,
                    bar,
                    index: u32::from_le_bytes(index.try_into().ok()?),
                }
            }
            [1, tail @ ..] => {
                let (key, offset) = tail.split_at_checked(UiKey::SIZE)?;
                Self::Children {
                    key: UiKey::decode(key)?,
                    offset: u32::from_le_bytes(offset.try_into().ok()?),
                }
            }
            [2, key @ ..] => Self::Read {
                key: UiKey::decode(key)?,
            },
            [3, fields @ ..] => {
                let mut rest = fields;
                let mut field = || {
                    let len = usize::from(*rest.split_off_first()?);
                    std::str::from_utf8(rest.split_off(..len)?).ok()
                };
                let (page, name, role) = (field()?, field()?, field()?);
                rest.is_empty().then_some(())?;
                Self::Find(UiFind::new(page, name, role).ok()?)
            }
            [4, panel @ ..] => Self::Tabs {
                panel: UiKey::decode(panel)?,
            },
            [5, tail @ ..] => {
                let (owner, generation, offset) = items::parse_address(tail)?;
                Self::Items {
                    owner,
                    generation,
                    offset,
                }
            }
            [6, tail @ ..] => {
                let (address, uuid) = tail.split_at_checked(ITEMS_SIZE - 1)?;
                let (owner, generation, index) = items::parse_address(address)?;
                Self::Item {
                    key: UiItemKey {
                        owner,
                        generation,
                        index,
                        uuid: uuid.try_into().ok()?,
                    },
                }
            }
            _ => return None,
        };
        query.valid().then_some(query)
    }
}

impl UiBatch {
    /// Check shape, identity and limits. Only Host can establish freshness.
    #[doc(hidden)]
    pub fn valid(&self, query: &UiQuery) -> bool {
        if self.revision == 0
            || self.nodes.len() > UI_MAX_NODES
            || self.slot.is_some() != matches!(query, UiQuery::Slot { .. })
            || (self.complete && self.next.is_some())
            || self.items.is_some() != matches!(query, UiQuery::Items { .. } | UiQuery::Item { .. })
            || !query.valid()
        {
            return false;
        }
        match query {
            UiQuery::Slot { owner, bar, index } => {
                return owner.player == 0
                    && self.nodes.is_empty()
                    && self.complete
                    && self.slot.as_ref().is_some_and(|s| {
                        s.bar == *bar
                            && s.index == *index
                            && s.actor != [0; 16]
                            && !s.prototype.is_empty()
                            && s.prototype.len() <= UI_MAX_TEXT
                            && !s.prototype.contains('\0')
                            && s.tooltip.as_ref().is_none_or(|t| {
                                !t.trim().is_empty()
                                    && !t.contains('\0')
                                    && t.len() <= UI_TOOLTIP_BYTES
                            })
                    });
            }
            UiQuery::Items { .. } | UiQuery::Item { .. } => {
                return self.nodes.is_empty() && items::valid(query, self);
            }
            UiQuery::Surfaces => {
                if self.next.is_some() || self.nodes.iter().any(|n| n.parent.is_some()) {
                    return false;
                }
            }
            UiQuery::Read { key } => {
                if self.next.is_some() || self.nodes.len() != 1 || self.nodes[0].key != *key {
                    return false;
                }
            }
            UiQuery::Children { key, offset } => {
                if key.player != 0
                    || self.next.is_some_and(|next| next <= *offset)
                    || self
                        .nodes
                        .iter()
                        .any(|n| n.parent != Some(key.id) || n.key.generation != key.generation)
                {
                    return false;
                }
            }
            UiQuery::Tabs { panel } => {
                if panel.player != 0 || self.next.is_some() || self.nodes.len() > TAB_LIMIT {
                    return false;
                }
                for (i, node) in self.nodes.iter().enumerate() {
                    let Some(tab) = &node.tab else {
                        return false;
                    };
                    if node.key.generation != panel.generation
                        || node.key == *panel
                        || tab.actor == [0; 16]
                        || tab.command.is_empty()
                        || tab.command.contains('\0')
                        || self.nodes[..i]
                            .iter()
                            .filter_map(|n| n.tab.as_ref())
                            .any(|other| {
                                other.actor != tab.actor
                                    || other.command == tab.command
                                    || (other.selected && tab.selected)
                            })
                    {
                        return false;
                    }
                }
            }
            UiQuery::Find(q) => {
                if self.next.is_some()
                    || self.nodes.len() > UI_FIND_MAX_MATCHES
                    || self.nodes.iter().any(|node| {
                        (!q.name.is_empty() && node.name.as_deref() != Some(q.name()))
                            || (!q.role.is_empty() && node.role.as_deref() != Some(q.role()))
                            || (node.parent.is_none()
                                && !q.page.is_empty()
                                && node.name.as_deref() != Some(q.page()))
                    })
                {
                    return false;
                }
            }
        }
        let mut budget = UI_TEXT_BUDGET;
        for (i, node) in self.nodes.iter().enumerate() {
            if !node.key.valid()
                || node.field.as_ref().is_some_and(|s| {
                    !matches!(query, UiQuery::Read { .. })
                        || node.parent.is_none()
                        || node.role.as_deref() != Some("textbox")
                        || !matches!(node.type_name.as_deref(), Some("TextBox" | "ls.LSTextBox"))
                        || s.contains('\0')
                })
                || node.tab.is_some() != matches!(query, UiQuery::Tabs { .. })
                || node.key.generation != self.nodes[0].key.generation
                || node.key.player != 0
                || node.parent == Some(0)
                || node.parent == Some(node.key.id)
                || node.children == Some(u32::MAX)
                || (node.visible == Some(true)
                    && matches!(
                        node.visibility,
                        Some(UiVisibility::Hidden | UiVisibility::Collapsed)
                    ))
                || self.nodes[..i].iter().any(|other| other.key == node.key)
            {
                return false;
            }
            for text in node
                .strings()
                .into_iter()
                .flatten()
                .chain(node.field.as_deref())
                .chain(node.tab.as_ref().map(|tab| tab.command.as_str()))
            {
                if text.len() > UI_MAX_TEXT || text.len() > budget {
                    return false;
                }
                budget -= text.len();
            }
        }
        true
    }
}

impl UiNode {
    fn strings(&self) -> [Option<&str>; 3] {
        [
            self.name.as_deref(),
            self.type_name.as_deref(),
            self.role.as_deref(),
        ]
    }
}

fn slot(bytes: &mut Vec<u8>, size: usize) -> &mut [u8] {
    let start = bytes.len();
    bytes.resize(start + size, 0);
    &mut bytes[start..]
}

fn flag(value: Option<bool>) -> u8 {
    value.map_or(0, |v| 1 + u8::from(v))
}

fn parse_flag(value: u8) -> Option<Option<bool>> {
    Some(match value {
        0 => None,
        1 => Some(false),
        2 => Some(true),
        _ => return None,
    })
}

#[doc(hidden)]
pub fn encode_ui(query: &UiQuery, result: Result<UiBatch, Error>) -> Vec<u8> {
    match result {
        Err(error) => vec![error as u8],
        Ok(batch) => pack(query, batch).unwrap_or_else(|| vec![Error::Internal as u8]),
    }
}

fn pack(query: &UiQuery, batch: UiBatch) -> Option<Vec<u8>> {
    batch.valid(query).then_some(())?;
    let mut bytes = vec![0];
    bytes.extend(query.encode().ok()?);
    Header {
        revision: batch.revision,
        queue_micros: batch.queue_micros,
        ui_micros: batch.ui_micros,
        next: batch.next.unwrap_or(0),
        complete: batch.complete.into(),
        count: batch
            .items
            .as_ref()
            .map_or(batch.nodes.len(), |page| page.rows.len()) as u8,
    }
    .encode(slot(&mut bytes, Header::SIZE))?;
    if let Some(page) = batch.items {
        items::pack(&mut bytes, page)?;
    }
    if let Some(s) = batch.slot {
        bytes.extend(s.actor);
        bytes.extend(s.action.to_le_bytes());
        pack_text(&mut bytes, Some(&s.prototype));
        pack_text(&mut bytes, s.tooltip.as_deref());
    }
    for node in batch.nodes {
        node.key.encode(slot(&mut bytes, UiKey::SIZE))?;
        State {
            parent: node.parent.unwrap_or(0),
            children: node.children.unwrap_or(u32::MAX),
            visibility: UiVisibility::tag(node.visibility),
            visible: flag(node.visible),
            enabled: flag(node.enabled),
        }
        .encode(slot(&mut bytes, State::SIZE))?;
        for text in node.strings() {
            pack_text(&mut bytes, text);
        }
        if matches!(query, UiQuery::Read { .. }) {
            pack_text(&mut bytes, node.field.as_deref());
        }
        if let Some(tab) = node.tab {
            bytes.push(tab.command.len() as u8);
            bytes.extend_from_slice(tab.command.as_bytes());
            bytes.extend(tab.actor);
            bytes.push(
                u8::from(tab.selected)
                    | (u8::from(tab.content_visible) << 1)
                    | (u8::from(tab.available) << 2),
            );
        }
    }
    Some(bytes)
}

#[doc(hidden)]
pub fn decode_ui(query: &UiQuery, bytes: &[u8]) -> Result<UiBatch, Error> {
    match bytes {
        [code] => Err(match Error::from_status(*code) {
            Some(
                e @ (Error::NoWorld
                | Error::Unavailable
                | Error::Ambiguous
                | Error::Stale
                | Error::Changed
                | Error::Capacity
                | Error::Invalid
                | Error::Busy
                | Error::NotControlled),
            ) => e,
            _ => Error::Internal,
        }),
        [0, body @ ..] if bytes.len() <= UI_MAX_BYTES => {
            let input = query.encode()?;
            let batch = body
                .strip_prefix(&input[..])
                .and_then(|bytes| parse(query, bytes))
                .ok_or(Error::Internal)?;
            batch.valid(query).then_some(batch).ok_or(Error::Internal)
        }
        _ => Err(Error::Internal),
    }
}

fn parse(query: &UiQuery, mut bytes: &[u8]) -> Option<UiBatch> {
    let header = Header::decode(bytes.split_off(..Header::SIZE)?)?;
    let count = usize::from(header.count);
    if let UiQuery::Slot { bar, index, .. } = query {
        if count != 0 {
            return None;
        }
        let mut result = batch(header, Vec::new(), None);
        result.slot = Some(UiSlot {
            actor: bytes.split_off(..16)?.try_into().ok()?,
            action: u32::from_le_bytes(bytes.split_off(..4)?.try_into().ok()?),
            bar: *bar,
            index: *index,
            prototype: parse_text(&mut bytes)??,
            tooltip: bounded_text(&mut bytes, UI_TOOLTIP_BYTES)?,
        });
        return bytes.is_empty().then_some(result);
    }
    if count > UI_MAX_NODES || header.complete > 1 {
        return None;
    }
    if matches!(query, UiQuery::Items { .. } | UiQuery::Item { .. }) {
        let page = items::parse(query, bytes, count)?;
        return Some(batch(header, Vec::new(), Some(page)));
    }
    let mut nodes = Vec::with_capacity(count);
    for _ in 0..count {
        let key = UiKey::decode(bytes.split_off(..UiKey::SIZE)?)?;
        let state = State::decode(bytes.split_off(..State::SIZE)?)?;
        nodes.push(UiNode {
            key,
            parent: (state.parent != 0).then_some(state.parent),
            children: (state.children != u32::MAX).then_some(state.children),
            visibility: UiVisibility::parse(state.visibility)?,
            visible: parse_flag(state.visible)?,
            enabled: parse_flag(state.enabled)?,
            name: parse_text(&mut bytes)?,
            type_name: parse_text(&mut bytes)?,
            role: parse_text(&mut bytes)?,
            field: if matches!(query, UiQuery::Read { .. }) {
                parse_text(&mut bytes)?
            } else {
                None
            },
            tab: match query {
                UiQuery::Tabs { .. } => {
                    let len = usize::from(*bytes.split_off_first()?);
                    let command = std::str::from_utf8(bytes.split_off(..len)?)
                        .ok()?
                        .to_owned();
                    let actor = bytes.split_off(..16)?.try_into().ok()?;
                    let flags = *bytes.split_off_first()?;
                    if flags > 7 {
                        return None;
                    }
                    Some(UiTab {
                        command,
                        actor,
                        selected: flags & 1 != 0,
                        content_visible: flags & 2 != 0,
                        available: flags & 4 != 0,
                    })
                }
                _ => None,
            },
        });
    }
    bytes.is_empty().then_some(batch(header, nodes, None))
}

fn batch(header: Header, nodes: Vec<UiNode>, items: Option<UiItems>) -> UiBatch {
    UiBatch {
        revision: header.revision,
        queue_micros: header.queue_micros,
        ui_micros: header.ui_micros,
        next: (header.next != 0).then_some(header.next),
        complete: header.complete == 1,
        nodes,
        items,
        slot: None,
    }
}

fn pack_text(bytes: &mut Vec<u8>, text: Option<&str>) {
    // Zero means unknown, one means a known empty string.
    bytes.extend(text.map_or(0, |s| s.len() as u16 + 1).to_le_bytes());
    if let Some(text) = text {
        bytes.extend(text.as_bytes());
    }
}

fn parse_text(bytes: &mut &[u8]) -> Option<Option<String>> {
    bounded_text(bytes, UI_MAX_TEXT)
}

fn bounded_text(bytes: &mut &[u8], limit: usize) -> Option<Option<String>> {
    let length = u16::from_le_bytes(bytes.split_off(..2)?.try_into().ok()?);
    if length == 0 {
        return Some(None);
    }
    let size = usize::from(length - 1);
    (size <= limit).then_some(())?;
    Some(Some(
        std::str::from_utf8(bytes.split_off(..size)?)
            .ok()?
            .to_owned(),
    ))
}
