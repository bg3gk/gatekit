use super::{
    Options, Result, SPELL, Value, error, json,
    reader::{Reader, wide, word},
};

fn uuid(raw: &[u8]) -> String {
    let part = |i: usize| u16::from_le_bytes([raw[i], raw[i + 1]]);
    format!(
        "{:08x}-{:04x}-{:04x}-{:04x}-{:04x}{:04x}{:04x}",
        word(raw, 0),
        part(4),
        part(6),
        part(8),
        part(10),
        part(12),
        part(14)
    )
}

impl Reader<'_> {
    pub fn resources(&self, options: &Options) -> Result<Value> {
        let registry = self.read(self.banks, 64)?;
        let ids = self.map(&registry, 0, 4, 1024)?;
        let banks = self.read(wide(&registry, 48), ids.len() * 2)?;
        let mut list = None;
        let mut progression = None;
        let mut lookup = Vec::new();
        let mut indexed = 0;
        let mut lists = std::collections::BTreeSet::new();
        let mut referenced = Vec::new();
        for (index, address) in banks.as_chunks::<8>().0.iter().enumerate() {
            let address = wide(address, 0);
            if address == 0 {
                continue;
            }
            let bank = self.read(address, 0x90)?;
            let id = word(&ids, index * 4);
            let node = self.text(word(&bank, 12))?;
            let target = match node.as_str() {
                "SpellList" => Some(&options.list),
                "Progression" => Some(&options.progression),
                _ if options.lookup.is_some() => None,
                _ => continue,
            };
            let keys = self.map(&bank, 0x50, 16, 250_000)?;
            if node == "SpellList" {
                lists.extend(keys.as_chunks::<16>().0.iter().map(|key| uuid(key)));
            }
            indexed += 1;
            let describe = |row| json!({"bank":id,"node":node,"row":row,"total":keys.len()/16});
            for (row, key) in keys.as_chunks::<16>().0.iter().enumerate() {
                let name = uuid(key);
                if options
                    .lookup
                    .as_ref()
                    .is_some_and(|v| v.eq_ignore_ascii_case(&name))
                {
                    lookup.push(describe(row));
                }
                if !target.is_some_and(|v| v.eq_ignore_ascii_case(&name)) {
                    continue;
                }
                // Each typed bank stores rows inline. Cross-check its first
                // two GUIDs against the key vector before indexing the target.
                if keys.len() < 32 {
                    return Err(error("Expected multiple entries in this bank"));
                }
                let values = wide(&bank, 0x80);
                let stride = if node == "SpellList" { 0x60 } else { 0x168 };
                let prefix = self.read(values, stride + 24)?;
                if prefix[8..24] != keys[..16] || prefix[stride + 8..stride + 24] != keys[16..32] {
                    return Err(error(format!("Unexpected {node} row stride")));
                }
                let entry = self.read(
                    values
                        .checked_add((row * stride) as u64)
                        .ok_or("Bad bank value")?,
                    stride,
                )?;
                if &entry[8..24] != key {
                    return Err(error(format!("Inconsistent {node} GUID")));
                }
                let mut report = describe(row);
                report["stride"] = json!(stride);
                report["uuid"] = json!(name);
                if node == "SpellList" {
                    let spells = self
                        .array(&entry, 0x40, 4, 16384)?
                        .as_chunks::<4>()
                        .0
                        .iter()
                        .map(|id| self.text(word(id, 0)))
                        .collect::<Result<Vec<_>>>()?;
                    report["count"] = json!(spells.len());
                    report["has_magic_missile"] = json!(spells.iter().any(|s| s == SPELL));
                    report["spells"] = json!(spells);
                    list = Some(report);
                } else {
                    let selections = self.array(&entry, 0x128, 0x60, 128)?;
                    let mut spells = Vec::new();
                    for item in selections.as_chunks::<0x60>().0 {
                        referenced.push(uuid(item));
                        spells.push(json!({"spell_list":uuid(item),"count":word(item,16)}));
                    }
                    report["select_spells"] = json!(spells);
                    report["type"] = json!(entry[0xc8]);
                    report["level"] = json!(entry[0xc9]);
                    report["multiclass"] = json!(entry[0xe0] != 0);
                    progression = Some(report);
                }
            }
        }
        for key in referenced {
            if !lists.contains(&key) {
                return Err(error(format!("Unknown SelectSpells list {key}")));
            }
        }
        Ok(
            json!({"spell_list":list.ok_or("No matching SpellList")?,"progression":progression.ok_or("No matching Progression")?,"indexed_banks":indexed,"lookup":lookup}),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_all_little_endian_uuid_fields() {
        assert_eq!(
            uuid(&[
                0xd4, 0xc4, 0x33, 0x0e, 0x84, 0xd7, 0xfb, 0x4c, 0x2e, 0x85, 0x10, 0xe5, 0x10, 0xdd,
                0xf2, 0x0e
            ]),
            "0e33c4d4-d784-4cfb-852e-e510dd100ef2"
        );
    }
}
