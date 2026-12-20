//! Render the same conflict evidence in the game panel and Manager.
use gatekit_i18n::Catalog;
use serde_json::Value;
use std::io;

const OWNER: &str = "gatekit/conflicts";
pub struct Labels(Catalog);

impl Labels {
    pub fn new(locale: &str) -> io::Result<Self> {
        let mut catalog = Catalog::new(locale);
        catalog
            .add(OWNER, "en", include_str!("en.json"))
            .map_err(io::Error::other)?;
        if catalog.fallbacks().any(|lang| lang == "ru") {
            catalog
                .add(OWNER, "ru", include_str!("ru.json"))
                .map_err(io::Error::other)?;
        }
        Ok(Self(catalog))
    }

    pub fn text(&self, key: &str) -> String {
        self.0
            .try_format(OWNER, key, &Value::Null)
            .unwrap_or_else(|| key.to_owned())
    }

    fn flag(&self, value: &Value) -> String {
        self.text(match value.as_bool() {
            Some(true) => "visible",
            Some(false) => "hidden",
            None => "unknown",
        })
    }

    fn outcome(&self, decision: &Value) -> String {
        let reason = decision["reason"].as_str().unwrap_or_default();
        let value = if decision["value"].is_null() {
            self.text("baseline")
        } else {
            self.flag(&decision["value"]["Flag"])
        };
        let accepted = decision["accepted"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .collect::<Vec<_>>()
            .join(", ");
        format!(
            "{} · {} [{}]  {}",
            value,
            self.text(reason),
            reason,
            accepted
        )
    }

    pub fn alternative(&self, value: &str) -> String {
        if value == "baseline" {
            self.text("baseline")
        } else {
            value.to_owned()
        }
    }

    /// Render the same structured evidence on both player surfaces.
    pub fn lines(&self, data: &Value) -> Vec<String> {
        if data["count"] == 0 {
            return vec![self.text("empty")];
        }
        let input = &data["inputs"];
        let target = &input["target"];
        let selector = &target["selector"];
        let instance = &target["instance"];
        let decision = &data["decision"];
        let s = |v: &Value| v.as_str().unwrap_or_default().to_owned();
        let mut lines = vec![
            format!(
                "{}/{}   {}  {}  ·  {}   ·  {} {}  ·  {} #{}",
                data["index"],
                data["count"],
                self.text(&s(&selector["scene"])),
                self.text(&s(&selector["slot"])),
                s(&selector["operation"]["operation"]),
                self.text("view"),
                s(&selector["view"]),
                self.text("receipt"),
                input["sequence"]
            ),
            format!(
                "{} {}  ·  {} {}  ·  {} {}  ·  {} {}  ·  {} {} ms",
                self.text("actor"),
                instance["entity"],
                self.text("item"),
                target["item"],
                self.text("camera"),
                if target["camera"] == 0 {
                    self.text("unknown")
                } else {
                    target["camera"].to_string()
                },
                self.text("generation"),
                instance["generation"],
                self.text("age"),
                data["age_ms"]
            ),
            format!(
                "{}   {}",
                self.text("baseline"),
                self.flag(&input["baseline"]["value"]["Flag"])
            ),
        ];
        for (id, contribution) in input["contributions"].as_object().into_iter().flatten() {
            let proposal = &contribution["proposal"]["Replace"]["Flag"];
            lines.push(format!(
                "{} {}  ·  {} {}",
                id,
                s(&contribution["revision"]["version"]),
                self.text("proposes"),
                self.flag(proposal)
            ));
        }
        for failure in input["failures"].as_array().into_iter().flatten() {
            lines.push(format!(
                "{}  ·  {}",
                s(&failure[0]["package"]),
                self.text("failed")
            ));
        }
        for (i, package) in input["compatibility"]
            .as_array()
            .into_iter()
            .flatten()
            .enumerate()
        {
            lines.push(format!(
                "{}  ·  {} {}  ·  {}",
                self.text("compatibility"),
                s(&package["source"]),
                s(&package["revision"]["version"]),
                self.text(&s(&decision["compatibility"][i]))
            ));
        }
        if let Some(status) = decision["preference"].as_str() {
            let choice = &input["preference"]["choice"];
            let description = choice["prefer"]
                .as_str()
                .or_else(|| choice.as_str())
                .unwrap_or_default();
            lines.push(format!(
                "{}  ·  {}  ·  {}",
                self.text("saved"),
                self.alternative(description),
                self.text(status)
            ));
        }
        lines.push(format!(
            "{}   {}",
            self.text("decision"),
            self.outcome(decision)
        ));
        let applied = if data["acknowledged"] == true && data["applied"].is_null() {
            self.text("unwritten")
        } else {
            self.flag(&data["applied"])
        };
        lines.push(format!(
            "{}   {}  ·  {}   {}",
            self.text("applied"),
            applied,
            self.text("observed"),
            self.flag(&data["observed"])
        ));
        if data["preview"].is_object() {
            lines.push(format!(
                "{}   {}",
                self.text("preview"),
                self.outcome(&data["preview"])
            ));
        }
        if data["changed"] == true {
            lines.push(self.text("changed"));
        } else if data["stale"] == true {
            lines.push(self.text("selection_changed"));
        }
        lines
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gatekit_i18n::Source;
    use serde_json::json;

    #[test]
    fn inspector_keeps_machine_codes_and_localizes_every_label() -> io::Result<()> {
        let en = Source::parse_for_language("en", include_str!("en.json")).unwrap();
        let ru = Source::parse_for_language("ru", include_str!("ru.json")).unwrap();
        assert!(en.keys().eq(ru.keys()));
        let english = Labels::new("fr-CA")?;
        let russian = Labels::new("ru-RU")?;
        for key in en.keys() {
            assert_eq!(Some(english.text(key).as_str()), en.literal(key));
            assert_eq!(Some(russian.text(key).as_str()), ru.literal(key));
        }
        let decision = json!({
            "value":{"Flag":false}, "reason":"DifferentRevision", "accepted":["test/items"]
        });
        for (labels, expected) in [(&english, "Package updated"), (&russian, "Пакет обновлён")]
        {
            let outcome = labels.outcome(&decision);
            assert!(outcome.contains(expected));
            assert!(outcome.contains("[DifferentRevision]"));
            assert!(outcome.contains("test/items"));
            assert_eq!(labels.text("NewReason"), "NewReason");
            assert_eq!(labels.flag(&Value::Null), labels.text("unknown"));
            assert_eq!(labels.lines(&json!({"count":0})), [labels.text("empty")]);
            assert!(labels.0.diagnostics().is_empty());
        }
        Ok(())
    }
}
