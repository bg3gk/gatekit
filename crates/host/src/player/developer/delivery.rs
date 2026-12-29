//! One reserved receipt per developer connection, independent of event history.
use super::Inspector;
use serde_json::Value;

#[derive(Default)]
pub(super) enum Delivery {
    #[default]
    Idle,
    Waiting(String),
    Ready(Value),
}

impl Delivery {
    pub(super) fn submit(
        &mut self,
        inspector: &mut Inspector,
        mut command: Value,
    ) -> Result<Value, String> {
        if !matches!(self, Self::Idle) {
            return Err("Collect the pending action receipt first".into());
        }
        match command["name"].as_str() {
            Some(
                "reload" | "reloadCatalog" | "reloadResponder" | "setConsole" | "submitConsole"
                | "inapi.invoke",
            ) => {}
            Some("run") if command["args"].as_array().is_some_and(|a| a.len() == 2) => {}
            _ => return Err("Expected a publication or a run target and selector".into()),
        }
        command["op"] = "call".into();
        let event = inspector.command(command)?;
        let ticket = event["details"]["ticket"]
            .as_str()
            .ok_or("Missing action ticket. Check results before retrying")?;
        *self = Self::Waiting(ticket.into());
        Ok(event)
    }

    pub(super) fn complete(&mut self, event: &Value) -> bool {
        if let Self::Waiting(ticket) = self
            && event["details"]["ticket"].as_str() == Some(ticket.as_str())
        {
            *self = Self::Ready(event.clone());
            return true;
        }
        false
    }

    pub(super) fn take(&mut self) -> Value {
        if let Self::Ready(value) = self {
            let value = value.take();
            self.clear();
            return value;
        }
        Value::Null
    }

    pub(super) fn clear(&mut self) {
        *self = Self::Idle;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gatekit_session::inspector::Identity;
    use serde_json::json;

    fn inspector() -> Inspector {
        Inspector::new(Identity {
            profile: "fixture".into(),
            session: "a".repeat(32),
            renderer: "dx11".into(),
            image: "b".repeat(64),
            created: u64::MAX - 3,
            pid: std::process::id(),
            build: gatekit_session::BUILD,
        })
        .unwrap()
    }

    #[test]
    fn submission_pins_the_editor_revision_and_requires_an_explicit_mode() {
        let mut inspector = inspector();
        let mut channel = Delivery::default();
        for args in [
            json!([1]),
            json!([1, true]),
            json!([1, "edit"]),
            json!([1, "run", "draft"]),
        ] {
            assert!(
                channel
                    .submit(
                        &mut inspector,
                        json!({"op":"action","name":"submitConsole","args":args})
                    )
                    .is_err()
            );
        }
        channel
            .submit(
                &mut inspector,
                json!({"op":"action","name":"submitConsole","args":[17,"preview"]}),
            )
            .unwrap();
        assert!(matches!(
            inspector.take_action(),
            Some(crate::research::inspector::Action::SubmitConsole(17, true))
        ));
    }

    #[test]
    fn submitted_action_is_admitted_after_its_editor_receipt() {
        use super::super::{Committed, Work, finish};
        let mut inspector = inspector();
        let mut channel = Delivery::default();
        channel
            .submit(
                &mut inspector,
                json!({"op":"action","name":"submitConsole","args":[17,"run"]}),
            )
            .unwrap();
        assert!(inspector.take_action().is_some());
        let command = "setConsole [18,false]";
        assert!(inspector.line(command).unwrap_err().contains("pending"));
        let (event, work) = finish(
            &inspector,
            &Ok(Committed::Submitted {
                revision: 18,
                generation: 7,
                source: command.into(),
            }),
        );
        assert!(channel.complete(&event));
        let Some(Work::Console {
            generation: 7,
            source,
        }) = work
        else {
            panic!("missing editor work")
        };
        let action = inspector.line(&source).unwrap();
        assert_ne!(
            channel.take()["details"]["ticket"],
            action["details"]["ticket"]
        );
        assert!(inspector.take_action().is_some());
    }

    #[test]
    fn console_edits_have_receipts_without_exposing_drafts_in_history() {
        let mut inspector = inspector();
        let mut channel = Delivery::default();
        for args in [
            json!([0, false, "draft"]),
            json!([0, true, "x".repeat(8193)]),
            json!([0, true, {"tab":"script","text":"x".repeat(16385)}]),
            json!([0, true, "\0"]),
            json!([0, true, {"tab":"script","text":"Щ","selection":[1,0]}]),
            json!([0, true, {"tab":"script","execute":true}]),
            json!([0, true, {"tab":"unknown"}]),
        ] {
            assert!(
                channel
                    .submit(
                        &mut inspector,
                        json!({"op":"action","name":"setConsole","args":args})
                    )
                    .is_err()
            );
        }
        let queued = channel
            .submit(
                &mut inspector,
                json!({"op":"action","name":"setConsole","args":[12,true,"private draft"]}),
            )
            .unwrap();
        assert!(!queued.to_string().contains("private draft"));
        assert!(
            matches!(inspector.take_action(),Some(crate::research::inspector::Action::Console(true,Some(edit),12)) if edit.text.as_deref()==Some("private draft"))
        );
        let receipt = inspector.finish_action(Ok(13));
        assert!(channel.complete(&receipt));
        assert_eq!(receipt["event"], "consoleChanged");
        assert_eq!(receipt["details"]["revision"], 13);
    }

    #[test]
    fn script_edit_queues_utf8_selection_without_recording_source() {
        let mut inspector = inspector();
        let mut channel = Delivery::default();
        let edit = json!({"tab":"script","text":"Щит","selection":[6,0]});
        let queued = channel
            .submit(
                &mut inspector,
                json!({"op":"action","name":"setConsole","args":[4,true,edit]}),
            )
            .unwrap();
        assert!(!queued.to_string().contains("Щит"));
        let Some(crate::research::inspector::Action::Console(true, Some(edit), 4)) =
            inspector.take_action()
        else {
            panic!("missing script edit")
        };
        assert_eq!(edit.tab, crate::research::inspector::ConsoleTab::Script);
        assert_eq!(edit.text.as_deref(), Some("Щит"));
        assert_eq!(edit.selection, Some([6, 0]));
    }

    #[test]
    fn receipt_outlives_history_and_is_consumed_once() {
        let mut inspector = inspector();
        let mut channel = Delivery::default();
        let request = json!({"op":"action","name":"reloadCatalog","args":["example/test"]});
        let queued = channel.submit(&mut inspector, request.clone()).unwrap();
        assert!(inspector.take_action().is_some());
        assert!(channel.take().is_null());
        assert!(!channel.complete(&json!({"details":{"ticket":"other"}})));
        let done = inspector.finish_action(Ok(3));
        assert!(channel.complete(&done));
        assert!(!channel.complete(&done));
        assert!(channel.submit(&mut inspector, request.clone()).is_err());
        for revision in 4..132 {
            inspector.line("reload").unwrap();
            inspector.take_action().unwrap();
            let unrelated = inspector.finish_action(Ok(revision));
            assert!(!channel.complete(&unrelated));
        }
        let history = inspector.command(json!({"op":"results"})).unwrap();
        assert!(!history["events"].as_array().unwrap().contains(&done));
        let receipt = channel.take();
        assert_eq!(receipt["details"]["ticket"], queued["details"]["ticket"]);
        assert_eq!(receipt, done);
        assert!(channel.take().is_null());
        channel.submit(&mut inspector, request).unwrap();
        inspector.take_action().unwrap();
        let failure = inspector.finish_action(Err("rejected".into()));
        assert!(channel.complete(&failure));
        assert_eq!(channel.take()["details"]["committed"], false);
    }

    #[test]
    fn disconnect_drops_the_notice_without_canceling_in_flight_work() {
        let mut inspector = inspector();
        let mut channel = Delivery::default();
        for name in ["help", "run", "unknown"] {
            let request = json!({"op":"action","name":name,"args":["example/test"]});
            assert!(channel.submit(&mut inspector, request).is_err());
            assert!(inspector.take_action().is_none());
        }
        let request = json!({"op":"action","name":"reload"});
        channel.submit(&mut inspector, request.clone()).unwrap();
        inspector.take_action().unwrap();
        channel.clear();
        inspector.disconnect();
        let done = inspector.finish_action(Ok(2));
        assert_eq!(done["details"]["committed"], true);
        assert!(!channel.complete(&done));
        channel.submit(&mut inspector, request).unwrap();
        assert!(!channel.complete(&done));
        inspector.take_action().unwrap();
        assert!(channel.complete(&inspector.finish_action(Ok(3))));
        channel.clear();
        assert!(channel.take().is_null());
    }
}
