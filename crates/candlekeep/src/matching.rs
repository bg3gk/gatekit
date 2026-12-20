mod cache;

use crate::{Image, Location, Result, Store, normalized, open_image, revise};
use gatekit_binary::{pe::PeFile, signatures::fingerprint};
use rusqlite::{Connection, OptionalExtension, params};
use serde::Serialize;
use std::{
    collections::{BTreeMap, HashMap},
    path::Path,
};

const ALGORITHM: &str = "amd64-runtime-function-v1";
const BODY_MATCH: &str = "normalized-body";
const SHAPE_MATCH: &str = "instruction-shape";
type Hash = [u8; 32];
type Anchor = [u8; 36];

#[derive(Debug, Serialize)]
pub struct IndexReport {
    pub image: Image,
    pub algorithm: &'static str,
    pub indexed: usize,
    pub skipped: usize,
    pub reused: bool,
    pub cache_bytes: u64,
    pub evicted: Vec<String>,
}

#[derive(Clone, Debug, Serialize)]
pub struct Candidate {
    pub location: Location,
    pub length: u32,
    pub method: &'static str,
    pub source_occurrences: usize,
    pub target_occurrences: usize,
    pub agreeing_anchors: usize,
    pub conflicting_anchors: usize,
    pub strong: bool,
}

struct Row {
    rva: u32,
    length: u32,
    instructions: u32,
    body: Hash,
    shape: Hash,
    anchors: Vec<Anchor>,
}

struct IndexedFingerprint {
    body: Vec<u8>,
    shape: Vec<u8>,
    instructions: u32,
    anchors: Vec<u8>,
}

impl Store {
    /// Index a selected image without registering it or changing any findings.
    pub fn index_image(
        &self,
        path: &Path,
        product: &str,
        build: &str,
        variant: &str,
    ) -> Result<IndexReport> {
        let (image, pe) = open_image(path, product, build, variant)?;
        for field in [product, build, variant] {
            crate::valid_text(field, "image metadata")?;
        }
        if let Some(known) = self.known_image(&image.sha256)?
            && (known.product != product
                || known.build != build
                || known.variant != variant
                || known.image_size != image.image_size)
        {
            return Err(crate::error(
                "selected image conflicts with catalog metadata",
            ));
        }
        cache::index(self, path, pe, image, cache::LIMIT)
    }

    /// Select a known local image by hash. A new build requires its own labels.
    pub fn select_image(&self, path: &Path) -> Result<IndexReport> {
        let mut pe = PeFile::open(path)?;
        let sha = pe.sha256()?;
        let image = self.known_image(&sha)?.ok_or_else(|| {
            crate::error(format!(
                "unknown local image {sha}, supply its metadata with index"
            ))
        })?;
        if image.image_size != pe.info.image_size {
            return Err(crate::error("catalog image size differs from PE"));
        }
        cache::index(self, path, pe, image, cache::LIMIT)
    }

    fn known_image(&self, sha: &str) -> Result<Option<Image>> {
        Ok(self
            .0
            .query_row(
                "SELECT sha256,name,product,build,variant,image_size FROM image WHERE sha256=?1",
                [sha],
                crate::image_row,
            )
            .optional()?)
    }

    /// With no target specified, search other variants of the same product and build.
    /// An explicit target also supports investigation across unrelated builds.
    pub fn match_location(
        &self,
        source: &Location,
        target: Option<&str>,
    ) -> Result<Vec<Candidate>> {
        let source = normalized(source)?;
        let target = target.map(crate::digest).transpose()?;
        let db = cache::reader(self)?;
        let tx = db.unchecked_transaction()?;
        let catalog = if target.is_none() {
            self.images()?
        } else {
            vec![]
        };
        let peers = peers(&tx, &source.image_sha256, target, catalog)?;
        let data = candidates(&tx, &source, &peers)?;
        tx.commit()?;
        Ok(data)
    }
}

fn peers(
    db: &Connection,
    source: &str,
    target: Option<String>,
    catalog: Vec<Image>,
) -> Result<Vec<String>> {
    cache::require(db, source)?;
    if let Some(hash) = target {
        cache::require(db, &hash)?;
        return Ok(if hash == source { vec![] } else { vec![hash] });
    }
    // A catalog can gain an image after a private comparison. Its reviewed
    // labels supersede temporary ones, even if that image is no longer local.
    let mut labels = db
        .prepare("SELECT image,product,build,variant FROM index_status")?
        .query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                (
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                ),
            ))
        })?
        .collect::<rusqlite::Result<BTreeMap<_, _>>>()?;
    for image in catalog {
        labels.insert(image.sha256, (image.product, image.build, image.variant));
    }
    let (product, build, variant) = labels
        .remove(source)
        .ok_or_else(|| crate::error("index metadata unavailable for source image"))?;
    let mut selected = Vec::new();
    for (sha, (p, b, v)) in labels {
        if p == product && b == build && v != variant {
            cache::require(db, &sha)?;
            selected.push(sha);
        }
    }
    Ok(selected)
}

pub(crate) fn invalidate_matches(db: &Connection, loc: &Location, id: Option<i64>) -> Result<()> {
    let seed = format!("{} {:08x} %", loc.image_sha256, loc.rva);
    let mut delete = db.prepare(
        "DELETE FROM binding WHERE method='matched' AND
         ((?1 IS NOT NULL AND symbol=?1 AND evidence LIKE ?2)
           OR (?1 IS NULL AND (evidence LIKE ?2 OR (image=?3 AND rva=?4))))
         RETURNING symbol",
    )?;
    let mut affected = delete
        .query_map(params![id, seed, loc.image_sha256, loc.rva], |r| {
            r.get::<_, i64>(0)
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    affected.sort_unstable();
    affected.dedup();
    for id in affected {
        revise(db, Some(id), "match-invalidated", "candlekeep")?;
    }
    Ok(())
}

fn candidates(db: &Connection, source: &Location, peers: &[String]) -> Result<Vec<Candidate>> {
    let Some(fingerprint) = db
        .query_row(
            "SELECT f.fingerprint,f.shape,f.instruction_count,f.anchors FROM function_index f
         JOIN index_status n ON n.image=f.image
         WHERE f.image=?1 AND f.rva=?2 AND n.algorithm=?3",
            params![source.image_sha256, source.rva, ALGORITHM],
            |r| {
                Ok(IndexedFingerprint {
                    body: r.get(0)?,
                    shape: r.get(1)?,
                    instructions: r.get(2)?,
                    anchors: r.get(3)?,
                })
            },
        )
        .optional()?
    else {
        return Ok(Vec::new());
    };
    let source_body_count = db.query_row(
        "SELECT count(*) FROM function_index WHERE image=?1 AND fingerprint=?2",
        params![source.image_sha256, fingerprint.body],
        |r| r.get::<_, u32>(0),
    )? as usize;
    let source_anchors = fingerprint.anchors.as_chunks::<36>().0;
    let read = |r: &rusqlite::Row<'_>| {
        Ok((
            r.get::<_, u32>(0)?,
            r.get::<_, u32>(1)?,
            r.get::<_, Vec<u8>>(2)?,
        ))
    };
    let mut body_query = db.prepare_cached(
        "SELECT rva,length,anchors FROM function_index INDEXED BY function_by_fingerprint
         WHERE image=?1 AND fingerprint=?2 ORDER BY rva",
    )?;
    let mut result = Vec::new();
    for image in peers {
        let rows = body_query
            .query_map(params![image, fingerprint.body], read)?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let target_count = rows.len();
        for (rva, length, anchors) in rows {
            let (agreeing_anchors, conflicting_anchors) =
                compare_anchors(source_anchors, anchors.as_chunks::<36>().0);
            result.push(Candidate {
                location: Location {
                    image_sha256: image.clone(),
                    rva,
                },
                length,
                method: BODY_MATCH,
                source_occurrences: source_body_count,
                target_occurrences: target_count,
                agreeing_anchors,
                conflicting_anchors,
                strong: source_body_count == 1
                    && target_count == 1
                    && fingerprint.instructions >= 12
                    && length >= 32
                    && agreeing_anchors >= 1
                    && conflicting_anchors == 0,
            });
        }
    }
    if fingerprint.instructions < 12 {
        return Ok(result);
    }
    let source_shape_count = db.query_row(
        "SELECT count(*) FROM function_index WHERE image=?1 AND shape=?2",
        params![source.image_sha256, fingerprint.shape],
        |r| r.get::<_, u32>(0),
    )? as usize;
    let mut shape_query = db.prepare_cached(
        "SELECT rva,length,anchors,fingerprint FROM function_index INDEXED BY function_by_shape
         WHERE image=?1 AND shape=?2 ORDER BY rva",
    )?;
    for image in peers {
        let rows = shape_query
            .query_map(params![image, fingerprint.shape], |r| {
                Ok((read(r)?, r.get::<_, Vec<u8>>(3)?))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let target_count = rows.len();
        for ((rva, length, anchors), body) in rows {
            let (agreeing_anchors, conflicting_anchors) =
                compare_anchors(source_anchors, anchors.as_chunks::<36>().0);
            if agreeing_anchors != 0 && body != fingerprint.body {
                result.push(Candidate {
                    location: Location {
                        image_sha256: image.clone(),
                        rva,
                    },
                    length,
                    method: SHAPE_MATCH,
                    source_occurrences: source_shape_count,
                    target_occurrences: target_count,
                    agreeing_anchors,
                    conflicting_anchors,
                    strong: false,
                });
            }
        }
    }
    Ok(result)
}

fn anchor_at(instruction: u32, hash: Hash) -> Anchor {
    let mut anchor = [0; 36];
    anchor[..4].copy_from_slice(&instruction.to_be_bytes());
    anchor[4..].copy_from_slice(&hash);
    anchor
}

fn compare_anchors(source: &[Anchor], target: &[Anchor]) -> (usize, usize) {
    let mut agreeing = 0;
    let mut conflicting = 0;
    for left in source {
        if let Ok(index) = target.binary_search_by(|right| right[..4].cmp(&left[..4])) {
            if left == &target[index] {
                agreeing += 1;
            } else {
                conflicting += 1;
            }
        }
    }
    (agreeing, conflicting)
}

fn scan(pe: &mut PeFile) -> Result<(Vec<Row>, usize)> {
    use sha2::{Digest, Sha256};
    let list = pe.functions(0, u64::from(pe.info.image_size), 1_000_000, false)?;
    if list.truncated {
        return Err(crate::error(
            "PE runtime-function count reached indexing limit",
        ));
    }
    let base = pe.info.image_base;
    let readonly_ranges = pe
        .info
        .sections
        .iter()
        .filter(|section| section.characteristics & 0xE000_0000 == 0x4000_0000)
        .map(|section| u64::from(section.rva)..u64::from(section.rva) + u64::from(section.raw_size))
        .collect::<Vec<_>>();
    let mut data_anchors = HashMap::new();
    for import in pe.imports()? {
        let item = import
            .name
            .unwrap_or_else(|| format!("#{}", import.ordinal.unwrap_or_default()));
        let anchor: Hash =
            Sha256::digest(format!("import:{}:{item}", import.dll.to_ascii_lowercase())).into();
        data_anchors.insert(import.iat_rva, Some(anchor));
    }
    let mut rows = Vec::with_capacity(list.functions.len());
    let mut calls = Vec::with_capacity(list.functions.len());
    let mut skipped = list.chained_excluded;
    for function in list.functions {
        let length = function.end_rva - function.begin_rva;
        let rva = u64::from(function.begin_rva);
        if length > 1024 * 1024 {
            skipped += 1;
            continue;
        }
        let bytes = pe.read_rva(rva, length as usize)?;
        let Ok(body) = fingerprint(&bytes, base + rva) else {
            skipped += 1;
            continue;
        };
        let mut anchors = Vec::new();
        for &(instruction, absolute) in &body.rip_references {
            let Some(referenced) = absolute.checked_sub(base) else {
                continue;
            };
            if let Some(cached) = data_anchors.get(&referenced) {
                anchors.extend(cached.map(|hash| anchor_at(instruction, hash)));
            } else if let Some(range) = readonly_ranges
                .iter()
                .find(|range| range.contains(&referenced))
            {
                let bytes = pe.read_rva(referenced, (range.end - referenced).min(256) as usize)?;
                let anchor = bytes
                    .iter()
                    .position(|byte| *byte == 0)
                    .filter(|length| *length >= 8)
                    .map(|length| &bytes[..length])
                    .filter(|text| {
                        text.iter()
                            .all(|byte| byte.is_ascii_graphic() || *byte == b' ')
                    })
                    .filter(|text| text.iter().filter(|b| b.is_ascii_alphabetic()).count() >= 4)
                    .map(|text| {
                        let mut hash = Sha256::new();
                        hash.update(b"ascii:");
                        hash.update(text);
                        Hash::from(hash.finalize())
                    });
                data_anchors.insert(referenced, anchor);
                anchors.extend(anchor.map(|hash| anchor_at(instruction, hash)));
            }
        }
        rows.push(Row {
            rva: function.begin_rva,
            length,
            instructions: body.instruction_count,
            body: body.digest,
            shape: body.shape,
            anchors,
        });
        calls.push(body.direct_callees);
    }
    let mut bodies = HashMap::new();
    let mut multiplicity = HashMap::new();
    for row in &rows {
        bodies.insert(row.rva, (row.body, row.instructions, row.length));
        *multiplicity.entry(row.body).or_insert(0usize) += 1;
    }
    for (row, calls) in rows.iter_mut().zip(calls) {
        for (instruction, absolute) in calls {
            let target = absolute
                .checked_sub(base)
                .and_then(|rva| u32::try_from(rva).ok());
            if let Some((body, instructions, length)) = target.and_then(|rva| bodies.get(&rva))
                && *instructions >= 12
                && *length >= 32
                && multiplicity[body] == 1
            {
                row.anchors.push(anchor_at(instruction, *body));
            }
        }
        row.anchors.sort_unstable();
        row.anchors.dedup();
    }
    Ok((rows, skipped))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn equal_but_swapped_references_do_not_confirm_a_match() {
        let left = [anchor_at(1, [1; 32]), anchor_at(2, [2; 32])];
        let right = [anchor_at(1, [2; 32]), anchor_at(2, [1; 32])];
        assert_eq!(compare_anchors(&left, &right), (0, 2));
        let partly_unknown = [anchor_at(2, [2; 32])];
        assert_eq!(compare_anchors(&left, &partly_unknown), (1, 0));
    }

    fn add_index(db: &Connection, image: &Image, rows: &[(u32, Hash, Hash, Vec<Anchor>)]) {
        db.execute(
            "INSERT INTO index_status VALUES(?1,?2,?3,?4,?5,'fixture',?6,0)",
            params![
                image.sha256,
                ALGORITHM,
                image.product,
                image.build,
                image.variant,
                rows.len() as i64
            ],
        )
        .unwrap();
        for (rva, body, shape, anchors) in rows {
            db.execute(
                "INSERT INTO function_index VALUES(?1,?2,50,12,?3,?4,?5)",
                params![
                    image.sha256,
                    rva,
                    body.as_slice(),
                    shape.as_slice(),
                    anchors.as_flattened()
                ],
            )
            .unwrap();
        }
    }

    #[test]
    fn weak_duplicate_and_withdrawn_locations_never_receive_an_automatic_binding() {
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch(include_str!("matching/index.sql"))
            .unwrap();
        let dx = Image {
            sha256: "11".repeat(32),
            name: "dx".into(),
            product: "test".into(),
            build: "1".into(),
            variant: "dx11".into(),
            image_size: 4096,
        };
        let vk = Image {
            sha256: "22".repeat(32),
            name: "vk".into(),
            variant: "vulkan".into(),
            ..dx.clone()
        };
        let exact = vec![anchor_at(1, [1; 32]), anchor_at(2, [2; 32])];
        let swapped = vec![anchor_at(1, [2; 32]), anchor_at(2, [1; 32])];
        add_index(
            &db,
            &dx,
            &[
                (10, [1; 32], [1; 32], exact.clone()),
                (20, [2; 32], [2; 32], exact.clone()),
                (30, [3; 32], [3; 32], exact.clone()),
                (40, [4; 32], [4; 32], exact.clone()),
            ],
        );
        add_index(
            &db,
            &vk,
            &[
                (110, [1; 32], [1; 32], exact.clone()),
                (120, [2; 32], [2; 32], exact.clone()),
                (121, [2; 32], [2; 32], exact.clone()),
                (130, [5; 32], [3; 32], exact),
                (140, [4; 32], [4; 32], swapped),
            ],
        );
        let mut store = Store(Connection::open_in_memory().unwrap());
        store.0.execute_batch(include_str!("schema.sql")).unwrap();
        store.put_image(&dx).unwrap();
        store.put_image(&vk).unwrap();
        let source = |rva| Location {
            image_sha256: dx.sha256.clone(),
            rva,
        };
        let target = |rva| Location {
            image_sha256: vk.sha256.clone(),
            rva,
        };

        for (rva, count, agrees, conflicts) in [(20, 2, 2, 0), (30, 1, 2, 0), (40, 1, 0, 2)] {
            let candidates =
                candidates(&db, &source(rva), std::slice::from_ref(&vk.sha256)).unwrap();
            assert_eq!(candidates.len(), count);
            assert!(candidates.iter().all(|candidate| !candidate.strong
                && candidate.agreeing_anchors == agrees
                && candidate.conflicting_anchors == conflicts));
            let symbol = store
                .symbolize(&source(rva), "function", None, "tester")
                .unwrap();
            assert_eq!(symbol.bindings.len(), 1);
        }

        let strong = store
            .symbolize(&source(10), "function", Some("Strong"), "tester")
            .unwrap();
        assert!(candidates(&db, &source(10), std::slice::from_ref(&vk.sha256)).unwrap()[0].strong);
        assert!(store.at(&target(110)).unwrap().is_empty());
        store
            .bind(&strong.id, &target(110), None, "verified", "tester")
            .unwrap();
        let withdrawn = store.unbind(&strong.id, &target(110), "tester").unwrap();
        assert_eq!(withdrawn.bindings.len(), 1);
        let same = store
            .symbolize(&source(10), "function", Some("Strong"), "tester")
            .unwrap();
        assert_eq!(same, withdrawn);
        assert!(store.at(&target(110)).unwrap().is_empty());
    }

    #[test]
    fn matched_peer_never_collapses_independently_observed_symbols() {
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch(include_str!("schema.sql")).unwrap();
        let dx = Image {
            sha256: "33".repeat(32),
            name: "dx".into(),
            product: "test".into(),
            build: "1".into(),
            variant: "dx11".into(),
            image_size: 4096,
        };
        let vk = Image {
            sha256: "44".repeat(32),
            name: "vk".into(),
            variant: "vulkan".into(),
            ..dx.clone()
        };
        let source = Location {
            image_sha256: dx.sha256.clone(),
            rva: 10,
        };
        let target = Location {
            image_sha256: vk.sha256.clone(),
            rva: 11,
        };
        let mut store = Store(db);
        store.put_image(&dx).unwrap();
        store.put_image(&vk).unwrap();
        let a = store
            .symbolize(&source, "function", Some("A"), "first")
            .unwrap();
        let b = store
            .symbolize(&target, "function", Some("B"), "second")
            .unwrap();

        let anchors = vec![anchor_at(1, [1; 32])];
        let cache = Connection::open_in_memory().unwrap();
        cache
            .execute_batch(include_str!("matching/index.sql"))
            .unwrap();
        add_index(&cache, &dx, &[(10, [2; 32], [3; 32], anchors.clone())]);
        add_index(&cache, &vk, &[(11, [2; 32], [3; 32], anchors)]);
        assert!(candidates(&cache, &source, std::slice::from_ref(&vk.sha256)).unwrap()[0].strong);
        assert_eq!(
            store
                .symbolize(&source, "function", Some("A"), "first")
                .unwrap(),
            a
        );
        assert_eq!(
            store
                .symbolize(&target, "function", Some("B"), "second")
                .unwrap(),
            b
        );
        assert_eq!(store.at(&target).unwrap(), [b]);
    }
}
