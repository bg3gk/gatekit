use super::*;

fn compile(
    cells: &mut Session,
    header: &str,
    body: &str,
    preview: bool,
) -> Result<Vec<u8>, String> {
    let text = format!("{header}\n{body}");
    cells
        .compile_task(&Task::parse(&text)?.unwrap(), preview)
        .map(|compiled| compiled.wasm)
}

#[test]
fn invalid_task_body_needs_no_toolchain_or_registration() {
    let mut cells = session();
    for body in ["  ", &"x".repeat(16_384)] {
        assert!(compile(&mut cells, ":task", body, false).is_err());
        assert!(compile(&mut cells, ":task", body, true).is_err());
    }
    assert_eq!(cells.compiler.compilations, 0);
    assert!(!cells.watching());
    assert!(cells.history.is_empty());
}

#[test]
#[ignore = "requires a built gatekit-cell library and the pinned Rust wasm32 target"]
fn task_preview_compiles_once_and_the_same_guest_resumes_after_two_crossings() -> Result<(), String>
{
    use std::time::Instant;
    use wasmi::{Config, Engine, Linker, Store, StoreLimitsBuilder};
    let mut cells = session();
    let body = r#"let key = start["controlled"].clone();
let row = watch("example/ledger/written", 1, key, "value", 20).await?;
let mut sum = row["state"]["value"].as_i64().unwrap();
for _ in 0..2 {
    let v = next().await?["state"]["value"].as_i64().unwrap();
    if v > 0 { sum += v; }
}
emit(sum);"#;
    let begin = Instant::now();
    let bytes = compile(&mut cells, ":task", body, true)?;
    let cold = begin.elapsed();
    assert!(cells.history.is_empty());
    assert!(!cells.watching());
    let begin = Instant::now();
    assert_eq!(compile(&mut cells, ":task", body, false)?, bytes);
    let cached = begin.elapsed();
    assert_eq!((cells.compiler.compilations, cells.compiler.hits), (1, 1));
    let begin = Instant::now();
    let edited = compile(
        &mut cells,
        ":replace 1 1",
        &body.replace("sum += v", "sum += 2 * v"),
        false,
    )?;
    println!(
        "task {} bytes, cold {cold:?}, cached {cached:?}, edit {:?}",
        bytes.len(),
        begin.elapsed()
    );
    assert_ne!(edited, bytes);
    let body = "let before = 8;\nlet after = before + unknown_value;\nemit(after);";
    let error = compile(&mut cells, ":replace 1 2", body, false).unwrap_err();
    assert!(error.contains("cell.rs:3:22:"), "{error}");
    assert!(error.contains("unknown_value"), "{error}");
    assert!(!error.contains("warning"), "{error}");
    assert_eq!(error.lines().count(), 1, "{error}");
    assert_eq!(
        cells.history.back().unwrap()["source"],
        format!(":replace 1 2\n{body}")
    );
    assert_eq!(cells.history.back().unwrap()["ok"], false);
    let key = json!({"uuid":vec![0;16],"instance":"9007199254740993"});
    for (code, expected) in [(bytes, "46"), (edited, "85")] {
        let mut config = Config::default();
        config.consume_fuel(true);
        let engine = Engine::new(&config);
        let module = Module::new(&engine, code.as_slice()).unwrap();
        assert!(module.imports().next().is_none());
        let limits = StoreLimitsBuilder::new()
            .instances(1)
            .memories(1)
            .tables(1)
            .table_elements(4096)
            .memory_size(4 << 20)
            .trap_on_grow_failure(true)
            .build();
        let mut store = Store::new(&engine, limits);
        store.limiter(|limits| limits);
        store.set_fuel(1_000_000).unwrap();
        let vm = Linker::new(&engine)
            .instantiate_and_start(&mut store, &module)
            .unwrap();
        let memory = vm.get_memory(&store, "memory").unwrap();
        let buffer = vm
            .get_typed_func::<(), i32>(&store, "gatekit_buffer")
            .unwrap();
        let poll = vm
            .get_typed_func::<i32, i32>(&store, "gatekit_task")
            .unwrap();
        let mut resume = |row: Value| -> Value {
            store.set_fuel(1_000_000).unwrap();
            let offset = buffer.call(&mut store, ()).unwrap() as usize;
            let input = serde_json::to_vec(&row).unwrap();
            memory.write(&mut store, offset, &input).unwrap();
            let n = poll.call(&mut store, input.len() as i32).unwrap() as usize;
            assert!(n <= 64 << 10);
            let mut result = vec![0; n];
            memory.read(&store, offset, &mut result).unwrap();
            println!(
                "{} fuel {} memory {}",
                row["event"],
                1_000_000 - store.get_fuel().unwrap(),
                memory.data_size(&store)
            );
            serde_json::from_slice(&result).unwrap()
        };
        assert_eq!(
            resume(json!({"event":"Start","controlled":key})),
            json!({"wait":"watch","args":["example/ledger/written",1,key,"value",20],"output":""})
        );
        for (event, value, wait, output) in [
            ("Snapshot", 7, "next", ""),
            ("Entered", 25, "next", ""),
            ("Left", 14, "done", expected),
        ] {
            let row = json!({"event":event,"state":{"value":value,"revision":"7"},"subscription":{"target":key,"world":"1","generation":1,"token":"8","field":"value","minimum":20,"name":"example/ledger/written"}});
            assert_eq!(resume(row), json!({"wait":wait,"output":output}));
        }
    }
    Ok(())
}

fn session() -> Session {
    let exe = env::current_exe().unwrap();
    Session::new(exe.parent().unwrap()).unwrap()
}

#[test]
fn inspection_and_generation_fences_need_no_rust_toolchain() {
    let exe = env::current_exe().unwrap();
    let mut cells = Session::with_library(exe.parent().unwrap(), Path::new("missing")).unwrap();
    let obs = json!({"id":u64::MAX});
    cells.advance(9).unwrap();
    cells.advance(9).unwrap();
    assert!(cells.advance(8).is_err());
    assert_eq!(cells.eval("generation", &obs).unwrap(), 9);
    assert_eq!(cells.eval("obs", &obs).unwrap(), obs);
    assert_eq!(cells.eval(":handlers", &obs).unwrap(), json!([]));
    assert_eq!(cells.eval(":vars", &obs).unwrap(), json!({}));
    assert!(cells.eval(":on bad let x = 1;", &obs).is_err());
    assert!(cells.eval(":on ..! 123", &obs).is_err());
    assert!(cells.eval("let generation = 0;", &obs).is_err());
    assert!(cells.eval("let __packet = 0;", &obs).is_err());
    assert_eq!(cells.event("key", 9, 1, &obs).unwrap(), None);
    assert!(cells.event("key", 8, 1, &obs).is_err());
    assert!(cells.eval("obs", &json!("x".repeat(262144))).is_err());
    assert!(cells.eval(&"x".repeat(16385), &obs).is_err());
    assert_eq!(cells.eval(":stats", &obs).unwrap()["compilations"], 0);
}

#[test]
#[ignore = "requires a built gatekit-cell library and the pinned Rust wasm32 target"]
fn failed_candidates_and_handlers_keep_the_last_committed_values() -> Result<(), String> {
    let mut cells = session();
    let obs = json!({"level":9,"id":u64::MAX});
    let next = json!({"level":12,"id":0});
    cells.advance(1)?;
    cells.eval("let mut count: i64 = 0;", &obs)?;
    let script = "fn twice(n:i64)->i64{2*n}\nlet delta=3;\ncount+=delta;\ntwice(count)";
    assert_eq!(cells.preview(script, &obs)?, 6);
    assert_eq!(cells.preview("count", &obs)?, 0);
    assert!(cells.preview(":reset", &obs).is_err());
    assert_eq!(cells.history.len(), 1);
    assert!(cells.scope.functions.is_empty());
    assert_eq!(cells.scope.variables.len(), 1);
    cells.eval("let before = { count += 1; obs };", &obs)?;
    cells.eval(
        "fn level(item: &Value) -> i64 { item[\"level\"].as_i64().unwrap() }",
        &obs,
    )?;
    cells.eval(
        ":on draw { count += 1; (count, level(&obs) - level(&before), sequence) }",
        &obs,
    )?;
    cells.eval("let later = i64::MIN;", &next)?;
    assert_eq!(cells.eval("count", &next)?, 1);
    assert_eq!(cells.eval("before", &next)?, obs);
    assert!(
        cells
            .eval(":on draw { let n: u64 = false; n }", &next)
            .is_err()
    );
    assert!(cells.eval(":on draw (", &next).is_err());
    assert!(cells.event("draw", 2, 1, &next).is_err());
    assert_eq!(cells.event("draw", 1, 1, &next)?, Some(json!([2, 3, 1])));
    assert!(cells.event("draw", 1, 1, &next).is_err());
    assert_eq!(cells.eval("later", &next)?, i64::MIN);
    assert!(
        cells
            .eval("fn level(_: &Value) -> bool { true }", &next)
            .is_err()
    );
    assert_eq!(cells.event("draw", 1, 2, &next)?, Some(json!([3, 3, 2])));
    cells.eval(
        "fn level(item: &Value) -> i64 { item[\"level\"].as_i64().unwrap() * 2 }",
        &next,
    )?;
    assert_eq!(cells.event("draw", 1, 3, &next)?, Some(json!([4, 6, 3])));
    cells.eval(
        ":on draw { count += 9; if count > 0 {panic!(\"fault\")} count }",
        &next,
    )?;
    assert!(cells.event("draw", 1, 4, &next).is_err());
    assert_eq!(cells.event("draw", 1, 5, &next)?, None);
    assert_eq!(cells.eval("count", &next)?, 4);
    assert!(
        cells
            .eval(
                "let failure = { count += 7; if count > 0 { panic!() } count };",
                &next
            )
            .is_err()
    );
    assert!(
        cells
            .eval("let too_large = \"x\".repeat(540_000);", &next)
            .is_err()
    );
    assert_eq!(cells.eval("count", &next)?, 4);
    assert_eq!(cells.eval(":vars", &obs)?.as_object().unwrap().len(), 3);
    cells.eval(":on draw count + 3", &next)?;
    assert_eq!(cells.eval(":off draw", &next)?, true);
    assert_eq!(cells.event("draw", 1, 5, &next)?, None);
    cells.eval(":on draw count + 3", &next)?;
    assert!(cells.event("draw", 1, 4, &next).is_err());
    cells.eval(":on change count + 3", &next)?;
    assert!(cells.event("change", 1, 4, &next).is_err());
    cells.advance(2)?;
    assert!(cells.event("draw", 1, 6, &next).is_err());
    assert_eq!(cells.event("draw", 2, 1, &next)?, None);
    let query = "(generation, count, later, before[\"id\"].as_u64(), level(&before))";
    let expected = json!([2, 4, i64::MIN, u64::MAX, 18]);
    assert_eq!(cells.eval(query, &next)?, expected);
    let compiled = cells.compiler.compilations;
    assert_eq!(cells.eval(query, &next)?, expected);
    assert_eq!(cells.compiler.compilations, compiled);
    cells.eval(":reset", &next)?;
    assert_eq!(cells.eval(":vars", &next)?, json!({}));
    assert!(cells.eval("level(&obs)", &next).is_err());
    cells.eval("fn code() -> i64 { 1 }", &obs)?;
    cells.eval("let value = code();", &obs)?;
    assert!(cells.eval("fn code() -> u64 { 1 }", &obs).is_err());
    assert_eq!(cells.eval("value + code()", &obs)?, 2);
    cells.eval(":reset", &next)?;
    cells.eval("fn code() -> u64 { 1 }", &obs)?;
    assert_eq!(cells.eval("code() + 1u64", &obs)?, 2);
    Ok(())
}

#[test]
#[ignore = "compile and run 64 independent declarations with the pinned Rust wasm32 target"]
fn full_scope_round_trips_every_submission() -> Result<(), String> {
    use std::time::Instant;
    let mut cells = session();
    let start = Instant::now();
    let mut elapsed = Vec::new();
    let mut engines = Vec::new();
    for i in 0..64 {
        let submit = Instant::now();
        cells.eval(
            &format!("let item{i} = obs[\"id\"].as_u64().unwrap();"),
            &json!({"id":u64::MAX-i}),
        )?;
        elapsed.push(submit.elapsed().as_micros());
        engines.push(cells.compiler.newest().engine().weak());
    }
    let total = start.elapsed();
    assert!(engines[..56].iter().all(|e| e.upgrade().is_none()));
    assert!(engines[56..].iter().all(|e| e.upgrade().is_some()));
    let cold_us = elapsed.remove(0);
    elapsed.sort_unstable();
    assert_eq!(cells.eval("item0", &Value::Null)?, u64::MAX);
    assert!(cells.eval("let excess = 64;", &Value::Null).is_err());
    let query = "(item0, item39, item63, obs)";
    let expected = json!([u64::MAX, u64::MAX - 39, u64::MAX - 63, 7]);
    assert_eq!(cells.eval(query, &json!(7))?, expected);
    cells.eval(&format!(":on draw {query}"), &Value::Null)?;
    let compiled = cells.compiler.compilations;
    let mut timings = Vec::new();
    for seq in 1..=64 {
        let start = Instant::now();
        assert_eq!(cells.eval("item0", &Value::Null)?, u64::MAX);
        let direct = start.elapsed();
        let start = Instant::now();
        assert_eq!(cells.eval(query, &json!(7))?, expected);
        let cached = start.elapsed();
        let start = Instant::now();
        assert_eq!(cells.event("draw", 0, seq, &json!(7))?.unwrap(), expected);
        timings.push([direct, cached, start.elapsed()]);
    }
    assert_eq!(cells.compiler.compilations, compiled);
    for (i, label) in ["direct", "cached", "handler"].into_iter().enumerate() {
        timings.sort_unstable_by_key(|row| row[i]);
        println!(
            "{label} p50 {:?} p95 {:?} p99 {:?}",
            timings[31][i], timings[60][i], timings[63][i]
        );
    }
    let vars = cells.eval(":vars", &Value::Null)?;
    for i in 0..64 {
        assert_eq!(vars[format!("item{i}")], u64::MAX - i);
    }
    assert_eq!(
        cells
            .eval(":history", &Value::Null)?
            .as_array()
            .unwrap()
            .len(),
        64
    );
    println!(
        "64 cells {total:?}, cold {cold_us} us, warm p50 {} p95 {} p99 {} us, {}",
        elapsed[31],
        elapsed[59],
        elapsed[62],
        cells.eval(":stats", &Value::Null)?
    );
    Ok(())
}
