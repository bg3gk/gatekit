//! Developer-only semantic observations. No engine pointers or debugger
//! handles cross the command boundary. A token expires with the instance it identifies.
use super::{MAX_BYTES, MAX_EVENTS, MAX_WINDOW};
use gatekit_session::inspector::Identity;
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
        if let Some(text) = &edit.text
            && (text.len() > 8192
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
    Console(bool, Option<ConsoleEdit>, u64),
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
            Action::Console(open, _, _) => details["open"] = json!(open),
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
        self.expire();
        match (op, args) {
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
        "ui",
        "reload",
        "reloadCatalog",
        "watchText",
        "consoleState",
        "setConsole",
        "reloadResponder",
        "run",
        "capture",
        "captureStatus",
    ];
    COMMANDS
        .iter()
        .chain(if live { LIVE_COMMANDS } else { &[] })
        .copied()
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
        let args: Vec<Value> = serde_json::from_str(params).map_err(|e| e.to_string())?;
        self.call(name, &args)
    }

    pub fn call(&mut self, name: &str, args: &[Value]) -> Result<Value, String> {
        if name == "help" && args.is_empty() {
            return Ok(json!(commands(self.live).collect::<Vec<_>>()));
        }
        if !commands(self.live).any(|command| command == name) {
            return Err(format!("Unknown inspector command {name}"));
        }
        if name == "watchText" {
            return self.watch_text(args);
        }
        let can_queue = self.state.lock().unwrap().pending.is_none();
        let mut result = self.state.lock().unwrap().execute(name, args);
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
        let event = if matches!(request.action, Action::Console(..)) {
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

    pub fn command(&mut self, request: Value) -> Result<Value, String> {
        match request["op"].as_str() {
            Some("call") => {
                let name = text(&request["name"])?;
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
