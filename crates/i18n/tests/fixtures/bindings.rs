pub mod messages {
    include!(env!("GATEKIT_TEST_BINDINGS"));
}

use gatekit_sdk::Value;
use messages::Messages;

struct Consumer;

impl Messages for Consumer {
    fn format_message(&self, key: &str, args: &[(&str, Value<'_>)]) -> Option<String> {
        use Value::*;
        let result = match (key, args) {
            ("example/belt/hello", []) => "hello",
            (
                "example/belt/belt.itemName",
                [
                    ("count", Integer(i64::MIN)),
                    ("name", Text("Тав")),
                    ("type", Boolean(true)),
                ],
            ) => "typed",
            ("example/belt/belt.count", [("count", Integer(9_007_199_254_740_993))]) => "exact",
            ("example/belt/belt.count", [("count", Number(2.5))]) => "fraction",
            ("example/belt/belt.status", [("state", Text("ready"))]) => "ready",
            _ => return None,
        };
        Some(result.into())
    }
}

fn main() {
    assert_eq!(Consumer.text_hello().as_deref(), Some("hello"));
    assert_eq!(
        Consumer
            .text_belt_item_name(i64::MIN, "Тав", true)
            .as_deref(),
        Some("typed")
    );
    assert_eq!(
        Consumer
            .text_belt_count(9_007_199_254_740_993_i64)
            .as_deref(),
        Some("exact")
    );
    assert_eq!(Consumer.text_belt_count(2.5).as_deref(), Some("fraction"));
    assert_eq!(Consumer.text_belt_status("ready").as_deref(), Some("ready"));
    #[cfg(fail_types)]
    {
        Consumer.text_belt_item_name("count", "Тав", true);
        Consumer.text_belt_count(false);
    }
}
