//! Read one recorded observation without opening a live process.
use gatekit_candlekeep::{Result, Store};
use gatekit_host::research::{Command, parse_command};
use std::{env, io, path::Path};

fn main() -> Result<()> {
    let args: Vec<_> = env::args().skip(1).collect();
    let [db, subject, key, action] = args.as_slice() else {
        return Err("Expected CATALOG SUBJECT RECEIPT observation".into());
    };
    if parse_command(action)? != Command::Observation {
        return Err("Expected observation".into());
    }
    let catalog = Store::open_read_only(Path::new(db))?;
    let receipt = catalog.receipt(subject, key)?;
    serde_json::to_writer(io::stdout().lock(), &receipt)?;
    println!();
    Ok(())
}
