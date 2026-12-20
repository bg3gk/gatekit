//! A catalog publication in an active world makes one brightness request.
//! The requester stays installed while Host swaps the listener's pure function.
#[cfg(not(provider))]
use contract::lamp;
use gatekit_sdk as sdk;

mod contract {
    gatekit_sdk::service! {
        pub mod lamp {
            operation: "example/catalog-probe/lamp.adjust",
            generation: 1,
            side: "client",
            phase: "catalog_changed",
            description: "Suggest a brightness for a lamp preview in this world and catalog revision.",
            request Preview { world: u64, catalog: u64, brightness: f32 },
            response Suggestion { world: u64, catalog: u64, brightness: f32 }
        }
    }
}

#[cfg(not(provider))]
fn adjust(preview: lamp::Preview) -> lamp::Suggestion {
    lamp::Suggestion {
        world: preview.world,
        catalog: preview.catalog,
        brightness: preview.brightness * if cfg!(resident) { 0.5 } else { 0.25 },
    }
}

#[cfg(resident)]
#[unsafe(no_mangle)]
/// # Safety
/// Host passes a process-lifetime GateKit API table during initialization.
pub unsafe extern "C" fn GateKitPluginInit(api: *const sdk::Api) -> i32 {
    let Some(host) = (unsafe { sdk::Client::new(api) }) else {
        return 1;
    };
    let service = sdk::import_service!(lamp, "Lamp preview");
    i32::from(!host.respond(service, sdk::replaceable_handler!(lamp, adjust)))
}

#[cfg(not(any(resident, provider)))]
sdk::native_responder!(lamp, adjust);

#[cfg(any(provider, test))]
mod requests {
    use super::contract::lamp;

    #[derive(Clone, Copy, Debug, PartialEq)]
    pub struct Request {
        pub world: u64,
        pub catalog: u64,
        pub service: u64,
        pub ticket: u64,
    }

    impl Request {
        pub fn check(
            self,
            world: u64,
            ticket: u64,
            service: Option<u64>,
            results: &[lamp::Suggestion],
        ) -> Result<f32, &'static str> {
            let [answer] = results else {
                return Err("expected one reply");
            };
            if world != self.world
                || ticket != self.ticket
                || service != Some(self.service)
                || answer.world != self.world
                || answer.catalog != self.catalog
            {
                return Err("wrong delivery identity");
            }
            Ok(answer.brightness)
        }
    }
}

#[cfg(provider)]
mod provider {
    use super::{contract::lamp, requests::Request, sdk};
    use std::{cell::Cell, sync::OnceLock};

    static HOST: OnceLock<sdk::Client> = OnceLock::new();
    // Host drains submissions after this event on the same SDL owner thread.
    thread_local! {
        static LAST: Cell<u64> = const { Cell::new(0) };
        static PENDING: Cell<Option<Request>> = const { Cell::new(None) };
    }

    unsafe extern "C" fn published(event: *const sdk::Event) {
        // SAFETY: Host lends the event for the duration of this callback.
        let (Some(&host), Some(event)) = (HOST.get(), unsafe { event.as_ref() }) else {
            return;
        };
        let (world, catalog) = (event.generation, event.value);
        if world == 0 {
            return;
        }
        if catalog <= LAST.get() {
            host.log(&format!("error repeated catalog={catalog} world={world}"));
            return;
        }
        LAST.set(catalog);
        if let Some(previous) = PENDING.take() {
            host.log(&format!("error unresolved {previous:?}"));
        }
        let Some(service) = host.revision(lamp::SERVICE) else {
            host.log("error missing service revision");
            return;
        };
        let preview = lamp::Preview {
            world,
            catalog,
            brightness: 0.5,
        };
        let Some(ticket) = sdk::submit!(host, lamp, &[preview]) else {
            host.log(&format!("error rejected catalog={catalog} world={world}"));
            return;
        };
        PENDING.set(Some(Request {
            world,
            catalog,
            service,
            ticket,
        }));
        host.log(&format!(
            "submit world={world} catalog={catalog} service={service} ticket={ticket}"
        ));
    }

    unsafe extern "C" fn resolved(event: *const sdk::Event) {
        // SAFETY: The event and response batch belong to this delivery only.
        let (Some(&host), Some(event)) = (HOST.get(), unsafe { event.as_ref() }) else {
            return;
        };
        let ticket = event.value;
        let Some(request) = PENDING.take() else {
            host.log(&format!("error unexpected ticket={ticket}"));
            return;
        };
        let Some(results) = sdk::results!(host, lamp, ticket) else {
            host.log(&format!("error no results for ticket={ticket}"));
            return;
        };
        let count = results.len();
        let revision = host.revision(lamp::SERVICE);
        match request.check(event.generation, ticket, revision, &results) {
            Ok(value) => {
                let Some(label) = host.i18n("preview") else {
                    host.log("error missing preview label");
                    return;
                };
                let Request {
                    world,
                    catalog,
                    service,
                    ..
                } = request;
                host.log(&format!(
                    "reply world={world} catalog={catalog} service={service} ticket={ticket} count={count} brightness={value} label={label}"
                ));
            }
            Err(reason) => host.log(&format!("error {reason} ticket={ticket} count={count}")),
        }
    }

    #[unsafe(no_mangle)]
    /// # Safety
    /// Host passes a process-lifetime GateKit API table during initialization.
    pub unsafe extern "C" fn GateKitPluginInit(api: *const sdk::Api) -> i32 {
        let Some(host) = (unsafe { sdk::Client::new(api) }) else {
            return 1;
        };
        if !host.provide(sdk::export_service!(lamp)) {
            return 1;
        }
        if !host.supports(sdk::CAN_RESEARCH | sdk::CAN_WORLD | sdk::CAN_LOCALIZE) {
            host.log("Lamp preview requires --develop and world events");
            return 0;
        }
        i32::from(
            HOST.set(host).is_err()
                || !host.subscribe(sdk::RESOLVED, resolved)
                || !host.subscribe(sdk::CATALOG_CHANGED, published),
        )
    }
}

#[cfg(test)]
#[test]
fn exactly_one_answer_must_match_the_ticket_and_both_revisions() {
    let request = requests::Request {
        world: u64::MAX,
        catalog: (1 << 53) + 1,
        service: 3,
        ticket: 57,
    };
    let preview = lamp::Preview {
        world: request.world,
        catalog: request.catalog,
        brightness: 0.5,
    };
    let mut input = [0; lamp::Preview::SIZE];
    preview.encode(&mut input).unwrap();
    let mut output = [0; lamp::Suggestion::SIZE];
    let handler = sdk::handler!(lamp, adjust);
    // SAFETY: One complete encoded request and a disjoint response buffer.
    assert_eq!(
        unsafe {
            handler(
                input.as_ptr(),
                input.len(),
                output.as_mut_ptr(),
                output.len(),
            )
        },
        0
    );
    let reply = lamp::Suggestion::decode(&output).unwrap();
    let check = |answers: &[lamp::Suggestion]| request.check(request.world, 57, Some(3), answers);
    assert_eq!(
        check(&[reply]),
        Ok(if cfg!(resident) { 0.25 } else { 0.125 })
    );
    assert!(check(&[]).is_err());
    assert!(check(&[reply, reply]).is_err());
    assert!(
        check(&[lamp::Suggestion {
            catalog: 1 << 53,
            ..reply
        }])
        .is_err()
    );
    assert!(
        request
            .check(request.world - 1, 57, Some(3), &[reply])
            .is_err()
    );
    assert!(request.check(request.world, 56, Some(3), &[reply]).is_err());
    assert!(request.check(request.world, 57, Some(4), &[reply]).is_err());
}
