//! Decode only the requested slot. No renderer, extractor or disk image cache.
use super::*;
use crate::appcontainer::Container;
use archive::{Archive, bytes, u32le};
use image::{DynamicImage, RgbaImage};

#[cfg(test)]
mod hud;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SaveImage {
    Background,
    Preview,
    Banner,
    Avatar,
}

#[derive(Default)]
pub struct SaveArtwork {
    pub image: Option<RgbaImage>,
    pub party: Vec<Option<RgbaImage>>,
    /// Party indices of a summoned character and its verified summoner.
    pub summoners: BTreeMap<usize, usize>,
    /// A mod can change the selected DDS without changing the save itself.
    pub uses_resources: bool,
}

impl SaveArtwork {
    pub const RESOURCE_PACKS: [&'static str; 2] = ["Gustav_Textures.pak", "Shared.pak"];
}

pub(crate) fn offset(bytes_: &[u8], at: usize) -> io::Result<usize> {
    usize::try_from(u64::from_le_bytes(bytes(bytes_, at)?)).map_err(io::Error::other)
}

pub(crate) fn span(data: &[u8], at: usize, len: usize) -> io::Result<&[u8]> {
    data.get(at..)
        .and_then(|data| data.get(..len))
        .ok_or_else(|| fail("Invalid LSMF span"))
}

pub(crate) struct Components<'a> {
    pub(crate) payload: &'a [u8],
    names: &'a [u8],
    descriptors: &'a [u8],
}

impl<'a> Components<'a> {
    pub(crate) fn parse(blob: &'a [u8]) -> io::Result<Self> {
        if !blob.starts_with(b"LSMF\x01\x01\0\x08") {
            return Err(fail("Unsupported NewAge header"));
        }
        // Offsets are relative to the body. The directory contains its own
        // separate name pool. Image and component spans must precede it.
        let body = span(blob, 48, blob.len().saturating_sub(48))?;
        let at = offset(blob, 16)?;
        let payload = span(body, 0, at)?;
        let dir = span(body, at, offset(blob, 24)?)?;
        let count = u16::from_le_bytes(bytes(blob, 36)?) as usize;
        let table = u32le(blob, 32)? as usize;
        Ok(Self {
            payload,
            names: span(dir, 0, table)?,
            descriptors: span(dir, table, count * 48)?,
        })
    }

    pub(crate) fn rows(&self, component: &str, size: usize) -> io::Result<BTreeMap<u32, &'a [u8]>> {
        self.selected_rows(component, size, None)
    }

    pub(crate) fn selected_rows(
        &self,
        component: &str,
        size: usize,
        selected: Option<&[u32]>,
    ) -> io::Result<BTreeMap<u32, &'a [u8]>> {
        self.optional_rows(component, size, selected)?
            .ok_or_else(|| fail("Missing portrait component"))
    }

    pub(crate) fn optional_rows(
        &self,
        component: &str,
        size: usize,
        selected: Option<&[u32]>,
    ) -> io::Result<Option<BTreeMap<u32, &'a [u8]>>> {
        let mut result = None;
        let mut found = false;
        // A descriptor's rows belong to entities listed by its own owner
        // array. Their indices need not match any other component's order.
        let first = offset(self.payload, 24)?;
        let last = offset(self.payload, 32)?;
        let owner_table = span(self.payload, first, last.saturating_sub(first))?;
        if !owner_table.len().is_multiple_of(32) || owner_table.len() > 2 << 20 {
            return Err(fail("Invalid NewAge owner table"));
        }
        for (id, desc) in self.descriptors.as_chunks::<48>().0.iter().enumerate() {
            let length = u32le(desc, 8)? as usize;
            if length != component.len()
                || span(self.names, offset(desc, 0)?, length)? != component.as_bytes()
            {
                continue;
            }
            let count = offset(desc, 32)?;
            let limit = if selected.is_some() { 65536 } else { 256 };
            if found || count > limit || u32le(desc, 24)? as usize != size {
                return Err(fail("Ambiguous portrait component"));
            }
            found = true;
            let rows = span(self.payload, offset(desc, 40)?, count * size)?;
            for owners in owner_table.as_chunks::<32>().0 {
                if offset(owners, 16)? != id {
                    continue;
                }
                let start = offset(owners, 0)?;
                let end = offset(owners, 8)?;
                if result.is_some()
                    || offset(owners, 24)? != count
                    || end.checked_sub(start) != Some(4 * count)
                {
                    return Err(fail("Invalid NewAge ownership range"));
                }
                let entities = span(self.payload, start, 4 * count)?;
                let mut map = BTreeMap::new();
                for i in 0..count {
                    let entity = u32le(entities, i * 4)?;
                    if selected.is_some_and(|ids| !ids.contains(&entity)) {
                        continue;
                    }
                    if map.insert(entity, span(rows, i * size, size)?).is_some() {
                        return Err(fail("Repeated portrait owner"));
                    }
                }
                result = Some(map);
            }
        }
        if found && result.is_none() {
            return Err(fail("Missing NewAge ownership range"));
        }
        Ok(result)
    }

    pub(crate) fn sequence<const N: usize>(
        &self,
        row: &[u8],
        at: usize,
        limit: usize,
    ) -> io::Result<&'a [[u8; N]]> {
        let first = offset(row, at)?;
        let count = offset(row, at + 8)?
            .checked_sub(first)
            .ok_or_else(|| fail("Reversed LSMF range"))?;
        if !count.is_multiple_of(N) || count / N > limit {
            return Err(fail("Invalid LSMF sequence"));
        }
        Ok(span(self.payload, first, count)?.as_chunks::<N>().0)
    }

    pub(crate) fn entity(&self, id: u32) -> io::Result<[u8; 16]> {
        let entities = self.sequence::<16>(self.payload, 8, 1 << 20)?;
        entities
            .get(id as usize)
            .copied()
            .ok_or_else(|| fail("Missing party entity"))
    }

    // CompositionComponent contains ordered GUID references. Component owner
    // indices instead refer into the level's EntityId array. Check the
    // reciprocal MemberComponent link before trusting a party position.
    fn active(&self) -> io::Result<Vec<u32>> {
        let members = self.rows("game.party.v0.MemberComponent", 48)?;
        let mut ids = BTreeMap::new();
        for (&owner, &member) in &members {
            if ids.insert(self.entity(owner)?, (owner, member)).is_some() {
                return Err(fail("Duplicate party entity GUID"));
            }
        }
        let parties = self.rows("game.party.v0.CompositionComponent", 32)?;
        let mut result = Vec::new();
        for (id, row) in parties {
            let party = self.entity(id)?;
            for group in self.sequence::<48>(row, 16, 64)? {
                for reference in self.sequence::<8>(group, 32, 64)? {
                    let guid = bytes::<16>(self.payload, offset(reference, 0)?)?;
                    let (owner, member) = ids
                        .remove(&guid)
                        .ok_or_else(|| fail("Unknown or repeated party member"))?;
                    if bytes::<16>(self.payload, offset(member, 16)?)? != party
                        || member[..16] != group[..16]
                        || member[24..40] != group[16..32]
                    {
                        return Err(fail("Inconsistent party membership"));
                    }
                    result.push(owner);
                }
            }
        }
        Ok(result)
    }

    pub(crate) fn named_avatar(&self, name: &str) -> io::Result<u32> {
        let members = self.rows("game.party.v0.MemberComponent", 48)?;
        let avatars = self.rows("game.avatar.v0.AvatarComponent", 16)?;
        let stats = self.rows(
            "game.character_creation.v1.CharacterCreationStatsComponent",
            88,
        )?;
        let mut matched = None;
        for (&id, row) in &stats {
            if !members.contains_key(&id)
                || !avatars.contains_key(&id)
                || name.is_empty()
                || span(self.payload, offset(row, 56)?, u32le(row, 64)? as usize)?
                    != name.as_bytes()
            {
                continue;
            }
            if matched.replace(id).is_some() {
                return Err(fail("Ambiguous avatar name"));
            }
        }
        matched.ok_or_else(|| fail("Missing avatar name"))
    }

    fn ordered_owners(
        &self,
        positions: impl ExactSizeIterator<Item = (usize, Option<u64>)>,
    ) -> io::Result<Vec<u32>> {
        let active = self.active()?;
        if active.len() != positions.len() || active.len() > 64 {
            return Err(fail("Mismatched active party size"));
        }
        let mut result = Vec::new();
        let experience =
            self.optional_rows("game.experience.v0.ExperienceComponent", 12, Some(&active))?;
        for (index, xp) in positions {
            let id = *active
                .get(index)
                .ok_or_else(|| fail("Missing party member"))?;
            if let Some(xp) = xp
                && let Some(total) = experience.as_ref().and_then(|values| values.get(&id))
                && u64::from(u32le(total, 0)?) != xp
            {
                return Err(fail("Party order differs from the save metadata"));
            }
            result.push(id)
        }
        Ok(result)
    }

    // Reconstruction and its icon fallback use the same original indices.
    // A leader match is only needed to label the host, never to join a guest.
    pub(crate) fn roster(&self, info: &Value) -> io::Result<Vec<u32>> {
        let labels = info["Active Party"]["Characters"]
            .as_array()
            .ok_or_else(|| fail("Missing active party"))?;
        self.ordered_owners(
            labels
                .iter()
                .map(|m| m["Experience Points (Total)"].as_u64())
                .enumerate(),
        )
    }

    pub(crate) fn players(&self, active: &[u32]) -> io::Result<BTreeMap<u32, &'a [u8]>> {
        let mut members = self.selected_rows("game.party.v0.MemberComponent", 48, Some(active))?;
        let summons = self
            .optional_rows("game.summons.v2.IsSummonComponent", 48, Some(active))?
            .unwrap_or_default();
        members.retain(|owner, row| row[40] == 1 && !summons.contains_key(owner));
        Ok(members)
    }

    fn owners(&self, characters: &[Value], leader: &str) -> io::Result<Vec<u32>> {
        let result = self.ordered_owners(characters.iter().map(|m| {
            (
                m["party_index"].as_u64().unwrap_or(u64::MAX) as usize,
                m["experience"].as_u64(),
            )
        }))?;
        let Some(primary) = result.first() else {
            return Ok(result);
        };
        let avatars = self.rows("game.avatar.v0.AvatarComponent", 16)?;
        if !avatars.contains_key(primary)
            || (avatars.len() > 1
                && self
                    .named_avatar(leader)
                    .is_ok_and(|named| named != *primary))
        {
            return Err(fail("Inconsistent party leader"));
        }
        Ok(result)
    }

    fn linked_summons(&self, owners: &[u32]) -> io::Result<BTreeMap<usize, usize>> {
        let summons = self.rows("game.summons.v2.IsSummonComponent", 48)?;
        let containers = self.rows("game.summons.v0.ContainerComponent", 48)?;
        let mut links = BTreeMap::new();
        for (index, id) in owners.iter().copied().enumerate() {
            let Some(row) = summons.get(&id) else {
                continue;
            };
            let owner = bytes::<16>(self.payload, offset(row, 0)?)?;
            if bytes::<16>(self.payload, offset(row, 40)?)? != owner {
                continue;
            }
            let Some(parent) = owners
                .iter()
                .position(|&key| self.entity(key).ok() == Some(owner))
            else {
                continue;
            };
            let Some(container) = containers.get(&owners[parent]) else {
                continue;
            };
            let summon = self.entity(id)?;
            for link in self.sequence::<24>(container, 0, 256)? {
                if bytes::<16>(self.payload, offset(link, 16)?)? == summon && index != parent {
                    links.insert(index, parent);
                }
            }
        }
        Ok(links)
    }

    fn snapshot_icons(
        &self,
        tree: &[lsf::Node],
        info: &Value,
        characters: &mut [Value],
        rendered: &[Option<RgbaImage>],
    ) -> io::Result<Vec<u32>> {
        let active = self.roster(info)?;
        let players = self.players(&active)?;
        // Undo the display-only avatar promotion before joining by owner.
        characters.sort_by_key(|m| m["party_index"].as_u64());
        let _ = self.assign_icons(tree, characters, &active);
        for (i, (character, owner)) in characters.iter_mut().zip(&active).enumerate() {
            if !players.contains_key(owner) || rendered.get(i).is_some_and(Option::is_some) {
                character["icon"] = Value::Null;
            }
        }
        Ok(active)
    }

    // A summon can occur in SaveInfo and Composition while absent from
    // PartyMetaData. Rejoin the main actors in the original party order
    // and check each ID against the icon list owned by that entity.
    fn assign_icons(
        &self,
        tree: &[lsf::Node],
        characters: &mut [Value],
        owners: &[u32],
    ) -> io::Result<()> {
        if characters.len() != owners.len() || characters.iter().all(|c| c["icon"].is_string()) {
            return Ok(());
        }
        let members = self.rows("game.party.v0.MemberComponent", 48)?;
        let rows = self.selected_rows("game.icons.v2.Component", 16, Some(owners))?;
        let mut players = (0..owners.len())
            .filter(|&i| {
                members
                    .get(&owners[i])
                    .is_some_and(|member| member[40] == 1)
            })
            .collect::<Vec<_>>();
        players.sort_by_key(|&i| characters[i]["party_index"].as_u64());
        let metadata = saves::icon_names(tree);
        for (index, &owner) in owners.iter().enumerate() {
            let Some(row) = rows.get(&owner) else {
                continue;
            };
            let mut confirmed = BTreeSet::new();
            for record in self.sequence::<24>(row, 0, 32)? {
                let len = u32le(record, 8)? as usize;
                if len == 0 || len > 1024 {
                    continue;
                }
                let name = span(self.payload, offset(record, 0)?, len)?;
                confirmed.insert(std::str::from_utf8(name).map_err(io::Error::other)?);
            }
            if let Some(i) = players.iter().position(|&key| key == index)
                && players.len() == metadata.len()
                && let Some(id) = metadata[i]
            {
                if confirmed.contains(id) {
                    characters[index]["icon"] = json!(id)
                }
            } else if confirmed.len() == 1 {
                characters[index]["icon"] = json!(confirmed.first());
            }
        }
        Ok(())
    }

    fn webp(&self, icon: &[u8]) -> io::Result<&'a [u8]> {
        let start = offset(icon, 0)?;
        let end = offset(icon, 8)?;
        let data = span(self.payload, start, end.saturating_sub(start))?;
        if data.len() > 4 << 20
            || !data.starts_with(b"RIFF")
            || data.get(8..12) != Some(b"WEBP")
            || u32le(data, 4)? as usize + 8 != data.len()
        {
            return Err(fail("Invalid saved portrait"));
        }
        Ok(data)
    }
    // A named Origin icon can have a component row with two null offsets.
    // Only that exact pair denotes absence. Validate every other range.
    #[cfg(any(test, feature = "portrait-research"))]
    fn embedded(&self, icon: &[u8]) -> io::Result<Option<&'a [u8]>> {
        if icon == [0xff; 16] {
            return Ok(None);
        }
        self.webp(icon).map(Some)
    }

    fn portrait(&self, icon: &[u8]) -> io::Result<DynamicImage> {
        artwork::decode(self.webp(icon)?)
    }
}

fn custom(archive: &mut Archive) -> io::Result<Vec<u8>> {
    let globals = archive.read_bounded("Globals.lsf", 64 << 20)?;
    lsf::new_age(&globals)
}

pub(crate) mod dds;

fn dds(data: &[u8]) -> io::Result<DynamicImage> {
    dds::decode(data, 2048).map(DynamicImage::ImageRgba8)
}

fn stock_pak(root: &Path, ac: &Container, pak: &str) -> io::Result<Archive> {
    let data = crate::appcontainer::shared_source(root)?.join("Data");
    let view = ac.base().join("GameView/Workspace");
    let receipt = if view.join("GateKit/Cache/retail-paks.json").try_exists()? {
        &view
    } else {
        root
    };
    Archive::from_file(crate::installation::read_resource(receipt, &data, pak)?)
}

fn portrait_name(path: &str) -> Option<&str> {
    let (folder, file) = path.rsplit_once('/')?;
    if !folder.ends_with("/GUI/Assets/Portraits") {
        return None;
    }
    let (key, ext) = file.rsplit_once('.')?;
    ext.eq_ignore_ascii_case("dds").then_some(key)
}

type Textures = BTreeMap<String, Option<RgbaImage>>;

fn candidates<'key>(
    archive: &Archive,
    keys: &BTreeSet<&'key str>,
) -> BTreeMap<&'key str, Option<String>> {
    let mut paths = BTreeMap::new();
    for name in archive.names() {
        if let Some(key) = portrait_name(name).and_then(|key| keys.get(key)) {
            paths
                .entry(*key)
                .and_modify(|path| *path = None)
                .or_insert_with(|| Some(name.to_owned()));
        }
    }
    paths
}

fn read_images(
    archive: &mut Archive,
    paths: BTreeMap<&str, Option<String>>,
    images: &mut Textures,
) {
    for (key, path) in paths {
        images
            .entry(key.to_owned())
            .and_modify(|image| *image = None)
            .or_insert_with(|| {
                dds(&archive.read(&path?).ok()?)
                    .ok()
                    .map(|image| artwork::crop(image, 128, 128))
            });
    }
}

fn textures(root: &Path, ac: &Container, keys: &BTreeSet<&str>) -> Textures {
    let mut images = overrides(ac, keys).unwrap_or_default();
    for pack in SaveArtwork::RESOURCE_PACKS {
        let wanted = keys
            .iter()
            .copied()
            .filter(|id| !images.contains_key(*id))
            .collect::<BTreeSet<_>>();
        if wanted.is_empty() {
            break;
        }
        if let Ok(mut archive) = stock_pak(root, ac, pack) {
            let paths = candidates(&archive, &wanted);
            read_images(&mut archive, paths, &mut images);
        }
    }
    images
}

// CharacterIconID is an archive member basename, never a local path. Honor
// active profile PAKs and metadata-free overrides. Avoid guessing if several
// different archives supply the same icon.
fn overrides(
    ac: &Container,
    keys: &BTreeSet<&str>,
) -> io::Result<BTreeMap<String, Option<RgbaImage>>> {
    let mut images = BTreeMap::new();
    if keys.is_empty() {
        return Ok(images);
    }
    let player = ac.player();
    let settings = player.join("PlayerProfiles/Public/modsettings.lsx");
    let _settings = crate::player::hold_route(settings.parent().unwrap())?;
    let enabled = crate::mods::selected(&modules::settings(&settings)?)?;
    let mods = profile::resolve(&player.join("Mods"))?;
    let _pins = crate::player::hold_route(&mods)?;
    for path in entries(&mods)? {
        if !extension(&path, "pak") || validate_writable_file(&path).is_err() {
            continue;
        }
        let Ok(mut archive) = Archive::open(&path) else {
            continue;
        };
        let paths = candidates(&archive, keys);
        if paths.is_empty() {
            continue;
        }
        if archive.names().any(|n| n.ends_with("/meta.lsx"))
            && !modules::inspect(&path, &mut Vec::new())?
                .iter()
                .any(|m| enabled.iter().any(|(id, _)| *id == m.uuid))
        {
            continue;
        }
        read_images(&mut archive, paths, &mut images);
    }
    Ok(images)
}

fn party_artwork(
    root: &Path,
    ac: &Container,
    archive: &mut Archive,
    kind: SaveImage,
    rendered: Option<&[Option<RgbaImage>]>,
) -> io::Result<SaveArtwork> {
    let first_only = kind == SaveImage::Avatar;
    let info: Value = serde_json::from_slice(&archive.read_bounded("SaveInfo.json", 4 << 20)?)?;
    let tree = lsf::decode(&archive.read_bounded("meta.lsf", 16 << 20)?)?;
    let leader = saves::metadata(&tree)?
        .get("LeaderName")
        .map_or("", String::as_str);
    let mut characters = saves::party(&tree, &info, leader);
    let count = if first_only {
        characters.len().min(1)
    } else {
        characters.len()
    };
    let blob = (rendered.is_some()
        || characters[..count]
            .iter()
            .any(|v| v["icon"] == "CustomIconSet" || v["icon"].is_null()))
    .then(|| custom(archive).ok())
    .flatten();
    let components = blob.as_deref().and_then(|b| Components::parse(b).ok());
    let mut summoners = BTreeMap::new();
    let owners = if let Some(rendered) = rendered {
        let data = components
            .as_ref()
            .ok_or_else(|| fail("Missing party ownership"))?;
        Some(data.snapshot_icons(&tree, &info, &mut characters, rendered)?)
    } else {
        components.as_ref().and_then(|data| {
            // The standalone reader can identify a uniquely named avatar
            // even when the rest of the group is incomplete.
            let ids = data
                .owners(&characters, leader)
                .or_else(|_| data.named_avatar(leader).map(|id| vec![id]))
                .ok()?;
            let _ = data.assign_icons(&tree, &mut characters, &ids);
            if !first_only {
                summoners = data.linked_summons(&ids).unwrap_or_default();
            }
            Some(ids)
        })
    };
    let icons = components.as_ref().and_then(|data| {
        data.rows("game.icon.v0.CharacterCreationCustomIconComponent", 16)
            .ok()
    });
    let members = &characters[..count];
    let keys = members
        .iter()
        .filter_map(|item| item["icon"].as_str())
        .filter(|key| !matches!(*key, "CustomIconSet" | ""))
        .collect();
    let images = textures(root, ac, &keys);
    let mut portraits = Vec::with_capacity(count);
    for (index, character) in members.iter().enumerate() {
        let id = character["icon"].as_str().unwrap_or_default();
        let render = || -> Option<RgbaImage> {
            if id == "CustomIconSet" {
                let owner = owners.as_ref()?.get(index)?;
                let icon = icons.as_ref()?.get(owner)?;
                let portrait = components.as_ref()?.portrait(icon).ok()?;
                return Some(artwork::crop(portrait, 128, 128));
            }
            images.get(id)?.clone()
        };
        portraits.push(render());
    }
    Ok(SaveArtwork {
        party: portraits,
        summoners,
        uses_resources: !keys.is_empty(),
        image: None,
    })
}

/// Inspect the most recent complete slot or an explicitly supplied LSV copy.
/// Entity indices are local to one save. Compare separate saves by GUID.
#[cfg(feature = "portrait-research")]
pub fn portrait_snapshot(root: &Path) -> io::Result<Value> {
    if root.is_file() && extension(root, "lsv") {
        return evidence(&mut Archive::open(root)?);
    }
    let saves = latest_save(root, &|_| Ok(()))?;
    let row = &saves["saves"][0];
    let name = row["slot"]
        .as_str()
        .ok_or_else(|| fail("No complete saved game"))?;
    let ac = Container::reopen(root)?;
    let story = profile::resolve(&ac.player().join("PlayerProfiles/Public/Savegames/Story"))?;
    let mut slot = saves::Snapshot::open(&slots::slot(&story, name)?)?;
    if row["version_key"] != slot.version {
        return Err(fail("The save changed during inspection"));
    }
    let observed = evidence(&mut slot.archive)?;
    slot.confirm()?;
    Ok(observed)
}

#[cfg(feature = "portrait-research")]
fn evidence(archive: &mut Archive) -> io::Result<Value> {
    let info: Value = serde_json::from_slice(&archive.read("SaveInfo.json")?)?;
    let tree = lsf::decode(&archive.read("meta.lsf")?)?;
    let meta = saves::metadata(&tree)?;
    let leader = meta.get("LeaderName").map_or("", String::as_str);
    let mut party = saves::party(&tree, &info, leader);
    let globals = archive.read_bounded("Globals.lsf", 64 << 20)?;
    let blob = lsf::new_age(&globals)?;
    let components = Components::parse(&blob)?;
    let owners = components
        .owners(&party, leader)
        .map_err(|err| fail(&format!("Resolving party owners: {err}")))?;
    let entities = owners
        .iter()
        .map(|&id| components.entity(id))
        .collect::<io::Result<Vec<_>>>()?;
    let creators = lsf::creators(&globals, &entities)?;
    components.assign_icons(&tree, &mut party, &owners)?;
    let summoners = components.linked_summons(&owners).unwrap_or_default();
    let icons = components
        .rows("game.icon.v0.CharacterCreationCustomIconComponent", 16)
        .unwrap_or_default();
    let mut entries = BTreeMap::new();
    for (index, (member, owner)) in party.iter().zip(owners.iter().copied()).enumerate() {
        let mut entry = json!({"origin":member["origin"],"index":member["party_index"],"owner":owner,
            "icon":member["icon"],"level":member["level"],"race":member["race"]});
        if let Some(&i) = summoners.get(&index) {
            entry["summoner"] = json!(lsf::guid(&components.entity(owners[i])?)?);
        }
        if let Some(icon) = icons.get(&owner)
            && let Some(image) = components
                .embedded(icon)
                .map_err(|err| fail(&format!("Reading portrait for entity {owner}: {err}")))?
        {
            entry["length"] = json!(image.len());
            entry["sha256"] = json!(format!("{:x}", Sha256::digest(image)));
        }
        if let Some(creator) = creators.get(&entities[index]) {
            entry["actor_uuid"] = json!(creator.actor);
            entry["template_id"] = json!(creator.template);
        }
        let guid = lsf::guid(&entities[index])?;
        entries.insert(guid, entry);
    }
    let date = meta
        .get("SaveTime")
        .and_then(|n| n.parse().ok())
        .and_then(|n| time::OffsetDateTime::from_unix_timestamp(n).ok())
        .and_then(|date| {
            date.format(&time::format_description::well_known::Rfc3339)
                .ok()
        });
    Ok(json!({"campaign":meta.get("GameSessionID"),"date":date,"members":entries}))
}

fn selected_slot(
    root: &Path,
    name: &str,
    version: &str,
) -> io::Result<(Container, saves::Snapshot)> {
    let ac = Container::reopen(root)?;
    let story = profile::resolve(&ac.player().join("PlayerProfiles/Public/Savegames/Story"))?;
    let dir = slots::slot(&story, name)?;
    let slot = saves::Snapshot::open(&dir)?;
    if slot.version != version {
        return Err(fail("Save changed since selection"));
    }
    Ok((ac, slot))
}

#[cfg(feature = "portraits")]
pub(crate) fn stock_party(
    root: &Path,
    name: &str,
    version: &str,
    rendered: &[Option<RgbaImage>],
) -> io::Result<Vec<Option<RgbaImage>>> {
    let (ac, mut slot) = selected_slot(root, name, version)?;
    let images = party_artwork(
        root,
        &ac,
        &mut slot.archive,
        SaveImage::Preview,
        Some(rendered),
    )
    .unwrap_or_default();
    slot.confirm()?;
    Ok(images.party)
}

pub fn save_artwork(
    root: &Path,
    name: &str,
    version: &str,
    kind: SaveImage,
) -> io::Result<SaveArtwork> {
    let (ac, mut slot) = selected_slot(root, name, version)?;
    let mut result = if matches!(kind, SaveImage::Banner | SaveImage::Background) {
        SaveArtwork::default()
    } else {
        party_artwork(root, &ac, &mut slot.archive, kind, None).unwrap_or_default()
    };
    if kind != SaveImage::Avatar {
        result.image = slot
            .preview()
            .and_then(|data| artwork::decode(&data))
            .ok()
            .map(|image| {
                if kind == SaveImage::Banner {
                    artwork::fade(image, 256, 96)
                } else {
                    image.thumbnail(960, 540).into_rgba8()
                }
            });
    }
    slot.confirm()?;
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_paired_null_offsets_mean_no_embedded_portrait() {
        let data = Components {
            payload: b"RIFF\x04\0\0\0WEBP",
            names: &[],
            descriptors: &[],
        };
        assert_eq!(data.embedded(&[0xff; 16]).unwrap(), None);
        let mut range = [0xff; 16];
        range[..8].fill(0);
        assert!(data.embedded(&range).is_err());
        range[8..].fill(0);
        assert!(data.embedded(&range).is_err());
        range[8] = 12;
        assert_eq!(data.embedded(&range).unwrap(), Some(data.payload));
        range[..8].fill(0xff);
        assert!(data.embedded(&range).is_err());
    }

    #[cfg(feature = "portrait-research")]
    #[test]
    #[ignore = "Set GATEKIT_TEST_SAVE, GATEKIT_TEST_SAVE_SHA256 and GATEKIT_TEST_HOST_UUID for a solo LSV copy"]
    fn saved_actor_id_matches_the_independently_observed_host() -> io::Result<()> {
        let path =
            crate::profile::resolve(Path::new(&std::env::var_os("GATEKIT_TEST_SAVE").unwrap()))?;
        let sha = std::env::var("GATEKIT_TEST_SAVE_SHA256").unwrap();
        let expected = std::env::var("GATEKIT_TEST_HOST_UUID").unwrap();
        assert!(crate::digest(&path)?.eq_ignore_ascii_case(&sha));
        let report = portrait_snapshot(&path)?;
        let members = report["members"].as_object().unwrap();
        assert_eq!(members.len(), 1);
        let member = members.values().next().unwrap();
        assert_eq!(member["actor_uuid"], expected);
        assert!(member["template_id"].is_string());
        assert!(crate::digest(&path)?.eq_ignore_ascii_case(&sha));
        println!("{report}");
        Ok(())
    }

    #[test]
    fn deployed_portrait_override_is_exact_and_profile_local() -> io::Result<()> {
        use super::super::tests::{fixture, pack};
        fixture(|_, root, other| {
            let ac = Container::reopen(root)?;
            let mods = ac.player().join("Mods");
            fs::create_dir_all(&mods)?;
            let data = pack(&[("Mods/Example/GUI/Assets/Portraits/Avatar.DDS", &{
                let mut dds = [0u8; 136];
                dds[..4].copy_from_slice(b"DDS ");
                dds[4] = 124;
                dds[12] = 4;
                dds[16] = 4;
                dds[84..88].copy_from_slice(b"DXT1");
                dds[128..130].copy_from_slice(&0xf800u16.to_le_bytes());
                dds
            })]);
            let ids = BTreeSet::from(["Avatar", "Missing"]);
            fs::write(mods.join("A.pak"), &data)?;
            let first = overrides(&ac, &ids)?;
            assert_eq!(first["Avatar"].as_ref().unwrap()[(0, 0)][0], 255);
            assert!(!first.contains_key("Missing"));
            assert!(overrides(&Container::reopen(other)?, &ids)?.is_empty());
            fs::write(mods.join("B.pak"), data)?;
            assert!(overrides(&ac, &ids)?["Avatar"].is_none());
            Ok(())
        })
    }

    #[test]
    fn avatars_join_by_entity_even_when_names_and_icon_order_differ() -> io::Result<()> {
        let mut payload = vec![0u8; 640];
        let mut names = Vec::new();
        let mut descriptors = vec![0u8; 48 * 4];
        payload[24..32].copy_from_slice(&40u64.to_le_bytes());
        payload[32..40].copy_from_slice(&168u64.to_le_bytes());
        for (i, (name, width, start)) in [
            ("game.avatar.v0.AvatarComponent", 16u32, 200u64),
            ("game.party.v0.MemberComponent", 48, 232),
            (
                "game.character_creation.v1.CharacterCreationStatsComponent",
                88,
                328,
            ),
            ("game.icon.v0.CharacterCreationCustomIconComponent", 16, 504),
        ]
        .into_iter()
        .enumerate()
        {
            let base = 48 * i;
            descriptors[base..base + 8].copy_from_slice(&names.len().to_le_bytes());
            descriptors[base + 8..base + 12].copy_from_slice(&(name.len() as u32).to_le_bytes());
            descriptors[base + 24..base + 28].copy_from_slice(&width.to_le_bytes());
            descriptors[base + 32] = 2;
            descriptors[base + 40..base + 48].copy_from_slice(&start.to_le_bytes());
            names.extend_from_slice(name.as_bytes());
            let at = 40 + 32 * i;
            payload[at] = 168 + 8 * i as u8;
            payload[at + 8] = 176 + 8 * i as u8;
            payload[at + 16] = i as u8;
            payload[at + 24] = 2;
            let ids = if i == 3 { [9, 3] } else { [3, 9] };
            payload[168 + 8 * i] = ids[0];
            payload[172 + 8 * i] = ids[1];
        }
        for (index, (name, color)) in [("Tav", [0, 0, 255, 255]), ("Rin", [255, 0, 0, 255])]
            .into_iter()
            .enumerate()
        {
            let at = 328 + 88 * index + 56;
            let off = payload.len();
            payload[at..at + 8].copy_from_slice(&off.to_le_bytes());
            payload[at + 8] = 3;
            payload.extend_from_slice(name.as_bytes());
            let mut output = io::Cursor::new(Vec::new());
            RgbaImage::from_pixel(2, 2, image::Rgba(color))
                .write_to(&mut output, image::ImageFormat::WebP)
                .map_err(io::Error::other)?;
            let at = 504 + 16 * index;
            let off = payload.len();
            payload[at..at + 8].copy_from_slice(&off.to_le_bytes());
            payload.extend_from_slice(&output.into_inner());
            let end = payload.len();
            payload[at + 8..at + 16].copy_from_slice(&end.to_le_bytes());
        }
        let components = Components {
            payload: &payload,
            names: &names,
            descriptors: &descriptors,
        };
        let icons = components.rows("game.icon.v0.CharacterCreationCustomIconComponent", 16)?;
        assert_eq!(
            components
                .portrait(icons[&components.named_avatar("Tav")?])?
                .into_rgba8()[(0, 0)][0],
            255
        );
        assert_eq!(
            components
                .portrait(icons[&components.named_avatar("Rin")?])?
                .into_rgba8()[(0, 0)][2],
            255
        );
        assert!(components.named_avatar("Guardian").is_err());
        let second = offset(&payload, 328 + 88 + 56)?;
        payload[second..second + 3].copy_from_slice(b"Tav");
        let duplicate = Components {
            payload: &payload,
            names: &names,
            descriptors: &descriptors,
        };
        assert!(duplicate.named_avatar("Tav").is_err());
        Ok(())
    }

    #[test]
    fn party_order_follows_saved_guids_and_reciprocal_membership() -> io::Result<()> {
        let mut payload = vec![0u8; 40 + 5 * 16 + 7 * 32];
        let mut names = Vec::new();
        let mut descriptors = Vec::new();
        fn write(data: &mut [u8], at: usize, value: usize) {
            data[at..at + 8].copy_from_slice(&value.to_le_bytes());
        }
        // Five entity IDs, then component ownership ranges. The composition
        // itself has local entity index zero, which is a valid owner.
        write(&mut payload, 8, 40);
        write(&mut payload, 16, 120);
        write(&mut payload, 24, 120);
        write(&mut payload, 32, 120 + 7 * 32);
        for id in 0..5 {
            payload[40 + 16 * id] = 0xb0 + id as u8;
        }
        let group = payload.len();
        payload.resize(group + 48, 0);
        payload[group] = 10;
        payload[group + 16] = 20;
        write(&mut payload, group + 32, group + 48);
        write(&mut payload, group + 40, group + 80);
        for id in [3usize, 4, 1, 2] {
            payload.extend_from_slice(&(40 + 16 * id).to_le_bytes());
        }
        let mut insert = |name: &str, width: usize, owners: &[u32]| {
            let n = descriptors.len() / 48;
            descriptors.extend_from_slice(&names.len().to_le_bytes());
            descriptors.extend_from_slice(&name.len().to_le_bytes());
            descriptors.extend_from_slice(&0usize.to_le_bytes());
            descriptors.extend_from_slice(&width.to_le_bytes());
            descriptors.extend_from_slice(&owners.len().to_le_bytes());
            names.extend_from_slice(name.as_bytes());
            let start = payload.len();
            for id in owners {
                payload.extend_from_slice(&id.to_le_bytes())
            }
            let rows = payload.len();
            let base = 120 + n * 32;
            for (i, value) in [start, rows, n, owners.len()].into_iter().enumerate() {
                write(&mut payload, base + 8 * i, value);
            }
            descriptors.extend_from_slice(&rows.to_le_bytes());
            payload.resize(rows + width * owners.len(), 0);
            rows
        };
        let composition = insert("game.party.v0.CompositionComponent", 32, &[0]);
        let members = insert("game.party.v0.MemberComponent", 48, &[4, 3, 2, 1]);
        let totals = insert("game.experience.v0.ExperienceComponent", 12, &[1, 2, 3, 4]);
        insert("game.avatar.v0.AvatarComponent", 16, &[1, 3]);
        let summon = insert("game.summons.v2.IsSummonComponent", 48, &[4]);
        let container = insert("game.summons.v0.ContainerComponent", 48, &[1]);
        let icons = insert("game.icons.v2.Component", 16, &[1, 2, 3, 4]);
        write(&mut payload, composition + 16, group);
        write(&mut payload, composition + 24, group + 48);
        for i in 0..4 {
            let row = members + 48 * i;
            payload[row] = 10;
            write(&mut payload, row + 16, 40);
            payload[row + 24] = 20;
            payload[row + 40] = u8::from(i != 0);
            write(&mut payload, totals + 12 * i, 100 * (i + 1));
        }
        // A familiar appears between two players and has a single icon.
        // PartyMetaData lists only the three players, one in disguise.
        write(&mut payload, summon, 40 + 16);
        write(&mut payload, summon + 40, 40 + 16);
        let stack = payload.len();
        payload.resize(stack + 24, 0);
        write(&mut payload, container, stack);
        write(&mut payload, container + 8, stack + 24);
        write(&mut payload, stack + 16, 40 + 4 * 16);
        for (i, keys) in [
            &["CustomIconSet"][..],
            &["Base", "CustomIconSet"],
            &["Base", "CustomIconSet", "Dragonborn"],
            &["Raven"],
        ]
        .into_iter()
        .enumerate()
        {
            let at = payload.len();
            let end = at + 24 * keys.len();
            payload.resize(end, 0);
            write(&mut payload, icons + i * 16, at);
            write(&mut payload, icons + i * 16 + 8, end);
            for (j, key) in keys.iter().enumerate() {
                let pos = payload.len();
                write(&mut payload, at + j * 24, pos);
                write(&mut payload, at + j * 24 + 8, key.len());
                payload.extend_from_slice(key.as_bytes());
            }
        }
        let view = Components {
            payload: &payload,
            descriptors: &descriptors,
            names: &names,
        };
        let mut characters = [(2, 100), (0, 300), (1, 400), (3, 200)]
            .map(|(index, xp)| json!({"party_index":index,"experience":xp,"origin":"Generic"}));
        assert_eq!(view.active()?, [3, 4, 1, 2]);
        let owners = view.owners(&characters, "Tav")?;
        assert_eq!(owners, [1, 3, 4, 2]);
        let mut tree = vec![lsf::Node {
            name: "PartyMetaData".into(),
            parent: None,
            attrs: BTreeMap::new(),
        }];
        for key in ["Dragonborn", "CustomIconSet", "CustomIconSet"] {
            tree.push(lsf::Node {
                name: "CharacterMetaData".into(),
                parent: Some(0),
                attrs: BTreeMap::from([("CharacterIconID".into(), key.into())]),
            });
        }
        view.assign_icons(&tree, &mut characters, &owners)?;
        assert_eq!(
            characters.each_ref().map(|v| v["icon"].as_str().unwrap()),
            ["CustomIconSet", "Dragonborn", "Raven", "CustomIconSet"]
        );
        assert_eq!(view.linked_summons(&owners)?, BTreeMap::from([(2, 0)]));
        // Snapshot layers stay in composition order, including holes for
        // the familiar and for a player who was already reconstructed.
        let mut info = json!({"Active Party":{"Characters":[
            {"Experience Points (Total)":300}, {"Experience Points (Total)":400},
            {"Experience Points (Total)":100}, {"Experience Points (Total)":200}
        ]}});
        let mut fallback = characters.clone();
        let rendered = [None, None, Some(RgbaImage::new(1, 1))];
        assert_eq!(
            view.snapshot_icons(&tree, &info, &mut fallback, &rendered)?,
            [3, 4, 1, 2]
        );
        assert_eq!(
            fallback.each_ref().map(|m| m["icon"].as_str()),
            [Some("Dragonborn"), None, None, Some("CustomIconSet")]
        );
        info["Active Party"]["Characters"]
            .as_array_mut()
            .unwrap()
            .swap(0, 2);
        assert!(view.roster(&info).is_err());
        assert!(
            view.snapshot_icons(&tree, &info, &mut fallback, &[])
                .is_err()
        );
        assert!(view.owners(&characters[1..], "Tav").is_err());
        characters[1]["experience"] = json!(500);
        assert!(view.owners(&characters, "Tav").is_err());
        write(&mut payload, stack + 16, 40 + 2 * 16);
        assert!(
            Components {
                payload: &payload,
                descriptors: &descriptors,
                names: &names
            }
            .linked_summons(&owners)?
            .is_empty()
        );
        payload[members + 24] = 21;
        assert!(
            Components {
                payload: &payload,
                descriptors: &descriptors,
                names: &names
            }
            .active()
            .is_err()
        );
        payload[members + 24] = 20;
        write(&mut payload, group + 48, 40 + 16 * 4);
        assert!(
            Components {
                payload: &payload,
                descriptors: &descriptors,
                names: &names
            }
            .active()
            .is_err()
        );
        Ok(())
    }

    #[test]
    fn truncated_directory_and_overflow_are_rejected() {
        let mut blob = [0; 48];
        blob[..8].copy_from_slice(b"LSMF\x01\x01\0\x08");
        blob[36] = 1;
        assert!(Components::parse(&blob).is_err());
        blob[16..24].fill(255);
        assert!(Components::parse(&blob).is_err());
        assert!(dds(b"DDS ").is_err());
    }

    #[test]
    #[ignore = "Set GATEKIT_TEST_PROFILE to a local profile with a saved avatar"]
    fn reference() -> io::Result<()> {
        let root =
            PathBuf::from(std::env::var_os("GATEKIT_TEST_PROFILE").unwrap()).canonicalize()?;

        let saves = latest_save(&root, &|_| Ok(()))?;
        let row = &saves["saves"][0];
        eprintln!(
            "{} {} {} {}",
            row["slot"], row["character"], row["party"], row["play_time"]
        );
        let name = row["slot"].as_str().unwrap();
        let version = row["version_key"].as_str().unwrap();
        let art = save_artwork(&root, name, version, SaveImage::Preview)?;
        assert!(art.image.is_some());
        assert_eq!(art.party.len(), row["party"].as_array().unwrap().len());
        for (index, image) in art.party.iter().enumerate() {
            assert!(image.is_some(), "missing party member {index}");
        }
        let avatar = art.party[0].as_ref().unwrap();
        if let Some(path) = std::env::var_os("GATEKIT_TEST_PORTRAIT_OUTPUT") {
            avatar
                .write_to(&mut fs::File::create_new(path)?, image::ImageFormat::Png)
                .map_err(io::Error::other)?;
        }
        assert!(save_artwork(&root, name, "stale", SaveImage::Avatar).is_err());
        Ok(())
    }
}
