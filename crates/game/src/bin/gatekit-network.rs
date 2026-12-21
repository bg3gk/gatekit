//! Windows service entry point. SCM starts one dedicated process.
fn main() -> std::io::Result<()> {
    let mut args = std::env::args_os().skip(1);
    match (args.next(), args.next()) {
        (None, None) => gatekit_game::firewall::dispatch(),
        (Some(action), None) => match action.to_str() {
            Some(verb @ ("install" | "repair" | "remove")) => {
                gatekit_game::firewall::maintain(verb)
            }
            _ => Err(std::io::ErrorKind::InvalidInput.into()),
        },
        _ => Err(std::io::ErrorKind::InvalidInput.into()),
    }
}
