//! Import-free Rust cells and asynchronous Console tasks.
pub mod task;
use serde::{Serialize, de::DeserializeOwned};
pub use serde_json::{Value, json};
use std::any::type_name;

const CAPACITY: usize = 1 << 20;

thread_local! {
    static DATA: std::cell::RefCell<Vec<u8>> = const { std::cell::RefCell::new(Vec::new()) };
}

pub fn buffer() -> *mut u8 {
    DATA.with_borrow_mut(|data| {
        data.resize(CAPACITY, 0);
        data.as_mut_ptr()
    })
}

pub fn execute(len: usize, run: impl FnOnce(Value) -> Value) -> usize {
    DATA.with_borrow_mut(|data| transfer(data, len, run).unwrap())
}

fn transfer(data: &mut [u8], len: usize, run: impl FnOnce(Value) -> Value) -> Option<usize> {
    let packet = run(serde_json::from_slice(data.get(..len)?).ok()?);
    let mut output = std::io::Cursor::new(data);
    serde_json::to_writer(&mut output, &packet).ok()?;
    Some(output.position() as usize)
}

/// The witness is type-checked but never called. Reject a type change even
/// when JSON would accept the same representation for both Rust types.
pub fn restore<T: DeserializeOwned>(mut saved: Value, _: impl FnOnce() -> T) -> T {
    assert_eq!(saved["type"], type_name::<T>());
    serde_json::from_value(saved["value"].take()).unwrap()
}

pub fn save<T: Serialize + DeserializeOwned>(state: &mut Value, name: &str, value: &T) {
    let data = serde_json::to_value(value).unwrap();
    // Validate rehydration before handing a new snapshot to the host.
    serde_json::from_value::<T>(data.clone()).unwrap();
    state[name] = json!({"type": type_name::<T>(), "value": data});
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn restoration_never_calls_the_initializer() {
        let mut state = json!({});
        save(&mut state, "n", &u64::MAX);
        let n = restore(state["n"].take(), || -> u64 {
            panic!("initializer replayed")
        });
        assert_eq!(n, u64::MAX);
    }

    #[test]
    #[should_panic]
    fn schema_changes_require_an_explicit_reset() {
        let mut state = json!({});
        save(&mut state, "n", &1_u64);
        let _: i64 = restore(state["n"].take(), || 0);
    }
}
