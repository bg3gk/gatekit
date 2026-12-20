//! A duplicate key must fail even when a JSON escape changes its spelling.
//! Value::Object would silently keep the last definition.
use serde::de::{Deserialize, Deserializer, Error, MapAccess, SeqAccess, Visitor};
use std::{collections::BTreeMap, fmt};

pub(super) enum Node {
    Object(BTreeMap<String, Node>),
    Text(String),
    Params(Vec<String>),
    Version(u16),
}

impl Node {
    pub fn object(self) -> Result<BTreeMap<String, Self>, String> {
        match self {
            Self::Object(map) => Ok(map),
            _ => Err("Expected an object".into()),
        }
    }

    pub fn text(self) -> Result<String, String> {
        match self {
            Self::Text(text) => Ok(text),
            _ => Err("Expected a string".into()),
        }
    }
}

struct CatalogValue;

impl<'de> Visitor<'de> for CatalogValue {
    type Value = Node;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a message, group, export parameter list or handle version")
    }

    fn visit_map<M: MapAccess<'de>>(self, mut map: M) -> Result<Node, M::Error> {
        let mut fields = BTreeMap::new();
        while let Some(key) = map.next_key::<String>()? {
            if key.is_empty() || key.len() > 512 || key.chars().any(char::is_control) {
                return Err(Error::custom("Invalid or oversized key"));
            }
            if fields.contains_key(&key) {
                return Err(Error::custom(format!("Duplicate key {key}")));
            }
            fields.insert(key, map.next_value()?);
        }
        Ok(Node::Object(fields))
    }

    fn visit_seq<S: SeqAccess<'de>>(self, mut seq: S) -> Result<Node, S::Error> {
        let mut params = Vec::new();
        while let Some(key) = seq.next_element()? {
            if params.len() == gatekit_sdk::MAX_PARAMETERS {
                return Err(Error::custom("Too many export parameters"));
            }
            params.push(key);
        }
        Ok(Node::Params(params))
    }

    fn visit_str<E: Error>(self, s: &str) -> Result<Node, E> {
        Ok(Node::Text(s.to_owned()))
    }

    fn visit_u64<E: Error>(self, n: u64) -> Result<Node, E> {
        Ok(Node::Version(n.try_into().map_err(E::custom)?))
    }
}

impl<'de> Deserialize<'de> for Node {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        d.deserialize_any(CatalogValue)
    }
}
