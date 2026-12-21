use super::*;
use sha2::{Digest, Sha256};
use std::{os::windows::fs::OpenOptionsExt, process::Command};
use windows_sys::Win32::Storage::FileSystem::FILE_SHARE_READ;
use zip::write::SimpleFileOptions;

struct Fixture(PathBuf);

impl Fixture {
    fn new() -> io::Result<Self> {
        let id = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path = env::temp_dir()
            .canonicalize()?
            .join(format!("gatekit-package-{}-{id}", std::process::id()));
        fs::create_dir(&path)?;
        Ok(Self(path))
    }
    fn root(&self) -> PathBuf {
        self.0.join("Local bundle Ω")
    }

    fn archive(&self, version: &str, body: &[u8], bad_hash: bool) -> io::Result<PathBuf> {
        let path = self.0.join(format!("{version}.zip"));
        let mut zip = zip::ZipWriter::new(File::create_new(&path)?);
        let options =
            SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
        let mut files = BTreeMap::new();
        for (key, bytes) in [
            ("gatekit.exe", body),
            ("tadpole.exe", version.as_bytes()),
            ("candlekeep.exe", version.as_bytes()),
            ("gatekit-dev.exe", version.as_bytes()),
            ("gatekit-i18n.exe", version.as_bytes()),
            ("docs/guide.txt", b"manual".as_slice()),
            ("tools/component-λ/mock.txt", b"fixture".as_slice()),
        ] {
            zip.start_file(key, options)?;
            zip.write_all(bytes)?;
            files.insert(key, format!("{:x}", Sha256::digest(bytes)));
        }
        if bad_hash {
            files.insert("gatekit.exe", "a".repeat(64));
        }
        zip.start_file(MANIFEST, options)?;
        zip.write_all(&serde_json::to_vec(
            &json!({"version":version,"repository":null,"files":files}),
        )?)?;
        zip.finish()?;
        Ok(path)
    }

    fn manager_archive(&self, version: &str, cli: &[u8], network: bool) -> io::Result<PathBuf> {
        let path = self.0.join(format!("{version}.zip"));
        let mut zip = zip::ZipWriter::new(File::create_new(&path)?);
        let options =
            SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
        let mut files = BTreeMap::new();
        for (key, data) in [
            ("gatekit.exe", cli),
            ("GateKit Manager.exe", version.as_bytes()),
            ("Runtime/GateKit.dll", version.as_bytes()),
            ("Runtime/GateKitMedia.dll", version.as_bytes()),
        ]
        .into_iter()
        .chain(network.then_some(("gatekit-network.exe", version.as_bytes())))
        {
            zip.start_file(key, options)?;
            zip.write_all(data)?;
            files.insert(key, format!("{:x}", Sha256::digest(data)));
        }
        zip.start_file(MANIFEST, options)?;
        zip.write_all(&serde_json::to_vec(
            &json!({"version":version,"files":files}),
        )?)?;
        zip.finish()?;
        Ok(path)
    }

    fn check_clean(&self) -> io::Result<()> {
        for entry in fs::read_dir(self.root())? {
            assert!(
                !entry?
                    .file_name()
                    .to_string_lossy()
                    .starts_with(".gatekit-")
            );
        }
        Ok(())
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        if crate::validate_tree(&self.0, true).is_ok() {
            let _ = fs::remove_dir_all(&self.0);
        }
    }
}

#[test]
fn inventory_distinguishes_existence_from_integrity_and_can_cancel() -> io::Result<()> {
    let tmp = Fixture::new()?;
    let root = tmp.root();
    publish(&root, Some(&tmp.archive("1", b"first", false)?))?;
    fs::write(root.join("tadpole.exe"), "2")?;
    let status = inspect_bundle(&root, false, false, |_, _| Ok(()))?;
    assert_eq!(status["ready"], true);
    assert_eq!(status["verified"], false);
    let verification = bundle_info(&root, false)?;
    assert_eq!(verification["missing"], json!(["tadpole.exe"]));
    assert_eq!(verification["verified"], false);
    let cancelled = inspect_bundle(&root, false, true, |_, _| {
        Err(io::ErrorKind::Interrupted.into())
    });
    assert_eq!(cancelled.unwrap_err().kind(), io::ErrorKind::Interrupted);
    fs::remove_file(root.join("tadpole.exe"))?;
    assert_eq!(
        inspect_bundle(&root, false, false, |_, _| Ok(()))?["ready"],
        false
    );
    tmp.check_clean()
}

#[test]
fn corrupt_zip_and_conflicts_leave_existing_files_untouched() -> io::Result<()> {
    let tmp = Fixture::new()?;
    let root = tmp.root();
    let good = tmp.archive("1", b"first", false)?;
    let bad = tmp.archive("2", b"update", true)?;
    assert!(publish(&root, None).is_err());
    assert!(!root.exists());
    fs::create_dir(&root)?;
    fs::write(root.join("gatekit.exe"), "foreign")?;
    assert!(publish(&root, Some(&good)).is_err());
    assert_eq!(fs::read(root.join("gatekit.exe"))?, b"foreign");
    fs::remove_file(root.join("gatekit.exe"))?;
    publish(&root, Some(&good))?;
    let inventory = fs::read(root.join(MANIFEST))?;
    assert!(publish(&root, Some(&bad)).is_err());
    fs::write(&bad, "not a ZIP")?;
    assert!(publish(&root, Some(&bad)).is_err());
    assert_eq!(fs::read(root.join(MANIFEST))?, inventory);
    assert_eq!(fs::read(root.join("gatekit.exe"))?, b"first");
    fs::write(root.join("tadpole.exe"), "local change")?;
    assert!(publish(&root, None).is_err());
    assert_eq!(fs::read(root.join("tadpole.exe"))?, b"local change");
    tmp.check_clean()
}

#[test]
fn release_inventory_requires_unambiguous_windows_paths() -> io::Result<()> {
    let hash = "a".repeat(64);
    for extra in [
        r#""tadpole.exe":"HASH""#,
        r#""Docs/How.txt":"HASH","docs/Examples.txt":"HASH""#,
        r#""Docs":"HASH","docs/How.txt":"HASH""#,
        r#""Docs/COM¹.txt":"HASH""#,
        r#""Docs/../sibling":"HASH""#,
    ] {
        let json = format!(
            r#"{{"version":"1","files":{{"tadpole.exe":"HASH","candlekeep.exe":"HASH",{extra}}}}}"#,
        )
        .replace("HASH", &hash);
        assert!(Manifest::parse(json.as_bytes()).is_err(), "{extra}");
    }
    Ok(())
}

#[test]
fn unchanged_members_are_verified_in_the_archive_and_until_commit() -> io::Result<()> {
    let tmp = Fixture::new()?;
    let root = tmp.root();
    let old = tmp.archive("1", b"first", false)?;
    publish(&root, Some(&old))?;
    let original = fs::read(root.join(MANIFEST))?;
    let damaged = tmp.archive("2", b"second", false)?;
    let mut zip = fs::read(&damaged)?;
    let start = zip.windows(6).position(|w| w == b"manual").unwrap();
    zip[start] ^= 1;
    fs::write(&damaged, zip)?;
    assert!(publish(&root, Some(&damaged)).is_err());
    assert_eq!(fs::read(root.join(MANIFEST))?, original);
    let mut attempted = false;
    let next = tmp.archive("3", b"third", false)?;
    let guide = root.join("docs/guide.txt");
    apply_checked(&root, Some(&next), false, |p| {
        if p.phase == "Installing files" && p.done == p.total {
            attempted = true;
            assert!(fs::write(&guide, b"new text").is_err());
            assert!(fs::rename(&guide, root.join("another.txt")).is_err());
        }
        Ok(())
    })?;
    assert!(attempted);
    assert_eq!(fs::read(guide)?, b"manual");
    assert_eq!(bundle_info(&root, false)?["verified"], true);
    tmp.check_clean()
}

#[test]
fn recovery_cannot_claim_an_unlisted_file_during_direct_reinstallation() -> io::Result<()> {
    let tmp = Fixture::new()?;
    let root = tmp.root();
    let old = tmp.archive("1", b"first", false)?;
    publish(&root, Some(&old))?;
    let tx = root.join(".gatekit-stage-11-22");
    fs::create_dir_all(tx.join("previous"))?;
    fs::create_dir(tx.join("new"))?;
    let foreign = tx.join("previous/note.txt");
    fs::write(&foreign, "unrelated")?;
    let bytes = serde_json::to_vec(&(
        &root,
        [
            Change {
                name: "note.txt".into(),
                before: Some(digest(&foreign)?),
                after: None,
            },
            Change {
                name: MANIFEST.into(),
                before: Some(digest(&root.join(MANIFEST))?),
                after: None,
            },
        ],
    ))?;
    fs::write(tx.join("pending.json"), &bytes)?;
    assert!(recover_bundle(&root, false, |_| Ok(())).is_err());
    assert!(publish(&root, Some(&old)).is_err());
    assert!(!root.join("note.txt").exists());
    assert_eq!(fs::read(&foreign)?, b"unrelated");
    assert_eq!(fs::read(tx.join("pending.json"))?, bytes);
    Ok(())
}

#[test]
fn update_and_uninstall_preserve_user_files_and_existing_directories() -> io::Result<()> {
    let tmp = Fixture::new()?;
    let root = tmp.root();
    let one = tmp.archive("1", b"first", false)?;
    let two = tmp.archive("2", b"second", false)?;
    fs::create_dir_all(root.join("docs"))?;
    fs::write(root.join("my project.txt"), "unmanaged")?;
    publish(&root, Some(&one))?;
    assert_eq!(publish(&root, Some(&two))?["version"], "2");
    assert_eq!(fs::read(root.join("gatekit.exe"))?, b"second");
    assert_eq!(publish(&root, Some(&two))?["changed"], 0);
    assert_eq!(publish(&root, None)?["uninstalled"], true);
    assert!(!root.join("tools").exists() && !root.join(MANIFEST).exists());
    assert!(root.join("docs").is_dir());
    assert_eq!(fs::read(root.join("my project.txt"))?, b"unmanaged");
    tmp.check_clean()
}

#[test]
fn portable_update_never_claims_existing_directories_or_copied_path_marker() -> io::Result<()> {
    let tmp = Fixture::new()?;
    let root = tmp.root();
    let one = tmp.archive("1", b"first", false)?;
    let two = tmp.archive("2", b"second", false)?;
    zip::ZipArchive::new(File::open(one)?)?.extract(&root)?;
    // A portable copy can contain a marker for the original installation.
    let marker = b"PATH\nother directory\n";
    fs::write(root.join(".gatekit-user-path"), marker)?;
    publish(&root, Some(&two))?;
    assert!(Manifest::read(&root)?.managed_dirs.is_empty());
    publish(&root, None)?;
    assert!(root.join("tools/component-λ").is_dir());
    assert_eq!(fs::read(root.join(".gatekit-user-path"))?, marker);
    Ok(())
}

#[test]
fn installer_rejects_game_directories_and_linked_targets() -> io::Result<()> {
    let tmp = Fixture::new()?;
    let root = tmp.root();
    let one = tmp.archive("1", b"first", false)?;
    let game = tmp.0.join("game");
    fs::create_dir_all(game.join("bin"))?;
    for image in ["bin/bg3.exe", "bin/bg3_dx11.exe"] {
        fs::write(game.join(image), "fixture")?;
        assert!(publish(&game.join("bin/GateKit"), Some(&one)).is_err());
        assert!(!game.join("bin/GateKit").exists());
        fs::remove_file(game.join(image))?;
    }
    fs::create_dir(&root)?;
    let outside = game.join("guide.txt");
    fs::write(&outside, "foreign")?;
    let link = root.join("docs");
    junction::create(&game, &link)?;
    let linked_result = publish(&root, Some(&one));
    fs::remove_dir(&link)?;
    assert!(linked_result.is_err());
    let alias = root.join("gatekit.exe");
    fs::hard_link(&outside, &alias)?;
    let alias_result = publish(&root, Some(&one));
    fs::remove_file(&alias)?;
    assert!(alias_result.is_err());
    assert_eq!(fs::read(outside)?, b"foreign");
    tmp.check_clean()
}

#[test]
fn recovery_respects_the_installed_inventory_when_an_update_adds_the_service() -> io::Result<()> {
    for (before_inventory, committed) in [(true, false), (false, false), (false, true)] {
        let tmp = Fixture::new()?;
        let root = tmp.root();
        let installed = tmp.manager_archive("1.0.0", b"first", false)?;
        let next = tmp.manager_archive("2.0.0", b"second", true)?;
        assert!(archive_version(&installed, true).is_err());
        assert!(apply_bundle(&root, Some(&installed), true, |_| {}).is_err());
        zip::ZipArchive::new(File::open(installed)?)?.extract(&root)?;
        let original = digest(&root.join(MANIFEST))?;
        let service = root.join("gatekit-network.exe");
        fs::write(&service, "unrelated")?;
        assert!(apply_bundle(&root, Some(&next), true, |_| {}).is_err());
        assert_eq!(fs::read(&service)?, b"unrelated");
        fs::remove_file(&service)?;

        let stopped = std::panic::catch_unwind(|| {
            apply_checked(&root, Some(&next), true, |p| {
                if p.phase == "Installing files"
                    && p.done + usize::from(before_inventory) == p.total
                {
                    panic!("worker lost during publication")
                }
                Ok(())
            })
        });
        assert!(stopped.is_err());
        let tx = fs::read_dir(&root)?
            .filter_map(Result::ok)
            .find(staged)
            .unwrap()
            .path();
        if committed {
            move_new(&tx.join("pending.json"), &tx.join("committed.json"))?;
        } else {
            let empty = tx.join("new/Runtime");
            fs::remove_dir(&empty)?;
            let outside = tmp.0.join("outside");
            fs::create_dir(&outside)?;
            junction::create(&outside, &empty)?;
            let rejected = recover_bundle(&root, true, |_| Ok(()));
            fs::remove_dir(&empty)?;
            assert!(rejected.is_err());
            assert!(fs::read_dir(&outside)?.next().is_none());
            assert_eq!(fs::read(root.join("gatekit.exe"))?, b"second");
        }
        assert!(recover_bundle(&root, true, |progress| {
            if !committed && progress.done == 0 {
                let empty = tx.join("new/Runtime");
                assert!(empty.is_dir());
                assert!(fs::rename(empty, tx.join("redirected")).is_err());
            }
            Ok(())
        })?);
        if !committed {
            assert_eq!(digest(&root.join(MANIFEST))?, original);
            assert_eq!(fs::read(root.join("gatekit.exe"))?, b"first");
            assert!(!service.exists());
            apply_bundle(&root, Some(&next), true, |_| {})?;
        }
        assert_eq!(fs::read(&service)?, b"2.0.0");
        assert_eq!(bundle_info(&root, true)?["verified"], true);
        tmp.check_clean()?;
    }
    Ok(())
}

#[test]
#[ignore = "requires GATEKIT_MANAGER_CLI and its GATEKIT_MANAGER_CLI_SHA256"]
fn detached_update_and_startup_recover_in_an_isolated_manager() -> io::Result<()> {
    let tmp = Fixture::new()?;
    let root = tmp.root();
    let verified = |variable: &str| -> io::Result<Vec<u8>> {
        let cli = crate::profile::resolve(Path::new(&env::var_os(variable).unwrap()))?;
        assert!(cli.is_absolute() && cli.ends_with("gatekit.exe"));
        // Cargo may hard-link its read-only build outputs. Only an independent,
        // digest-checked copy inside the fixture becomes a managed executable.
        assert!(crate::checked(&cli)?.is_file());
        let bytes = fs::read(&cli)?;
        let expected = env::var(format!("{variable}_SHA256")).unwrap();
        assert!(expected.eq_ignore_ascii_case(&format!("{:x}", Sha256::digest(&bytes))));
        Ok(bytes)
    };
    let current = verified("GATEKIT_MANAGER_CLI")?;
    let previous = env::var_os("GATEKIT_PREVIOUS_MANAGER_CLI")
        .map(|_| verified("GATEKIT_PREVIOUS_MANAGER_CLI"))
        .transpose()?;
    let old = tmp.manager_archive("1.0.0", previous.as_deref().unwrap_or(&current), true)?;
    let next = tmp.manager_archive("2.0.0", &current, true)?;
    apply_bundle(&root, Some(&old), true, |_| {})?;
    let original = digest(&root.join(MANIFEST))?;
    let profiles = root.join("Profiles");
    fs::create_dir(&profiles)?;
    fs::write(profiles.join("keep"), b"unrelated")?;
    let invoke = |args: &[&str], success: bool| -> io::Result<Value> {
        let mut cmd = Command::new(root.join("gatekit.exe"));
        for (key, _) in env::vars_os() {
            if key
                .to_string_lossy()
                .to_ascii_uppercase()
                .starts_with("GATEKIT_")
            {
                cmd.env_remove(key);
            }
        }
        let result = cmd
            .current_dir(&root)
            .env_remove("BG3_INSTALL")
            .env(
                "PATH",
                PathBuf::from(env::var_os("SystemRoot").unwrap()).join("System32"),
            )
            .arg("--json")
            .args(args)
            .output()?;
        assert!(
            result.status.success() == success,
            "{}",
            String::from_utf8_lossy(&result.stdout)
        );
        Ok(serde_json::from_slice(&result.stdout)?)
    };
    let stopped = std::panic::catch_unwind(|| {
        apply_checked(&root, Some(&next), true, |progress| {
            if progress.phase == "Installing files" && progress.done == progress.total {
                panic!("installer stopped after replacing the inventory")
            }
            Ok(())
        })
    });
    assert!(stopped.is_err());
    assert_eq!(Manifest::read(&root)?.version, "2.0.0");
    if previous.as_ref().is_some_and(|old| old != &current) {
        let stopped = invoke(
            &["profile", "layout", "create", "Stop before dispatch"],
            false,
        )?;
        assert!(
            stopped["error"]
                .as_str()
                .unwrap()
                .contains("Restart GateKit"),
            "{stopped}"
        );
        assert!(!root.join("Settings/sidebar.json").exists());
    }
    let list = invoke(&["profile", "list", "--quick"], true)?;
    assert_eq!(list["profiles"], json!([]));
    assert_eq!(digest(&root.join(MANIFEST))?, original);
    assert_eq!(bundle_info(&root, true)?["ready"], true);
    let update = |archive: &Path| -> io::Result<Value> {
        let pending = invoke(&["update", "--from", archive.to_str().unwrap()], true)?;
        assert_eq!(pending["pending"], true);
        let worker: UpdateOwner = serde_json::from_value(pending["worker"].clone())?;
        worker.wait()?;
        let report: Value =
            serde_json::from_slice(&fs::read(root.join("Temp/update-result.json"))?)?;
        assert_eq!(report["worker"], json!(worker));
        let cleanup: UpdateOwner = serde_json::from_value(report["cleanup"].clone())?;
        cleanup.wait()?;
        assert_eq!(invoke(&["settings"], true)?["last_update"], report);
        assert_eq!(fs::read_dir(root.join("Temp"))?.count(), 1);
        Ok(report)
    };
    let report = update(&next)?;
    assert_eq!(report["result"]["version"], "2.0.0", "{report}");
    let damaged = tmp.0.join("damaged.zip");
    let mut bytes = fs::read(&next)?;
    let mut archive = zip::ZipArchive::new(File::open(&next)?)?;
    let start = archive.by_name("GateKit Manager.exe")?.data_start() as usize;
    bytes[start] ^= 1;
    fs::write(&damaged, &bytes)?;
    let installed = digest(&root.join(MANIFEST))?;
    let failed = update(&damaged)?;
    assert!(failed["result"]["error"].is_string(), "{failed}");
    assert_eq!(digest(&root.join(MANIFEST))?, installed);
    assert_eq!(fs::read(damaged)?, bytes);
    fs::remove_file(root.join("Runtime/GateKitMedia.dll"))?;
    let repaired = update(&next)?;
    assert_eq!(repaired["result"]["changed"], 1, "{repaired}");
    assert_eq!(fs::read(profiles.join("keep"))?, b"unrelated");
    assert_eq!(bundle_info(&root, true)?["ready"], true);
    assert!(replace_manager(&root, &old, &original).is_err());
    assert_eq!(Manifest::read(&root)?.version, "2.0.0");
    tmp.check_clean()
}

#[test]
fn a_replaced_payload_is_not_moved_back_or_deleted_at_commit() -> io::Result<()> {
    let tmp = Fixture::new()?;
    let root = tmp.root();
    let archive = tmp.archive("1", b"cli", false)?;
    let user = root.join("tadpole.exe");
    let ours = tmp.0.join("held");
    let update = apply_checked(&root, Some(&archive), false, |progress| {
        if progress.phase == "Installing files" && progress.done == progress.total {
            fs::rename(&user, &ours)?;
            fs::write(&user, "1")?;
        }
        Ok(())
    });
    assert!(update.is_err());
    assert_eq!(fs::read(&user)?, b"1");
    assert_eq!(fs::read(&ours)?, b"1");
    assert!(!root.join(MANIFEST).exists());
    recover_bundle(&root, false, |_| Ok(()))?;
    assert_eq!(fs::read(&user)?, b"1");
    assert_eq!(fs::read(&ours)?, b"1");
    tmp.check_clean()
}

#[test]
fn recovery_preserves_a_payload_moved_after_the_inventory_check() -> io::Result<()> {
    let tmp = Fixture::new()?;
    let root = tmp.root();
    let archive = tmp.archive("1", b"cli", false)?;
    let stopped = std::panic::catch_unwind(|| {
        apply_checked(&root, Some(&archive), false, |progress| {
            if progress.phase == "Installing files" {
                panic!("interrupted before moving files");
            }
            Ok(())
        })
    });
    assert!(stopped.is_err());
    let tx = fs::read_dir(&root)?
        .collect::<io::Result<Vec<_>>>()?
        .into_iter()
        .find(staged)
        .unwrap()
        .path();
    let pending = tx.join("new/candlekeep.exe");
    let keep = tmp.0.join("keep");
    let recovery = recover_bundle(&root, false, |p| {
        if p.done == 0 {
            fs::rename(&pending, &keep)?;
            fs::write(&pending, b"keep this too")?;
        }
        Ok(())
    });
    assert!(recovery.is_err());
    assert_eq!(fs::read(&keep)?, b"1");
    assert_eq!(fs::read(&pending)?, b"keep this too");
    assert!(tx.join("pending.json").is_file());
    Ok(())
}

#[test]
fn update_waits_are_bound_to_the_process_lifetime() -> io::Result<()> {
    let current = UpdateOwner::current()?;
    assert!(current.active()?);
    assert!(current.wait().is_err());
    assert_eq!(current.to_string().parse::<UpdateOwner>()?, current);
    let mut reused = serde_json::to_value(current)?;
    reused["created"] = json!(reused["created"].as_u64().unwrap() - 1);
    let reused: UpdateOwner = serde_json::from_value(reused)?;
    assert!(!reused.active()?);
    reused.wait()?;
    for text in ["", "1", "0:20", "01:2", "1:0", "1:2:3"] {
        assert!(text.parse::<UpdateOwner>().is_err());
    }
    Ok(())
}

#[test]
fn startup_can_resume_after_each_move_and_cleanup_in_a_rollback() -> io::Result<()> {
    let tmp = Fixture::new()?;
    let root = tmp.root();
    publish(&root, Some(&tmp.archive("1", b"first", false)?))?;
    let two = tmp.archive("2", b"second", false)?;
    let interrupted = std::panic::catch_unwind(|| {
        apply_checked(&root, Some(&two), false, |p| {
            if p.phase == "Installing files" && p.done == p.total {
                panic!("installer stopped before publishing the receipt")
            }
            Ok(())
        })
    });
    assert!(interrupted.is_err());
    assert_eq!(Manifest::read(&root)?.version, "2");
    assert!(recover_bundle(&root, true, |_| Ok(())).is_err());
    assert_eq!(Manifest::read(&root)?.version, "2");
    let mut calls = 0;
    let mut remaining = usize::MAX;
    loop {
        let resumed = recover_bundle(&root, false, |p| {
            if p.done == 0 {
                assert!(p.total < remaining);
                remaining = p.total;
                calls += 1;
                Ok(())
            } else {
                Err(io::Error::new(
                    io::ErrorKind::Interrupted,
                    "Recovery interrupted",
                ))
            }
        });
        match resumed {
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            result => {
                assert!(result?);
                break;
            }
        }
    }
    assert!(calls > 3);
    assert_eq!(Manifest::read(&root)?.version, "1");
    assert_eq!(fs::read(root.join("gatekit.exe"))?, b"first");
    assert_eq!(bundle_info(&root, false)?["ready"], true);
    assert!(!recover_bundle(&root, false, |_| Ok(()))?);
    tmp.check_clean()
}

#[test]
fn abandoned_marker_and_reused_pid_do_not_block_publication() -> io::Result<()> {
    let tmp = Fixture::new()?;
    let root = tmp.root();
    fs::create_dir(&root)?;
    let guard = root.join(".gatekit-install.lock");
    fs::write(&guard, [])?;
    let previous = root.join(format!(".gatekit-stage-{}", std::process::id()));
    let retained = root.join(format!(".gatekit-stage-11-{:x}", std::process::id()));
    for stage in [&previous, &retained] {
        fs::create_dir(stage)?;
        fs::write(stage.join("list.tmp"), b"partial")?;
    }
    let archive = tmp.archive("1", b"first", false)?;
    let active = platform::publication_lock(&root)?;
    assert!(publish(&root, Some(&archive)).is_err());
    drop(active);
    fs::write(&guard, [])?;
    publish(&root, Some(&archive))?;
    assert_eq!(fs::read(root.join("gatekit.exe"))?, b"first");
    assert_eq!(fs::read(&guard)?, b"");
    fs::remove_file(&guard)?;
    for stage in [&previous, &retained] {
        assert_eq!(fs::read(stage.join("list.tmp"))?, b"partial");
        fs::remove_file(stage.join("list.tmp"))?;
        fs::remove_dir(stage)?;
    }
    tmp.check_clean()
}

#[test]
fn release_locks_and_journals_cannot_claim_foreign_files() -> io::Result<()> {
    let tmp = Fixture::new()?;
    let root = tmp.root();
    fs::create_dir(&root)?;
    let guard = root.join(".gatekit-install.lock");
    let archive = tmp.archive("1", b"first", false)?;
    fs::write(&guard, b"foreign")?;
    assert!(publish(&root, Some(&archive)).is_err());
    assert_eq!(fs::read(&guard)?, b"foreign");
    fs::remove_file(&guard)?;
    let outside = tmp.0.join("outside");
    fs::write(&outside, [])?;
    fs::hard_link(&outside, &guard)?;
    assert!(publish(&root, Some(&archive)).is_err());
    assert!(guard.exists() && outside.exists());
    fs::remove_file(&guard)?;
    let stage = root.join(".gatekit-stage-11-22");
    fs::create_dir(&stage)?;
    let pending = stage.join("pending.json");
    let body = serde_json::to_vec(&json!([tmp.0,[{"name":MANIFEST,"before":null,"after":null}]]))?;
    fs::write(&pending, &body)?;
    assert!(publish(&root, Some(&archive)).is_err());
    assert_eq!(fs::read(&pending)?, body);
    assert!(!root.join(MANIFEST).exists());
    fs::remove_file(&pending)?;
    fs::remove_dir(&stage)?;
    let linked = tmp.0.join("linked");
    fs::create_dir(&linked)?;
    fs::write(linked.join("pending.json"), &body)?;
    junction::create(&linked, &stage)?;
    let blocked = publish(&root, Some(&archive));
    fs::remove_dir(&stage)?;
    assert!(blocked.is_err());
    assert_eq!(fs::read(linked.join("pending.json"))?, body);
    tmp.check_clean()
}

#[test]
fn interrupted_and_cancelled_publication_restore_the_original_installation() -> io::Result<()> {
    let tmp = Fixture::new()?;
    let root = tmp.root();
    let one = tmp.archive("1", b"first", false)?;
    let two = tmp.archive("2", b"second", false)?;
    publish(&root, Some(&one))?;
    let cancelled = publish_with(&root, Some(&two), false, None, &mut |p| {
        if p.phase == "Installing files" && p.done == 1 {
            return Err(io::Error::new(io::ErrorKind::Interrupted, "cancelled"));
        }
        Ok(())
    });
    assert_eq!(cancelled.unwrap_err().kind(), io::ErrorKind::Interrupted);
    assert_eq!(fs::read(root.join("candlekeep.exe"))?, b"1");
    let failed = std::panic::catch_unwind(|| {
        publish_with(&root, Some(&two), false, None, &mut |p| {
            if p.phase == "Installing files" && p.done == 2 {
                panic!("simulated worker loss")
            }
            Ok(())
        })
    });
    assert!(failed.is_err());
    assert_eq!(fs::read(root.join("candlekeep.exe"))?, b"2");
    publish(&root, Some(&one))?;
    assert_eq!(fs::read(root.join("candlekeep.exe"))?, b"1");
    assert_eq!(fs::read(root.join("gatekit.exe"))?, b"first");
    tmp.check_clean()
}

#[test]
fn live_cleanup_removes_only_the_installers_own_files() -> io::Result<()> {
    for cancel in [false, true] {
        let tmp = Fixture::new()?;
        let root = tmp.root();
        let mut foreign = None;
        let update = apply_checked(
            &root,
            Some(&tmp.archive("1", b"first", false)?),
            false,
            |p| {
                if p.phase == "Installing files" && p.done == 1 {
                    let tx = fs::read_dir(&root)?
                        .filter_map(Result::ok)
                        .find(|entry| {
                            entry
                                .file_name()
                                .to_string_lossy()
                                .starts_with(".gatekit-stage-")
                        })
                        .unwrap()
                        .path();
                    let path = tx.join("previous/unrelated");
                    fs::write(&path, "keep")?;
                    foreign = Some((tx, path));
                    if cancel {
                        return Err(io::ErrorKind::Interrupted.into());
                    }
                }
                Ok(())
            },
        );
        let (tx, path) = foreign.expect("reached publication");
        if cancel {
            assert!(update.is_err());
        } else {
            assert!(
                update?["warning"]
                    .as_str()
                    .unwrap()
                    .contains("Temporary files remain")
            );
        }
        assert_eq!(root.join(MANIFEST).exists(), !cancel);
        assert_eq!(fs::read(&path)?, b"keep");
        fs::remove_file(path)?;
        fs::remove_dir(tx.join("previous"))?;
        fs::remove_dir(tx)?;
        tmp.check_clean()?;
    }
    Ok(())
}

#[test]
fn recovery_checks_all_files_before_moving_or_removing_any() -> io::Result<()> {
    for committed in [false, true] {
        let tmp = Fixture::new()?;
        let root = tmp.root();
        publish(&root, Some(&tmp.archive("1", b"first", false)?))?;
        let two = tmp.archive("2", b"second", false)?;
        let interrupted = std::panic::catch_unwind(|| {
            apply_checked(&root, Some(&two), false, |p| {
                if p.phase == "Installing files" && p.done == p.total {
                    panic!("worker lost at commit")
                }
                Ok(())
            })
        });
        assert!(interrupted.is_err());
        let tx = fs::read_dir(&root)?
            .filter_map(Result::ok)
            .find(|e| {
                e.file_name()
                    .to_string_lossy()
                    .starts_with(".gatekit-stage-")
            })
            .unwrap()
            .path();
        if committed {
            move_new(&tx.join("pending.json"), &tx.join("committed.json"))?;
        }
        let changed = root.join("candlekeep.exe");
        let backup = tx.join("previous/candlekeep.exe");
        let extra = tx.join("previous/foreign");
        fs::write(&extra, "keep")?;
        fs::write(&changed, "modified")?;
        assert!(publish(&root, Some(&two)).is_err());
        assert_eq!(fs::read(&changed)?, b"modified");
        assert_eq!(fs::read(&backup)?, b"1");
        assert_eq!(Manifest::read(&root)?.version, "2");
        assert_eq!(fs::read(root.join("gatekit.exe"))?, b"second");
        fs::write(&changed, "2")?;
        let writer = File::options().write(true).open(&changed)?;
        assert!(publish(&root, Some(&two)).is_err());
        assert_eq!(fs::read(&backup)?, b"1");
        drop(writer);
        assert!(recover_bundle(&root, false, |_| Ok(()))?);
        assert_eq!(
            Manifest::read(&root)?.version,
            if committed { "2" } else { "1" }
        );
        assert!(!backup.exists());
        assert_eq!(fs::read(&extra)?, b"keep");
        fs::remove_file(extra)?;
        fs::remove_dir(tx.join("previous"))?;
        fs::remove_dir(tx)?;
        tmp.check_clean()?;
    }
    Ok(())
}

#[test]
fn a_recovered_inventory_still_enforces_its_bundle_type() -> io::Result<()> {
    let tmp = Fixture::new()?;
    let root = tmp.root();
    publish(&root, Some(&tmp.archive("1", b"first", false)?))?;
    let interrupted = std::panic::catch_unwind(|| {
        apply_checked(&root, None, false, |p| {
            if p.phase == "Removing files" && p.done == p.total {
                panic!("worker lost before commit")
            }
            Ok(())
        })
    });
    assert!(interrupted.is_err() && !root.join(MANIFEST).exists());
    let failure = apply_checked(&root, None, true, |_| Ok(())).unwrap_err();
    assert_eq!(failure.to_string(), "Wrong GateKit bundle type");
    assert_eq!(Manifest::read(&root)?.version, "1");
    assert_eq!(fs::read(root.join("gatekit.exe"))?, b"first");
    tmp.check_clean()
}

#[test]
fn locked_target_rolls_back_previously_published_files() -> io::Result<()> {
    let tmp = Fixture::new()?;
    let root = tmp.root();
    let one = tmp.archive("1", b"first", false)?;
    let two = tmp.archive("2", b"second", false)?;
    publish(&root, Some(&one))?;
    // Sorted last among changed executables. Permit digest checks but block rename.
    let lock = File::options()
        .read(true)
        .share_mode(FILE_SHARE_READ)
        .open(root.join("tadpole.exe"))?;
    let failure = publish(&root, Some(&two)).unwrap_err();
    assert!(failure.to_string().contains("Cannot replace"), "{failure}");
    drop(lock);
    assert_eq!(Manifest::read(&root)?.version, "1");
    assert_eq!(fs::read(root.join("candlekeep.exe"))?, b"1");
    assert_eq!(fs::read(root.join("gatekit.exe"))?, b"first");
    tmp.check_clean()
}

// Launch a copy of the test harness as gatekit.exe. This exercises Windows' image mapping
// semantics without touching a real installation, registry, installed commands or PATH.
#[test]
fn self_update_worker() -> io::Result<()> {
    let Some(dir) = env::var_os("GATEKIT_SELF_UPDATE_FIXTURE") else {
        return Ok(());
    };
    let dir = PathBuf::from(dir);
    assert_eq!(
        fs::canonicalize(env::current_exe()?)?,
        dir.join("Local bundle Ω/gatekit.exe")
    );
    if let Ok(token) = env::var("GATEKIT_TEST_CLEANUP_STAGE") {
        crate::profiles::write_private(
            &dir.join("cleanup-owner"),
            UpdateOwner::current()?.to_string().as_bytes(),
        )?;
        return cleanup(
            &token,
            &env::var("GATEKIT_TEST_CLEANUP_HASH").unwrap(),
            &env::var("GATEKIT_TEST_CLEANUP_OWNER").unwrap(),
        );
    }
    let zip = dir.join("2.zip");
    if zip.exists() {
        let result = update(Some(zip))?;
        assert!(result.get("warning").is_none(), "{result}");
    } else {
        let result = uninstall()?;
        assert!(
            result["warning"]
                .as_str()
                .is_some_and(|s| s.contains("previous/gatekit.exe")),
            "{result}"
        );
    }
    Ok(())
}

#[test]
fn running_cli_replaces_and_removes_its_own_image() -> io::Result<()> {
    let tmp = Fixture::new()?;
    let root = tmp.root();
    let mut executable = fs::read(env::current_exe()?)?;
    let one = tmp.archive("1", &executable, false)?;
    // A harmless trailing byte changes the hash while leaving a runnable Windows image.
    executable.push(0);
    let two = tmp.archive("2", &executable, false)?;
    publish(&root, Some(&one))?;
    let exe = root.join("gatekit.exe");
    let run = || -> io::Result<()> {
        let notices = crate::launch::TestDirectory::watch(&tmp.0, false)?;
        let child = Command::new(&exe)
            .env("GATEKIT_SELF_UPDATE_FIXTURE", &tmp.0)
            .args([
                "--exact",
                "release::tests::self_update_worker",
                "--nocapture",
            ])
            .output()?;
        assert!(
            child.status.success(),
            "{}\n{}",
            String::from_utf8_lossy(&child.stdout),
            String::from_utf8_lossy(&child.stderr)
        );
        if !two.exists() {
            return Ok(());
        }
        let marker = tmp.0.join("cleanup-owner");
        notices.until(|| marker.try_exists())?;
        fs::read_to_string(marker)?.parse::<UpdateOwner>()?.wait()?;
        tmp.check_clean()
    };
    run()?;
    assert_eq!(digest(&exe)?, format!("{:x}", Sha256::digest(&executable)));
    fs::remove_file(&two)?;
    run()?;
    assert!(!exe.exists());
    let entries = fs::read_dir(&root)?.collect::<io::Result<Vec<_>>>()?;
    assert_eq!(entries.len(), 1);
    let stage = entries[0].path();
    let token = entries[0].file_name();
    let token = token
        .to_str()
        .unwrap()
        .strip_prefix(".gatekit-stage-")
        .unwrap();
    assert_eq!(
        digest(&stage.join("previous/gatekit.exe"))?,
        format!("{:x}", Sha256::digest(&executable))
    );
    assert!(stage_pid(token).is_some());
    Ok(())
}
