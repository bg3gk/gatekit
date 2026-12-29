//! Player inspection uses immutable snapshots. No console, package entry or
//! provider callback is reachable from this channel.
mod panel;
#[cfg(test)]
mod tests;
use super::*;
use crate::{
    composition::{Choice, Reason},
    player::{Plan, Services},
};
use gatekit_session::conflicts::{Command, Labels};
use gatekit_session::inspector::{self, Channel, Server, Wake};
pub(in crate::player) use panel::{keyboard, panel_open, refresh};
use serde_json::{Value as Json, json};
use std::{
    collections::VecDeque,
    sync::{
        RwLock,
        atomic::AtomicBool,
        mpsc::{self, Receiver, SyncSender},
    },
    thread,
    time::Instant,
};

#[derive(Clone)]
struct Record {
    id: u64,
    inputs: Arc<Inputs>,
    when: Instant,
    acknowledgement: Option<(Option<bool>, Option<bool>)>,
}

#[derive(Default)]
pub(super) struct History(Mutex<VecDeque<Record>>);

impl History {
    pub(super) fn record(&self, mut inputs: Inputs) {
        let sequence = inputs.sequence;
        let Ok(mut rows) = self.0.lock() else { return };
        // Keep navigation stable while repeated observations update the same
        // property. Only the current receipt may be acknowledged.
        let prior = rows.iter().position(|r| {
            let a = &r.inputs.target;
            let b = &inputs.target;
            a.instance.entity == b.instance.entity
                && a.camera == b.camera
                && a.selector.slot == b.selector.slot
                && a.selector.view == b.selector.view
                && a.provider.package == b.provider.package
        });
        let mut id = sequence;
        if let Some(index) = prior {
            let old = &rows[index];
            if old.inputs.sequence >= sequence {
                return;
            }
            inputs.sequence = old.inputs.sequence;
            if inputs == *old.inputs {
                id = old.id;
            }
            inputs.sequence = sequence;
        }
        let record = Record {
            id,
            inputs: Arc::new(inputs),
            when: Instant::now(),
            acknowledgement: None,
        };
        if let Some(index) = prior {
            rows[index] = record;
        } else {
            // Retain at least a full provider batch until its acknowledgements.
            if rows.len() == 256 {
                let index = rows
                    .iter()
                    .enumerate()
                    .min_by_key(|(_, r)| r.inputs.sequence)
                    .unwrap()
                    .0;
                rows.remove(index);
            }
            rows.push_back(record);
        }
    }

    fn matches(target: &Target, provider: &Owner, row: &Withdrawal) -> bool {
        &target.provider == provider
            && target.instance.world == row.world
            && target.instance.entity == row.subject
            && target.camera == row.camera
            && target.selector.slot == gatekit_sdk::equipment::VISIBILITY_SLOTS[row.slot as usize]
            && target.selector.view == row.view.to_string()
    }

    pub(super) fn clear_slot(&self, provider: &Owner, row: &Withdrawal) {
        if let Ok(mut records) = self.0.lock() {
            records.retain(|r| !Self::matches(&r.inputs.target, provider, row));
        }
    }

    pub(super) fn withdraw(&self, provider: &Owner, rows: &[Withdrawal]) -> bool {
        let Ok(mut records) = self.0.lock() else {
            return false;
        };
        records.retain(|record| {
            let target = &record.inputs.target;
            !rows.iter().any(|row| {
                target.item == row.item
                    && target.instance.generation == row.generation
                    && Self::matches(target, provider, row)
            })
        });
        true
    }

    pub(super) fn confirm(
        &self,
        provider: &Owner,
        revision: u64,
        receipt: u64,
        applied: Option<bool>,
        observed: Option<bool>,
    ) -> bool {
        let Ok(mut records) = self.0.lock() else {
            return false;
        };
        let Some(record) = records.iter_mut().find(|record| {
            let input = &record.inputs;
            input.sequence == receipt
                && &input.target.provider == provider
                && input.target.provider_revision == revision
                && record.acknowledgement.is_none()
        }) else {
            return false;
        };
        record.acknowledgement = Some((applied, observed));
        true
    }

    fn snapshot(&self) -> Result<Vec<Record>, String> {
        // Clone only Arc handles under the lock, never resolve or serialize here.
        Ok(self
            .0
            .lock()
            .map_err(|_| "Unavailable history")?
            .iter()
            .cloned()
            .collect())
    }
}

fn key(session: &str, record: &Record) -> String {
    format!("{session}-{}", record.id)
}

fn choice(name: &str) -> Choice {
    if name == "baseline" {
        Choice::Baseline
    } else if name.contains(',') {
        Choice::Order(name.split(',').map(str::to_owned).collect())
    } else {
        Choice::Prefer(name.to_owned())
    }
}

fn execute(services: &Services, session: &str, command: Command) -> Result<Json, String> {
    let equipment = &services.equipment;
    let mut rows = equipment.recent.snapshot()?;
    let revision = services.revision.load(Ordering::Acquire);
    rows.sort_by_cached_key(|r| {
        (
            r.inputs.target.provider_revision != revision,
            !matches!(
                r.inputs.resolve().reason,
                Reason::Disagreement | Reason::OrderRequired | Reason::ConflictingRules
            ),
            r.inputs.preference.is_none(),
            r.inputs.contributions.len() < 2,
        )
    });
    if let Command::List { page } = command {
        let first = usize::from(page.checked_sub(1).ok_or("Pages start at 1")?) * 64;
        let records = rows.iter().skip(first).take(64).map(|r| {
            let t = &r.inputs.target;
            json!({"id":key(session,r), "subject":t.instance.entity, "item":t.item, "camera":t.camera,
                "scene":t.selector.scene, "slot":t.selector.slot, "reason":r.inputs.resolve().reason,
                "age_ms":r.when.elapsed().as_millis(),"stale":t.provider_revision != revision})
        }).collect::<Vec<_>>();
        return Ok(
            json!({"records":records,"page":page,"count":rows.len(),"pages":rows.len().div_ceil(64)}),
        );
    }
    let index = match command.id() {
        Some(id) => rows
            .iter()
            .position(|row| key(session, row) == id)
            .ok_or("selection_changed")?,
        None if rows.is_empty() => return Ok(json!({"count":0})),
        None => 0,
    };
    let record = &rows[index];
    let input = &*record.inputs;
    let stale = input.target.provider_revision != revision;
    let mut preview = Json::Null;
    let mut changed = false;
    let mut selection = None;
    if !matches!(command, Command::Show { .. }) {
        if stale {
            return Err("selection_changed".into());
        }
        let preference = match &command {
            Command::Apply { choice: name, .. } | Command::Preview { choice: name, .. } => {
                let (preference, result) = input.preview(choice(name))?;
                preview = json!(result);
                selection = Some(name);
                Some(preference)
            }
            Command::Reset { .. } if input.preference.is_some() => {
                let mut copy = input.clone();
                copy.preference = None;
                preview = json!(copy.resolve());
                None
            }
            _ => return Err("Missing profile choice".into()),
        };
        if !matches!(command, Command::Preview { .. }) {
            let current = equipment
                .preferences
                .lock()
                .map_err(|_| "Unavailable choices")?
                .clone();
            let mut next = (*current).clone();
            if let Some(rule) = preference {
                next.remember(rule);
            } else {
                next.forget(&input.target.selector);
            }
            // Pin the package generation across validation and persistence.
            // Transforms remain readers. Reload needs an exclusive publish.
            let _generation = services
                .code
                .read()
                .map_err(|_| "Unavailable package generation")?;
            if services.revision.load(Ordering::Acquire) != revision
                || !equipment
                    .recent
                    .snapshot()?
                    .iter()
                    .any(|row| row.id == record.id)
            {
                return Err("selection_changed".into());
            }
            next.save().map_err(|e| e.to_string())?;
            // Only this worker writes preferences. No disk I/O under the
            // publication lock. Reload also increments this same revision.
            let next = Arc::new(next);
            let mut live = equipment
                .preferences
                .lock()
                .map_err(|_| "Unavailable choices")?;
            *live = next;
            services.revision.fetch_add(1, Ordering::AcqRel);
            changed = true;
        }
    }
    let alternatives = input
        .choices()
        .into_iter()
        .map(|option| match option {
            Choice::Baseline => "baseline".to_owned(),
            Choice::Prefer(id) => id,
            Choice::Order(ids) => ids.join(","),
        })
        .collect::<Vec<_>>();
    let (applied, observed) = record.acknowledgement.unwrap_or_default();
    Ok(json!({
        "count":rows.len(), "index":index+1, "id":key(session,record),
        "previous":key(session,&rows[(index+rows.len()-1)%rows.len()]),
        "next":key(session,&rows[(index+1)%rows.len()]),
        "age_ms":record.when.elapsed().as_millis(),
        "inputs":input,"decision":input.resolve(),"acknowledged":record.acknowledgement.is_some(),
        "applied":applied, "observed":observed, "alternatives":alternatives,
        "preview":preview, "choice":selection, "changed":changed,"stale":stale || changed,
    }))
}

enum Local {
    Conflict(Command),
    Capture(&'static str),
    Status(String),
}

impl From<Command> for Local {
    fn from(value: Command) -> Self {
        Self::Conflict(value)
    }
}

struct Runtime {
    semantic: std::sync::OnceLock<Arc<crate::ui::console::Channel>>,
    commands: SyncSender<(u64, Local)>,
    output: Mutex<Option<(u64, panel::Page)>>,
    wake: Wake,
    stop: AtomicBool,
    interactive: bool,
}

static CURRENT: RwLock<Option<Arc<Runtime>>> = RwLock::new(None);

pub(crate) fn semantic(identity: &inspector::Identity) -> Option<Arc<crate::ui::console::Channel>> {
    let active = CURRENT.try_read().ok()?;
    let runtime = active
        .as_ref()
        .filter(|r| !r.stop.load(Ordering::Acquire))?;
    runtime
        .semantic
        .get()
        .filter(|s| &s.identity == identity)
        .cloned()
}

impl Runtime {
    fn run(&self, plan: &Plan, services: &Services, rx: Receiver<(u64, Local)>) -> io::Result<()> {
        let channel = Channel::Composition;
        let identity = inspector::identify(plan, channel)?;
        let server = Server::open(&plan.state, &identity, &self.wake, channel)?;
        let labels = Labels::new(&plan.locale)?;
        if self.interactive && plan.startup.developer {
            let channel = panel::channel(identity.clone())
                .map_err(|e| io::Error::other(format!("UI registration: {e:?}")))?;
            self.semantic.get_or_init(|| Arc::new(channel));
        }
        while !self.stop.load(Ordering::Acquire) {
            server.wait(&self.wake, None)?;
            if self.stop.load(Ordering::Acquire) {
                break;
            }
            for (id, command) in rx.try_iter().take(8) {
                if self.stop.load(Ordering::Acquire) {
                    break;
                }
                let page = match command {
                    Local::Conflict(command) => {
                        panel::Page::from(execute(services, &identity.session, command), &labels)
                    }
                    action => {
                        let result = gatekit_session::capture::transport::commands::Controls::connect(plan).and_then(|controls| match action {
                            Local::Capture(kind) => {
                                let options = if kind == "series" {
                                    json!({"kind":"series","interval_ms":100,"duration_ms":5000,"size":"1280x720","gif":true})
                                } else {json!(kind)};
                                let request = controls.prepare(options)?;
                                let ticket = request.ticket();
                                request.submit()?;
                                Ok(json!({"ticket":ticket,"state":"queued"}))
                            }
                            Local::Status(ticket) => controls.status(&ticket),
                            Local::Conflict(_) => unreachable!(),
                        });
                        panel::Page::capture(result, &labels)
                    }
                };
                *self.output.lock().unwrap() = Some((id, page));
            }
            server.dispatch(|value| {
                if self.stop.load(Ordering::Acquire) {
                    return Err("Conflict inspector closing".into());
                }
                let command = serde_json::from_value(value).map_err(|e| e.to_string())?;
                execute(services, &identity.session, command)
            });
        }
        Ok(())
    }
}

pub(in crate::player) fn start(plan: &'static Plan, services: Arc<Services>) -> io::Result<()> {
    if plan.startup.profile_id.is_empty() {
        return Ok(());
    }
    let (commands, rx) = mpsc::sync_channel(8);
    let runtime = Arc::new(Runtime {
        semantic: Default::default(),
        commands,
        output: Mutex::default(),
        wake: Wake::new()?,
        stop: AtomicBool::new(false),
        interactive: !plan.startup.hidden && !plan.startup.inactive,
    });
    let worker = runtime.clone();
    // The worker owns both Runtime and Services until it finishes.
    thread::Builder::new()
        .name("GateKit conflicts".into())
        .spawn(move || {
            if let Err(error) = worker.run(plan, &services, rx) {
                message(
                    &plan.state,
                    &format!("Conflict inspector unavailable: {error}"),
                );
                worker.stop.store(true, Ordering::Release);
            }
        })?;
    *CURRENT.write().unwrap() = Some(runtime);
    Ok(())
}

pub(in crate::player) fn shutdown() {
    panel::close();
    if let Some(runtime) = CURRENT.write().unwrap().take() {
        runtime.stop.store(true, Ordering::Release);
        if let Some(channel) = runtime.semantic.get() {
            channel.close();
        }
        runtime.wake.notify();
    }
}
