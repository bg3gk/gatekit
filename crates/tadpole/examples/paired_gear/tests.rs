use super::*;

const BASE: usize = 0x10000;
const ROOTS: Roots = Roots {
    client: 0x10,
    running: 0x800,
    pose: 0x900,
    components: [32, 36, 40, 44, 48, 52],
};
const DIRECTORY: usize = 0x1a000;
const UUIDS: usize = 0x20000;
const VISUALS: usize = 0x22000;
const SLOTS: usize = 0x24000;
const ROWS: usize = 0x26000;
const RIG: usize = 0x42000;
const CHILDREN: usize = 0x45000;
const SALTS: usize = 0x1f000;
const WORLD: usize = 0x14000;
const HANDLES: u64 = 0x4_0000_0000;

#[derive(Clone)]
struct Image {
    bytes: Vec<u8>,
    change: Option<usize>,
    samples: Cell<u32>,
}
impl Source for Image {
    fn read(&self, at: u64, len: usize) -> Result<Vec<u8>> {
        let p = at as usize;
        if p == DIRECTORY {
            self.samples.set(self.samples.get() + 1);
        }
        let mut copy = self
            .bytes
            .get(p..p + len)
            .ok_or("outside fixture")?
            .to_vec();
        if let Some(changed) = self.change
            && self.samples.get() > 1
            && (p..p + len).contains(&changed)
        {
            copy[changed - p] ^= 1;
        }
        Ok(copy)
    }
    fn label(&self, id: u32) -> Option<String> {
        Some(format!("bone_{id}"))
    }
}
impl Image {
    fn put(&mut self, p: usize, n: usize) {
        self.bytes[p..p + 8].copy_from_slice(&n.to_le_bytes())
    }
    fn number(&mut self, p: usize, n: u32) {
        self.bytes[p..p + 4].copy_from_slice(&n.to_le_bytes())
    }
    fn half(&mut self, p: usize, n: usize) {
        self.bytes[p..p + 2].copy_from_slice(&(n as u16).to_le_bytes())
    }
    fn array(&mut self, p: usize, data: usize, n: u32) {
        self.put(p, data);
        self.number(p + 8, n);
        self.number(p + 12, n);
    }
    fn map(&mut self, p: usize, keys: usize, values: usize, n: u32) {
        self.put(p, keys);
        self.number(p + 8, n);
        self.array(p + 16, keys, n);
        self.array(p + 32, keys, n);
        self.put(p + 48, values);
        self.number(p + 56, n);
    }
    fn setup() -> Self {
        let mut image = Self {
            bytes: vec![0; 0x60000],
            change: None,
            samples: Cell::new(0),
        };
        let (client, machine, state, pool, types, storage, page) = (
            0x11000, 0x12000, 0x13000, 0x15000, 0x16000, 0x17000, 0x18000,
        );
        image.put(BASE + 16, client);
        image.put(client + 0x90, machine);
        image.put(machine, state);
        image.number(machine + 8, 18);
        image.put(state, BASE + 0x800);
        image.put(state + 8, machine);
        image.number(state + 16, 18);
        image.put(client + 0x1a8, WORLD);
        image.put(WORLD + 8, 0x19000);
        image.put(0x19000, 0xfe);
        image.number(WORLD + 16, 128);
        image.number(WORLD + 20, 128);
        image.put(WORLD + 0x18, types);
        image.number(WORLD + 0x20, 128);
        image.bytes[WORLD + 0x191] = 1;
        image.put(WORLD + 0x210, pool);
        image.array(pool, DIRECTORY, 1);
        image.put(DIRECTORY, storage);
        image.put(pool + 0x50, 0x1b000);
        image.half(pool + 0x58, 6);
        image.half(pool + 0x5a, 1);
        image.number(pool + 0x5c, 6);
        image.put(0x1b000, SALTS);
        image.put(storage, 0x7e);
        image.put(storage + 0x118, 0x1c000);
        image.array(storage + 0x138, 0x1d000, 1);
        image.put(0x1d000, page);
        image.map(storage + 0x180, 0x1e000, 0x1e100, 6);
        image.map(storage + 0x1c0, 0x1e200, 0x1e300, 6);
        for (i, (stride, column)) in [
            (16, UUIDS),
            (8, VISUALS),
            (72, SLOTS),
            (64, ROWS),
            (1, 0x28000),
            (24, 0x29000),
        ]
        .into_iter()
        .enumerate()
        {
            let id = i + 1;
            image.number(BASE + 32 + i * 4, id as u32);
            image.half(types + 64 * id, id);
            image.half(types + 64 * id + 16, stride);
            image.half(types + 64 * id + 18, stride);
            image.half(0x1c000 + 2 * i, stride);
            image.half(0x1e000 + 2 * i, id);
            image.bytes[0x1e100 + i] = i as u8;
            image.put(page + 16 * i, column);
            image.number(SALTS + 8 * i, 4);
            image.put(0x1e200 + 8 * i, HANDLES as usize + i);
            image.half(0x1e300 + 4 * i + 2, i);
            if i < 4 {
                image.bytes[UUIDS + i * 16] = id as u8;
            }
            // Each of two actors has a distinct attached weapon part.
            let model = 0x30000 + i * 0x1000;
            image.put(VISUALS + i * 8, model);
            image.put(model + 0x88, 0x40000 + 8 * i);
            image.put(0x40000 + 8 * i, 0x41000 + 16 * i);
            image.put(0x41008 + 16 * i, RIG + i * 0x100);
            image.bytes[model + 0x90..model + 0x92].fill(1);
            image.put(RIG + i * 0x100, 0x43000);
            image.put(0x43000 + 80, BASE + 0x900);
            image.put(RIG + i * 0x100 + 0x40, 0x44000 + i * 16);
            image.half(RIG + i * 0x100 + 0x98, 2);
            image.number(0x44000 + i * 16, 100 + i as u32);
            image.number(0x44008 + i * 16, 200 + i as u32);
        }
        for i in [0, 2] {
            let (actor, part, link, keys, slot) = (
                0x30000 + i * 0x1000,
                0x34000 + i * 0x800,
                CHILDREN + i * 48,
                0x46000 + i * 64,
                0x47000 + i * 256,
            );
            image.array(actor + 0xb8, link, 1);
            image.put(part + 0xc8, actor);
            image.put(link, part);
            image.number(link + 12, 1);
            image.bytes[link + 28..link + 30].fill(1);
            image.bytes[keys] = 3;
            image.map(SLOTS + 72 * i + 8, keys, slot, 1);
            image.map(ROWS + 64 * i, keys, slot + 160, 1);
            image.put(slot, HANDLES as usize + i + 1);
            image.put(slot + 160, HANDLES as usize + i + 1);
            image.array(slot + 8, slot + 184, 1);
            image.put(slot + 184, HANDLES as usize + 4 + i / 2);
            image.bytes[slot + 128] = 1;
        }
        image
    }
    fn sample(&self, restored: bool) -> Result<Value> {
        let ids = [1, 2, 3, 4].map(|id| {
            let mut row = [0; 16];
            row[0] = id;
            row
        });
        let pair = Pair {
            ids,
            labels: ["hero", "dagger", "actor", "other"],
            restored,
        };
        ecs::stable(self, BASE as u64, &ROOTS, &pair)
    }
}

fn split_players(
    image: &mut Image,
    layout: &gatekit_session::client::dialogue::Layout,
) -> Result<()> {
    use players::Input;
    let source = Input {
        manager: 0x90,
        switch: 0x98,
        server: 0xa0,
        ui: players::ui::Ui {
            resources: 0xa8,
            players: 0xb0,
        },
    };
    image.put(BASE + 0xa8, 0x5d100);
    image.put(0x5d230, 0x4e000);
    image.put(BASE + 0xb0, 0x5d300);
    image.number(0x5d374, 1);
    image.put(0x5d378, 0x5d400);
    image.put(0x5d400, 0x5d420);
    image.half(0x5d42a, 7);
    image.half(0x50128, 7);
    image.put(BASE + 0x90, 0x59000);
    image.put(BASE + 0xa0, 0x5a000);
    image.put(0x5a0a8, 0x5b000);
    image.number(0x5b69c, 1);
    image.put(0x11098, 0x5c000);
    image.number(0x5c56c, 1);
    image.array(0x59190, 0x5d000, 2);
    image.half(0x5d002, 1);
    image.bytes[0x500e0] = 1;
    image.bytes[0x500f8] = 1;
    image.number(0x50140, 31);
    image.number(0x528f0, 31);
    image.put(0x53048, 0x51000);
    let read = |m: &Image| players::stable(m, BASE as u64, &ROOTS, layout, source);
    let first = read(image)?;
    assert_eq!(first["input"]["ui"]["selector"], 0);
    assert!(first["input"]["ui"].get("bindings").is_none());
    assert_eq!(first["input"]["slots"][0]["members"], json!([0, 1]));
    assert_eq!(
        first["roster"]["players"][0]["dialogue"]["same_character_object"],
        true
    );
    assert_eq!(
        first["roster"]["players"][0]["selected"]["same_user_code"],
        true
    );
    // Another slot has an assigned device before the second user arrives.
    image.bytes[BASE + 0x98] = 1;
    image.number(0x50d88, 1);
    image.put(0x50da8, 0x5d500);
    image.number(0x5d534, 2);
    image.put(0x5d538, 0x5d600);
    image.put(0x5d608, 0x5e000);
    image.half(0x5e008, 7);
    image.array(0x59190, 0x5d000, 1);
    image.half(0x5d000, 4);
    image.array(0x591a0, 0x5d010, 1);
    image.half(0x5d010, 3);
    image.number(0x59388, 1);
    image.number(0x5938c, 1);
    image.half(0x59398, 4);
    image.half(0x5939a, 3);
    let pending = read(image)?;
    assert_eq!(pending["input"]["ui"]["primary_key"], 7);
    assert_eq!(
        pending["input"]["ui"]["bindings"],
        json!([{"key":7,"slot":0}])
    );
    assert_eq!(pending["input"]["slots"][1]["device_code"], 3);
    assert_eq!(pending["roster"]["players"].as_array().unwrap().len(), 1);
    // The listener shares a dialogue but has another selected character.
    image.number(0x5b69c, 2);
    image.number(0x5c56c, 2);
    image.put(0x5d608, 0x5e100);
    image.put(0x5e100, 0x5e000);
    image.half(0x5e108, 9);
    image.bytes[0x5e110] = 1;
    image.bytes.copy_within(0x50000..0x50a00, 0x56000);
    image.bytes.copy_within(0x51000..0x51a00, 0x57000);
    image.bytes.copy_within(0x52000..0x52a00, 0x58000);
    image.half(0x56128, 9);
    image.bytes[0x560f8] = 0;
    image.number(0x56140, 42);
    image.put(0x566b8, 0x57000);
    image.put(0x570a8, HANDLES as usize + 2);
    image.put(0x57420, 0x58000);
    image.bytes[0x589d0] = 1;
    image.map(0x4a000, 0x4d040, 0x4d060, 2);
    image.put(0x4d048, HANDLES as usize + 3);
    image.put(0x4d068, 0x56000);
    image.map(0x4b000, 0x4d080, 0x4d0a0, 2);
    image.put(0x4d088, HANDLES as usize + 2);
    image.put(0x4d0a8, 0x57000);
    let split = read(image)?;
    assert_eq!(
        split["input"]["ui"]["bindings"],
        json!([{"key":9,"slot":1},{"key":7,"slot":0}])
    );
    let other = &split["roster"]["players"][1];
    assert_eq!(other["PlayerId"], 9);
    assert_eq!(other["selected"]["IsListening"], true);
    assert_eq!(other["selected"]["same_user_code"], false);
    assert_eq!(other["dialogue"]["same_character_object"], false);
    assert_eq!(split["action_permission"], false);
    for changed in [BASE + 0x98, 0x59398, 0x5d010, 0x5e110] {
        image.samples.set(0);
        image.change = Some(changed);
        assert!(read(image).is_err());
    }
    image.change = None;
    image.put(0x5e000, 0x5e100);
    assert!(read(image).is_err());
    image.put(0x5e000, 0);
    image.half(0x5e108, 8);
    assert!(read(image).is_err());
    image.half(0x5e108, 9);
    image.put(0x4d068, 0x50000);
    assert!(read(image).is_err());
    Ok(())
}

#[test]
fn dialogue_requires_current_registries_and_distinct_object_lifetimes() -> Result<()> {
    use gatekit_session::client::{World, dialogue::Layout};
    const PLAYER: usize = 0x50000;
    const HERO: usize = 0x51000;
    const PROPS: usize = 0x52000;
    const VM: usize = 0x53000;
    const LIST: usize = 0x54000;
    const OWNER: usize = HANDLES as usize + 6;
    for name in ["bg3_dx11.exe", "bg3.exe"] {
        let mut image = Image::setup();
        let layout = Layout {
            vm_slot: 64,
            player_slot: 68,
            character_slot: 72,
            instance_slot: 76,
            ..Layout::for_image(name)?
        };
        // One singleton archetype holds three VM registrations and an
        // instance. Player and character handles occupy the actor archetype.
        image.put(0x19000, 0x7fe);
        image.array(0x15000, DIRECTORY, 2);
        image.number(0x1505c, 7);
        image.put(DIRECTORY + 8, 0x48000);
        image.number(SALTS + 6 * 8, 4);
        image.half(SALTS + 6 * 8 + 4, 1);
        image.put(0x48000, 0x780);
        image.half(0x48128, 1);
        image.put(0x48118, 0x48800);
        image.array(0x48138, 0x48900, 1);
        image.put(0x48900, 0x48a00);
        image.map(0x48180, 0x48b00, 0x48c00, 4);
        image.map(0x481c0, 0x48d00, 0x48e00, 1);
        image.put(0x48d00, OWNER);
        for i in 0..4 {
            let id = i + 7;
            let stride = if i == 3 { 4 } else { 64 };
            image.number(BASE + 64 + 4 * i, id as u32);
            image.half(0x16000 + 64 * id, id);
            image.half(0x16000 + 64 * id + 16, stride);
            image.half(0x16000 + 64 * id + 18, stride);
            image.half(0x48800 + 2 * i, stride);
            image.half(0x48b00 + 2 * i, id);
            image.bytes[0x48c00 + i] = i as u8;
            image.put(0x48a00 + 16 * i, 0x49000 + i * 0x1000);
        }
        for (i, (key, value)) in [
            (OWNER, VM),
            (HANDLES as usize + 1, PLAYER),
            (HANDLES as usize, HERO),
        ]
        .into_iter()
        .enumerate()
        {
            let slot = 0x4d000 + i * 64;
            image.map(0x49000 + i * 0x1000, slot, slot + 32, 1);
            image.put(slot, key);
            image.put(slot + 32, value);
        }
        image.number(0x4c000, 2);
        for (addr, tables) in [
            (PLAYER, layout.player),
            (HERO, layout.character),
            (PROPS, layout.properties),
            (VM, layout.vm),
            (LIST, layout.list),
        ] {
            image.put(addr, BASE + tables[0] as usize);
            image.put(addr + 16, BASE + tables[1] as usize);
        }
        image.put(PLAYER + 0x6b8, HERO);
        image.put(HERO + 0xa8, HANDLES as usize);
        image.put(HERO + 0x420, PROPS);
        image.put(PROPS + 0x9b0, VM);
        image.put(VM + 0xf8, LIST);
        image.number(VM + 0x340, 2);
        image.number(VM + 0xac, 0x1000017);
        let read = |image: &Image| {
            let w = World::open(image, BASE as u64, ROOTS.client, ROOTS.running)?;
            layout.sample(&w)
        };
        let current = read(&image)?;
        split_players(&mut image.clone(), &layout)?;
        assert_eq!(current.actor, HANDLES);
        assert_eq!(current.model.as_ref().unwrap().instance, 2);
        assert!(current == read(&image)?);
        for at in [
            SALTS + 8,
            SALTS + 48,
            0x48d00,
            0x4c000,
            0x4d0a0,
            PROPS + 0x9b0,
            PLAYER + 0x6b8,
        ] {
            image.bytes[at] ^= 1;
            assert!(read(&image).is_err(), "invalid row {at:#x}");
            image.bytes[at] ^= 1;
        }
        // A new VM with identical readable properties is not the same object.
        image.bytes.copy_within(VM..VM + 0x344, 0x55000);
        image.put(PROPS + 0x9b0, 0x55000);
        image.put(0x4d020, 0x55000);
        let replaced = read(&image)?;
        assert!(replaced.model == current.model);
        assert!(replaced != current);
        image.map(0x4a000, 0x4d040, 0x4d060, 2);
        assert!(read(&image).is_err());
        image.map(0x4a000, 0x4d040, 0x4d060, 1);
        image.map(0x49000, 0, 0, 0);
        assert!(read(&image).is_err());
        image.put(PROPS + 0x9b0, 0);
        assert!(read(&image)?.model.is_none());
    }
    Ok(())
}

#[test]
fn compare_two_complete_actor_item_chains_then_require_restoration() {
    let mut image = Image::setup();
    let sample = image.sample(false).unwrap();
    let actor = &sample["subjects"][1];
    let attachment = &actor["view"]["slots"][0]["equipment"]["parts"][0]["attachment"];
    assert_eq!(attachment["source"]["bone_name"], "bone_105");
    assert_eq!(attachment["target"]["bone_name"], "bone_202");
    assert_eq!(
        actor["view"]["slots"][0]["visibility"]["matches_dagger"],
        true
    );
    assert!(image.sample(true).is_err());
    image.bytes[UUIDS + 2 * 16] = 0;
    assert!(image.sample(true).is_err());
    image.bytes[UUIDS + 3 * 16] = 0;
    assert!(image.sample(false).is_err());
    assert_eq!(image.sample(true).unwrap()["subjects"][1]["absent"], true);
}

#[test]
fn reject_reused_handles_ambiguous_uuids_partial_pages_and_cross_epoch_results() {
    for corrupt in [
        SALTS + 8,
        SALTS + 32,
        WORLD + 0x191,
        0x1e100,
        CHILDREN + 28,
        0x1e300 + 1,
        0x34000 + 0xc8,
    ] {
        let mut image = Image::setup();
        image.bytes[corrupt] ^= 1;
        assert!(image.sample(false).is_err(), "{corrupt:x}");
    }
    let mut image = Image::setup();
    image.bytes[UUIDS + 16] = 1;
    assert!(image.sample(false).is_err());
    for stale in [RIG + 12, 0x47000 + 128, CHILDREN + 12, 0x28000] {
        let mut image = Image::setup();
        image.change = Some(stale);
        assert!(image.sample(false).is_err(), "{stale:x}");
    }
}

#[test]
fn incomplete_publication_is_not_a_model_and_animation_is_not_replacement() {
    let mut image = Image::setup();
    image.array(0x47008, 0, 0);
    image.put(0x47018, 1);
    image.bytes[0x47080] = 0;
    let sample = image.sample(false).unwrap();
    let row = &sample["subjects"][0]["view"]["slots"][0];
    assert_eq!(row["dagger"], "requested");
    assert_eq!(row["equipment"]["parts"], json!([]));
    let mut image = Image::setup();
    image.change = Some(0x34000 + 8 + 16 + 3);
    let sample = image.sample(false).unwrap();
    assert_ne!(
        sample["transform_samples"][0],
        sample["transform_samples"][1]
    );
    assert_eq!(
        sample["subjects"][0]["view"]["slots"][0]["dagger"],
        "attached"
    );
}

fn equipped() -> Value {
    let hash = include_str!("../../../session/fixtures/stock-bin-27290467.sha256")
        .lines()
        .filter_map(|s| s.split_once(' '))
        .find(|(_, name)| *name == "bg3_dx11.exe")
        .unwrap()
        .0;
    json!({"verified":"daggers-equipped","generations":1,"reload_observed":false,
        "armed":{"build":player::BUILD,"pid":44,"born":128,"session":"1".repeat(32),"profile":"fixture",
            "osiris":"2".repeat(64),"package":"3".repeat(64),"image":"bg3_dx11.exe","sha256":hash},
        "staging":{"anchor":"00112233-4455-6677-8899-aabbccddeeff"},
        "temporary_actor":{"restored":false,"template":"00000003-0001-0001-0001-000000000001",
            "instance":"00000004-0001-0001-0001-000000000001",
            "daggers":{"control":"00000001-0001-0001-0001-000000000001",
            "temporary":"00000002-0001-0001-0001-000000000001","template":"00000005-0001-0001-0001-000000000001"}}})
}

#[test]
fn actor_item_and_template_must_have_distinct_identities() {
    let mut sample = equipped();
    let pair = Pair::from(&sample).unwrap();
    assert_eq!(
        pair.ids[0],
        [
            0x33, 0x22, 0x11, 0, 0x55, 0x44, 0x77, 0x66, 0x99, 0x88, 0xbb, 0xaa, 0xdd, 0xcc, 0xff,
            0xee
        ]
    );
    sample["verified"] = json!("daggers");
    assert!(Pair::from(&sample).is_err());
    sample["generations"] = json!(2);
    sample["reload_observed"] = json!(true);
    sample["temporary_actor"]["restored"] = json!(true);
    assert!(Pair::from(&sample).unwrap().restored);
    sample["temporary_actor"]["daggers"]["control"] =
        sample["temporary_actor"]["daggers"]["temporary"].clone();
    assert!(Pair::from(&sample).is_err());
}

fn report(restored: bool) -> (Value, String) {
    let mut data = equipped();
    if restored {
        data["verified"] = json!("daggers");
        data["reload_observed"] = json!(true);
        data["generations"] = json!(2);
        data["temporary_actor"]["restored"] = json!(true);
    }
    let digest = format!("{:x}", Sha256::digest(data.to_string()));
    (data, digest)
}

fn observation(restored: bool) -> Value {
    let (data, digest) = report(restored);
    let pair = Pair::from(&data).unwrap();
    let mut image = Image::setup();
    if restored {
        image.bytes[UUIDS + 2 * 16] = 0;
        image.bytes[UUIDS + 3 * 16] = 0;
    }
    let mut client = image.sample(restored).unwrap();
    for i in 0..2 {
        client["subjects"][i]["actor_uuid"] = json!(pair.labels[i * 2]);
        client["subjects"][i]["dagger_uuid"] = json!(pair.labels[i * 2 + 1]);
    }
    for (i, rva) in Roots::image("bg3_dx11.exe")
        .unwrap()
        .components
        .iter()
        .enumerate()
    {
        client["types"][i]["rva"] = json!(rva);
    }
    json!({"armed":data["armed"],"samples":2,"atomic":false,"replay_sha256":digest,
        "client":client,"mapping":data["generations"]})
}

fn series(values: &[Value], restored: bool) -> Result<Value> {
    compare::summarize(
        &report(false),
        restored.then(|| report(true)).as_ref(),
        values
            .iter()
            .map(|v| Ok((v.clone(), format!("{:x}", Sha256::digest(v.to_string()))))),
    )
}

#[test]
fn compare_address_reuse_after_gap_and_separate_reload() {
    let original = observation(false);
    let mut inactive = original.clone();
    let slot = &mut inactive["client"]["subjects"][0]["view"]["slots"][0];
    slot["dagger"] = json!("no_parts");
    slot["equipment"]["count"] = json!(0);
    slot["equipment"]["loaded"] = json!(0);
    slot["equipment"]["parts"] = json!([]);
    let mut again = original.clone();
    let body = &mut again["client"]["subjects"][0]["view"]["slots"][0]["equipment"]["parts"][0];
    body["entity"]["handle"] = json!("0000000400000009");
    body["model"]["skeleton"]["object"] = json!("4b000");
    body["attachment"]["source"]["rig"] = json!("4b000");
    let result = series(&[original, inactive, again, observation(true)], true).unwrap();
    assert_eq!(result["visual_reassignments"], 1);
    let parts =
        |step: usize, role: usize| &result["steps"][step]["subjects"][role]["slots"][0]["parts"];
    assert_eq!(parts(1, 0), &json!([]));
    let transition = &parts(2, 0)[0]["previous"][0];
    assert_eq!(transition["step"], 1);
    assert_eq!(transition["visual_reassigned"], true);
    assert_eq!(transition["changed"], json!(["part", "rig"]));
    assert_eq!(parts(2, 1)[0]["previous"][0]["changed"], json!([]));
    assert_eq!(parts(3, 0)[0]["previous"], json!([]));
    assert_eq!(result["steps"][3]["subjects"][1]["absent"], true);
}

#[test]
fn compare_requires_complete_pair_in_the_selected_process_and_generation() {
    let original = observation(false);
    let mut repeated = original.clone();
    repeated["elapsed_us"] = json!(10);
    assert!(series(&[original.clone(), repeated], false).is_ok());
    for path in [
        "/armed/born",
        "/armed/session",
        "/replay_sha256",
        "/mapping",
        "/atomic",
        "/samples",
        "/client/types/1/id",
        "/client/anchor/2",
        "/client/subjects/1/actor_uuid",
        "/client/subjects/0/dagger/salt",
        "/client/subjects/0/view/slots/0/equipment/count",
        "/client/subjects/0/view/slots/0/equipment/parts/0/attachment/target/rig",
    ] {
        let mut damaged = original.clone();
        *damaged.pointer_mut(path).unwrap() = Value::Null;
        assert!(
            series(&[original.clone(), damaged], false).is_err(),
            "{path}"
        );
    }
    assert!(series(&[original.clone(), original.clone()], false).is_err());
    assert!(series(&[original.clone(), observation(true)], false).is_err());
    assert!(series(&[observation(true), original], true).is_err());
}

#[test]
fn compare_and_live_read_arguments_are_mutually_exclusive() {
    assert!(Options::try_parse_from(["pair", "profile", "report"]).is_ok());
    assert!(
        Options::try_parse_from(["pair", "--compare", "report", "a", "b", "--restored", "end"])
            .is_ok()
    );
    assert!(Options::try_parse_from(["pair", "--compare", "report", "a"]).is_err());
    assert!(
        Options::try_parse_from(["pair", "profile", "report", "--compare", "report", "a", "b"])
            .is_err()
    );
}
