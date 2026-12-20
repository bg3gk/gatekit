//! Publish the console viewport for semantic queries.
//! A queued GPUI frame cannot establish pixel visibility.
use super::layout::View;
use crate::contracts::Owner;
use crate::ui::{self, console::Channel, registry::Capability};
use gatekit_session::inspector::Identity;
use std::sync::{Arc, atomic::Ordering};

const NAME: &str = "console";
const MODE: &str = "panel_keyboard";

fn owner() -> Owner {
    Owner {
        package: "gatekit/console".into(),
        generation: 1,
    }
}

pub(in crate::player::developer) fn channel(identity: Identity) -> Result<Channel, ui::Failure> {
    Channel::new(
        identity,
        Capability {
            owner: owner(),
            surface: NAME.into(),
            player: 0,
            authority: ui::Authority::GateKit,
            modes: [MODE.into()].into(),
            actions: Default::default(),
        },
    )
}

pub(super) struct Publication {
    channel: Arc<Channel>,
    generation: u64,
    revision: u64,
    pending: Option<View>,
    focused: bool,
}

impl Publication {
    pub fn open(channel: Arc<Channel>, generation: u64) -> Self {
        Self {
            channel,
            generation,
            revision: 0,
            pending: None,
            focused: false,
        }
    }

    pub fn changed(&mut self, view: View, focused: bool) {
        self.channel.visible.store(false, Ordering::Release);
        self.focused = focused;
        self.pending = Some(view);
        self.flush();
    }

    pub fn flush(&mut self) {
        if self.pending.is_none() {
            return;
        }
        let Ok(mut registry) = self.channel.try_registry() else {
            return;
        };
        let view = self.pending.take().unwrap();
        let id = &self.channel.identity;
        let surface = ui::Surface {
            profile: id.profile.clone(),
            process_instance: id.session.clone(),
            build: id.image.clone(),
            surface: NAME.into(),
            player: 0,
            input_mode: MODE.into(),
            generation: self.generation,
        };
        let Some(revision) = self.revision.checked_add(1) else {
            return;
        };
        let nodes = [
            (1, "Panel", NAME, None),
            (2, "Status", "status", Some(view.status)),
            (3, "Editor", "input", Some(view.input)),
            (4, "Log", "output", Some(view.output)),
            (5, "Toolbar", "toolbar", Some(view.controls)),
            (6, "Result", "preview", Some(view.preview)),
            (7, "Hint", "hints", Some(view.hints)),
        ]
        .into_iter()
        .map(|(id, role, key, text)| ui::Node {
            id,
            role: role.into(),
            key: Some(key.into()),
            text,
            parent: (id != 1).then_some(1),
            command: None,
            command_parameter: None,
            parameter_binding: None,
            visible: None,
            enabled: None,
            selected: None,
            bounds: None,
            actions: Default::default(),
        })
        .collect();
        if ui::Snapshot::new(
            surface,
            revision,
            revision,
            ui::Authority::GateKit,
            None,
            nodes,
        )
        .and_then(|tree| {
            if self.focused {
                registry.publish_active(&owner(), tree)
            } else {
                registry.publish(&owner(), tree)
            }
        })
        .is_ok()
        {
            self.revision = revision;
            self.channel.visible.store(true, Ordering::Release);
        }
    }
}

impl Drop for Publication {
    fn drop(&mut self) {
        self.channel.close();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn view(input: &str) -> View {
        View {
            status: "Ready".into(),
            input: input.into(),
            output: "1".into(),
            ..Default::default()
        }
    }

    #[test]
    fn the_visible_console_is_read_only_and_diff_baselines_do_not_survive_reopen() {
        let endpoint = Arc::new(
            channel(Identity {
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
        let mut panel = Publication::open(endpoint.clone(), 1);
        let access = endpoint.clone();
        let mut console = ui::console::Console::default();
        let mut line = |request: &serde_json::Value| -> Result<_, String> {
            let result = console.execute(Some(access.clone()), request, false);
            console.finish(result.is_ok())?;
            result
        };
        let active = &json!({"op":"active","player":0});
        assert!(line(active).is_err());
        panel.changed(view("draft"), true);
        let status = line(active).unwrap();
        assert_eq!(status["authority"], "GateKit");
        assert_eq!(status["mode"], MODE);
        assert!(line(&json!({"op":"active","player":1})).is_err());
        let before = line(&json!({"op":"snapshot","player":0,"surface":"console"})).unwrap();
        let query = &json!({"op":"query","player":0,"surface":"console","stamp":before["stamp"],"selector":{"key":"input"}});
        assert_eq!(line(query).unwrap()["text"], "draft");
        assert!(line(&json!({"op":"invoke","player":0,"surface":"console","stamp":before["stamp"],"selector":{"key":"input"},"action":"activate","expected":{"key":"output"},"updates":4})).is_err());
        let diff = &json!({"op":"diff","player":0,"surface":"console","from":before["stamp"]});
        let held = endpoint.try_registry().unwrap();
        panel.changed(view("改"), true);
        assert!(!endpoint.visible.load(Ordering::Acquire));
        drop(held);
        panel.flush();
        assert!(line(query).is_err());
        let change = line(diff).unwrap();
        assert_eq!(change["changes"][0]["before"]["text"], "draft");
        assert_eq!(change["changes"][0]["after"]["text"], "改");
        panel.changed(view("改"), false);
        assert!(line(active).is_err());
        assert_eq!(
            line(&json!({"op":"query","player":0,"surface":"console","selector":{"key":"input"}}))
                .unwrap()["text"],
            "改"
        );
        panel.changed(view("改"), true);
        assert_eq!(line(active).unwrap()["generation"], "1");
        drop(panel);
        assert!(line(active).is_err());
        let mut next = Publication::open(endpoint, 2);
        next.changed(view("new panel"), true);
        assert!(line(diff).is_err());
        assert_eq!(line(active).unwrap()["generation"], "2");
    }
}
