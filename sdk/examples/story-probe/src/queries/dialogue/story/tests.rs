use super::*;

pub(super) struct Fixture(Vec<u8>);
impl Memory for Fixture {
    fn copy(&self, at: usize, bytes: &mut [u8]) -> bool {
        let Some(raw) = self.0.get(at..).and_then(|v| v.get(..bytes.len())) else {
            return false;
        };
        bytes.copy_from_slice(raw);
        true
    }
}
impl Fixture {
    pub(super) fn ptr(&mut self, at: usize, to: usize) {
        self.0[at..at + 8].copy_from_slice(&to.to_le_bytes());
    }
    fn db(&mut self, at: usize, alias: usize, p: usize, row: usize) {
        self.ptr(BASE + at, p);
        self.ptr(BASE + alias, p);
        self.ptr(p, 1);
        self.ptr(p + 8, p + 32);
        self.ptr(p + 16, p + 40);
        self.ptr(p + 24, p + 40);
        self.ptr(p + 32, row);
    }
}

pub(super) const BASE: usize = 0x10000;
fn fixture() -> Fixture {
    let mut f = Fixture(vec![0; BASE + 0x92000]);
    f.ptr(BASE + 0x88ca8, 0x100);
    f.ptr(0x100 + 0x3ff0, 2);
    f.ptr(0x100 + 358 * 16, 0x4200);
    f.0[0x4219] = 1;
    f.ptr(0x4208, 0x4300);
    f.ptr(0x4300, 0x4200);
    f.ptr(0x4310, 0x4200);
    f.ptr(0x4340, 0x4400);
    f.ptr(0x4418, 0x4500);
    f.ptr(0x4420, 1 | (8 << 32));
    f.ptr(0x4508, 0x4601);
    f.0[0x4601..0x4611].copy_from_slice(NAME);
    f.ptr(0x4510, 0x4700);
    f.ptr(0x4518, 0x4640);
    f.ptr(0x4520, 1);
    f.ptr(0x4708, 0x4800);
    f.ptr(0x4710, 3);
    f.ptr(0x4800, 0x4820);
    f.ptr(0x4808, 0x4860);
    for (at, tag) in [(0x4820, 11), (0x4840, 5), (0x4860, 5)] {
        f.ptr(at, if at == 0x4860 { 0x4800 } else { at + 32 });
        f.ptr(at + 8, at - 32);
        f.ptr(at + 16, tag);
    }
    f.db(0x91420, 0x91540, 0x4900, 0x4a00);
    f.ptr(0x4a00, BASE + 0x78470);
    f.ptr(0x4a08, 1);
    f.ptr(0x4a10, 0x4400);
    f.ptr(BASE + 0x78490, BASE + 0x54820);
    f.ptr(BASE + 0x784c0, BASE + 0xbdb0);
    f.ptr(BASE + 0x78528, BASE + 0x543b0);
    f.db(0x91418, 0x91538, 0x4b00, 0x4c00);
    f.ptr(0x4c00, 1);
    f.ptr(0x4c08, 0x4e00);
    f.ptr(0x4c10, 3);
    f.ptr(0x4c18, 0x4d00);
    f.ptr(0x4c20, 0x4d03);
    f.ptr(0x4c28, 0x4d08);
    f.ptr(0x4cb0, 8 << 32);
    f.0[0x4d00..0x4d03].copy_from_slice(&[0, 1, 2]);
    for (at, links, data) in [
        (0x4e00, [0x4e20, 0x4e40, 0x4e60], [1, 1, 0xaa, 0xbb]),
        (0x4e20, [0x4e00, 0x4e40, 0x4e00], [0, 0, 0, 0]),
        (0x4e40, [0x4e20, 0x4e00, 0x4e60], [1, 0, 1, 1]),
        (0x4e60, [0x4e00, 0x4e40, 0x4e00], [0, 0, 2, 2]),
    ] {
        for (i, p) in links.into_iter().enumerate() {
            f.ptr(at + i * 8, p);
        }
        f.0[at + 24..at + 28].copy_from_slice(&data);
    }
    f
}

#[test]
fn accepts_only_unique_query_identity_with_matching_signature_and_image() {
    assert_eq!(bucket(NAME), 358);
    assert_eq!(bucket(DEFINITION), 436);
    let view = snapshot(&fixture(), BASE);
    assert_eq!(view["query"]["shape_match"], true);
    assert_eq!(view["query"]["slot_20_rva"], "54820");
    assert_eq!(view["query"]["slot_b8_rva"], "543b0");
    assert_eq!(view["definition"]["shape_match"], Value::Null);
    assert_eq!(view["adapter"]["shape_match"], true);
    assert_eq!(view["adapter"]["id"], 1);
    for (at, value) in [
        (0x4300, 0x4300),
        (0x4310, usize::MAX - 7),
        (0x4601, 0),
        (0x4640, 128),
        (0x4710, 4),
        (0x4860, 0x4820),
        (0x4848, 0x4800),
        (0x4808, 0x4820),
        (0x4830, 5),
        (0x4420, 8 << 32 | 2),
        (BASE + 0x91540, 0x4b00),
        (0x4a10, 0x4408),
        (BASE + 0x78490, BASE + 0x77020),
        (BASE + 0x78528, BASE + 0x543b1),
        (0x4910, 0x4920),
    ] {
        let mut f = fixture();
        f.ptr(at, value);
        assert_ne!(snapshot(&f, BASE)["query"]["shape_match"], true, "{at:x}");
    }
    let mut f = fixture();
    f.ptr(0x4310, 0x4350);
    f.ptr(0x4350, 0x4200);
    f.ptr(0x4360, 0x4200);
    f.ptr(0x4390, 0x4400);
    assert_ne!(snapshot(&f, BASE)["query"]["shape_match"], true);
}

pub(super) fn with_definition() -> Fixture {
    let mut f = fixture();
    f.ptr(0x100 + 436 * 16, 0x5200);
    f.0[0x5219] = 1;
    f.ptr(0x5208, 0x5300);
    f.ptr(0x5300, 0x5200);
    f.ptr(0x5310, 0x5200);
    f.ptr(0x5340, 0x5400);
    f.ptr(0x5418, 0x5500);
    f.ptr(0x5420, 2 | (8 << 32));
    f.ptr(0x5508, 0x5601);
    f.0[0x5601..0x5601 + DEFINITION.len()].copy_from_slice(DEFINITION);
    f.ptr(0x5510, 0x4700);
    f.ptr(0x4900, 2);
    f.ptr(0x4910, 0x4930);
    f.ptr(0x4918, 0x4930);
    f.ptr(0x4928, 0x5a00);
    f.ptr(0x5a00, BASE + 0x789b8);
    f.ptr(0x5a08, 2);
    f.ptr(0x5a10, 0x5400);
    f.ptr(BASE + 0x789d8, BASE + 0xbd80);
    f.ptr(BASE + 0x78a08, BASE + 0x58140);
    f
}

#[test]
fn definition_has_its_own_bucket_name_and_node() {
    let mut f = with_definition();
    let view = snapshot(&f, BASE);
    assert_eq!(view["query"]["shape_match"], true);
    assert_eq!(view["definition"]["shape_match"], true);
    assert_eq!(view["definition"]["slot_50_rva"], "58140");
    f.ptr(BASE + 0x78a08, BASE + 0x58141);
    assert_ne!(snapshot(&f, BASE)["definition"]["shape_match"], true);
    f.ptr(BASE + 0x78a08, BASE + 0x58140);
    f.ptr(0x5a10, 0x4400);
    assert_ne!(snapshot(&f, BASE)["definition"]["shape_match"], true);
}

#[test]
fn adapter_requires_identity_mapping_no_constants_and_consistent_owner() {
    for (at, value) in [
        (0x4d00, 0x010200),
        (0x4cb0, 8 << 32 | 1),
        (0x4c20, 0x4d02),
        (0x4c20, 0x4d09),
        (0x4e18, 0),
        (0x4e38, 0x00010000),
        (0x4e48, 0x4e60),
        (0x4e58, 0x02010001),
        (0x4e78, 0x02020100),
        (0x4e10, 0x4e20),
        (0x4c00, 2),
        (0x4c10, 4),
        (BASE + 0x91538, 0x4900),
        (0x4c18, usize::MAX),
    ] {
        let mut f = fixture();
        f.ptr(at, value);
        assert_ne!(snapshot(&f, BASE)["adapter"]["shape_match"], true, "{at:x}");
    }
}

#[test]
fn conversion_is_limited_by_signature_arity_even_when_the_vector_is_longer() {
    for fourth in [0xff, 0] {
        let mut f = fixture();
        f.ptr(0x4c20, 0x4d05);
        f.ptr(0x4c28, 0x4d05);
        f.0[0x4d03] = fourth;
        let view = snapshot(&f, BASE);
        assert_eq!(view["adapter"]["shape_match"], true);
        assert_eq!(view["adapter"]["vector_length"], 5);
        assert_eq!(view["adapter"]["reverse_identity"], true);
        f.0[0x4d02] = 0xff;
        assert_ne!(snapshot(&f, BASE)["adapter"]["shape_match"], true);
    }
}
