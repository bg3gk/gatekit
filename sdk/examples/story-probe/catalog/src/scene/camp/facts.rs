//! Narrow reader for the typed fact tables used by the camp control.
//! Resolve a name and signature through the function and database node.
//! Identical strings also occur in rule conditions and initialization code.
use super::*;

const MASK: u8 = 0xad;
const LIMIT: usize = 64 << 20;
type Rows = Vec<Vec<String>>;

fn number(raw: &[u8]) -> io::Result<u32> {
    Ok(u32::from_le_bytes(raw.first_chunk().copied().ok_or_else(
        || io::Error::other("Missing story integer"),
    )?))
}

fn unique<T>(values: impl Iterator<Item = T>, kind: &str) -> io::Result<T> {
    let mut values = values;
    let first = values
        .next()
        .ok_or_else(|| io::Error::other(format!("Missing {kind}")))?;
    require(values.next().is_none(), &format!("Ambiguous {kind}"))?;
    Ok(first)
}

fn positions<'a>(raw: &'a [u8], key: &'a [u8]) -> impl Iterator<Item = usize> + 'a {
    raw.split(|&b| b == key[0])
        .skip(1)
        .scan(
            raw.iter().position(|&b| b == key[0]).unwrap_or(raw.len()),
            move |at, part| {
                let position = *at;
                *at += 1 + part.len();
                Some(position)
            },
        )
        .filter(|&i| raw[i..].starts_with(key))
}

fn owner(raw: &[u8], name: &str, signature: &[u8]) -> io::Result<(usize, u32)> {
    let mut key: Vec<_> = name.bytes().map(|b| b ^ MASK).collect();
    key.push(MASK);
    let mut function = key.clone();
    // One output-mask byte, all inputs, then short type IDs.
    function.extend([1, 0, 0, 0, 0]);
    function.extend(signature);
    let at = unique(
        positions(raw, &function)
            .filter(|&i| i >= 33 && raw[i - 17] == 4 && raw[i - 16..i] == [0u8; 16]),
        name,
    )?;
    let node = number(&raw[at - 21..])?;
    require(node != 0, "No node for story database")?;
    let mut stamp = vec![1];
    stamp.extend(node.to_le_bytes());
    key.push(signature[0]);
    let at = unique(
        positions(raw, &key).filter(|&i| i > at + function.len() && raw[i - 9..i - 4] == stamp),
        name,
    )?;
    let id = number(&raw[at - 4..])?;
    require((1..=65535).contains(&id), "Invalid story database index")?;
    Ok((at, id))
}

fn facts(raw: &[u8], id: u32, tags: &[u8]) -> io::Result<Rows> {
    let count = number(raw)? as usize;
    require(count <= 8192, "Oversized fact list")?;
    let mut tail = &raw[4..];
    let mut rows = Vec::new();
    for _ in 0..count {
        require(
            tail.first() == Some(&(tags.len() as u8)),
            "Wrong fact arity",
        )?;
        tail = &tail[1..];
        let mut row = Vec::new();
        for &tag in tags {
            let value = tail
                .first_chunk::<6>()
                .ok_or_else(|| io::Error::other("Truncated fact value"))?;
            // Character, flag and resource arguments can be stored under
            // the underlying GUIDSTRING type. Only accept present literals.
            require(
                value[..3] == [0xff, 9, b'0']
                    && (value[3] == 5 || value[3] == tag || tag == 5 && matches!(value[3], 6..=8))
                    && value[4..] == [0, 1],
                &format!(
                    "Unsupported story fact value {value:?} for {tag} row {}",
                    rows.len()
                ),
            )?;
            tail = &tail[6..];
            let end = tail
                .iter()
                .take(256)
                .position(|&b| b == MASK)
                .ok_or_else(|| io::Error::other("Invalid fact string"))?;
            let bytes = tail[..end].iter().map(|b| b ^ MASK).collect();
            row.push(String::from_utf8(bytes).map_err(io::Error::other)?);
            tail = &tail[end + 1..];
        }
        rows.push(row);
    }
    require(number(tail)? == id + 1, "Unconfirmed next database")?;
    Ok(rows)
}

pub(super) fn table(raw: &[u8], name: &str, tags: &[u8]) -> io::Result<(u32, usize, Rows)> {
    require(
        raw.len() <= LIMIT
            && raw.starts_with(b"\0Osiris save file")
            && raw[1..]
                .iter()
                .take(256)
                .position(|&b| b == 0)
                .is_some_and(|i| raw.get(i + 2..i + 6) == Some(&[1, 15, 0, 0]))
            && !tags.is_empty()
            && tags.len() <= 5
            && tags.iter().all(|t| matches!(t, 5 | 6 | 11 | 16)),
        "Expected a short-type Osiris 1.15 save",
    )?;
    let mut params = vec![tags.len() as u8];
    for &tag in tags {
        params.extend([tag, 0]);
    }
    let (node, id) = owner(raw, name, &params)?;
    let mut key = id.to_le_bytes().to_vec();
    key.extend(params);
    let at = unique(positions(raw, &key).filter(|&i| i > node), name)?;
    Ok((id, at, facts(&raw[at + key.len()..], id, tags)?))
}

#[test]
fn match_function_node_signature_and_row_boundary_together() {
    let text = |s: &str| s.bytes().chain([0]).map(|b| b ^ MASK).collect::<Vec<_>>();
    let mut raw = b"\0Osiris save file\0\x01\x0f\0\0".to_vec();
    raw.extend([0; 12]);
    raw.extend(51u32.to_le_bytes());
    raw.push(4);
    raw.extend([0; 16]);
    raw.extend(text("DB_Dialogs"));
    raw.extend([1, 0, 0, 0, 0, 2, 5, 0, 11, 0]);
    let link = raw.len();
    raw.push(1);
    raw.extend(51u32.to_le_bytes());
    raw.extend(37u32.to_le_bytes());
    raw.extend(text("DB_Dialogs"));
    raw.push(2);
    let key = raw.len();
    raw.extend(37u32.to_le_bytes());
    raw.extend([2, 5, 0, 11, 0]);
    let count = raw.len();
    raw.extend(1u32.to_le_bytes());
    raw.push(2);
    for (tag, s) in [(6, "speaker"), (11, "resource")] {
        raw.extend([0xff, 9, b'0', tag, 0, 1]);
        raw.extend(text(s));
    }
    raw.extend(38u32.to_le_bytes());
    let read = |raw: &[u8]| table(raw, "DB_Dialogs", &[5, 11]);
    let (id, at, rows) = read(&raw).unwrap();
    assert_eq!((id, at), (37, key));
    assert_eq!(rows, [["speaker", "resource"]]);
    for i in [
        link + 1,
        key,
        key + 7,
        count,
        count + 4,
        count + 5,
        raw.len() - 1,
    ] {
        let mut other = raw.clone();
        other[i] ^= 1;
        assert!(read(&other).is_err());
    }
    assert!(read(&raw[..raw.len() - 1]).is_err());
    raw.extend_from_within(key..);
    assert!(read(&raw).is_err());
}
