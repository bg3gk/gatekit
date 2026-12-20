gatekit_sdk::service! {
    pub mod lamp {
        operation: "gatekit/first/lamp.adjust",
        generation: 1,
        side: "client",
        phase: "ready",
        description: "Suggest a brightness for First Light in the range from zero to one.",
        request Lamp { build: u32, brightness: f32 },
        response Adjustment { brightness: f32 }
    }
}
