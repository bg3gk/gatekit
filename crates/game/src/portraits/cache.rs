//! Cache individual layers inside a single profile lease. A change of content
//! generation rechecks the winning records, including negative lookups.
use super::{
    A, Catalog, Item, R, V,
    bank::{Pack, Root},
    render,
    stage::Stage,
};
use sha2::{Digest, Sha256};
pub(super) mod disk;
use std::{
    cell::{Cell, RefCell},
    collections::{BTreeSet, VecDeque},
    io,
    sync::Arc,
};

type Key = [u8; 32];
const LIMIT: usize = 16;

#[derive(PartialEq, Eq, PartialOrd, Ord, serde::Serialize, serde::Deserialize)]
enum Lookup {
    Item(String),
    Named(String),
    Choice(String),
    Root(String),
    Setting(String),
    Paths(String),
    File(String),
}

pub(super) struct Assets<'a> {
    bank: &'a Catalog,
    used: RefCell<BTreeSet<Lookup>>,
    remaining: Cell<usize>,
}

impl Catalog {
    pub(super) fn assets(&self) -> Assets<'_> {
        Assets {
            bank: self,
            used: RefCell::default(),
            remaining: Cell::new(1 << 30),
        }
    }
    fn named(&self, name: &str) -> impl Iterator<Item = &Item> {
        self.items
            .values()
            .filter(move |i| i.a.get("Name").is_some_and(|n| n == name))
    }
    fn fingerprint(&self, used: &BTreeSet<Lookup>) -> io::Result<Key> {
        let mut h = Sha256::new();
        for k in used {
            match k {
                Lookup::Item(id) => {
                    serde_json::to_writer(&mut h, &self.items.get(id).map(|i| (&i.a, &i.rows)))?
                }
                Lookup::Named(name) => {
                    let mut rows = self
                        .named(name)
                        .map(|i| (&i.a, &i.rows))
                        .collect::<Vec<_>>();
                    rows.sort_unstable();
                    serde_json::to_writer(&mut h, &rows)?;
                }
                Lookup::Choice(id) => serde_json::to_writer(&mut h, &self.choices.get(id))?,
                Lookup::Root(id) => serde_json::to_writer(&mut h, &self.roots.get(id))?,
                Lookup::Setting(id) => serde_json::to_writer(&mut h, &self.settings.get(id))?,
                Lookup::Paths(ext) => serde_json::to_writer(
                    &mut h,
                    &self.paths_with_extension(ext).collect::<Vec<_>>(),
                )?,
                Lookup::File(path) => {
                    let (pack, i, _) = self.member(path)?;
                    h.update(pack.identity);
                    h.update(i.to_le_bytes());
                }
            }
        }
        Ok(h.finalize().into())
    }
}
impl Assets<'_> {
    // Charge each decoded copy, including repeated references to the same
    // resource. The budget covers one actor's geometry and texture payloads.
    pub fn charge(&self, bytes: usize) -> io::Result<()> {
        let left = self
            .remaining
            .get()
            .checked_sub(bytes)
            .ok_or_else(|| io::Error::other("Portrait decode budget exceeded"))?;
        self.remaining.set(left);
        Ok(())
    }
    pub fn shader(&self, path: &str) -> io::Result<Vec<gatekit_packages::lsf::Node>> {
        let (pack, bytes) = self.read(path)?;
        pack.decode_lsf(&bytes)
    }
    fn track(&self, query: Lookup) {
        self.used.borrow_mut().insert(query);
    }
    pub fn item(&self, id: &str) -> Option<&Item> {
        self.track(Lookup::Item(id.into()));
        self.bank.items.get(id)
    }
    pub fn named(&self, name: &str) -> impl Iterator<Item = &Item> {
        self.track(Lookup::Named(name.into()));
        self.bank.named(name)
    }
    pub fn root(&self, id: &str) -> Option<&Root> {
        self.track(Lookup::Root(id.into()));
        self.bank.roots.get(id)
    }
    pub fn setting(&self, id: &str) -> Option<&(String, String, String)> {
        self.track(Lookup::Setting(id.into()));
        self.bank.settings.get(id)
    }
    pub fn choice(&self, id: &str) -> Option<&A> {
        self.track(Lookup::Choice(id.into()));
        self.bank.choices.get(id)
    }
    pub fn paths_with_extension(&self, ext: &str) -> impl Iterator<Item = &str> {
        self.track(Lookup::Paths(ext.into()));
        self.bank.paths_with_extension(ext)
    }
    pub fn read(&self, path: &str) -> io::Result<(&Pack, Vec<u8>)> {
        self.track(Lookup::File(path.into()));
        self.bank.read(path)
    }
    pub fn read_range(&self, path: &str, offset: u64, length: usize) -> io::Result<Vec<u8>> {
        self.track(Lookup::File(path.into()));
        self.bank.read_range(path, offset, length)
    }
}

#[test]
fn repeated_texture_decodes_share_only_one_actors_budget() {
    let catalog = Catalog::default();
    let assets = catalog.assets();
    let mut raw = [0; 136];
    raw[..4].copy_from_slice(b"DDS ");
    raw[4] = 124;
    raw[12] = 4;
    raw[16] = 4;
    raw[84..88].copy_from_slice(b"DXT1");
    assets.remaining.set(64);
    assert!(super::texture::dds(&assets, &raw).is_ok());
    assert!(super::texture::dds(&assets, &raw).is_err());
    assert!(super::texture::dds(&catalog.assets(), &raw).is_ok());
}

pub(super) struct Layer {
    appearance: Key,
    resources: Key,
    used: BTreeSet<Lookup>,
    pub portrait: render::Portrait,
}
impl Layer {
    pub fn new(appearance: Key, assets: Assets<'_>, portrait: render::Portrait) -> R<Arc<Self>> {
        let used = assets.used.into_inner();
        Ok(Arc::new(Self {
            appearance,
            resources: assets.bank.fingerprint(&used)?,
            used,
            portrait,
        }))
    }
}

// Only use the resolved inputs to the scene. Slot, party membership, owner,
// equipment entity numbers and avatar status are properties of this request.
pub(super) fn appearance(m: &V, stage: &Stage) -> R<Key> {
    let mut h = Sha256::new();
    // Discard old layers when the renderer or its interpretation of a save changes.
    h.update(renderer_digest());
    h.update(stage.fingerprint(m["scene"].as_str().ok_or("missing stage")?)?);
    for k in [
        "template",
        "body",
        "body_set",
        "head",
        "hair",
        "beard",
        "horns",
        "slots",
        "dragonborn_top",
        "dragonborn_jaw",
        "dragonborn_chin",
        "effective",
        "presets",
        "colors",
        "materials",
        "script",
    ] {
        serde_json::to_writer(&mut h, &m[k])?;
        h.update([0]);
    }
    let camp = camp_clothing(m)?;
    h.update([camp as u8]);
    for layer in m["gear"].as_array().ok_or("equipment unavailable")? {
        if visible(layer, camp)? {
            serde_json::to_writer(
                &mut h,
                &[
                    &layer["slot"],
                    &layer["template"],
                    &layer["visual_template"],
                    &layer["dye"],
                ],
            )?;
        }
    }
    Ok(h.finalize().into())
}
pub(super) fn renderer_digest() -> Key {
    Sha256::new()
        .chain_update(env!("PORTRAIT_RENDERER"))
        .chain_update(gatekit_session::STOCK_DATA)
        .finalize()
        .into()
}
pub(super) fn camp_clothing(m: &V) -> R<bool> {
    match m["wardrobe_state"].as_u64() {
        Some(1) => Ok(true),
        Some(0) => Ok(false),
        // Before the first toggle the whole party outside camp has no wardrobe
        // table. A missing row in an existing table is a different case.
        None if matches!(m["role"].as_str(), Some("avatar" | "member"))
            && m["wardrobe_table_absent"] == true
            && m["camp_presence"] == false
            && m["camp_trigger"] == false =>
        {
            Ok(false)
        }
        None if m["role"] == "hireling"
            && m["camp_presence"] == true
            && m["camp_trigger"] == true =>
        {
            Ok(false)
        }
        _ => Err("unknown wardrobe state".into()),
    }
}
pub(super) fn visible(layer: &V, camp: bool) -> R<bool> {
    let slot = layer["slot"].as_u64().ok_or("unknown slot")?;
    Ok(if camp {
        slot == 17
    } else {
        matches!(slot, 1 | 2)
    })
}

#[derive(Default)]
pub(super) struct Layers(VecDeque<Arc<Layer>>);
impl Layers {
    pub fn find(&self, appearance: Key, bank: &Catalog) -> Option<Arc<Layer>> {
        self.0
            .iter()
            .rev()
            .find(|l| {
                l.appearance == appearance
                    && bank
                        .fingerprint(&l.used)
                        .is_ok_and(|key| key == l.resources)
            })
            .cloned()
    }
    pub fn retain(&mut self, layer: &Arc<Layer>) {
        self.0.retain(|l| !Arc::ptr_eq(l, layer));
        self.0.push_back(layer.clone());
        if self.0.len() > LIMIT {
            self.0.pop_front();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn wardrobe_filters_only_visible_layers() {
        for slot in 0..=18 {
            let item = json!({"slot":slot});
            assert_eq!(visible(&item, true).unwrap(), slot == 17);
            assert_eq!(visible(&item, false).unwrap(), matches!(slot, 1 | 2));
        }
        assert!(camp_clothing(&json!({"wardrobe_state":9})).is_err());
        assert!(visible(&json!({}), false).is_err());
    }
    #[test]
    fn party_uses_equipment_before_first_wardrobe_toggle() {
        let mut avatar = json!({"role":"avatar", "wardrobe_table_absent":true,
            "camp_presence":false,"camp_trigger":false,"wardrobe_state":null});
        assert!(!camp_clothing(&avatar).unwrap());
        avatar["role"] = json!("member");
        assert!(!camp_clothing(&avatar).unwrap());
        avatar["camp_presence"] = json!(true);
        assert!(camp_clothing(&avatar).is_err());
        avatar["camp_presence"] = json!(false);
        avatar["wardrobe_table_absent"] = json!(false);
        assert!(camp_clothing(&avatar).is_err());
        avatar["wardrobe_state"] = json!(1);
        assert!(camp_clothing(&avatar).unwrap());
        avatar["wardrobe_state"] = json!(0);
        assert!(!camp_clothing(&avatar).unwrap());
        avatar["wardrobe_state"] = json!(7);
        assert!(camp_clothing(&avatar).is_err());
    }
    #[test]
    fn a_new_override_invalidates_an_absent_lookup() {
        let mut catalog = Catalog::default();
        let assets = catalog.assets();
        assert!(assets.choice("ink").is_none());
        let deps = assets.used.into_inner();
        let old = catalog.fingerprint(&deps).unwrap();
        catalog.choices.insert("other".into(), A::new());
        assert_eq!(old, catalog.fingerprint(&deps).unwrap());
        catalog.choices.insert("ink".into(), A::new());
        assert_ne!(old, catalog.fingerprint(&deps).unwrap());
    }
}
