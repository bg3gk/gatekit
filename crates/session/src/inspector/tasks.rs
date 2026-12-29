//! Developer task transfer. Only a complete candidate can reach Host.
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::io;

pub const MAX_WASM: usize = 1024 * 1024;
const CHUNK: usize = 30 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Key {
    #[serde(with = "decimal")]
    pub id: u64,
    #[serde(with = "decimal")]
    pub generation: u64,
}

mod decimal {
    use serde::{Deserialize, Deserializer, Serializer};

    pub fn serialize<S: Serializer>(value: &u64, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(value)
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(deserializer: D) -> Result<u64, D::Error> {
        parse(&String::deserialize(deserializer)?).map_err(serde::de::Error::custom)
    }

    pub fn parse(s: &str) -> Result<u64, &'static str> {
        s.parse::<u64>()
            .ok()
            .filter(|n| *n != 0 && n.to_string() == s)
            .ok_or("Expected a nonzero decimal task ID and generation")
    }
}

impl Key {
    pub fn parse(args: &str) -> Result<Self, String> {
        let mut words = args.split_whitespace();
        let (Some(id), Some(generation), None) = (words.next(), words.next(), words.next()) else {
            return Err("Expected ID GENERATION from tasks".into());
        };
        Ok(Self {
            id: decimal::parse(id)?,
            generation: decimal::parse(generation)?,
        })
    }
}

/// The owner of one synchronous registration, bound to the upload from
/// the first chunk. A participant never acquires its provider's identity.
#[derive(Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Script {
    Provider(String),
    Transform(String),
}

impl Script {
    pub fn field(&self) -> &'static str {
        match self {
            Self::Provider(_) => "provider",
            Self::Transform(_) => "transform",
        }
    }

    pub fn owner(&self) -> &str {
        match self {
            Self::Provider(id) | Self::Transform(id) => id,
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum Command {
    Start {
        wasm: Vec<u8>,
        replace: Option<Key>,
    },
    Publish {
        wasm: Vec<u8>,
        replace: Option<Key>,
        script: Script,
    },
    List,
    Cancel(Key),
}

impl Command {
    pub fn console(source: &str) -> Option<Result<Self, String>> {
        let line = source.trim();
        let (command, args) = line.split_once(char::is_whitespace).unwrap_or((line, ""));
        Some(match command {
            "tasks" if args.is_empty() => Ok(Self::List),
            "tasks" => Err("Expected tasks without arguments".into()),
            "cancel-task" => Key::parse(args).map(Self::Cancel),
            _ => return None,
        })
    }
}

#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "camelCase", deny_unknown_fields)]
enum Request {
    TaskStart {
        epoch: u64,
        size: usize,
        replace: Option<Key>,
        provider: Option<String>,
        transform: Option<String>,
    },
    TaskChunk {
        offset: usize,
        data: String,
    },
    TaskActivate {},
    Tasks {},
    CancelTask(Key),
}

/// Check the original JSON bytes before duplicate fields are lost.
pub fn validate_control(bytes: &[u8]) -> serde_json::Result<()> {
    match serde_json::from_slice(bytes)? {
        Request::Tasks {} | Request::CancelTask(_) => Ok(()),
        _ => Err(serde::de::Error::custom("Expected tasks or cancelTask")),
    }
}

struct Candidate {
    owner: u64,
    epoch: u64,
    size: usize,
    replace: Option<Key>,
    script: Option<Script>,
    wasm: Vec<u8>,
}

/// Staging belongs to a single developer lease and world. A new upload
/// discards an interrupted transfer without touching a running task.
#[derive(Default)]
pub struct Upload(Option<Candidate>);

impl Upload {
    pub fn receive(
        &mut self,
        owner: u64,
        epoch: u64,
        request: Value,
    ) -> Result<Option<Command>, String> {
        let request = serde_json::from_value(request).map_err(|e| {
            // A malformed start must not leave a previous candidate activatable.
            self.0 = None;
            e.to_string()
        })?;
        match request {
            Request::Tasks {} => return Ok(Some(Command::List)),
            Request::CancelTask(key) => return Ok(Some(Command::Cancel(key))),
            Request::TaskStart {
                epoch: expected,
                size,
                replace,
                provider,
                transform,
            } => {
                self.0 = None;
                if expected != epoch {
                    return Err("World changed during task compilation".into());
                }
                if !(1..=MAX_WASM).contains(&size) {
                    return Err("Expected a nonempty task module up to 1 MiB".into());
                }
                let script = match (provider, transform) {
                    (Some(id), None) => Some(Script::Provider(id)),
                    (None, Some(id)) => Some(Script::Transform(id)),
                    (None, None) => None,
                    _ => return Err("Expected only one script owner".into()),
                };
                // Host checks the full ID and ownership against the active graph.
                if script
                    .as_ref()
                    .is_some_and(|s| !(1..=128).contains(&s.owner().len()))
                {
                    return Err("Invalid script owner length".into());
                }
                self.0 = Some(Candidate {
                    owner,
                    epoch,
                    size,
                    replace,
                    script,
                    wasm: Vec::with_capacity(size),
                });
                return Ok(None);
            }
            _ => {}
        }
        let mut candidate = self.0.take().ok_or("No pending task module")?;
        if candidate.owner != owner || candidate.epoch != epoch {
            return Err("Tools lease or world changed during task transfer".into());
        }
        let received = candidate.wasm.len();
        match request {
            Request::TaskChunk { offset, data } => {
                let bytes = (candidate.size - received).min(CHUNK);
                if offset != received
                    || bytes == 0
                    || data.len() != 2 * bytes
                    || !data.bytes().all(|b| b.is_ascii_hexdigit())
                {
                    return Err("Invalid task module chunk".into());
                }
                for i in (0..data.len()).step_by(2) {
                    candidate
                        .wasm
                        .push(u8::from_str_radix(&data[i..i + 2], 16).map_err(|e| e.to_string())?);
                }
                self.0 = Some(candidate);
                Ok(None)
            }
            Request::TaskActivate {} if received == candidate.size => {
                let Candidate {
                    wasm,
                    replace,
                    script,
                    ..
                } = candidate;
                Ok(Some(match script {
                    Some(script) => Command::Publish {
                        wasm,
                        replace,
                        script,
                    },
                    None => Command::Start { wasm, replace },
                }))
            }
            _ => Err("Incomplete task module".into()),
        }
    }
}

/// Use the existing synchronous inspector slot from Tools. No paths or
/// pointers cross the boundary. Never retry a lost activation receipt.
pub fn activate(
    epoch: u64,
    wasm: &[u8],
    replace: Option<Key>,
    script: Option<&Script>,
    mut send: impl FnMut(&Value) -> io::Result<Value>,
) -> io::Result<Value> {
    if !(1..=MAX_WASM).contains(&wasm.len()) {
        return Err(io::Error::other(
            "Expected a nonempty task module up to 1 MiB",
        ));
    }
    let mut stage = |request: Value| -> io::Result<()> {
        if send(&request)? != true {
            return Err(io::Error::other("Task transfer was not acknowledged"));
        }
        Ok(())
    };
    let mut start = json!({"op":"taskStart","epoch":epoch,"size":wasm.len(),"replace":replace});
    if let Some(script) = script {
        start[script.field()] = json!(script.owner());
    }
    stage(start)?;
    for (index, part) in wasm.chunks(CHUNK).enumerate() {
        const HEX: &[u8] = b"0123456789abcdef";
        let mut data = String::with_capacity(2 * part.len());
        for &b in part {
            data.push(HEX[(b >> 4) as usize] as char);
            data.push(HEX[(b & 15) as usize] as char);
        }
        stage(json!({"op":"taskChunk","offset":index*CHUNK,"data":data}))?;
    }
    send(&json!({"op":"taskActivate"}))
}

#[cfg(test)]
mod tests {
    use super::*;

    const KEY: Key = Key {
        id: u64::MAX,
        generation: 9007199254740993,
    };

    #[test]
    fn console_and_json_use_the_same_exact_key() {
        let cancel = "cancel-task 18446744073709551615 9007199254740993";
        let mut upload = Upload::default();
        let mut request = json!(KEY);
        request["op"] = "cancelTask".into();
        validate_control(&serde_json::to_vec(&request).unwrap()).unwrap();
        assert_eq!(
            upload.receive(1, 1, request).unwrap(),
            Some(Command::Cancel(KEY))
        );
        assert_eq!(Command::console(cancel), Some(Ok(Command::Cancel(KEY))));
        assert_eq!(Command::console("tasks"), Some(Ok(Command::List)));
        assert_eq!(Command::console("inapi.help"), None);
        for line in [
            "tasks 1",
            "cancel-task",
            "cancel-task 3 0",
            "cancel-task +3 4",
            "cancel-task 01 1",
            "cancel-task 1 2 3",
        ] {
            assert!(Command::console(line).unwrap().is_err(), "{line}");
        }
        for line in [
            r#"{"op":"cancelTask","id":"1","id":"2","generation":"2"}"#,
            r#"{"op":"cancelTask","id":1,"generation":"2"}"#,
            r#"{"op":"cancelTask","id":"1","generation":"01"}"#,
            r#"{"op":"cancelTask","id":"1","generation":"2","extra":0}"#,
            r#"{"op":"tasks","id":"1"}"#,
            r#"{"op":"taskActivate"}"#,
        ] {
            assert!(validate_control(line.as_bytes()).is_err(), "{line}");
        }
    }

    #[test]
    fn full_size_candidate_crosses_bounded_slots_and_activates_once() {
        let wasm = (0..MAX_WASM).map(|i| i as u8).collect::<Vec<_>>();
        let mut upload = Upload::default();
        let mut count = 0;
        let result = activate(u64::MAX, &wasm, Some(KEY), None, |request| {
            let bytes = serde_json::to_vec(request)?;
            assert!(bytes.len() <= super::super::LIMIT);
            count += 1;
            match upload
                .receive(1, u64::MAX, serde_json::from_slice(&bytes)?)
                .unwrap()
            {
                Some(Command::Start {
                    wasm: candidate,
                    replace,
                }) => {
                    assert_eq!(candidate, wasm);
                    assert_eq!(replace, Some(KEY));
                    Ok(json!({"accepted":true}))
                }
                None => Ok(json!(true)),
                _ => panic!("unexpected command"),
            }
        })
        .unwrap();
        assert_eq!(count, MAX_WASM.div_ceil(CHUNK) + 2);
        assert_eq!(result, json!({"accepted":true}));
        assert!(
            upload
                .receive(1, u64::MAX, json!({"op":"taskActivate"}))
                .is_err()
        );
    }

    #[test]
    fn provider_identity_is_part_of_the_staged_artifact() {
        let mut upload = Upload::default();
        let start =
            json!({"op":"taskStart","epoch":4,"size":1,"provider":"guild/points","replace":KEY});
        let chunk = json!({"op":"taskChunk","offset":0,"data":"a5"});
        let finish = json!({"op":"taskActivate"});
        for invalid in [json!(""), json!("a".repeat(129)), json!(1)] {
            upload.receive(1, 4, start.clone()).unwrap();
            upload.receive(1, 4, chunk.clone()).unwrap();
            let mut bad = start.clone();
            bad["provider"] = invalid;
            assert!(upload.receive(1, 4, bad).is_err());
            assert!(upload.receive(1, 4, finish.clone()).is_err());
        }
        for (lease, epoch) in [(2, 4), (1, 5)] {
            upload.receive(1, 4, start.clone()).unwrap();
            upload.receive(1, 4, chunk.clone()).unwrap();
            assert!(upload.receive(lease, epoch, finish.clone()).is_err());
        }
        upload.receive(1, 4, start).unwrap();
        upload.receive(1, 4, chunk).unwrap();
        assert_eq!(
            upload.receive(1, 4, finish.clone()).unwrap(),
            Some(Command::Publish {
                wasm: vec![0xa5],
                replace: Some(KEY),
                script: Script::Provider("guild/points".into()),
            })
        );
        assert!(upload.receive(1, 4, finish).is_err());
    }

    #[test]
    fn transform_upload_requires_one_owner_and_cannot_change_kind_midway() {
        let mut upload = Upload::default();
        let start = json!({"op":"taskStart","epoch":4,"size":1,"transform":"guild/bonus"});
        let chunk = json!({"op":"taskChunk","offset":0,"data":"a5"});
        let finish = json!({"op":"taskActivate"});
        for (field, value) in [
            ("provider", json!("guild/points")),
            ("transform", json!("")),
            ("transform", json!("x".repeat(129))),
        ] {
            upload.receive(1, 4, start.clone()).unwrap();
            upload.receive(1, 4, chunk.clone()).unwrap();
            let mut invalid = start.clone();
            invalid[field] = value;
            assert!(upload.receive(1, 4, invalid).is_err());
            assert!(upload.receive(1, 4, finish.clone()).is_err());
        }
        upload.receive(1, 4, start).unwrap();
        upload.receive(1, 4, chunk).unwrap();
        let mut changed = finish.clone();
        changed["provider"] = json!("guild/points");
        assert!(upload.receive(1, 4, changed).is_err());
        assert!(upload.receive(1, 4, finish).is_err());
    }

    #[test]
    fn transfer_is_bound_to_one_lease_and_world_and_rejects_partial_data() {
        let mut upload = Upload::default();
        let start = json!({"op":"taskStart","epoch":4,"size":1});
        let chunk = json!({"op":"taskChunk","offset":0,"data":"01"});
        let finish = json!({"op":"taskActivate"});
        assert!(upload.receive(1, 5, start.clone()).is_err());
        for size in [0, MAX_WASM + 1] {
            assert!(
                upload
                    .receive(1, 4, json!({"op":"taskStart","epoch":4,"size":size}))
                    .is_err()
            );
        }
        for (lease, epoch, bad) in [
            (2, 4, chunk.clone()),
            (1, 5, chunk.clone()),
            (1, 4, finish.clone()),
            (1, 4, json!({"op":"taskChunk","offset":1,"data":"01"})),
            (1, 4, json!({"op":"taskChunk","offset":0,"data":"é"})),
            (1, 4, json!({"op":"taskChunk","offset":0,"data":"1234"})),
        ] {
            assert!(upload.receive(1, 4, start.clone()).unwrap().is_none());
            assert!(upload.receive(lease, epoch, bad).is_err());
            assert!(upload.receive(1, 4, finish.clone()).is_err());
        }
        for (lease, epoch) in [(2, 4), (1, 5)] {
            upload.receive(1, 4, start.clone()).unwrap();
            upload.receive(1, 4, chunk.clone()).unwrap();
            assert!(upload.receive(lease, epoch, finish.clone()).is_err());
        }
        upload.receive(1, 4, start).unwrap();
        upload.receive(1, 4, chunk).unwrap();
        assert!(
            upload
                .receive(1, 4, json!({"op":"taskStart","size":-1}))
                .is_err()
        );
        assert!(upload.receive(1, 4, finish).is_err());
    }
}
