//! Read copied model data independently of the current visual children.
use super::*;

/// Maximum model rows in a single response.
pub const UI_MAX_ITEMS: usize = 32;

/// The verified row schema of a bound collection.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UiItemSource {
    Unknown,
    /// Inventory slots bound to item objects.
    Inventory,
}

/// Which ordering the page offsets and total describe.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UiItemScope {
    Unknown,
    /// The underlying model collection.
    Source,
    /// A projection, which may have its own ordering or filter.
    View,
}

/// Evidence of realization at the time of the sample, independent of clipping.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UiItemVisual {
    /// Insufficient evidence to decide whether a container exists.
    Unknown,
    /// The observed containers exclude this row.
    Unrealized,
    /// A container was bound to this row. Its optional opaque ID is local
    /// to the owner's visual generation. Its binding can change on scroll.
    Present(Option<u64>),
}

/// Layout of a bound container relative to its list's scroll viewport.
/// This does not measure pixels, opacity or overlap with other windows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UiViewport {
    /// No bound container or insufficient layout evidence.
    Unknown,
    /// The container has no area in common with the viewport.
    Outside,
    /// Only part of the container lies inside the viewport.
    Partial,
    /// The entire container lies inside the viewport.
    Inside,
    /// The container or one of its ancestors is hidden or collapsed.
    Hidden,
}

/// Pass this entire value back for an addressed read, reveal or move. A changed binding
/// can invalidate the key even if the same UUID remains elsewhere.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct UiItemKey {
    /// Current list owner, including its visual generation and player.
    pub owner: UiKey,
    /// Opaque generation of the observed collection.
    pub generation: u64,
    /// Zero-based model position checked together with the UUID.
    pub index: u32,
    /// Item instance UUID in canonical byte order.
    pub uuid: [u8; 16],
}

impl UiItemKey {
    /// Check shape only. Host verifies the current binding and model position.
    pub fn valid(self) -> bool {
        self.owner.valid() && self.generation != 0 && self.uuid != [0; 16]
    }
}

/// One inventory model row and its independently observed realization.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct UiItem {
    pub key: UiItemKey,
    /// Number of items in the stack.
    pub count: u32,
    /// Inventory slot when known. This can differ from the row index.
    pub slot: Option<u32>,
    pub visual: UiItemVisual,
    /// Relative layout at sampling time, independent of the container ID.
    pub viewport: UiViewport,
}

/// Bounded model observation. See [UiBatch::complete] and [UiBatch::next]
/// for coverage. Realization can be unknown even with full model coverage.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UiItems {
    pub owner: UiKey,
    /// Preserve this value across page requests.
    pub generation: u64,
    pub source: UiItemSource,
    pub scope: UiItemScope,
    /// Number of rows in this scope, when known.
    pub total: Option<u32>,
    pub rows: Vec<UiItem>,
}

query! {
    @emit UI_ITEMS, Ui::items(&self, owner: UiKey, generation: u64, offset: u32) -> UiBatch {
        self.query(UiQuery::Items { owner, generation, offset })
    }
    "inapi.ui.items", "query", &["owner", "generation", "offset"], Header as "UiBatch",
    "Read a page of model rows without scrolling or creating visuals.",
    r#"// Use the list key from a previous UI observation.
let owner = gatekit_sdk::inapi::UiKey { generation: 1, id: 2, player: 0 };
let batch = game.ui().items(owner, 0, 0)?;
if let Some(page) = batch.items {
    client.log(&format!("{:?} of {:?}, next={:?}", page.rows.len(), page.total, batch.next));
}"#,
    steam_platform!(),
    "One offline local user. Pass the list owner's exact key. Start with collection generation zero and a zero-based offset. In JSON keep generation and id as decimal strings.",
    "UiBatch.items describes the source, scope, generation, optional total and up to 32 inventory rows. Each row includes a key, stack count, optional slot and visual evidence. Present can include a container ID. Check viewport separately for Inside, Partial, Outside, Hidden or Unknown. Layout alone cannot prove visible pixels. Use next with the same owner and returned generation. Incomplete coverage without next cannot prove absence. Unsupported schemas yield no inferred rows.",
    errors!(),
    r#"inapi.ui.items [{"generation":"1","id":"2","player":0},"0",0]"#,
    guest: UiBatch {
        self.query(UiQuery::Items { owner, generation, offset }).await
    },
    script: r#"let ui = game.ui();
let found = ui.find("CharacterPanel", "InventoryHolder", "").await?;
let [list] = found.nodes.as_slice() else { Err("Expected one observed inventory list")? };
emit(format!("Complete search: {}", found.complete));
let owner = list.key;
let batch = ui.items(owner, 0, 0).await?;
let page = batch.items.ok_or("Missing collection")?;
emit(format!("{} rows, total={:?}, next={:?}", page.rows.len(), page.total, batch.next));"#
}

query! {
    @emit UI_ITEM, Ui::item(&self, key: UiItemKey) -> UiBatch {
        self.query(UiQuery::Item { key })
    }
    "inapi.ui.item", "query", &["key"], Header as "UiBatch",
    "Read one model row again using its original owner and binding.",
    r#"// Supply a key copied from a prior items reply.
let key = gatekit_sdk::inapi::UiItemKey {
    owner: gatekit_sdk::inapi::UiKey { generation: 1, id: 2, player: 0 },
    generation: 3, index: 0, uuid: [1; 16],
};
let current = game.ui().item(key)?;
if let Some(page) = current.items {
    client.log(&format!("{:?}", page.rows[0]));
}"#,
    steam_platform!(),
    "One offline local user. Copy the full key from an inapi.ui.items row. Keep both generations and the owner id as decimal strings in JSON.",
    "Exactly one row in UiBatch.items on success. The model UUID and position are checked together. A recycled container can have a different binding. A Present container can still be Outside the viewport. On Stale, rediscover the list and read a fresh page.",
    errors!(),
    r#"inapi.ui.item [{"owner":{"generation":"1","id":"2","player":0},"generation":"3","index":0,"uuid":"12345678-1234-1234-1234-123456789abc"}]"#,
    guest: UiBatch {
        self.query(UiQuery::Item { key }).await
    },
    script: r#"let ui = game.ui();
let found = ui.find("CharacterPanel", "InventoryHolder", "").await?;
let [list] = found.nodes.as_slice() else { Err("Expected one observed inventory list")? };
emit(format!("Complete search: {}", found.complete));
let owner = list.key;
let page = ui.items(owner, 0, 0).await?.items.ok_or("Missing collection")?;
if let Some(row) = page.rows.first() {
    let current = ui.item(row.key).await?.items.ok_or("Missing item")?;
    emit(format!("{:?}", current.rows[0]));
}"#
}
