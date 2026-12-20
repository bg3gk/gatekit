//! Query current file users. A snapshot cannot identify a writer that already closed the file.
use gatekit_path_probe::FileUsers;
use std::{env, io, path::Path};

fn main() -> io::Result<()> {
    let mut args = env::args_os().skip(1).peekable();
    if args.peek().is_none() {
        return Err(io::Error::other("Supply one or more existing file paths"));
    }
    for arg in args {
        let path = Path::new(&arg);
        let users = FileUsers::register(path)?.holders()?;
        println!("{}: {} file users", path.display(), users.len());
        for user in users {
            println!("{} {}", user.pid, user.name);
        }
    }
    Ok(())
}
