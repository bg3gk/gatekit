use super::*;
use serde_json::json;
use std::{env, fs, path::Path, process::Command};

fn key(id: &str) -> Key {
    Key {
        schema: "example/owner/item".into(),
        id: id.into(),
    }
}
fn create(id: &str, value: i32) -> Operation {
    Operation {
        record: key(id),
        native: None,
        ordinal: 0,
        path: vec![],
        original: None,
        action: Action::Create {
            value: json!({"level":value}),
        },
    }
}
fn indexes() -> Vec<Index> {
    let owner: Index = toml::from_str(&format!(
        r#"
package="example/owner"
build="{}"
[[schemas]]
id="example/owner/item"
directory="Items"
[[schemas.fields]]
path=["level"]
kind="integer"
required=true
"#,
        "a".repeat(64)
    ))
    .unwrap();
    let patch = Index {
        package: "example/patch".into(),
        build: "b".repeat(64),
        requires: BTreeMap::from([(
            owner.schemas[0].id.clone(),
            owner.schemas[0].digest().unwrap(),
        )]),
        operations: vec![Operation {
            action: Action::Set { value: json!(42) },
            path: vec!["level".into()],
            ..create("parent", 0)
        }],
        ..Default::default()
    };
    vec![owner, patch]
}
fn fixture(
    root: &Path,
    reads: &[(&str, i32)],
    output: &str,
    fault: Option<&str>,
) -> io::Result<Generator> {
    let input = reads
        .iter()
        .map(|(id, n)| (key(id), json!({"level":n})))
        .collect::<Vec<_>>();
    let result = vec![create(output, 3)];
    let wasm = compile(root, &cbor::encode(&input)?, &cbor::encode(&result)?, fault)?;
    Ok(Generator {
        id: output.into(),
        owner: "example/owner".into(),
        reads: input.into_iter().map(|(key, _)| key).collect(),
        writes: vec![key(output)],
        wasm,
    })
}

fn compile(root: &Path, input: &[u8], output: &[u8], fault: Option<&str>) -> io::Result<Vec<u8>> {
    fs::write(root.join("input"), input)?;
    fs::write(root.join("output"), output)?;
    let mut rustc = Command::new(env::var_os("RUSTC").unwrap_or_else(|| "rustc".into()));
    rustc
        .arg(Path::new(env!("CARGO_MANIFEST_DIR")).join("src/prepare/fixture.rs"))
        .args([
            "--edition=2024",
            "-Dwarnings",
            "--target=wasm32-unknown-unknown",
            "--crate-type=cdylib",
            "-O",
            "-Cpanic=abort",
            "-Cstrip=symbols",
            "-o",
        ])
        .arg(root.join("guest.wasm"))
        .env("EXPECTED", root.join("input"))
        .env("OUTPUT", root.join("output"))
        .env_remove("FAULT");
    if let Some(fault) = fault {
        rustc.env("FAULT", fault);
        if matches!(fault, "optional" | "ordinary") {
            rustc.args(["--cfg", fault]);
        }
    }
    let built = rustc.output()?;
    if !built.status.success() {
        return Err(io::Error::other(
            String::from_utf8_lossy(&built.stderr).into_owned(),
        ));
    }
    fs::read(root.join("guest.wasm"))
}

#[test]
fn input_limit_applies_to_final_values_in_declared_order() -> io::Result<()> {
    let mut indexes = indexes();
    indexes.truncate(1);
    indexes[0].schemas[0].fields[0].kind = gatekit_packages::resources::Kind::Text;
    let define = |id, ordinal, parent: Option<&str>, value| Operation {
        ordinal,
        action: Action::Define {
            using: parent.map(str::to_owned),
            value,
        },
        ..create(id, 0)
    };
    indexes[0].operations = vec![
        define("base", 0, None, json!({"level": "x".repeat(SCRATCH)})),
        define("small", 1, Some("base"), json!({"level": "ж"})),
        define("empty", 2, Some("small"), json!({"level": ""})),
        define("large", 3, Some("base"), json!({})),
    ];
    let reads = [key("empty"), key("small")];
    let expected = cbor::encode(&[
        (key("empty"), json!({"level":""})),
        (key("small"), json!({"level":"ж"})),
    ])?;
    let prepare = |reads: &[Key], limit| {
        resolve_inputs(
            &indexes,
            &[],
            reads,
            &dependencies(&parents(&indexes), reads),
            limit,
        )
    };
    assert_eq!(prepare(&reads, expected.len())?, expected);
    for error in [
        prepare(&reads, expected.len() - 1),
        prepare(&[key("large")], SCRATCH),
        prepare(&[], 0),
    ] {
        assert!(error.unwrap_err().to_string().contains("input budget"));
    }
    assert_eq!(prepare(&[], 1)?, vec![0x80]);
    Ok(())
}

#[test]
fn exhausted_budgets_fail_before_compiling_the_next_guest() {
    for (input, mut fuel, output, reason) in [
        (0, GRAPH_FUEL, 0, "output budget"),
        (0, 0, SCRATCH, "fuel"),
        (SCRATCH + 1, GRAPH_FUEL, SCRATCH, "input budget"),
    ] {
        let error = guest::run(b"invalid", &vec![0; input], &mut fuel, output).unwrap_err();
        assert!(error.to_string().contains(reason), "{error}");
    }
}

#[test]
fn static_identity_and_rejected_module() {
    let mut indexes = indexes();
    indexes[0].operations.push(create("parent", 1));
    let plan = Plan {
        indexes: &indexes,
        generators: &[],
        choices: &[],
        target: "build",
    };
    let group = plan.execute().unwrap();
    assert!(
        group
            .verify(&Plan {
                target: "other",
                ..plan
            })
            .is_err()
    );
    let malformed = Generator {
        id: "malformed".into(),
        owner: "example/owner".into(),
        reads: vec![],
        writes: vec![key("child")],
        wasm: vec![0; 100],
    };
    assert!(
        Plan {
            generators: &[malformed],
            ..plan
        }
        .inspect()
        .is_err()
    );
}

#[test]
fn publication_recovery() -> io::Result<()> {
    publication::exercise(&Plan {
        indexes: &[],
        generators: &[],
        choices: &[],
        target: "test",
    })
}

fn generated_spell(root: &Path) -> io::Result<()> {
    use gatekit_packages::stats::{Catalog, OWNER, SPELL, key, schema};
    const PATH: &str = "Public/Example/Stats/Generated/Data/Spell.txt";
    const SOURCE: &str = "new entry \"Light\"\ntype \"SpellData\"\ndata \"TargetRadius\" \"9\"\n";
    let mut catalog = Catalog::default();
    catalog.add(OWNER, PATH, SOURCE.as_bytes().to_vec())?;
    let owner = Index {
        package: OWNER.into(),
        ..Default::default()
    };
    let patch = Index {
        package: "example/patch".into(),
        requires: BTreeMap::from([(SPELL.into(), schema().digest()?)]),
        ..Default::default()
    };
    let (indexes, projection) = catalog.compile(vec![owner, patch])?;
    let output = Operation {
        record: key("Light"),
        ordinal: 0,
        native: None,
        original: None,
        path: vec!["TargetRadius".into()],
        action: Action::Set { value: "18".into() },
    };
    let generator = Generator {
        owner: "example/patch".into(),
        id: "radius".into(),
        reads: vec![],
        writes: vec![output.record.clone()],
        wasm: compile(
            root,
            &cbor::encode(&Vec::<Key>::new())?,
            &cbor::encode(&[output])?,
            None,
        )?,
    };
    let plan = Plan {
        indexes: &indexes,
        choices: &[],
        target: "build",
        generators: &[generator],
    };
    let built = plan.execute()?.materialize(&plan)?;
    let native = projection.finish(built, &[])?;
    assert_eq!(native.files[PATH], SOURCE.replace('9', "18").as_bytes());
    assert_eq!(
        native.resolution.records[&key("Light")]
            .value
            .as_ref()
            .unwrap()["TargetRadius"],
        "18"
    );
    Ok(())
}

/// Repeat one legal Set at independent positions. A single large stage
/// must not consume the allowance reserved for the entire graph.
fn graph_limits(root: &Path) -> io::Result<()> {
    let mut inputs = indexes();
    inputs.truncate(1);
    let owner = &mut inputs[0];
    owner.schemas[0].fields[0].kind = gatekit_packages::resources::Kind::Text;
    let source = |n| json!({"level":"a".repeat(n)});
    let input = |n| cbor::encode(&[(key("input"), source(n))]);
    let output = |n| {
        cbor::encode(&[Operation {
            path: vec!["level".into()],
            action: Action::Set {
                value: "b".repeat(n).into(),
            },
            ..create("output", 0)
        }])
    };
    // Use the same CBOR string length header on both sides of the calculation.
    let size = |encoded: Vec<u8>| SCRATCH + 1024 - encoded.len();
    let count = size(input(1024)?);
    let in_bytes = input(count)?;
    let out_bytes = output(size(output(1024)?))?;
    assert_eq!((in_bytes.len(), out_bytes.len()), (SCRATCH, SCRATCH));
    owner.operations = vec![
        Operation {
            action: Action::Create {
                value: source(count),
            },
            ..create("input", 0)
        },
        Operation {
            action: Action::Create { value: source(0) },
            ordinal: 1,
            ..create("output", 0)
        },
    ];
    let graph = |input: Option<&[u8]>, bytes: &[u8], fault, stages| -> io::Result<Vec<Generator>> {
        let empty = cbor::encode(&Vec::<Key>::new())?;
        let wasm = compile(root, input.unwrap_or(&empty), bytes, fault)?;
        Ok((0..stages)
            .map(|i| Generator {
                id: format!("step-{i}"),
                owner: "example/owner".into(),
                reads: input.map(|_| vec![key("input")]).unwrap_or_default(),
                writes: vec![key("output")],
                wasm: wasm.clone(),
            })
            .collect())
    };
    let stages = GRAPH_IO / SCRATCH;
    let mut large = graph(Some(&in_bytes), &out_bytes, None, stages + 1)?;
    let plan = Plan {
        indexes: &inputs,
        choices: &[],
        target: "fixture",
        generators: &[],
    };
    let full = Plan {
        generators: &large[..stages],
        ..plan
    };
    let group = full.execute()?;
    assert_eq!(group.files.len(), stages);
    group.verify(&full)?;
    let fail = |generators: &[Generator], reason: &str| {
        let Err(error) = (Plan { generators, ..plan }).execute() else {
            panic!("Prepare accepted a graph beyond the {reason} limit");
        };
        assert!(error.to_string().contains(reason), "{reason}: {error}");
    };
    fail(&large, "input budget");
    let last = graph(None, &out_bytes, None, 1)?.pop().unwrap();
    // Even an empty read list has a one-byte CBOR header. Leave room
    // for the last invocation so it fails specifically on output.
    large[0].wasm = last.wasm.clone();
    large[0].reads.clear();
    large[stages].wasm = last.wasm;
    large[stages].reads.clear();
    fail(&large, "output budget");
    let small = output(1)?;
    let mut many = graph(None, &small, None, MAX_GUESTS + 1)?;
    Plan {
        generators: &many[..MAX_GUESTS],
        ..plan
    }
    .execute()?;
    fail(&many, "graph size");
    many.pop();
    let work = graph(None, &small, Some("compute"), MAX_GUESTS)?;
    // One instance fits inside a guest's allowance. The whole graph does not.
    Plan {
        generators: &work[..1],
        ..plan
    }
    .execute()?;
    fail(&work, "fuel");
    let code = gatekit_packages::resources::prepare::CODE;
    let exact = GRAPH_CODE / code;
    many.truncate(exact + 1);
    for guest in &mut many {
        // A custom section with an empty name fills the remaining code budget.
        let n = code - guest.wasm.len() - 4;
        guest.wasm.extend([
            0,
            (n as u8) | 128,
            ((n >> 7) as u8) | 128,
            (n >> 14) as u8,
            0,
        ]);
        guest.wasm.resize(code, 0);
    }
    Plan {
        generators: &many[..exact],
        ..plan
    }
    .inspect()?;
    fail(&many, "graph code");
    many[0].wasm.push(0);
    fail(&many, "guest exceeds code");
    Ok(())
}

fn packaged_generator(root: &Path, wasm: &[u8]) -> io::Result<()> {
    use crate::resources::package_inputs;
    let folder = root.join("Example_Owner");
    fs::create_dir(&folder)?;
    let guest = folder.join("guest.wasm");
    let manifest = folder.join("manifest.toml");
    fs::write(&guest, wasm)?;
    fs::write(
        &manifest,
        r#"
id = "example/owner"
title = "Prepare fixture"
description = "One generated item"
author = "GateKit"
version = "1.0.0"
api = 2
side = "client"
[generators.parent]
wasm = "guest.wasm"
reads = []
writes = [{schema = "example/owner/item", id = "parent"}]
"#,
    )?;
    let archive = root.join("Example_Owner.gkm");
    let packed = gatekit_session::packages::pack(&folder, &archive)?;
    let loose = crate::packages::verify(&folder)?;
    for package in [loose, packed] {
        let file = if package.root.is_file() {
            &archive
        } else {
            &guest
        };
        let active = std::slice::from_ref(&package);
        let mut pins = Vec::new();
        let (indexes, generators) = package_inputs(active, Some(&mut pins))?;
        assert_eq!(indexes[0].build, package.sha256);
        assert_eq!(generators[0].wasm, wasm);
        assert_eq!(generators[0].writes, [key("parent")]);
        assert_eq!(pins.len(), 1);
        assert!(fs::OpenOptions::new().write(true).open(file).is_err());
        assert_eq!(package_inputs(active, None)?.1[0].wasm, wasm);
        drop(pins);
        fs::write(file, b"changed")?;
        assert!(package_inputs(active, None).is_err());
    }
    fs::remove_file(archive)?;
    fs::remove_file(guest)?;
    fs::remove_file(manifest)?;
    fs::remove_dir(folder)
}

#[test]
#[ignore = "compiles a Rust guest with wasm32-unknown-unknown"]
fn rust_graph() -> io::Result<()> {
    let root = env::current_exe()?.with_file_name(format!("prepare-{}", std::process::id()));
    fs::create_dir(&root)?;
    generated_spell(&root)?;
    graph_limits(&root)?;
    let indexes = indexes();
    let child = fixture(&root, &[("parent", 42)], "child", None)?;
    let parent = fixture(&root, &[], "parent", None)?;
    packaged_generator(&root, &parent.wasm)?;
    let generators = [child.clone(), parent.clone()];
    let plan = Plan {
        indexes: &indexes,
        generators: &generators,
        choices: &[],
        target: "build",
    };
    let started = std::time::Instant::now();
    let group = plan.execute()?;
    eprintln!(
        "code {:?}, output {:?}, two-stage Prepare {:?}",
        generators.iter().map(|g| g.wasm.len()).collect::<Vec<_>>(),
        group.files.values().map(Vec::len).collect::<Vec<_>>(),
        started.elapsed()
    );
    assert_eq!(plan.execute()?, group);
    let resolved = group.verify(&plan)?;
    publication::exercise(&plan)?;
    assert_eq!(
        resolved.records[&key("parent")].value,
        Some(json!({"level":42}))
    );
    assert_eq!(
        resolved.records[&key("child")].value,
        Some(json!({"level":3}))
    );
    let mut altered = group.clone();
    altered.files.remove(&parent.file());
    assert!(altered.verify(&plan).is_err());
    altered
        .files
        .insert(parent.file(), cbor::encode(&vec![create("child", 3)])?);
    assert!(altered.verify(&plan).is_err());
    altered
        .files
        .insert(parent.file(), cbor::encode(&vec![create("parent", 4)])?);
    assert_ne!(altered.digest(), group.digest());
    let mut changed = indexes.clone();
    changed[1].operations[0].action = Action::Set { value: json!(41) };
    let changed_plan = Plan {
        indexes: &changed,
        ..plan
    };
    assert_ne!(changed_plan.inspect()?, group.key);
    assert!(changed_plan.execute().is_err());
    assert!(group.verify(&changed_plan).is_err());
    let cycle = [
        Generator {
            reads: vec![key("child")],
            ..parent.clone()
        },
        child.clone(),
    ];
    assert!(
        Plan {
            generators: &cycle,
            ..plan
        }
        .inspect()
        .unwrap_err()
        .to_string()
        .contains("Cyclic")
    );
    let missing = [Generator {
        reads: vec![key("missing")],
        ..parent.clone()
    }];
    assert!(
        Plan {
            generators: &missing,
            ..plan
        }
        .inspect()
        .unwrap_err()
        .to_string()
        .contains("Missing")
    );
    let forbidden = [fixture(&root, &[], "parent", Some("import"))?];
    assert!(
        Plan {
            generators: &forbidden,
            ..plan
        }
        .inspect()
        .unwrap_err()
        .to_string()
        .contains("imports")
    );
    // An ordinary SDK callback is a valid Wasm guest but never a generator.
    for variant in ["optional", "ordinary"] {
        let other = fixture(&root, &[], "parent", Some(variant))?;
        gatekit_packages::wasm(&other.wasm)?;
        assert!(guest::inspect(&other.wasm).is_err());
    }
    for fault in ["loop", "grow", "oversize"] {
        let broken = [
            fixture(&root, &[("parent", 42)], "child", Some(fault))?,
            parent.clone(),
        ];
        let failed = Plan {
            generators: &broken,
            ..plan
        };
        assert!(failed.inspect().is_ok());
        assert!(failed.execute().is_err());
    }
    // Isolate the ABI boundary from CBOR parsing and record validation.
    let mut large = vec![42; SCRATCH];
    let expected = vec![19; SCRATCH];
    let code = compile(&root, &large, &expected, None)?;
    guest::inspect(&code)?;
    let mut fuel = GRAPH_FUEL;
    assert_eq!(guest::run(&code, &large, &mut fuel, SCRATCH)?, expected);
    let over = guest::run(&code, &large, &mut fuel, SCRATCH - 1).unwrap_err();
    assert!(over.to_string().contains("output budget"));
    assert!(guest::run(&code, &large, &mut 1, SCRATCH).is_err());
    large.push(0);
    assert!(guest::run(&code, &large, &mut fuel, SCRATCH).is_err());
    for file in ["input", "output", "guest.wasm"] {
        fs::remove_file(root.join(file))?;
    }
    fs::remove_dir(root)
}
