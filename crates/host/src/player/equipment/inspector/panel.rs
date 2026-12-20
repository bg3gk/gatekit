//! A keyboard-only view of the same commands as Manager. Input never runs
//! the resolver or writes the profile on the SDL thread.
use super::*;
use crate::player::developer::panel::{self as console, Surface};
use crate::ui::{
    self,
    console::Channel as UiChannel,
    registry::{Capability, Dispatch},
};
use std::{cell::RefCell, collections::BTreeSet};

const F10: u32 = 0x4000_0043;
const F5: u32 = 0x4000_003e;
const LEFT: u32 = 0x4000_0050;
const RIGHT: u32 = 0x4000_004f;
const UP: u32 = 0x4000_0052;
const DOWN: u32 = 0x4000_0051;
const ENTER: u32 = 13;
const DELETE: u32 = 127;
const ESC: u32 = 27;
const SHOT: u32 = b's' as u32;
const GIF: u32 = b'g' as u32;
const SERIES: u32 = b'p' as u32;
const STATUS: u32 = b'r' as u32;
const NAME: &str = "conflicts";
const CONTROLS: [(&str, u32); 4] = [
    ("previous", LEFT),
    ("next", RIGHT),
    ("preview.previous", UP),
    ("preview.next", DOWN),
];

fn provider() -> Owner {
    Owner {
        package: "gatekit/conflicts".into(),
        generation: 1,
    }
}

pub(super) fn channel(identity: inspector::Identity) -> Result<UiChannel, ui::Failure> {
    UiChannel::new(
        identity,
        Capability {
            owner: provider(),
            surface: NAME.into(),
            player: 0,
            authority: ui::Authority::GateKit,
            modes: ["panel_keyboard".into()].into(),
            actions: ["activate".into()].into(),
        },
    )
}

pub(super) struct Page {
    data: Json,
    caption: String,
}

impl Page {
    pub(super) fn capture(status: io::Result<Json>, labels: &Labels) -> Self {
        let mut lines = vec![
            labels.text("capture"),
            labels.text("capture_keys"),
            labels.text("return_keys"),
            String::new(),
        ];
        let data = match status {
            Err(error) => {
                lines.push(error.to_string());
                Json::Null
            }
            Ok(status) => {
                let result = &status["result"];
                lines.push(labels.text(&format!(
                    "capture_{}",
                    status["state"].as_str().unwrap_or("failed")
                )));
                if let Some(path) = result["path"].as_str() {
                    lines.push(path.to_owned());
                    let mut line = format!("{} × {}", result["width"], result["height"]);
                    if let Some(count) = result.get("frames").or_else(|| result.get("count")) {
                        line.push_str(&format!(
                            "   {} {count}   {} {}",
                            labels.text("samples"),
                            labels.text("missed"),
                            result["missed_intervals"]
                        ));
                    }
                    lines.push(line);
                }
                for detail in [
                    &status["error"],
                    &status["warning"],
                    &result["error"],
                    &result["warning"],
                ] {
                    if let Some(text) = detail.as_str() {
                        lines.push(text.to_owned());
                    }
                }
                status
            }
        };
        Self {
            data,
            caption: lines.join("\r\n"),
        }
    }

    fn media(&self, key: u32) -> Option<Local> {
        Some(match key {
            SHOT => Local::Capture("shot"),
            GIF => Local::Capture("gif"),
            SERIES => Local::Capture("series"),
            STATUS => Local::Status(self.data["ticket"].as_str()?.to_owned()),
            _ => return None,
        })
    }
    pub(super) fn from(result: Result<Json, String>, labels: &Labels) -> Self {
        let mut lines = vec![
            labels.text("title"),
            labels.text("keys"),
            labels.text("capture_keys"),
            String::new(),
        ];
        let data = match result {
            Err(error) => {
                lines.push(labels.text(&error));
                Json::Null
            }
            Ok(data) => {
                lines.extend(labels.lines(&data));
                if let Some(options) = data["alternatives"]
                    .as_array()
                    .filter(|a| !a.is_empty() && data["stale"] != true)
                {
                    let options = options
                        .iter()
                        .filter_map(Json::as_str)
                        .map(|id| {
                            let label = labels.alternative(id);
                            if data["choice"] == id {
                                format!("[{label}]")
                            } else {
                                label
                            }
                        })
                        .collect::<Vec<_>>()
                        .join("   ");
                    lines.push(format!("{}   {options}", labels.text("alternatives")));
                }
                data
            }
        };
        Self {
            data,
            caption: lines.join("\r\n"),
        }
    }

    fn command(&self, key: u32) -> Option<Command> {
        let data = &self.data;
        if key == F5 {
            return Some(Command::Show { id: None });
        }
        let id = data["id"].as_str()?.to_owned();
        if key == LEFT || key == RIGHT {
            let neighbour = if key == LEFT { "previous" } else { "next" };
            return Some(Command::Show {
                id: Some(data[neighbour].as_str()?.to_owned()),
            });
        }
        if data["stale"] == true {
            return None;
        }
        match key {
            DELETE if data["inputs"]["preference"].is_object() => Some(Command::Reset { id }),
            ENTER if data["preview"].is_object() => Some(Command::Apply {
                id,
                choice: data["choice"].as_str()?.to_owned(),
            }),
            UP | DOWN => {
                let options = data["alternatives"]
                    .as_array()
                    .filter(|items| !items.is_empty())?;
                let count = options.len();
                let index = options.iter().position(|v| *v == data["choice"]);
                let next = if key == UP {
                    (index.unwrap_or(0) + count - 1) % count
                } else {
                    index.map_or(0, |i| (i + 1) % count)
                };
                Some(Command::Preview {
                    id,
                    choice: options[next].as_str()?.to_owned(),
                })
            }
            _ => None,
        }
    }

    fn snapshot(
        &self,
        surface: &ui::Surface,
        revision: u64,
        update: u64,
    ) -> Result<ui::Snapshot, ui::Failure> {
        let make = |id, role: &str, key: &str| ui::Node {
            id,
            parent: (id != 1).then_some(1),
            role: role.into(),
            key: Some(key.into()),
            text: None,
            command: None,
            command_parameter: None,
            parameter_binding: None,
            visible: Some(true),
            enabled: Some(true),
            selected: None,
            bounds: None,
            actions: BTreeSet::new(),
        };
        let mut root = make(1, "Panel", NAME);
        root.text = Some(self.caption.clone());
        let mut nodes = vec![root];
        for (id, key, field) in [(2, "record", "id"), (3, "preview", "choice")] {
            if let Some(value) = self.data[field].as_str() {
                let mut item = make(id, "Status", key);
                item.command_parameter = Some(value.to_owned());
                nodes.push(item);
            }
        }
        for (index, (key, control)) in CONTROLS.iter().enumerate() {
            let mut node = make(index as u64 + 4, "Command", key);
            node.command = Some((*key).into());
            node.command_parameter = match self.command(*control) {
                Some(Command::Show { id }) => id,
                Some(Command::Preview { choice, .. }) => Some(choice),
                _ => None,
            };
            node.enabled = Some(node.command_parameter.is_some());
            node.actions.insert("activate".into());
            nodes.push(node);
        }
        ui::Snapshot::new(
            surface.clone(),
            revision,
            update,
            ui::Authority::GateKit,
            None,
            nodes,
        )
    }
}

/// Published only while a keyboard panel already owns the foreground. No
/// semantic request can open a panel, synthesize input, apply or reset a rule.
struct Publication {
    channel: Arc<UiChannel>,
    surface: ui::Surface,
    update: u64,
    revision: u64,
    pending: Option<Dispatch>,
}

impl Publication {
    fn open(channel: Arc<UiChannel>, generation: u64) -> Self {
        let id = &channel.identity;
        let surface = ui::Surface {
            profile: id.profile.clone(),
            process_instance: id.session.clone(),
            build: id.image.clone(),
            surface: NAME.into(),
            player: 0,
            input_mode: "panel_keyboard".into(),
            generation,
        };
        Self {
            channel,
            surface,
            revision: 0,
            update: 0,
            pending: None,
        }
    }

    fn refresh(&mut self, page: &Page, revision: u64, mut submit: impl FnMut(Command) -> bool) {
        self.update = self.update.saturating_add(1);
        let Ok(mut registry) = self.channel.try_registry() else {
            return;
        };
        let owner = provider();
        if self.revision != revision {
            if let Some(dispatch) = self.pending.take() {
                let result = if page.data.is_object() {
                    Ok(())
                } else {
                    Err(ui::Failure::Stale)
                };
                let _ = registry.acknowledge(&owner, dispatch, self.update, result);
            }
            if page
                .snapshot(&self.surface, revision, self.update)
                .and_then(|tree| registry.publish_active(&owner, tree))
                .is_err()
            {
                self.channel.visible.store(false, Ordering::Release);
                return;
            }
            self.revision = revision;
            self.channel.visible.store(true, Ordering::Release);
        }
        let Ok(Some(dispatch)) = registry.dispatch(&owner, &self.surface, self.update) else {
            return;
        };
        let command = registry
            .snapshot(0, NAME)
            .and_then(|tree| tree.inspect(&dispatch.target))
            .ok()
            .filter(|_| dispatch.action == "activate")
            .and_then(|node| node.key.as_deref())
            .and_then(|name| CONTROLS.iter().find(|(key, _)| *key == name))
            .and_then(|(_, control)| page.command(*control));
        if command.is_some_and(&mut submit) {
            self.pending = Some(dispatch);
            self.channel.visible.store(false, Ordering::Release);
        } else {
            let _ = registry.acknowledge(&owner, dispatch, self.update, Err(ui::Failure::Busy));
        }
    }
}

impl Drop for Publication {
    fn drop(&mut self) {
        self.channel.close();
    }
}

#[derive(Default)]
struct State {
    publication: Option<Publication>,
    surface: Option<Surface>,
    held: BTreeSet<u32>,
    request: u64,
    pending: bool,
    page: Option<Page>,
}

impl State {
    fn submit(&mut self, runtime: &Runtime, command: impl Into<Local>) -> bool {
        if self
            .surface
            .as_ref()
            .is_none_or(|surface| !surface.active())
        {
            return false;
        }
        let Some(id) = self.request.checked_add(1) else {
            return false;
        };
        if runtime.commands.try_send((id, command.into())).is_ok() {
            if let Some(p) = &self.publication {
                p.channel.visible.store(false, Ordering::Release);
            }
            self.request = id;
            self.pending = true;
            runtime.wake.notify();
            return true;
        }
        false
    }

    fn close(&mut self) {
        self.publication = None;
        self.surface = None;
        self.page = None;
        self.pending = false;
    }
}

thread_local! { static STATE: RefCell<State> = RefCell::default(); }

pub(in crate::player) fn panel_open() -> bool {
    STATE.with_borrow(|state| state.surface.is_some())
}

pub(super) fn close() {
    STATE.with_borrow_mut(State::close);
}

fn active() -> Option<Arc<Runtime>> {
    let guard = CURRENT.try_read().ok()?;
    guard
        .as_ref()
        .filter(|r| r.interactive && !r.stop.load(Ordering::Acquire))
        .cloned()
}

pub(in crate::player) fn refresh() {
    if !panel_open() {
        return;
    }
    STATE.with_borrow_mut(|state| {
        let Some(runtime) = active() else {
            state.close();
            return;
        };
        let Some(surface) = state.surface.as_ref().filter(|s| s.active()) else {
            state.close();
            state.held.clear();
            return;
        };
        if let Ok(mut output) = runtime.output.try_lock()
            && let Some((id, page)) = output.take()
            && state.pending
            && state.request == id
        {
            if !surface.write(&page.caption) || !surface.active() {
                state.close();
                return;
            }
            // Opening can race worker startup. Its first reply guarantees
            // that registration has finished and the page belongs to us.
            if state.publication.is_none() {
                state.publication = runtime
                    .semantic
                    .get()
                    .map(|channel| Publication::open(channel.clone(), id));
            }
            state.page = Some(page);
            state.pending = false;
        }
        if state.pending
            && let Some(p) = &mut state.publication
            && p.pending.is_some()
        {
            p.update = p.update.saturating_add(1);
            if let Ok(mut registry) = p.channel.try_registry() {
                let _ = registry.dispatch(&provider(), &p.surface, p.update);
            }
        }
        if !state.pending
            && let Some(mut publication) = state.publication.take()
        {
            if let Some(page) = state.page.take() {
                publication.refresh(&page, state.request, |command| {
                    state.submit(&runtime, command)
                });
                state.page = Some(page);
            }
            state.publication = Some(publication);
        }
    })
}

pub(in crate::player) unsafe fn keyboard(event: *const u8) -> bool {
    let kind = unsafe { event.cast::<u32>().read_unaligned() };
    if !matches!(kind, 0x300 | 0x301) {
        return false;
    }
    let key = unsafe { event.add(20).cast::<u32>().read_unaligned() };
    let mods = unsafe { event.add(24).cast::<u16>().read_unaligned() };
    let repeat = unsafe { *event.add(13) != 0 };
    STATE.with_borrow_mut(|state| {
        if state
            .surface
            .as_ref()
            .is_some_and(|surface| !surface.active())
        {
            state.close();
            state.held.clear();
            return false;
        }
        if kind == 0x301 {
            return state.held.remove(&key);
        }
        if repeat || state.held.contains(&key) {
            return state.held.contains(&key);
        }
        let show = key == F10 && mods & 0xc0 != 0 && mods & 3 != 0;
        if !show && state.surface.is_none() {
            return false;
        }
        let Some(runtime) = active() else {
            return false;
        };
        if state.surface.is_none() {
            if console::is_open() {
                return false;
            }
            let Some(surface) = Surface::open(470) else {
                return false;
            };
            state.surface = Some(surface);
            if !state.submit(&runtime, Command::Show { id: None }) {
                state.close();
                return false;
            }
        } else if show || key == ESC {
            state.close();
        } else if mods & 0x0fc3 == 0 && matches!(key, SHOT | GIF | SERIES | STATUS) {
            if !state.pending
                && let Some(command) = state.page.as_ref().and_then(|p| p.media(key))
            {
                state.submit(&runtime, command);
            }
        } else if matches!(key, LEFT | RIGHT | UP | DOWN | F5 | ENTER | DELETE) {
            if !state.pending
                && let Some(command) = state.page.as_ref().and_then(|p| p.command(key))
            {
                state.submit(&runtime, command);
            }
        } else {
            return false;
        }
        state.held.insert(key);
        true
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const GUIDE: &str = include_str!("../../../../UI.md");

    #[test]
    fn recording_status_is_local_and_cannot_save_a_conflict_choice() {
        for locale in ["en", "ru"] {
            let labels = Labels::new(locale).unwrap();
            let summary = Page::from(Ok(json!({"count":0})), &labels);
            assert!(matches!(summary.media(GIF), Some(Local::Capture("gif"))));
            assert!(summary.media(STATUS).is_none());
            let page = Page::capture(
                Ok(json!({"state":"published","ticket":"n","result":{
                "path":"frames","width":1280,"height":720,"count":47,"missed_intervals":3,
                "warning":"limited"}})),
                &labels,
            );
            assert!(
                page.caption.contains("1280 × 720")
                    && page.caption.contains("47")
                    && page.caption.contains("limited")
            );
            assert!(matches!(page.media(STATUS),Some(Local::Status(s)) if s=="n"));
            assert!(page.command(ENTER).is_none() && page.command(DELETE).is_none());
            assert!(matches!(page.command(F5), Some(Command::Show { id: None })));
        }
    }

    struct Client {
        channel: Arc<UiChannel>,
        ui: ui::console::Console,
    }

    impl Client {
        fn new() -> Self {
            let channel = Arc::new(
                channel(inspector::Identity {
                    profile: "profile".into(),
                    session: "fixture".into(),
                    created: 1,
                    pid: 2,
                    renderer: "dx11".into(),
                    image: "image".into(),
                    build: 3,
                })
                .unwrap(),
            );
            Self {
                channel,
                ui: ui::console::Console::default(),
            }
        }
        fn eval(&mut self, request: &Json) -> Result<Json, String> {
            let result = self.ui.execute(Some(self.channel.clone()), request, false);
            self.ui.finish(result.is_ok())?;
            result
        }
        fn ticket(&mut self, id: &str) -> Json {
            self.eval(&json!({"op":"ticket","player":0,"id":id}))
                .unwrap()
        }
        fn preview(&mut self) -> Json {
            let requests = guide();
            let step = self.eval(&requests[3]).unwrap();
            assert_eq!(step["enabled"], true);
            assert!(step["parameter"].is_string());
            let mut action = requests[4].clone();
            assert_eq!(action["selector"], requests[3]["selector"]);
            action["stamp"] = step["stamp"].clone();
            action["expected"]["command_parameter"] = step["parameter"].clone();
            action
        }
    }

    fn sample(choice: Option<&str>) -> Page {
        Page::from(
            Ok(json!({
                "id":"a","index":1,"count":2,"previous":"b","next":"b","choice":choice,
                "alternatives":["baseline","publisher/mod"],"inputs":{}
            })),
            &Labels::new("en").unwrap(),
        )
    }

    fn guide() -> Vec<Json> {
        GUIDE
            .split_once("## Read the result")
            .unwrap()
            .0
            .split("~~~jsonl")
            .skip(1)
            .flat_map(|block| block.split_once("~~~").unwrap().0.trim().lines())
            .map(|line| {
                let mut request = serde_json::from_str::<Json>(line).unwrap();
                assert_eq!(request["op"], "call");
                assert_eq!(request["name"], "ui");
                assert_eq!(request["args"].as_array().unwrap().len(), 1);
                request["args"][0].take()
            })
            .collect()
    }

    #[test]
    fn published_panel_and_guide_require_an_independent_observation() {
        let mut client = Client::new();
        let listed = guide();
        assert!(
            client
                .eval(&listed[0])
                .unwrap()
                .as_array()
                .unwrap()
                .is_empty()
        );
        let mut publication = Publication::open(client.channel.clone(), 1);
        publication.refresh(&sample(None), 1, |_| panic!("No committed action"));
        assert_eq!(client.eval(&listed[0]).unwrap()[0]["authority"], "GateKit");
        assert_eq!(client.eval(&listed[1]).unwrap()["parameter"], "a");
        let children = client.eval(&listed[2]).unwrap();
        assert_eq!(children["nodes"].as_array().unwrap().len(), 4);
        assert_eq!(children["nodes"][0]["parent"], 1);
        let mut request = listed[1].clone();
        request["selector"]["key"] = json!("conflicts");
        let parent = client.eval(&request).unwrap();
        request["selector"] = json!({"within":parent["id"],"key":"record"});
        assert_eq!(client.eval(&request).unwrap()["parameter"], "a");
        let mut foreign = listed[1].clone();
        foreign["player"] = json!(1);
        assert!(client.eval(&foreign).is_err());
        request["selector"] = json!({"key":"apply"});
        assert!(client.eval(&request).is_err());
        let action = client.preview();
        let id = client.eval(&action).unwrap()["ticket"]
            .as_str()
            .unwrap()
            .to_owned();
        assert_eq!(id, "1");
        assert_eq!(
            client.eval(&listed[5]).unwrap()["events"][0]["state"],
            "Accepted"
        );
        publication.refresh(&sample(None), 1, |cmd| {
            assert!(matches!(cmd,Command::Preview{choice,id} if choice=="baseline" && id=="a"));
            true
        });
        let receipt = client.ticket(&id);
        assert_eq!(receipt["events"][1]["state"], "Dispatched");
        assert!(client.eval(&listed[1]).is_err());
        publication.refresh(&sample(Some("baseline")), 2, |_| {
            panic!("Duplicate command")
        });
        let receipt = client.ticket(&id);
        assert_eq!(receipt["events"][2]["state"], "Applied");
        assert_eq!(receipt["events"][3]["state"], "Observed");
        drop(publication);
        assert!(
            client
                .eval(&listed[0])
                .unwrap()
                .as_array()
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn failed_lines_stale_stamps_and_closure_during_a_read_cannot_leak_commands() {
        let mut client = Client::new();
        let mut publication = Publication::open(client.channel.clone(), 1);
        publication.refresh(&sample(None), 1, |_| unreachable!());
        let action = client.preview();
        let staged = client
            .ui
            .execute(Some(client.channel.clone()), &action, false)
            .unwrap();
        client.ui.finish(false).unwrap();
        assert!(
            client
                .eval(&json!({"op":"ticket","player":0,"id":staged["ticket"]}))
                .is_err()
        );
        publication.refresh(&sample(None), 1, |_| panic!("Failed line has no effects"));
        let action = client.preview();
        let id = client.eval(&action).unwrap()["ticket"]
            .as_str()
            .unwrap()
            .to_owned();
        let stamp = client.eval(&guide()[0]).unwrap()[0]["stamp"].clone();
        let read = client.channel.try_registry().unwrap();
        drop(publication);
        drop(read);
        assert_eq!(
            client.ticket(&id)["events"][1]["reason"]["kind"],
            "Cancelled"
        );
        let mut next = Publication::open(client.channel.clone(), 2);
        next.refresh(&sample(None), 2, |_| {
            panic!("Old command cannot cross generations")
        });
        let mut stale = client.preview();
        stale["stamp"] = stamp;
        assert_eq!(client.eval(&stale).unwrap_err(), "UI Stale");
        let request = json!({"op":"invoke","player":0,"surface":"conflicts","stamp":"x","selector":{"key":"next"},
            "action":"activate","expected":{"key":"record"},"updates":3});
        assert!(
            client
                .ui
                .execute(Some(client.channel.clone()), &request, true)
                .is_err()
        );
        assert!(client.ui.execute(None, &request, false).is_err());
        let action = client.preview();
        let id = client.eval(&action).unwrap()["ticket"]
            .as_str()
            .unwrap()
            .to_owned();
        next.refresh(&sample(None), 2, |_| false);
        assert_eq!(client.ticket(&id)["events"][2]["reason"]["kind"], "Busy");
        next.refresh(&sample(None), 2, |_| panic!("No retry"));
    }

    #[test]
    fn only_a_live_preview_can_be_saved_and_held_keys_release_once() {
        let labels = Labels::new("en").unwrap();
        let mut data = json!({
            "id":"a", "index":1, "count":2, "previous":"b","next":"b",
            "alternatives":["baseline","publisher/mod"], "inputs":{},
        });
        let page = Page::from(Ok(data.clone()), &labels);
        assert!(page.command(ENTER).is_none());
        assert!(page.command(DELETE).is_none());
        assert!(matches!(page.command(RIGHT),Some(Command::Show {id:Some(next)}) if next == "b"));
        assert!(
            matches!(page.command(UP),Some(Command::Preview {id,choice}) if id == "a" && choice == "publisher/mod")
        );
        data["choice"] = json!("publisher/mod");
        data["preview"] = json!({"reason":"Player","value":{"Flag":false}});
        let page = Page::from(Ok(data.clone()), &labels);
        assert!(
            matches!(page.command(ENTER),Some(Command::Apply {id,choice}) if id == "a" && choice == "publisher/mod")
        );
        data["stale"] = json!(true);
        let page = Page::from(Ok(data), &labels);
        assert!(page.command(ENTER).is_none());
        assert!(page.command(UP).is_none());
        assert!(matches!(page.command(F5), Some(Command::Show { id: None })));

        STATE.with_borrow_mut(|state| {
            state.held.insert(ENTER);
        });
        let mut event = [0u8; 56];
        event[..4].copy_from_slice(&0x300u32.to_ne_bytes());
        event[20..24].copy_from_slice(&ENTER.to_ne_bytes());
        event[13] = 1;
        assert!(unsafe { keyboard(event.as_ptr()) });
        event[..4].copy_from_slice(&0x301u32.to_ne_bytes());
        assert!(unsafe { keyboard(event.as_ptr()) });
        assert!(!unsafe { keyboard(event.as_ptr()) });
    }
}
