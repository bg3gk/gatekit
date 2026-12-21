use super::*;
use crate::{Location, open_image};
use std::{
    fs,
    sync::atomic::{AtomicUsize, Ordering},
};

struct Fixture(PathBuf);

#[test]
fn incomplete_indexes_are_not_usable_even_with_the_right_identity() -> Result<()> {
    let db = Connection::open_in_memory()?;
    db.execute_batch(INDEX)?;
    db.pragma_update(None, "user_version", 42)?;
    crate::check_schema(&db, INDEX, "function index")?;
    db.execute_batch("ALTER TABLE function_index DROP COLUMN anchors")?;
    assert!(crate::check_schema(&db, INDEX, "function index").is_err());
    Ok(())
}

impl Fixture {
    fn new() -> Result<Self> {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let exe = std::env::current_exe()?;
        let folder = exe.parent().unwrap().join(format!(
            "index-fixture-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&folder)?;
        let fixture = Self(folder);
        // Restrict the exception directory in two offline copies of this
        // Rust test executable. The overlay changes only the image digest.
        let mut bytes = fs::read(exe)?;
        let nt = u32::from_le_bytes(bytes[0x3c..0x40].try_into()?) as usize;
        let size = nt + 24 + 112 + 3 * 8 + 4;
        let length = u32::from_le_bytes(bytes[size..size + 4].try_into()?).min(512 * 12);
        bytes[size..size + 4].copy_from_slice(&length.to_le_bytes());
        fs::write(fixture.0.join("first.bin"), &bytes)?;
        bytes.push(1);
        fs::write(fixture.0.join("second.bin"), bytes)?;
        Ok(fixture)
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        for name in [
            "first.bin",
            "second.bin",
            "catalog.sqlite-wal",
            "catalog.sqlite-shm",
            "catalog.sqlite",
            "catalog.sqlite.indexes.sqlite-journal",
            "catalog.sqlite.indexes.sqlite",
        ] {
            let _ = fs::remove_file(self.0.join(name));
        }
        let _ = fs::remove_dir(&self.0);
    }
}

fn snapshot(store: &Store) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    store.export_portable(&mut bytes)?;
    Ok(bytes)
}

#[test]
fn offline_selection_rebuilds_without_publishing_a_finding() -> Result<()> {
    let fixture = Fixture::new()?;
    let first = fixture.0.join("first.bin");
    let second = fixture.0.join("second.bin");
    let catalog = fixture.0.join("catalog.sqlite");
    let mut owner = Store::open(&catalog)?;
    let dx = owner.register_image(&first, "pair", "1", "dx11")?;
    let vk = owner.register_image(&second, "pair", "1", "vulkan")?;
    let original = snapshot(&owner)?;
    let store = Store::open_read_only(&catalog)?;
    let a = store.select_image(&first)?;
    assert!(!a.reused && a.indexed > 0);
    let warm = store.select_image(&first)?;
    assert!(warm.reused);
    assert_eq!(a.cache_bytes, warm.cache_bytes);
    assert_eq!(snapshot(&store)?, original);
    let location = Location {
        image_sha256: dx.sha256.clone(),
        rva: reader(&store)?.query_row("SELECT min(rva) FROM function_index", [], |r| r.get(0))?,
    };
    assert!(store.match_location(&location, None).is_err());
    let b = store.select_image(&second)?;
    assert_ne!(a.image.sha256, b.image.sha256);
    assert_eq!(a.indexed, b.indexed);
    let matches = store.match_location(&location, None)?;
    assert!(
        matches
            .iter()
            .any(|c| c.location.image_sha256 == vk.sha256 && c.location.rva == location.rva)
    );
    assert_eq!(snapshot(&store)?, original);

    let symbol = owner.symbolize(&location, "function", Some("Fixture"), "test")?;
    assert_eq!(symbol.bindings.len(), 1);
    let peer = Location {
        image_sha256: vk.sha256.clone(),
        rva: location.rva,
    };
    let reviewed = owner.bind(&symbol.id, &location, None, "test source", "test")?;
    assert_eq!(reviewed.bindings.len(), 1);
    owner.bind(&symbol.id, &peer, None, "test peer", "test")?;
    owner.unbind(&symbol.id, &peer, "test")?;
    let expected = snapshot(&store)?;
    let before = serde_json::to_vec(&matches)?;
    {
        let mut cache = writer(&store, LIMIT)?;
        let tx = cache.transaction()?;
        tx.execute("DELETE FROM function_index WHERE image=?1", [&dx.sha256])?;
        drop(tx);
        assert_eq!(
            serde_json::to_vec(&store.match_location(&location, None)?)?,
            before
        );
        cache.execute(
            "UPDATE index_status SET algorithm='other' WHERE image=?1",
            [&dx.sha256],
        )?;
    }
    assert!(store.match_location(&location, None).is_err());
    assert!(!store.select_image(&first)?.reused);
    writer(&store, LIMIT)?.execute(
        "DELETE FROM function_index WHERE image=?1 AND rva=?2",
        params![dx.sha256, location.rva],
    )?;
    assert!(store.match_location(&location, None).is_err());
    assert!(!store.select_image(&first)?.reused);
    assert_eq!(
        serde_json::to_vec(&store.match_location(&location, None)?)?,
        before
    );
    fs::remove_file(path(&store)?)?;
    assert!(store.match_location(&location, Some(&vk.sha256)).is_err());
    assert_eq!(store.resolve("Fixture", None)?.len(), 1);
    assert!(!store.select_image(&first)?.reused);
    assert!(!store.select_image(&second)?.reused);
    assert_eq!(
        serde_json::to_vec(&store.match_location(&location, None)?)?,
        before
    );
    assert!(store.at(&peer)?.is_empty());
    assert_eq!(snapshot(&store)?, expected);
    Ok(())
}

#[test]
fn eviction_requires_a_reproducible_image_and_an_atomic_replacement() -> Result<()> {
    let fixture = Fixture::new()?;
    let first = fixture.0.join("first.bin");
    let second = fixture.0.join("second.bin");
    let mut store = Store::open(&fixture.0.join("catalog.sqlite"))?;
    let known = store.register_image(&first, "pair", "1", "dx11")?;
    let location = Location {
        image_sha256: known.sha256.clone(),
        rva: 42,
    };
    let original_symbol = store.symbolize(&location, "function", Some("Prior"), "test")?;
    let reviewed = store.bind(&original_symbol.id, &location, None, "manual", "review")?;
    let before = snapshot(&store)?;
    let a = store.select_image(&first)?;
    let budget = a.cache_bytes + 8 * 4096;
    let original = fs::read(&first)?;
    fs::copy(&second, &first)?;
    assert!(store.select_image(&first).is_err());
    let attempt = || {
        let (info, pe) = open_image(&second, "pair", "1", "vulkan")?;
        index(&store, &second, pe, info, budget)
    };
    let failure = attempt().unwrap_err();
    assert!(
        failure.to_string().contains("no reproducible entry"),
        "{failure}"
    );
    require(&reader(&store)?, &known.sha256)?;
    fs::write(&first, original)?;
    let b = attempt()?;
    assert!(b.cache_bytes <= budget);
    assert_eq!(b.evicted, std::slice::from_ref(&known.sha256));
    require(&reader(&store)?, &b.image.sha256)?;
    assert!(require(&reader(&store)?, &known.sha256).is_err());
    fs::remove_file(first)?;
    let unavailable = store
        .match_location(&location, Some(&b.image.sha256))
        .unwrap_err();
    assert!(unavailable.to_string().contains(&known.sha256));
    assert_eq!(store.resolve("Prior", Some(&known.sha256))?, [reviewed]);
    assert_eq!(store.images()?, [known]);
    assert_eq!(snapshot(&store)?, before);
    Ok(())
}

#[test]
fn a_foreign_database_is_not_a_cache() -> Result<()> {
    let fixture = Fixture::new()?;
    let first = fixture.0.join("first.bin");
    let store = Store::open(&fixture.0.join("catalog.sqlite"))?;
    let foreign = path(&store)?;
    Connection::open(&foreign)?.execute("CREATE TABLE unrelated(value)", [])?;
    let before = fs::read(&foreign)?;
    assert!(store.index_image(&first, "pair", "1", "dx11").is_err());
    assert_eq!(fs::read(&foreign)?, before);
    assert!(store.images()?.is_empty());
    Ok(())
}
