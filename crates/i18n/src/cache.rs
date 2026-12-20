//! Cache only analyses of byte-identical immutable inputs. Neither paths nor
//! modification times identify content. Exclude formatters and profile state.
use crate::{Entry, Source, loca, xml};
use sha2::{Digest, Sha256};
use std::{
    collections::VecDeque,
    sync::{Arc, Mutex},
};

struct Item<T> {
    digest: [u8; 32],
    value: T,
    cost: usize,
}

struct Cache<T> {
    limit: usize,
    items: Mutex<VecDeque<Item<T>>>,
}

impl<T: Clone> Cache<T> {
    const fn new(limit: usize) -> Self {
        Self {
            limit,
            items: Mutex::new(VecDeque::new()),
        }
    }
    fn get(
        &self,
        bytes: &[u8],
        parse: impl FnOnce() -> Result<(T, usize), String>,
    ) -> Result<T, String> {
        let digest = Sha256::digest(bytes).into();
        if let Ok(mut items) = self.items.lock()
            && let Some(i) = items.iter().position(|v| v.digest == digest)
        {
            let hit = items.remove(i).unwrap();
            let result = hit.value.clone();
            items.push_back(hit);
            return Ok(result);
        }
        let (value, cost) = parse()?;
        if cost <= self.limit
            && let Ok(mut items) = self.items.lock()
        {
            let mut used = items.iter().map(|row| row.cost).sum::<usize>();
            while used + cost > self.limit || items.len() >= 128 {
                let Some(old) = items.pop_front() else { break };
                used -= old.cost;
            }
            items.push_back(Item {
                digest,
                value: value.clone(),
                cost,
            });
        }
        Ok(value)
    }
}

pub(crate) fn source(
    text: &str,
    parse: impl FnOnce() -> Result<Source, String>,
) -> Result<Source, String> {
    static SOURCES: Cache<Source> = Cache::new(8 << 20);
    SOURCES.get(text.as_bytes(), || {
        let source = parse()?;
        let paths = source
            .messages
            .values()
            .flat_map(|v| v.keys())
            .map(|s| s.len() + 256)
            .sum::<usize>();
        Ok((source, paths + text.len() * 12))
    })
}

/// Return the verified, parsed contents of a native translation resource.
/// Both cache hits and misses respect the caller's remaining row budget.
pub fn native_entries(bytes: &[u8], binary: bool, max_rows: usize) -> Result<Arc<[Entry]>, String> {
    static LOCA: Cache<Arc<[Entry]>> = Cache::new(48 << 20);
    static XML: Cache<Arc<[Entry]>> = Cache::new(8 << 20);
    let cache = if binary { &LOCA } else { &XML };
    let entries = cache.get(bytes, || {
        let entries = if binary {
            loca::read_bounded(bytes, max_rows)?
        } else {
            xml::read_bounded(bytes, max_rows)?
        };
        let cost = entries
            .iter()
            .map(|e| size_of::<Entry>() + e.handle.capacity() + e.text.capacity() + 32)
            .sum();
        Ok((Arc::from(entries), cost))
    })?;
    if entries.len() > max_rows {
        return Err("Localization entry limit exceeded".into());
    }
    Ok(entries)
}
