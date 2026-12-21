use gatekit_candlekeep::{Image, Location, RenameConflict, Store};
use serde_json::Value;
use std::{
    io::{self, BufRead, BufReader, Write},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::{
        atomic::{AtomicUsize, Ordering},
        mpsc,
    },
    time::Duration,
};

struct Scratch(PathBuf);
impl Scratch {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        let exe = std::env::current_exe().unwrap();
        let parent = exe.parent().unwrap();
        let folder = parent.join(format!("candlekeep-test-{}-{id}", std::process::id()));
        std::fs::create_dir(&folder).unwrap();
        Self(folder)
    }

    fn db(&self) -> PathBuf {
        self.0.join("catalog.sqlite")
    }
}
impl Drop for Scratch {
    fn drop(&mut self) {
        for file in [
            "catalog.sqlite-wal",
            "catalog.sqlite-shm",
            "catalog.sqlite-journal",
            "catalog.sqlite.indexes.sqlite-journal",
            "catalog.sqlite.indexes.sqlite",
            "peer.bin",
            "neighbor.sqlite",
            "catalog.jsonl",
            "catalog.sqlite",
        ] {
            let _ = std::fs::remove_file(self.0.join(file));
        }
        let _ = std::fs::remove_dir(&self.0);
    }
}

struct ChildGuard(Child);
impl Drop for ChildGuard {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn process(db: &Path) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_candlekeep"));
    command.arg("--db").arg(db).arg("--json");
    command
}

fn fixture(db: &Path) -> (Store, Location, String, i64) {
    let mut store = Store::open(db).unwrap();
    let image = Image {
        sha256: "ab".repeat(32),
        name: "fixture.exe".into(),
        product: "fixture".into(),
        build: "1".into(),
        variant: "dx11".into(),
        image_size: 4096,
    };
    store.put_image(&image).unwrap();
    let location = Location {
        image_sha256: image.sha256,
        rva: 42,
    };
    let symbol = store
        .symbolize(&location, "function", Some("Initial"), "fixture")
        .unwrap();
    (store, location, symbol.id, symbol.revision)
}

const INTERRUPTION_DB: &str = "CANDLEKEEP_INTERRUPTION_TEST_DB";
const WRITER_READY: &str = "CANDLEKEEP_WRITER_READY";

#[test]
#[ignore = "child process for abrupt_writer_interruption_discards_uncommitted_catalog_changes"]
fn uncommitted_writer_child() {
    let Some(path) = std::env::var_os(INTERRUPTION_DB) else {
        return;
    };
    let mut db = rusqlite::Connection::open_with_flags(
        PathBuf::from(path),
        rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE,
    )
    .unwrap();
    db.pragma_update(None, "foreign_keys", true).unwrap();
    db.pragma_update(None, "cache_size", 8).unwrap();
    db.pragma_update(None, "cache_spill", true).unwrap();
    let tx = db
        .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
        .unwrap();
    let symbol: i64 = tx
        .query_row("SELECT id FROM symbol WHERE name='Initial'", [], |row| {
            row.get(0)
        })
        .unwrap();
    tx.execute(
        "INSERT INTO revision(kind,symbol,author) VALUES('note',?1,'interrupted writer')",
        [symbol],
    )
    .unwrap();
    let revision = tx.last_insert_rowid();
    tx.execute(
        "UPDATE symbol SET revision=?2 WHERE id=?1",
        rusqlite::params![symbol, revision],
    )
    .unwrap();
    // Exceed the page cache to put uncommitted frames on disk before signaling.
    tx.execute(
        "INSERT INTO note VALUES(?1,?2,'interrupted writer',?3)",
        rusqlite::params![revision, symbol, "unpublished".repeat(131_072)],
    )
    .unwrap();
    wait_for_interruption();
}

fn wait_for_interruption() {
    println!("{WRITER_READY}");
    io::stdout().flush().unwrap();
    io::stdin().read_line(&mut String::new()).unwrap();
    panic!("parent released the writer without interrupting it");
}

fn interruptible_writer(db: &Path, test: &str) -> ChildGuard {
    let mut writer = ChildGuard(
        Command::new(std::env::current_exe().unwrap())
            .args(["--exact", test, "--ignored", "--nocapture"])
            .env(INTERRUPTION_DB, db)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap(),
    );
    let stdout = writer.0.stdout.take().unwrap();
    let (ready, signal) = mpsc::channel();
    let reader = std::thread::spawn(move || {
        for line in BufReader::new(stdout).lines() {
            if line.unwrap().contains(WRITER_READY) {
                ready.send(()).unwrap();
                break;
            }
        }
    });
    signal.recv_timeout(Duration::from_secs(10)).unwrap();
    reader.join().unwrap();
    writer
}

#[test]
#[ignore = "child process for committed_receipt_survives_interruption_with_neighbors_intact"]
fn committed_receipt_child() {
    use gatekit_candlekeep::research::{Fact, Finding, Observation, Origin, Receipt};
    let Some(path) = std::env::var_os(INTERRUPTION_DB) else {
        return;
    };
    let mut db = Store::open(Path::new(&path)).unwrap();
    let finding = |fact| Finding {
        subject: "ui.panel".into(),
        author: "fixture".into(),
        provenance: None,
        fact,
    };
    db.record_findings(&[
        finding(Fact::Subject {
            name: "Panel".into(),
            kind: "surface".into(),
            scope: "offline".into(),
            symbols: Vec::new(),
        }),
        finding(Fact::Observation(Box::new(Observation {
            key: "sample".into(),
            origin: Origin::Fixture,
            source: "input".into(),
            source_sha256: "ab".repeat(32),
            source_key: "sample".into(),
            method: "controlled fixture".into(),
            scope: "offline".into(),
            summary: "panel shown".into(),
            target: None,
            trace: Some("trace".into()),
            receipt: Some(Receipt {
                key: "frame".into(),
                body: Some("panel shown".into()),
                body_sha256: None,
            }),
        }))),
    ])
    .unwrap();
    wait_for_interruption();
}

#[test]
fn committed_receipt_survives_interruption_with_neighbors_intact() {
    let scratch = Scratch::new();
    let db = scratch.db();
    let neighbor = scratch.0.join("neighbor.sqlite");
    rusqlite::Connection::open(&neighbor)
        .unwrap()
        .execute("CREATE TABLE unrelated(value TEXT)", [])
        .unwrap();
    let original = std::fs::read(&neighbor).unwrap();
    assert!(Store::open(&neighbor).is_err());
    assert!(Store::open_read_only(&neighbor).is_err());
    let mut child = interruptible_writer(&db, "committed_receipt_child");
    let committed = Store::open_read_only(&db)
        .unwrap()
        .receipt("ui.panel", "frame")
        .unwrap();
    assert!(committed.reviews.is_empty());
    child.0.kill().unwrap();
    assert!(!child.0.wait().unwrap().success());
    let reopened = Store::open(&db).unwrap();
    assert_eq!(
        reopened.receipt("ui.panel", "frame").unwrap().observation,
        committed.observation
    );
    assert_eq!(reopened.findings("ui.panel").unwrap().len(), 2);
    assert_eq!(std::fs::read(neighbor).unwrap(), original);
}

#[test]
fn abrupt_writer_interruption_discards_uncommitted_catalog_changes() {
    let scratch = Scratch::new();
    let db = scratch.db();
    let (mut store, location, id, _) = fixture(&db);
    let before = store.note(&id, "committed baseline", "fixture").unwrap();
    drop(store);

    let mut writer = interruptible_writer(&db, "uncommitted_writer_child");
    assert!(
        std::fs::metadata(db.with_file_name("catalog.sqlite-wal"))
            .unwrap()
            .len()
            > 32
    );
    {
        let reader = Store::open_read_only(&db).unwrap();
        let (revision, matches) = reader
            .at_many_with_revision(std::slice::from_ref(&location))
            .unwrap();
        assert_eq!(revision, before.revision);
        assert_eq!(matches[0], std::slice::from_ref(&before));
        assert!(
            reader
                .changes_since(before.revision, 10)
                .unwrap()
                .is_empty()
        );
    }

    writer.0.kill().unwrap();
    assert!(!writer.0.wait().unwrap().success());
    let mut reopened = Store::open(&db).unwrap();
    assert_eq!(
        reopened.at(&location).unwrap(),
        std::slice::from_ref(&before)
    );
    assert!(
        reopened
            .changes_since(before.revision, 10)
            .unwrap()
            .is_empty()
    );

    let integrity =
        rusqlite::Connection::open_with_flags(&db, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
            .unwrap();
    let check: String = integrity
        .pragma_query_value(None, "integrity_check", |r| r.get(0))
        .unwrap();
    assert_eq!(check, "ok");
    let foreign_violations: i64 = integrity
        .query_row("SELECT count(*) FROM pragma_foreign_key_check", [], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(foreign_violations, 0);

    let after = reopened
        .note(&id, "written after recovery", "fixture")
        .unwrap();
    assert_eq!(after.revision, before.revision + 1);
    assert_eq!(after.notes.len(), 2);
}

#[cfg(all(windows, target_arch = "x86_64"))]
#[test]
#[ignore = "child process for offline_comparison_recovers_a_cache_after_writer_interruption"]
fn cache_writer_child() {
    let Some(path) = std::env::var_os(INTERRUPTION_DB) else {
        return;
    };
    let mut db = rusqlite::Connection::open_with_flags(
        PathBuf::from(path),
        rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE,
    )
    .unwrap();
    db.pragma_update(None, "cache_size", 8).unwrap();
    db.pragma_update(None, "cache_spill", true).unwrap();
    let tx = db.transaction().unwrap();
    // Spill more pages than the tiny cache holds, including the function
    // used by the comparison. Keep this independent of the test EXE size.
    let deleted = tx
        .execute(
            "DELETE FROM function_index WHERE rowid IN (
            SELECT rowid FROM function_index ORDER BY rva, image LIMIT 512
        )",
            [],
        )
        .unwrap();
    assert!(deleted > 0);
    wait_for_interruption();
}

#[cfg(all(windows, target_arch = "x86_64"))]
#[test]
fn offline_comparison_recovers_a_cache_after_writer_interruption() {
    let scratch = Scratch::new();
    let db = scratch.db();
    let source = std::env::current_exe().unwrap();
    let peer = scratch.0.join("peer.bin");
    let mut bytes = std::fs::read(&source).unwrap();
    bytes.push(1);
    std::fs::write(&peer, bytes).unwrap();
    let mut store = Store::open(&db).unwrap();
    let a = store.register_image(&source, "fixture", "1", "a").unwrap();
    let b = store.register_image(&peer, "fixture", "1", "b").unwrap();
    let portable = || {
        let output = process(&db).arg("export-portable").output().unwrap();
        assert!(output.status.success());
        output.stdout
    };
    let original = portable();
    let input = scratch.0.join("catalog.jsonl");
    std::fs::write(&input, &original).unwrap();
    let cache = db.with_added_extension("indexes.sqlite");
    let select = || {
        let output = process(&db)
            .arg("select-image")
            .arg(&source)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        serde_json::from_slice::<Value>(&output.stdout).unwrap()
    };
    assert_eq!(select()["reused"], false);
    let rva: u32 =
        rusqlite::Connection::open_with_flags(&cache, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
            .unwrap()
            .query_row("SELECT min(rva) FROM function_index", [], |r| r.get(0))
            .unwrap();
    let compare = || {
        let output = process(&db)
            .args([
                "match",
                &a.sha256,
                &rva.to_string(),
                "--target",
                &b.sha256,
                "--local",
            ])
            .arg(&source)
            .arg("--local")
            .arg(&peer)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        output.stdout
    };
    let before = compare();
    let candidates: Vec<Value> = serde_json::from_slice(&before).unwrap();
    assert!(
        candidates
            .iter()
            .any(|c| c["location"]["rva"] == rva && c["location"]["image_sha256"] == b.sha256)
    );
    let mut writer = interruptible_writer(&cache, "cache_writer_child");
    assert!(
        std::fs::metadata(scratch.0.join("catalog.sqlite.indexes.sqlite-journal"))
            .unwrap()
            .len()
            > 512
    );
    assert_eq!(portable(), original);
    writer.0.kill().unwrap();
    assert!(!writer.0.wait().unwrap().success());
    assert_eq!(select()["reused"], true);
    assert_eq!(compare(), before);
    assert!(
        process(&db)
            .arg("import-portable")
            .arg(input)
            .output()
            .unwrap()
            .status
            .success()
    );
    assert_eq!(portable(), original);
}

#[test]
fn cli_processes_initialize_concurrently_and_watch_committed_changes() {
    let scratch = Scratch::new();
    let db = scratch.db();
    let initializers: Vec<_> = (0..5)
        .map(|_| {
            process(&db)
                .arg("init")
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .unwrap()
        })
        .collect();
    for child in initializers {
        let output = child.wait_with_output().unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    let (_store, location, id, revision) = fixture(&db);
    let read = Store::open_read_only(&db).unwrap();
    let mut watch = ChildGuard(
        process(&db)
            .args(["watch", "--after", &revision.to_string()])
            .stdout(Stdio::piped())
            .spawn()
            .unwrap(),
    );
    let stdout = watch.0.stdout.take().unwrap();
    let (writer, lines) = mpsc::channel();
    let reader = std::thread::spawn(move || {
        for line in BufReader::new(stdout).lines() {
            if writer.send(line.unwrap()).is_err() {
                break;
            }
        }
    });

    let children: Vec<_> = (0..5)
        .map(|i| {
            process(&db)
                .args([
                    "note",
                    &id,
                    &format!("note-{i}"),
                    "--author",
                    &format!("agent-{i}"),
                ])
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .unwrap()
        })
        .collect();
    for child in children {
        let output = child.wait_with_output().unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
    let mut cursor = revision;
    for _ in 0..5 {
        let line = lines.recv_timeout(Duration::from_secs(5)).unwrap();
        let change: Value = serde_json::from_str(&line).unwrap();
        let next = change["revision"].as_i64().unwrap();
        assert!(next > cursor);
        assert_eq!(change["symbol_id"], id);
        assert_eq!(change["kind"], "note");
        cursor = next;
    }
    assert_eq!(read.at(&location).unwrap()[0].notes.len(), 5);
    assert!(read.changes_since(cursor, 1).unwrap().is_empty());
    drop(watch);
    reader.join().unwrap();
}

#[test]
fn names_and_exact_binding_observations_preserve_concurrent_edits() {
    let scratch = Scratch::new();
    let db = scratch.db();
    let (mut store, location, id, original) = fixture(&db);
    let read = Store::open_read_only(&db).unwrap();
    let first = store.rename(&id, "Revised", "first", original).unwrap();
    let error = store.rename(&id, "Lost", "second", original).unwrap_err();
    assert_eq!(
        error.downcast_ref::<RenameConflict>().unwrap().current,
        first
    );
    let process_error = process(&db)
        .args([
            "rename",
            &id,
            "Losing CLI",
            "--author",
            "cli",
            "--expect",
            &original.to_string(),
        ])
        .output()
        .unwrap();
    assert_eq!(process_error.status.code(), Some(2));
    let message: Value = serde_json::from_slice(&process_error.stderr).unwrap();
    assert_eq!(message["error"], "revision_conflict");
    assert_eq!(message["current"]["name"], "Revised");
    assert_eq!(read.search("Initial", 10).unwrap()[0].id, id);

    let children: Vec<_> = (0..2)
        .map(|i| {
            process(&db)
                .args([
                    "bind",
                    &id,
                    &location.image_sha256,
                    "42",
                    "--length",
                    "4",
                    "--evidence",
                    &format!("evidence-{i}"),
                    "--author",
                    &format!("agent-{i}"),
                ])
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .unwrap()
        })
        .collect();
    for child in children {
        let output = child.wait_with_output().unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
    let (revision, live) = read
        .at_many_with_revision(&[
            location.clone(),
            Location {
                rva: 41,
                ..location.clone()
            },
            location.clone(),
        ])
        .unwrap();
    assert_eq!(revision, live[0][0].revision);
    assert_eq!(live[0], live[2]);
    assert!(live[1].is_empty());
    let binding = &live[0][0].bindings[0];
    assert_eq!(binding.observations.len(), 2);
    assert!(
        binding
            .observations
            .iter()
            .any(|entry| entry.text == "evidence-0")
    );
    assert!(
        binding
            .observations
            .iter()
            .any(|entry| entry.text == "evidence-1")
    );
    let retry = store
        .bind(&id, &location, Some(4), "evidence-1", "agent-1")
        .unwrap();
    assert_eq!(retry, live[0][0]);
    let folded = store
        .symbolize(&location, "function", Some("Folded"), "fixture")
        .unwrap();
    assert_ne!(folded.id, id);
    assert_eq!(read.at(&location).unwrap().len(), 2);
}

#[test]
fn resolve_filters_by_exact_image_and_export_streams_one_snapshot() {
    let scratch = Scratch::new();
    let db = scratch.db();
    let (mut store, location, id, revision) = fixture(&db);
    let other_image = Image {
        sha256: "cd".repeat(32),
        name: "fixture-vk.exe".into(),
        product: "fixture".into(),
        build: "1".into(),
        variant: "vulkan".into(),
        image_size: 4096,
    };
    store.put_image(&other_image).unwrap();
    let other_location = Location {
        image_sha256: other_image.sha256,
        rva: 14,
    };
    store.rename(&id, "Revised", "first", revision).unwrap();
    store
        .bind(&id, &other_location, Some(12), "manual evidence", "first")
        .unwrap();
    let duplicate = store
        .symbolize(&location, "type", Some("Revised"), "second")
        .unwrap();
    let reader = Store::open_read_only(&db).unwrap();
    let complete = reader.resolve("Revised", None).unwrap();
    assert_eq!(complete.len(), 2);
    assert_eq!(complete[1].id, duplicate.id);
    let scoped = reader
        .resolve("Initial", Some(&other_location.image_sha256))
        .unwrap();
    assert_eq!(scoped.len(), 1);
    assert_eq!(scoped[0].id, id);
    assert_eq!(scoped[0].bindings.len(), 1);
    assert_eq!(scoped[0].bindings[0].location, other_location);

    let output = process(&db).arg("export").output().unwrap();
    assert!(output.status.success());
    let exported: Vec<Value> = BufReader::new(output.stdout.as_slice())
        .lines()
        .map(|line| serde_json::from_str(&line.unwrap()).unwrap())
        .collect();
    assert_eq!(exported.len(), 5);
    assert_eq!(exported[0]["type"], "candlekeep");
    assert!(exported[0].get("schema").is_none());
    assert_eq!(exported[3]["symbol"]["aliases"][0], "Initial");
    assert_eq!(
        exported[3]["symbol"]["bindings"][1]["observations"][0]["text"],
        "manual evidence"
    );
    assert_eq!(exported[4]["symbol"]["id"], duplicate.id);
    assert_eq!(exported[0]["revision"], complete[1].revision);
}
