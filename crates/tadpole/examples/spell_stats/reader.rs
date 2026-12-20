use super::{Process, Result, Roots, SPELL, Value, error, json};

use super::fixed_strings::FixedStrings;
pub(super) use super::fixed_strings::{wide, word};

pub(super) struct Reader<'a> {
    process: &'a Process,
    strings: FixedStrings<'a>,
    stats: u64,
    prototypes: u64,
    pub banks: u64,
}

impl<'a> Reader<'a> {
    pub fn new(process: &'a Process, base: u64, roots: Roots) -> Result<Self> {
        let slot = |rva| -> Result<u64> {
            let address = wide(&process.read(base + rva, 8)?, 0);
            if !(0x10000..0x8000_0000_0000).contains(&address) {
                return Err(error(format!(
                    "Global 0x{rva:x} unavailable. Wait for the game to load."
                )));
            }
            Ok(address)
        };
        Ok(Self {
            process,
            strings: FixedStrings::open(process, base, roots.strings)?,
            stats: slot(roots.stats)?,
            prototypes: slot(roots.stats + 8)?,
            banks: slot(roots.banks)?,
        })
    }

    pub fn read(&self, address: u64, length: usize) -> Result<Vec<u8>> {
        if length == 0 {
            return Ok(Vec::new());
        }
        if !(0x10000..0x8000_0000_0000).contains(&address) || length > 16 << 20 {
            return Err(error("Invalid registry span"));
        }
        self.process.read(address, length)
    }

    pub fn array(&self, row: &[u8], at: usize, width: usize, max: usize) -> Result<Vec<u8>> {
        let capacity = word(row, at + 8) as usize;
        let len = word(row, at + 12) as usize;
        if len > capacity || len > max {
            return Err(error(format!(
                "Invalid array at +0x{at:x}, length {len}, capacity {capacity}"
            )));
        }
        self.read(wide(row, at), len * width)
    }

    pub fn map(&self, row: &[u8], at: usize, key_size: usize, max: usize) -> Result<Vec<u8>> {
        let count = word(row, at + 44);
        if count > word(row, at + 56) || count != word(row, at + 28) {
            return Err(error(format!(
                "Inconsistent map at +0x{at:x}, keys={count}, links={}, values={}",
                word(row, at + 28),
                word(row, at + 56)
            )));
        }
        self.array(row, at + 32, key_size, max)
    }

    pub fn text(&self, id: u32) -> Result<String> {
        self.strings.text(id)
    }

    // Resolve through the manager's NameToHandle table. The object row and
    // modifier must independently identify themselves with the selected ID.
    fn named(&self, manager: &[u8], name: &str) -> Result<(usize, u32)> {
        let table = 0x18;
        let keys = self.map(manager, table, 4, 250_000)?;
        let matching = self.strings.matching(
            keys.as_chunks::<4>().0.iter().map(|k| word(k, 0)),
            &std::collections::BTreeSet::from([name]),
        )?;
        for (i, key) in keys.as_chunks::<4>().0.iter().enumerate() {
            let key = word(key, 0);
            if matching.contains_key(&key) {
                let entries = self.read(wide(manager, table + 48), keys.len())?;
                let handle = word(&entries, 4 * i) as usize;
                if handle >= word(manager, 20) as usize {
                    return Err(error("Invalid named element handle"));
                }
                return Ok((handle, key));
            }
        }
        Err(error(format!("Missing {name} in {} keys", keys.len() / 4)))
    }

    pub fn stats(&self, children: bool) -> Result<Value> {
        let stats = self.read(self.stats, 0x390)?;
        let (row, key) = self.named(&stats[0xc0..], SPELL)?;
        let objects = self.array(&stats, 0xc8, 8, 250_000)?;
        let object = self.read(wide(&objects, 8 * row), 0xe8)?;
        if word(&object, 0x20) != key {
            return Err(error("Object name mismatch"));
        }
        let kind = word(&object, 0xe4) as usize;
        let modifiers = self.array(&stats, 0x68, 8, 2048)?;
        if kind >= modifiers.len() / 8 {
            return Err(error("Missing modifier list"));
        }
        let schema = self.read(wide(&modifiers, kind * 8), 0x64)?;
        let class = self.text(word(&schema, 0x60))?;
        if class != "SpellData" {
            return Err(error(format!("Unexpected modifier list {class}")));
        }
        let (index, id) = self.named(&schema, "TargetRadius")?;
        let attributes = self.array(&schema, 8, 8, 4096)?;
        let field = self.read(wide(&attributes, index * 8), 16)?;
        if word(&field, 12) != id {
            return Err(error("Modifier name mismatch"));
        }
        let enumeration = word(&field, 0) as usize;
        let types = self.array(&stats, 8, 8, 8192)?;
        if enumeration >= types.len() / 8 {
            return Err(error("Invalid enumeration"));
        }
        let ty = self.text(word(&self.read(wide(&types, 8 * enumeration), 4)?, 0))?;
        let start = wide(&object, 8);
        let end = wide(&object, 16);
        if end < start || end > wide(&object, 24) || end - start != attributes.len() as u64 / 2 {
            return Err(error("Spell properties do not match the modifier list"));
        }
        let property = word(&self.read(start + index as u64 * 4, 4)?, 0);
        if ty != "FixedString" {
            return Err(error(format!("Unsupported TargetRadius enumeration {ty}")));
        }
        let pool = self.array(&stats, 0x340, 4, 1 << 20)?;
        if property == 0 || property as usize >= pool.len() / 4 {
            return Err(error(format!(
                "Invalid FixedString pool index {property} of {}",
                pool.len() / 4
            )));
        }
        let value_id = word(&pool, property as usize * 4);
        let value = self.text(value_id)?;
        let radius = value
            .parse::<f32>()
            .map_err(|e| error(format!("TargetRadius {value:?} is not numeric: {e}")))?;
        if !radius.is_finite() {
            return Err(error("Invalid TargetRadius"));
        }
        let manager = self.read(self.prototypes, 0x48)?;
        let spell_ids = self.map(&manager, 8, 4, 250_000)?;
        let spell = spell_ids
            .as_chunks::<4>()
            .0
            .iter()
            .position(|id| word(id, 0) == key)
            .ok_or("Missing spell prototype")?;
        let pointers = self.read(wide(&manager, 8 + 48), spell_ids.len() * 2)?;
        let prototype = self.read(wide(&pointers, spell * 8), 0x40)?;
        if word(&prototype, 0) != row as u32 || word(&prototype, 8) != key {
            return Err(error(
                "Spell prototype does not resolve to this RPGStats object",
            ));
        }
        let mut result = json!({"name":SPELL,"class":class,"object":row,"prototype":spell,"level":word(&prototype,0x3c),"modifier_list":kind,"attribute_index":index,"attribute_type":ty,"pool_index":property,"fixed_string":value_id,"value":value,"TargetRadius":radius});
        if children {
            let mut entries = Vec::new();
            for (i, pointer) in pointers.as_chunks::<8>().0.iter().enumerate() {
                if wide(pointer, 0) == 0 || i == spell {
                    continue;
                }
                let proto = self.read(wide(pointer, 0), 0x40)?;
                let child = word(&proto, 0) as usize;
                if child >= objects.len() / 8 || wide(&objects, child * 8) == 0 {
                    continue;
                }
                let record = self.read(wide(&objects, child * 8), 0xe8)?;
                if word(&record, 0xe0) as usize != row || word(&record, 0xe4) as usize != kind {
                    continue;
                }
                let name = word(&record, 0x20);
                if name != word(&proto, 8) || name != word(&spell_ids, i * 4) {
                    return Err(error("Child spell identity mismatch"));
                }
                let base = wide(&record, 8);
                if wide(&record, 16).checked_sub(base) != Some(end - start) {
                    return Err(error("Invalid child property vector"));
                }
                let item = word(&self.read(base + index as u64 * 4, 4)?, 0) as usize;
                let value = if item == 0 || item == u32::MAX as usize {
                    None
                } else if item < pool.len() / 4 {
                    Some(self.text(word(&pool, item * 4))?)
                } else {
                    return Err(error("Bad child string index"));
                };
                entries.push(
                    json!({"name":self.text(name)?,"level":word(&proto,0x3c),"TargetRadius":value}),
                );
            }
            entries.sort_by(|a, b| a["name"].as_str().cmp(&b["name"].as_str()));
            result["children"] = Value::Array(entries);
        }
        Ok(result)
    }
}
