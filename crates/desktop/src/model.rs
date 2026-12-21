use super::*;
pub(crate) mod compatibility;
mod mods;
pub use mods::{ModFilter, module_rows};

pub trait Data {
    fn s(&self, key: &str) -> &str;
    fn b(&self, key: &str) -> bool;
    fn n(&self, key: &str) -> u64;
    fn items(&self, key: &str) -> &[Value];
    fn running(&self) -> bool;
}
impl Data for Value {
    fn s(&self, key: &str) -> &str {
        self[key].as_str().unwrap_or_default()
    }
    fn b(&self, key: &str) -> bool {
        self[key].as_bool().unwrap_or_default()
    }
    fn n(&self, key: &str) -> u64 {
        self[key].as_u64().unwrap_or_default()
    }
    fn items(&self, key: &str) -> &[Value] {
        self[key].as_array().map_or(&[], Vec::as_slice)
    }
    fn running(&self) -> bool {
        self["session"].is_object()
    }
}

pub fn strings(values: &[Value]) -> impl Iterator<Item = &str> {
    values.iter().filter_map(Value::as_str)
}
pub fn bytes(size: u64) -> String {
    for (exp, unit) in [(30, "GiB"), (20, "MiB"), (10, "KiB")] {
        if size >= 1 << exp {
            return format!("{:.1} {unit}", size as f64 / (1u64 << exp) as f64);
        }
    }
    format!("{size} B")
}
pub fn state(profile: &Value) -> (&'static str, u32) {
    if profile.b("offline") {
        return ("state.offline", colors().error);
    }
    let session = &profile["session"];
    if session.is_object() {
        match session.s("state") {
            "starting" => ("state.starting", colors().accent),
            "busy" => ("state.busy", colors().accent),
            "timeout" => ("state.timeout", colors().error),
            "stopping" => ("state.stopping", colors().accent),
            _ if session.b("inactive") => ("state.isolated", colors().accent),
            "hidden" => ("state.hidden", colors().green),
            _ if session.b("hidden") => ("state.hidden", colors().green),
            _ => ("state.running", colors().green),
        }
    } else {
        match profile.s("last_outcome") {
            "forced" => ("state.forced", colors().warning),
            "timeout" => ("state.last_timeout", colors().error),
            "crash" => ("state.last_crash", colors().error),
            "interrupted" => ("state.interrupted", colors().warning),
            "abnormal_exit" => ("state.abnormal", colors().error),
            _ if profile.b("last_crash") => ("state.last_crash", colors().error),
            _ => ("", colors().muted),
        }
    }
}
pub fn renderer(profile: &Value) -> &'static str {
    let source = if profile.running() {
        &profile["session"]
    } else {
        profile
    };
    if source.s("renderer").eq_ignore_ascii_case("vulkan") {
        "Vulkan"
    } else {
        "DX11"
    }
}
pub fn args(parts: &[&str]) -> Vec<String> {
    parts.iter().map(|s| s.to_string()).collect()
}
pub fn scoped(parts: &[&str], root: &str) -> Vec<String> {
    let mut result = args(parts);
    result.extend(args(&["-p", root]));
    result
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Network {
    Off,
    On,
    Partial,
}

impl Network {
    pub fn status(data: &Value) -> Option<Self> {
        Some(
            match (data["enabled"].as_bool()?, data["ready"].as_bool()?) {
                (false, true) => Self::Off,
                (true, true) => Self::On,
                (_, false) => Self::Partial,
            },
        )
    }

    pub fn changes(self) -> &'static [(&'static str, &'static str)] {
        match self {
            Self::Off => &[("enable", "network.enable")],
            Self::On => &[("disable", "network.disable")],
            Self::Partial => &[("disable", "network.remove"), ("enable", "network.repair")],
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Page {
    Overview,
    Mods,
    Saves,
    Logs,
    Profile,
    Tools,
    App,
}
impl Page {
    pub const TABS: [Self; 5] = [
        Self::Overview,
        Self::Saves,
        Self::Mods,
        Self::Profile,
        Self::Logs,
    ];
    pub fn tab(self) -> (&'static str, assets::Symbol) {
        use assets::Symbol;
        match self {
            Self::Overview => ("nav.overview", Symbol::Dashboard),
            Self::Mods => ("nav.mods", Symbol::Extension),
            Self::Saves => ("nav.saves", Symbol::Save),
            Self::Logs => ("nav.logs", Symbol::Description),
            Self::Profile => ("nav.settings", Symbol::Settings),
            Self::Tools => ("nav.developer", Symbol::Tools),
            Self::App => ("nav.application", Symbol::Settings),
        }
    }
    pub fn title(self) -> String {
        tr(self.tab().0)
    }
    pub fn global(self) -> bool {
        matches!(self, Self::Tools | Self::App)
    }
    pub fn list_key(self) -> &'static str {
        match self {
            Self::Overview | Self::Saves => "saves",
            Self::Mods => "mods",
            Self::Logs => "incidents",
            _ => "",
        }
    }
    pub fn key(self) -> &'static str {
        if matches!(self, Self::Saves | Self::Overview) {
            "slot"
        } else {
            "id"
        }
    }
    pub fn command(self, root: &str, locale: &str) -> Vec<String> {
        match self {
            Self::Overview => scoped(&["saves", "latest"], root),
            Self::Mods => scoped(&["content", "list", "--locale", locale], root),
            Self::App => args(&["settings"]),
            Self::Tools => args(&["tools", "status"]),
            Self::Profile => args(&["profile", "info", root]),
            _ => scoped(&[self.list_key(), "list"], root),
        }
    }
}

impl Desktop {
    pub fn profile(&self) -> &Value {
        self.profiles
            .iter()
            .find(|p| p.s("id") == self.profile_id)
            .unwrap_or(&Value::Null)
    }
    pub fn root(&self) -> &str {
        let p = self.profile();
        if p.b("offline") { "" } else { p.s("root") }
    }
    pub fn rows(&self) -> &[Value] {
        self.content.items(self.page.list_key())
    }
    pub fn selected(&self) -> &Value {
        self.rows()
            .iter()
            .find(|r| r.s(self.page.key()) == self.selection)
            .unwrap_or(&Value::Null)
    }
    pub fn selected_ids(&self) -> Vec<String> {
        if self.marked.is_empty() {
            vec![self.selection.clone()]
        } else {
            self.marked.iter().cloned().collect()
        }
    }
    pub fn visible(&self, cx: &App) -> Vec<usize> {
        let query = self.filter.read(cx).text.trim().to_lowercase();
        let mut translated = HashMap::new();
        let indices = self
            .rows()
            .iter()
            .enumerate()
            .filter(|(_, r)| {
                if self.page == Page::Mods && !self.mod_filter.accepts(r) {
                    return false;
                }
                query.is_empty()
                    || [
                        "class",
                        "campaign_name",
                        "name",
                        "title",
                        "author",
                        "id",
                        "slot",
                        "location",
                        "kind",
                        "priority",
                        "resources",
                        "character",
                        "summary",
                        "date",
                        "version",
                        "campaign",
                    ]
                    .iter()
                    .any(|k| r.s(k).to_lowercase().contains(&query))
                    || ["class", "kind"].into_iter().any(|k| {
                        let value = r.s(k);
                        !value.is_empty()
                            && *translated.entry(value).or_insert_with(|| {
                                i18n::field(value).to_lowercase().contains(&query)
                            })
                    })
            })
            .map(|(i, _)| i)
            .collect();
        if self.page == Page::Saves {
            self.visible_slots(indices, cx)
        } else {
            indices
        }
    }
    pub fn package_update(&self) -> Vec<String> {
        scoped(&["packages", "update", &self.selection], self.root())
    }
    pub fn unavailable(&self) -> bool {
        self.profile().running() || self.root().is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::{Page, state};
    use serde_json::json;

    #[test]
    fn live_session_takes_precedence_over_last_outcome() {
        let mut profile =
            json!({"last_outcome":"crash","session":{"state":"starting","hidden":true}});
        assert_eq!(state(&profile).0, "state.starting");
        profile["session"]["state"] = json!("running");
        assert_eq!(state(&profile).0, "state.hidden");
        profile["session"]["inactive"] = json!(true);
        assert_eq!(state(&profile).0, "state.isolated");
        profile["session"]["state"] = json!("stopping");
        assert_eq!(state(&profile).0, "state.stopping");
        profile["session"] = json!(null);
        assert_eq!(state(&profile).0, "state.last_crash");
        profile["last_outcome"] = json!("timeout");
        assert_eq!(state(&profile).0, "state.last_timeout");
        profile["last_outcome"] = json!("forced");
        assert_eq!(state(&profile).0, "state.forced");
        profile["last_outcome"] = json!("abnormal_exit");
        assert_eq!(state(&profile).0, "state.abnormal");
        profile["last_outcome"] = json!("graceful");
        assert_eq!(state(&profile).0, "");
    }

    #[test]
    fn network_settings_distinguish_missing_rules_from_unverified_status() {
        use super::Network;
        let root = r"Q:\Test Profiles\Профиль Ω";
        gatekit_manager::validate(super::scoped(&["network", "status"], root)).unwrap();
        for (enabled, ready, state, operations) in [
            (false, true, Network::Off, &["enable"][..]),
            (true, true, Network::On, &["disable"][..]),
            (false, false, Network::Partial, &["disable", "enable"][..]),
        ] {
            let data = json!({"enabled":enabled,"ready":ready});
            assert_eq!(Network::status(&data), Some(state));
            let actions = state
                .changes()
                .iter()
                .map(|&(verb, _)| verb)
                .collect::<Vec<_>>();
            assert_eq!(actions, operations);
            for verb in actions {
                let args = super::scoped(&["network", verb], root);
                assert_eq!(args, ["network", verb, "-p", root]);
                gatekit_manager::validate(args).unwrap();
            }
        }
        for invalid in [
            json!(null),
            json!({"error":"offline"}),
            json!({"enabled":true}),
            json!({"enabled":false,"ready":"true"}),
        ] {
            assert_eq!(Network::status(&invalid), None);
        }
    }

    #[test]
    fn page_requests_match_the_manager_parser() {
        gatekit_manager::validate(super::scoped(
            &["packages", "settings", "example/lighting", "--open"],
            r"Q:\Test Profiles\Профиль Ω",
        ))
        .unwrap();
        for page in Page::TABS.into_iter().chain([Page::Tools, Page::App]) {
            let command = page.command(r"Q:\Test Profiles\Профиль Ω", "ru");
            gatekit_manager::validate(command).unwrap();
        }
    }
}
