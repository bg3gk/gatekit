//! Console supplies the same service slots as a package, without a native
//! context or installed files. One script publishes a group or contributes
//! to one exact Transform registration.
//! Its store and registrations have the lifetime of one admitted task.
use super::*;
use crate::player::{exchange::State, wasm};
use gatekit_session::inspector::tasks::{Key as TaskKey, MAX_WASM};
use std::{
    collections::BTreeSet,
    sync::{Mutex, OnceLock, RwLock},
};

pub(in crate::player) struct ScriptCandidate {
    owner: String,
    exports: Vec<Export>,
    code: wasm::Guest,
}

impl ScriptCandidate {
    pub(in crate::player) fn load(bytes: &[u8]) -> std::result::Result<Option<Self>, String> {
        if !(1..=MAX_WASM).contains(&bytes.len()) {
            return Err("Invalid Console module size".into());
        }
        let Some((code, contracts)) = wasm::Guest::script(bytes).map_err(|e| e.to_string())? else {
            return Ok(None);
        };
        let (id, _) = contracts
            .exports
            .first()
            .and_then(|op| op.operation.rsplit_once('/'))
            .ok_or("Missing provider namespace")?;
        contracts.validate(id).map_err(|e| e.to_string())?;
        Ok(Some(Self {
            owner: id.to_owned(),
            exports: contracts.exports,
            code,
        }))
    }

    pub(in crate::player) fn transform(
        bytes: &[u8],
        owner: &str,
    ) -> std::result::Result<Self, String> {
        if !(1..=MAX_WASM).contains(&bytes.len()) {
            return Err("Invalid Console module size".into());
        }
        Ok(Self {
            owner: owner.to_owned(),
            exports: Vec::new(),
            code: wasm::Guest::rule(bytes, owner).map_err(|e| e.to_string())?,
        })
    }

    pub(in crate::player) fn operation(&self) -> Option<&str> {
        self.code
            .declarations()
            .next()
            .map(|(schema, _)| schema.operation.as_str())
    }

    pub(in crate::player) fn owner(&self) -> &str {
        &self.owner
    }

    fn prepare(self, key: TaskKey, world: u64, target: Option<u64>) -> io::Result<Arc<Script>> {
        let provided = guest::entries(
            &self.owner,
            &self.exports,
            self.code.schemas(),
            key.generation,
        )?;
        let handlers = guest::handlers(self.code.declarations(), key.generation)?;
        Ok(Arc::new(Script {
            target,
            failure: OnceLock::new(),
            id: self.owner,
            key,
            world,
            guest: Mutex::new(Some(self.code)),
            registered: State {
                provided,
                handlers,
                ..State::default()
            },
        }))
    }
}

pub(super) struct Script {
    target: Option<u64>,
    failure: OnceLock<io::Error>,
    id: String,
    key: TaskKey,
    world: u64,
    guest: Mutex<Option<wasm::Guest>>,
    registered: State,
}

impl Script {
    fn active(&self) -> bool {
        if self.target.is_some() {
            return self.failure.get().is_none();
        }
        self.registered
            .provided
            .values()
            .next()
            .and_then(Slot::extension)
            .and_then(|r| r.guest.as_ref())
            .is_some_and(guest::Publication::available)
    }

    fn idle(script: &Arc<Self>) -> io::Result<()> {
        // Every admission clones under the endpoint lock. While holding
        // exclusive access no new call can begin. This includes the interval
        // between the action's proposal and commit, when Wasmi is unlocked.
        if Arc::strong_count(script) > 1 && script.active() {
            return Err(io::Error::other("Script is serving a call"));
        }
        Ok(())
    }
}

#[derive(Default)]
pub(in crate::player) struct Scripts {
    reserved: BTreeSet<String>,
    live: RwLock<Vec<Arc<Script>>>,
}

impl Scripts {
    pub(in crate::player) fn reserve(&mut self, packages: impl Iterator<Item = String>) {
        self.reserved.extend(packages);
    }

    pub(super) fn endpoints(&self, world: u64) -> Result<Vec<Endpoint>> {
        let live = self.live.try_read().map_err(|_| Error::Busy)?;
        Ok(live
            .iter()
            .filter(|s| s.world == world && s.target.is_none())
            .cloned()
            .map(Endpoint::Script)
            .collect())
    }

    pub(super) fn rules(&self, world: u64, token: u64) -> Result<Vec<Endpoint>> {
        let live = self.live.try_read().map_err(|_| Error::Busy)?;
        Ok(live
            .iter()
            .filter(|s| s.world == world && s.target == Some(token) && s.active())
            .cloned()
            .map(Endpoint::Script)
            .collect())
    }

    pub(super) fn retire_world(&self, world: u64) -> bool {
        let Ok(mut live) = self.live.try_write() else {
            return false;
        };
        live.retain(|s| {
            if s.world > world {
                return true;
            }
            guest::close(&s.registered);
            false
        });
        true
    }

    pub(super) fn cancel(&self, key: TaskKey) -> io::Result<()> {
        let mut live = self
            .live
            .try_write()
            .map_err(|_| io::Error::other("Script busy"))?;
        let Some(index) = live.iter().position(|s| s.key.id == key.id) else {
            // The session may already have retired the world.
            return Ok(());
        };
        if live[index].key != key {
            return Err(io::Error::other("Stale script generation"));
        }
        Script::idle(&live[index])?;
        let previous = live.swap_remove(index);
        drop(live);
        guest::close(&previous.registered);
        Ok(())
    }
}

impl Session {
    /// The inspector worker owns task records. A world transition can
    /// revoke the world before it can take the directory lock, and a trap
    /// closes only its own group. Reclaim either before archiving the key.
    #[cfg(test)]
    pub(super) fn script_active(&self, key: TaskKey) -> bool {
        self.script_status(key).is_ok()
    }

    pub(super) fn script_status(&self, key: TaskKey) -> std::result::Result<(), String> {
        let script = {
            let live = self.scripts.live.read().unwrap_or_else(|e| e.into_inner());
            let Some(script) = live.iter().find(|s| s.key == key) else {
                return Err("Script retired".into());
            };
            script.clone()
        };
        if self.owns_world(script.world) && script.active() {
            let Some(token) = script.target else {
                return Ok(());
            };
            if let Some(handler) = script
                .registered
                .handlers
                .values()
                .next()
                .and_then(Slot::extension)
            {
                match lookup(self, &handler.schema) {
                    Ok((_, point)) if point.token == token => return Ok(()),
                    Err(Error::Busy) => return Ok(()),
                    _ => {}
                }
            }
        }
        let mut live = self.scripts.live.write().unwrap_or_else(|e| e.into_inner());
        if let Some(index) = live.iter().position(|s| s.key == key) {
            let retired = live.swap_remove(index);
            drop(live);
            guest::close(&retired.registered);
        }
        Err(match script.failure.get() {
            Some(error) => format!("Transform retired: {error}"),
            None if script.target.is_some() => "Transform provider changed or unavailable".into(),
            None => "Provider retired after a guest failure".into(),
        })
    }

    pub(super) fn publish_script(
        &self,
        candidate: ScriptCandidate,
        key: TaskKey,
        replace: Option<TaskKey>,
        world: u64,
    ) -> io::Result<()> {
        if self.scripts.reserved.contains(candidate.owner())
            || self
                .extension_endpoints()
                .iter()
                .any(|ctx| ctx.id == candidate.owner())
        {
            return Err(io::Error::other(
                "Namespace belongs to an installed package",
            ));
        }
        // Keep a Console provider admitted until publication. Installed
        // providers can reload independently. Dispatch always requires
        // the original token, even for an identical replacement schema.
        let binding = candidate
            .code
            .declarations()
            .next()
            .map(|(schema, _)| {
                lookup(self, schema).map_err(|error| {
                    let reason = match error {
                        Error::Invalid => "schema mismatch",
                        Error::Unavailable => "no matching provider",
                        Error::Stale => "provider retired",
                        Error::Busy => "provider busy",
                        _ => return io::Error::other(error),
                    };
                    io::Error::other(format!(
                        "Transform {}@{}: {reason}",
                        schema.operation, schema.generation
                    ))
                })
            })
            .transpose()?;
        let next = candidate.prepare(key, world, binding.as_ref().map(|(_, point)| point.token))?;
        let mut live = self
            .scripts
            .live
            .try_write()
            .map_err(|_| io::Error::other("Script busy"))?;
        let index = live.iter().position(|s| s.key.id == key.id);
        match (replace, index) {
            (None, None) if key.generation == 1 && key.id != 0 => {
                if live.len() >= crate::player::developer::TASK_READERS - 1 {
                    return Err(io::Error::other("Active script limit reached"));
                }
                if live.iter().any(|s| s.id == next.id) {
                    return Err(io::Error::other("Script namespace already in use"));
                }
            }
            (Some(old), Some(i))
                if live[i].key == old
                    && old.generation < key.generation
                    && live[i].id == next.id
                    && live[i].target == next.target
                    && live[i].world == world
                    && live[i].active() =>
            {
                Script::idle(&live[i])?;
                guest::compatible(
                    &live[i].registered,
                    &next.registered.provided,
                    old.generation,
                )?;
            }
            _ => {
                return Err(io::Error::other(
                    "Stale script generation, namespace or Transform target",
                ));
            }
        }
        if world == 0 || self.extension_world() != world {
            return Err(io::Error::other("World changed during script activation"));
        }
        if let Some(index) = index {
            let previous = std::mem::replace(&mut live[index], next);
            drop(live);
            guest::close(&previous.registered);
        } else {
            live.push(next);
        }
        Ok(())
    }
}

pub(in crate::player) fn activate_script(
    candidate: ScriptCandidate,
    key: TaskKey,
    replace: Option<TaskKey>,
    world: u64,
) -> std::result::Result<(), String> {
    LIVE.get()
        .ok_or("No active session")?
        .publish_script(candidate, key, replace, world)
        .map_err(|e| e.to_string())
}

pub(in crate::player) fn cancel_script(key: TaskKey) -> std::result::Result<(), String> {
    LIVE.get()
        .ok_or("No active session")?
        .scripts
        .cancel(key)
        .map_err(|e| e.to_string())
}

pub(in crate::player) fn script_status(key: TaskKey) -> std::result::Result<(), String> {
    LIVE.get().ok_or("No active session")?.script_status(key)
}

#[derive(Clone)]
pub(super) enum Endpoint {
    Package(&'static Context),
    Script(Arc<Script>),
}

impl Endpoint {
    pub(super) fn fail_rule(&self, error: io::Error) {
        if let Self::Script(script) = self {
            let _ = script.failure.set(error);
        }
    }

    pub(super) fn script_key(&self) -> Option<TaskKey> {
        match self {
            Self::Package(_) => None,
            Self::Script(s) => Some(s.key),
        }
    }

    pub(super) fn package(&self) -> Result<&'static Context> {
        match self {
            Self::Package(ctx) => Ok(ctx),
            Self::Script(_) => Err(Error::Unavailable),
        }
    }

    pub(super) fn id(&self) -> &str {
        match self {
            Self::Package(ctx) => &ctx.id,
            Self::Script(s) => &s.id,
        }
    }

    pub(super) fn guest(&self) -> &Mutex<Option<wasm::Guest>> {
        match self {
            Self::Package(ctx) => &ctx.guest,
            Self::Script(s) => &s.guest,
        }
    }

    pub(super) fn call<T>(&self, world: u64, run: impl FnOnce() -> T) -> T {
        match self {
            Self::Package(ctx) => ctx.call(SERVING, world, run),
            Self::Script(_) => run(),
        }
    }

    pub(super) fn inspect<T>(&self, read: impl FnOnce(&State, u64) -> Result<T>) -> Result<T> {
        match self {
            Self::Package(ctx) => {
                let state = ctx.registered.try_read().map_err(|_| Error::Busy)?;
                let generation = if ctx.active.load(Ordering::Acquire) {
                    ctx.generation()
                } else {
                    0
                };
                read(&state, generation)
            }
            Self::Script(s) => read(&s.registered, s.key.generation),
        }
    }

    pub(super) fn lookup(&self, schema: &Schema) -> Result<Arc<Registration>> {
        if schema.operation.rsplit_once('/').map(|(id, _)| id) != Some(self.id()) {
            return Err(Error::Invalid);
        }
        self.inspect(|state, generation| {
            let registration = state
                .provided
                .get(&contract(schema))
                .and_then(Slot::extension)
                .ok_or(Error::Unavailable)?;
            if !registration.current(generation) {
                return Err(Error::Stale);
            }
            if &registration.schema != schema {
                return Err(Error::Invalid);
            }
            Ok(registration.clone())
        })
    }
}
