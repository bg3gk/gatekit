use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Eq, PartialEq, Hash, Serialize, Deserialize)]
pub struct Location {
    pub image_sha256: String,
    pub rva: u32,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct Image {
    pub sha256: String,
    pub name: String,
    pub product: String,
    pub build: String,
    pub variant: String,
    pub image_size: u32,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct Symbol {
    pub id: String,
    pub name: Option<String>,
    pub kind: String,
    pub revision: i64,
    pub aliases: Vec<String>,
    pub notes: Vec<Note>,
    pub bindings: Vec<Binding>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct Note {
    pub revision: i64,
    pub author: String,
    pub text: String,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct Binding {
    pub location: Location,
    pub length: Option<u32>,
    pub method: String,
    pub evidence: String,
    pub observations: Vec<BindingEvidence>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct BindingEvidence {
    pub revision: i64,
    pub author: String,
    pub text: String,
    pub length: Option<u32>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct Change {
    pub revision: i64,
    pub kind: String,
    pub symbol_id: Option<String>,
    pub author: String,
}
