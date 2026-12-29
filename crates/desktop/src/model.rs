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
pub fn visibility_command(session: &Value) -> Option<&'static str> {
    if session.b("inactive") || session.n("pid") == 0 || session.s("state") == "stopping" {
        return None;
    }
    let dialogs = session.items("dialogs");
    if dialogs.iter().any(|d| d.b("managed") && d.b("hidden"))
        || (session.b("renderer_hidden") && !dialogs.is_empty())
    {
        return Some("show");
    }
    if session.n("window") == 0
        || matches!(session.s("state"), "starting" | "busy")
        || dialogs.iter().any(|d| !d.b("managed") && !d.b("hidden"))
    {
        return None;
    }
    Some(if session.b("hidden") || session.s("state") == "hidden" {
        "show"
    } else {
        "hide"
    })
}
pub fn state(profile: &Value) -> (&'static str, u32) {
    if profile.b("offline") {
        return ("state.offline", colors().error);
    }
    let session = &profile["session"];
    if session.is_object() {
        match session.s("state") {
            _ if session.s("state") != "stopping" && !session.items("dialogs").is_empty() => {
                ("state.dialog", colors().warning)
            }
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
pub struct Network {
    pub lan: Access,
    pub internet: Access,
    pub ready: bool,
    pub preferences_invalid: bool,
    pub restart_required: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Access {
    pub requested: bool,
    pub authorized: bool,
    pub active: Option<bool>,
}

impl Network {
    pub fn status(data: &Value) -> Option<Self> {
        let route = |key: &str| {
            Some(Access {
                requested: data["requested"][key].as_bool()?,
                authorized: data["authorized"][key].as_bool()?,
                active: data["active"][key].as_bool(),
            })
        };
        let lan = route("lan")?;
        let internet = route("internet")?;
        let preferences_invalid = data.b("preferences_invalid");
        Some(Self {
            lan,
            internet,
            preferences_invalid,
            restart_required: data.b("restart_required"),
            ready: data["ready"].as_bool()?
                && !preferences_invalid
                && (!(lan.requested || internet.requested) || data.s("service") == "running")
                && lan.requested == lan.authorized
                && internet.requested == internet.authorized,
        })
    }

    pub fn acknowledged(self, action: &str) -> bool {
        self.ready
            && match action {
                "lan-on" => self.lan.requested,
                "lan-off" => !self.lan.requested,
                "internet-on" => self.internet.requested,
                "internet-off" => !self.internet.requested,
                "disable" => !self.lan.requested && !self.internet.requested,
                "repair" => true,
                _ => false,
            }
    }
}

pub fn offer_service(data: &Value) -> bool {
    data.b("offer") && data.s("service") == "absent"
}

pub fn service_label(data: &Value) -> &'static str {
    match data.s("service") {
        "running" => "network.running",
        "stopped" => "network.stopped",
        "damaged" => "network.damaged",
        "absent" => "network.absent",
        _ => "network.unknown",
    }
}

pub fn service_acknowledged(data: &Value, action: &str) -> bool {
    if data["offer"] != false {
        return false;
    }
    match action {
        "install" | "repair" => data.s("service") == "running",
        "remove" => data.s("service") == "absent",
        "decline" => true,
        _ => false,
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
        self.profile().running() || self.root().is_empty() || self.profile().b("relink_pending")
    }
    pub fn can_relink(&self) -> bool {
        !self.root().is_empty() && !self.profile().running()
    }
}

#[cfg(test)]
mod tests {
    use super::{Page, state};
    use serde_json::json;

    #[test]
    fn early_dialog_can_be_revealed_before_renderer_creation() {
        let mut p = json!({"session":{"pid":42,"state":"starting","dialogs":[{"managed":true,"hidden":true}]}});
        assert_eq!(state(&p).0, "state.dialog");
        assert_eq!(super::visibility_command(&p["session"]), Some("show"));
        p["session"]["dialogs"][0]["managed"] = json!(false);
        assert_eq!(super::visibility_command(&p["session"]), None);
        p["session"]["dialogs"][0]["hidden"] = json!(false);
        p["session"]["window"] = json!(12);
        p["session"]["state"] = json!("running");
        assert_eq!(super::visibility_command(&p["session"]), None);
        p["session"]["renderer_hidden"] = json!(true);
        assert_eq!(super::visibility_command(&p["session"]), Some("show"));
        p["session"]["state"] = json!("stopping");
        assert_eq!(state(&p).0, "state.stopping");
    }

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
    fn network_settings_distinguish_requested_and_authorized_access() {
        use super::Network;
        let root = r"Q:\Test Profiles\Профиль Ω";
        for verb in [
            "status",
            "lan-on",
            "lan-off",
            "internet-on",
            "internet-off",
            "repair",
            "disable",
        ] {
            let args = super::scoped(&["network", verb], root);
            assert_eq!(args, ["network", verb, "-p", root]);
            gatekit_manager::validate(args).unwrap();
        }
        for lan in [false, true] {
            for internet in [false, true] {
                let mut data = json!({
                    "requested":{"lan":lan,"internet":internet},
                    "authorized":{"lan":lan,"internet":internet},
                    "ready":true, "service":"running", "connectivity":"unknown"
                });
                let state = Network::status(&data).unwrap();
                assert!(state.acknowledged("repair"));
                assert_eq!(state.acknowledged("disable"), !lan && !internet);
                assert_eq!(state.acknowledged("lan-on"), lan);
                assert_eq!(state.acknowledged("lan-off"), !lan);
                assert_eq!(state.acknowledged("internet-on"), internet);
                assert_eq!(state.acknowledged("internet-off"), !internet);
                assert_eq!(state.lan.active, None);
                data["active"] = json!({"lan":!lan,"internet":internet,"diagnostic":null});
                data["restart_required"] = json!(true);
                let running = Network::status(&data).unwrap();
                assert_eq!(running.lan.active, Some(!lan));
                assert_eq!(running.internet.active, Some(internet));
                assert!(running.restart_required);
                data["preferences_invalid"] = json!(true);
                assert!(!Network::status(&data).unwrap().acknowledged("repair"));
                data["preferences_invalid"] = json!(false);
                data["service"] = json!("stopped");
                assert_eq!(Network::status(&data).unwrap().ready, !lan && !internet);
                data["service"] = json!("running");
                data["ready"] = json!(false);
                assert!(!Network::status(&data).unwrap().acknowledged("repair"));
                data["ready"] = json!(true);
                data["authorized"]["internet"] = json!(!internet);
                let mismatch = Network::status(&data).unwrap();
                assert_eq!(mismatch.internet.requested, internet);
                assert_eq!(mismatch.internet.authorized, !internet);
                assert!(!mismatch.ready);
                data["authorized"]["lan"] = json!(null);
                assert!(Network::status(&data).is_none());
            }
        }
        assert!(Network::status(&json!({"error":"offline"})).is_none());
    }

    #[test]
    fn service_offer_and_receipts_do_not_depend_on_a_profile() {
        use super::{offer_service, service_acknowledged};
        for action in ["status", "install", "repair", "remove", "decline"] {
            gatekit_manager::validate(super::args(&["network-service", action])).unwrap();
        }
        let offer = json!({"service":"absent","offer":true});
        assert!(offer_service(&offer));
        assert!(!service_acknowledged(&offer, "decline"));
        let declined = json!({"service":"absent","offer":false});
        assert!(!offer_service(&declined));
        assert!(service_acknowledged(&declined, "decline"));
        assert!(service_acknowledged(&declined, "remove"));
        for service in ["stopped", "running", "unknown", "damaged"] {
            let mut data = json!({"service":service, "offer":true});
            assert!(!offer_service(&data));
            assert!(!service_acknowledged(&data, "install"));
            data["offer"] = json!(false);
            assert!(!service_acknowledged(&data, "remove"));
            for action in ["install", "repair"] {
                assert_eq!(service_acknowledged(&data, action), service == "running");
            }
        }
        assert!(!offer_service(&json!(null)));
        assert!(!service_acknowledged(&json!({}), "decline"));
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
