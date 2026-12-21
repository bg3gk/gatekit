//! Reconcile all five frames and their save-time declarations as one review.
use super::*;
use crate::{
    frame_files::lock_frame,
    review::{MODULES, frame::FRAME, modules::LOCATION},
};
use gatekit_candlekeep::{
    Image, Store,
    research::{Fact, Finding, Observation, Operation, Origin, Receipt, Status, Target},
};
use sha2::{Digest, Sha256};
use std::{fs, path::Path};

const STAMP: u128 = 1_800_000_000_000_000_000;
const SESSION: &str = "gatekit-run-1800000000000000000-5";
const METHOD: &str = "Visual review of a private PID-scoped window readback";

fn sha(data: impl AsRef<[u8]>) -> String {
    format!("{:x}", Sha256::digest(data))
}

fn event(subject: &str, fact: Fact) -> Finding {
    Finding {
        subject: subject.into(),
        author: "fixture".into(),
        provenance: None,
        fact,
    }
}

fn target(build: &str) -> Target {
    Target {
        renderer: "dx11".into(),
        executable: build.into(),
        module: build.into(),
        package: false,
    }
}

fn sample(subject: &str, obs: Observation, previous: Option<String>) -> [Finding; 2] {
    let key = obs.key.clone();
    let operation = if subject == ACTION {
        Operation::Action
    } else {
        Operation::Read
    };
    [
        event(subject, Fact::Observation(Box::new(obs))),
        event(
            subject,
            Fact::Review {
                observation: key,
                operation,
                status: Status::Verified,
                expected: previous,
                reason: "verified sample".into(),
                source_revision: None,
            },
        ),
    ]
}

fn session(root: &Path, build: &str) -> Result<()> {
    let dir = root.join("Sessions");
    fs::create_dir(&dir)?;
    fs::write(root.join("workspace.id"), "workspace")?;
    fs::write(root.join("shared-install.txt"), "installation")?;
    let start = format!(
        "schema=gatekit.session\nsession={SESSION}\nlauncher_pid=5\nlauncher_creation_filetime=134444735999999999\nstarted_unix_ns={STAMP}\nrenderer=dx11\nexecutable_sha256={build}\nworkspace_sha256={}\ninstallation_sha256={}\nimage_identity=sample\n",
        sha("workspace"),
        sha("installation")
    );
    let game = format!("{start}game_pid=7\nprocess_creation_filetime=134444736000000001\n");
    let exit = format!("{game}ended_unix_ns={}\n", STAMP + 200);
    for (suffix, text) in [("start", start), ("game", game), ("exit", exit)] {
        fs::write(
            dir.join(format!("{SESSION}.{suffix}")),
            format!("{text}record_complete=true\n"),
        )?;
    }
    Ok(())
}

#[test]
fn withdrawal_of_one_module_read_invalidates_an_ordered_campaign() -> Result<()> {
    let root =
        std::env::current_exe()?.with_file_name(format!("campaign-review-{}", std::process::id()));
    fs::create_dir(&root)?;
    let root = root.canonicalize()?;
    let folder = root.join("GateKit");
    let shots = folder.join("screenshots");
    fs::create_dir(&folder)?;
    fs::create_dir(&shots)?;
    let path = folder.join("research.sqlite");
    let build = sha("image");
    session(&root, &build)?;
    let mut writer = Store::open(&path).unwrap();
    writer
        .put_image(&Image {
            sha256: build.clone(),
            name: "fixture.exe".into(),
            product: "fixture".into(),
            build: "fixture".into(),
            variant: "dx11".into(),
            image_size: 1024,
        })
        .unwrap();
    let mut records = Vec::new();
    for (subject, scope) in [
        (FRAME, "Individual window captures"),
        (MODULES, "saved modules"),
        (ACTION, SCOPE),
    ] {
        records.push(event(
            subject,
            Fact::Subject {
                kind: "field".into(),
                name: subject.into(),
                scope: scope.into(),
                symbols: Vec::new(),
            },
        ));
    }
    let mut keys = Vec::new();
    let mut previous = None;
    let mut files = Vec::new();
    for (i, &label) in FRAMES.iter().enumerate() {
        let time = STAMP + 101 + i as u128;
        let name = format!("window-readback-dx11-7-{time}-1.bmp");
        let digest = sha(label);
        let key = format!("frame-v1-{SESSION}-{time}-1-{digest}");
        let receipt = format!(
            "{METHOD}\nSession {SESSION}\nRenderer dx11\nPID 7\nImage {build}\nCapture {digest}\nObserved {label}"
        );
        fs::write(shots.join(&name), label)?;
        files.push(shots.join(&name));
        keys.push(key.clone());
        let pair = sample(
            FRAME,
            Observation {
                key: key.clone(),
                origin: Origin::Observation,
                source: name.clone(),
                source_key: name,
                source_sha256: digest,
                method: METHOD.into(),
                scope: SESSION.into(),
                summary: label.into(),
                target: Some(target(&build)),
                trace: Some(key.clone()),
                receipt: Some(Receipt {
                    key,
                    body: Some(receipt),
                    body_sha256: None,
                }),
            },
            previous,
        );
        previous = Some(pair[1].digest().unwrap());
        records.extend(pair);
    }
    let mut body = format!(
        "{SCOPE}\nActor template {TEMPLATE}\nSession {SESSION}\nRenderer dx11\nImage {build}\nPolicy PAK {PAK}\nTooltip {}\nCast {}\nReviewer fixture\n",
        keys[0], keys[1]
    );
    for i in 2..5 {
        body.push_str(&format!("Observed {} {}\n", keys[i], FRAMES[i]));
    }
    let hashes = std::array::from_fn::<_, 5, _>(|i| sha([i as u8]));
    let archives = hashes.each_ref().map(String::as_str);
    let rows = "8b264254-c193-47d5-ae34-c92cb18817e1\t1\tExample\tExample\n";
    previous = None;
    for archive in archives {
        let key = format!("save-modules-v1-dx11-{build}-{archive}");
        let receipt =
            format!("Trace {key}\nLSV SHA-256 {archive}\nImage SHA-256 {build}\n{HEADER}{rows}");
        body.push_str(&format!("Module receipt {key}\n"));
        let pair = sample(
            MODULES,
            Observation {
                key: key.clone(),
                origin: Origin::Observation,
                source: "metadata".into(),
                source_key: LOCATION.into(),
                source_sha256: archive.into(),
                method: "decode".into(),
                scope: "fixture".into(),
                summary: rows.into(),
                target: Some(target(&build)),
                trace: Some(key.clone()),
                receipt: Some(Receipt {
                    key,
                    body: Some(receipt),
                    body_sha256: None,
                }),
            },
            previous,
        );
        previous = Some(pair[1].digest().unwrap());
        records.extend(pair);
    }
    for (phase, archive) in [
        "baseline",
        "scout",
        "independent-clear",
        "independent-writer",
        "release",
    ]
    .into_iter()
    .zip(archives)
    {
        body.push_str(&format!("{phase}: archive {archive}, decoded\n"));
    }
    let key = format!("campaign-marker-v1-{}", sha(&body));
    records.extend(sample(
        ACTION,
        Observation {
            key: key.clone(),
            origin: Origin::Observation,
            source: keys[1].clone(),
            source_key: "Shout_GateKitPolicyScout".into(),
            source_sha256: sha(&body),
            method: "review".into(),
            scope: SCOPE.into(),
            summary: body.clone(),
            target: Some(Target {
                module: PAK.into(),
                package: true,
                ..target(&build)
            }),
            trace: Some(key.clone()),
            receipt: Some(Receipt {
                key: key.clone(),
                body: Some(body),
                body_sha256: None,
            }),
        },
        None,
    ));
    writer.record_findings(&records).unwrap();
    let db = Reviews::open(&root)?;
    let frames = keys
        .iter()
        .map(|k| db.reviewed_frame(k))
        .collect::<Result<Vec<_>>>()?;
    let samples: [&Frame; 5] = frames.iter().collect::<Vec<_>>().try_into().unwrap();
    for f in samples {
        lock_frame(&root, f)?;
    }
    let report = db.reviewed_campaign_release(samples, archives)?.unwrap();
    assert_eq!(report.key, key);
    let mut mixed = archives;
    mixed.swap(1, 2);
    assert!(db.reviewed_campaign_release(samples, mixed)?.is_none());
    assert!(
        db.reviewed_action(ACTION, "vulkan", &build, "campaign-marker-v1", SCOPE)?
            .is_none()
    );
    fs::write(&files[4], "changed")?;
    assert!(lock_frame(&root, samples[4]).is_err());
    writer
        .record_findings(&[event(
            MODULES,
            Fact::Review {
                observation: format!("save-modules-v1-dx11-{build}-{}", archives[4]),
                operation: Operation::Read,
                status: Status::Stale,
                expected: previous,
                reason: "incorrect save".into(),
                source_revision: None,
            },
        )])
        .unwrap();
    assert!(db.reviewed_campaign_release(samples, archives).is_err());
    drop(db);
    let reopened = Reviews::open(&root)?;
    assert!(
        reopened
            .reviewed_campaign_release(samples, archives)
            .is_err()
    );
    assert!(writer.receipt(ACTION, &key).is_ok());
    drop(reopened);
    drop(writer);
    for file in files {
        fs::remove_file(file)?;
    }
    fs::remove_file(path)?;
    fs::remove_dir(shots)?;
    fs::remove_dir(folder)?;
    for suffix in ["start", "game", "exit"] {
        fs::remove_file(root.join(format!("Sessions/{SESSION}.{suffix}")))?;
    }
    fs::remove_dir(root.join("Sessions"))?;
    fs::remove_file(root.join("workspace.id"))?;
    fs::remove_file(root.join("shared-install.txt"))?;
    fs::remove_dir(root)?;
    Ok(())
}
