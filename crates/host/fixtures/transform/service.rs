gatekit_sdk::service! {
    pub mod transform {
        operation: "fixture/test-provider/value.adjust", generation: 1,
        side: "client", phase: "fit", description: "Double each input",
        request Input { value: u32 },
        response Output { value: u64 }
    }
}
