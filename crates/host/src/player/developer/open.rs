//! One connection-scoped completion per operation. The worker owns JSON and
//! transport. Game callbacks only post a terminal value and signal the worker.
use super::super::inapi::{activation, notice::Watch, opening, reaction};
use crate::research::inspector::{
    activation as button, open_json, open_ticket, reaction as combat,
};
use gatekit_sdk::inapi::{ActivationStatus, OpenStatus, ReactionStatus};
use gatekit_session::inspector::Wake;
use serde_json::{Value, json};

#[derive(Default)]
pub(super) struct Delivery {
    open: Receipt<OpenStatus>,
    reaction: Receipt<ReactionStatus>,
    activation: Receipt<ActivationStatus>,
}

#[derive(Default)]
enum Receipt<T> {
    #[default]
    Idle,
    Waiting(Value, Watch<T>),
    Ready(Value),
}

impl Delivery {
    pub(super) fn clear(&mut self) {
        *self = Self::default();
    }

    pub(super) fn command(&mut self, request: &Value, wake: &Wake) -> Result<Value, String> {
        match request["op"].as_str() {
            Some("openWatch") => self.open.watch(&request["ticket"], |input| {
                opening::watch(open_ticket(input)?, wake, "").map_err(|e| e.to_string())
            }),
            Some("openUnwatch") => Ok(self.open.unwatch()),
            Some("openNotice") => Ok(self.open.notice()),
            Some("reactionWatch") => self.reaction.watch(&request["ticket"], |input| {
                reaction::watch(combat::ticket(input)?, wake, "").map_err(|e| e.to_string())
            }),
            Some("reactionUnwatch") => Ok(self.reaction.unwatch()),
            Some("reactionNotice") => Ok(self.reaction.notice()),
            Some("activationWatch") => self.activation.watch(&request["ticket"], |input| {
                activation::watch(button::ticket(input)?, wake, "").map_err(|e| e.to_string())
            }),
            Some("activationUnwatch") => Ok(self.activation.unwatch()),
            Some("activationNotice") => Ok(self.activation.notice()),
            _ => Err("Unknown ticket request".into()),
        }
    }

    pub(super) fn completed(&mut self) -> bool {
        // A single wake may carry several results. Always drain every source.
        let open = self.open.completed(open_json);
        let reaction = self.reaction.completed(combat::status);
        let activation = self.activation.completed(button::status);
        open || reaction || activation
    }
}

impl<T> Receipt<T> {
    fn watch(
        &mut self,
        ticket: &Value,
        subscribe: impl FnOnce(&Value) -> Result<Watch<T>, String>,
    ) -> Result<Value, String> {
        if !matches!(self, Self::Idle) {
            return Err("Already watching a ticket for this operation".into());
        }
        let watch = subscribe(ticket)?;
        *self = Self::Waiting(ticket.clone(), watch);
        Ok(json!({"watching":true,"ticket":ticket}))
    }

    fn unwatch(&mut self) -> Value {
        *self = Self::Idle;
        json!({"watching":false})
    }

    fn notice(&mut self) -> Value {
        let Self::Ready(value) = self else {
            return Value::Null;
        };
        let result = value.take();
        *self = Self::Idle;
        result
    }

    fn completed(&mut self, encode: impl FnOnce(T) -> Result<Value, String>) -> bool {
        let Self::Waiting(ticket, watch) = self else {
            return false;
        };
        let Some(result) = watch.take() else {
            return false;
        };
        let receipt = match result.map_err(|e| e.to_string()).and_then(encode) {
            Ok(status) => json!({"ticket":ticket,"status":status}),
            Err(error) => json!({"ticket":ticket,"error":error}),
        };
        *self = Self::Ready(receipt);
        true
    }
}

#[test]
fn action_notices_are_independent_even_with_the_same_numeric_id() {
    let wake = Wake::new().unwrap();
    let open = json!({"ticket":{"world":1,"id":"2"},"error":"Stale"});
    let answer =
        json!({"ticket":{"world":1,"session":"3","id":"2"},"status":{"state":"Confirmed"}});
    let (publish, watch) = super::super::inapi::notice::fixture(&wake);
    let mut delivery = Delivery {
        open: Receipt::Ready(open.clone()),
        reaction: Receipt::Ready(answer.clone()),
        activation: Receipt::Waiting(answer["ticket"].clone(), watch),
    };
    assert!(!delivery.completed());
    assert!(publish(Err(gatekit_sdk::inapi::Error::Changed)));
    assert!(delivery.completed());
    assert!(!delivery.completed());
    let activation = json!({"op":"activationNotice"});
    assert_eq!(
        delivery.command(&activation, &wake).unwrap(),
        json!({"ticket":answer["ticket"], "error":"Changed"})
    );
    assert_eq!(delivery.command(&activation, &wake).unwrap(), Value::Null);
    let notice = json!({"op":"reactionNotice"});
    assert_eq!(delivery.command(&notice, &wake).unwrap(), answer);
    assert_eq!(delivery.command(&notice, &wake).unwrap(), Value::Null);
    delivery.reaction = Receipt::Ready(answer);
    assert_eq!(
        delivery
            .command(&json!({"op":"reactionUnwatch"}), &wake)
            .unwrap(),
        json!({"watching":false})
    );
    assert_eq!(delivery.command(&notice, &wake).unwrap(), Value::Null);
    assert_eq!(
        delivery
            .command(&json!({"op":"openNotice"}), &wake)
            .unwrap(),
        open
    );
}
