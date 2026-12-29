//! Retail client dialogue observations. No story or game content dependency.
//! The ECS key, selected character, view models and registrations have to
//! agree. The provider samples by copying bytes. It owns no input context.
use super::*;
use serde::Serialize;
use sha2::{Digest, Sha256};

#[derive(PartialEq, Eq)]
pub struct Observation {
    pub actor: u64,
    pub model: Option<Model>,
    pub evidence: Value,
    // Compared only between the two copies in a single observation.
    identity: Vec<u64>,
}

#[derive(PartialEq, Eq, Serialize)]
pub struct Model {
    #[serde(rename = "DialogInstanceID")]
    pub instance: i32,
    #[serde(rename = "ShowAnswers")]
    pub show: bool,
    #[serde(rename = "ContinueAnswer")]
    pub continuation: Continuation,
    pub body: Body,
    #[serde(rename = "Answers")]
    pub answers: Vec<Answer>,
}

#[derive(PartialEq, Eq, Serialize)]
pub struct Continuation {
    pub binding: &'static str,
    pub collection_index: Option<usize>,
}

#[derive(PartialEq, Eq, Serialize)]
pub struct Answer {
    pub collection_index: usize,
    #[serde(rename = "AnswerIdx")]
    pub index: u32,
    #[serde(rename = "Enabled")]
    pub enabled: bool,
    #[serde(rename = "BoundEvent")]
    pub event: u32,
    #[serde(rename = "HighlightedByHost")]
    pub host_highlighted: bool,
    pub body: Body,
    pub is_continue: bool,
    pub local_highlighted: bool,
}

#[derive(PartialEq, Eq, Serialize)]
pub struct Body {
    pub handle: Option<String>,
    pub bytes: usize,
    pub sha256: String,
}

pub struct Layout {
    pub vm_slot: usize,
    pub instance_slot: usize,
    pub player_slot: usize,
    pub character_slot: usize,
    pub player: [u64; 2],
    pub character: [u64; 2],
    pub properties: [u64; 2],
    pub vm: [u64; 2],
    pub list: [u64; 2],
    pub answer: [u64; 2],
}

fn header(
    m: &impl Source,
    base: u64,
    addr: u64,
    tables: [u64; 2],
    bytes: usize,
    name: &str,
) -> Result<Vec<u8>> {
    let data = m.at(addr, 0, bytes)?;
    check(base <= u64::MAX - u32::MAX as u64, "invalid image base")?;
    check(
        wide(&data, 0) == base + tables[0] && wide(&data, 0x10) == base + tables[1],
        &format!("Unexpected {name} identity"),
    )?;
    Ok(data)
}

fn flag(data: &[u8], offset: usize) -> Result<bool> {
    check(data[offset] <= 1, "Unpublished boolean")?;
    Ok(data[offset] == 1)
}

// The getter returns an address inside the view model. The constructor
// sets a 23-byte inline capacity and byte seven to one. The destructor
// frees the pointer at +8 only when this byte is zero. Never publish
// arbitrary localized dialogue, character text or native pointers.
fn body(m: &impl Source, data: &[u8], at: usize, identity: &mut Vec<u64>) -> Result<Body> {
    let len = word(data, at) as usize;
    let capacity = (word(data, at + 4) & 0xff_ffff) as usize;
    let inline = flag(data, at + 7)?;
    check(
        len <= capacity && len <= 16384 && (!inline || capacity == 23),
        "Unexpected BodyText extent",
    )?;
    let bytes = if inline {
        data[at + 8..=at + 8 + len].to_vec()
    } else {
        let ptr = wide(data, at + 8);
        identity.push(ptr);
        m.at(ptr, 0, len + 1)?
    };
    check(
        bytes[len] == 0 && !bytes[..len].contains(&0),
        "BodyText changed or unterminated",
    )?;
    let text = std::str::from_utf8(&bytes[..len])?;
    let handle = (len == 37
        && text.starts_with('h')
        && text.bytes().enumerate().skip(1).all(|(i, b)| {
            if matches!(i, 9 | 14 | 19 | 24) {
                b == b'g'
            } else {
                b.is_ascii_hexdigit()
            }
        }))
    .then_some(text);
    Ok(Body {
        handle: handle.map(str::to_owned),
        bytes: len,
        sha256: format!("{:x}", Sha256::digest(&bytes[..len])),
    })
}

impl Layout {
    pub fn local_player_slot(&self) -> usize {
        self.player_slot
    }

    /// Cross-check a unique local player registry against the controlled ECS row.
    /// Return the selected entity and the local player model address for this sample only.
    pub fn selected(&self, w: &World<impl Source>, registry: &[u8]) -> Result<Option<(u64, u64)>> {
        let map = Map::new(registry, 8192)?;
        check(map.count > 0, "missing local player")?;
        if map.count > 1 {
            return Ok(None);
        }
        let key = wide(&w.m.at(wide(registry, 32), 0, 8)?, 0);
        w.entity(key)?;
        let object = w.m.ptr(wide(registry, 48), 0)?;
        Ok(Some((self.selection(w, object)?.1, object)))
    }

    fn selection(&self, w: &World<impl Source>, object: u64) -> Result<(u64, u64)> {
        let local = header(w.m, w.base, object, self.player, 0x6c0, "VMLocalPlayer")?;
        let selected = wide(&local, 0x6b8);
        let actor = header(w.m, w.base, selected, self.character, 0x428, "VMCharacter")?;
        Ok((selected, wide(&actor, 0xa8)))
    }

    pub fn for_image(image: &str) -> Result<Self> {
        match image {
            "bg3_dx11.exe" => Ok(Self {
                vm_slot: 0x6095308,
                instance_slot: 0x6054d2c,
                player_slot: 0x609532c,
                character_slot: 0x60952fc,
                player: [0x558f280, 0x558f2a8],
                character: [0x5583280, 0x55832b8],
                properties: [0x5585da0, 0x5585dc8],
                vm: [0x55a9150, 0x55a9118],
                list: [0x55a8e40, 0x55a8c98],
                answer: [0x55a9630, 0x55a95f8],
            }),
            "bg3.exe" => Ok(Self {
                vm_slot: 0x631eab8,
                instance_slot: 0x62de4dc,
                player_slot: 0x631eadc,
                character_slot: 0x631eaac,
                player: [0x55a3e50, 0x55a3e78],
                character: [0x5597e50, 0x5597e88],
                properties: [0x559a9a8, 0x559a970],
                vm: [0x55bd7c8, 0x55bd790],
                list: [0x55bda30, 0x55bd9d8],
                answer: [0x55be208, 0x55be1d0],
            }),
            _ => Err(error("Unqualified dialogue image")),
        }
    }

    pub fn sample(&self, w: &World<impl Source>) -> Result<Observation> {
        let m = w.m;
        let kind = |slot, expected| -> Result<Kind> {
            let k = w.kind(slot)?;
            let id = k.id;
            check(
                k.size == expected,
                &format!("Unexpected type {id}, size {} at slot {slot:x}", k.size),
            )?;
            Ok(k)
        };
        let vm = kind(self.vm_slot, 64)?;
        let serial = kind(self.instance_slot, 4)?;
        let players = kind(self.player_slot, 64)?;
        let characters = kind(self.character_slot, 64)?;
        let mut seen = std::collections::BTreeSet::new();
        check(
            [vm, serial, players, characters]
                .iter()
                .all(|kind| seen.insert(kind.id)),
            "Aliased dialogue components",
        )?;
        let mut identity = Vec::new();
        let map = registry(w, vm, None, &mut identity)?;
        let player = registry(w, players, None, &mut identity)?;
        let (selected, handle) = self.selection(w, player.object)?;
        let character = registry(w, characters, Some(handle), &mut identity)?;
        let hero = character.key.ok_or("Missing selected character")?;
        check(
            character.object == selected,
            "Character registry does not own selected model",
        )?;
        let local = player.key.ok_or("Missing local player")?;
        let active = self.active(
            m,
            w.base,
            player.object,
            character.object,
            hero.handle,
            &mut identity,
        )?;
        check(
            active == map.object,
            "Selected character and VMDialogue registry disagree",
        )?;
        let mut out = json!({"registry":map.owner.identity(),"hero":hero.identity(),
            "registry_id":vm.id,"instance_id":serial.id,"records":map.count,
            "local_player":local.identity(),"local_player_id":players.id,"character_id":characters.id,
            "active_dialogue":active!=0});
        let model = if let Some(e) = map.key {
            let addr = w
                .column(&e, serial)?
                .ok_or("Dialogue map key lacks a DialogInstanceComponent")?;
            let instance = word(&m.at(addr, 0, 4)?, 0) as i32;
            identity.push(addr);
            out["entity"] = e.identity();
            Some(self.model(m, w.base, active, instance, &mut identity)?)
        } else {
            None
        };
        Ok(Observation {
            actor: hero.handle,
            model,
            evidence: out,
            identity,
        })
    }

    // Read the expression used by AnswersContainer independently of the
    // dialogue registry. This does not establish foreground or UI focus.
    fn active(
        &self,
        m: &impl Source,
        base: u64,
        player: u64,
        character: u64,
        hero: u64,
        identity: &mut Vec<u64>,
    ) -> Result<u64> {
        let local = header(m, base, player, self.player, 0x6c0, "VMLocalPlayer")?;
        check(
            wide(&local, 0x6b8) == character,
            "Selected character is not the current hero",
        )?;
        let actor = header(m, base, character, self.character, 0x428, "VMCharacter")?;
        check(wide(&actor, 0xa8) == hero, "Selected actor handle mismatch")?;
        let data = wide(&actor, 0x420);
        let props = header(
            m,
            base,
            data,
            self.properties,
            0x9b8,
            "PlayerCharacterProperties",
        )?;
        identity.push(data);
        Ok(wide(&props, 0x9b0))
    }

    fn model(
        &self,
        m: &impl Source,
        base: u64,
        p: u64,
        expected: i32,
        identity: &mut Vec<u64>,
    ) -> Result<Model> {
        let vm = header(m, base, p, self.vm, 0x344, "VMDialogue")?;
        check(
            word(&vm, 0x340) as i32 == expected,
            "Wrong VMDialogue instance",
        )?;
        let show = flag(&vm, 0x300)?;
        let selected = wide(&vm, 0x2e0);
        let list = wide(&vm, 0xf8);
        let object = header(m, base, list, self.list, 0x24, "Answers collection")?;
        let n = word(&object, 0x20) as usize;
        check(n <= 64, "Answers collection exceeds observation limit")?;
        let data = wide(&object, 0x18);
        let next = wide(&vm, 0x318);
        identity.extend([selected, list, data, next]);
        let rows = if n == 0 {
            vec![]
        } else {
            m.at(data, 0, n * 8)?
        };
        let mut answers = Vec::new();
        let mut shared = None;
        let mut seen = std::collections::BTreeSet::new();
        let mut objects = std::collections::BTreeSet::new();
        for (i, cell) in rows.as_chunks::<8>().0.iter().enumerate() {
            let ptr = wide(cell, 0);
            let row = header(m, base, ptr, self.answer, 0xcc, "VMDialogueAnswer")?;
            let idx = word(&row, 0x98);
            check(
                idx < 256 && seen.insert(idx) && objects.insert(ptr),
                "Ambiguous answer index or object",
            )?;
            identity.push(ptr);
            if next == ptr {
                shared = Some(i);
            }
            answers.push(Answer {
                collection_index: i,
                index: idx,
                enabled: flag(&row, 0x48)?,
                event: word(&row, 0xc8),
                host_highlighted: flag(&row, 0xb0)?,
                body: body(m, &row, 0x60, identity)?,
                is_continue: next == ptr,
                local_highlighted: selected == ptr,
            });
        }
        check(
            selected == 0 || objects.contains(&selected) || selected == next,
            "Highlighted answer is outside Answers",
        )?;
        // The continue control may share its object with an ordinary list
        // entry during speech. Keep the evidence and withhold a choice.
        let binding = if next == 0 {
            "absent"
        } else if shared.is_some() {
            "shared"
        } else {
            "separate"
        };
        Ok(Model {
            instance: expected,
            show,
            continuation: Continuation {
                binding,
                collection_index: shared,
            },
            body: body(m, &vm, 0xa8, identity)?,
            answers,
        })
    }
}

struct Registration {
    owner: Entity,
    key: Option<Entity>,
    object: u64,
    count: usize,
}

fn registry(
    w: &World<impl Source>,
    kind: Kind,
    key: Option<u64>,
    identity: &mut Vec<u64>,
) -> Result<Registration> {
    let [Some(owner)] = w.matching(kind, 64, |_| Some(0))? else {
        return Err(error(format!("Missing VM registry id {}", kind.id)));
    };
    let at = w.column(&owner, kind)?.ok_or("Lost VM registry")?;
    let data = w.m.at(at, 0, 64)?;
    let map = Map::new(&data, 8192)?;
    check(
        key.is_some() || map.count <= 1,
        &format!("Ambiguous VM registry id {}, count {}", kind.id, map.count),
    )?;
    identity.extend([at, owner.handle, wide(&data, 32), wide(&data, 48)]);
    if map.count == 0 && key.is_none() {
        return Ok(Registration {
            owner,
            key: None,
            object: 0,
            count: 0,
        });
    }
    let key = match key {
        Some(key) => key,
        None => wide(&w.m.at(wide(&data, 32), 0, 8)?, 0),
    };
    let slot = map
        .one(w.m, 8, 8, |bytes| wide(bytes, 0) == key)?
        .ok_or("Missing VM entity")?;
    let object = w.m.ptr(slot, 0)?;
    identity.extend([slot, object]);
    Ok(Registration {
        owner,
        key: Some(w.entity(key)?),
        object,
        count: map.count,
    })
}

#[test]
fn model_properties_are_separate_witnesses() -> Result<()> {
    const BASE: u64 = 0x140000000;
    const VM: u64 = 0x10000;
    const LIST: u64 = 0x20000;
    const DATA: u64 = 0x30000;
    const ONE: u64 = 0x40000;
    const TWO: u64 = 0x50000;
    const PLAYER: u64 = 0x60000;
    const HERO: u64 = 0x70000;
    const PROPERTIES: u64 = 0x80000;
    const HANDLE: u64 = 0x4_0000_0001;
    struct Rows(std::collections::BTreeMap<u64, Vec<u8>>);
    impl Source for Rows {
        fn read(&self, at: u64, len: usize) -> Result<Vec<u8>> {
            Ok(self
                .0
                .get(&at)
                .and_then(|row| row.get(..len))
                .ok_or("Missing fixture row")?
                .to_vec())
        }
        fn label(&self, id: u32) -> Option<String> {
            Some(if id == 1 {
                format!("h{:036x}", id)
            } else {
                "foreign string".to_owned()
            })
        }
    }
    let layout = Layout::for_image("bg3_dx11.exe")?;
    let mut rows = Rows(Default::default());
    for (addr, tables, size) in [
        (VM, layout.vm, 0x344),
        (LIST, layout.list, 0x24),
        (ONE, layout.answer, 0xcc),
        (TWO, layout.answer, 0xcc),
        (PLAYER, layout.player, 0x6c0),
        (HERO, layout.character, 0x428),
        (PROPERTIES, layout.properties, 0x9b8),
    ] {
        let mut bytes = vec![0u8; size];
        bytes[..8].copy_from_slice(&(BASE + tables[0]).to_le_bytes());
        bytes[16..24].copy_from_slice(&(BASE + tables[1]).to_le_bytes());
        rows.0.insert(addr, bytes);
    }
    rows.0.get_mut(&PLAYER).unwrap()[0x6b8..0x6c0].copy_from_slice(&HERO.to_le_bytes());
    rows.0.get_mut(&HERO).unwrap()[0xa8..0xb0].copy_from_slice(&HANDLE.to_le_bytes());
    rows.0.get_mut(&HERO).unwrap()[0x420..0x428].copy_from_slice(&PROPERTIES.to_le_bytes());
    rows.0.get_mut(&PROPERTIES).unwrap()[0x9b0..0x9b8].copy_from_slice(&VM.to_le_bytes());
    let active = |m: &Rows| layout.active(m, BASE, PLAYER, HERO, HANDLE, &mut Vec::new());
    assert_eq!(active(&rows)?, VM);
    for (object, offset) in [
        (HERO, 0xa8),
        (PLAYER, 0x6b8),
        (HERO, 0x420),
        (PROPERTIES, 0x10),
    ] {
        rows.0.get_mut(&object).unwrap()[offset] ^= 1;
        assert!(active(&rows).is_err());
        rows.0.get_mut(&object).unwrap()[offset] ^= 1;
    }
    let vm = rows.0.get_mut(&VM).unwrap();
    vm[0xf8..0x100].copy_from_slice(&LIST.to_le_bytes());
    vm[0x2e0..0x2e8].copy_from_slice(&TWO.to_le_bytes());
    vm[0x340] = 2;
    let list = rows.0.get_mut(&LIST).unwrap();
    list[0x18..0x20].copy_from_slice(&DATA.to_le_bytes());
    list[0x20] = 2;
    rows.0
        .insert(DATA, [ONE.to_le_bytes(), TWO.to_le_bytes()].concat());
    rows.0.get_mut(&ONE).unwrap()[0x48] = 1;
    const TEXT: u64 = 0x90000;
    let handle = "hd6d77cbbg5c4cg4ef4gbe4cg7f0d5e686f05";
    rows.0.insert(TEXT, format!("{handle}\0").into_bytes());
    let stored = rows.0.get_mut(&ONE).unwrap();
    stored[0x60] = 37;
    stored[0x64] = 48;
    stored[0x68..0x70].copy_from_slice(&TEXT.to_le_bytes());
    for (object, at) in [(TWO, 0x60), (VM, 0xa8)] {
        let row = rows.0.get_mut(&object).unwrap();
        row[at + 4] = 23;
        row[at + 7] = 1;
    }
    rows.0.get_mut(&TWO).unwrap()[0x98] = 1;
    let sample =
        |m: &Rows| -> Result<Value> { Ok(json!(layout.model(m, BASE, VM, 2, &mut Vec::new())?)) };
    let value = sample(&rows)?;
    assert_eq!(value["ShowAnswers"], false);
    assert_eq!(value["Answers"][0]["Enabled"], true);
    assert_eq!(value["Answers"][0]["body"]["handle"], handle);
    assert_eq!(value["Answers"][1]["Enabled"], false);
    assert_eq!(value["Answers"][1]["local_highlighted"], true);
    assert!(value["Answers"][1]["body"]["handle"].is_null());
    assert_eq!(value["ContinueAnswer"]["binding"], "absent");
    rows.0.get_mut(&VM).unwrap()[0x318..0x320].copy_from_slice(&DATA.to_le_bytes());
    assert_eq!(sample(&rows)?["ContinueAnswer"]["binding"], "separate");
    rows.0.get_mut(&VM).unwrap()[0x318..0x320].copy_from_slice(&TWO.to_le_bytes());
    let shared = sample(&rows)?;
    assert_eq!(
        shared["ContinueAnswer"],
        json!({"binding":"shared","collection_index":1})
    );
    assert_eq!(shared["Answers"][1]["is_continue"], true);
    rows.0.get_mut(&VM).unwrap()[0x318..0x320].fill(0);
    for (object, offset, invalid) in [
        (TWO, 0x98, 0),
        (ONE, 0x48, 2),
        (ONE, 0x67, 1),
        (TEXT, 37, 1),
        (TWO, 0x60, 24),
        (LIST, 0x20, 65),
        (VM, 0x300, 2),
        (VM, 0x340, 1),
        (VM, 0x2e0, 1),
        (TWO, 0x10, 1),
    ] {
        let old = rows.0[&object][offset];
        rows.0.get_mut(&object).unwrap()[offset] = invalid;
        assert!(sample(&rows).is_err());
        rows.0.get_mut(&object).unwrap()[offset] = old;
    }

    // The nursery's localized Leave label includes markup in BodyText.
    // Identical text must have one key in both storage representations.
    let leave = "<i>Уйти.</i>".as_bytes();
    rows.0.insert(TEXT, [leave, &[0]].concat());
    rows.0.get_mut(&ONE).unwrap()[0x60] = leave.len() as u8;
    let inline = rows.0.get_mut(&TWO).unwrap();
    inline[0x60] = leave.len() as u8;
    inline[0x68..0x68 + leave.len()].copy_from_slice(leave);
    let localized = sample(&rows)?;
    let body = &localized["Answers"][1]["body"];
    assert_eq!(&localized["Answers"][0]["body"], body);
    assert_eq!(
        body["sha256"],
        "734770a4d8d2ebfeb182c8dffe700b83bf6513f2e4a5871401f71267a16f9fb7"
    );
    assert_eq!(body["bytes"], leave.len());
    assert!(body["handle"].is_null());
    Ok(())
}
