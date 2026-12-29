//! The inspector worker owns each future and its store across frontend leases.
//! Package snapshots visit the game thread. Built-in InAPI reads use the
//! same published view as inspector commands. Only real events renew a burst.
mod game;
use super::extensions::{Delivery, Snapshot};
use crate::player::game::{Game, Resume, Selection};
#[cfg(test)]
mod tests;
use crate::player::exchange::extensions::{
    ScriptCandidate, activate_script, cancel_script, script_status,
};
use crate::player::{extensions, wasm};
use crate::research::inspector::extension_stream::{Input, Request};
use gatekit_session::inspector::{
    Wake,
    tasks::{Command, Key, MAX_WASM, Script},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::VecDeque,
    hash::{BuildHasher, RandomState},
    sync::{
        Weak,
        atomic::{AtomicU64, Ordering::Acquire},
    },
    time::Instant,
};

const ACTIVE: usize = 8;
const HISTORY: usize = 8;
const OUTPUT: usize = 2048;
// One additional store and reader while verifying a replacement.
pub(in crate::player) const TASK_READERS: usize = ACTIVE + 1;

#[derive(Deserialize)]
#[serde(tag = "wait", rename_all = "lowercase", deny_unknown_fields)]
enum Step {
    Inapi {
        args: (u32, Vec<u8>),
        output: String,
    },
    Watch {
        args: (String, u32, Input, String, Value),
        output: String,
    },
    Event {
        args: (String, u32, Input),
        output: String,
    },
    Next {
        output: String,
    },
    World {
        output: String,
    },
    Done {
        output: String,
    },
    Error {
        output: String,
    },
}

fn token(name: &str, generation: u32, world: u64) -> Result<String, String> {
    if world == 0 {
        return Err("No active world".into());
    }
    let mut matches = extensions()?.into_iter().filter(|r| {
        r.world == world && r.schema.generation == generation && r.schema.operation == name
    });
    let row = matches
        .next()
        .ok_or("Missing event or stale contract generation")?;
    if matches.next().is_some() {
        return Err("Ambiguous task source".into());
    }
    Ok(row.token.to_string())
}

#[derive(Serialize, Clone, Copy, Debug, PartialEq, Eq)]
enum Status {
    Preparing,
    Pending,
    Cancelled,
    Replaced,
    Completed,
    Failed,
}

#[derive(Serialize)]
struct Record {
    #[serde(flatten)]
    script: Option<Script>,
    #[serde(skip_serializing_if = "Option::is_none")]
    operation: Option<String>,
    #[serde(flatten)]
    key: Key,
    status: Status,
    polls: u64,
    output: String,
    dropped_bytes: u64,
    error: Option<String>,
    load_us: u128,
    last_us: u128,
    #[serde(flatten)]
    game: Game,
}

impl Record {
    fn new(key: Key, world: u64, load_us: u128) -> Self {
        Self {
            key,
            status: Status::Preparing,
            script: None,
            operation: None,
            polls: 0,
            output: String::new(),
            dropped_bytes: 0,
            error: None,
            load_us,
            last_us: 0,
            game: Game::console(key.id, key.generation, world),
        }
    }

    fn append(&mut self, output: String) -> Result<(), String> {
        if output.len() > OUTPUT {
            return Err("Task output exceeded 2048 bytes".into());
        }
        if output.is_empty() {
            return Ok(());
        }
        if !self.output.is_empty() {
            self.output.push('\n');
        }
        self.output.push_str(&output);
        // Bound the encoded size as well as the UTF-8 size. Even control
        // characters in every transcript must fit a single inspector reply.
        let mut size = 0;
        for (i, c) in self.output.char_indices().rev() {
            size += match c {
                '"' | '\\' | '\n' | '\r' | '\t' | '\x08' | '\x0c' => 2,
                '\0'..='\x1f' => 6,
                _ => c.len_utf8(),
            };
            if size > OUTPUT {
                let bytes = i + c.len_utf8();
                self.output.drain(..bytes);
                self.dropped_bytes = self.dropped_bytes.saturating_add(bytes as u64);
                break;
            }
        }
        Ok(())
    }

    fn fail(&mut self, mut reason: String) {
        self.status = Status::Failed;
        if reason.len() > 128 {
            reason.truncate(reason.floor_char_boundary(125));
            reason.push_str("...");
        }
        self.error = Some(reason);
    }
}

struct Task {
    info: Record,
    issued: u64,
    // Published modules belong to the exchange. Only futures poll here.
    guest: Option<wasm::Task>,
    stream: Option<Delivery>,
}

impl Resume {
    fn event(&self) -> Option<&str> {
        match self {
            Self::Event(row) => row["event"].as_str(),
            Self::Inapi(..) => Some("InAPI"),
        }
    }
}

impl Task {
    fn subscribe(&mut self, request: Request, wake: &Wake) -> Result<(), String> {
        if self.stream.is_some() {
            return Err("Use next() on the active subscription".into());
        }
        let mut stream = Delivery::default();
        stream.command("console", request, self.info.game.world, wake)?;
        self.info.game.clear();
        self.stream = Some(stream);
        self.info.game.position = None;
        Ok(())
    }

    fn poll(&mut self, mut input: Resume, current: &AtomicU64, wake: &Wake) -> Result<(), String> {
        let started = Instant::now();
        let event = input.event().unwrap_or_default();
        if event != "InAPI" {
            self.info.game.event = event.to_owned();
        }
        // A package's initial acknowledgement is also immediately obtainable
        // by changing subscriptions. It must not replenish a script's quota.
        if matches!(
            event,
            "Start" | "WorldEntered" | "Fact" | "Entered" | "Left" | "InAPI"
        ) {
            self.info.game.renew();
        }
        let initial = if let Resume::Event(row) = &mut input {
            if let Some(position) = row["position"].as_str() {
                self.info.game.position = Some(position.into());
            }
            if row["event"] == "Gap" {
                self.info.game.gaps = self.info.game.gaps.saturating_add(1);
            }
            matches!(row["event"].as_str(), Some("Start" | "WorldEntered"))
                .then(|| self.context(row))
        } else {
            None
        };
        let result = self.resume(input, initial, current, wake);
        self.info.last_us = started.elapsed().as_micros();
        result
    }

    fn resume(
        &mut self,
        mut input: Resume,
        mut initial: Option<Selection>,
        current: &AtomicU64,
        wake: &Wake,
    ) -> Result<(), String> {
        loop {
            self.info.polls = self.info.polls.saturating_add(1);
            let bytes = self
                .guest
                .as_mut()
                .ok_or("A synchronous script cannot be polled")?
                .poll(&input.bytes())
                .map_err(|e| e.to_string())?;
            let step: Step =
                serde_json::from_slice(&bytes).map_err(|e| format!("Invalid task reply: {e}"))?;
            self.info.status = Status::Pending;
            let output = match step {
                Step::Inapi {
                    args: (key, bytes),
                    output,
                } => {
                    self.info.append(output)?;
                    let Some(reply) = self.request(key, &bytes, initial.take(), current, wake)?
                    else {
                        return Ok(());
                    };
                    input = reply;
                    continue;
                }
                Step::Watch {
                    args: (name, generation, key, field, minimum),
                    output,
                } => {
                    let world = self.info.game.world;
                    let token = token(&name, generation, world)?;
                    self.subscribe(
                        Request::Watch {
                            args: (name, token, world.to_string(), key, field, minimum),
                        },
                        wake,
                    )?;
                    output
                }
                Step::Event {
                    args: (name, generation, key),
                    output,
                } => {
                    let world = self.info.game.world;
                    let token = token(&name, generation, world)?;
                    self.subscribe(
                        Request::Event {
                            args: (name, token, world.to_string(), key),
                        },
                        wake,
                    )?;
                    output
                }
                Step::Next { output } => {
                    self.stream
                        .as_ref()
                        .ok_or("No live subscription to resume")?;
                    output
                }
                Step::World { output } => {
                    self.stream = None;
                    self.info.game.retire();
                    if current.load(Acquire) > self.info.game.world {
                        wake.notify();
                    }
                    output
                }
                Step::Done { output } => {
                    self.info.status = Status::Completed;
                    output
                }
                Step::Error { output } => return Err(output),
            };
            return self.info.append(output);
        }
    }

    fn receive(&mut self, current: &AtomicU64, wake: &Wake) -> Option<Resume> {
        let game = &mut self.info.game;
        if self.stream.is_none() && !game.watching() {
            let world = current.load(Acquire);
            if world <= game.world {
                return None;
            }
            game.world = world;
            return Some(Resume::Event(json!({"event":"WorldEntered"})));
        }
        let mut row = None;
        if current.load(Acquire) == game.world {
            if game.awaiting_action() {
                row = game.notification();
            } else if let Some(stream) = &mut self.stream {
                if stream.pump(wake) {
                    stream.take(|_, value| row = Some(Resume::Event(value)));
                }
            } else {
                row = game.notification();
            }
        }
        if current.load(Acquire) != game.world {
            self.stream = None;
            return Some(game.left());
        }
        if row
            .as_ref()
            .is_some_and(|v| matches!(v.event(), Some("Ended" | "Gap")))
        {
            self.stream = None;
        }
        row
    }
}

/// Command dispatch, guest polls and swaps are serialized by this worker.
/// No client lease owns the running store. No future or Rust reference crosses
/// the channel. A generation is retired only between guest calls.
pub(super) struct Tasks<'a> {
    current: &'a AtomicU64,
    wake: &'a Wake,
    next: u64,
    live: Vec<Task>,
    replacing: Option<Key>,
    history: VecDeque<Record>,
    evicted: u64,
}

impl<'a> Tasks<'a> {
    pub(super) fn new(session: &str, current: &'a AtomicU64, wake: &'a Wake) -> Self {
        Self {
            current,
            wake,
            next: RandomState::new().hash_one(session) >> 1,
            live: Vec::new(),
            replacing: None,
            history: VecDeque::new(),
            evicted: 0,
        }
    }

    fn index(&self, key: Key) -> Result<usize, String> {
        self.live
            .iter()
            .position(|t| t.info.key == key)
            .ok_or_else(|| "Stale or unknown task generation".into())
    }

    fn archive(&mut self, mut record: Record) {
        // Keep the transcript and counters but never a receiver or reader.
        record.game.retire();
        if self.history.len() == HISTORY {
            self.history.pop_front();
            self.evicted = self.evicted.saturating_add(1);
        }
        self.history.push_back(record);
    }

    fn retire(&mut self, index: usize, status: Status) -> Value {
        let mut record = self.live.remove(index).info;
        record.status = status;
        let row = json!(record);
        self.archive(record);
        row
    }

    pub(super) fn active(&self) -> usize {
        self.live.len()
    }

    pub(super) fn command(&mut self, command: Command, world: u64) -> Result<Value, String> {
        match command {
            Command::List => {
                let rows: Vec<_> = self
                    .live
                    .iter()
                    .map(|t| &t.info)
                    .chain(self.history.iter().rev())
                    .collect();
                Ok(json!({"tasks":rows,"evicted":self.evicted}))
            }
            Command::Cancel(key) => {
                let index = self.index(key)?;
                if self.live[index].info.script.is_some() {
                    cancel_script(key)?;
                }
                if let Some(old) = self.replacing.filter(|old| old.id == key.id) {
                    // Cancelling the candidate resumes the previous reader.
                    // Cancelling the incumbent also invalidates its pending CAS.
                    self.replacing = None;
                    if old == key {
                        let candidate = self
                            .live
                            .iter()
                            .position(|t| t.info.key.id == key.id && t.info.key != key)
                            .ok_or("Missing replacement candidate")?;
                        self.retire(candidate, Status::Cancelled);
                    } else {
                        self.wake.notify();
                    }
                }
                Ok(self.retire(index, Status::Cancelled))
            }
            Command::Start { wasm, replace } => self.start(wasm, replace, world),
            Command::Publish {
                wasm,
                replace,
                script,
            } => self.publish(wasm, replace, script, world),
        }
    }

    fn publish(
        &mut self,
        bytes: Vec<u8>,
        replace: Option<Key>,
        script: Script,
        world: u64,
    ) -> Result<Value, String> {
        if world == 0 || self.current.load(Acquire) != world {
            return Err("Publishing requires a current world".into());
        }
        if !(1..=MAX_WASM).contains(&bytes.len()) {
            return Err("Invalid script module size".into());
        }
        let old = replace.map(|k| self.index(k)).transpose()?;
        if let Some(i) = old
            && self.live[i].info.script.as_ref() != Some(&script)
        {
            return Err("Replacement requires the same script kind and owner".into());
        }
        let key = self.reserve(replace)?;
        let started = Instant::now();
        let candidate = match &script {
            Script::Provider(_) => {
                ScriptCandidate::load(&bytes)?.ok_or("Expected a Wasm provider")?
            }
            Script::Transform(owner) => ScriptCandidate::transform(&bytes, owner)?,
        };
        if candidate.owner() != script.owner() {
            return Err("Declared script owner differs from its module".into());
        }
        let mut info = Record::new(key, world, started.elapsed().as_micros());
        info.operation = candidate.operation().map(str::to_owned);
        info.script = Some(script);
        let staged = Instant::now();
        activate_script(candidate, key, replace, world)?;
        info.last_us = staged.elapsed().as_micros();
        info.status = Status::Pending;
        info.game.event = "Published".into();
        if let Some(index) = old {
            self.retire(index, Status::Replaced);
        }
        let row = json!(info);
        self.live.push(Task {
            info,
            issued: key.generation,
            guest: None,
            stream: None,
        });
        Ok(row)
    }

    fn start(&mut self, bytes: Vec<u8>, replace: Option<Key>, world: u64) -> Result<Value, String> {
        if let Some(old) = replace
            && self.live[self.index(old)?].info.script.is_some()
        {
            return Err(
                "Use the original :provider or :transform header to replace a script".into(),
            );
        }
        if !(1..=MAX_WASM).contains(&bytes.len()) {
            return Err("Invalid task module size".into());
        }
        if self.current.load(Acquire) != world {
            return Err("World changed before activation".into());
        }
        let key = self.reserve(replace)?;

        let started = Instant::now();
        let guest =
            wasm::Task::load(&bytes).map_err(|e| format!("Task preparation failed: {e}"))?;
        let mut task = Task {
            info: Record::new(key, world, started.elapsed().as_micros()),
            issued: key.generation,
            guest: Some(guest),
            stream: None,
        };
        if let Err(reason) = task.poll(
            Resume::Event(json!({"event":"Start"})),
            self.current,
            self.wake,
        ) {
            task.info.fail(reason);
            let error = task.info.error.clone().unwrap_or_default();
            self.archive(task.info);
            return Err(error);
        }
        self.admit(task, replace)
    }

    fn reserve(&mut self, replace: Option<Key>) -> Result<Key, String> {
        let key = if let Some(old) = replace {
            if self.replacing.is_some() {
                return Err("Another task replacement is preparing".into());
            }
            let index = self.index(old)?;
            let task = &mut self.live[index];
            if task.info.status != Status::Pending {
                return Err("Task has not completed activation".into());
            }
            task.issued = task.issued.checked_add(1).ok_or("Task generation limit")?;
            Key {
                id: old.id,
                generation: task.issued,
            }
        } else {
            if self.live.len() - usize::from(self.replacing.is_some()) >= ACTIVE {
                return Err("Active task limit reached".into());
            }
            self.next = self.next.checked_add(1).ok_or("Task identity limit")?;
            Key {
                id: self.next,
                generation: 1,
            }
        };

        Ok(key)
    }

    fn admit(&mut self, mut task: Task, replace: Option<Key>) -> Result<Value, String> {
        if self.current.load(Acquire) != task.info.game.world {
            return Err("World changed during task preparation".into());
        }
        if task.stream.is_some() {
            // Quiesce the old reader before admitting the first snapshot.
            // Its feed retains arrivals until commit or rollback.
            task.info.status = Status::Preparing;
            if let Some(old) = replace {
                self.replacing = Some(old);
            }
        } else if let Some(old) = replace {
            self.retire(self.index(old)?, Status::Replaced);
        }
        let row = json!(task.info);
        if task.info.status == Status::Completed {
            self.archive(task.info);
        } else {
            self.live.push(task);
        }
        Ok(row)
    }

    pub(super) fn snapshot(&self) -> Option<Weak<Snapshot>> {
        self.live
            .iter()
            .filter(|t| self.replacing != Some(t.info.key))
            .find_map(|t| t.stream.as_ref()?.snapshot())
    }

    pub(super) fn pump(&mut self, mut display: impl FnMut(String)) {
        // Reverse order keeps the old reader at a stable index while a
        // candidate is evaluated. Defer removal of that reader to the end.
        let mut committed = None;
        for i in (0..self.live.len()).rev() {
            if crate::player::CLOSED.load(Acquire) {
                break;
            }
            let task = &mut self.live[i];
            let key = task.info.key;
            if task.info.script.is_some() {
                if let Err(reason) = script_status(key) {
                    if task.info.game.world != self.current.load(Acquire) {
                        task.info.game.event = "WorldLeft".into();
                        task.info.status = Status::Cancelled;
                    } else {
                        task.info.fail(reason);
                    }
                    display(json!({"task":task.info}).to_string());
                    let record = self.live.remove(i).info;
                    self.archive(record);
                }
                continue;
            }
            if self.replacing == Some(key) || committed == Some(key) {
                continue;
            }
            let Some(input) = task.receive(self.current, self.wake) else {
                continue;
            };
            let preparing = task.info.status == Status::Preparing;
            let result = if preparing && !matches!(input.event(), Some("Ready" | "Snapshot")) {
                Err(format!(
                    "Task subscription failed: {}",
                    match &input {
                        Resume::Event(row) => row["reason"].as_str(),
                        _ => None,
                    }
                    .or(input.event())
                    .unwrap_or("unknown")
                ))
            } else {
                task.poll(input, self.current, self.wake)
            };
            task.info.game.finish_delivery();
            if let Err(reason) = result {
                task.info.fail(reason);
            } else if preparing && self.current.load(Acquire) != task.info.game.world {
                task.info.fail("World changed during activation".into());
            }
            if preparing && self.replacing.is_some_and(|old| old.id == key.id) {
                let old = self.replacing.take();
                if task.info.status != Status::Failed {
                    committed = old;
                }
            }
            display(json!({"task":task.info}).to_string());
            if matches!(task.info.status, Status::Failed | Status::Completed) {
                let record = self.live.remove(i).info;
                self.archive(record);
            }
        }
        if let Some(old) = committed {
            let index = self
                .index(old)
                .expect("Quiescent generation is still owned");
            self.retire(index, Status::Replaced);
        }
    }
}
