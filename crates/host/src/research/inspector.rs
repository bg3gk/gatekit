//! Developer-only commands and observations. No engine pointers or debugger
//! handles cross the command boundary. A token expires with the instance it identifies.
use super::{MAX_BYTES, MAX_EVENTS, MAX_WINDOW};
pub(crate) mod activation;
mod extensions;
pub(crate) use extensions::stream as extension_stream;
pub(crate) use extensions::{Invocation, extension_example};
pub(crate) mod health;
mod input;
mod inspection;
pub(crate) mod reaction;
pub(crate) mod spatial;
pub use spatial::validate_spatial_payload;
mod stream;
mod ui;
mod view;
use gatekit_sdk::inapi::{
    CHARACTER, CONTAINER, CONTROLLED, Controlled, Error as InApiError, HEALTH, MAX_ROWS, NEARBY,
    NO, Nearby, OPEN, OPEN_CANCEL, OPEN_KEY, OPEN_STATUS, OPEN_WITH, OPERATIONS, OpenKey,
    OpenRequest, OpenStatus, OpenTicket, Operation, POSITION, SNAPSHOT, SNAPSHOTS, Snapshot,
    Snapshots, Sphere, Target, UI_CHILDREN, UI_FIND, UI_ITEM, UI_ITEMS, UI_READ, UI_SURFACES,
    UI_TABS, VIEW, YES,
};
use gatekit_sdk::inapi::{Found, SPATIAL_NEXT, SPATIAL_SUBSCRIBE, SPATIAL_UNSUBSCRIBE};
use gatekit_sdk::inapi::{HEALTH_NEXT, HEALTH_SUBSCRIBE, HEALTH_UNSUBSCRIBE};
use gatekit_sdk::inapi::{
    Health, INSPECT, Position, SUMMARY, SUMMARY_LIMIT, SUMMARY_RADIUS, Summary, SummarySection,
};
use gatekit_sdk::inapi::{
    REACTION_ACCEPT, REACTION_CANCEL, REACTION_DECLINE, REACTION_KEY, REACTION_NEXT,
    REACTION_STATUS, REACTION_SUBSCRIBE, REACTION_UNSUBSCRIBE, REACTIONS,
};
use gatekit_sdk::inapi::{UI_ACTIVATE, UI_CANCEL, UI_KEY, UI_MOVE_ITEM, UI_REVEAL, UI_STATUS};
use gatekit_session::inspector::Identity;
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, VecDeque},
    sync::{
        Mutex,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

const PAGE_EVENTS: usize = 16;
const PAGE_BYTES: usize = 24_000;
const INAPI_HELP: &str = "inapi.help";

#[derive(Debug, Clone, Copy)]
pub struct Stamp {
    issued: u64,
    pub(crate) qpc_100ns: u64,
    pub thread: u32,
    pub unix_us: u64,
    pub tick: Option<u64>,
    pub frame: Option<u64>,
}

impl Stamp {
    pub fn now() -> Self {
        // Independent of the wall clock and the inspector's delivery sequence.
        static ISSUED: AtomicU64 = AtomicU64::new(1);
        Self {
            issued: ISSUED.fetch_add(1, Ordering::Relaxed),
            qpc_100ns: gatekit_session::capture::transport::timing::stamp(),
            thread: unsafe { windows_sys::Win32::System::Threading::GetCurrentThreadId() },
            unix_us: SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_micros() as u64,
            tick: None,
            frame: None,
        }
    }
}

#[derive(Debug, Clone, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Observation {
    pub kind: String,
    pub id: String,
    pub generation: u64,
    pub properties: Value,
}

#[derive(Debug, Clone)]
struct Object {
    handle: Value,
    properties: Value,
    stamp: Value,
}

struct Window {
    ticket: String,
    token: String,
    deadline: Instant,
    started: u64,
    drops: u64,
    samples: u64,
    before: Value,
    changed: u64,
}

struct Trigger {
    token: String,
    event: String,
    after: u64,
    dropped: u64,
    matched: Option<Value>,
}

#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ResearchTarget {
    pub session: String,
    pub package: String,
    pub revision: String,
    pub generation: u64,
    pub world: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum ConsoleTab {
    Console,
    Script,
}

pub(crate) const COMMAND_BYTES: usize = 8192;
pub(crate) const SCRIPT_BYTES: usize = 16384;

#[derive(Clone, Debug, PartialEq, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ConsoleEdit {
    pub tab: ConsoleTab,
    pub text: Option<String>,
    pub selection: Option<[usize; 2]>,
}

impl ConsoleEdit {
    fn parse(value: &serde_json::Value) -> Result<Self, &'static str> {
        let edit = match value.as_str() {
            Some(source) => Self {
                tab: ConsoleTab::Console,
                text: Some(source.to_owned()),
                selection: None,
            },
            None => serde_json::from_value(value.clone()).map_err(|_| "Invalid console edit")?,
        };
        let limit = match edit.tab {
            ConsoleTab::Console => COMMAND_BYTES,
            ConsoleTab::Script => SCRIPT_BYTES,
        };
        if let Some(text) = &edit.text
            && (text.len() > limit
                || text.contains('\0')
                || edit
                    .selection
                    .is_some_and(|positions| positions.iter().any(|&p| !text.is_char_boundary(p))))
        {
            return Err("Invalid draft or selection");
        }
        Ok(edit)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Action {
    Invoke(Invocation),
    Console(bool, Option<ConsoleEdit>, u64),
    SubmitConsole(u64, bool),
    Code(Option<String>),
    Responder(String, String),
    Catalog(String),
    Run(ResearchTarget, std::num::NonZeroU32),
}

struct Request {
    ticket: String,
    action: Action,
    staged: bool,
}

struct Watch {
    before: Value,
    fields: Option<Value>,
    label: Option<String>,
}

struct State {
    watches: BTreeMap<(String, String), Watch>,
    ui: crate::ui::console::Console,
    capture: Option<gatekit_session::capture::transport::commands::Controls>,
    reserved: Option<gatekit_session::capture::transport::commands::Pending>,
    identity: Identity,
    world: u64,
    last_world: u64,
    epoch: u64,
    equipment_world: u64,
    retired_before: u64,
    retired_worlds: VecDeque<u64>,
    sequence: u64,
    objects: BTreeMap<String, Object>,
    selected: Option<String>,
    snapshots: VecDeque<Value>,
    records: VecDeque<Value>,
    evicted_through: u64,
    dropped: u64,
    window: Option<Window>,
    trigger: Option<Trigger>,
    pending: Option<Request>,
}

fn text(v: &Value) -> Result<&str, String> {
    v.as_str()
        .filter(|s| !s.is_empty() && s.len() <= 256 && !s.chars().any(char::is_control))
        .ok_or_else(|| "Expected short single-line text".into())
}

fn transferable(value: &Value, depth: u8) -> bool {
    if depth > 8 {
        return false;
    }
    match value {
        Value::Null => false,
        Value::String(v) => !v.contains('\0'),
        Value::Object(v) => v
            .iter()
            .all(|(k, v)| !k.contains('\0') && transferable(v, depth + 1)),
        Value::Array(v) => v.iter().all(|v| transferable(v, depth + 1)),
        Value::Number(v) if v.is_f64() => v.as_f64().is_some_and(|n| n.abs() < (1u64 << 53) as f64),
        _ => true,
    }
}

impl State {
    fn stamp(&mut self, stamp: Stamp) -> Value {
        self.sequence += 1;
        let mut object = json!({"sequence":self.sequence,"epoch":self.epoch,"thread":stamp.thread,"unix_us":stamp.unix_us,
            "world":self.world,"equipmentWorld":self.equipment_world});
        if self.identity.pid != 0 && stamp.qpc_100ns != 0 {
            object["qpc_100ns"] = json!(stamp.qpc_100ns);
        }
        if let Some(tick) = stamp.tick {
            object["tick"] = json!(tick);
        }
        if let Some(frame) = stamp.frame {
            object["frame"] = json!(frame);
        }
        object
    }

    fn record(&mut self, event: &str, token: &str, details: Value, stamp: Stamp) -> Value {
        if self.records.len() == MAX_EVENTS {
            // Snapshots and samples also consume sequence numbers.
            self.evicted_through = self.records[0]["sequence"].as_u64().unwrap();
            self.records.pop_front();
        }
        let details = if details.to_string().len() > MAX_BYTES || !transferable(&details, 0) {
            json!({"truncated":true})
        } else {
            details
        };
        let mut entry = self.stamp(stamp);
        entry["event"] = json!(event);
        entry["token"] = json!(token);
        entry["details"] = details;
        if let Some(trigger) = &mut self.trigger
            && trigger.token == token
            && trigger.event == event
            && trigger.matched.is_none()
        {
            trigger.matched = Some(entry.clone());
        }
        self.records.push_back(entry.clone());
        entry
    }

    fn finish(&mut self, reason: &str) -> Value {
        let Some(window) = self.window.take() else {
            return Value::Null;
        };
        let dropped = self.dropped - window.drops;
        let changed_fields = self
            .objects
            .get(&window.token)
            .and_then(|object| {
                let before = window.before.as_object()?;
                let after = object.properties.as_object()?;
                Some(
                    before
                        .keys()
                        .chain(after.keys())
                        .filter(|key| before.get(*key) != after.get(*key))
                        .collect::<std::collections::BTreeSet<_>>(),
                )
            })
            .unwrap_or_default();
        let changed_fields = json!(changed_fields.into_iter().take(16).collect::<Vec<_>>());
        self.record("finished",&window.token,json!({
            "ticket":window.ticket,"started":window.started,"reason":reason,
            "samples":window.samples,"changes":window.changed,"finalChangedFields":changed_fields,"dropped":dropped,"scope":"semantic",
            "completed":true,"coverage":if dropped>0 {"gaps"} else {"delivered observations only"},
            "released":true
        }),Stamp::now())
    }

    fn expire(&mut self) {
        if self
            .window
            .as_ref()
            .is_some_and(|w| w.deadline <= Instant::now())
        {
            self.finish("deadline");
        }
    }

    fn selected(&self) -> Result<&Object, String> {
        self.selected
            .as_ref()
            .and_then(|token| self.objects.get(token))
            .ok_or_else(|| "Select a current object first".into())
    }

    fn saved(&self, reference: &Value) -> Result<&Value, String> {
        let id = reference["snapshot"]
            .as_u64()
            .ok_or("Expected a snapshot")?;
        self.snapshots
            .iter()
            .find(|item| item["snapshot"] == id)
            .ok_or_else(|| "Snapshot expired".into())
    }

    fn compare(&mut self, a: &Value, b: &Value) -> Result<Value, String> {
        if a["object"]["token"] != b["object"]["token"] {
            return Err("Snapshots belong to different instances".into());
        }
        let before = a["properties"].as_object().unwrap();
        let after = b["properties"].as_object().unwrap();
        if before.keys().ne(after.keys()) {
            return Err("Compare the same property set".into());
        }
        let changes: Vec<_> = before
            .iter()
            .filter(|(key, v)| after[*key] != **v)
            .map(|(key, v)| json!({"field":key,"before":v,"after":after[key]}))
            .collect();
        let token = text(&a["object"]["token"])?.to_owned();
        Ok(self.record(
            "diff",
            &token,
            json!({"changes":changes,"before":a["snapshot"],"after":b["snapshot"]}),
            Stamp::now(),
        ))
    }

    fn enqueue(&mut self, op: &str, action: Action) -> Result<Value, String> {
        if self.pending.is_some() || self.reserved.is_some() {
            return Err("A developer action is pending".into());
        }
        let ticket = format!("{}-{}", self.identity.session, self.sequence + 1);
        let mut details = json!({"ticket":ticket,"operation":op});
        match &action {
            Action::Invoke(call) => details["target"] = call.target(),
            Action::Console(open, _, _) => details["open"] = json!(open),
            Action::SubmitConsole(_, preview) => details["preview"] = json!(preview),
            Action::Code(target) => details["target"] = json!(target.as_deref().unwrap_or("*")),
            Action::Responder(target, image) => {
                details["target"] = json!(target);
                details["image"] = json!(image);
            }
            Action::Catalog(target) => details["target"] = json!(target),
            Action::Run(target, selector) => {
                details["target"] = json!(target);
                details["selector"] = json!(selector);
            }
        }
        self.pending = Some(Request {
            ticket,
            action,
            staged: false,
        });
        Ok(self.record("queued", "", details, Stamp::now()))
    }

    fn execute(&mut self, op: &str, args: &[Value]) -> Result<Value, String> {
        self.execute_for(op, args, "console")
    }

    fn execute_for(&mut self, op: &str, args: &[Value], owner: &str) -> Result<Value, String> {
        self.expire();
        match (op, args) {
            (INAPI_HELP, _) => inapi_help(args, self.world),
            ("inapi.invoke", _) => {
                let call = Invocation::prepare(args, owner, self.world)?;
                self.enqueue(op, Action::Invoke(call))
            }
            (_, []) if op == SUMMARY.name => summary(self.world, crate::player::summary),
            (_, _) if op == INSPECT.name => {
                inspection::query(self.world, args, crate::player::inspect)
            }
            (_, []) if op == CONTROLLED.name => controlled(self.world, crate::player::controlled),
            (_, []) if op == UI_KEY.name => activation::reserve(self.world),
            (_, [target @ .., actor, key])
                if op == UI_ACTIVATE.name || op == UI_REVEAL.name || op == UI_MOVE_ITEM.name =>
            {
                activation::activate(
                    self.world,
                    op,
                    target,
                    actor,
                    key,
                    crate::player::activation::submit,
                )
            }
            (_, [ticket]) if op == UI_STATUS.name || op == UI_CANCEL.name => {
                activation::result(self.world, ticket, op == UI_CANCEL.name)
            }
            (_, [hero]) if op == HEALTH.name => character(self.world, hero, |target| {
                crate::player::health(target).map(health_json)
            }),
            (_, [hero]) if op == HEALTH_SUBSCRIBE.name => {
                health::subscribe(self.world, owner, hero).map(|(_, json)| json)
            }
            (_, [cursor]) if op == HEALTH_NEXT.name => health::next(self.world, owner, cursor),
            (_, [subscription]) if op == HEALTH_UNSUBSCRIBE.name => stream::unsubscribe(
                Some(self.world),
                owner,
                subscription,
                crate::player::health_unsubscribe,
            ),
            (_, [hero]) if op == POSITION.name => character(self.world, hero, |target| {
                crate::player::position(target).map(position_json)
            }),
            (_, [hero]) if op == SNAPSHOT.name => character(self.world, hero, |target| {
                crate::player::snapshot(target).map(snapshot_json)
            }),
            (_, [point, radius]) if op == NEARBY.name => {
                nearby(self.world, point, radius, crate::player::nearby)
            }
            (_, [hero, radius]) if op == SPATIAL_SUBSCRIBE.name => {
                spatial::subscribe(self.world, owner, hero, radius).map(|(_, row)| row)
            }
            (_, [cursor]) if op == SPATIAL_NEXT.name => spatial::next(self.world, owner, cursor),
            (_, [subscription]) if op == SPATIAL_UNSUBSCRIBE.name => stream::unsubscribe(
                // The journal can retain WorldEnded until the old reader is released.
                None,
                owner,
                subscription,
                crate::player::spatial_unsubscribe,
            ),
            (_, [targets]) if op == SNAPSHOTS.name => {
                snapshots(self.world, targets, crate::player::snapshots)
            }
            (_, [hero, container]) if op == OPEN.name => {
                open(self.world, hero, container, crate::player::open)
            }
            (_, []) if op == OPEN_KEY.name => open_key(self.world, crate::player::open_key),
            (_, [hero, container, key]) if op == OPEN_WITH.name => {
                open_with(self.world, hero, container, key, crate::player::open_with)
            }
            (_, [ticket]) if op == OPEN_STATUS.name => {
                open_result(self.world, ticket, crate::player::open_status)
            }
            (_, [ticket]) if op == OPEN_CANCEL.name => {
                open_result(self.world, ticket, crate::player::open_cancel)
            }
            (_, [player]) if op == VIEW.name => {
                view::query(self.world, player, crate::player::view)
            }
            (_, []) if op == REACTIONS.name => {
                reaction::offers(self.world, crate::player::reactions)
            }
            (_, []) if op == REACTION_SUBSCRIBE.name => reaction::subscribe(self.world, owner),
            (_, [cursor]) if op == REACTION_NEXT.name => reaction::next(self.world, owner, cursor),
            (_, [subscription]) if op == REACTION_UNSUBSCRIBE.name => stream::unsubscribe(
                Some(self.world),
                owner,
                subscription,
                crate::player::reaction_unsubscribe,
            ),
            (_, []) if op == REACTION_KEY.name => {
                reaction::key(self.world, crate::player::reaction_key)
            }
            (_, [choice, key]) if op == REACTION_ACCEPT.name || op == REACTION_DECLINE.name => {
                reaction::answer(self.world, choice, key, op, crate::player::reaction_answer)
            }
            (_, [ticket]) if op == REACTION_STATUS.name => {
                reaction::result(self.world, ticket, crate::player::reaction_status)
            }
            (_, [ticket]) if op == REACTION_CANCEL.name => {
                reaction::result(self.world, ticket, crate::player::reaction_cancel)
            }
            ("capture", [options]) => {
                if self.pending.is_some() || self.reserved.is_some() {
                    return Err("A developer action is pending".into());
                }
                let pending = self
                    .capture
                    .as_ref()
                    .ok_or("Capture surface unavailable")?
                    .prepare_for(options.clone(), self.world)
                    .map_err(|e| e.to_string())?;
                let ticket = pending.ticket();
                self.reserved = Some(pending);
                Ok(json!(ticket))
            }
            ("captureStatus", [ticket]) => self
                .capture
                .as_ref()
                .ok_or("Capture surface unavailable")?
                .status(text(ticket)?)
                .map_err(|e| e.to_string()),
            ("ui", [request]) => self.ui.execute(
                crate::player::developer_surface(&self.identity, request),
                request,
                false,
            ),
            ("identity", []) => Ok(json!(self.identity)),
            ("objects", []) | ("objects", [_]) => {
                let kind = args.first().map(text).transpose()?;
                Ok(Value::Array(
                    self.objects
                        .values()
                        .filter(|o| kind.is_none_or(|k| o.handle["kind"] == k))
                        .map(|o| o.handle.clone())
                        .collect(),
                ))
            }
            ("select", [item]) => {
                let token = text(item.get("token").unwrap_or(item))?;
                let object = self
                    .objects
                    .get(token)
                    .ok_or("Object unavailable or replaced")?;
                self.selected = Some(token.into());
                Ok(object.handle.clone())
            }
            ("selected", []) => Ok(self.selected()?.handle.clone()),
            ("selectedItem", []) => {
                let handle = &self.selected()?.handle;
                if handle["kind"] != "item" {
                    return Err("Select an item first".into());
                }
                Ok(handle.clone())
            }
            ("snapshot", [item]) | ("snapshot", [item, _]) => {
                let token = text(&item["token"])?;
                let object = self.objects.get(token).ok_or("Expired object token")?;
                let mut properties = object.properties.clone();
                if let Some(fields) = args.get(1) {
                    let mut filtered = serde_json::Map::new();
                    for field in fields.as_array().ok_or("Expected a field list")? {
                        let field = text(field)?;
                        let value = properties
                            .get(field)
                            .ok_or_else(|| format!("Unavailable field {field}"))?;
                        filtered.insert(field.to_string(), value.clone());
                    }
                    properties = Value::Object(filtered);
                }
                self.sequence += 1;
                let snapshot = json!({"snapshot":self.sequence,"object":object.handle,"sample":object.stamp,"properties":properties});
                if self.snapshots.len() == 32 {
                    self.snapshots.pop_front();
                }
                self.snapshots.push_back(snapshot.clone());
                Ok(snapshot)
            }
            ("diff", [left, right]) => {
                let a = self.saved(left)?.clone();
                let b = self.saved(right)?.clone();
                self.compare(&a, &b)
            }
            ("mark", [label]) => {
                let token = self.selected.clone().unwrap_or_default();
                Ok(self.record("mark", &token, json!({"label":text(label)?}), Stamp::now()))
            }
            ("once", [event] | [event, _] | [event, _, _]) => {
                let event = text(event)?;
                if !matches!(event, "Drawn" | "Sheathed" | "Changed") {
                    return Err("Unknown transition".into());
                }
                let handle = self.selected()?.handle.clone();
                let key = (text(&handle["token"])?.to_owned(), event.to_owned());
                if self.watches.len() >= 16 && !self.watches.contains_key(&key) {
                    return Err("Too many pending transitions".into());
                }
                let label = args.get(2).map(text).transpose()?.map(str::to_owned);
                let fields = args.get(1).cloned();
                let mut params = vec![handle];
                params.extend(fields.clone());
                let before = self.execute("snapshot", &params)?;
                self.watches.insert(
                    key,
                    Watch {
                        before: before.clone(),
                        fields,
                        label,
                    },
                );
                Ok(before)
            }
            ("cancel", [token, event]) => Ok(json!(
                self.watches
                    .remove(&(text(token)?.into(), text(event)?.into()))
                    .is_some()
            )),
            ("selectUnique", [kind]) => {
                let objects = self.execute("objects", std::slice::from_ref(kind))?;
                let [only] = objects.as_array().unwrap().as_slice() else {
                    return Err("Expected a unique object. Select by token instead".into());
                };
                self.execute("select", std::slice::from_ref(only))
            }
            ("begin", [duration]) => {
                if self.window.is_some() {
                    return Err("An observation is already active".into());
                }
                let ms = duration
                    .as_u64()
                    .filter(|n| *n > 0 && *n <= MAX_WINDOW.as_millis() as u64)
                    .ok_or("Duration must be 1 to 10000 ms")?;
                let token = text(&self.selected()?.handle["token"])?.to_owned();
                let before = self.selected()?.properties.clone();
                let ticket = format!("{}-{}", self.identity.session, self.sequence + 1);
                self.record(
                    "ready",
                    &token,
                    json!({"ticket":ticket,"ms":ms,"scope":"semantic"}),
                    Stamp::now(),
                );
                self.window = Some(Window {
                    token,
                    ticket: ticket.clone(),
                    started: self.sequence,
                    deadline: Instant::now() + Duration::from_millis(ms),
                    samples: 0,
                    before,
                    changed: 0,
                    drops: self.dropped,
                });
                Ok(json!(ticket))
            }
            ("finish", [id]) => {
                let id = text(id)?;
                if self.window.as_ref().is_some_and(|w| w.ticket == id) {
                    return Ok(self.finish("requested"));
                }
                self.records
                    .iter()
                    .rev()
                    .find(|r| r["event"] == "finished" && r["details"]["ticket"] == id)
                    .cloned()
                    .ok_or_else(|| "Unknown observation ticket".into())
            }
            ("results", []) => Ok(self.recent()),
            ("results", [query]) => self.page(query),
            ("run", [id]) => {
                let id = text(id)?;
                if !gatekit_sdk::valid_package_id(id) {
                    return Err("Expected a package ID".into());
                }
                let target = crate::storage::Session::current()
                    .ok_or("No running session")?
                    .research_target(&self.identity.session, id)
                    .map_err(|e| e.to_string())?;
                Ok(json!(target))
            }
            ("run", [target, selector]) => {
                let target: ResearchTarget = serde_json::from_value(target.clone())
                    .map_err(|_| "Expected a run target for this package")?;
                if target.session != self.identity.session
                    || !gatekit_sdk::valid_package_id(&target.package)
                    || target.generation == 0
                    || target.world == 0
                    || target.revision.len() != 64
                    || !target.revision.bytes().all(|b| b.is_ascii_hexdigit())
                {
                    return Err("Invalid or expired research target".into());
                }
                let selector = selector
                    .as_f64()
                    .filter(|n| n.fract() == 0.0 && (1.0..=u32::MAX as f64).contains(n))
                    .and_then(|n| std::num::NonZeroU32::new(n as u32))
                    .ok_or("Expected a positive u32 selector")?;
                self.enqueue(op, Action::Run(target, selector))
            }
            #[cfg(windows)]
            ("consoleState", []) => crate::player::console_state(&self.identity),
            ("setConsole", [revision, open, ..]) if args.len() <= 3 => {
                let revision = revision.as_u64().ok_or("Expected a console revision")?;
                let open = open.as_bool().ok_or("Expected an open flag")?;
                let edit = args.get(2).map(ConsoleEdit::parse).transpose()?;
                if !open && edit.is_some() {
                    return Err("Cannot edit while closing".into());
                }
                self.enqueue(op, Action::Console(open, edit, revision))
            }
            ("submitConsole", [revision, mode]) => {
                let revision = revision.as_u64().ok_or("Expected a console revision")?;
                let preview = match mode.as_str() {
                    Some("preview") => true,
                    Some("run") => false,
                    _ => return Err("Expected run or preview".into()),
                };
                self.enqueue(op, Action::SubmitConsole(revision, preview))
            }
            ("reloadResponder", [target, image]) => {
                let id = text(target)?;
                let image = text(image)?;
                if !gatekit_sdk::valid_package_id(id) {
                    return Err("Expected a package ID".into());
                }
                if image != "installed"
                    && (image.len() != 64 || !image.bytes().all(|b| b.is_ascii_hexdigit()))
                {
                    return Err("Expected a responder SHA-256 or installed".into());
                }
                self.enqueue(op, Action::Responder(id.into(), image.to_ascii_lowercase()))
            }
            ("reload", [] | [_]) | ("reloadCatalog", [_]) => {
                let target = args.first().map(text).transpose()?;
                if target.is_some_and(|id| !gatekit_sdk::valid_package_id(id)) {
                    return Err("Expected a package ID".into());
                }
                let action = match (op, target) {
                    ("reloadCatalog", Some(id)) => Action::Catalog(id.into()),
                    _ => Action::Code(target.map(str::to_owned)),
                };
                self.enqueue(op, action)
            }
            _ => Err(format!("Invalid {op} arguments")),
        }
    }

    fn recent(&self) -> Value {
        let mut bytes = 0;
        let mut rows = self
            .records
            .iter()
            .rev()
            .take(PAGE_EVENTS)
            .take_while(|entry| {
                bytes += entry.to_string().len();
                bytes <= PAGE_BYTES
            })
            .cloned()
            .collect::<Vec<_>>();
        let omitted = self
            .records
            .iter()
            .rev()
            .nth(rows.len())
            .map(|row| &row["sequence"]);
        rows.reverse();
        json!({"identity":self.identity,"events":rows,"epoch":self.epoch,"omittedThrough":omitted,"dropped":self.dropped,"sequence":self.sequence,
            "world":self.world,"equipmentWorld":self.equipment_world})
    }

    fn page(&self, query: &Value) -> Result<Value, String> {
        let fields = query.as_object().ok_or("Expected a results cursor")?;
        if fields
            .keys()
            .any(|k| !matches!(k.as_str(), "epoch" | "after" | "through" | "event"))
        {
            return Err("Unknown results option".into());
        }
        if query["epoch"] != self.epoch {
            return Err("Missing or stale results epoch".into());
        }
        let after = query["after"]
            .as_u64()
            .ok_or("Expected a sequence number")?;
        let through = match query.get("through") {
            Some(end) => end.as_u64().ok_or("Expected an upper sequence bound")?,
            None => self.sequence,
        };
        let event = query.get("event").map(text).transpose()?;
        let after = after.max(self.epoch.saturating_sub(1));
        if after > through || through > self.sequence {
            return Err("Invalid results range".into());
        }

        let mut rows = Vec::new();
        let mut bytes = 0;
        let mut next = through;
        for row in &self.records {
            let sequence = row["sequence"].as_u64().unwrap();
            if sequence > through {
                break;
            }
            if sequence <= after
                || row["epoch"] != self.epoch
                || event.is_some_and(|name| row["event"] != name)
            {
                continue;
            }
            bytes += row.to_string().len();
            if rows.len() == PAGE_EVENTS || bytes > PAGE_BYTES {
                if rows.is_empty() {
                    return Err("Event exceeds the page limit".into());
                }
                next = sequence - 1;
                break;
            }
            rows.push(row);
        }
        Ok(
            json!({"identity":self.identity,"epoch":self.epoch,"world":self.world,
            "equipmentWorld":self.equipment_world,"sequence":self.sequence,"dropped":self.dropped,
            "events":rows,"through":through,"next":next,"more":next < through,
            "gap":after < through && after < self.evicted_through}),
        )
    }

    fn retire_world(&mut self, stamp: Stamp) {
        self.finish("world changed");
        self.epoch = self.sequence + 1;
        self.watches.clear();
        self.objects.clear();
        self.selected = None;
        self.retired_before = self.retired_before.max(stamp.issued);
        if self.equipment_world != 0 {
            // Equipment IDs are opaque. Remember recent retirements across
            // the entire bounded queue without assuming numeric ordering.
            if self.retired_worlds.len() == MAX_EVENTS {
                self.retired_worlds.pop_front();
            }
            self.retired_worlds.push_back(self.equipment_world);
            self.equipment_world = 0;
        }
    }
}

pub struct Inspector {
    state: Mutex<State>,
    live: bool,
    catalog: Option<&'static crate::player::CatalogService>,
    label: Option<Value>,
    label_changed: bool,
}

// The inspector receives lifecycle events asynchronously. Never pair an old
// selection with a new world, even if the same character UUID reappears.
fn controlled(
    world: u64,
    read: impl FnOnce() -> Result<Controlled, InApiError>,
) -> Result<Value, String> {
    if world == 0 {
        return Err(InApiError::NoWorld.to_string());
    }
    let hero = read().map_err(|e| e.to_string())?;
    if hero.world != world {
        return Err(InApiError::Stale.to_string());
    }
    Ok(controlled_json(hero))
}

fn controlled_json(hero: Controlled) -> Value {
    json!({
        "world": hero.world, "player": hero.player, "uuid": hero.uuid(),
        "instance": hero.instance.to_string(), "revision": hero.revision, "age_micros": hero.age_micros,
    })
}

fn health_json(h: Health) -> Value {
    json!({"current":h.current, "maximum":h.maximum,
        "revision":h.revision, "age_micros":h.age_micros})
}

fn position_json(p: Position) -> Value {
    json!({"x":p.x, "y":p.y, "z":p.z,
        "revision":p.revision, "age_micros":p.age_micros})
}

fn summary(
    world: u64,
    read: impl FnOnce() -> Result<Summary, InApiError>,
) -> Result<Value, String> {
    if world == 0 {
        return Err(InApiError::NoWorld.to_string());
    }
    let s = read().map_err(|e| e.to_string())?;
    if s.world != world || s.hero.is_ok_and(|hero| hero.world != world) {
        return Err(InApiError::Stale.to_string());
    }
    let error = |e: InApiError| json!({"error":e.as_str()});
    let mut result = json!({
        "world":world, "text":s.to_string(),
        "hero":s.hero.map_or_else(error, controlled_json),
        "health":s.health.map_or_else(error, health_json),
        "position":s.position.map_or_else(error, position_json),
    });
    result["nearby"] = match s.nearby {
        Ok(found) => {
            let truncated = found.truncated();
            let mut area = nearby_json(world, found.revision, found.age_micros, found.rows)?;
            area["radius_m"] = json!(SUMMARY_RADIUS);
            area["limit"] = json!(SUMMARY_LIMIT);
            area["total"] = json!(found.total);
            area["truncated"] = json!(truncated);
            area
        }
        Err(e) => error(e),
    };
    result["sections"] = s.sections.iter().map(section_json).collect();
    if let Some(e) = s.sections_error {
        result["sections_error"] = json!(e.as_str());
    }
    Ok(result)
}

fn section_json(row: &SummarySection) -> Value {
    let schema = &row.schema;
    let (owner, name) = schema.operation.rsplit_once('/').unwrap_or_default();
    let mut item = json!({
        "owner":owner, "name":name, "operation":schema.operation,
        "generation":schema.generation, "description":schema.description,
        "fair":schema.fair, "fields":extensions::layout(&schema.response),
        "token":row.token.to_string(), "revision":row.revision.to_string(),
        "age_micros":row.age_micros.to_string()
    });
    match row
        .value
        .as_deref()
        .map_err(|e| *e)
        .and_then(|v| extensions::decode(&schema.response, v).ok_or(InApiError::Internal))
    {
        Ok(value) => item["value"] = value,
        Err(e) => item["error"] = json!(e.as_str()),
    }
    item
}

// Summary supplies u64 numbers. Inspection also supports clients whose
// numeric representation cannot preserve every integer above 2^53.
fn exact_u64<'de, D: serde::Deserializer<'de>>(d: D) -> Result<u64, D::Error> {
    let value = Value::deserialize(d)?;
    value
        .as_u64()
        .or_else(|| value.as_str().and_then(decimal_id))
        .ok_or_else(|| serde::de::Error::custom("Expected a u64 or its canonical decimal string"))
}

// Accept a whole controlled result or nearby row. Only three fields identify
// the character. A previous position is never used to read a snapshot.
#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct JsonTarget {
    #[serde(deserialize_with = "exact_u64")]
    world: u64,
    uuid: String,
    instance: String,
    #[serde(default)]
    player: u32,
    #[serde(default, rename = "revision", deserialize_with = "exact_u64")]
    _revision: u64,
    #[serde(default, rename = "age_micros", deserialize_with = "exact_u64")]
    _age_micros: u64,
    #[serde(default, rename = "x")]
    _x: f32,
    #[serde(default, rename = "y")]
    _y: f32,
    #[serde(default, rename = "z")]
    _z: f32,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct JsonTicket {
    world: u64,
    id: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct JsonSessionId {
    world: u64,
    session: String,
    id: String,
}

impl JsonSessionId {
    fn parse(input: &Value) -> Result<(u64, u64, u64), String> {
        if !input.is_object() {
            return Err(InApiError::Invalid.to_string());
        }
        let item = Self::deserialize(input).map_err(|e| e.to_string())?;
        Ok((
            item.world,
            decimal_id(&item.session)
                .ok_or("Expected session as a canonical decimal u64 string")?,
            decimal_id(&item.id).ok_or("Expected id as a canonical decimal u64 string")?,
        ))
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct JsonPoint {
    x: f32,
    y: f32,
    z: f32,
    #[serde(default, rename = "revision", deserialize_with = "exact_u64")]
    _revision: u64,
    #[serde(default, rename = "age_micros", deserialize_with = "exact_u64")]
    _age_micros: u64,
}

#[derive(Deserialize)]
#[serde(untagged, deny_unknown_fields)]
enum JsonTargets {
    Explicit(Vec<JsonTarget>),
    Nearby {
        world: u64,
        #[serde(rename = "revision")]
        _revision: u64,
        #[serde(rename = "age_micros")]
        _age_micros: u64,
        characters: Vec<JsonTarget>,
        containers: Vec<JsonTarget>,
    },
}

// Validate typed arguments on the original bytes before converting to Value
// would lose duplicate keys. Both clients use the same argument declarations.
fn check_arguments(name: &str, bytes: &[u8], envelope: bool) -> serde_json::Result<()> {
    #[derive(Deserialize)]
    struct Call<T> {
        #[serde(rename = "op")]
        _op: String,
        #[serde(rename = "name")]
        _name: String,
        #[serde(rename = "args")]
        _args: T,
    }
    fn check<T: serde::de::DeserializeOwned>(
        bytes: &[u8],
        envelope: bool,
    ) -> serde_json::Result<()> {
        if envelope {
            serde_json::from_slice::<Call<T>>(bytes)?;
        } else {
            serde_json::from_slice::<T>(bytes)?;
        }
        Ok(())
    }
    if name == "inapi.invoke" {
        check::<(String, String, String, extensions::Input)>(bytes, envelope)
    } else if name == INSPECT.name {
        check::<inspection::Args>(bytes, envelope)
    } else if input::handles(name) {
        input::check(name, bytes, envelope)
    } else if name == UI_SURFACES.name || name == UI_KEY.name {
        check::<[(); 0]>(bytes, envelope)
    } else if name == UI_ACTIVATE.name {
        check::<(ui::Key, JsonTarget, JsonSessionId)>(bytes, envelope)
    } else if name == UI_REVEAL.name {
        check::<(ui::ItemKey, JsonTarget, JsonSessionId)>(bytes, envelope)
    } else if name == UI_MOVE_ITEM.name {
        check::<(ui::ItemKey, u32, u32, u32, JsonTarget, JsonSessionId)>(bytes, envelope)
    } else if name == UI_FIND.name {
        check::<[String; 3]>(bytes, envelope)
    } else if name == UI_CHILDREN.name {
        check::<(ui::Key, u32)>(bytes, envelope)
    } else if name == UI_ITEMS.name {
        check::<(ui::Key, String, u32)>(bytes, envelope)
    } else if name == UI_ITEM.name {
        check::<[ui::ItemKey; 1]>(bytes, envelope)
    } else if name == UI_READ.name || name == UI_TABS.name {
        check::<[ui::Key; 1]>(bytes, envelope)
    } else if name == VIEW.name {
        check::<[u32; 1]>(bytes, envelope)
    } else if name == NEARBY.name {
        check::<(JsonPoint, f32)>(bytes, envelope)
    } else if name == SPATIAL_SUBSCRIBE.name {
        check::<(JsonTarget, f32)>(bytes, envelope)
    } else if name == SNAPSHOTS.name {
        check::<[JsonTargets; 1]>(bytes, envelope)
    } else if name == OPEN.name {
        check::<[JsonTarget; 2]>(bytes, envelope)
    } else if name == OPEN_WITH.name {
        check::<(JsonTarget, JsonTarget, JsonSessionId)>(bytes, envelope)
    } else if name == OPEN_STATUS.name || name == OPEN_CANCEL.name {
        check::<[JsonTicket; 1]>(bytes, envelope)
    } else if name == REACTION_ACCEPT.name || name == REACTION_DECLINE.name {
        check::<(reaction::JsonChoice, JsonSessionId)>(bytes, envelope)
    } else if name == REACTION_NEXT.name || name == HEALTH_NEXT.name || name == SPATIAL_NEXT.name {
        check::<[stream::JsonCursor; 1]>(bytes, envelope)
    } else if name == REACTION_STATUS.name
        || name == REACTION_CANCEL.name
        || name == UI_STATUS.name
        || name == UI_CANCEL.name
        || name == REACTION_UNSUBSCRIBE.name
        || name == HEALTH_UNSUBSCRIBE.name
        || name == SPATIAL_UNSUBSCRIBE.name
    {
        check::<[JsonSessionId; 1]>(bytes, envelope)
    } else if OPERATIONS
        .iter()
        .any(|op| op.name == name && op.parameters == ["target"])
    {
        check::<[JsonTarget; 1]>(bytes, envelope)
    } else {
        Ok(())
    }
}

/// Decode a line from gatekit-dev before forwarding it as a JSON value.
/// Value alone would silently replace repeated keys, including the target.
pub fn parse_command(bytes: &[u8]) -> serde_json::Result<Value> {
    let command: Value = serde_json::from_slice(bytes)?;
    if matches!(command["op"].as_str(), Some("tasks" | "cancelTask")) {
        gatekit_session::inspector::tasks::validate_control(bytes)?;
    } else if matches!(
        command["op"].as_str(),
        Some("rust" | "preview" | "run-file" | "preview-file")
    ) {
        // A duplicate operation or source can turn a preview into a run.
        #[derive(Deserialize)]
        struct Submission {
            #[serde(rename = "op")]
            _op: String,
            #[serde(rename = "source")]
            _source: String,
        }
        serde_json::from_slice::<Submission>(bytes)?;
    } else if extension_stream::handles(&command) {
        serde_json::from_slice::<extension_stream::Request>(bytes)?;
    } else if (command["op"] == "call"
        || (command["op"] == "action" && command["name"] == "inapi.invoke"))
        && let Some(name) = command["name"].as_str()
    {
        check_arguments(name, bytes, true)?;
    } else if matches!(
        command["op"].as_str(),
        Some("healthWatch" | "healthUnwatch" | "spatialWatch" | "spatialUnwatch")
    ) {
        #[derive(Deserialize)]
        #[serde(tag = "op", rename_all = "camelCase", deny_unknown_fields)]
        enum Request {
            HealthWatch { target: JsonTarget },
            HealthUnwatch {},
            SpatialWatch { target: JsonTarget, radius: f64 },
            SpatialUnwatch {},
        }
        let target = match serde_json::from_slice(bytes)? {
            Request::HealthWatch { target } => target,
            Request::SpatialWatch { target, radius } => {
                checked_radius(radius).map_err(serde::de::Error::custom)?;
                target
            }
            Request::HealthUnwatch {} | Request::SpatialUnwatch {} => return Ok(command),
        };
        if !command["target"].is_object() {
            return Err(serde::de::Error::custom("Expected a character target"));
        }
        target.target().map_err(serde::de::Error::custom)?;
    } else if matches!(
        command["op"].as_str(),
        Some("openWatch" | "reactionWatch" | "activationWatch")
    ) {
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Watch<T> {
            #[serde(rename = "op")]
            _op: String,
            #[serde(rename = "ticket")]
            _ticket: T,
        }
        if command["op"] == "openWatch" {
            serde_json::from_slice::<Watch<JsonTicket>>(bytes)?;
            let _ = open_ticket(&command["ticket"]).map_err(serde::de::Error::custom)?;
        } else {
            serde_json::from_slice::<Watch<JsonSessionId>>(bytes)?;
            if command["op"] == "activationWatch" {
                let _ = activation::ticket(&command["ticket"]).map_err(serde::de::Error::custom)?;
            } else {
                let _ = reaction::ticket(&command["ticket"]).map_err(serde::de::Error::custom)?;
            }
        }
    }
    Ok(command)
}

fn decimal_id(value: &str) -> Option<u64> {
    value.parse::<u64>().ok().filter(|n| n.to_string() == value)
}

fn canonical_uuid(value: &str) -> Option<[u8; 16]> {
    let bytes = u128::from_str_radix(&value.replace('-', ""), 16)
        .ok()?
        .to_be_bytes();
    (gatekit_sdk::inapi::format_uuid(bytes) == value).then_some(bytes)
}

impl JsonTarget {
    fn target(self) -> Result<Target, String> {
        let instance = decimal_id(&self.instance)
            .ok_or("Expected instance as a canonical decimal u64 string")?;
        let uuid = canonical_uuid(&self.uuid).ok_or("Expected a canonical UUID")?;
        Ok(Target {
            world: self.world,
            uuid,
            instance,
        })
    }
}

fn open_key(
    world: u64,
    reserve: impl FnOnce() -> Result<OpenKey, InApiError>,
) -> Result<Value, String> {
    if world == 0 {
        return Err(InApiError::NoWorld.to_string());
    }
    let key = reserve().map_err(|e| e.to_string())?;
    if !key.valid() {
        return Err(InApiError::Unavailable.to_string());
    }
    if key.world != world {
        return Err(InApiError::Stale.to_string());
    }
    Ok(json!({"world": world, "session": key.session.to_string(), "id": key.id.to_string()}))
}

fn open_with(
    world: u64,
    hero: &Value,
    container: &Value,
    input: &Value,
    submit: impl FnOnce(OpenRequest, OpenKey) -> Result<OpenTicket, InApiError>,
) -> Result<Value, String> {
    let (key_world, session, id) = JsonSessionId::parse(input)?;
    let key = OpenKey {
        world: key_world,
        session,
        id,
    };
    if !key.valid() {
        return Err(InApiError::Invalid.to_string());
    }
    open(world, hero, container, |request| {
        if key.world != world {
            return Err(InApiError::Stale);
        }
        submit(request, key)
    })
}

fn open(
    world: u64,
    hero: &Value,
    container: &Value,
    submit: impl FnOnce(OpenRequest) -> Result<OpenTicket, InApiError>,
) -> Result<Value, String> {
    if !hero.is_object()
        || !container.is_object()
        || hero.get("player").is_none()
        || container.get("player").is_some()
    {
        return Err("Expected a controlled character with player and one container target".into());
    }
    let hero = JsonTarget::deserialize(hero).map_err(|e| e.to_string())?;
    let request = OpenRequest {
        player: hero.player,
        actor: hero.target()?,
        container: JsonTarget::deserialize(container)
            .map_err(|e| e.to_string())?
            .target()?,
    };
    // A late world notification must never let a stale action through.
    if world == 0 {
        return Err(InApiError::NoWorld.to_string());
    }
    request.validate().map_err(|e| e.to_string())?;
    if request.actor.world != world {
        return Err(InApiError::Stale.to_string());
    }
    let ticket = submit(request).map_err(|e| e.to_string())?;
    if !ticket.valid() || ticket.world != world {
        return Err(InApiError::Unavailable.to_string());
    }
    Ok(json!({"world": ticket.world, "id": ticket.id.to_string()}))
}

pub(crate) fn open_ticket(input: &Value) -> Result<OpenTicket, String> {
    if !input.is_object() {
        return Err("Expected an open ticket".into());
    }
    let ticket = JsonTicket::deserialize(input).map_err(|e| e.to_string())?;
    let id = decimal_id(&ticket.id).ok_or("Expected id as a canonical decimal u64 string")?;
    let ticket = OpenTicket {
        world: ticket.world,
        id,
    };
    ticket
        .valid()
        .then_some(ticket)
        .ok_or_else(|| InApiError::Invalid.to_string())
}

fn open_result(
    world: u64,
    input: &Value,
    observe: impl FnOnce(OpenTicket) -> Result<OpenStatus, InApiError>,
) -> Result<Value, String> {
    let ticket = open_ticket(input)?;
    if world == 0 {
        return Err(InApiError::NoWorld.to_string());
    }
    if ticket.world != world {
        return Err(InApiError::Stale.to_string());
    }
    open_json(observe(ticket).map_err(|e| e.to_string())?)
}

fn tri(value: u8) -> Option<bool> {
    match value {
        YES => Some(true),
        NO => Some(false),
        _ => None,
    }
}

pub(crate) fn open_json(status: OpenStatus) -> Result<Value, String> {
    if !status.valid() {
        return Err(InApiError::Unavailable.to_string());
    }
    Ok(json!({
        "state": status.state_name(),
        "reason": status.reason().map(InApiError::as_str),
        "dispatched": status.dispatched != 0, "answer": tri(status.answer),
        "world_seen": status.world_seen != 0, "ui_seen": status.ui_seen != 0,
        "world_now": tri(status.world_now), "ui_now": tri(status.ui_now),
        "dispatch_micros": status.dispatch_micros, "world_micros": status.world_micros,
        "ui_micros": status.ui_micros,
        "answer_micros": status.answer_micros,
        "world_sample_micros": status.world_sample_micros,
        "ui_sample_micros": status.ui_sample_micros,
    }))
}

fn character(
    world: u64,
    hero: &Value,
    read: impl FnOnce(Target) -> Result<Value, InApiError>,
) -> Result<Value, String> {
    if !hero.is_object() {
        return Err("Expected a controlled character or nearby character row".into());
    }
    let target = JsonTarget::deserialize(hero)
        .map_err(|e| e.to_string())?
        .target()?;
    if world == 0 {
        return Err(InApiError::NoWorld.to_string());
    }
    let result = read(target).map_err(|e| e.to_string())?;
    if target.world != world {
        return Err(InApiError::Stale.to_string());
    }
    Ok(result)
}

fn snapshot_json(s: Snapshot) -> Value {
    json!({"current":s.current, "maximum":s.maximum, "x":s.x, "y":s.y, "z":s.z,
        "revision":s.revision, "age_micros":s.age_micros})
}

fn target_json(target: Target) -> Value {
    json!({"world":target.world, "uuid":target.uuid(), "instance":target.instance.to_string()})
}

fn found_json(world: u64, row: &Found) -> Value {
    let mut item = target_json(row.target(world));
    item["x"] = json!(row.x);
    item["y"] = json!(row.y);
    item["z"] = json!(row.z);
    item
}

fn checked_radius(radius: f64) -> Result<f32, InApiError> {
    (radius >= 0.0 && (radius as f32).is_finite())
        .then_some(radius as f32)
        .ok_or(InApiError::Invalid)
}

fn nearby(
    world: u64,
    point: &Value,
    radius: &Value,
    read: impl FnOnce(Sphere) -> Result<Nearby, InApiError>,
) -> Result<Value, String> {
    if !point.is_object() {
        return Err("Expected a position object with x, y and z".into());
    }
    let p = JsonPoint::deserialize(point).map_err(|e| e.to_string())?;
    let radius = checked_radius(radius.as_f64().ok_or(InApiError::Invalid.as_str())?)
        .map_err(|e| e.to_string())?;
    let sphere = Sphere {
        x: p.x,
        y: p.y,
        z: p.z,
        radius,
    };
    if !sphere.valid() {
        return Err(InApiError::Invalid.to_string());
    }
    if world == 0 {
        return Err(InApiError::NoWorld.to_string());
    }
    let found = read(sphere).map_err(|e| e.to_string())?;
    if found.world != world {
        return Err(InApiError::Stale.to_string());
    }
    nearby_json(world, found.revision, found.age_micros, found.rows)
}

fn nearby_json(
    world: u64,
    revision: u64,
    age_micros: u64,
    rows: Vec<Found>,
) -> Result<Value, String> {
    let mut characters = Vec::new();
    let mut containers = Vec::new();
    for row in rows {
        let group = match row.kind {
            CHARACTER => &mut characters,
            CONTAINER => &mut containers,
            _ => return Err(InApiError::Unavailable.to_string()),
        };
        group.push(found_json(world, &row));
    }
    let mut result = json!({"world":world,"revision":revision,"age_micros":age_micros});
    result["characters"] = Value::Array(characters);
    result["containers"] = Value::Array(containers);
    Ok(result)
}

fn snapshots(
    world: u64,
    input: &Value,
    read: impl FnOnce(&[Target]) -> Result<Snapshots, InApiError>,
) -> Result<Value, String> {
    // Serde also accepts structs as positional arrays. Require named fields
    // for identity so a malformed tuple cannot select a different instance.
    let named = |value: &Value| {
        value
            .as_array()
            .is_some_and(|rows| rows.iter().all(Value::is_object))
    };
    if !named(input) && !(named(&input["characters"]) && named(&input["containers"])) {
        return Err("Expected an array of targets or a nearby result".into());
    }
    let targets = match JsonTargets::deserialize(input).map_err(|e| e.to_string())? {
        JsonTargets::Explicit(rows) => rows,
        JsonTargets::Nearby {
            world: saved,
            characters,
            containers,
            ..
        } => {
            if world != 0 && saved != world {
                return Err(InApiError::Stale.to_string());
            }
            if characters.len().saturating_add(containers.len()) > MAX_ROWS {
                return Err(InApiError::Capacity.to_string());
            }
            if characters
                .iter()
                .chain(&containers)
                .any(|row| row.world != saved)
            {
                return Err(InApiError::Invalid.to_string());
            }
            characters
        }
    };
    if targets.len() > MAX_ROWS {
        return Err(InApiError::Capacity.to_string());
    }
    let targets = targets
        .into_iter()
        .map(JsonTarget::target)
        .collect::<Result<Vec<_>, _>>()?;
    if world == 0 {
        return Err(InApiError::NoWorld.to_string());
    }
    let results = read(&targets).map_err(|e| e.to_string())?;
    if targets.len() != results.len() {
        return Err(InApiError::Unavailable.to_string());
    }
    let mut rows = Vec::with_capacity(targets.len());
    for (target, result) in targets.into_iter().zip(results) {
        let mut row = json!({"target":target_json(target)});
        match result {
            Ok(_) if target.world != world => return Err(InApiError::Stale.to_string()),
            Ok(snapshot) => row["snapshot"] = snapshot_json(snapshot),
            Err(error) => row["error"] = json!(error.as_str()),
        }
        rows.push(row);
    }
    let mut result = json!({});
    result["rows"] = Value::Array(rows);
    Ok(result)
}

fn inapi_help(args: &[Value], world: u64) -> Result<Value, String> {
    match args {
        [] => Ok(OPERATIONS
            .iter()
            .map(|op| description(op, world, false))
            .chain(extensions::list(world))
            .collect()),
        [name] => OPERATIONS
            .iter()
            .find(|op| name == op.name || name == op.name.trim_start_matches("inapi."))
            .map(|op| description(op, world, true))
            .map_or_else(|| extensions::help(name, None, world), Ok),
        [name, generation] if generation.is_u64() => {
            extensions::help(name, generation.as_u64(), world)
        }
        _ => Err("Expected [] or a single operation name".into()),
    }
}

fn details_command(op: &Operation) -> String {
    let short = op.name.trim_start_matches("inapi.");
    format!("{INAPI_HELP} [\"{short}\"]")
}

fn description(op: &Operation, world: u64, detailed: bool) -> Value {
    // Discovery never samples a character. An active world alone cannot
    // establish that its current selection is unambiguous and readable.
    let reason = (world == 0
        && !ui::available_without_world(op.name)
        && !input::available_without_world(op.name))
    .then_some(InApiError::NoWorld.as_str());
    let mut item = json!({
        "name": op.name, "kind": op.kind, "summary": op.summary,
        "parameters": op.parameters, "output_type": op.output_type,
        "source": "Host", "world": world, "available": reason.map(|_| false), "reason": reason,
    });
    if !detailed {
        item["details"] = json!(details_command(op));
        return item;
    }
    item["conditions"] = json!(op.conditions);
    item["result"] = json!(op.result);
    item["errors"] = json!(op.errors);
    item["platform"] = json!(op.platform);
    item["example"] = json!(op.example);
    item["console_example"] = json!(op.console_example);
    if let Some(script) = op.script {
        item["script"] = json!(script);
    }
    item["json"] = if input::handles(op.name) {
        let args = op
            .console_example
            .split_once(' ')
            .map_or("[]", |(_, args)| args);
        if let Ok(args) = serde_json::from_str::<Vec<Value>>(args) {
            item["gatekit_dev"] = json!({"op":"call","name":op.name,"args":args});
        }
        input::description()
    } else if ui::handles(op.name) {
        ui::description(op.name)
    } else if op.name.starts_with("inapi.ui.") {
        activation::description()
    } else if op.name == VIEW.name {
        view::description()
    } else if op.name.starts_with("inapi.combat.") {
        reaction::description(op)
    } else if op.name == HEALTH_SUBSCRIBE.name || op.name.starts_with("inapi.health.") {
        health::description(op)
    } else if op.name == SPATIAL_SUBSCRIBE.name || op.name.starts_with("inapi.spatial.") {
        spatial::description(op)
    } else if op.parameters == ["ticket"] || op.name == OPEN_KEY.name {
        json!({"id": "canonical decimal u64 string"})
    } else {
        json!({"uuid": "canonical UUID string", "instance": "canonical decimal u64 string"})
    };
    if op.name == OPEN.name || op.name == OPEN_WITH.name {
        item["json"]["id"] = json!("canonical decimal u64 string");
    }
    if op.name == OPEN_KEY.name || op.name == OPEN_WITH.name {
        item["json"]["session"] = json!("canonical decimal u64 string");
    }
    if op.name == SUMMARY.name {
        item["json"]["sections"] = json!(
            "Read text for a short overview. Each of hero, health, position and nearby contains the result or an error field. Pass hero to inapi.character.snapshot or inapi.inspect. Use nearby.characters and nearby.containers as saved rows. Check nearby.truncated before interpreting a missing target. Each mod entry in sections names its owner, operation and generation. Interpret value with description and fields or check error. Compare revision only within one world and token. age_micros measures time since publication. Section i64 and u64 values are decimal strings. Check sections_error before treating a missing entry as absent. For Capacity, start a fresh list with inapi.inspect [hero] and follow next."
        );
    } else if op.name == INSPECT.name {
        inspection::describe(&mut item);
    } else if op.name == NEARBY.name {
        item["position"] = json!(
            "Use x, y, z or paste a position result. Coordinates refer to the current level."
        );
    } else if op.name == SNAPSHOTS.name {
        item["target"] = json!(
            "Pass the whole nearby result, its characters array or an array of saved targets as the only argument."
        );
    } else if op.parameters.first() == Some(&"target") {
        item["target"] = json!(
            "Copy a controlled character, nearby character row or just its world, uuid and instance fields into the argument array."
        );
    }
    item["output_fields"] = fields_json(op.output_fields);
    item
}

fn fields_json(fields: &[gatekit_sdk::services::Field]) -> Value {
    fields
        .iter()
        .map(|field| {
            let ty = if field.array {
                format!("[{}; {}]", field.scalar, field.count)
            } else {
                field.scalar.to_owned()
            };
            json!({"name":field.name, "type":ty})
        })
        .collect()
}

pub(crate) fn commands(live: bool) -> impl Iterator<Item = &'static str> {
    const COMMANDS: &[&str] = &[
        "identity",
        "objects",
        "select",
        "selectUnique",
        "once",
        "cancel",
        "selected",
        "selectedItem",
        "snapshot",
        "diff",
        "mark",
        "begin",
        "finish",
        "results",
    ];
    const LIVE_COMMANDS: &[&str] = &[
        INAPI_HELP,
        "inapi.invoke",
        "tasks",
        "cancel-task",
        "ui",
        "reload",
        "reloadCatalog",
        "watchText",
        "consoleState",
        "setConsole",
        "submitConsole",
        "reloadResponder",
        "run",
        "capture",
        "captureStatus",
    ];
    COMMANDS
        .iter()
        .chain(if live { LIVE_COMMANDS } else { &[] })
        .copied()
        .chain(extension_stream::COMMANDS.into_iter().filter(move |_| live))
        .chain(OPERATIONS.iter().filter(move |_| live).map(|op| op.name))
}

impl Inspector {
    pub fn new(identity: Identity) -> Result<Self, String> {
        Self::create(identity, true)
    }

    /// Replay semantic observations without access to player actions.
    pub fn offline() -> Result<Self, String> {
        Self::create(
            Identity {
                profile: "offline".into(),
                session: "offline".into(),
                pid: 0,
                created: 0,
                image: String::new(),
                renderer: "fixture".into(),
                build: 0,
            },
            false,
        )
    }

    fn create(identity: Identity, live: bool) -> Result<Self, String> {
        let state = Mutex::new(State {
            watches: BTreeMap::new(),
            ui: crate::ui::console::Console::default(),
            capture: None,
            reserved: None,
            identity,
            world: 0,
            last_world: 0,
            epoch: 0,
            equipment_world: 0,
            retired_before: 0,
            retired_worlds: VecDeque::new(),
            sequence: 0,
            selected: None,
            objects: BTreeMap::new(),
            snapshots: VecDeque::new(),
            records: VecDeque::new(),
            evicted_through: 0,
            dropped: 0,
            window: None,
            trigger: None,
            pending: None,
        });
        Ok(Self {
            state,
            live,
            catalog: None,
            label: None,
            label_changed: false,
        })
    }

    pub(crate) fn bind_catalog(&mut self, service: &'static crate::player::CatalogService) {
        self.catalog = Some(service);
    }

    fn watch_text(&mut self, args: &[Value]) -> Result<Value, String> {
        if args.is_empty() {
            self.label_changed |= self.label.take().is_some();
            return Ok(json!({"watching":false}));
        }
        let [package, key] = args else {
            return Err("Expected [package, key] or []".into());
        };
        let package = text(package)?;
        let key = text(key)?;
        if !gatekit_sdk::valid_package_id(package)
            || key.contains('/')
            || key.split('.').any(str::is_empty)
        {
            return Err("Invalid catalog path".into());
        }
        let next = self
            .catalog
            .and_then(|s| s.preview(package, key))
            .ok_or("Catalog unavailable")?;
        self.publish_label(next);
        Ok(self.label.clone().unwrap())
    }

    fn publish_label(&mut self, mut next: Value) {
        if next.to_string().len() > MAX_BYTES {
            next.as_object_mut().unwrap().remove("text");
            next["status"] = "oversized".into();
        }
        if self.label.as_ref() != Some(&next) {
            self.event("catalogText", "", next.clone(), Stamp::now());
            self.label = Some(next);
            self.label_changed = true;
        }
    }

    /// A layer supplied by any package can replace the selected label.
    pub(crate) fn refresh_label(&mut self) {
        if let (Some(service), Some(label)) = (self.catalog, &self.label)
            && let Some(next) = service.preview(
                label["package"].as_str().unwrap(),
                label["key"].as_str().unwrap(),
            )
        {
            self.publish_label(next);
        }
    }

    pub(crate) fn take_label_change(&mut self) -> Option<Option<&Value>> {
        std::mem::take(&mut self.label_changed).then_some(self.label.as_ref())
    }

    pub(crate) fn bind_capture(
        &self,
        plan: &gatekit_session::Plan,
    ) -> Option<gatekit_session::capture::transport::commands::Controls> {
        {
            let state = self.state.lock().unwrap();
            if state.capture.is_some() || state.identity.session != plan.session {
                return None;
            }
        }
        // Open the renderer descriptor on the inspector worker only.
        let capture =
            gatekit_session::capture::transport::commands::Controls::connect(plan).ok()?;
        self.state.lock().unwrap().capture = Some(capture.clone());
        Some(capture)
    }

    /// The editor accepts a built-in name and an optional JSON array.
    /// Parse all arguments before reserving any UI, capture or reload work.
    pub fn line(&mut self, source: &str) -> Result<Value, String> {
        if source.len() > 16384 {
            return Err("Command too large".into());
        }
        let (name, params) = source
            .trim()
            .split_once(char::is_whitespace)
            .unwrap_or((source.trim(), "[]"));
        check_arguments(name, params.as_bytes(), false).map_err(|e| e.to_string())?;
        let args: Vec<Value> = serde_json::from_str(params).map_err(|e| e.to_string())?;
        self.call_for(name, &args, "console")
    }

    pub fn call(&mut self, name: &str, args: &[Value]) -> Result<Value, String> {
        self.call_for(name, args, "developer")
    }

    fn call_for(&mut self, name: &str, args: &[Value], owner: &str) -> Result<Value, String> {
        if name == "help" && args.is_empty() {
            return Ok(json!(commands(self.live).collect::<Vec<_>>()));
        }
        if !commands(self.live).any(|command| command == name) {
            return Err(format!("Unknown inspector command {name}"));
        }
        if name == "watchText" {
            return self.watch_text(args);
        }
        if input::handles(name) {
            let session = self.state.lock().unwrap().identity.created;
            return input::query(name, args, session, |key, bytes| {
                crate::player::input_query(owner, key, bytes)
            })
            .map_err(Into::into);
        }
        if ui::handles(name) {
            // The Inspector worker can await a UI observation. Release the
            // inspector state for other callbacks throughout that interval.
            let mut reply = ui::query(name, args, crate::player::ui_query)?;
            if name == UI_SURFACES.name {
                let [other_page, focus, modal, closing] =
                    crate::player::tab_page_busy().map(|n| n.to_string());
                reply["tab_page_busy"] = json!({ "other_page": other_page, "focus": focus, "modal": modal, "closing": closing });
            }
            if name == UI_ITEMS.name {
                let [submitted, waiting, contended, callback] =
                    crate::player::native_ui_busy().map(|n| n.to_string());
                reply["native_busy"] = json!({ "submitted": submitted, "waiting": waiting, "contended": contended, "callback": callback });
            }
            return Ok(reply);
        }
        let can_queue = self.state.lock().unwrap().pending.is_none();
        let mut result = self.state.lock().unwrap().execute_for(name, args, owner);
        if let Err(error) = self.state.lock().unwrap().ui.finish(result.is_ok()) {
            result = Err(error);
        }
        let reserved = self.state.lock().unwrap().reserved.take();
        if let Some(capture) = reserved
            && result.is_ok()
            && let Err(error) = capture.submit()
        {
            result = Err(error.to_string());
        }
        if can_queue && result.is_err() {
            self.cancel_pending();
        }
        result
    }

    fn cancel_pending(&self) {
        let mut state = self.state.lock().unwrap();
        if state.pending.as_ref().is_some_and(|r| !r.staged) {
            let ticket = state.pending.take().unwrap().ticket;
            state.record("cancelled", "", json!({"ticket":ticket}), Stamp::now());
        }
    }

    pub(crate) fn take_action(&self) -> Option<Action> {
        let mut state = self.state.lock().unwrap();
        let request = state.pending.as_mut()?;
        if std::mem::replace(&mut request.staged, true) {
            return None;
        }
        Some(request.action.clone())
    }

    pub(crate) fn finish_action(&self, result: Result<u64, String>) -> Value {
        let mut state = self.state.lock().unwrap();
        let Some(request) = state.pending.take() else {
            return Value::Null;
        };
        if let Action::Invoke(call) = request.action {
            return state.record(
                "extension",
                "",
                call.receipt(request.ticket, result),
                Stamp::now(),
            );
        }
        if let Action::Run(target, selector) = request.action {
            let mut details = json!({"ticket":request.ticket,"target":target,
                "selector":selector,"delivered":result.is_ok()});
            if let Err(e) = result {
                details["error"] = json!(e);
            }
            return state.record("run", "", details, Stamp::now());
        }
        let mut details = match result {
            Ok(revision) => json!({"ticket":request.ticket,"committed":true,"revision":revision}),
            Err(error) => json!({"ticket":request.ticket,"committed":false,"error":error}),
        };
        if let Action::Responder(target, image) = &request.action {
            details["target"] = json!(target);
            details["image"] = json!(image);
            #[cfg(windows)]
            if let Some((count, bytes)) = crate::player::retained_responders() {
                details["retained_images"] = json!(count);
                details["mapped_image_bytes"] = json!(bytes);
            }
        }
        let event = if matches!(
            request.action,
            Action::Console(..) | Action::SubmitConsole(..)
        ) {
            "consoleChanged"
        } else {
            "reload"
        };
        state.record(event, "", details, Stamp::now())
    }

    pub fn deadline(&self) -> Option<Instant> {
        self.state
            .lock()
            .unwrap()
            .window
            .as_ref()
            .map(|w| w.deadline)
    }

    pub fn expire(&self) {
        self.state.lock().unwrap().expire();
    }

    pub fn samples_dropped(&self, n: u64) {
        self.state.lock().unwrap().dropped += n;
    }

    pub fn event(&mut self, event: &str, token: &str, details: Value, stamp: Stamp) {
        let mut state = self.state.lock().unwrap();
        let record = state.record(event, token, details, stamp);
        if state.watches.is_empty() {
            return;
        }
        let Some(watch) = state.watches.remove(&(token.into(), event.into())) else {
            return;
        };
        // Only copied observations enter this path. An event may never issue
        // a reload, capture or input request on behalf of the developer.
        let mut args = vec![watch.before["object"].clone()];
        args.extend(watch.fields);
        let result = state.execute("snapshot", &args).and_then(|after| {
            // An armed observation owns its baseline even after the manual
            // snapshot history has rolled over.
            state.compare(&watch.before, &after)
        });
        match result {
            Ok(diff) => {
                if let Some(label) = watch.label {
                    state.record("mark", token, json!({"label":label}), stamp);
                }
                state.record(
                    "callback",
                    token,
                    json!({"result":record["sequence"],"diff":diff["sequence"]}),
                    stamp,
                );
            }
            Err(error) => {
                state.record("callback", token, json!({"error":error}), stamp);
            }
        }
    }

    pub(crate) fn fit(&mut self, world: u64, details: Value, stamp: Stamp) {
        let mut state = self.state.lock().unwrap();
        if world == 0 || world != state.world || stamp.issued <= state.retired_before {
            state.dropped += 1;
            return;
        }
        state.record("fit", "", details, stamp);
    }

    pub(crate) fn host(&mut self, kind: u32, generation: u64, value: u64, stamp: Stamp) {
        use gatekit_sdk::{WORLD_ENTER, WORLD_LEAVE};
        if kind == WORLD_ENTER {
            let mut state = self.state.lock().unwrap();
            if generation <= state.last_world {
                return;
            }
            // A client provider may observe equipment before the local
            // server qualifies. Preserve those tokens on the initial enter.
            if state.world != 0 {
                state.retire_world(stamp);
            }
            state.last_world = generation;
            state.epoch = state.sequence + 1;
            state.world = generation;
            state.record("world", "", json!({"generation":generation}), stamp);
        } else if kind == WORLD_LEAVE {
            let state = self.state.lock().unwrap();
            if generation == 0 || (generation <= state.last_world && generation != state.world) {
                return;
            }
        }
        self.event(
            "Host",
            "",
            json!({"kind":kind,"generation":generation,"value":value}),
            stamp,
        );
        if kind == WORLD_LEAVE {
            let mut state = self.state.lock().unwrap();
            state.retire_world(stamp);
            state.world = 0;
            state.last_world = generation;
            state.record("world", "", json!({"generation":0}), stamp);
        }
    }

    pub fn observe(&mut self, observation: Observation, stamp: Stamp) -> Result<String, String> {
        let Observation {
            kind,
            id,
            generation,
            properties,
        } = observation;
        if !properties.is_object()
            || properties.to_string().len() > MAX_BYTES
            || !transferable(&properties, 0)
            || [&kind, &id]
                .iter()
                .any(|s| s.is_empty() || s.len() > 96 || s.chars().any(char::is_control))
        {
            return Err("Invalid or oversized observation".into());
        }
        let mut state = self.state.lock().unwrap();
        state.expire();
        let old = state
            .objects
            .iter()
            .find(|(_, o)| o.handle["kind"] == kind && o.handle["id"] == id)
            .map(|(token, o)| (token.clone(), o.handle["generation"] == generation));
        let sample = state.stamp(stamp);
        let token = if let Some((token, true)) = &old {
            token.clone()
        } else {
            format!("{}:{}", state.identity.session, state.sequence)
        };
        if let Some((retired, false)) = old {
            state.watches.retain(|(token, _), _| token != &retired);
            state.objects.remove(&retired);
            if state.selected.as_deref() == Some(&retired) {
                state.selected = None;
            }
            if state.window.as_ref().is_some_and(|w| w.token == retired) {
                state.finish("instance replaced");
            }
            state.record("replaced", &retired, json!({"replacement":token}), stamp);
        }
        if state.objects.len() >= 128 && !state.objects.contains_key(&token) {
            state.dropped += 1;
            return Err("Observation inventory full".into());
        }
        let handle = json!({"token":token,"kind":kind,"id":id,"generation":generation});
        let previous = state.objects.insert(
            token.clone(),
            Object {
                handle,
                stamp: sample,
                properties: properties.clone(),
            },
        );
        let transition = previous.as_ref().and_then(|old| {
            let before = old.properties["drawn"].as_bool()?;
            let after = properties["drawn"].as_bool()?;
            (before != after).then_some(if after { "Drawn" } else { "Sheathed" })
        });
        let changed = previous.is_some_and(|o| o.properties != properties);
        if let Some(win) = &mut state.window
            && win.token == token
        {
            win.samples += 1;
            win.changed += u64::from(changed);
        }
        drop(state);
        if let Some(name) = transition {
            self.event(name, &token, properties.clone(), stamp);
        }
        if changed {
            self.event("Changed", &token, properties, stamp);
        }
        Ok(token)
    }

    fn retire(&mut self, kind: &str, id: &str, stamp: Stamp) {
        let mut state = self.state.lock().unwrap();
        let Some(token) = state
            .objects
            .iter()
            .find(|(_, o)| o.handle["kind"] == kind && o.handle["id"] == id)
            .map(|(token, _)| token.clone())
        else {
            return;
        };
        state.watches.retain(|(id, _), _| id != &token);
        state.objects.remove(&token);
        if state.selected.as_deref() == Some(&token) {
            state.selected = None;
        }
        if state.window.as_ref().is_some_and(|w| w.token == token) {
            state.finish("instance retired");
        }
        state.record("retired", &token, json!({"kind":kind,"id":id}), stamp);
    }

    pub fn withdraw(
        &mut self,
        rows: &[gatekit_sdk::equipment::withdraw::Withdrawal],
        stamp: Stamp,
    ) {
        for row in rows {
            let id = format!("{}:{}:{}:{}", row.subject, row.slot, row.view, row.camera);
            // Delayed notifications must never switch the active world or
            // revoke an object that subsequently reused the same slot.
            let current = {
                let state = self.state.lock().unwrap();
                state.equipment_world == row.world
                    && stamp.issued >= state.retired_before
                    && state.objects.values().any(|o| {
                        o.handle["kind"] == "item"
                            && o.handle["id"] == id
                            && o.handle["generation"] == row.generation
                            && o.properties["item"] == row.item
                    })
            };
            if current {
                for kind in ["model", "skeleton", "item"] {
                    self.retire(kind, &id, stamp);
                }
                let observed = self.state.lock().unwrap().objects.values().any(|o| {
                    o.handle["kind"] == "item" && o.properties["displayedActor"] == row.subject
                });
                if !observed {
                    self.retire("character", &row.subject.to_string(), stamp);
                }
            }
        }
    }

    /// Each view observes a slot on the displayed actor. Zero model or
    /// skeleton retires the corresponding handle. A partial batch cannot
    /// imply anything about actors that were not sampled.
    pub fn visibility(
        &mut self,
        items: &[gatekit_sdk::equipment::visibility::Observation],
        stamp: Stamp,
    ) {
        for item in items {
            {
                let mut state = self.state.lock().unwrap();
                if item.world == 0 || stamp.issued < state.retired_before {
                    continue;
                }
                if state.equipment_world != item.world {
                    if state.retired_worlds.contains(&item.world) {
                        continue;
                    }
                    if state.equipment_world != 0 {
                        state.retire_world(stamp);
                    }
                    state.equipment_world = item.world;
                    state.record(
                        "equipmentWorld",
                        "",
                        json!({"generation":item.world}),
                        stamp,
                    );
                }
            }
            let actor = item.subject.to_string();
            let id = format!("{}:{}:{}:{}", actor, item.slot, item.view, item.camera);
            let _ = self.observe(
                Observation {
                    kind: "character".into(),
                    id: actor.clone(),
                    generation: item.subject,
                    properties: json!({"displayedActor":item.subject}),
                },
                stamp,
            );
            let properties = json!({
                "displayedActor":item.subject,"slot":item.slot,"drawn":item.drawn!=0,"dialogue":item.dialogue!=0,
                "cinematic":item.cinematic!=0,"visible":item.visible!=0,"visual":item.model,"skeleton":item.skeleton,
                "item":item.item,"view":item.view,"camera":item.camera,"phase":"visibility"
            });
            let _ = self.observe(
                Observation {
                    kind: "item".into(),
                    id: id.clone(),
                    generation: item.generation,
                    properties,
                },
                stamp,
            );
            for (kind, instance) in [("model", item.model), ("skeleton", item.skeleton)] {
                if instance == 0 {
                    self.retire(kind, &id, stamp);
                } else {
                    let _ = self.observe(
                        Observation {
                            kind: kind.into(),
                            id: id.clone(),
                            generation: item.generation,
                            properties: json!({"instance":instance,"displayedActor":item.subject,
                            "slot":item.slot,"view":item.view,"camera":item.camera,"item":item.item,
                            "visible":item.visible!=0,"phase":"visibility"}),
                        },
                        stamp,
                    );
                }
            }
        }
    }

    pub(crate) fn revision(&self) -> (u64, u64, u64) {
        let state = self.state.lock().unwrap();
        (state.epoch, state.sequence, state.dropped)
    }

    pub(crate) fn world(&self) -> u64 {
        self.state.lock().unwrap().world
    }

    pub fn command(&mut self, request: Value) -> Result<Value, String> {
        match request["op"].as_str() {
            Some("call") => {
                let name = text(&request["name"])?;
                if input::handles(name)
                    && !request
                        .as_object()
                        .is_some_and(|m| m.len() == 3 && m.contains_key("args"))
                {
                    return Err("Expected op, name and args only".into());
                }
                let args = match request.get("args") {
                    None => &[][..],
                    Some(Value::Array(args)) => args.as_slice(),
                    _ => return Err("Expected an argument array".into()),
                };
                self.call(name, args)
            }
            Some("results") if request.as_object().is_some_and(|fields| fields.len() == 1) => {
                Ok(self.state.lock().unwrap().recent())
            }
            Some("results") => Err("Use call results with a cursor argument".into()),
            Some("identity") => Ok(json!(self.state.lock().unwrap().identity)),
            Some("selection") => {
                let mut state = self.state.lock().unwrap();
                let handle = state.selected()?.handle.clone();
                state.execute("snapshot", &[handle])
            }
            Some("arm") => {
                let mut state = self.state.lock().unwrap();
                let token = text(&request["token"])?;
                if !state.objects.contains_key(token) {
                    return Err("Observation target expired".into());
                }
                let event = text(&request["event"])?;
                if !matches!(event, "Drawn" | "Sheathed" | "Changed" | "mark") {
                    return Err("Unknown observation event".into());
                }
                let stamp = state.record("armed", token, json!({"event":event}), Stamp::now());
                state.trigger = Some(Trigger {
                    token: token.into(),
                    event: event.into(),
                    after: state.sequence,
                    dropped: state.dropped,
                    matched: None,
                });
                Ok(stamp)
            }
            Some("target") => {
                let state = self.state.lock().unwrap();
                let token = text(&request["token"])?;
                let mut result =
                    json!({"current":state.objects.contains_key(token),"sequence":state.sequence});
                if let Some(trigger) = &state.trigger
                    && trigger.token == token
                {
                    result["after"] = json!(trigger.after);
                    result["dropped"] = json!(state.dropped - trigger.dropped);
                    if let Some(event) = &trigger.matched {
                        result["matched"] = event.clone();
                    }
                }
                Ok(result)
            }
            Some("disarm") => {
                self.state.lock().unwrap().trigger = None;
                Ok(json!(true))
            }
            Some("disconnect") => {
                self.disconnect();
                Ok(json!(true))
            }
            Some("evidence") => {
                let token = text(&request["token"])?;
                let details = &request["details"];
                if !details.is_object()
                    || details.to_string().len() > MAX_BYTES
                    || !transferable(details, 0)
                {
                    return Err("Invalid evidence summary".into());
                }
                let mut state = self.state.lock().unwrap();
                if !state.objects.contains_key(token) {
                    return Err("Evidence target expired".into());
                }
                Ok(state.record("external", token, details.clone(), Stamp::now()))
            }
            _ => Err("Unknown developer command".into()),
        }
    }

    pub fn disconnect(&mut self) {
        if self.live {
            crate::player::reaction_disconnect("developer");
            crate::player::health_disconnect("developer");
            crate::player::spatial_disconnect("developer");
        }
        self.label_changed |= self.label.take().is_some();
        let mut state = self.state.lock().unwrap();
        if let Some(controls) = &state.capture {
            controls.revoke();
        }
        state.trigger = None;
        state.ui = Default::default();
        state.watches.clear();
        state.finish("external client disconnected");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gatekit_sdk::equipment::visibility::Observation as Equipment;

    fn session() -> Inspector {
        Inspector::new(Identity {
            profile: "fixture".into(),
            session: "a".repeat(32),
            renderer: "dx11".into(),
            image: "b".repeat(64),
            created: u64::MAX - 3,
            pid: 937,
            build: 27290467,
        })
        .unwrap()
    }

    #[test]
    fn results_bind_issue_time_to_the_live_player_even_after_late_delivery() {
        let mut s = session();
        let mut earlier = Stamp::now();
        earlier.qpc_100ns = 100;
        let mut later = earlier;
        later.qpc_100ns = 200;
        s.event("second", "", json!({}), later);
        s.event("first", "", json!({}), earlier);
        let result = s.command(json!({"op":"results"})).unwrap();
        assert_eq!(
            result["identity"],
            s.command(json!({"op":"identity"})).unwrap()
        );
        assert_eq!(result["events"][0]["qpc_100ns"], 200);
        assert_eq!(result["events"][1]["qpc_100ns"], 100);
        assert_eq!(s.line("results").unwrap(), result);
        let mut replay = Inspector::offline().unwrap();
        replay.event("first", "", json!({}), earlier);
        assert!(
            replay.line("results").unwrap()["events"][0]
                .get("qpc_100ns")
                .is_none()
        );
    }

    fn bow() -> Equipment {
        Equipment {
            world: 1,
            subject: 2,
            item: u64::MAX,
            model: 4,
            skeleton: 5,
            generation: u64::MAX - 1,
            camera: 7,
            slot: 2,
            view: 0,
            drawn: 0,
            cinematic: 0,
            dialogue: 0,
            visible: 1,
            proposal: 0,
        }
    }

    #[test]
    fn results_page_filters_before_limiting_and_expires_with_the_world() {
        let mut s = session();
        s.host(gatekit_sdk::WORLD_ENTER, 7, 1, Stamp::now());
        let start = s.line("results").unwrap();
        s.fit(7, json!({"revision":1}), Stamp::now());
        for _ in 0..17 {
            s.line(r#"mark ["later"]"#).unwrap();
        }
        let recent = s.line("results").unwrap();
        assert!(
            recent["events"]
                .as_array()
                .unwrap()
                .iter()
                .all(|e| e["event"] == "mark")
        );
        let mut query = json!({"epoch":start["epoch"],"after":start["sequence"],"event":"fit"});
        let page = s
            .command(json!({"op":"call","name":"results","args":[query]}))
            .unwrap();
        assert_eq!(page["events"].as_array().unwrap().len(), 1);
        assert_eq!(page["events"][0]["details"]["revision"], 1);
        assert_eq!(page["next"], recent["sequence"]);
        assert_eq!(page["gap"], false);
        assert_eq!(s.line("results").unwrap(), recent);

        s.host(gatekit_sdk::WORLD_ENTER, 8, 1, Stamp::now());
        s.fit(8, json!({"revision":2}), Stamp::now());
        assert!(s.call("results", std::slice::from_ref(&query)).is_err());
        query["epoch"] = s.line("results").unwrap()["epoch"].clone();
        query["after"] = json!(0);
        let page = s.call("results", std::slice::from_ref(&query)).unwrap();
        assert_eq!(page["events"].as_array().unwrap().len(), 1);
        assert_eq!(page["events"][0]["details"]["revision"], 2);
        query.as_object_mut().unwrap().remove("event");
        let all = s.call("results", &[query]).unwrap();
        let rows = all["events"].as_array().unwrap();
        assert_eq!(rows.len(), 3);
        assert!(
            rows.iter()
                .all(|e| e["epoch"] == all["epoch"] && e["world"] == 8)
        );
    }

    #[test]
    fn results_pages_cover_a_fixed_interval_once_under_both_limits() {
        for padding in [0, 4000] {
            let mut s = session();
            for _ in 0..17 {
                s.event(
                    "Changed",
                    "",
                    json!({"text":"a".repeat(padding)}),
                    Stamp::now(),
                );
            }
            let mut query = json!({"epoch":0,"after":0});
            let mut sequences = Vec::new();
            loop {
                let page = s.call("results", std::slice::from_ref(&query)).unwrap();
                let rows = page["events"].as_array().unwrap();
                assert!(rows.len() <= PAGE_EVENTS);
                assert!(rows.iter().map(|row| row.to_string().len()).sum::<usize>() <= PAGE_BYTES);
                if sequences.is_empty() {
                    assert_eq!(rows.len() == PAGE_EVENTS, padding == 0);
                    s.event("Changed", "", json!({}), Stamp::now());
                }
                sequences.extend(rows.iter().map(|row| row["sequence"].as_u64().unwrap()));
                assert_eq!(page["through"], 17);
                assert!(page["next"].as_u64().unwrap() > query["after"].as_u64().unwrap());
                if page["more"] == false {
                    assert_eq!(page["next"], page["through"]);
                    break;
                }
                query["after"] = page["next"].clone();
                query["through"] = page["through"].clone();
            }
            assert_eq!(sequences, (1_u64..=17).collect::<Vec<_>>());
        }
    }

    #[test]
    fn results_page_excludes_the_retiring_worlds_final_observation() {
        let mut s = session();
        s.host(gatekit_sdk::WORLD_ENTER, 7, 1, Stamp::now());
        s.visibility(&[bow()], Stamp::now());
        s.line(r#"selectUnique ["item"]"#).unwrap();
        let ticket = s.line("begin [10000]").unwrap();
        let old = s.line("results").unwrap();
        s.host(gatekit_sdk::WORLD_LEAVE, 7, 0, Stamp::now());
        let finished = s.call("finish", &[ticket]).unwrap();
        assert_eq!(finished["epoch"], old["epoch"]);
        let current = s.line("results").unwrap();
        let page = s
            .call("results", &[json!({"epoch":current["epoch"],"after":0})])
            .unwrap();
        let rows = page["events"].as_array().unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0]["event"], "world");
        assert_eq!(rows[0]["world"], 0);
    }

    #[test]
    fn results_page_distinguishes_eviction_from_sample_sequence_numbers() {
        let mut s = session();
        s.visibility(&[bow()], Stamp::now());
        for _ in 0..MAX_EVENTS {
            s.line(r#"mark ["later"]"#).unwrap();
        }
        s.samples_dropped(2);
        let lost = s
            .line(r#"results [{"epoch":0,"after":0,"event":"equipmentWorld"}]"#)
            .unwrap();
        assert_eq!(lost["gap"], true);
        assert_eq!(lost["events"], json!([]));
        assert_eq!(lost["next"], lost["through"]);
        let page = s.line(r#"results [{"epoch":0,"after":1}]"#).unwrap();
        assert!(page["events"][0]["sequence"].as_u64().unwrap() > 2);
        assert_eq!(page["gap"], false);
        assert_eq!(page["dropped"], 2);
    }

    #[test]
    fn results_page_rejects_invalid_cursors_and_filters() {
        let mut s = session();
        s.line(r#"mark ["first"]"#).unwrap();
        for query in [
            json!({"after":0}),
            json!({"epoch":0}),
            json!({"epoch":0,"after":2}),
            json!({"epoch":0,"after":1,"through":0}),
            json!({"epoch":0,"after":0,"through":2}),
            json!({"epoch":0,"after":0,"event":""}),
            json!({"epoch":0,"after":0,"events":["fit"]}),
        ] {
            assert!(s.call("results", &[query]).is_err());
        }
        assert!(
            s.command(json!({"op":"results","epoch":0,"after":0}))
                .is_err()
        );
    }

    #[test]
    fn fit_receipts_cannot_cross_a_world_boundary() {
        use gatekit_sdk::{WORLD_ENTER, WORLD_LEAVE};
        let mut s = session();
        s.host(WORLD_ENTER, 7, 1, Stamp::now());
        let old = Stamp::now();
        s.host(WORLD_LEAVE, 7, 0, Stamp::now());
        s.host(WORLD_ENTER, 8, 1, Stamp::now());
        s.fit(7, json!({"revision":3}), Stamp::now());
        s.fit(8, json!({"revision":4}), old);
        s.fit(8, json!({"revision":5}), Stamp::now());
        let report = s.command(json!({"op":"results"})).unwrap();
        let fits = report["events"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|event| event["event"] == "fit")
            .collect::<Vec<_>>();
        assert_eq!(fits.len(), 1);
        assert_eq!(fits[0]["world"], 8);
        assert_eq!(fits[0]["details"]["revision"], 5);
        assert_eq!(report["dropped"], 2);
    }

    #[test]
    fn local_host_and_equipment_generations_are_independent() {
        use gatekit_sdk::{WORLD_ENTER, WORLD_LEAVE, equipment::withdraw::Withdrawal};
        let mut s = session();
        let old = Equipment { world: 91, ..bow() };
        let new = Equipment { world: 6, ..old };
        s.visibility(&[old], Stamp::now());
        let token = s.call("selectUnique", &[json!("item")]).unwrap()["token"].clone();
        s.host(WORLD_ENTER, 7, 1, Stamp::now());
        assert_eq!(s.line("selectedItem").unwrap()["token"], token);
        let report = s.command(json!({"op":"results"})).unwrap();
        assert_eq!(report["world"], 7);
        assert_eq!(report["equipmentWorld"], 91);
        let delayed = Stamp::now();
        s.host(WORLD_LEAVE, 7, 0, Stamp::now());
        s.visibility(&[old], Stamp::now());
        s.visibility(&[new], delayed);
        assert_eq!(s.line("objects").unwrap().as_array().unwrap().len(), 0);
        s.visibility(&[new], Stamp::now());
        s.host(WORLD_ENTER, 8, 1, Stamp::now());
        s.host(WORLD_LEAVE, 7, 0, Stamp::now());
        s.host(WORLD_ENTER, 7, 1, Stamp::now());
        s.withdraw(&[Withdrawal::from(&old)], Stamp::now());
        s.visibility(&[old], Stamp::now());
        assert_eq!(
            s.call("objects", &[json!("item")])
                .unwrap()
                .as_array()
                .unwrap()
                .len(),
            1
        );
        assert_ne!(
            s.call("objects", &[json!("item")]).unwrap()[0]["token"],
            token
        );
        let report = s.command(json!({"op":"results"})).unwrap();
        assert_eq!(report["world"], 8);
        assert_eq!(report["equipmentWorld"], 6);
        s.withdraw(&[Withdrawal::from(&new)], Stamp::now());
        assert_eq!(s.line("objects").unwrap().as_array().unwrap().len(), 0);
        s.host(WORLD_LEAVE, 8, 0, Stamp::now());
        s.host(WORLD_ENTER, 8, 1, Stamp::now());
        s.visibility(&[new], Stamp::now());
        let report = s.command(json!({"op":"results"})).unwrap();
        assert_eq!(report["world"], 0);
        assert_eq!(report["equipmentWorld"], 0);
    }

    #[test]
    fn withdrawal_expires_only_the_sampled_instance() {
        use gatekit_sdk::equipment::withdraw::Withdrawal;
        let mut s = session();
        let old = bow();
        let other = Equipment { camera: 9, ..old };
        let new = Equipment {
            generation: 7,
            ..old
        };
        s.visibility(&[old, other], Stamp::now());
        s.visibility(&[new], Stamp::now());
        s.withdraw(
            &[
                Withdrawal::from(&old),
                Withdrawal {
                    world: 2,
                    ..Withdrawal::from(&new)
                },
                Withdrawal {
                    item: 8,
                    ..Withdrawal::from(&new)
                },
            ],
            Stamp::now(),
        );
        assert_eq!(
            s.call("objects", &[json!("item")])
                .unwrap()
                .as_array()
                .unwrap()
                .len(),
            2
        );
        s.withdraw(&[Withdrawal::from(&other)], Stamp::now());
        for kind in ["item", "model", "skeleton", "character"] {
            assert_eq!(
                s.call("objects", &[json!(kind)])
                    .unwrap()
                    .as_array()
                    .unwrap()
                    .len(),
                1
            );
        }
        s.call("selectUnique", &[json!("item")]).unwrap();
        s.withdraw(&[Withdrawal::from(&new)], Stamp::now());
        for kind in ["item", "model", "skeleton", "character"] {
            assert_eq!(
                s.call("objects", &[json!(kind)])
                    .unwrap()
                    .as_array()
                    .unwrap()
                    .len(),
                0
            );
        }
        assert!(s.state.lock().unwrap().selected.is_none());
    }

    #[test]
    fn selected_item_keeps_exact_ids_and_one_shot_snapshot() {
        let mut s = session();
        let mut row = bow();
        s.visibility(&[row], Stamp::now());
        let item = s.call("selectUnique", &[json!("item")]).unwrap();
        let token = item["token"].clone();
        assert_eq!(item["generation"], row.generation);
        assert_eq!(s.line("identity").unwrap()["created"], u64::MAX - 3);
        let snapshot = s.command(json!({"op":"selection"})).unwrap();
        assert_eq!(snapshot["properties"]["item"], u64::MAX);
        assert_eq!(
            s.call("objects", &[json!("skeleton")])
                .unwrap()
                .as_array()
                .unwrap()
                .len(),
            1
        );
        s.call("mark", &[json!("Bow sheathed")]).unwrap();
        s.line(r#"once ["Drawn",["drawn","visual"],"Bow drawn"]"#)
            .unwrap();
        for _ in 0..33 {
            s.call("snapshot", std::slice::from_ref(&item)).unwrap();
        }
        let ticket = s.line("begin [10000]").unwrap();
        assert!(s.line("begin [100]").is_err());
        s.command(json!({"op":"arm","token":token,"event":"Drawn"}))
            .unwrap();
        s.call("selectUnique", &[json!("character")]).unwrap();
        row.drawn = 1;
        let mut stamp = Stamp::now();
        stamp.frame = Some(41);
        s.visibility(&[row], stamp);
        let diff = |s: &mut Inspector| {
            s.line("results").unwrap()["events"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|r| r["event"] == "diff")
                .cloned()
                .collect::<Vec<_>>()
        };
        let [delta] = diff(&mut s)
            .try_into()
            .unwrap_or_else(|_: Vec<Value>| panic!("Expected exactly one diff"));
        assert_eq!(
            delta["details"]["changes"],
            json!([{"field":"drawn","before":false,"after":true}])
        );
        row.drawn = 0;
        s.visibility(&[row], Stamp::now());
        row.drawn = 1;
        s.visibility(&[row], Stamp::now());
        assert_eq!(diff(&mut s), [delta]);
        s.samples_dropped(4);
        let target = s.command(json!({"op":"target","token":token})).unwrap();
        assert_eq!(target["matched"]["frame"], 41);
        assert_eq!(target["dropped"], 4);
        let finished = s.call("finish", std::slice::from_ref(&ticket)).unwrap();
        assert_eq!(finished["details"]["samples"], 3);
        assert_eq!(finished["details"]["changes"], 3);
        assert_eq!(finished["details"]["finalChangedFields"], json!(["drawn"]));
        assert!(
            s.line("results").unwrap()["events"]
                .as_array()
                .unwrap()
                .iter()
                .any(|e| e["event"] == "mark"
                    && e["details"]["label"] == "Bow drawn"
                    && e["token"] == token)
        );
        assert_eq!(finished["details"]["coverage"], "gaps");
        assert_eq!(
            finished,
            s.call("finish", std::slice::from_ref(&ticket)).unwrap()
        );
        assert!(
            s.command(json!({"op":"evidence","token":token,"details":{"bad":null}}))
                .is_err()
        );
        s.command(json!({"op":"evidence","token":token,"details":{"source":"fixture"}}))
            .unwrap();
        assert_eq!(
            s.line("results").unwrap()["events"]
                .as_array()
                .unwrap()
                .last()
                .unwrap()["details"]["source"],
            "fixture"
        );
    }

    #[test]
    fn replacement_and_world_expiry_reject_stale_tokens_and_results() {
        let mut s = session();
        s.host(gatekit_sdk::WORLD_ENTER, 1, 1, Stamp::now());
        let mut row = bow();
        s.visibility(&[row], Stamp::now());
        let item = s.call("selectUnique", &[json!("item")]).unwrap();
        let first = s.call("snapshot", std::slice::from_ref(&item)).unwrap();
        let t = s.line("begin [10000]").unwrap();
        s.call("once", &[json!("Drawn")]).unwrap();
        row.generation = 8;
        row.model = 12;
        row.skeleton = 0;
        row.drawn = 1;
        s.visibility(&[row], Stamp::now());
        assert_eq!(
            s.call("objects", &[json!("skeleton")])
                .unwrap()
                .as_array()
                .unwrap()
                .len(),
            0
        );
        assert!(s.line("selected").is_err());
        assert!(s.call("snapshot", std::slice::from_ref(&item)).is_err());
        let new_item = s.call("objects", &[json!("item")]).unwrap()[0].clone();
        let new_snapshot = s.call("snapshot", &[new_item]).unwrap();
        assert!(s.call("diff", &[first, new_snapshot]).is_err());
        assert!(s.state.lock().unwrap().watches.is_empty());
        assert_eq!(
            s.call("finish", &[t]).unwrap()["details"]["reason"],
            "instance replaced"
        );
        assert!(
            s.command(json!({"op":"evidence","token":item["token"],"details":{"source":"late"}}))
                .is_err()
        );
        s.call("selectUnique", &[json!("model")]).unwrap();
        let t = s.line("begin [10000]").unwrap();
        s.host(gatekit_sdk::WORLD_ENTER, 2, 1, Stamp::now());
        assert_eq!(s.line("objects").unwrap().as_array().unwrap().len(), 0);
        assert_eq!(
            s.call("finish", &[t]).unwrap()["details"]["reason"],
            "world changed"
        );
    }

    #[test]
    fn timeout_disconnect_and_budget_failures_keep_inspection_usable() {
        let mut s = session();
        s.visibility(&[bow()], Stamp::now());
        s.call("selectUnique", &[json!("character")]).unwrap();
        for bad in [
            "begin [0]",
            "begin [10001]",
            "begin [1] trailing",
            "rawRead [0]",
        ] {
            assert!(s.line(bad).is_err());
        }
        assert!(s.line(&"x".repeat(16385)).is_err());
        let t = s.line("begin [10000]").unwrap();
        s.state.lock().unwrap().window.as_mut().unwrap().deadline = Instant::now();
        s.expire();
        assert_eq!(
            s.call("finish", &[t]).unwrap()["details"]["reason"],
            "deadline"
        );
        let t = s.line("begin [10000]").unwrap();
        s.call("once", &[json!("Drawn")]).unwrap();
        s.command(json!({"op":"disconnect"})).unwrap();
        s.visibility(&[Equipment { drawn: 1, ..bow() }], Stamp::now());
        assert!(s.state.lock().unwrap().watches.is_empty());
        assert!(s.deadline().is_none());
        assert_eq!(
            s.call("finish", &[t]).unwrap()["details"]["reason"],
            "external client disconnected"
        );
    }

    #[test]
    fn inapi_discovery_and_calls_share_the_live_panel_and_tools_contract() {
        let mut s = session();
        let names = s.line("help").unwrap();
        let mut replay = Inspector::offline().unwrap();
        let offline = replay.line("help").unwrap();
        for name in std::iter::once(INAPI_HELP).chain(OPERATIONS.iter().map(|op| op.name)) {
            assert_eq!(
                names
                    .as_array()
                    .unwrap()
                    .iter()
                    .filter(|n| *n == name)
                    .count(),
                1
            );
            assert!(!offline.as_array().unwrap().contains(&json!(name)));
            assert!(replay.line(name).is_err());
        }
        let list = s.line("inapi.help").unwrap();
        assert_eq!(list.as_array().unwrap().len(), OPERATIONS.len());
        for op in [
            OPEN,
            OPEN_WITH,
            REACTION_ACCEPT,
            REACTION_DECLINE,
            UI_ACTIVATE,
            UI_REVEAL,
            UI_MOVE_ITEM,
        ] {
            let action = list
                .as_array()
                .unwrap()
                .iter()
                .find(|item| item["name"] == op.name)
                .unwrap();
            assert_eq!(action["kind"], "Fair");
            let details = s.line(action["details"].as_str().unwrap()).unwrap();
            assert_eq!(details["json"]["id"], "canonical decimal u64 string");
        }
        for op in [OPEN_KEY, OPEN_WITH] {
            let details = s.call(INAPI_HELP, &[json!(op.name)]).unwrap();
            assert_eq!(details["json"]["session"], "canonical decimal u64 string");
            assert_eq!(details["json"]["id"], "canonical decimal u64 string");
        }
        for op in [REACTIONS, REACTION_ACCEPT, REACTION_DECLINE] {
            let details = s.call(INAPI_HELP, &[json!(op.name)]).unwrap();
            for field in ["session", "question", "option"] {
                assert_eq!(details["json"][field], "canonical decimal u64 string");
            }
        }
        let offer = s.line(r#"inapi.help ["combat.reactions"]"#).unwrap();
        for (op, command) in [
            (HEALTH_SUBSCRIBE, "healthWatch"),
            (HEALTH_NEXT, "healthWatch"),
            (SPATIAL_SUBSCRIBE, "spatialWatch"),
            (SPATIAL_NEXT, "spatialWatch"),
        ] {
            let details = s.call(INAPI_HELP, &[json!(op.name)]).unwrap();
            for field in ["id", "session", "position"] {
                assert_eq!(details["json"][field], "canonical decimal u64 string");
            }
            assert!(details["json"]["event"].as_str().unwrap().contains("Gap"));
            assert!(
                details["json"]["gatekit-dev"]
                    .as_str()
                    .unwrap()
                    .contains(command)
            );
        }
        for op in [REACTION_SUBSCRIBE, REACTION_NEXT] {
            let details = s.call(INAPI_HELP, &[json!(op.name)]).unwrap();
            assert_eq!(details["json"]["position"], "canonical decimal u64 string");
            assert_eq!(details["json"]["cost"], offer["json"]["cost"]);
            assert!(details["json"]["event"].as_str().unwrap().contains("Gap"));
        }
        for (field, term) in [
            ("definition", "action"),
            ("cost", "cost_state"),
            ("available", "can_decline"),
        ] {
            assert!(offer["json"][field].as_str().unwrap().contains(term));
        }
        let status = s.line(r#"inapi.help ["combat.status"]"#).unwrap();
        assert!(
            status["json"]["actual_action"]
                .as_str()
                .unwrap()
                .contains("attack_id")
        );
        assert!(
            status["json"]["expected_cost"]
                .as_str()
                .unwrap()
                .contains("spent")
        );
        assert!(
            s.line(r#"inapi.help ["open.status"]"#).unwrap()["result"]
                .as_str()
                .unwrap()
                .contains("UnknownCompletion")
        );
        for (item, op) in list.as_array().unwrap().iter().zip(OPERATIONS) {
            assert_eq!(item["name"], op.name);
            assert_eq!(item["kind"], op.kind);
            assert_eq!(item["summary"], op.summary);
            let details = s.line(item["details"].as_str().unwrap()).unwrap();
            assert_eq!(
                details,
                s.command(json!({"op":"call","name":INAPI_HELP,"args":[op.name]}))
                    .unwrap()
            );
            assert_eq!(details["summary"], op.summary);
            assert_eq!(details["conditions"], op.conditions);
            assert_eq!(details["result"], op.result);
            assert_eq!(details["errors"], op.errors);
            assert_eq!(details["platform"], op.platform);
            assert_eq!(details["parameters"], json!(op.parameters));
            assert_eq!(details["example"], op.example);
            assert_eq!(details["console_example"], op.console_example);
            assert_eq!(details.get("script").and_then(Value::as_str), op.script);
            let key = if ui::handles(op.name) {
                "generation"
            } else if input::handles(op.name)
                || op.name.starts_with("inapi.combat.")
                || op.name.starts_with("inapi.ui.")
                || op.name == VIEW.name
                || op.name.starts_with("inapi.health.")
                || op.name.starts_with("inapi.spatial.")
            {
                "session"
            } else if op.parameters == ["ticket"] || op.name == OPEN_KEY.name {
                "id"
            } else {
                "instance"
            };
            assert_eq!(details["json"][key], "canonical decimal u64 string");
            assert_eq!(details["output_type"], op.output_type);
            assert_eq!(
                details["output_fields"].as_array().unwrap().len(),
                op.output_fields.len()
            );
            let expected = without_runtime(op);
            assert_eq!(s.line(op.console_example).unwrap_err(), expected);
            let args = op.console_example.strip_prefix(op.name).unwrap().trim();
            let args: Vec<Value> =
                serde_json::from_str(if args.is_empty() { "[]" } else { args }).unwrap();
            assert_eq!(
                s.command(json!({"op":"call","name":op.name,"args":args}))
                    .unwrap_err(),
                expected
            );
        }
        assert_eq!(list[0]["name"], CONTROLLED.name);
        assert_eq!(list[0]["summary"], CONTROLLED.summary);
        assert_eq!(list[0]["details"], r#"inapi.help ["party.controlled"]"#);
        let entry = s.line(list[0]["details"].as_str().unwrap()).unwrap();
        assert_eq!(
            s.command(json!({"op":"call","name":"inapi.help","args":["party.controlled"]}))
                .unwrap(),
            entry
        );
        assert_eq!(entry["kind"], CONTROLLED.kind);
        assert_eq!(entry["parameters"], json!([]));
        assert_eq!(entry["output_type"], "Controlled");
        assert_eq!(
            entry["output_fields"],
            json!([
                {"name":"world","type":"u64"},
                {"name":"player","type":"u32"},
                {"name":"uuid","type":"[u8; 16]"},
                {"name":"instance","type":"u64"},
                {"name":"revision","type":"u64"},
                {"name":"age_micros","type":"u64"}
            ])
        );
        assert_eq!(entry["available"], false);
        assert_eq!(entry["reason"], "NoWorld");
        for invalid in [
            r#"inapi.help ["party.unknown"]"#,
            r#"inapi.help ["party.controlled",0]"#,
            "inapi.help [null]",
            "inapi.summary [1]",
            "inapi.party.controlled [0]",
            "inapi.party.controlled {}",
            "inapi.character.health",
            "inapi.character.position [{}]",
            "inapi.character.snapshot [null]",
            "inapi.character.health [{},{}]",
            "inapi.character.watch_health []",
            "inapi.world.watch_characters []",
            r#"inapi.world.watch_characters [{"world":1,"uuid":"00112233-4455-6677-8899-aabbccddeeff","instance":"1","instance":"2"},15]"#,
            r#"inapi.spatial.try_next [{"world":1,"session":"1","id":"1","position":"0","position":"1"}]"#,
            r#"inapi.spatial.unsubscribe [{"world":1,"session":"1","id":"1","position":"0"}]"#,
            r#"inapi.character.watch_health [{"world":1,"uuid":"00112233-4455-6677-8899-aabbccddeeff","instance":"1","inst\u0061nce":"2"}]"#,
            r#"inapi.health.try_next [{"world":1,"session":"1","id":"1","position":"0","position":"1"}]"#,
            r#"inapi.health.unsubscribe [{"world":1,"session":"1","id":"1","position":"0"}]"#,
            "inapi.open.key [1]",
            "inapi.character.open_with [{},{}]",
            "inapi.combat.reactions [1]",
            "inapi.combat.subscribe [1]",
            "inapi.combat.next []",
            r#"inapi.combat.next [{"world":1,"session":"1","id":"1","position":"0","position":"1"}]"#,
            r#"inapi.combat.unsubscribe [{"world":1,"session":"1","id":"1","position":"0"}]"#,
            "inapi.combat.accept []",
            "inapi.combat.decline [{}]",
            r#"inapi.combat.accept [{"world":1,"session":"1","question":"1","option":"2","option":"3"},{"world":1,"session":"1","id":"1"}]"#,
            r#"inapi.combat.status [{"world":1,"session":"1","id":"2","id":"4"}]"#,
        ] {
            assert_ne!(s.line(invalid).unwrap_err(), "NoWorld");
        }
        assert!(s.take_action().is_none());
    }

    #[test]
    fn inapi_ui_is_discoverable_without_a_world_and_rejects_duplicate_keys() {
        let mut s = session();
        let list = s.line("inapi.help").unwrap();
        for op in [UI_SURFACES, UI_CHILDREN, UI_READ, UI_FIND] {
            let item = list
                .as_array()
                .unwrap()
                .iter()
                .find(|row| row["name"] == op.name)
                .unwrap();
            assert_eq!(item["world"], 0);
            assert_eq!(item["available"], Value::Null);
            assert_eq!(item["reason"], Value::Null);
            let details = s.line(item["details"].as_str().unwrap()).unwrap();
            assert!(details["script"].as_str().unwrap().contains("game.ui()"));
            assert_eq!(details["output_type"], "UiBatch");
            assert_eq!(details["json"]["id"], "canonical decimal u64 string");
            assert_eq!(
                details["json"]["queue_micros"],
                "canonical decimal u64 string"
            );
            assert!(
                details["json"]["next"]
                    .as_str()
                    .unwrap()
                    .contains("complete")
            );
        }
        let tabs = s.line(r#"inapi.help ["ui.tabs"]"#).unwrap();
        assert_eq!(tabs["reason"], "NoWorld");
        assert_eq!(tabs["available"], false);
        assert_eq!(tabs["parameters"], json!(["panel"]));
        assert!(tabs["script"].as_str().unwrap().contains(".tabs("));
        assert!(
            tabs["json"]["tab"]
                .as_str()
                .unwrap()
                .contains("content_visible")
        );
        for op in [UI_ITEMS, UI_ITEM] {
            let details = s.line(&details_command(&op)).unwrap();
            assert!(
                details["json"]["viewport"]
                    .as_str()
                    .unwrap()
                    .contains("Partial")
            );
            assert_eq!(details["reason"], "NoWorld");
            assert_eq!(details["available"], false);
            assert!(
                details["json"]["visual"]
                    .as_str()
                    .unwrap()
                    .contains("Unrealized")
            );
            assert!(details["script"].as_str().unwrap().contains(".items("));
        }
        let reveal = s.line(r#"inapi.help ["ui.reveal"]"#).unwrap();
        assert_eq!(reveal["reason"], "NoWorld");
        assert_eq!(reveal["parameters"], json!(["item", "actor", "key"]));
        assert!(
            reveal["json"]["item"]
                .as_str()
                .unwrap()
                .contains("items.rows")
        );
        assert!(reveal["script"].as_str().unwrap().contains(".reveal("));
        let movement = s.line(r#"inapi.help ["ui.move_item"]"#).unwrap();
        assert_eq!(movement["reason"], "NoWorld");
        assert_eq!(
            movement["parameters"],
            json!(["item", "from", "to", "count", "actor", "key"])
        );
        assert!(movement["script"].as_str().unwrap().contains(".move_item("));
        assert!(
            movement["script"]
                .as_str()
                .unwrap()
                .contains("ui.wait(ticket)")
        );
        for fields in [
            r#""generation":"2","generation":"1","id":"2","player":0"#,
            r#""generation":"1","id":"2","i\u0064":"3","player":0"#,
            r#""generation":"1","id":"2","player":1,"player":0"#,
            r#""generation":"1","id":"2","player":0,"name":"same""#,
            r#""generation":"1","id":2,"player":0"#,
            r#""generation":"1","id":"2","player":4294967296"#,
        ] {
            for (op, tail) in [
                (UI_READ.name, ""),
                (UI_TABS.name, ""),
                (UI_ITEMS.name, r#","0",0"#),
                (UI_CHILDREN.name, ",0"),
            ] {
                let args = format!("[{{{fields}}}{tail}]");
                assert!(s.line(&format!("{op} {args}")).is_err());
                let command = format!(r#"{{"op":"call","name":"{op}","args":{args}}}"#);
                assert!(parse_command(command.as_bytes()).is_err());
            }
        }
        assert!(s.take_action().is_none());
    }

    #[test]
    fn model_keys_preserve_nested_field_uniqueness_before_json_conversion() {
        let mut s = session();
        for (name, duplicate) in [
            (r#""id""#, r#""id":"1","i\u0064""#),
            (r#""index""#, r#""index":1,"index""#),
            (r#""uuid""#, r#""uuid":"ignored","uuid""#),
            (r#""generation""#, r#""generation":"2","generation""#),
        ] {
            for command in [UI_ITEM, UI_REVEAL, UI_MOVE_ITEM] {
                let panel = command.console_example.replacen(name, duplicate, 1);
                let (op, args) = panel.split_once(' ').unwrap();
                assert_ne!(s.line(&panel).unwrap_err(), without_runtime(&command));
                let external = format!(r#"{{"op":"call","name":"{op}","args":{args}}}"#);
                assert!(parse_command(external.as_bytes()).is_err());
            }
        }
        assert!(s.take_action().is_none());
    }

    #[test]
    fn find_takes_three_strings_in_both_clients() {
        let mut s = session();
        for args in [
            r#"[]"#,
            r#"["Page", "Name"]"#,
            r#"["Page", "Name", "button", 1]"#,
            r#"[null, "Name", "button"]"#,
            r#"["Page", 0, "button"]"#,
            r#"["Page", "Name", {}]"#,
        ] {
            assert!(s.line(&format!("inapi.ui.find {args}")).is_err());
            let command = format!(r#"{{"op":"call","name":"inapi.ui.find","args":{args}}}"#);
            assert!(parse_command(command.as_bytes()).is_err());
        }
        assert!(s.take_action().is_none());
    }

    #[test]
    fn inapi_view_requires_one_explicit_player_in_both_clients() {
        let mut s = session();
        let details = s.line(r#"inapi.help ["view"]"#).unwrap();
        assert_eq!(details["parameters"], json!(["player"]));
        assert_eq!(details["json"]["option"], "canonical decimal u64 string");
        assert!(details["script"].as_str().unwrap().contains("game.view("));
        for args in [
            "[]",
            "[1,2]",
            "[-1]",
            "[4294967296]",
            "[1.5]",
            r#"["1"]"#,
            "[null]",
        ] {
            assert!(s.line(&format!("inapi.view {args}")).is_err());
            let command = format!(r#"{{"op":"call","name":"inapi.view","args":{args}}}"#);
            assert!(parse_command(command.as_bytes()).is_err());
        }
        assert!(
            parse_command(br#"{"op":"call","name":"inapi.view","args":[1],"args":[2]}"#).is_err()
        );
        assert_eq!(s.line("inapi.view [0]").unwrap_err(), "Invalid");
        assert_eq!(s.line("inapi.view [4294967295]").unwrap_err(), "NoWorld");
        assert!(s.take_action().is_none());
    }

    #[test]
    fn inapi_inspection_help_and_both_clients_agree_on_continuations() {
        let mut s = session();
        let details = s.line(r#"inapi.help ["inspect"]"#).unwrap();
        assert_eq!(details["console_example"], INSPECT.console_example);
        assert!(
            details["script"]
                .as_str()
                .unwrap()
                .contains("game.inspect(")
        );
        assert!(
            details["json"]["next"]
                .as_str()
                .unwrap()
                .contains("selection")
        );
        assert!(
            s.line(r#"inapi.help ["summary"]"#).unwrap()["json"]["sections"]
                .as_str()
                .unwrap()
                .contains(INSPECT.name)
        );
        let target = r#"{"world":"9007199254740993","uuid":"00112233-4455-6677-8899-aabbccddeeff","instance":"18446744073709551615"}"#;
        let cursor = r#"{"selection":"9007199254740995","offset":2}"#;
        let panel = format!("inapi.inspect [{target},{cursor}]");
        let tools = format!(r#"{{"op":"call","name":"inapi.inspect","args":[{target},{cursor}]}}"#);
        assert_eq!(s.line(&panel).unwrap_err(), "NoWorld");
        assert_eq!(
            s.command(parse_command(tools.as_bytes()).unwrap())
                .unwrap_err(),
            "NoWorld"
        );
        for (key, duplicate) in [
            (r#""world""#, r#""world":1,"world""#),
            (r#""selection""#, r#""selection":"1","select\u0069on""#),
            (r#""offset""#, r#""offset":4,"offset""#),
        ] {
            assert_ne!(
                s.line(&panel.replace(key, duplicate)).unwrap_err(),
                "NoWorld"
            );
            assert!(parse_command(tools.replace(key, duplicate).as_bytes()).is_err());
        }
        assert!(s.take_action().is_none());
    }

    fn without_runtime(op: &Operation) -> &'static str {
        if op.name == SPATIAL_UNSUBSCRIBE.name || input::handles(op.name) {
            "Stale"
        } else if ui::handles(op.name) {
            "Unavailable"
        } else {
            "NoWorld"
        }
    }

    #[test]
    fn inapi_guide_commands_match_the_sdk_and_preserve_the_example_target() {
        let mut s = session();
        let guide = concat!(
            include_str!("../../DEVELOPER.md"),
            include_str!("../../INTERACTION.md"),
            include_str!("../../OBSERVE.md"),
        );
        for op in OPERATIONS {
            let panel = guide
                .lines()
                .find(|line| *line == op.console_example)
                .unwrap();
            let external = guide
                .lines()
                .filter(|line| line.starts_with('{'))
                .filter_map(|line| parse_command(line.as_bytes()).ok())
                .find(|request| request["op"] == "call" && request["name"] == op.name)
                .unwrap();
            let params = panel.split_once(' ').map_or("[]", |(_, args)| args);
            assert_eq!(
                external["args"],
                serde_json::from_str::<Value>(params).unwrap()
            );
            if input::handles(op.name) {
                assert_eq!(description(op, 0, true)["gatekit_dev"], external);
            }
            let expected = without_runtime(op);
            assert_eq!(s.line(panel).unwrap_err(), expected);
            assert_eq!(s.command(external).unwrap_err(), expected);
        }
    }

    #[test]
    fn inapi_open_round_trips_a_choice_and_observes_without_resubmission() {
        use gatekit_sdk::inapi::{Found, OPEN_CONFIRMED, OPEN_UNKNOWN_COMPLETION, UNKNOWN};
        let hero = Controlled {
            world: 7,
            player: 19,
            uuid: 1u128.to_be_bytes(),
            instance: u64::MAX,
            revision: 3,
            age_micros: 25,
        };
        let found = Found {
            instance: u64::MAX - 1,
            uuid: 2u128.to_be_bytes(),
            kind: CONTAINER,
            x: 2.,
            y: 3.,
            z: 4.,
        };
        let actor = controlled(7, || Ok(hero)).unwrap();
        let search = nearby(7, &json!({"x":1,"y":2,"z":3}), &json!(15), |_| {
            Ok(Nearby {
                world: 7,
                revision: 5,
                age_micros: 20,
                rows: vec![found],
            })
        })
        .unwrap();
        let args = json!([actor, search["containers"][0]]);
        let wire = json!({"op":"call","name":OPEN.name,"args":args}).to_string();
        let request = parse_command(wire.as_bytes()).unwrap();
        let args = &request["args"];
        let accepted = OpenTicket {
            world: 7,
            id: u64::MAX,
        };
        let ticket = open(7, &args[0], &args[1], |input| {
            assert_eq!(input.actor, hero.target());
            assert_eq!(input.player, hero.player);
            assert_eq!(input.container, found.target(7));
            Ok(accepted)
        })
        .unwrap();
        assert_eq!(ticket, json!({"world":7,"id":"18446744073709551615"}));
        let status = OpenStatus {
            state: OPEN_CONFIRMED,
            dispatched: 1,
            answer: YES,
            reason: 0,
            world_seen: 1,
            ui_seen: 1,
            world_now: NO,
            ui_now: YES,
            dispatch_micros: 20,
            world_micros: 234,
            ui_micros: 432,
            answer_micros: 80,
            world_sample_micros: 641,
            ui_sample_micros: 621,
        };
        for _ in 0..2 {
            let result = open_result(7, &ticket, |input| {
                assert_eq!(input, accepted);
                Ok(status)
            })
            .unwrap();
            assert_eq!(
                result,
                json!({
                    "state":"Confirmed","dispatched":true,"answer":true,"reason":null,
                    "world_seen":true,"ui_seen":true,"world_now":false,"ui_now":true,
                    "dispatch_micros":20,"world_micros":234,"ui_micros":432,
                    "answer_micros":80,"world_sample_micros":641,"ui_sample_micros":621
                })
            );
        }
        let lost = OpenStatus {
            state: OPEN_UNKNOWN_COMPLETION,
            answer: UNKNOWN,
            answer_micros: 0,
            ui_seen: 0,
            ui_now: UNKNOWN,
            ui_micros: 0,
            ..status
        };
        let result = open_result(7, &ticket, |_| Ok(lost)).unwrap();
        assert_eq!(result["state"], "UnknownCompletion");
        assert_eq!(result["world_seen"], true);
        assert_eq!(result["ui_seen"], false);
        assert_eq!(result["ui_now"], Value::Null);
        assert_eq!(result["answer"], Value::Null);
        for (state, name) in [
            (gatekit_sdk::inapi::OPEN_CANCELLED, "Cancelled"),
            (OPEN_UNKNOWN_COMPLETION, "UnknownCompletion"),
        ] {
            let late = OpenStatus {
                state,
                world_micros: 730,
                ui_micros: 740,
                ..status
            };
            let result = open_result(7, &ticket, |_| Ok(late)).unwrap();
            assert_eq!(result["state"], name);
            assert_eq!(result["world_micros"], 730);
            assert_eq!(result["ui_micros"], 740);
            assert_eq!(result["world_sample_micros"], 641);
            assert_eq!(result["world_seen"], true);
            assert_eq!(result["world_now"], false);
        }
    }

    #[test]
    fn inapi_open_key_round_trips_before_submission_and_survives_client_reparse() {
        let reserved = OpenKey {
            world: 7,
            session: u64::MAX,
            id: (1 << 53) + 1,
        };
        assert_eq!(open_key(0, || panic!()).unwrap_err(), "NoWorld");
        assert_eq!(open_key(8, || Ok(reserved)).unwrap_err(), "Stale");
        assert_eq!(
            open_key(7, || Ok(OpenKey { id: 0, ..reserved })).unwrap_err(),
            "Unavailable"
        );
        let key = open_key(7, || Ok(reserved)).unwrap();
        assert_eq!(
            key,
            json!({"world":7,"session":"18446744073709551615","id":"9007199254740993"})
        );
        let hero = json!({"world":7,"player":1,"uuid":"00112233-4455-6677-8899-aabbccddeeff","instance":"9007199254740992"});
        let chest = json!({"world":7,"uuid":"11223344-5566-7788-99aa-bbccddeeff00","instance":"9007199254740993"});
        let line = json!({"op":"call","name":OPEN_WITH.name,"args":[hero,chest,key]}).to_string();
        for _ in 0..2 {
            let args = &parse_command(line.as_bytes()).unwrap()["args"];
            let ticket = open_with(7, &args[0], &args[1], &args[2], |request, input| {
                assert_eq!(input, reserved);
                assert_eq!(request.player, 1);
                assert_eq!(request.actor.instance, 1 << 53);
                assert_eq!(request.container.instance, (1 << 53) + 1);
                Ok(OpenTicket { world: 7, id: 3 })
            })
            .unwrap();
            assert_eq!(ticket, json!({"world":7,"id":"3"}));
        }
        assert_eq!(
            open_with(7, &hero, &chest, &key, |_, _| Err(InApiError::Conflict)).unwrap_err(),
            "Conflict"
        );
        for input in [
            json!([7, "1", "2"]),
            json!({"world":7,"id":"2"}),
            json!({"world":7,"session":"1","id":"2","extra":true}),
            json!({"world":7,"session":"1","id":"0"}),
            json!({"world":7,"session":"0","id":"2"}),
            json!({"world":7,"session":"01","id":"2"}),
            json!({"world":7,"session":"1","id":"02"}),
            json!({"world":7,"session":1,"id":"2"}),
            json!({"world":7,"session":"1","id":2}),
            json!({"world":7,"session":"18446744073709551616","id":"2"}),
            json!({"world":6,"session":"1","id":"2"}),
        ] {
            assert!(
                open_with(7, &hero, &chest, &input, |_, _| panic!(
                    "submitted invalid key"
                ))
                .is_err()
            );
        }
        let mut s = session();
        let duplicate = format!(
            r#"{} [{hero},{chest},{{"world":7,"session":"1","s\u0065ssion":"2","id":"3"}}]"#,
            OPEN_WITH.name
        );
        assert!(s.line(&duplicate).unwrap_err().contains("duplicate field"));
    }

    #[test]
    fn inapi_open_rejects_stale_and_ambiguous_inputs_before_dispatch() {
        let hero = json!({"world":1,"player":7,"uuid":"00112233-4455-6677-8899-aabbccddeeff","instance":"9007199254740993"});
        let chest = json!({"world":1,"uuid":"11223344-5566-7788-99aa-bbccddeeff00","instance":"9007199254740994"});
        let reject = |actor: &Value, container: &Value| {
            assert!(
                open(1, actor, container, |_| panic!(
                    "submitted malformed action"
                ))
                .is_err()
            );
        };
        reject(&chest, &hero);
        reject(&hero, &hero);
        reject(&json!([hero]), &chest);
        reject(&hero, &json!([chest]));
        let mut missing = hero.clone();
        missing.as_object_mut().unwrap().remove("player");
        reject(&missing, &chest);
        for (field, value) in [
            ("world", json!(2)),
            ("uuid", hero["uuid"].clone()),
            ("uuid", json!("00000000-0000-0000-0000-000000000000")),
            ("instance", hero["instance"].clone()),
            ("instance", json!(9007199254740994u64)),
            ("instance", json!("01")),
            ("player", json!(0)),
        ] {
            let mut invalid = chest.clone();
            invalid[field] = value;
            reject(&hero, &invalid);
        }
        assert_eq!(open(2, &hero, &chest, |_| panic!()).unwrap_err(), "Stale");
        assert_eq!(
            open(1, &hero, &chest, |_| Err(InApiError::NotControlled)).unwrap_err(),
            "NotControlled"
        );
        for ticket in [
            json!([1, "1"]),
            json!({"world":1,"id":1}),
            json!({"world":1,"id":"01"}),
            json!({"world":1,"id":"0"}),
            json!({"world":2,"id":"1"}),
            json!({"world":1,"id":"1","extra":true}),
        ] {
            assert!(open_result(1, &ticket, |_| panic!("consumed a bad ticket")).is_err());
        }
        let mut s = session();
        for source in [
            format!(
                r#"{} [{hero},{{"world":1,"uuid":"11223344-5566-7788-99aa-bbccddeeff00","instance":"1","inst\u0061nce":"2"}}]"#,
                OPEN.name
            ),
            format!(r#"{} [{{"world":1,"id":"1","id":"2"}}]"#, OPEN_STATUS.name),
            format!(
                r#"{} [{{"world":1,"id":"1","\u0069d":"2"}}]"#,
                OPEN_CANCEL.name
            ),
        ] {
            assert!(s.line(&source).unwrap_err().contains("duplicate field"));
        }
    }

    #[test]
    fn inapi_passes_a_search_or_its_characters_to_one_fresh_batch() {
        use gatekit_sdk::inapi::Found;
        let point = json!({"x":1,"y":2,"z":3,"revision":9,"age_micros":14});
        let row = Found {
            instance: (1 << 53) + 1,
            uuid: 1u128.to_be_bytes(),
            kind: CHARACTER,
            x: 1.,
            y: 2.,
            z: 3.,
        };
        let container = Found {
            instance: row.instance + 1,
            kind: CONTAINER,
            uuid: [0; 16],
            ..row
        };
        let other = Found {
            instance: u64::MAX,
            uuid: 2u128.to_be_bytes(),
            ..row
        };
        let search = nearby(7, &point, &json!(0), |s| {
            assert_eq!([s.x, s.y, s.z, s.radius], [1., 2., 3., 0.]);
            Ok(Nearby {
                world: 7,
                revision: 10,
                age_micros: 17,
                rows: vec![row, container, other],
            })
        })
        .unwrap();
        assert_eq!(search["characters"][0]["instance"], "9007199254740993");
        assert_eq!(search["containers"][0]["instance"], "9007199254740994");
        assert_eq!(
            search["containers"][0]["uuid"],
            "00000000-0000-0000-0000-000000000000"
        );
        let state = Snapshot {
            current: 0,
            maximum: 9,
            x: 4.,
            y: 5.,
            z: 6.,
            revision: 11,
            age_micros: 23,
        };
        let first = character(7, &search["characters"][0], |target| {
            assert_eq!(target, row.target(7));
            Ok(snapshot_json(state))
        })
        .unwrap();
        for input in [&search, &search["characters"]] {
            let args = json!([input]);
            let command = json!({"op":"call","name":SNAPSHOTS.name,"args":args});
            let wire = parse_command(command.to_string().as_bytes()).unwrap();
            assert_eq!(
                session()
                    .line(&format!("{} {args}", SNAPSHOTS.name))
                    .unwrap_err(),
                "NoWorld"
            );
            for error in [
                InApiError::Changed,
                InApiError::Stale,
                InApiError::Unavailable,
            ] {
                let result = snapshots(7, &wire["args"][0], |targets| {
                    assert_eq!(targets, [row.target(7), other.target(7)]);
                    Ok(vec![Ok(state), Err(error)])
                })
                .unwrap();
                assert_eq!(
                    result["rows"],
                    json!([
                        {"target":target_json(row.target(7)), "snapshot":first},
                        {"target":target_json(other.target(7)), "error":error.as_str()}
                    ])
                );
            }
        }
        assert_eq!(snapshots(8, &search, |_| panic!()).unwrap_err(), "Stale");
        assert_eq!(
            snapshots(8, &search["characters"], |_| Ok(vec![Ok(state); 2])).unwrap_err(),
            "Stale"
        );
        assert_eq!(
            snapshots(7, &search, |_| Ok(vec![])).unwrap_err(),
            "Unavailable"
        );
        assert_eq!(
            snapshots(7, &json!([]), |targets| {
                assert!(targets.is_empty());
                Ok(vec![])
            })
            .unwrap(),
            json!({"rows":[]})
        );
        let large = Value::Array(vec![target_json(row.target(7)); MAX_ROWS + 1]);
        assert_eq!(snapshots(7, &large, |_| panic!()).unwrap_err(), "Capacity");
    }

    #[test]
    fn inapi_rejects_invalid_spheres_and_ambiguous_lists_before_reading() {
        let point = json!({"x":0,"y":0,"z":0});
        for radius in [
            json!(-1),
            json!(-1e-100),
            json!(1e100),
            json!("1"),
            Value::Null,
        ] {
            assert_eq!(
                nearby(7, &point, &radius, |_| panic!()).unwrap_err(),
                "Invalid"
            );
        }
        assert!(nearby(7, &json!({"x":1e100,"y":0,"z":0}), &json!(1), |_| panic!()).is_err());
        assert_eq!(
            nearby(7, &point, &json!(1), |_| {
                Ok(Nearby {
                    world: 8,
                    revision: 1,
                    age_micros: 9,
                    rows: vec![],
                })
            })
            .unwrap_err(),
            "Stale"
        );
        for (name, args) in [
            (NEARBY.name, r#"[{"x":1,"x":2,"y":2,"z":3},15]"#),
            (
                SNAPSHOTS.name,
                r#"[[{"world":1,"uuid":"00112233-4455-6677-8899-aabbccddeeff","instance":"1","instance":"2"}]]"#,
            ),
            (
                SNAPSHOTS.name,
                r#"[{"world":1,"revision":1,"age_micros":0,"characters":[],"characters":[],"containers":[]}]"#,
            ),
        ] {
            let request = format!(r#"{{"op":"call","name":"{name}","args":{args}}}"#);
            assert!(parse_command(request.as_bytes()).is_err());
            assert_ne!(
                session().line(&format!("{name} {args}")).unwrap_err(),
                "NoWorld"
            );
        }
        assert!(
            snapshots(
                7,
                &json!([[
                    7,
                    "00112233-4455-6677-8899-aabbccddeeff",
                    "1",
                    0,
                    0,
                    0,
                    0,
                    0,
                    0
                ]]),
                |_| panic!()
            )
            .is_err()
        );
    }

    #[test]
    fn inapi_summary_keeps_partial_results_and_reusable_targets() {
        use gatekit_sdk::inapi::SummaryNearby;

        let world = (1 << 53) + 1;
        let hero = Controlled {
            world,
            player: 7,
            uuid: 1u128.to_be_bytes(),
            instance: u64::MAX - 1,
            revision: 8,
            age_micros: 2,
        };
        let chest = Found {
            kind: CONTAINER,
            uuid: 2u128.to_be_bytes(),
            instance: u64::MAX,
            x: 1.0,
            y: 2.0,
            z: 3.0,
        };
        let sample = |rows: Vec<Found>| Summary {
            sections: vec![],
            sections_error: None,
            world,
            hero: Ok(hero),
            position: Ok(Position {
                x: 1.0,
                y: 2.0,
                z: 3.0,
                revision: 8,
                age_micros: 2,
            }),
            health: Err(InApiError::Unavailable),
            nearby: Ok(SummaryNearby {
                revision: 9,
                age_micros: 1,
                total: rows.len() as u32,
                rows,
            }),
        };
        let observed = sample(vec![chest]);
        let text = observed.to_string();
        let response = summary(world, || Ok(observed)).unwrap();
        let value: Value = serde_json::from_str(&response.to_string()).unwrap();
        assert_eq!(value["text"], text);
        assert_eq!(value["health"]["error"], "Unavailable");
        assert_eq!(value["hero"], controlled_json(hero));
        assert_eq!(value["nearby"]["radius_m"], SUMMARY_RADIUS);
        assert_eq!(value["nearby"]["limit"], SUMMARY_LIMIT);
        assert_eq!(value["nearby"]["truncated"], false);
        assert_eq!(value["nearby"]["total"], 1);
        let target = &value["hero"];
        character(world, target, |saved| {
            assert_eq!(saved, hero.target());
            Ok(json!({}))
        })
        .unwrap();
        let container = &value["nearby"]["containers"][0];
        open(world, target, container, |request| {
            assert_eq!(request.player, hero.player);
            assert_eq!(request.actor, hero.target());
            assert_eq!(request.container, chest.target(world));
            Ok(OpenTicket { world, id: 1 })
        })
        .unwrap();
        let empty = summary(world, || Ok(sample(vec![]))).unwrap();
        assert_eq!(empty["sections"], json!([]));
        gatekit_sdk::summary_section! {
            mod ledger {
                operation: "sample/shop/ledger", generation: 1, policy: Fair,
                description: "Balance in gold pieces.", response Amount { balance: i64 },
            }
        }
        let mut published = sample(vec![]);
        assert_eq!(ledger::KEY, "sample/shop/ledger\t1");
        let mut amount = vec![0; ledger::Amount::SIZE];
        ledger::Amount { balance: i64::MIN }
            .encode(&mut amount)
            .unwrap();
        assert_eq!(ledger::Amount::decode(&amount).unwrap().balance, i64::MIN);
        published.sections.push(gatekit_sdk::inapi::SummarySection {
            schema: ledger::SECTION.schema(),
            token: u64::MAX,
            revision: (1 << 53) + 1,
            age_micros: 1,
            value: Ok(amount),
        });
        let full = summary(world, || Ok(published)).unwrap();
        assert_eq!(full["sections"][0]["owner"], "sample/shop");
        assert_eq!(full["sections"][0]["name"], "ledger");
        assert_eq!(full["sections"][0]["token"], u64::MAX.to_string());
        assert_eq!(full["sections"][0]["revision"], "9007199254740993");
        assert_eq!(
            full["sections"][0]["value"]["balance"],
            i64::MIN.to_string()
        );
        assert_eq!(empty["nearby"]["total"], 0);
        let unavailable = summary(world, || {
            Ok(Summary {
                nearby: Err(InApiError::Changed),
                ..sample(vec![])
            })
        })
        .unwrap();
        assert_eq!(unavailable["nearby"], json!({"error":"Changed"}));
        assert_eq!(summary(0, || panic!()).unwrap_err(), "NoWorld");
        assert_eq!(
            summary(world + 1, || Ok(sample(vec![]))).unwrap_err(),
            "Stale"
        );
        assert_eq!(
            summary(world, || Err(InApiError::Internal)).unwrap_err(),
            "Internal"
        );
    }

    #[test]
    fn inapi_rejects_late_world_delivery_and_preserves_snapshot_identity() {
        let hero = Controlled {
            world: (1 << 53) + 1,
            player: 1,
            uuid: 1u128.to_be_bytes(),
            instance: u64::MAX - 2,
            revision: u64::MAX - 1,
            age_micros: 3,
        };
        assert_eq!(
            controlled(0, || panic!("read without a world")).unwrap_err(),
            "NoWorld"
        );
        for world in [hero.world - 1, hero.world + 1] {
            assert_eq!(controlled(world, || Ok(hero)).unwrap_err(), "Stale");
        }
        for error in [
            InApiError::Ambiguous,
            InApiError::Stale,
            InApiError::Unavailable,
            InApiError::NoWorld,
        ] {
            assert_eq!(
                controlled(hero.world, || Err(error)).unwrap_err(),
                error.as_str()
            );
        }
        let result = controlled(hero.world, || Ok(hero)).unwrap();
        assert_eq!(
            result,
            json!({
                "world":9007199254740993u64, "player":1, "uuid":"00000000-0000-0000-0000-000000000001",
                "instance":"18446744073709551613", "revision":18446744073709551614u64, "age_micros":3
            })
        );
    }

    #[test]
    fn inapi_round_trips_the_original_target_without_float_conversion() {
        for instance in [
            0,
            1,
            (1 << 53) + 1,
            108086395351860760,
            108086395351860761,
            u64::MAX,
        ] {
            let hero = Controlled {
                world: 1,
                player: 7,
                uuid: 0x00112233_4455_6677_8899_aabbccddeeffu128.to_be_bytes(),
                instance,
                revision: u64::MAX,
                age_micros: 123,
            };
            let full = controlled(hero.world, || Ok(hero)).unwrap();
            assert_eq!(full["instance"], instance.to_string());
            let short = json!({"world":1,"uuid":hero.uuid(),"instance":instance.to_string()});
            for target in [full, short] {
                let wire = json!({"op":"call","name":SNAPSHOT.name,"args":[target]}).to_string();
                let request = parse_command(wire.as_bytes()).unwrap();
                let saved = &request["args"][0];
                let result = character(1, saved, |input| {
                    assert_eq!(input, hero.target());
                    Ok(json!({"current":0}))
                })
                .unwrap();
                assert_eq!(result["current"], 0);
                assert_eq!(character(2, saved, |_| Ok(result)).unwrap_err(), "Stale");
                assert_eq!(
                    character(1, saved, |_| Err(InApiError::Unavailable)).unwrap_err(),
                    "Unavailable"
                );
                assert_eq!(
                    character(1, saved, |_| Err(InApiError::Stale)).unwrap_err(),
                    "Stale"
                );
            }
        }
    }

    #[test]
    fn inapi_rejects_malformed_or_ambiguous_identity_before_sampling() {
        let valid =
            json!({"world":1, "uuid":"00112233-4455-6677-8899-aabbccddeeff","instance":"1"});
        let reject = |input: &Value| {
            assert!(character(1, input, |_| panic!("sampled an invalid target")).is_err());
        };
        for instance in [
            json!(108086395351860760u64),
            json!(1.0),
            json!(null),
            json!(true),
            json!([]),
            json!({}),
            json!(""),
            json!("01"),
            json!("+1"),
            json!("-1"),
            json!(" 1"),
            json!("1 "),
            json!("1.0"),
            json!("1e2"),
            json!("18446744073709551616"),
        ] {
            let mut target = valid.clone();
            target["instance"] = instance;
            reject(&target);
        }
        for (key, value) in [
            ("world", json!("01")),
            ("world", json!(1.5)),
            ("uuid", json!(1)),
            ("uuid", json!("00112233445566778899aabbccddeeff")),
            ("unknown", json!(1)),
        ] {
            let mut target = valid.clone();
            target[key] = value;
            reject(&target);
        }
        for key in ["uuid", "world", "instance"] {
            let mut target = valid.clone();
            target.as_object_mut().unwrap().remove(key);
            reject(&target);
        }
        let source = r#"inapi.character.health [{"world":1,"uuid":"00112233-4455-6677-8899-aabbccddeeff","instance":"1","inst\u0061nce":"2"}]"#;
        assert!(
            session()
                .line(source)
                .unwrap_err()
                .contains("duplicate field")
        );
    }

    #[test]
    fn research_commands_are_live_explicit_and_share_one_staged_action() {
        let mut s = session();
        let mut offline = Inspector::offline().unwrap();
        for name in ["capture", "captureStatus", "run"] {
            assert!(
                !offline
                    .line("help")
                    .unwrap()
                    .as_array()
                    .unwrap()
                    .contains(&json!(name))
            );
            assert!(
                s.line("help")
                    .unwrap()
                    .as_array()
                    .unwrap()
                    .contains(&json!(name))
            );
        }
        assert!(s.line(r#"capture ["shot"]"#).is_err());
        assert!(s.line(r#"captureStatus ["foreign"]"#).is_err());
        assert!(offline.line(r#"run ["example/probe"]"#).is_err());
        assert!(s.line(r#"run ["invalid"]"#).is_err());
        let target_json = json!({"package":"example/probe","session":s.line("identity").unwrap()["session"],"revision":"f".repeat(64),"generation":1,"world":2});
        for invalid in [
            json!(0),
            json!(-1),
            json!(1.1),
            json!(4294967296u64),
            json!("1"),
            json!(true),
        ] {
            assert!(s.call("run", &[target_json.clone(), invalid]).is_err());
        }
        let mut stale = target_json.clone();
        stale["session"] = json!("expired");
        assert!(s.call("run", &[stale, json!(1)]).is_err());
        assert!(s.line(&format!("run [{target_json},1] invalid")).is_err());
        assert!(s.take_action().is_none());
        s.visibility(&[bow()], Stamp::now());
        s.call("selectUnique", &[json!("item")]).unwrap();
        assert!(
            s.call("once", &[json!("Drawn"), json!({"run":target_json})])
                .is_err()
        );
        s.visibility(&[Equipment { drawn: 1, ..bow() }], Stamp::now());
        assert!(s.take_action().is_none());
        let queued = s.call("run", &[target_json.clone(), json!(23)]).unwrap();
        assert!(s.line("reload").is_err());
        assert!(s.call("run", &[target_json.clone(), json!(1)]).is_err());
        let Some(Action::Run(target, selector)) = s.take_action() else {
            panic!()
        };
        assert_eq!(target.world, 2);
        assert_eq!(selector.get(), 23);
        assert!(s.take_action().is_none());
        let result = s.finish_action(Ok(2));
        assert_eq!(result["details"]["ticket"], queued["details"]["ticket"]);
        assert_eq!(result["details"]["delivered"], true);
        assert!(result["details"]["committed"].is_null());
        s.call("run", &[target_json, json!(23)]).unwrap();
        assert!(s.take_action().is_some());
        let failure = s.finish_action(Err("expired".into()));
        assert_eq!(failure["details"]["delivered"], false);
        assert_eq!(failure["details"]["error"], "expired");
    }

    #[test]
    fn reload_waits_for_publication_and_failed_commands_cannot_stage() {
        let mut s = session();
        assert!(s.line(r#"reload ["invalid"]"#).is_err());
        assert!(
            s.line(r#"reloadResponder ["gatekit/second","../x.dll"]"#)
                .is_err()
        );
        assert!(s.line(r#"reloadResponder ["../x","installed"]"#).is_err());
        assert!(s.line("reload [] trailing").is_err());
        assert!(s.take_action().is_none());
        let queued = s.line(r#"reload ["example/dialogue-bow"]"#).unwrap();
        assert!(s.line("reload").is_err());
        assert_eq!(
            s.take_action(),
            Some(Action::Code(Some("example/dialogue-bow".into())))
        );
        assert!(s.take_action().is_none());
        let result = s.finish_action(Err("rejected".into()));
        assert_eq!(result["details"]["ticket"], queued["details"]["ticket"]);
        assert_eq!(result["details"]["committed"], false);
        s.line(r#"reloadCatalog ["gatekit/arcana"]"#).unwrap();
        assert_eq!(
            s.take_action(),
            Some(Action::Catalog("gatekit/arcana".into()))
        );
        assert_eq!(s.finish_action(Ok(3))["details"]["revision"], 3);
        s.line(r#"reloadResponder ["gatekit/second","installed"]"#)
            .unwrap();
        assert_eq!(
            s.take_action(),
            Some(Action::Responder(
                "gatekit/second".into(),
                "installed".into()
            ))
        );
    }
}
