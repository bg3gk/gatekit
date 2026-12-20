//! The public service consumes copied requests. Measure a real guest at that
//! boundary without loading a game or accessing live state.
use super::{Path, batch, expected_batch, io, packages};
use crate::player::wasm;
use serde_json::json;
use sha2::{Digest, Sha256};
use std::hint::black_box;

#[path = "timing.rs"]
mod timing;

#[test]
#[ignore = "release timing fixture with the compiled GATEKIT_WASM_PACKAGE"]
fn transform_cost() -> io::Result<()> {
    use timing::measure;
    let root = std::env::var_os("GATEKIT_WASM_PACKAGE").expect("Set GATEKIT_WASM_PACKAGE");
    let pkg = packages::verify(Path::new(&root))?;
    assert_eq!(pkg.manifest.id, "example/transform");
    let mut pinned = packages::pin(&pkg)?;
    let bytes = pinned.wasm(&pkg.manifest)?;
    let requirements = &pkg.manifest.contracts;
    let [handler] = requirements.imports.as_slice() else {
        panic!("Expected the transform handler")
    };
    let op = handler.contract();
    let mut incompatible = op.clone();
    incompatible.generation += 1;
    let prepare = || wasm::Guest::load(&bytes, requirements).unwrap();
    let batch = batch(32);
    let mut guest = prepare();
    let output = guest.apply(&op, &batch, 32 * size_of::<u64>())?.unwrap();
    assert_eq!(output, expected_batch(32));
    assert!(
        guest
            .apply(&incompatible, &batch, 32 * size_of::<u64>())?
            .is_none()
    );
    let activation = measure(64, || drop(black_box(prepare())));
    let replace = measure(64, || guest = prepare());
    let idle = measure(1024, || {
        black_box(
            guest
                .apply(&incompatible, black_box(&batch), 32 * size_of::<u64>())
                .unwrap(),
        );
    });
    let single = measure(1024, || {
        black_box(
            guest
                .apply(&op, black_box(&batch[8..12]), size_of::<u64>())
                .unwrap()
                .unwrap(),
        );
    });
    let grouped = measure(1024, || {
        black_box(
            guest
                .apply(&op, black_box(&batch), 32 * size_of::<u64>())
                .unwrap()
                .unwrap(),
        );
    });
    let separate = measure(1024, || {
        for item in black_box(batch.as_chunks::<4>().0) {
            black_box(guest.apply(&op, item, size_of::<u64>()).unwrap().unwrap());
        }
    });
    let result = json!({
        "wasm_sha256":format!("{:x}", Sha256::digest(&bytes)),
        "package":pkg.sha256,"module_bytes":bytes.len(),
        "activate_and_drop":activation,"replace":replace,"no_handler_32":idle,
        "one":single,"batch_32":grouped,"separate_32":separate
    });
    println!("transform_ns={result}");
    Ok(())
}
