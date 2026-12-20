//! Checkout-only trace commands. Keep the shipping CLI independent of lab tooling.
use std::{env, io};

fn main() -> io::Result<()> {
    let args: Vec<_> = env::args_os().skip(1).collect();
    match args.split_first() {
        Some((cmd, _)) if cmd == "inspect" => gatekit_game::diagnostics(),
        Some((cmd, tail)) if cmd == "research" => gatekit_game::internal(tail),
        Some((cmd, _)) if cmd == "private-desktop-trace-worker" => gatekit_game::internal(&args),
        _ => Err(io::Error::other("Choose inspect or research")),
    }
}
