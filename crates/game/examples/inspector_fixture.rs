//! Standalone endpoint for the cross-build inspector test in session/src/inspector.rs.
use gatekit_session::{
    digest,
    inspector::{Channel, Identity, Server, Wake},
};
use serde_json::json;
use std::{
    env,
    io::{self, Write},
    path::PathBuf,
    time::{Duration, Instant},
};

fn main() -> io::Result<()> {
    let state = PathBuf::from(
        env::args_os()
            .nth(1)
            .ok_or_else(|| io::Error::other("Expected an empty fixture directory"))?,
    );
    if state.read_dir()?.next().is_some() {
        return Err(io::Error::other("Nonempty fixture directory"));
    }
    let id = Identity::current(
        "standalone".into(),
        format!("{:032x}", std::process::id()),
        digest(&env::current_exe()?)?,
        "fixture".into(),
        1,
    )?;
    let wake = Wake::new()?;
    let channel = Server::open(&state, &id, &wake, Channel::Composition)?;
    writeln!(io::stdout(), "{}", json!(id))?;
    io::stdout().flush()?;
    let mut done = false;
    let deadline = Instant::now() + Duration::from_secs(20);
    while !done {
        channel.wait(&wake, Some(deadline))?;
        if Instant::now() >= deadline {
            return Err(io::Error::other("Inspector fixture timed out"));
        }
        channel.dispatch(|value| match value["op"].as_str() {
            Some("identity") => Ok(json!(id)),
            Some("stop") => {
                done = true;
                Ok(json!(true))
            }
            _ => Err("Unknown fixture command".into()),
        });
    }
    Ok(())
}
