use crate::desktop::resources::{self, Key, View};
use clap::{Args, Subcommand};
use serde_json::{Value, json};
use std::{io, path::Path};

#[derive(Subcommand)]
pub(super) enum Command {
    /// Inspect game and mod files or scoped native keys without executing mod code.
    Catalog {
        /// Match part of a virtual path, or its exact name for a byte range.
        #[arg(long)]
        path: Option<String>,
        /// Limit to a physical kind such as stats, bank, localization or ui.
        #[arg(long)]
        kind: Option<String>,
        /// Decode supported native record keys.
        #[arg(long)]
        records: bool,
        /// Match an exact native record key across scopes.
        #[arg(long)]
        key: Option<String>,
        #[arg(long)]
        conflicts: bool,
        #[arg(long, default_value_t = 0)]
        start: usize,
        #[arg(long, default_value_t = 50)]
        limit: usize,
        /// Read from the final physical candidate at this byte offset.
        #[arg(long, requires_all = ["path","length"])]
        offset: Option<u64>,
        #[arg(long, requires = "offset")]
        length: Option<usize>,
    },
    /// Show providers, declarations, generation results and saved decisions.
    List {
        #[arg(long)]
        package: Option<String>,
    },
    /// Report the contributing operations in content order.
    Explain(Field),
    /// Select an operation from the current explanation.
    Choose {
        #[command(flatten)]
        field: Field,
        package: String,
        ordinal: u64,
        #[arg(long)]
        revision: String,
    },
    /// Revert a field to content order, including stale decisions.
    Clear {
        #[command(flatten)]
        field: Field,
        #[arg(long)]
        revision: String,
    },
}

#[derive(Args)]
pub(super) struct Field {
    schema: String,
    id: String,
    /// Repeat for nested field segments.
    #[arg(long = "field", required = true)]
    path: Vec<String>,
}

impl Field {
    fn key(&self) -> Key {
        Key {
            schema: self.schema.clone(),
            id: self.id.clone(),
        }
    }

    fn explain(&self, view: &View) -> io::Result<Value> {
        let key = self.key();
        let explanation = view.resolution.explain(&key, &self.path)?;
        Ok(
            json!({"revision":view.revision,"record":key,"path":self.path,"explanation":explanation}),
        )
    }
}

impl Command {
    pub(super) fn execute(self, root: &Path) -> io::Result<Value> {
        match self {
            Self::Catalog {
                path,
                kind,
                key,
                records,
                conflicts,
                start,
                limit,
                offset,
                length,
            } => resources::catalog::inspect(
                root,
                &resources::catalog::Query {
                    path,
                    kind,
                    key,
                    records,
                    conflicts,
                    start,
                    limit,
                    range: offset.zip(length),
                },
            ),
            Self::List { package } => {
                let view = resources::inspect(root)?;
                let include = |id: &str| package.as_deref().is_none_or(|p| p == id);
                let indexes = view
                    .indexes
                    .iter()
                    .filter(|i| include(&i.package))
                    .collect::<Vec<_>>();
                let records=view.resolution.records.iter().filter(|(_,record)| record.history.iter().any(|h| include(&h.package)))
                    .map(|(key,record)|json!({"key":key,"value":record.value,"parent":record.parent,"overrides":record.overrides}))
                    .collect::<Vec<_>>();
                Ok(
                    json!({"revision":view.revision,"indexes":indexes,"records":records,"generated":view.generated,
                    "decisions":view.choices,"stale":view.resolution.stale,
                    "direct":view.direct.iter().filter(|c| c.contributions.iter().any(|p| include(&p.provider))).collect::<Vec<_>>()}),
                )
            }
            Self::Explain(field) => field.explain(&resources::inspect(root)?),
            Self::Choose {
                field,
                package,
                ordinal,
                revision,
            } => {
                let view = resources::inspect(root)?;
                let choice =
                    view.resolution
                        .choose(&field.key(), &field.path, &package, ordinal)?;
                field.explain(&resources::decide(root, &revision, choice)?)
            }
            Self::Clear { field, revision } => {
                let view = resources::inspect(root)?;
                let key = field.key();
                let choice = view
                    .choices
                    .into_iter()
                    .find(|d| d.record == key && d.path == field.path)
                    .ok_or_else(|| io::Error::other("No decision for this field"))?;
                let next = resources::clear(root, &revision, choice)?;
                Ok(json!({"revision":next.revision,"cleared":key,"path":field.path}))
            }
        }
    }
}
