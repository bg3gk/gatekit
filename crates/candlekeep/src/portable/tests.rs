use super::*;
use crate::{Image, Location};

fn empty() -> Result<Store> {
    Store::initialize(Connection::open_in_memory()?)
}

fn fixture() -> Result<(Store, Location)> {
    let mut store = empty()?;
    let location = Location {
        image_sha256: "ab".repeat(32),
        rva: 0x100,
    };
    for (sha256, variant) in [
        (location.image_sha256.clone(), "dx11"),
        ("cd".repeat(32), "vulkan"),
    ] {
        store.put_image(&Image {
            sha256,
            name: format!("fixture-{variant}.exe"),
            product: "fixture".into(),
            build: "1".into(),
            variant: variant.into(),
            image_size: 0x1000,
        })?;
    }
    let s = store.symbolize(&location, "function", Some("Initial"), "fixture")?;
    let renamed = store.rename(&s.id, "Current", "reviewer", s.revision)?;
    store.bind(&renamed.id, &location, Some(8), "same target", "reviewer")?;
    store.bind(&renamed.id, &location, None, "new observation", "reviewer")?;
    store.note(&renamed.id, "line one\n\"quoted\" <text> — 🎯", "fixture")?;
    Ok((store, location))
}

fn bytes(store: &Store) -> Result<Vec<u8>> {
    let mut out = Vec::new();
    store.export_portable(&mut out)?;
    Ok(out)
}

#[test]
fn handoff_checks_content_even_when_the_fork_is_behind() -> Result<()> {
    let (mut shared, _) = fixture()?;
    let mut local = empty()?;
    let base = bytes(&shared)?;
    let summary = local.import_portable(&base[..])?;
    assert_eq!(local.check_shared(&base[..])?, summary);
    shared.note("ck:1", "shared", "fixture")?;
    let newer = bytes(&shared)?;
    local.check_shared(&newer[..])?;
    assert_eq!(bytes(&local)?, base);
    local.note("ck:1", "private", "fixture")?;
    let fork = bytes(&local)?;
    assert!(local.check_shared(&base[..]).is_err());
    assert!(local.check_shared(&newer[..]).is_err());
    shared.note("ck:1", "later", "fixture")?;
    assert!(local.check_shared(&bytes(&shared)?[..]).is_err());
    assert!(local.check_shared(&fork[..fork.len() / 2]).is_err());
    local.check_shared(&fork[..])?;
    assert_eq!(bytes(&local)?, fork);
    Ok(())
}

#[test]
fn portable_reader_has_no_files_and_cannot_write() -> Result<()> {
    let (source, location) = fixture()?;
    let input = bytes(&source)?;
    let mut reader = Store::from_portable(input.as_slice())?;
    assert!(reader.0.path().is_none_or(str::is_empty));
    assert_eq!(reader.at(&location)?, source.at(&location)?);
    assert!(reader.note("ck:1", "new evidence", "fixture").is_err());
    assert_eq!(bytes(&reader)?, input);
    assert!(Store::from_portable(&input[..input.len() / 2]).is_err());
    Ok(())
}

#[test]
fn each_durable_table_exports_every_column_in_primary_key_order() -> Result<()> {
    let store = empty()?;
    let mut tables = store
        .0
        .prepare("SELECT name FROM sqlite_schema WHERE type='table'")?;
    let mut seen = 0;
    for row in tables.query_map([], |row| row.get::<_, String>(0))? {
        let name = row?;
        let table = TABLES
            .iter()
            .find(|t| t.name == name)
            .expect("durable table");
        let (columns, key): (String, String) = store.0.query_row(
            "SELECT group_concat(name ORDER BY cid),
                    group_concat(name ORDER BY pk) FILTER(WHERE pk>0)
             FROM pragma_table_info(?1)",
            [&name],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        assert_eq!(columns, table.columns, "{name}");
        assert_eq!(key, table.key, "{name}");
        seen += 1;
    }
    assert_eq!(seen, TABLES.len());
    Ok(())
}

#[test]
fn restoration_preserves_manual_addresses_unbound_history_and_exact_ids() -> Result<()> {
    let (mut source, location) = fixture()?;
    let second = Location {
        image_sha256: "cd".repeat(32),
        rva: 0x400,
    };
    source.bind("ck:1", &second, None, "other renderer", "reviewer")?;
    source.unbind("ck:1", &second, "reviewer")?;
    let folded = source.symbolize(&location, "site", Some("Initial"), "author")?;
    source.add_alias(&folded.id, "Current", "author")?;
    source.0.execute_batch(
        "INSERT INTO revision VALUES(9007199254740993,'index',NULL,'candlekeep');
         CREATE TABLE index_status AS SELECT sha256 AS image, 'old' AS algorithm FROM image;
         CREATE TABLE function_index AS SELECT sha256 AS image, x'00' AS fingerprint FROM image;",
    )?;
    let mut out = Vec::new();
    let summary = source.export_portable(&mut out)?;
    assert_eq!(summary.revision, 9_007_199_254_740_993);
    let mut restored = empty()?;
    assert_eq!(restored.import_portable(&out[..])?, summary);
    assert_eq!(restored.import_portable(&out[..])?, summary);
    assert_eq!(bytes(&restored)?, out);
    assert_eq!(
        source.changes_since(0, 100)?,
        restored.changes_since(0, 100)?
    );
    assert_eq!(source.at(&location)?, restored.at(&location)?);
    assert_eq!(restored.resolve("Initial", None)?.len(), 2);
    assert_eq!(restored.resolve("Current", None)?.len(), 2);
    assert!(restored.at(&second)?.is_empty());
    assert_eq!(
        restored.0.query_row(
            "SELECT (SELECT count(*) FROM excluded_binding),
                    (SELECT count(*) FROM binding_evidence),
                    (SELECT count(*) FROM sqlite_schema WHERE name IN ('index_status','function_index'))",
            [],
            |r| Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, i64>(1)?,
                r.get::<_, i64>(2)?
            ))
        )?,
        (1, 3, 0)
    );
    Ok(())
}

#[test]
fn advances_a_shared_history_without_rolling_back_private_edits() -> Result<()> {
    let (mut source, loc) = fixture()?;
    let base = bytes(&source)?;
    let mut target = empty()?;
    target.import_portable(&base[..])?;
    source.unbind("ck:1", &loc, "author")?;
    let head = source.show("ck:1")?;
    source.rename(&head.id, "Renamed", "author", head.revision)?;
    let update = bytes(&source)?;
    target.import_portable(&update[..])?;
    assert_eq!(bytes(&target)?, update);
    target.note("ck:1", "local note", "private")?;
    let local = bytes(&target)?;
    target.import_portable(&base[..])?;
    target.import_portable(&update[..])?;
    assert_eq!(bytes(&target)?, local);
    source.note("ck:1", "different note", "private")?;
    assert!(target.import_portable(&bytes(&source)?[..]).is_err());
    source.add_alias("ck:1", "Additional", "author")?;
    assert!(target.import_portable(&bytes(&source)?[..]).is_err());
    assert_eq!(bytes(&target)?, local);
    Ok(())
}

#[test]
fn older_import_preserves_local_renames_aliases_new_bindings_and_withdrawals() -> Result<()> {
    let (mut local, loc) = fixture()?;
    let before = bytes(&local)?;
    let head = local.show("ck:1")?;
    local.rename(&head.id, "Private", "private", head.revision)?;
    local.add_alias(&head.id, "Alternate", "private")?;
    let another = Location {
        image_sha256: "cd".repeat(32),
        rva: 0x800,
    };
    local.bind("ck:1", &another, Some(4), "new evidence", "private")?;
    local.unbind("ck:1", &loc, "private")?;
    let current = bytes(&local)?;
    local.import_portable(&before[..])?;
    assert_eq!(bytes(&local)?, current);
    assert!(local.at(&loc)?.is_empty());
    assert_eq!(local.at(&another)?, local.resolve("Alternate", None)?);
    Ok(())
}

#[test]
fn unrelated_locations_with_matching_local_numbers_require_reconciliation() -> Result<()> {
    let (mut local, loc) = fixture()?;
    let before = bytes(&local)?;
    let (mut other, _) = fixture()?;
    other
        .0
        .execute("UPDATE binding SET rva=?1", [loc.rva + 1])?;
    other.note("ck:1", "later update", "author")?;
    assert!(local.import_portable(&bytes(&other)?[..]).is_err());
    assert_eq!(bytes(&local)?, before);
    Ok(())
}

#[test]
fn a_different_header_is_rejected_even_with_its_own_digest() -> Result<()> {
    let header = "{\"format\":\"candlekeep-portable\",\"version\":99}\n";
    let summary = PortableSummary {
        records: 0,
        revision: 0,
        sha256: format!("{:x}", Sha256::digest(header)),
    };
    let input = format!("{header}{}\n", serde_json::to_string(&summary)?);
    for mut store in [empty()?, fixture()?.0] {
        let before = bytes(&store)?;
        assert!(store.import_portable(input.as_bytes()).is_err());
        assert_eq!(bytes(&store)?, before);
    }
    Ok(())
}

#[test]
fn incomplete_or_damaged_files_never_publish_a_partial_catalog() -> Result<()> {
    let (source, _) = fixture()?;
    let file = String::from_utf8(bytes(&source)?)?;
    let mut target = empty()?;
    let before = bytes(&target)?;
    for bad in [
        String::new(),
        file[..file.trim_end().rfind('\n').unwrap()].to_owned(),
        file.replace("line one", "line two"),
        file.replace("binding_evidence", "unrecognized"),
        format!("{file}{file}"),
    ] {
        assert!(target.import_portable(bad.as_bytes()).is_err());
        assert_eq!(bytes(&target)?, before);
    }
    target.import_portable(file.replace('\n', "\r\n").as_bytes())?;
    assert_eq!(bytes(&target)?, file.as_bytes());
    Ok(())
}

#[test]
fn a_later_note_cannot_revise_a_binding_or_spelling() -> Result<()> {
    for mutation in [
        "UPDATE binding SET evidence='replacement'",
        "UPDATE binding SET method='observed'",
        "UPDATE binding SET length=16",
        "UPDATE symbol SET name='Initial'; UPDATE alias SET name='Current'",
        "INSERT INTO alias VALUES(1,'Inserted')",
    ] {
        let (mut target, _) = fixture()?;
        let before = bytes(&target)?;
        let (mut source, _) = fixture()?;
        source.note("ck:1", "extra observation", "author")?;
        source.0.execute_batch(mutation)?;
        assert!(
            target.import_portable(&bytes(&source)?[..]).is_err(),
            "{mutation}"
        );
        assert_eq!(bytes(&target)?, before);
    }
    Ok(())
}

#[test]
fn evidence_for_another_renderer_does_not_override_local_provenance() -> Result<()> {
    let (mut target, _) = fixture()?;
    let before = bytes(&target)?;
    let (mut source, _) = fixture()?;
    source
        .0
        .execute("UPDATE binding SET evidence='different origin'", [])?;
    let other = Location {
        image_sha256: "cd".repeat(32),
        rva: 0x400,
    };
    source.bind("ck:1", &other, None, "additional address", "reviewer")?;
    assert!(target.import_portable(&bytes(&source)?[..]).is_err());
    assert_eq!(bytes(&target)?, before);
    Ok(())
}

#[test]
fn malformed_links_are_rejected_even_if_the_file_digest_is_valid() -> Result<()> {
    for mutation in [
        "UPDATE symbol SET revision=1",
        "UPDATE revision SET kind='alias' WHERE kind='note'",
        "UPDATE note SET author='someone else'",
        "UPDATE binding_evidence SET revision=2 WHERE revision=(SELECT min(revision) FROM binding_evidence)",
        "UPDATE binding_evidence SET rva=0",
        "UPDATE binding SET rva=4095",
        "DELETE FROM binding_evidence",
        "DELETE FROM note",
    ] {
        let mut target = empty()?;
        let before = bytes(&target)?;
        let (source, _) = fixture()?;
        source.0.execute_batch(mutation)?;
        assert!(
            target.import_portable(&bytes(&source)?[..]).is_err(),
            "{mutation}"
        );
        assert_eq!(bytes(&target)?, before);
    }
    Ok(())
}
