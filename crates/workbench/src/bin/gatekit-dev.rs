//! External coordinator. The player never opens a research database or
//! loads the native debugger. One JSON line starts at most one operation.
use gatekit_candlekeep::{Location, Store};
use gatekit_host::research::inspector::{Inspector, Stamp, parse_command};
use gatekit_session::inspector::{Channel, Client, Identity, LIMIT};
use gatekit_tadpole::{Result, protocol::Session};
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    io::{self, BufRead, Read, Write},
    path::Path,
    sync::mpsc::{self, RecvTimeoutError},
    time::Duration,
};

#[cfg(test)]
fn test_identity() -> Identity {
    Identity {
        created: u64::MAX,
        pid: 83,
        session: "a".repeat(32),
        image: "b".repeat(64),
        profile: "sample".into(),
        renderer: "vulkan".into(),
        build: 27290467,
    }
}

#[cfg(test)]
fn test_scope() -> Scope {
    Scope {
        identity: test_identity(),
        epoch: 4,
        world: u64::MAX,
    }
}

#[path = "gatekit-dev/cells/mod.rs"]
mod cells;
#[path = "gatekit-dev/health.rs"]
mod health;
#[path = "gatekit-dev/inspection.rs"]
mod inspection;
#[path = "gatekit-dev/scripts.rs"]
mod scripts;
#[path = "gatekit-dev/tasks.rs"]
mod tasks;
#[path = "gatekit-dev/tools.rs"]
mod tools;
#[path = "gatekit-dev/watch.rs"]
mod watch;

#[derive(Default)]
struct Console {
    session: Option<cells::Session>,
    cursor: Option<u64>,
    dropped: Option<u64>,
}

#[derive(Default)]
struct EventPrefix {
    events: Vec<Value>,
    gap: bool,
}

// Fetch only the prefix missing from the captured snapshot. A slow handler
// must never chase a moving end or receive a larger value for `obs`.
fn earlier_events(
    snapshot: &Value,
    cursor: Option<u64>,
    mut fetch: impl FnMut(Value) -> Result<Value>,
) -> Result<EventPrefix> {
    let mut prefix = EventPrefix::default();
    let (Some(mut after), Some(through)) = (cursor, snapshot["omittedThrough"].as_u64()) else {
        return Ok(prefix);
    };
    let epoch = snapshot["epoch"].as_u64().ok_or("Missing epoch")?;
    let events = &mut prefix.events;
    if after < epoch || through <= after {
        return Ok(prefix);
    }
    if through >= snapshot["sequence"].as_u64().ok_or("Missing sequence")? {
        return Err("Invalid snapshot boundary".into());
    }
    while after < through {
        let page = fetch(json!({"op":"call","name":"results","args":[{
            "epoch":epoch,"after":after,"through":through
        }]}))?;
        let next = page["next"].as_u64().ok_or("Missing results cursor")?;
        if page["identity"] != snapshot["identity"]
            || page["epoch"] != epoch
            || page["through"] != through
            || next <= after
            || next > through
            || page["more"] != (next < through)
        {
            return Err("Results changed during event delivery".into());
        }
        prefix.gap |= page["gap"].as_bool().ok_or("Missing page coverage")?;
        let rows = page["events"].as_array().ok_or("Missing page events")?;
        if rows.is_empty() && prefix.gap && next == through {
            return Ok(prefix);
        }
        if rows.is_empty() || events.len() + rows.len() > gatekit_host::research::MAX_EVENTS {
            return Err("Invalid retained event count".into());
        }
        for row in rows {
            let sequence = row["sequence"].as_u64().ok_or("Missing event sequence")?;
            if row["epoch"] != epoch || sequence <= after || sequence > next {
                return Err("Out-of-order results page".into());
            }
            events.push(row.clone());
            after = sequence;
        }
        after = next;
    }
    if events.last().is_none_or(|r| r["sequence"] != through) {
        return Err("Incomplete event history".into());
    }
    Ok(prefix)
}

impl Console {
    // The coordinator owns both the event cursor and the compiler. Neither
    // generation nor event provenance is supplied by the developer request.
    fn submit(
        &mut self,
        workspace: &Path,
        request: &Value,
        obs: Value,
        prior: EventPrefix,
    ) -> Result<Value> {
        let source = request["source"].as_str().ok_or("Expected Rust source")?;
        self.deliver(
            workspace,
            Some((source, request["op"] == "preview")),
            obs,
            prior,
        )
    }

    fn watching(&self) -> bool {
        self.session.as_ref().is_some_and(cells::Session::watching)
    }

    fn deliver(
        &mut self,
        workspace: &Path,
        source: Option<(&str, bool)>,
        obs: Value,
        prior: EventPrefix,
    ) -> Result<Value> {
        let epoch = obs["epoch"].as_u64().ok_or("Missing observation epoch")?;
        let end = obs["sequence"]
            .as_u64()
            .ok_or("Missing observation sequence")?;
        let rows = obs["events"].as_array().ok_or("Missing events")?;
        if self.session.is_none() {
            self.session = Some(cells::Session::new(workspace)?);
        }
        let session = self.session.as_mut().unwrap();
        let start = self.cursor.unwrap_or(end);
        if end < start {
            return Err("Expired observation".into());
        }
        session.advance(epoch)?;
        let mut outputs = Vec::new();
        for row in prior.events.iter().chain(rows) {
            let sequence = row["sequence"].as_u64().ok_or("Missing sequence")?;
            if sequence <= start || row["epoch"] != epoch {
                continue;
            }
            let event = row["event"].as_str().ok_or("Missing event")?;
            match session.event(event, epoch, sequence, row) {
                Ok(Some(value)) => outputs.push(json!({"sequence":sequence,"value":value})),
                Err(error) => outputs.push(json!({"sequence":sequence,"error":error})),
                Ok(None) => {}
            }
        }
        self.cursor = Some(end);
        let dropped = obs["dropped"].as_u64().unwrap_or_default();
        let lost = dropped.saturating_sub(self.dropped.replace(dropped).unwrap_or(dropped));
        let mut reply = json!({"epoch":epoch,"lost":lost,"through":end,"deliveries":outputs,
            "gap":lost != 0 || prior.gap || (prior.events.is_empty() && obs["omittedThrough"].as_u64().is_some_and(|n| n>start))});
        let Some((source, preview)) = source else {
            return Ok(reply);
        };
        let answer = if preview {
            session.preview(source, &obs)
        } else {
            session.eval(source, &obs)
        };
        match answer {
            Ok(value) => reply["value"] = value,
            Err(error) => reply["error"] = error.into(),
        }
        Ok(reply)
    }
}

const USAGE: &str = "gatekit-dev PROFILE [--candlekeep DATABASE]\n\
                     gatekit-dev --offline FILE.jsonl\n\
                     PROFILE is a Manager name, ID or absolute path. Use GATEKIT_HOME to select the Manager directory.\n\
                     Reads one JSON command per line, up to 64 KiB. See the developer session guide.\n\
                     Use rust or preview with a :task header and a Rust body on the next line. List with tasks, edit with :replace ID GENERATION and stop with cancelTask.\n\
                     Use :provider PUBLISHER/NAME or :transform PUBLISHER/NAME followed by a Rust crate. Append ID GENERATION to that header for replacement. Preview only compiles.\n\
                     Start with the local player, HP, position and nearby targets. Send this JSON line.\n\
                     {\"op\":\"call\",\"name\":\"inapi.summary\",\"args\":[]}\n\
                     Call inapi.inspect with the returned hero as its only argument. While next is an object, pass the same hero and next as the two arguments. Read descriptions in sections.\n\
                     Read HP in a live world with this JSON line. For a health watch, ask inapi.help for character.watch_health and copy its script.\n\
                     {\"op\":\"rust\",\"source\":\":task\\nlet hero = game.party().controlled().await?;\\nlet hp = hero.health().await?;\\nemit(format!(\\\"{}/{}\\\", hp.current, hp.maximum));\"}\n\
                     Ask inapi.help for character.open_with to get a Rust task that selects one nearby container and awaits its ticket. Run once. Keep the key and both targets for recovery.\n\
                     For an Ask Opportunity Attack, compare inapi.combat.reactions with inapi.view for the local player. Replace 1 with the player from inapi.party.controlled.\n\
                     {\"op\":\"call\",\"name\":\"inapi.view\",\"args\":[1]}\n\
                     Discover Noesis pages even in the main menu. Call inapi.ui.children with a node's key and offset 0, then inapi.ui.read with the selected key.\n\
                     {\"op\":\"call\",\"name\":\"inapi.ui.surfaces\",\"args\":[]}\n\
                     In the pause menu, find Resume in one query. Use the key with inapi.ui.read only after checking complete and a single match.\n\
                     {\"op\":\"call\",\"name\":\"inapi.ui.find\",\"args\":[\"GameMenu\",\"ResumeButton\",\"button\"]}\n\
                     To resume, ask inapi.help for ui.activate. Run the task once. Keep its original reservation and button for recovery. Watch its ticket with activationWatch.\n\
                     With the Character Panel open, ask inapi.help for ui.tabs. Use its exact row key with ui.activate to switch tabs.\n\
                     Use ui.items to read list data and ui.item to recheck an exact model key. Use ui.reveal to scroll or ui.move_item to move the stack to an empty slot. Watch the ticket with activationWatch.\n\
                     Use the script from inapi.help for combat.subscribe to inspect the snapshot. Run combat.accept or combat.decline scripts only to answer once.\n\
                     Call inapi.help with a package ID or operation name. Send the returned gatekit_dev object. Match action receipts by ticket.\n\
                     For package events use extensionEvent or the linked query's watch.gatekit_dev (extensionWatch). Wait for Ready or Snapshot. Stop with extensionUnevent or extensionUnwatch.\n\
                     Use healthWatch or spatialWatch with a target from inapi.party.controlled. Include radius in metres for spatialWatch. Keep stdin open for events. Stop with healthUnwatch or spatialUnwatch.";

fn replay(input: impl Read, mut output: impl Write) -> Result<()> {
    let mut source = String::new();
    input.take(1_048_577).read_to_string(&mut source)?;
    if source.len() > 1_048_576 || source.trim().is_empty() {
        return Err("Expected a nonempty replay of at most 1 MiB".into());
    }
    let mut inspector = Inspector::offline()?;
    let mut console = Console::default();
    for (i, line) in source.lines().enumerate() {
        let number = i + 1;
        let mut execute = || -> Result<Value> {
            if line.len() > 16384 || number > 4096 {
                return Err("Replay exceeds the command limit".into());
            }
            let mut request: Value = serde_json::from_str(line)?;
            match request["op"].as_str() {
                Some("sample") => {
                    let sample = serde_json::from_value(request["object"].take())?;
                    let token = inspector.observe(sample, Stamp::now())?;
                    Ok(json!({"token":token}))
                }
                Some("rust") => {
                    let obs = inspector.command(json!({"op":"results"}))?;
                    let prior = earlier_events(
                        &obs,
                        console.cursor.filter(|_| console.watching()),
                        |query| Ok(inspector.command(query)?),
                    )?;
                    console.submit(&std::env::current_dir()?, &request, obs, prior)
                }
                Some("call" | "identity" | "results") => Ok(inspector.command(request)?),
                _ => Err("Unsupported offline request".into()),
            }
        };
        let result = execute().map_err(|error| format!("Replay line {number}: {error}"))?;
        writeln!(
            output,
            "{}",
            json!({"offline":true,"line":number,"result":result})
        )?;
    }
    Ok(())
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Observe {
    rva: u32,
    duration_ms: u32,
    max_hits: u16,
    until: Option<String>,
}

impl Observe {
    fn validate(&self) -> Result<()> {
        if self.rva == 0
            || !(1..=10000).contains(&self.duration_ms)
            || !(1..=128).contains(&self.max_hits)
            || !matches!(
                self.until.as_deref(),
                None | Some("mark" | "Drawn" | "Sheathed" | "Changed")
            )
        {
            return Err(
                "Expected a nonzero RVA, 1..10000 ms, 1..128 hits and a supported event".into(),
            );
        }
        Ok(())
    }
}

fn lookup(db: Option<&Store>, image: &str, rva: u32) -> Result<Value> {
    tools::locations(db, image, &[rva])
}

fn same_process(identity: &Identity, value: &Value) -> Result<()> {
    if value["pid"] != identity.pid || value["creation_filetime"] != identity.created {
        return Err("Tadpole process lifetime mismatch".into());
    }
    Ok(())
}

fn status_summary(status: &Value, result: Option<&Value>) -> Value {
    let mut summary = json!({
        "source":"Tadpole", "scope":"execution breakpoint", "ready":status["ready"] == true,
        "completed":status["done"] == true, "hits":status["hits"].as_u64().unwrap_or(0),
        "cancelRequested":status["cancel_requested"] == true,
        "interpretation":"temporal correlation only"
    });
    if let Some(report) = result {
        let clean = report["detached"] == true
            && report["registers_restored"] == true
            && report["cleanup_errors"]
                .as_array()
                .is_some_and(Vec::is_empty);
        let stopped = report.get("stop_error").is_some_and(Value::is_null);
        let threads = report["coverage_lost_threads"].as_array().map(Vec::len);
        let complete = report["coverage_complete"] == true && threads == Some(0);
        summary["released"] = json!(clean);
        summary["stopOk"] = json!(stopped);
        summary["coverageComplete"] = json!(complete);
        summary["stopReason"] = json!(report["stop_reason"].as_str().unwrap_or("unknown"));
        if let Some(n) = threads {
            summary["lostThreads"] = json!(n);
        }
        summary["failed"] = json!(!clean || !stopped || status["failed"] != false);
    }
    summary
}

/// Propose text for the existing Candlekeep note API. Binding a name or
/// choosing among aliases requires an interpretation of the actual evidence.
fn note_candidate(evidence: &Value, digest: &str) -> Option<Value> {
    let summary = &evidence["summary"];
    if summary["failed"] != false
        || summary["ready"] != true
        || summary["completed"] != true
        || summary["hits"].as_u64().unwrap_or(0) == 0
        || evidence["target"]["current"] != true
    {
        return None;
    }
    let id = &evidence["identity"];
    let catalog = &evidence["catalog"];
    let text = format!(
        "Observed {} Tadpole execution hits on {} build {}, image {} RVA {:#x}. Session {}, subject {} at selection. Coverage complete = {}. Timeline correlation only. Evidence SHA-256 {}.",
        summary["hits"],
        id["renderer"].as_str()?,
        id["build"],
        id["image"].as_str()?,
        catalog["location"]["rva"].as_u64()?,
        id["session"].as_str()?,
        evidence["selected"]["object"]["token"].as_str()?,
        summary["coverageComplete"],
        digest
    );
    Some(json!({"location":catalog["location"],"symbols":catalog["symbols"],"note":text}))
}

struct Job {
    session: Session,
    id: u64,
    token: String,
    until: Option<String>,
    notified: bool,
    evidence: Value,
}

impl Job {
    fn start(client: &mut Client, db: Option<&Store>, mut request: Value) -> Result<Self> {
        let original = request.clone();
        request
            .as_object_mut()
            .ok_or("Expected observation request")?
            .remove("op");
        let plan: Observe = serde_json::from_value(request)?;
        plan.validate()?;
        let identity = client.identity.clone();
        let catalog = lookup(db, &identity.image, plan.rva)?;
        let selected = client.request(&json!({"op":"selection"}))?;
        let token = selected["object"]["token"]
            .as_str()
            .ok_or("Select a current object first")?
            .to_owned();
        if !client.is_running() {
            return Err("Session has ended".into());
        }
        let mut session = Session::default();
        session.execute(json!({"op":"attach","pid":identity.pid,"write":false}))?;
        let mark = session.execute(json!({"op":"mark","label":"GateKit observation"}))?;
        same_process(&identity, &mark)?;
        let module = match identity.renderer.as_str() {
            "vulkan" => "bg3.exe",
            "dx11" => "bg3_dx11.exe",
            _ => return Err("Unknown renderer".into()),
        };
        let image = session.execute(json!({"op":"image_hash","module":module}))?;
        let base = image["module"]["base"]
            .as_u64()
            .ok_or("Missing module base")?;
        if !image["sha256"]
            .as_str()
            .is_some_and(|s| s.eq_ignore_ascii_case(&identity.image))
            || u64::from(plan.rva) >= image["module"]["size"].as_u64().unwrap_or(0)
        {
            return Err("Image or RVA mismatch".into());
        }
        let address = base.checked_add(plan.rva.into()).ok_or("RVA overflow")?;
        let function = session.execute(json!({"op":"function_at","address":address}))?;
        let count = function["end"]
            .as_u64()
            .and_then(|e| e.checked_sub(address))
            .filter(|n| *n != 0)
            .ok_or("Missing executable range")?
            .min(16);
        let bytes = session.execute(json!({"op":"read","address":address,"size":count}))?;
        let target = client.request(&json!({"op":"target","token":token}))?;
        if target["current"] != true || !client.is_running() {
            return Err("Observation target expired".into());
        }
        let job = session.execute(json!({"op":"breakpoint_start","address":address,
            "duration_ms":plan.duration_ms, "max_hits":plan.max_hits}))?;
        same_process(&identity, &job["status"])?;
        let id = job["job_id"].as_u64().ok_or("Missing Tadpole job")?;
        Ok(Self {
            session,
            id,
            token,
            until: plan.until,
            notified: false,
            evidence: json!({"identity":identity,"selected":selected,
                "request":original, "catalog":catalog,"mark":mark,
                "module":module,"function":function,"liveHex":bytes["hex"],"initial":job["status"]}),
        })
    }

    fn send(&self, client: &mut Client, details: Value) -> Result<Value> {
        Ok(client.request(&json!({"op":"evidence","token":self.token,"details":details}))?)
    }

    fn status(&mut self) -> Result<Value> {
        self.session
            .execute(json!({"op":"job_status","job_id":self.id}))
    }

    fn progress(&mut self, client: &mut Client) -> Result<Option<&'static str>> {
        let status = self.status()?;
        same_process(&client.identity, &status)?;
        if status["done"] == true {
            return Ok(Some("completed"));
        }
        if status["ready"] == true && !self.notified {
            if let Some(event) = &self.until {
                self.evidence["armed"] =
                    client.request(&json!({"op":"arm","token":self.token,"event":event}))?;
            }
            self.evidence["ready"] = self.send(client, status_summary(&status, None))?;
            self.notified = true;
        }
        let target = client.request(&json!({"op":"target","token":self.token}))?;
        if target["current"] != true {
            return Ok(Some("target expired"));
        }
        if self.notified && self.until.is_some() && target.get("matched").is_some() {
            return Ok(Some("event observed"));
        }
        Ok(None)
    }

    fn finish(mut self, client: &mut Client, reason: &str) -> Result<Value> {
        let mut status = self.status()?;
        if status["done"] != true {
            status = self
                .session
                .execute(json!({"op":"job_cancel","job_id":self.id,"wait":true}))?;
        }
        let result = self
            .session
            .execute(json!({"op":"job_result","job_id":self.id}))
            .unwrap_or_else(|e| json!({"error":e.to_string()}));
        let mut summary = status_summary(&status, Some(&result));
        summary["reason"] = json!(reason);
        self.evidence["status"] = status;
        self.evidence["result"] = result;
        if client.is_running() {
            self.evidence["target"] = client
                .request(&json!({"op":"target","token":self.token}))
                .unwrap_or_else(|e| json!({"error":e.to_string()}));
            if self.until.is_some() {
                self.evidence["disarmed"] = client
                    .request(&json!({"op":"disarm"}))
                    .unwrap_or_else(|e| json!({"error":e.to_string()}));
            }
        }
        let target = &self.evidence["target"];
        summary["targetCurrent"] = json!(target["current"] == true);
        if let Some(event) = &self.until {
            summary["requestedEvent"] = json!(event);
            summary["eventObserved"] = json!(target.get("matched").is_some());
            if let Some(n) = target["dropped"].as_u64() {
                summary["dropped"] = json!(n);
            }
        }
        self.evidence["summary"] = summary.clone();
        let digest = format!("{:x}", Sha256::digest(serde_json::to_vec(&self.evidence)?));
        let candidate = note_candidate(&self.evidence, &digest);
        summary["sha256"] = json!(digest);
        let delivery = self
            .send(client, summary)
            .unwrap_or_else(|e| json!({"error":e.to_string()}));
        Ok(
            json!({"event":"observation","sha256":digest,"evidence":self.evidence,"delivery":delivery,"candlekeep":candidate}),
        )
    }
}

enum Input {
    Command(Result<Value>),
    Notification,
    Inspection(Result<String>),
    StdinClosed,
    Closed(io::Result<()>),
}

#[derive(Clone, PartialEq)]
struct Scope {
    identity: Identity,
    epoch: u64,
    world: u64,
}

impl Scope {
    fn read(client: &mut Client, expected: Option<u64>) -> Result<Self> {
        let current = client.request(&json!({"op":"results"}))?;
        let epoch = current["epoch"]
            .as_u64()
            .ok_or("Missing world generation")?;
        if !client.is_running() || current["identity"] != json!(client.identity) {
            return Err("Developer identity changed".into());
        }
        if expected.is_some_and(|generation| generation != epoch) {
            return Err("World changed before query".into());
        }
        Ok(Self {
            identity: client.identity.clone(),
            epoch,
            world: current["world"].as_u64().ok_or("Missing world")?,
        })
    }
}

struct TicketWatch {
    event: &'static str,
    ticket: Option<Value>,
}

impl TicketWatch {
    fn new(event: &'static str) -> Self {
        Self {
            event,
            ticket: None,
        }
    }

    fn command(
        &mut self,
        request: &Value,
        send: impl FnOnce(&Value) -> io::Result<Value>,
    ) -> Result<Value> {
        let ticket = match request["op"]
            .as_str()
            .and_then(|op| op.strip_prefix(self.event))
        {
            Some("Watch") if self.ticket.is_some() => {
                return Err(format!("A {} receipt is pending", self.event).into());
            }
            Some("Watch") => Some(request.get("ticket").ok_or("Missing ticket")?),
            Some("Unwatch") if request.as_object().is_some_and(|v| v.len() == 1) => None,
            _ => return Err("Invalid ticket watch request".into()),
        };
        let ack = send(request)?;
        if ack["watching"] != ticket.is_some() || ack.get("ticket") != ticket {
            return Err("Unexpected ticket watch acknowledgement".into());
        }
        self.ticket = ticket.cloned();
        Ok(ack)
    }

    fn notice(&mut self, send: impl FnOnce(&Value) -> io::Result<Value>) -> Result<Option<Value>> {
        let Some(ticket) = &self.ticket else {
            return Ok(None);
        };
        let receipt = send(&json!({"op":format!("{}Notice",self.event)}))?;
        if receipt.is_null() {
            return Ok(None);
        }
        let terminal = match (receipt.get("status"), receipt.get("error")) {
            (Some(status), None) => match status["state"].as_str() {
                Some("Confirmed" | "Rejected" | "UnknownCompletion" | "Cancelled") => true,
                Some("Expired") => self.event == "open",
                _ => false,
            },
            (None, Some(error)) => error.as_str().is_some_and(|message| !message.is_empty()),
            _ => false,
        };
        if &receipt["ticket"] != ticket || !terminal {
            return Err("Unexpected receipt. Check the original ticket".into());
        }
        self.ticket = None;
        Ok(Some(json!({"event":self.event,"receipt":receipt})))
    }
}

struct Coordinator {
    action_ticket: Option<String>,
    tickets: [TicketWatch; 3],
    watches: watch::Watches,
    input_notices: usize,
    queries: tools::Queries,
    inspections: inspection::Queue,
    scripts: scripts::Scripts,
    console: Console,
    client: Client,
    db: Option<Store>,
    job: Option<Job>,
}

fn panel_answer(ticket: &Value, result: Result<Value>) -> Value {
    let mut value = result.unwrap_or_else(|error| json!({"error":error.to_string()}));
    value["op"] = ticket["op"].clone();
    let mut answer = json!({"op":"answer","ticket":ticket["ticket"],"text":value.to_string()});
    if answer.to_string().len() > 60 * 1024 {
        answer["text"] = json!({
            "op":ticket["op"],
            "error":"Result exceeds the panel limit. Narrow the query or use Tools."
        })
        .to_string()
        .into();
    }
    answer
}

impl Coordinator {
    fn connect_console(&mut self) -> Result<()> {
        self.client
            .request(&json!({"op":"workbench","watch":self.console.watching()}))?;
        Ok(())
    }

    fn evaluate(&mut self, request: &Value, expected_epoch: Option<u64>) -> Result<Value> {
        let obs = self.client.request(&json!({"op":"results"}))?;
        if expected_epoch.is_some_and(|epoch| obs["epoch"] != epoch) {
            return Err("World changed before compilation".into());
        }
        let watching = self.console.watching();
        let prior = earlier_events(&obs, self.console.cursor.filter(|_| watching), |query| {
            Ok(self.client.request(&query)?)
        })?;
        let result = self.console.submit_live(
            &self.client.state.clone(),
            request,
            obs,
            prior,
            |message| self.client.request(message),
        )?;
        if watching != self.console.watching() {
            self.connect_console()?;
        }
        Ok(result)
    }

    fn document(&mut self, request: &Value, expected: Option<u64>) -> Result<Value> {
        let body = request["source"].as_str().unwrap_or_default();
        match request["op"].as_str() {
            Some("tools") => {
                let scope = Scope::read(&mut self.client, expected)?;
                if let Some(query) = inspection::Request::parse(body)? {
                    return self.inspections.start(
                        query,
                        scope,
                        self.client.executable(),
                        expected.map(|_| request.clone()),
                    );
                }
                let value = self.queries.query(&scope, self.db.as_ref(), body)?;
                Ok(json!({"value":value}))
            }
            Some("rust" | "preview") => self.evaluate(request, expected),
            Some(operation @ ("preview-file" | "run-file")) => {
                let evaluation = self.scripts.evaluation(operation, body)?;
                self.evaluate(&evaluation, expected)
            }
            Some("scripts") => self.scripts.list(),
            Some("open") => self.scripts.open(body),
            Some("save") => {
                if let Some(epoch) = expected
                    && self.client.request(&json!({"op":"results"}))?["epoch"] != epoch
                {
                    return Err("World changed before save".into());
                }
                self.scripts.save(body)
            }
            _ => Err("Unknown editor operation".into()),
        }
    }

    fn answer(&mut self, ticket: &Value, result: Result<Value>) -> Result<()> {
        self.client.request(&panel_answer(ticket, result))?;
        Ok(())
    }

    fn action_notice(&mut self) -> Result<()> {
        if let Some(ticket) = &self.action_ticket {
            let receipt = self.client.request(&json!({"op":"actionNotice"}))?;
            if !receipt.is_null() {
                if receipt["details"]["ticket"].as_str() != Some(ticket.as_str()) {
                    return Err("Unexpected action receipt. Check results before retrying".into());
                }
                self.action_ticket = None;
                reply(Ok(json!({"event":"action","receipt":receipt})))?;
            }
        }
        Ok(())
    }

    fn notification(&mut self) -> Result<()> {
        for event in self
            .watches
            .notices(|request| self.client.request(request))?
        {
            reply(Ok(event))?;
        }
        for watch in &mut self.tickets {
            if let Some(event) = watch.notice(|request| self.client.request(request))? {
                reply(Ok(event))?;
            }
        }
        while self.input_notices > 0 {
            let receipt = self.client.request(&json!({"op":"inputNotice"}))?;
            if receipt.is_null() {
                break;
            }
            self.input_notices -= 1;
            reply(Ok(json!({"event":"input","receipt":receipt})))?;
        }
        let ticket = self.client.request(&json!({"op":"submission"}))?;
        if !ticket.is_null() {
            let epoch = ticket["epoch"].as_u64().ok_or("Missing submission epoch")?;
            let result = self.document(&ticket, Some(epoch));
            if !(ticket["op"] == "tools" && result.as_ref().is_ok_and(|v| v["started"] == true)) {
                self.answer(&ticket, result)?;
            }
        }
        // One notification can cover both an editor request and gameplay.
        if self.console.watching() {
            let obs = self.client.request(&json!({"op":"results"}))?;
            let prior = match earlier_events(&obs, self.console.cursor, |query| {
                Ok(self.client.request(&query)?)
            }) {
                Ok(rows) => rows,
                Err(error) => return reply(Err(error)),
            };
            let deliveries = self.console.deliver(&self.client.state, None, obs, prior)?;
            if !self.console.watching() {
                self.connect_console()?;
            }
            if deliveries["gap"] == true
                || deliveries["deliveries"]
                    .as_array()
                    .is_some_and(|v| !v.is_empty())
            {
                reply(Ok(json!({"event":"rust","result":deliveries})))?;
            }
        }
        Ok(())
    }

    fn command(&mut self, request: Value) -> Result<Value> {
        if let Some(op) = request["op"].as_str()
            && let Some(watch) = self
                .tickets
                .iter_mut()
                .find(|watch| matches!(op.strip_prefix(watch.event), Some("Watch" | "Unwatch")))
        {
            return watch.command(&request, |v| self.client.request(v));
        }
        match request["op"].as_str() {
            Some(
                "rust" | "preview" | "scripts" | "open" | "save" | "run-file" | "preview-file"
                | "tools",
            ) => self.document(&request, None),
            Some("observe") => {
                if self.job.is_some() {
                    return Err("An observation is already active".into());
                }
                let job = Job::start(&mut self.client, self.db.as_ref(), request)?;
                let started =
                    json!({"target":job.token,"started":true,"status":job.evidence["initial"]});
                self.job = Some(job);
                Ok(started)
            }
            Some("status") => self.job.as_mut().ok_or("No active observation")?.status(),
            Some("stop") => self
                .job
                .take()
                .ok_or("No active observation")?
                .finish(&mut self.client, "requested"),
            Some("lookup") => lookup(
                self.db.as_ref(),
                &self.client.identity.image,
                request["rva"].as_u64().ok_or("Missing RVA")?.try_into()?,
            ),
            Some("changes") => Ok(json!(
                self.db
                    .as_ref()
                    .ok_or("Supply --candlekeep")?
                    .changes_since(request["after"].as_i64().ok_or("Missing revision")?, 64)?
            )),
            Some(
                "healthWatch" | "healthUnwatch" | "spatialWatch" | "spatialUnwatch"
                | "extensionEvent" | "extensionUnevent" | "extensionWatch" | "extensionUnwatch",
            ) => self.watches.command(&request, |v| self.client.request(v)),
            Some("action") => {
                if self.action_ticket.is_some() {
                    return Err("An action receipt is pending".into());
                }
                let queued = self.client.request(&request)?;
                let ticket = queued["details"]["ticket"]
                    .as_str()
                    .ok_or("Missing action ticket. Check results before retrying")?;
                self.action_ticket = Some(ticket.to_owned());
                Ok(queued)
            }
            Some("input") => {
                let ticket = self.client.request(&request)?;
                if request["notify"] == true {
                    self.input_notices += 1;
                }
                Ok(ticket)
            }
            Some("call" | "identity" | "results" | "inputResult" | "tasks" | "cancelTask") => {
                Ok(self.client.request(&request)?)
            }
            _ => Err("Unknown developer request".into()),
        }
    }

    fn run(&mut self, input: mpsc::Receiver<Input>) -> Result<()> {
        let mut draining = false;
        loop {
            if let Some(job) = &mut self.job {
                let reason = match job.progress(&mut self.client) {
                    Ok(reason) => reason,
                    Err(e) => {
                        job.evidence["channelError"] = json!(e.to_string());
                        Some("observer unavailable")
                    }
                };
                if let Some(reason) = reason {
                    let job = self.job.take().unwrap();
                    reply(job.finish(&mut self.client, reason))?;
                }
            }
            // Tadpole exposes readiness through job_status. Only sample
            // while a bounded job is active. Idle clients block on input.
            let line = if self.job.is_some() {
                match input.recv_timeout(Duration::from_millis(25)) {
                    Ok(line) => line,
                    Err(RecvTimeoutError::Timeout) => continue,
                    Err(RecvTimeoutError::Disconnected) => break,
                }
            } else {
                let Ok(line) = input.recv() else { break };
                line
            };
            let line = match line {
                Input::Notification => {
                    self.action_notice()?;
                    if !draining {
                        self.notification()?;
                    }
                    if draining
                        && self.action_ticket.is_none()
                        && !self.inspections.external_pending()
                    {
                        break;
                    }
                    continue;
                }
                Input::Inspection(result) => {
                    self.inspection_ready(result)?;
                    if draining && self.action_ticket.is_none() {
                        break;
                    }
                    continue;
                }
                Input::StdinClosed
                    if self.inspections.external_pending() || self.action_ticket.is_some() =>
                {
                    // Other operations can prolong the connection. Drop the
                    // watch now. Ordinary EOF disconnects immediately below.
                    for watch in &mut self.tickets {
                        if watch.ticket.is_some() {
                            let stop = json!({"op":format!("{}Unwatch",watch.event)});
                            watch.command(&stop, |v| self.client.request(v))?;
                        }
                    }
                    self.watches.stop(|v| self.client.request(v))?;
                    draining = true;
                    continue;
                }
                Input::StdinClosed => break,
                Input::Closed(result) => {
                    result?;
                    break;
                }
                Input::Command(line) => line,
            };
            if line.as_ref().is_ok_and(|v| v["op"] == "disconnect") {
                break;
            }
            reply(line.and_then(|request| self.command(request)))?;
        }
        Ok(())
    }
}

fn reply(result: Result<Value>) -> Result<()> {
    let message = match result {
        Ok(value) => json!({"result":value}),
        Err(error) => json!({"error":error.to_string()}),
    };
    let mut output = io::stdout().lock();
    writeln!(output, "{message}")?;
    output.flush()?;
    Ok(())
}

fn read_commands(mut input: impl BufRead, tx: mpsc::SyncSender<Input>) {
    let send = |value| tx.send(Input::Command(value));
    loop {
        let mut bytes = Vec::new();
        // A full editor draft grows when escaped as a JSON string.
        match (&mut input)
            .take(LIMIT as u64 + 1)
            .read_until(b'\n', &mut bytes)
        {
            Ok(0) => break,
            Err(e) => {
                let _ = send(Err(e.into()));
                break;
            }
            Ok(n) if n > LIMIT => {
                let _ = send(Err("Oversized command".into()));
                break;
            }
            Ok(_) => {
                if send(parse_command(&bytes).map_err(Into::into)).is_err() {
                    break;
                }
            }
        }
    }
}

fn main() -> Result<()> {
    let mut args = std::env::args();
    let profile = args.nth(1).ok_or(USAGE)?;
    if matches!(profile.as_str(), "-h" | "--help") {
        println!("{USAGE}");
        return Ok(());
    }
    if profile == "--offline" {
        let source = args.next().ok_or(USAGE)?;
        if args.next().is_some() {
            return Err(USAGE.into());
        }
        return replay(std::fs::File::open(source)?, io::stdout().lock());
    }
    let catalog = match (args.next().as_deref(), args.next(), args.next()) {
        (None, None, None) => tools::Catalog::bundled(&std::env::current_exe()?)?,
        (Some("--candlekeep"), Some(path), None) => tools::Catalog::Database(path.into()),
        _ => return Err(USAGE.into()),
    };
    let db = catalog.open()?;
    let root = gatekit_manager::resolve_profile(&profile)?;
    let mut client = gatekit_game::inspector::connect(
        root.to_str().ok_or("Invalid profile path")?,
        Channel::Developer,
    )?;
    let identity = client.request(&json!({"op":"identity"}))?;
    if identity != json!(client.identity) {
        return Err("Developer identity mismatch".into());
    }
    reply(Ok(json!({"connected":identity,"staging":{
        "scripts":root.join("Scripts"),"code":client.state.join("Reload"),"catalog":client.state.join("ReloadCatalog")
    }})))?;
    let (tx, rx) = mpsc::sync_channel(8);
    let mut coordinator = Coordinator {
        action_ticket: None,
        tickets: ["open", "reaction", "activation"].map(TicketWatch::new),
        watches: watch::Watches::default(),
        input_notices: 0,
        queries: tools::Queries::default(),
        inspections: inspection::Queue::new(root.clone(), catalog, tx.clone()),
        scripts: scripts::Scripts::new(&root)?,
        console: Console::default(),
        client,
        db,
        job: None,
    };
    let signal = std::sync::Arc::new(coordinator.client.notifications()?);
    coordinator.connect_console()?;
    let stdin = tx.clone();
    std::thread::Builder::new()
        .name("Coordinator stdin".into())
        .spawn(move || {
            read_commands(io::stdin().lock(), stdin.clone());
            let _ = stdin.send(Input::StdinClosed);
        })?;
    let wait = signal.clone();
    let worker = std::thread::Builder::new()
        .name("Developer notifications".into())
        .spawn(move || {
            loop {
                match wait.wait() {
                    Ok(true) => {
                        if tx.send(Input::Notification).is_err() {
                            break;
                        }
                    }
                    result => {
                        let _ = tx.send(Input::Closed(result.map(|_| ())));
                        break;
                    }
                }
            }
        })?;
    let run = coordinator.run(rx);
    let cancel = signal.cancel();
    let joined = worker.join();
    let finish = coordinator
        .job
        .take()
        .map(|job| reply(job.finish(&mut coordinator.client, "disconnect")));
    let disconnect = coordinator.client.request(&json!({"op":"disconnect"}));
    drop(coordinator.client);
    coordinator.inspections.close()?;
    run?;
    cancel?;
    joined.map_err(|_| "Developer notification thread failed")?;
    finish.transpose()?;
    reply(disconnect.map_err(Into::into))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn subscription_recovers_only_the_missing_prefix_of_a_fixed_snapshot() {
        let mut host = Inspector::offline().unwrap();
        let mark = json!({"op":"call","name":"mark","args":["sample"]});
        let results = json!({"op":"results"});
        for _ in 0..55 {
            host.command(mark.clone()).unwrap();
        }
        let obs = host.command(results.clone()).unwrap();
        let mut reads = 0;
        let earlier = earlier_events(&obs, Some(0), |query| {
            reads += 1;
            host.command(mark.clone())?;
            Ok(host.command(query)?)
        })
        .unwrap();
        assert_eq!(reads, 3);
        assert!(!earlier.gap);
        let all = earlier
            .events
            .iter()
            .chain(obs["events"].as_array().unwrap())
            .map(|row| row["sequence"].as_u64().unwrap())
            .collect::<Vec<_>>();
        assert_eq!(all, (1..=55).collect::<Vec<_>>());
        assert_eq!(obs["events"].as_array().unwrap().len(), 16);
        assert!(
            earlier_events(&obs, Some(50), |_| panic!())
                .unwrap()
                .events
                .is_empty()
        );
        for _ in 0..gatekit_host::research::MAX_EVENTS {
            host.command(mark.clone()).unwrap();
        }
        let latest = host.command(results).unwrap();
        let partial = earlier_events(&latest, Some(0), |q| Ok(host.command(q)?)).unwrap();
        assert!(partial.gap);
        assert_eq!(
            partial.events.len() + latest["events"].as_array().unwrap().len(),
            gatekit_host::research::MAX_EVENTS
        );
    }

    #[test]
    fn event_pages_must_advance_in_the_same_session_and_epoch() {
        let obs = json!({"identity":test_identity(),"epoch":1,"sequence":10,"omittedThrough":8});
        let page = json!({"identity":test_identity(),"epoch":1,"through":8,"next":8,
            "more":false,"gap":false,"events":[{"epoch":1,"sequence":8}]});
        for (key, value) in [
            ("identity", json!({})),
            ("epoch", json!(2)),
            ("through", json!(9)),
            ("next", json!(1)),
            ("more", json!(true)),
            ("events", json!([])),
            ("events", json!([{"epoch":1,"sequence":7}])),
            ("events", json!([{"epoch":2,"sequence":8}])),
            (
                "events",
                json!([{"epoch":1,"sequence":8},{"epoch":1,"sequence":8}]),
            ),
        ] {
            let mut bad = page.clone();
            bad[key] = value;
            assert!(
                earlier_events(&obs, Some(1), |_| Ok(bad.clone())).is_err(),
                "{key}"
            );
        }
    }

    #[test]
    #[ignore = "requires packaged cells and the pinned Rust wasm32 target"]
    fn subscription_replays_a_burst_once_without_expanding_obs() {
        let mut commands = vec![json!({"op":"rust","source":":on mark sequence"})];
        commands.extend((1..=55).map(|_| json!({"op":"call","name":"mark","args":["burst"]})));
        commands.push(json!({"op":"rust","source":"obs"}));
        commands.push(json!({"op":"rust","source":":off mark"}));
        let input = commands
            .iter()
            .map(Value::to_string)
            .collect::<Vec<_>>()
            .join("\n");
        let mut output = Vec::new();
        replay(input.as_bytes(), &mut output).unwrap();
        let mut replies = std::str::from_utf8(&output)
            .unwrap()
            .lines()
            .rev()
            .map(|line| serde_json::from_str::<Value>(line).unwrap()["result"].clone());
        let off = replies.next().unwrap();
        let batch = replies.next().unwrap();
        assert_eq!(off["value"], true, "{off}");
        assert_eq!(off["deliveries"], json!([]));
        assert_eq!(batch["gap"], false);
        assert_eq!(batch["value"]["events"].as_array().unwrap().len(), 16);
        let rows = batch["deliveries"].as_array().unwrap();
        assert_eq!(rows.len(), 55);
        for (n, row) in rows.iter().enumerate() {
            assert_eq!(row["sequence"], n + 1);
            assert_eq!(row["value"], n + 1);
        }
    }

    #[test]
    #[ignore = "requires packaged cells and the pinned Rust wasm32 target"]
    fn replay_compiles_a_handler_and_observes_each_transition_once() {
        let mut replay_lines = include_str!("../../examples/inspect.jsonl")
            .lines()
            .map(str::to_owned)
            .collect::<Vec<_>>();
        replay_lines.insert(
            3,
            json!({"op":"rust","source":"let mut draws = 0_u64;"}).to_string(),
        );
        replay_lines.insert(
            4,
            json!({"op":"rust","source":":on Drawn { draws += 1; (draws, sequence) }"}).to_string(),
        );
        let inspect = json!({"op":"rust","source":"draws"}).to_string();
        replay_lines.extend([inspect.clone(), inspect]);
        let mut output = Vec::new();
        replay(replay_lines.join("\n").as_bytes(), &mut output).unwrap();
        let rows = std::str::from_utf8(&output)
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str::<Value>(line).unwrap()["result"].clone())
            .collect::<Vec<_>>();
        assert_eq!(rows[7]["value"], 1, "{rows:?}");
        let event = rows[6]["events"]
            .as_array()
            .unwrap()
            .iter()
            .find(|event| event["event"] == "Drawn")
            .unwrap();
        assert_eq!(
            rows[7]["deliveries"][0]["value"],
            json!([1, event["sequence"]])
        );
        assert_eq!(rows[8]["deliveries"], json!([]));
        assert_eq!(rows[8]["value"], 1);
    }

    #[test]
    fn console_observes_only_coordinator_events_and_reports_gaps() {
        let workspace = std::env::current_exe().unwrap();
        let root = workspace.parent().unwrap();
        let mut console = Console::default();
        let request = json!({"op":"rust","source":"obs","epoch":23,"events":[{}]});
        let mut obs = json!({"sequence":9,"epoch":1,"events":[],"id":u64::MAX});
        let response = console
            .submit(root, &request, obs.clone(), Default::default())
            .unwrap();
        assert_eq!(response["value"], obs);
        assert_eq!(response["gap"], false);
        obs["sequence"] = json!(30);
        obs["omittedThrough"] = json!(14);
        assert_eq!(
            console
                .submit(root, &request, obs.clone(), Default::default())
                .unwrap()["gap"],
            true
        );
        assert_eq!(
            console
                .submit(root, &request, obs.clone(), Default::default())
                .unwrap()["gap"],
            false
        );
        obs["dropped"] = json!(3);
        let dropped = console
            .submit(root, &request, obs.clone(), Default::default())
            .unwrap();
        assert_eq!(dropped["gap"], true);
        assert_eq!(dropped["lost"], 3);
        assert_eq!(
            console
                .submit(root, &request, obs.clone(), Default::default())
                .unwrap()["lost"],
            0
        );
        obs["sequence"] = json!(29);
        assert!(
            console
                .submit(root, &request, obs.clone(), Default::default())
                .is_err()
        );
        obs["sequence"] = json!(31);
        obs["epoch"] = json!(0);
        assert!(
            console
                .submit(root, &request, obs, Default::default())
                .is_err()
        );
    }

    #[test]
    fn offline_replay_retains_instances_and_excludes_live_commands() {
        let mut output = Vec::new();
        replay(
            &include_bytes!("../../examples/inspect.jsonl")[..],
            &mut output,
        )
        .unwrap();
        let records: Vec<Value> = std::str::from_utf8(&output)
            .unwrap()
            .lines()
            .map(|s| serde_json::from_str(s).unwrap())
            .collect();
        assert!(records.iter().all(|r| r["offline"] == true));
        assert_eq!(records[1]["result"]["generation"], u64::MAX);
        assert_eq!(
            records.last().unwrap()["result"]["events"]
                .as_array()
                .unwrap()
                .iter()
                .find(|e| e["event"] == "diff")
                .unwrap()["details"]["changes"],
            json!([{"field":"drawn","before":false,"after":true}])
        );
        for line in [
            r#"{"op":"observe"}"#,
            r#"{"op":"input"}"#,
            r#"{"op":"call","name":"reload"}"#,
            r#"{"op":"call","name":"reloadCatalog","args":["example/mod"]}"#,
            r#"{"op":"call","name":"ui","args":[{}]}"#,
        ] {
            assert!(
                replay(line.as_bytes(), io::sink())
                    .unwrap_err()
                    .to_string()
                    .starts_with("Replay line 1:"),
                "{line}"
            );
        }
    }

    #[test]
    fn completion_is_separate_from_readiness_coverage_and_cleanup() {
        let mut status = json!({"ready":true,"hits":1,"done":false,"failed":false});
        let ready = status_summary(&status, None);
        assert_eq!(ready["ready"], true);
        assert_eq!(ready["completed"], false);
        assert!(ready.get("released").is_none());
        status["done"] = json!(true);
        let result = json!({"detached":true,"registers_restored":true,"cleanup_errors":[],
            "stop_error":null,"stop_reason":"hit_limit","coverage_complete":false,"coverage_lost_threads":[12]});
        let complete = status_summary(&status, Some(&result));
        assert_eq!(complete["completed"], true);
        assert_eq!(complete["released"], true);
        assert_eq!(complete["coverageComplete"], false);
        assert_eq!(complete["failed"], false);
        for key in [
            "registers_restored",
            "detached",
            "cleanup_errors",
            "stop_error",
        ] {
            let mut damaged = result.clone();
            damaged[key] = match key {
                "stop_error" => json!("could not stop"),
                "cleanup_errors" => json!(["stop failure"]),
                _ => json!(false),
            };
            let failed = status_summary(&status, Some(&damaged));
            assert_eq!(failed["failed"], true);
            assert_eq!(failed["hits"], 1);
        }
        assert_eq!(
            status_summary(&status, Some(&json!({"error":"unavailable"})))["released"],
            false
        );
    }

    #[test]
    fn recycled_pid_and_opaque_process_lifetime() {
        let identity = test_identity();
        assert!(same_process(&identity, &json!({"pid":83,"creation_filetime":u64::MAX})).is_ok());
        assert!(
            same_process(&identity, &json!({"pid":83,"creation_filetime":u64::MAX-1})).is_err()
        );
        assert!(same_process(&identity, &json!({"pid":84,"creation_filetime":u64::MAX})).is_err());
    }

    #[test]
    fn lookup_scopes_evidence_to_the_running_image_and_offset() -> Result<()> {
        let root =
            std::env::current_exe()?.with_file_name(format!("catalog-{}", std::process::id()));
        std::fs::create_dir(&root)?;
        let path = root.join("knowledge.sqlite");
        let mut db = Store::open(&path)?;
        for digest in ["a", "b"] {
            db.put_image(&gatekit_candlekeep::Image {
                sha256: digest.repeat(64),
                name: "game.exe".into(),
                product: "game".into(),
                build: "1".into(),
                variant: digest.into(),
                image_size: 4096,
            })?;
        }
        let at = |image: &str, rva| Location {
            image_sha256: image.repeat(64),
            rva,
        };
        let symbol = db.symbolize(&at("a", 16), "function", Some("Sample"), "test")?;
        db.bind(&symbol.id, &at("b", 16), None, "other image", "test")?;
        db.bind(&symbol.id, &at("a", 32), None, "other offset", "test")?;
        db.note(&symbol.id, "Location only", "test")?;
        db.record_findings(&[gatekit_candlekeep::research::Finding {
            subject: "fixture.sample".into(),
            author: "test".into(),
            provenance: None,
            fact: gatekit_candlekeep::research::Fact::Subject {
                name: "Sample".into(),
                kind: "function".into(),
                scope: "fixture".into(),
                symbols: vec![gatekit_candlekeep::research::SymbolRef {
                    name: "Sample".into(),
                    kind: "function".into(),
                    location: at("a", 16),
                }],
            },
        }])?;
        drop(db);
        let reader = Store::open_read_only(&path)?;
        let image = "A".repeat(64);
        let result = lookup(Some(&reader), &image, 16)?;
        let found = &result["symbols"][0];
        assert_eq!(found["id"], symbol.id);
        assert_eq!(found["notes"][0]["text"], "Location only");
        assert_eq!(found["bindings"].as_array().unwrap().len(), 1);
        assert_eq!(found["bindings"][0]["location"], json!(at("a", 16)));
        assert_eq!(lookup(Some(&reader), &image, 17)?["symbols"], json!([]));
        assert!(lookup(None, &image, 16)?.get("symbols").is_none());
        let mut queries = tools::Queries::default();
        let scope = test_scope();
        let mut query = |line: &str| queries.query(&scope, Some(&reader), line);
        let batch = query("lookup 0x10 17 16")?;
        let revision = reader.at_many_with_revision(&[])?.0;
        for row in batch.as_array().unwrap() {
            assert_eq!(row["catalog_revision"], revision);
        }
        assert_eq!(query(&format!("lookup --image {image} 16"))?, result);
        assert!(query("lookup --image ab 16").is_err());
        assert!(query(&format!("lookup --image {image}")).is_err());
        assert_eq!(
            query("resolve --all Sample")?[0]["bindings"]
                .as_array()
                .unwrap()
                .len(),
            3
        );
        assert_eq!(
            query(&format!("resolve --image {image} Sample"))?[0]["bindings"]
                .as_array()
                .unwrap()
                .len(),
            2
        );
        assert_eq!(
            query("resolve Sample")?[0]["bindings"]
                .as_array()
                .unwrap()
                .len(),
            1
        );
        assert!(query("resolve --image invalid Sample").is_err());
        assert!(query("resolve --all").is_err());
        assert_eq!(batch[0], query("lookup 16")?);
        assert_eq!(batch[1]["symbols"], json!([]));
        assert_eq!(batch[0], batch[2]);
        let bindings = batch[0]["symbols"][0]["bindings"].as_array().unwrap();
        assert_eq!(bindings.len(), 1);
        assert_eq!(bindings[0]["location"], json!(at("b", 16)));
        assert!(query("lookup 16 0x100000000").is_err());
        assert!(query("lookup").is_err());
        assert!(query(&format!("lookup {}", "16 ".repeat(65))).is_err());
        assert_eq!(query("subjects Sample")?, json!(["fixture.sample"]));
        assert_eq!(
            query("history fixture.sample")?[0]["finding"]["subject"],
            "fixture.sample"
        );
        let review = query("review fixture.sample read")?;
        assert_eq!(review["target"]["executable"], scope.identity.image);
        assert_eq!(review["target"]["renderer"], scope.identity.renderer);
        assert_eq!(review["review"], Value::Null);
        assert!(query("review fixture.sample action other").is_err());
        assert!(query("receipt fixture.sample missing").is_err());
        let source = tools::Catalog::Database(path.clone());
        let before = source.open()?.unwrap().at_many_with_revision(&[])?.0;
        Store::open(&path)?.note(&symbol.id, "Updated before inspection", "test")?;
        let (revision, rows) = source
            .open()?
            .unwrap()
            .at_many_with_revision(&[at("b", 16)])?;
        assert!(revision > before);
        assert_eq!(
            rows[0][0].notes.last().unwrap().text,
            "Updated before inspection"
        );
        assert_eq!(reader.at_many_with_revision(&[])?.0, revision);
        assert_eq!(query("lookup 16")?["catalog_revision"], revision);
        drop(reader);
        std::fs::remove_dir_all(root)?;
        Ok(())
    }

    #[test]
    fn catalog_candidate_keeps_aliases_and_partial_scope() {
        let mut evidence = json!({
            "identity":{"renderer":"dx11","build":27290467,"image":"a".repeat(64),"session":"fixture"},
            "target":{"current":true},"selected":{"object":{"token":"fixture:3"}},
            "catalog":{"location":{"rva":32},"symbols":[{"id":"ck:1","revision":6},{"id":"ck:2","revision":7}]},
            "summary":{"completed":true,"failed":false,"ready":true,"hits":2,"coverageComplete":false}
        });
        let note = note_candidate(&evidence, "digest").unwrap();
        assert_eq!(note["symbols"], evidence["catalog"]["symbols"]);
        assert!(
            note["note"]
                .as_str()
                .unwrap()
                .contains("Coverage complete = false")
        );
        evidence["target"]["current"] = json!(false);
        assert!(note_candidate(&evidence, "digest").is_none());
        evidence["target"]["current"] = json!(true);
        evidence["summary"]["failed"] = json!(true);
        assert!(note_candidate(&evidence, "digest").is_none());
    }

    #[test]
    fn live_input_allows_escaped_editor_drafts_and_bounds_the_envelope() {
        let source = format!(":provider guild/points\n{}", "\"\n".repeat(8000));
        let edit = json!({"op":"action","name":"setConsole","args":[7,true,{"tab":"script","text":source}]});
        let mut input = format!("{edit}\n");
        assert!(input.len() > 16 * 1024);
        input.push_str(&"x".repeat(LIMIT + 1));
        let (tx, rx) = mpsc::sync_channel(2);
        read_commands(input.as_bytes(), tx);
        assert!(matches!(rx.recv().unwrap(), Input::Command(Ok(v)) if v == edit));
        assert!(matches!(rx.recv().unwrap(), Input::Command(Err(_))));
        assert!(rx.recv().is_err());
    }

    #[test]
    fn package_invocations_keep_tokens_and_reject_duplicate_record_fields() {
        let (tx, rx) = mpsc::sync_channel(3);
        let input = concat!(
            r#"{"op":"action","name":"inapi.invoke","args":["sample/shop/stock","18446744073709551615","7",{"bin":1}]}"#,
            "\n",
            r#"{"op":"action","name":"inapi.invoke","args":["sample/shop/stock","18446744073709551615","7",{"bin":1,"bin":2}]}"#,
            "\n",
        );
        read_commands(input.as_bytes(), tx);
        let Input::Command(Ok(command)) = rx.recv().unwrap() else {
            panic!("expected a valid package invocation");
        };
        assert_eq!(command["args"][1], "18446744073709551615");
        assert!(matches!(rx.recv().unwrap(), Input::Command(Err(_))));
        assert!(rx.recv().is_err());
    }

    #[test]
    fn inapi_stdin_keeps_instance_strings_and_rejects_duplicate_fields() {
        let (tx, rx) = mpsc::sync_channel(4);
        let input = concat!(
            r#"{"op":"call","name":"inapi.character.health","args":[{"world":1,"uuid":"00112233-4455-6677-8899-aabbccddeeff","instance":"108086395351860760"}]}"#,
            "\n",
            r#"{"op":"call","name":"inapi.character.snapshot","args":[{"world":1,"uuid":"00112233-4455-6677-8899-aabbccddeeff","instance":"1","instance":"2"}]}"#,
            "\n",
            r#"{"op":"call","name":"inapi.character.position","args":[{"world":1,"uuid":"00112233-4455-6677-8899-aabbccddeeff","instance":108086395351860760}]}"#,
            "\n",
        );
        read_commands(input.as_bytes(), tx);
        assert!(
            matches!(rx.recv().unwrap(), Input::Command(Ok(v)) if v["args"][0]["instance"] == "108086395351860760")
        );
        assert!(
            matches!(rx.recv().unwrap(), Input::Command(Err(e)) if e.to_string().contains("duplicate field"))
        );
        assert!(matches!(rx.recv().unwrap(), Input::Command(Err(_))));
        assert!(rx.recv().is_err());
    }

    #[test]
    fn inapi_stdin_accepts_a_search_result_and_rejects_duplicate_nested_keys() {
        let (tx, rx) = mpsc::sync_channel(4);
        let input = concat!(
            r#"{"op":"call","name":"inapi.world.nearby","args":[{"x":1,"y":2,"z":3},15]}"#,
            "\n",
            r#"{"op":"call","name":"inapi.character.snapshots","args":[{"world":1,"revision":2,"age_micros":3,"characters":[{"world":1,"uuid":"00112233-4455-6677-8899-aabbccddeeff","instance":"18446744073709551615","x":1,"y":2,"z":3}],"containers":[]}]}"#,
            "\n",
            r#"{"op":"call","name":"inapi.character.snapshots","args":[[{"world":1,"uuid":"00112233-4455-6677-8899-aabbccddeeff","instance":"1","inst\u0061nce":"2"}]]}"#,
            "\n",
            r#"{"op":"call","name":"inapi.world.nearby","args":[{"x":1,"y":2,"y":3,"z":3},15]}"#,
            "\n",
        );
        read_commands(input.as_bytes(), tx);
        assert!(matches!(rx.recv().unwrap(), Input::Command(Ok(v)) if v["args"][1] == 15));
        assert!(matches!(rx.recv().unwrap(), Input::Command(Ok(v)) if
            v["args"][0]["characters"][0]["instance"] == "18446744073709551615"));
        assert!(matches!(rx.recv().unwrap(), Input::Command(Err(_))));
        assert!(matches!(rx.recv().unwrap(), Input::Command(Err(_))));
        assert!(rx.recv().is_err());
    }

    #[test]
    fn inapi_stdin_preserves_both_open_targets_and_ticket_and_rejects_duplicates() {
        let (tx, rx) = mpsc::sync_channel(5);
        let input = concat!(
            r#"{"op":"call","name":"inapi.character.open","args":[{"world":7,"player":2,"uuid":"00112233-4455-6677-8899-aabbccddeeff","instance":"9007199254740992"},{"world":7,"uuid":"11223344-5566-7788-99aa-bbccddeeff00","instance":"9007199254740993"}]}"#,
            "\n",
            r#"{"op":"call","name":"inapi.open.status","args":[{"world":7,"id":"18446744073709551615"}]}"#,
            "\n",
            r#"{"op":"call","name":"inapi.character.open","args":[{"world":7,"player":2,"pl\u0061yer":3,"uuid":"00112233-4455-6677-8899-aabbccddeeff","instance":"1"},{"world":7,"uuid":"11223344-5566-7788-99aa-bbccddeeff00","instance":"2"}]}"#,
            "\n",
            r#"{"op":"call","name":"inapi.character.open","args":[{"world":7,"player":2,"uuid":"00112233-4455-6677-8899-aabbccddeeff","instance":"1"},{"world":7,"uuid":"11223344-5566-7788-99aa-bbccddeeff00","instance":"2","inst\u0061nce":"3"}]}"#,
            "\n",
            r#"{"op":"call","name":"inapi.open.cancel","args":[{"world":7,"id":"1","id":"2"}]}"#,
            "\n",
        );
        read_commands(input.as_bytes(), tx);
        assert!(matches!(rx.recv().unwrap(), Input::Command(Ok(v)) if
            v["args"][0]["instance"] == "9007199254740992" &&
            v["args"][1]["instance"] == "9007199254740993"));
        assert!(matches!(rx.recv().unwrap(), Input::Command(Ok(v)) if
            v["args"][0]["id"] == "18446744073709551615"));
        for _ in 0..3 {
            assert!(
                matches!(rx.recv().unwrap(), Input::Command(Err(e)) if e.to_string().contains("duplicate field"))
            );
        }
        assert!(rx.recv().is_err());
    }

    #[test]
    fn inapi_stdin_keeps_a_preassigned_open_key_across_identical_deliveries() {
        let (tx, rx) = mpsc::sync_channel(4);
        let submit = r#"{"op":"call","name":"inapi.character.open_with","args":[{"world":7,"player":2,"uuid":"00112233-4455-6677-8899-aabbccddeeff","instance":"9007199254740992"},{"world":7,"uuid":"11223344-5566-7788-99aa-bbccddeeff00","instance":"9007199254740993"},{"world":7,"session":"18446744073709551615","id":"9007199254740993"}]}"#;
        let ambiguous = submit.replace(r#""id":"#, r#""\u0069d":"1","id":"#);
        let input = format!(
            "{{\"op\":\"call\",\"name\":\"inapi.open.key\",\"args\":[]}}\n{submit}\n{submit}\n{ambiguous}\n"
        );
        read_commands(input.as_bytes(), tx);
        assert!(
            matches!(rx.recv().unwrap(), Input::Command(Ok(v)) if v["name"] == "inapi.open.key" && v["args"] == json!([]))
        );
        let expected: Value = serde_json::from_str(submit).unwrap();
        for _ in 0..2 {
            assert!(matches!(rx.recv().unwrap(), Input::Command(Ok(v)) if v == expected));
        }
        assert!(
            matches!(rx.recv().unwrap(), Input::Command(Err(e)) if e.to_string().contains("duplicate field"))
        );
        assert!(rx.recv().is_err());
    }

    #[test]
    fn inapi_stdin_preserves_stream_positions_and_rejects_duplicate_or_numeric_ids() {
        let next = r#"{"op":"call","name":"inapi.combat.next","args":[{"world":7,"session":"18446744073709551615","id":"9007199254740992","position":"9007199254740993"}]}"#;
        let stop = r#"{"op":"call","name":"inapi.combat.unsubscribe","args":[{"world":7,"session":"18446744073709551615","id":"9007199254740992"}]}"#;
        let lines = [
            r#"{"op":"call","name":"inapi.combat.subscribe","args":[]}"#.to_owned(),
            next.to_owned(),
            stop.to_owned(),
            next.replace(r#""position":"#, r#""position":"0","position":"#),
            next.replace(r#""9007199254740993""#, "9007199254740993"),
            stop.replace(r#""id":"#, r#""id":"2","id":"#),
            stop.replace(r#""9007199254740992""#, "9007199254740992"),
        ];
        let (tx, rx) = mpsc::sync_channel(lines.len());
        read_commands(lines.join("\n").as_bytes(), tx);
        for line in &lines[..3] {
            let expected: Value = serde_json::from_str(line).unwrap();
            assert!(matches!(rx.recv().unwrap(), Input::Command(Ok(v)) if v == expected));
        }
        for _ in 3..lines.len() {
            assert!(matches!(rx.recv().unwrap(), Input::Command(Err(_))));
        }
    }

    #[test]
    fn inapi_stdin_keeps_reaction_identity_across_delivery_and_rejects_ambiguous_fields() {
        let submit = r#"{"op":"call","name":"inapi.combat.accept","args":[{"world":7,"session":"18446744073709551615","question":"9007199254740992","option":"9007199254740993"},{"world":7,"session":"18446744073709551615","id":"1"}]}"#;
        let mut lines = vec![submit.to_owned(), submit.to_owned()];
        for (field, replacement) in [
            (r#""option":"#, r#""opti\u006fn":"1","option":"#),
            (r#""question":"#, r#""question":"1","question":"#),
            (r#""id":"#, r#""id":"1","id":"#),
            (
                r#""option":"9007199254740993""#,
                r#""option":9007199254740993"#,
            ),
            (r#""world":7"#, r#""world":7,"row":1"#),
            (r#""question":"#, r#""cost":0,"question":"#),
            (r#""option":"#, r#""action":"Target_Other","option":"#),
        ] {
            lines.push(submit.replace(field, replacement));
        }
        let (tx, rx) = mpsc::sync_channel(lines.len());
        read_commands(lines.join("\n").as_bytes(), tx);
        let expected: Value = serde_json::from_str(submit).unwrap();
        for _ in 0..2 {
            assert!(matches!(rx.recv().unwrap(), Input::Command(Ok(v)) if v == expected));
        }
        for _ in 2..lines.len() {
            assert!(matches!(rx.recv().unwrap(), Input::Command(Err(_))));
        }
        assert!(rx.recv().is_err());
    }

    #[test]
    fn activation_watch_delivers_one_terminal_notice_on_its_own_channel() {
        let ticket = json!({"world":1,"session":"9007199254740993","id":"2"});
        let request = json!({"op":"activationWatch","ticket":ticket});
        let mut watch = TicketWatch::new("activation");
        watch
            .command(&request, |_| Ok(json!({"watching":true,"ticket":ticket})))
            .unwrap();
        let receipt = json!({"ticket":ticket,"status":{"state":"Confirmed","dispatched":1}});
        let event = watch
            .notice(|line| {
                assert_eq!(line, &json!({"op":"activationNotice"}));
                Ok(receipt.clone())
            })
            .unwrap();
        assert_eq!(event, Some(json!({"event":"activation","receipt":receipt})));
        assert_eq!(watch.notice(|_| panic!("duplicate notice")).unwrap(), None);
    }

    #[test]
    fn reaction_watch_matches_the_session_and_never_consumes_an_open_receipt() {
        for raw in [
            r#"{"world":1,"id":"2"}"#,
            r#"{"world":1,"session":"1","\u0073ession":"2","id":"2"}"#,
            r#"{"world":1,"session":"01","id":"2"}"#,
            r#"{"world":1,"session":"1","id":"2","option":"1"}"#,
        ] {
            let request = format!(r#"{{"op":"reactionWatch","ticket":{raw}}}"#);
            assert!(parse_command(request.as_bytes()).is_err(), "{raw}");
        }
        let request = parse_command(
            br#"{"op":"reactionWatch","ticket":{"world":1,"session":"9007199254740993","id":"2"}}"#,
        )
        .unwrap();
        let ticket = &request["ticket"];
        let mut watch = TicketWatch::new("reaction");
        let ack = json!({"watching":true,"ticket":ticket});
        watch.command(&request, |_| Ok(ack.clone())).unwrap();
        assert!(
            watch
                .command(&request, |_| panic!("duplicate watch"))
                .is_err()
        );
        assert_eq!(
            watch
                .notice(|line| {
                    assert_eq!(line, &json!({"op":"reactionNotice"}));
                    Ok(Value::Null)
                })
                .unwrap(),
            None
        );
        for wrong in [
            json!({"ticket":{"world":1,"id":"2"},"error":"Stale"}),
            json!({"ticket":{"world":1,"session":"9007199254740992","id":"2"},"error":"Stale"}),
            json!({"ticket":ticket,"status":{"state":"Expired"}}),
            json!({"ticket":ticket,"status":{"state":"Pending"}}),
        ] {
            assert!(watch.notice(|_| Ok(wrong)).is_err());
        }
        let receipt = json!({"ticket":ticket,"status":{
            "state":"UnknownCompletion","dispatched":1,
            "actual_action":"Target_TestAttack","expected_cost":3,"spent":null
        }});
        assert_eq!(
            watch.notice(|_| Ok(receipt.clone())).unwrap(),
            Some(json!({"event":"reaction","receipt":receipt}))
        );
        assert_eq!(watch.notice(|_| panic!("duplicate event")).unwrap(), None);
        watch.command(&request, |_| Ok(ack)).unwrap();
        let stop = json!({"op":"reactionUnwatch"});
        watch
            .command(&stop, |line| {
                assert_eq!(line, &stop);
                Ok(json!({"watching":false}))
            })
            .unwrap();
        assert_eq!(
            watch.notice(|_| panic!("late wake after unwatch")).unwrap(),
            None
        );
    }

    #[test]
    fn open_watch_rejects_ambiguous_tickets_before_transport() {
        for raw in [
            r#"{"world":1,"id":"1","\u0069d":"2"}"#,
            r#"{"world":1,"id":2}"#,
            r#"{"world":1,"id":"02"}"#,
            r#"{"world":0,"id":"1"}"#,
            r#"{"world":1,"id":"0"}"#,
            r#"{"world":1,"id":"1","session":"2"}"#,
            r#"[1,"1"]"#,
        ] {
            let request = format!(r#"{{"op":"openWatch","ticket":{raw}}}"#);
            assert!(parse_command(request.as_bytes()).is_err(), "{raw}");
        }
    }

    #[test]
    fn open_watch_delivers_only_one_terminal_receipt_for_the_acknowledged_ticket() {
        let request =
            parse_command(br#"{"op":"openWatch","ticket":{"world":7,"id":"9007199254740993"}}"#)
                .unwrap();
        let ticket = &request["ticket"];
        let ack = json!({"watching":true,"ticket":ticket});
        let mut watch = TicketWatch::new("open");
        assert!(
            watch
                .command(&request, |_| Ok(
                    json!({"watching":true,"ticket":{"world":6,"id":"9007199254740993"}})
                ))
                .is_err()
        );
        assert_eq!(watch.notice(|_| panic!("not watching")).unwrap(), None);
        assert_eq!(
            watch
                .command(&request, |line| {
                    assert_eq!(line, &request);
                    Ok(ack.clone())
                })
                .unwrap(),
            ack
        );
        assert!(
            watch
                .command(&request, |_| panic!("replaced active watch"))
                .is_err()
        );
        assert_eq!(
            watch
                .notice(|line| {
                    assert_eq!(line, &json!({"op":"openNotice"}));
                    Ok(Value::Null)
                })
                .unwrap(),
            None
        );
        for invalid in [
            json!({"ticket":{"world":6,"id":"9007199254740993"},"error":"Stale"}),
            json!({"ticket":{"world":7,"id":"9007199254740992"},"status":{"state":"Confirmed"}}),
            json!({"ticket":ticket,"status":{"state":"Pending"}}),
            json!({"ticket":ticket,"status":{"state":"Confirmed"},"error":"Stale"}),
            json!({"ticket":ticket,"error":false}),
            json!({"ticket":ticket}),
        ] {
            assert!(watch.notice(|_| Ok(invalid)).is_err());
        }
        let receipt = json!({"ticket":ticket,"status":{"state":"Confirmed","ui_seen":true}});
        assert_eq!(
            watch.notice(|_| Ok(receipt.clone())).unwrap(),
            Some(json!({"event":"open","receipt":receipt}))
        );
        assert_eq!(watch.notice(|_| panic!("delivered twice")).unwrap(), None);
    }

    #[test]
    fn open_unwatch_drops_only_the_wait_and_allows_a_new_registration() {
        let ticket = json!({"world":2,"id":"5"});
        let request = json!({"op":"openWatch","ticket":ticket});
        let ack = json!({"watching":true,"ticket":ticket});
        let mut watch = TicketWatch::new("open");
        watch.command(&request, |_| Ok(ack.clone())).unwrap();
        let cancel = json!({"op":"openUnwatch"});
        assert!(watch.command(&cancel, |_| Ok(ack.clone())).is_err());
        assert!(watch.ticket.is_some());
        watch
            .command(&cancel, |line| {
                assert_eq!(line, &cancel);
                Ok(json!({"watching":false}))
            })
            .unwrap();
        assert_eq!(
            watch
                .notice(|_| panic!("late notice after cancellation"))
                .unwrap(),
            None
        );
        watch.command(&request, |_| Ok(ack)).unwrap();
        let stale = json!({"ticket":ticket,"error":"Stale"});
        assert_eq!(
            watch.notice(|_| Ok(stale.clone())).unwrap(),
            Some(json!({"event":"open","receipt":stale}))
        );
        assert!(watch.ticket.is_none());
    }

    #[test]
    fn bounded_requests_reject_unrelated_debugger_options() {
        let good = json!({"rva":2400,"duration_ms":1500,"max_hits":2,"until":"Drawn"});
        let decode = |v: Value| -> Result<()> { serde_json::from_value::<Observe>(v)?.validate() };
        assert!(decode(good.clone()).is_ok());
        for (key, value) in [
            ("rva", 0),
            ("duration_ms", 10001),
            ("max_hits", 129),
            ("pid", 0),
            ("address", 4),
        ] {
            let mut request = good.clone();
            request[key] = json!(value);
            assert!(decode(request).is_err());
        }
        let (tx, rx) = mpsc::sync_channel(8);
        let text = format!("{{}}\n{}\n{{}}\n", "a".repeat(1 << 16));
        read_commands(text.as_bytes(), tx);
        assert!(matches!(rx.recv().unwrap(),Input::Command(Ok(v)) if v==json!({})));
        assert!(matches!(rx.recv().unwrap(), Input::Command(Err(_))));
        assert!(rx.recv().is_err());
    }
}
