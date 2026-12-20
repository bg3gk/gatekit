//! Rust grammar fixture compiled for wasm32-unknown-unknown by guest_tests.
#![no_std]
use core::fmt;
use gatekit_sdk::{Gender, formatter::Request, wasm_formatter, wasm_guest};

wasm_guest!();
wasm_formatter!("items.summary", summary);
wasm_formatter!("title", title);

fn summary(request: Request<'_>, out: &mut dyn fmt::Write) -> fmt::Result {
    assert_eq!(request.language, "ru");
    assert_eq!(request.speaker, Gender::Female);
    assert_eq!(request.listener, Gender::Neutral);
    assert!(request.get("extra").is_none());
    let count = request.integer("count")?;
    match count {
        0 => Ok(()),
        -1 => Err(fmt::Error),
        -2 => {
            out.write_str("partial")?;
            core::arch::wasm32::unreachable()
        }
        -3 => loop {
            core::hint::spin_loop();
        },
        _ => write!(out, "{} {count}", request.text("name")?),
    }
}

fn title(_: Request<'_>, out: &mut dyn fmt::Write) -> fmt::Result {
    out.write_str(if cfg!(revision) { "Два" } else { "Один" })
}

// A malformed result cannot expose bytes beyond the shared input/output area.
#[unsafe(export_name = "gatekit:invalid@1")]
pub extern "C" fn invalid(_: i32) -> i32 {
    gatekit_sdk::WASM_SCRATCH_BYTES as i32 + 1
}
