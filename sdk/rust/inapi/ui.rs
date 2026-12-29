//! Scoped queries over the shared Noesis visual tree and bound collections.
use super::*;
use crate::INAPI_UI;

mod wire;
use wire::Header;
pub use wire::{UI_MAX_BYTES, decode_ui, encode_ui};

/// Maximum number of rows in one observation.
pub const UI_MAX_NODES: usize = 64;
/// Maximum UTF-8 byte length of any one string.
pub const UI_MAX_TEXT: usize = 255;
/// Aggregate UTF-8 bytes, leaving room for escaped text in Console replies.
pub const UI_TEXT_BUDGET: usize = 6144;
/// Maximum number of visual slots examined in one search, including page roots.
pub const UI_FIND_MAX_VISITS: usize = 512;
/// Maximum number of matching visuals returned in one search.
pub const UI_FIND_MAX_MATCHES: usize = 8;

/// Delivery to the UI thread. Verify the resulting model separately.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UiDispatch {
    Pending,
    Dispatched,
    Rejected(Error),
    /// Delivery may have occurred. Do not resubmit.
    Unknown,
}

impl UiDispatch {
    pub(super) fn decode(bytes: &[u8]) -> Result<Self, Error> {
        Ok(match payload(bytes)? {
            [0, 0] => Self::Pending,
            [1, 0] => Self::Dispatched,
            [2, code] => Self::Rejected(Error::from_status(*code).ok_or(Error::Unavailable)?),
            [3, 0] => Self::Unknown,
            _ => return Err(Error::Unavailable),
        })
    }
}

crate::__gatekit_record! {
    /// An opaque address in this Host session. Keep all three fields together.
    /// A name or a child index alone can identify different elements over time.
    /// Changes to the membership of the root collection invalidate all keys.
    #[derive(Eq, Hash)]
    UiKey {
        /// Scope of the visual identity.
        generation: u64,
        /// Host-issued identifier within this generation.
        id: u64,
        /// Zero for a shared surface with no established player owner.
        player: u32,
    }
}

pub(super) fn input_key(key: UiKey) -> Result<[u8; UiKey::SIZE], Error> {
    if !key.valid() {
        return Err(Error::Invalid);
    }
    let mut bytes = [0; UiKey::SIZE];
    key.encode(&mut bytes).ok_or(Error::Invalid)?;
    Ok(bytes)
}

/// The element's own Noesis visibility setting.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UiVisibility {
    Visible,
    Hidden,
    Collapsed,
}

/// A realized Character Panel option bound to the panel's character.
/// The node key, not the command text, identifies the action target.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UiTab {
    /// Parameter of the bound CustomEvent command.
    pub command: String,
    /// Observed selection, independently of the content's visibility.
    pub selected: bool,
    /// Whether the corresponding content is visible in the visual tree.
    pub content_visible: bool,
    /// Character UUID in the same byte order as [Controlled::uuid].
    pub actor: [u8; 16],
    /// Availability at sampling time. Host rechecks before activation.
    /// Illithid Powers is observation-only even if its button is visible.
    pub available: bool,
}

/// One copied visual. Optional properties can be unknown even on a complete page.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UiNode {
    pub key: UiKey,
    /// Parent ID in the same generation. Surface roots have no parent here.
    pub parent: Option<u64>,
    /// An element name may be empty or shared by several visuals.
    pub name: Option<String>,
    /// Runtime type, when available.
    pub type_name: Option<String>,
    /// Observed role. A button role alone grants no input authority.
    pub role: Option<String>,
    /// Visibility on the element itself, independent of hidden ancestors.
    /// This does not establish whether a local literal supplies the value.
    pub visibility: Option<UiVisibility>,
    /// Effective visibility including ancestors. Clipping, opacity and
    /// overlap can still prevent the element from contributing any pixels.
    pub visible: Option<bool>,
    /// Observed enabled state. A command can have further requirements.
    pub enabled: Option<bool>,
    /// Number of direct visual children. A virtualized list can have more data items.
    pub children: Option<u32>,
    /// Present only in rows returned by a tabs query.
    pub tab: Option<UiTab>,
    /// Current text on an exact read of a supported text box. An empty
    /// string means empty input, independent of any placeholder.
    pub field: Option<String>,
}

/// Maximum UTF-8 bytes returned for one open tooltip.
pub const UI_TOOLTIP_BYTES: usize = 4096;

/// A hotbar assignment and its currently open, owner-checked tooltip.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UiSlot {
    pub actor: [u8; 16],
    pub bar: u8,
    pub index: u32,
    pub action: u32,
    pub prototype: String,
    /// Display text, separate from the assignment. Reading never opens it.
    pub tooltip: Option<String>,
}

/// One independent observation by the UI owner.
/// The snapshot describes the instant of sampling on the UI thread.
/// Keys can expire before delivery, even if the same names are still present.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UiBatch {
    /// Identifies the observation, independently of the element generation.
    pub revision: u64,
    /// Microseconds waiting for the UI owner to start processing the request.
    pub queue_micros: u64,
    /// Microseconds on the UI thread through sampling, excluding delivery.
    pub ui_micros: u64,
    /// Next offset for the same parent or collection generation, if available.
    pub next: Option<u32>,
    /// Whether the requested range was fully observed. A partial result with
    /// no continuation cannot establish that a missing element is absent.
    pub complete: bool,
    /// Visual observations. Empty for collection queries.
    pub nodes: Vec<UiNode>,
    /// Model observations. Present only for collection queries.
    pub items: Option<UiItems>,
    /// Present only for a hotbar slot query.
    pub slot: Option<UiSlot>,
}

impl UiBatch {
    /// Select the only row in this range. On a complete search, `Ok(None)`
    /// means the requested scope contains no matching realized visual.
    ///
    /// # Errors
    ///
    /// Two or more rows prove [ambiguity](Error::Ambiguous). Otherwise an
    /// incomplete range yields [Error::Capacity], even with one known match.
    /// A model query has no visual range and returns [Error::Invalid].
    pub fn unique(&self) -> Result<Option<&UiNode>, Error> {
        if self.items.is_some() || self.slot.is_some() {
            return Err(Error::Invalid);
        }
        match self.nodes.as_slice() {
            [_, _, ..] => Err(Error::Ambiguous),
            _ if !self.complete => Err(Error::Capacity),
            rows => Ok(rows.first()),
        }
    }

    /// Find a unique exact, case-sensitive name in this observed range.
    /// Only the returned rows participate. Earlier pages and descendants
    /// outside the batch are excluded. `Ok(None)` means no match in this range.
    ///
    /// # Errors
    ///
    /// An empty name or a model query is [invalid](Error::Invalid). Two known matches are
    /// [ambiguous](Error::Ambiguous) even if coverage is incomplete.
    /// Otherwise, a partial range yields [Error::Capacity] and a complete
    /// range containing an unknown name yields [Error::Unavailable].
    pub fn named(&self, name: &str) -> Result<Option<&UiNode>, Error> {
        if name.is_empty() || self.items.is_some() || self.slot.is_some() {
            return Err(Error::Invalid);
        }
        let mut found = None;
        let mut unknown = false;
        for node in &self.nodes {
            match node.name.as_deref() {
                None => unknown = true,
                Some(value) if value == name => {
                    if found.is_some() {
                        return Err(Error::Ambiguous);
                    }
                    found = Some(node);
                }
                _ => {}
            }
        }
        if !self.complete {
            Err(Error::Capacity)
        } else if unknown {
            Err(Error::Unavailable)
        } else {
            Ok(found)
        }
    }
}

/// Exact, case-sensitive filters shared by native, script and console callers.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct UiFind {
    page: String,
    name: String,
    role: String,
}

impl UiFind {
    /// Empty strings leave individual fields unconstrained.
    ///
    /// # Errors
    ///
    /// Returns [Error::Invalid] if both name and role are empty or if a
    /// field contains NUL or exceeds [UI_MAX_TEXT] bytes.
    pub fn new(page: &str, name: &str, role: &str) -> Result<Self, Error> {
        if (name.is_empty() && role.is_empty())
            || [page, name, role]
                .iter()
                .any(|s| s.len() > UI_MAX_TEXT || s.contains('\0'))
        {
            return Err(Error::Invalid);
        }
        Ok(Self {
            page: page.into(),
            name: name.into(),
            role: role.into(),
        })
    }

    /// Requested page, or an empty string to search across pages.
    pub fn page(&self) -> &str {
        &self.page
    }

    /// Requested element name, or an empty string for any name.
    pub fn name(&self) -> &str {
        &self.name
    }

    /// Requested role, or an empty string for any role.
    pub fn role(&self) -> &str {
        &self.role
    }
}

/// One request for an observation on the UI thread.
#[doc(hidden)]
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum UiQuery {
    Surfaces,
    Children {
        key: UiKey,
        offset: u32,
    },
    Read {
        key: UiKey,
    },
    Tabs {
        panel: UiKey,
    },
    Items {
        owner: UiKey,
        generation: u64,
        offset: u32,
    },
    Item {
        key: UiItemKey,
    },
    Find(UiFind),
    Slot {
        owner: UiKey,
        bar: u8,
        index: u32,
    },
}

/// Read Noesis visuals and model rows, activate controls and reveal inventory rows.
#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone, Copy)]
pub struct Ui(pub(super) Client);

#[cfg(not(target_arch = "wasm32"))]
impl Game {
    /// Discover Noesis pages without requiring a world or a selected character.
    pub fn ui(self) -> Ui {
        Ui(self.0)
    }
}

#[cfg(not(target_arch = "wasm32"))]
impl Ui {
    /// Read a model slot by hotbar surface key, bar type and zero-based
    /// position. Collect after Busy with the same arguments. Open a tooltip
    /// separately and read again to obtain its visible text.
    pub fn slot(&self, owner: UiKey, bar: u8, index: u32) -> Result<UiBatch, Error> {
        self.query(UiQuery::Slot { owner, bar, index })
    }

    fn query(&self, query: UiQuery) -> Result<UiBatch, Error> {
        let mut bytes = vec![0; UI_MAX_BYTES];
        let input = query.encode()?;
        decode_ui(&query, request(self.0, INAPI_UI, &input, &mut bytes)?)
    }
}

#[cfg(feature = "guest")]
impl<T: guest::Transport> guest::Ui<T> {
    async fn query(&self, query: UiQuery) -> Result<UiBatch, Error> {
        let input = query.encode()?;
        decode_ui(&query, &self.0.request(INAPI_UI, &input).await?)
    }
}

macro_rules! errors {
    () => {
        "Busy means pending or occupied. Each native package generation can have one outstanding UI query. Repeat it on a later callback to collect one reply. A different UI query supersedes the pending request. Never spin on the UI thread. Stale means the key expired. Unavailable means an unverified source or player. Ambiguous means no unique match. Invalid means malformed input. Capacity means a limit was reached. Changed means conflicting observations. Internal means an inconsistent reply."
    };
}

macro_rules! result {
    ($detail:literal) => {
        concat!($detail, " UiBatch carries revision, queue_micros (wait), ui_micros (sampling), complete, next and nodes. Each node has a key, parent ID, name, type_name, role, visibility (element), visible (including ancestors), enabled and children count. Null properties are unknown. A visual does not establish pixels, authority or the full contents of a virtualized list. Values describe the UI sample. Root membership changes invalidate keys, possibly before delivery.")
    };
}

query! {
    @emit UI_SURFACES, Ui::surfaces(&self) -> UiBatch {
        self.query(UiQuery::Surfaces)
    }
    "inapi.ui.surfaces", "query", &[], Header as "UiBatch",
    "List shared Noesis pages without knowing their names.",
    r#"let pages = game.ui().surfaces()?;
for page in &pages.nodes {
    client.log(&format!("{:?} {:?}", page.key, page.name));
}"#,
    steam_platform!(),
    "One offline local user. The main menu needs no active world. Installed Wasm mods can use session_task! for UI queries from startup.",
    result!("At most 64 roots. An empty complete list means no pages were observed. For incomplete coverage inspect known roots by key. Player zero denotes a shared observation."),
    errors!(),
    "inapi.ui.surfaces",
    guest: UiBatch {
        self.query(UiQuery::Surfaces).await
    },
    script: r#"let pages = game.ui().surfaces().await?;
emit(format!("{} roots, complete={}", pages.nodes.len(), pages.complete));"#
}

query! {
    @emit UI_FIND, Ui::find(&self, page: &str, name: &str, role: &str) -> UiBatch {
        self.query(UiQuery::Find(UiFind::new(page, name, role)?))
    }
    "inapi.ui.find", "query", &["page", "name", "role"], Header as "UiBatch",
    "Find realized visuals in one bounded search, including hidden elements.",
    r#"let matches = game.ui().find("GameMenu", "ResumeButton", "button")?;
if let Some(node) = matches.unique()? {
    client.log(&format!("{:?} visible={:?}", node.key, node.visible));
}"#,
    steam_platform!(),
    "One offline local user. Pass exact, case-sensitive strings up to 255 UTF-8 bytes each without NUL. Empty strings skip filters. Supply a name or an observed role or both. A page name limits the search to all matching roots and their descendants.",
    result!("At most 512 visual slots including roots, depth 64 and 8 matching nodes. No continuation. Two matches prove ambiguity. Only complete coverage establishes absence or uniqueness. Use unique() to check, then read the key again with inapi.ui.read."),
    errors!(),
    r#"inapi.ui.find ["GameMenu","ResumeButton","button"]"#,
    guest: UiBatch {
        self.query(UiQuery::Find(UiFind::new(page, name, role)?)).await
    },
    script: r#"let matches = game.ui().find("GameMenu", "ResumeButton", "button").await?;
emit(format!("{:?}", matches.unique()?.map(|node| node.key)));"#
}

query! {
    @emit UI_CHILDREN, Ui::children(&self, key: UiKey, offset: u32) -> UiBatch {
        self.query(UiQuery::Children { key, offset })
    }
    "inapi.ui.children", "query", &["key", "offset"], Header as "UiBatch",
    "List direct visual children of a page or element by key.",
    r#"// Substitute the complete key saved from a prior surfaces reply.
let key = gatekit_sdk::inapi::UiKey { generation: 1, id: 2, player: 0 };
let children = game.ui().children(key, 0)?;
client.log(&format!("{} children, next={:?}", children.nodes.len(), children.next));"#,
    steam_platform!(),
    "One offline local user. Copy a key from inapi.ui.surfaces or inapi.ui.children. Keep generation and id as decimal strings in JSON. Start at offset zero.",
    result!("Up to 64 children. Pass next with the same parent when available. A missing next on an incomplete page leaves coverage unknown. Offsets can shift between observations. Use the returned key for a later read."),
    errors!(),
    r#"inapi.ui.children [{"generation":"1","id":"2","player":0},0]"#,
    guest: UiBatch {
        self.query(UiQuery::Children { key, offset }).await
    },
    script: r#"let ui = game.ui();
if let Some(page) = ui.surfaces().await?.nodes.first() {
    let children = ui.children(page.key, 0).await?;
    emit(format!("{} children, next={:?}", children.nodes.len(), children.next));
}"#
}

query! {
    @emit UI_READ, Ui::read(&self, key: UiKey) -> UiBatch {
        self.query(UiQuery::Read { key })
    }
    "inapi.ui.read", "query", &["key"], Header as "UiBatch",
    "Read one previously discovered Noesis visual again.",
    r#"// Substitute the complete key saved from a prior children reply.
let key = gatekit_sdk::inapi::UiKey { generation: 1, id: 2, player: 0 };
let current = game.ui().read(key)?;
client.log(&format!("{:?}", current.nodes[0].visible));"#,
    steam_platform!(),
    "One offline local user. Pass the original key from surfaces, find or children unchanged. Keep generation and id as decimal strings in JSON.",
    result!("Exactly one node on success. On TextBox and ls.LSTextBox, field holds the current input. An empty string means empty input even when a placeholder is visible. Other queries and unsupported controls return null for field. On Stale, discover pages again. Matching names or roles do not establish identity."),
    errors!(),
    r#"inapi.ui.read [{"generation":"1","id":"2","player":0}]"#,
    guest: UiBatch {
        self.query(UiQuery::Read { key }).await
    },
    script: r#"let ui = game.ui();
if let Some(page) = ui.surfaces().await?.nodes.first() {
    let current = ui.read(page.key).await?;
    emit(format!("{:?}", current.nodes[0].visible));
}"#
}

query! {
    @emit UI_TABS, Ui::tabs(&self, panel: UiKey) -> UiBatch {
        self.query(UiQuery::Tabs { panel })
    }
    "inapi.ui.tabs", "query", &["panel"], Header as "UiBatch",
    "Inspect the four tab bindings on the open Character Panel.",
    r#"let ui = game.ui();
let pages = ui.surfaces()?;
if let Some(panel) = pages.named("CharacterPanel")? {
    let tabs = ui.tabs(panel.key)?;
    for row in &tabs.nodes {
        client.log(&format!("{:?} {:?}", row.key, row.tab));
    }
}"#,
    steam_platform!(),
    "One offline local player. Pass the current CharacterPanel root key from inapi.ui.surfaces in a keyboard layout.",
    result!("Each realized tab reports command, actor UUID, selected, content_visible and available. Selection and content may disagree during a transition. ToggleInventory, ToggleSpells and ToggleAlchemy support selection. ToggleIllithid is observation-only with available=false, including when hidden. To switch, pass an available unselected row's exact key to inapi.ui.activate with the controlled character and a new reservation. A name, position or command alone cannot authorize selection."),
    concat!(errors!(), " A missing required tab binding yields Unavailable."),
    r#"inapi.ui.tabs [{"generation":"1","id":"2","player":0}]"#,
    guest: UiBatch {
        self.query(UiQuery::Tabs { panel }).await
    },
    script: r#"let ui = game.ui();
let pages = ui.surfaces().await?;
let panel = pages.named("CharacterPanel")?.ok_or("Open the Character Panel")?;
let tabs = ui.tabs(panel.key).await?;
emit(format!("complete={}", tabs.complete));
for row in &tabs.nodes {
    emit(format!("{:?} {:?}", row.key, row.tab));
}"#
}

mod items;
pub use items::*;

#[cfg(test)]
mod tests;
