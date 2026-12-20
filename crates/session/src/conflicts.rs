//! The player inspector accepts only these commands. A selection includes
//! the session as well as a stable key for the immutable resolver inputs.
use serde::{Deserialize, Serialize};

#[cfg(feature = "conflict-labels")]
mod labels;
#[cfg(feature = "conflict-labels")]
pub use labels::Labels;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "cli", derive(clap::Subcommand))]
#[serde(tag = "op", rename_all = "lowercase", deny_unknown_fields)]
pub enum Command {
    /// List recent targets and their decision codes.
    List {
        /// One-based page of up to 64 records.
        #[cfg_attr(feature = "cli", arg(long, default_value_t = 1))]
        page: u16,
    },
    /// Read one target by ID. With no ID, show the first dispute.
    Show { id: Option<String> },
    /// Evaluate baseline, a package ID or a complete comma-separated order.
    Preview { id: String, choice: String },
    /// Save the choice for matching disputes in this profile.
    Apply { id: String, choice: String },
    /// Remove the matching profile choice.
    Reset { id: String },
}

impl Command {
    pub fn id(&self) -> Option<&str> {
        match self {
            Self::List { .. } => None,
            Self::Show { id } => id.as_deref(),
            Self::Preview { id, .. } | Self::Apply { id, .. } | Self::Reset { id } => Some(id),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn only_explicit_commands_can_change_a_target() {
        for request in [
            json!({"op":"show"}),
            json!({"op":"show", "id":"ticket"}),
            json!({"op":"list", "page":1}),
            json!({"op":"preview", "id":"ticket", "choice":"baseline"}),
            json!({"op":"apply", "id":"ticket", "choice":"example/items"}),
            json!({"op":"reset", "id":"ticket"}),
        ] {
            let command: Command = serde_json::from_value(request.clone()).unwrap();
            assert_eq!(command.id(), request["id"].as_str());
            assert_eq!(serde_json::to_value(&command).unwrap()["op"], request["op"]);
        }
        for request in [
            json!({"op":"reset"}),
            json!({"op":"apply", "id":"ticket"}),
            json!({"op":"show", "choice":"baseline"}),
            json!({"op":"apply", "choice":"example/items"}),
            json!({"op":"reset", "id":"ticket", "profile":"other"}),
        ] {
            assert!(serde_json::from_value::<Command>(request).is_err());
        }
    }
}
