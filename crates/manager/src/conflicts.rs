use super::*;
use gatekit_game::inspector::connect;
use gatekit_session::{
    conflicts::{Command, Labels},
    inspector::Channel,
};

pub(super) fn execute(root: &Path, locale: &str, command: Command) -> io::Result<Value> {
    let labels = Labels::new(locale)?;
    let path = root
        .to_str()
        .ok_or_else(|| io::Error::other("Invalid profile path"))?;
    let profile_id = catalog::read(root)?.id;
    let mut client = connect(path, Channel::Composition)?;
    if client.identity.profile != player::inspector_profile_id(root)? {
        return Err(io::Error::other("Conflict inspector profile changed"));
    }
    let mut data = client
        .request(&serde_json::to_value(&command)?)
        .map_err(|e| {
            if e.to_string() == "selection_changed" {
                io::Error::other(format!(
                    "{} [selection_changed]",
                    labels.text("selection_changed")
                ))
            } else {
                e
            }
        })?;
    data["identity"] = json!(client.identity);
    data["profile_id"] = json!(profile_id);
    if !matches!(command, Command::List { .. }) {
        data["lines"] = json!(labels.lines(&data));
        data["labels"] = json!(
            data["alternatives"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .map(|v| labels.alternative(v))
                .collect::<Vec<_>>()
        );
    }
    Ok(data)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn profile_commands_use_exact_selector_and_explicit_choice() {
        for tail in [
            vec!["list"],
            vec!["show"],
            vec!["show", "id"],
            vec!["preview", "id", "baseline"],
            vec!["apply", "id", "example/dialogue-bow"],
            vec!["reset", "id"],
        ] {
            let command = ["conflicts", "--locale", "ru"]
                .into_iter()
                .chain(tail)
                .chain(["-p", "Profile"]);
            validate(command.map(String::from).collect()).unwrap();
        }
        for tail in [vec!["apply", "id"], vec!["reset"], vec!["eval", "id"]] {
            let command = ["conflicts"].into_iter().chain(tail);
            assert!(validate(command.map(String::from).collect()).is_err());
        }
    }
}
