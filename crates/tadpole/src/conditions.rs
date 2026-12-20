//! Bounded, compiled breakpoint predicates. Reads occur while the debugger holds its stop.
use crate::{Result, error, memory::Process, scalar::Kind};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
#[derive(Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Source {
    Watched {
        #[serde(default)]
        offset: i64,
    },
    Absolute {
        #[serde(deserialize_with = "crate::numbers::u64_value")]
        address: u64,
    },
    Register {
        register: String,
        #[serde(default)]
        offset: i64,
    },
    Pointer {
        source: Box<Source>,
        #[serde(default)]
        offset: i64,
    },
}
#[derive(Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Relation {
    Equal,
    NotEqual,
    Greater,
    Less,
    GreaterEqual,
    LessEqual,
}
fn u64_kind() -> Kind {
    Kind::U64
}
fn full_mask() -> u64 {
    u64::MAX
}
#[derive(Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Condition {
    Register {
        register: String,
        #[serde(default = "u64_kind")]
        r#type: Kind,
        relation: Relation,
        value: String,
        #[serde(default = "full_mask", deserialize_with = "crate::numbers::u64_value")]
        mask: u64,
    },
    Scalar {
        source: Source,
        r#type: Kind,
        relation: Relation,
        value: String,
    },
    Memory {
        source: Source,
        pattern: String,
    },
    All {
        items: Vec<Condition>,
    },
    Any {
        items: Vec<Condition>,
    },
    Not {
        item: Box<Condition>,
    },
}
enum Address {
    Watched(i64),
    Absolute(u64),
    Register(String, i64),
    Pointer(Box<Address>, i64),
}
enum Node {
    Register(String, Kind, Relation, Vec<u8>, u64),
    Scalar(Address, Kind, Relation, Vec<u8>),
    Memory(Address, Vec<(u8, u8)>),
    All(Vec<Node>),
    Any(Vec<Node>),
    Not(Box<Node>),
}
pub struct Program {
    root: Node,
    pub requires_watched: bool,
}
fn register(name: &str) -> Result<String> {
    let name = name.to_ascii_lowercase();
    if ![
        "rax", "rbx", "rcx", "rdx", "rsi", "rdi", "rbp", "rsp", "rip", "r8", "r9", "r10", "r11",
        "r12", "r13", "r14", "r15", "rflags",
    ]
    .contains(&name.as_str())
    {
        return Err(error(
            "condition register must be a captured full AMD64 integer register (use type:u32 for low bits)",
        ));
    }
    Ok(name)
}
fn budget(nodes: &mut usize, depth: usize) -> Result<()> {
    *nodes += 1;
    if *nodes > 128 || depth > 16 {
        return Err(error("condition exceeds 128 nodes or depth 16"));
    }
    Ok(())
}
fn address(
    source: &Source,
    nodes: &mut usize,
    depth: usize,
    watched: &mut bool,
) -> Result<Address> {
    budget(nodes, depth)?;
    Ok(match source {
        Source::Watched { offset } => {
            *watched = true;
            Address::Watched(*offset)
        }
        Source::Absolute { address } => Address::Absolute(*address),
        Source::Register {
            register: name,
            offset,
        } => Address::Register(register(name)?, *offset),
        Source::Pointer { source, offset } => Address::Pointer(
            Box::new(address(source, nodes, depth + 1, watched)?),
            *offset,
        ),
    })
}
fn compile(
    condition: &Condition,
    nodes: &mut usize,
    depth: usize,
    watched: &mut bool,
) -> Result<Node> {
    budget(nodes, depth)?;
    Ok(match condition {
        Condition::Register {
            register: name,
            r#type,
            relation,
            value,
            mask,
        } => Node::Register(
            register(name)?,
            *r#type,
            *relation,
            r#type.encode(value)?,
            *mask,
        ),
        Condition::Scalar {
            source,
            r#type,
            relation,
            value,
        } => Node::Scalar(
            address(source, nodes, depth + 1, watched)?,
            *r#type,
            *relation,
            r#type.encode(value)?,
        ),
        Condition::Memory { source, pattern } => {
            let pattern = crate::analysis::pattern(pattern)?;
            if pattern.len() > 4096 {
                return Err(error("condition memory pattern exceeds 4096 bytes"));
            }
            Node::Memory(address(source, nodes, depth + 1, watched)?, pattern)
        }
        Condition::All { items } | Condition::Any { items } => {
            if items.is_empty() || items.len() > 32 {
                return Err(error("all/any require 1..32 items"));
            }
            let values = items
                .iter()
                .map(|item| compile(item, nodes, depth + 1, watched))
                .collect::<Result<Vec<_>>>()?;
            if matches!(condition, Condition::All { .. }) {
                Node::All(values)
            } else {
                Node::Any(values)
            }
        }
        Condition::Not { item } => Node::Not(Box::new(compile(item, nodes, depth + 1, watched)?)),
    })
}
impl Condition {
    pub fn compile(&self) -> Result<Program> {
        let mut watched = false;
        let root = compile(self, &mut 0, 0, &mut watched)?;
        Ok(Program {
            root,
            requires_watched: watched,
        })
    }
}
fn compare(kind: Kind, relation: Relation, expected: &[u8], actual: &[u8]) -> Result<bool> {
    match relation {
        Relation::Equal => kind.compare(expected, actual, "equal"),
        Relation::NotEqual => kind.compare(expected, actual, "not_equal"),
        Relation::Greater => kind.compare(expected, actual, "increased"),
        Relation::Less => kind.compare(expected, actual, "decreased"),
        Relation::GreaterEqual => Ok(kind.compare(expected, actual, "equal")?
            || kind.compare(expected, actual, "increased")?),
        Relation::LessEqual => Ok(kind.compare(expected, actual, "equal")?
            || kind.compare(expected, actual, "decreased")?),
    }
}
fn resolve(
    source: &Address,
    p: &Process,
    registers: &BTreeMap<String, u64>,
    watched: Option<u64>,
) -> Result<u64> {
    let (base, offset) = match source {
        Address::Watched(offset) => (
            watched.ok_or_else(|| error("watched condition used without a data-watch trigger"))?,
            *offset,
        ),
        Address::Absolute(value) => (*value, 0),
        Address::Register(name, offset) => (
            *registers
                .get(name)
                .ok_or_else(|| error("condition register unavailable"))?,
            *offset,
        ),
        Address::Pointer(source, offset) => (
            u64::from_le_bytes(
                p.read(resolve(source, p, registers, watched)?, 8)?
                    .try_into()
                    .unwrap(),
            ),
            *offset,
        ),
    };
    base.checked_add_signed(offset)
        .ok_or_else(|| error("condition address overflow"))
}
fn evaluate(
    node: &Node,
    p: &Process,
    registers: &BTreeMap<String, u64>,
    watched: Option<u64>,
) -> Result<bool> {
    match node {
        Node::Register(name, kind, relation, expected, mask) => {
            let actual = (registers
                .get(name)
                .ok_or_else(|| error("condition register unavailable"))?
                & mask)
                .to_le_bytes();
            let mut constant = [0; 8];
            constant[..expected.len()].copy_from_slice(expected);
            let expected = (u64::from_le_bytes(constant) & mask).to_le_bytes();
            compare(
                *kind,
                *relation,
                &expected[..kind.width()],
                &actual[..kind.width()],
            )
        }
        Node::Scalar(source, kind, relation, expected) => compare(
            *kind,
            *relation,
            expected,
            &p.read(resolve(source, p, registers, watched)?, kind.width())?,
        ),
        Node::Memory(source, pattern) => Ok(p
            .read(resolve(source, p, registers, watched)?, pattern.len())?
            .iter()
            .zip(pattern)
            .all(|(byte, (value, mask))| byte & mask == *value)),
        Node::All(items) => {
            for item in items {
                if !evaluate(item, p, registers, watched)? {
                    return Ok(false);
                }
            }
            Ok(true)
        }
        Node::Any(items) => {
            for item in items {
                if evaluate(item, p, registers, watched)? {
                    return Ok(true);
                }
            }
            Ok(false)
        }
        Node::Not(item) => Ok(!evaluate(item, p, registers, watched)?),
    }
}
impl Program {
    pub fn matches(
        &self,
        p: &Process,
        registers: &BTreeMap<String, u64>,
        watched: Option<u64>,
    ) -> Result<bool> {
        evaluate(&self.root, p, registers, watched)
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn masked_register_typed_memory_and_pointer_conditions() {
        let value = Box::new(-7i32);
        let address = &*value as *const i32 as u64;
        let pointer = Box::new(address);
        let p = Process::open(std::process::id(), false).unwrap();
        let registers = BTreeMap::from([
            ("rax".into(), 0x1234),
            ("rcx".into(), &*pointer as *const u64 as u64),
        ]);
        let condition:Condition=serde_json::from_value(serde_json::json!({"kind":"all","items":[{"kind":"register","register":"RAX","type":"u16","relation":"equal","value":"52","mask":255},{"kind":"scalar","source":{"kind":"watched"},"type":"i32","relation":"less","value":"0"},{"kind":"memory","source":{"kind":"pointer","source":{"kind":"register","register":"rcx"}},"pattern":"f9 ff ?? ff"}]})).unwrap();
        let program = condition.compile().unwrap();
        assert!(program.requires_watched);
        assert!(program.matches(&p, &registers, Some(address)).unwrap());
        assert!(program.matches(&p, &registers, None).is_err());
        assert!(
            Condition::Register {
                register: "xmm0".into(),
                r#type: Kind::U64,
                relation: Relation::Equal,
                value: "0".into(),
                mask: u64::MAX
            }
            .compile()
            .is_err()
        );
        assert!(Condition::All { items: vec![] }.compile().is_err());
    }
}
