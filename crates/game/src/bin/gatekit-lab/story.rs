//! Read only the leading tables of the Patch 8 Osiris format used by the
//! selected Hotfix 11 packages. See LSLib's LS/Story format definitions.
use super::*;

pub(super) fn header(text: &str) -> BTreeSet<String> {
    text.lines()
        .filter_map(|line| {
            let mut words = line.split_once('(')?.0.split_whitespace();
            let kind = words.next()?;
            let name = words.next()?;
            (matches!(kind, "call" | "query" | "event" | "syscall" | "sysquery")
                && words.next().is_none())
            .then(|| format!("{kind}:{}", name.to_ascii_lowercase()))
        })
        .collect()
}

struct Input<'a>(&'a [u8]);
impl Input<'_> {
    fn take(&mut self, n: usize) -> Result<&[u8]> {
        self.0
            .split_off(..n)
            .ok_or_else(|| "Truncated Osiris table".into())
    }
    fn count(&mut self) -> Result<usize> {
        Ok(u32::from_le_bytes(self.take(4)?.try_into()?) as usize)
    }
    fn string(&mut self, mask: u8) -> Result<&[u8]> {
        let end = self
            .0
            .iter()
            .position(|c| *c == mask)
            .ok_or("Invalid Osiris string")?;
        Ok(&self.take(end + 1)?[..end])
    }
}

pub(super) fn functions(bytes: &[u8]) -> Result<BTreeSet<String>> {
    let mut input = Input(bytes);
    input.take(1)?;
    input.string(0)?;
    if !matches!(input.take(4)?, [1, 13..=15, 0, _]) {
        return Err("Unsupported Osiris header".into());
    }
    input.take(128 + 4)?;
    for _ in 0..input.count()? {
        input.string(0xad)?;
        input.take(2)?;
    }
    for _ in 0..input.count()? {
        input.take(2)?;
        for _ in 0..input.count()? {
            input.string(0xad)?;
            input.take(8)?;
        }
    }
    for _ in 0..input.count()? {
        input.string(0xad)?;
        input.take(17)?;
    }
    let mut result = BTreeSet::new();
    for _ in 0..input.count()? {
        let kind = match input.take(33)?[16] {
            1 => "event",
            2 => "query",
            3 => "call",
            6 => "sysquery",
            7 => "syscall",
            4 | 5 | 8 => "",
            _ => return Err("Unknown Osiris function kind".into()),
        };
        let encoded = input.string(0xad)?;
        if !kind.is_empty() {
            let name = String::from_utf8(encoded.iter().map(|c| c ^ 0xad).collect())?;
            result.insert(format!("{kind}:{}", name.to_ascii_lowercase()));
        }
        let mask = input.count()?;
        input.take(mask)?;
        let arity = input.take(1)?[0];
        input.take(2 * arity as usize)?;
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn compare_categories_and_require_complete_parameter_table() -> Result<()> {
        let mut bytes = vec![0, 0, 1, 15, 0, 0];
        bytes.resize(bytes.len() + 132 + 12, 0);
        bytes.extend(1u32.to_le_bytes());
        let mut record = [0; 33];
        record[16] = 3;
        bytes.extend(record);
        bytes.extend(b"GetItem\0".iter().map(|c| c ^ 0xad));
        bytes.extend([0, 0, 0, 0, 1, 5, 0]);
        assert_eq!(functions(&bytes)?, header("call getItem((STRING)_Name)"));
        assert_ne!(functions(&bytes)?, header("event getItem()"));
        bytes.pop();
        assert!(functions(&bytes).is_err());
        Ok(())
    }
}
