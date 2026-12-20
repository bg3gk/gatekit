//! A capture belongs to the launch visible at the time of the click. Keep
//! only a bounded set of receipts so publishing does not block navigation.
use super::*;
use std::collections::{BTreeMap, VecDeque};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Kind {
    Shot,
    Series,
    Gif,
}

impl Kind {
    pub const ALL: [Self; 3] = [Self::Shot, Self::Series, Self::Gif];

    pub fn label(self) -> &'static str {
        match self {
            Self::Shot => "capture.shot",
            Self::Series => "capture.series",
            Self::Gif => "capture.gif",
        }
    }

    fn action(self) -> &'static str {
        match self {
            Self::Shot => "shot",
            Self::Series => "series",
            Self::Gif => "gif",
        }
    }

    pub fn from_command(command: &[String]) -> Option<Self> {
        let first = command.first()?;
        Self::ALL.into_iter().find(|kind| kind.action() == first)
    }

    pub fn custom(
        self,
        target: &Target,
        values: &[String],
        jpeg: bool,
        replay: bool,
    ) -> io::Result<Vec<String>> {
        let mut command = vec![self.action().to_owned()];
        for (name, value) in ["width", "height"].into_iter().zip(values) {
            if !value.is_empty() {
                command.push(format!("--{name}={value}"));
            }
        }
        if self != Self::Shot {
            command.push(format!("--duration={}s", values[2].replace(',', ".")));
            if self == Self::Gif {
                command.push(format!("--fps={}", values[3]));
            } else {
                command.push(format!("--interval={}ms", values[3].replace(',', ".")));
                if replay {
                    command.push("--gif".into());
                }
            }
        }
        if jpeg && self != Self::Gif {
            command.push("--format=jpeg".into());
        }
        command.extend(target.scope());
        // No file access, worker creation or duplicate numeric grammar.
        gatekit_manager::validate(command.clone()).map_err(|err| {
            let reason = err.to_string();
            let key = if reason.contains("--width") || reason.contains("--height") {
                "capture.bounds_error"
            } else if reason.contains("--fps") {
                "capture.fps_error"
            } else if reason.starts_with("A series must contain") {
                "capture.samples_error"
            } else {
                "capture.time_error"
            };
            io::Error::other(tr(key))
        })?;
        Ok(command)
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Target {
    pub profile: String,
    pub root: String,
    session: String,
    pid: u32,
}

impl Target {
    pub fn read(profile: &Value) -> Option<Self> {
        let session = &profile["session"];
        let pid = u32::try_from(session.n("pid")).ok()?;
        if pid == 0
            || profile.b("offline")
            || profile.s("id").is_empty()
            || profile.s("root").is_empty()
            || session.s("session").is_empty()
            || !matches!(
                session.s("state"),
                "running" | "menu" | "hidden" | "timeout"
            )
        {
            return None;
        }
        Some(Self {
            profile: profile.s("id").into(),
            root: profile.s("root").into(),
            session: session.s("session").into(),
            pid,
        })
    }

    fn scope(&self) -> Vec<String> {
        args(&[
            "-p",
            &self.root,
            "--session",
            &self.session,
            "--pid",
            &self.pid.to_string(),
        ])
    }

    pub fn quick(&self, parts: &[&str]) -> Vec<String> {
        let mut command = args(parts);
        command.extend(self.scope());
        command
    }

    pub fn selected(profile: &Value, command: &[String]) -> io::Result<Self> {
        Self::read(profile)
            .filter(|selected| command.ends_with(&selected.scope()))
            .ok_or_else(|| io::Error::other(tr("capture.changed")))
    }
}

struct Receipt {
    profile: String,
    text: String,
    failed: bool,
}

#[derive(Default)]
pub struct History {
    next: u64,
    pending: BTreeMap<u64, (Target, Kind)>,
    recent: VecDeque<Receipt>,
}

impl History {
    pub fn busy(&self) -> bool {
        !self.pending.is_empty()
    }

    pub fn begin(&mut self, target: Target, kind: Kind) -> io::Result<u64> {
        // The shared service owns per-session admission across publishers.
        // Bound the number of background tasks this UI can start in total.
        if self.pending.len() >= 12 {
            return Err(io::Error::other(tr("errors.capture_busy")));
        }
        self.next = self
            .next
            .checked_add(1)
            .ok_or_else(|| io::Error::other(tr("errors.capture_busy")))?;
        self.pending.insert(self.next, (target, kind));
        Ok(self.next)
    }

    pub fn finish(&mut self, id: u64, result: io::Result<Value>) {
        let Some((target, kind)) = self.pending.remove(&id) else {
            return;
        };
        let (detail, failed) = match result {
            Ok(data) if data["session"] == target.session && data["pid"] == target.pid => (
                jobs::capture_receipt(kind == Kind::Shot, &data),
                data["complete"] == false,
            ),
            Ok(_) => (tr("capture.changed"), true),
            Err(e) => (i18n::diagnostic(&e.to_string()), true),
        };
        let text = format!(
            "{} · {} · PID {}\n{detail}",
            tr(kind.label()),
            target.session,
            target.pid
        );
        self.recent.push_front(Receipt {
            profile: target.profile,
            text,
            failed,
        });
        self.recent.truncate(16);
    }

    pub fn status(&self, profile: &str) -> Option<(String, bool)> {
        let mut text = String::new();
        let pending = self
            .pending
            .values()
            .filter(|(target, _)| target.profile == profile)
            .count();
        if pending > 0 {
            text = message("capture.pending", json!({"count":pending}));
        }
        let receipt = self.recent.iter().find(|r| r.profile == profile);
        if let Some(result) = receipt {
            if !text.is_empty() {
                text.push('\n');
            }
            text.push_str(&result.text);
        }
        (!text.is_empty()).then_some((text, receipt.is_some_and(|r| r.failed)))
    }

    pub fn details(&self, profile: &str) -> String {
        self.pending
            .values()
            .filter(|(target, _)| target.profile == profile)
            .map(|(target, kind)| {
                format!(
                    "{} · {} · PID {} · {}",
                    tr(kind.label()),
                    target.session,
                    target.pid,
                    tr("capture.working")
                )
            })
            .chain(
                self.recent
                    .iter()
                    .filter(|r| r.profile == profile)
                    .map(|r| r.text.clone()),
            )
            .collect::<Vec<_>>()
            .join("\n\n")
    }

    pub fn dismiss(&mut self, profile: &str) {
        self.recent.retain(|r| r.profile != profile);
    }
}

#[cfg(test)]
mod tests {
    use super::{History, Kind, Target, Value, args, io, json, tr};
    #[cfg(feature = "visual-tests")]
    use crate::{Action, Desktop, Form, Menu, Overlay, i18n};
    #[cfg(feature = "visual-tests")]
    use gpui::TestAppContext;

    fn profile() -> Value {
        json!({"id":"a", "root":"E:/Local A", "session":{
            "session":"first", "state":"menu", "pid":51, "renderer":"vulkan"
        }})
    }

    #[cfg(feature = "visual-tests")]
    #[gpui::test]
    fn capture_dialog_tracks_the_profile_on_gpui_test_platform(cx: &mut TestAppContext) {
        let (view, cx) = cx.add_window_view(|window, cx| {
            let mut s = Desktop::build_view(window, cx, None);
            s.preview = true;
            s.first_catalog = false;
            s.profile_id = "a".into();
            s.profiles = vec![profile()];
            s.info = json!({});
            s
        });
        for locale in ["en", "ru"] {
            for mode in Kind::ALL {
                cx.update(|window, cx| {
                    view.update(cx, |s, cx| {
                        i18n::load(locale, false).unwrap();
                        let menu = s.menu_items(Menu::Profile);
                        let custom = menu.iter().find(|(name, _)| name == &tr("capture.custom")).unwrap();
                        s.act(custom.1.clone(), window, cx);
                        assert!(matches!(s.overlay, Overlay::Form(ref form) if matches!(form.form, Form::Capture(Kind::Shot))));
                        if mode != Kind::Shot {
                            s.act(Action::Form(Form::Capture(mode)), window, cx);
                        }
                        if mode == Kind::Series {
                            s.act(Action::Toggle(1), window, cx);
                        }
                        let Overlay::Form(dialog) = &s.overlay else { panic!("Missing capture form") };
                        let commands = dialog.commands(s, cx).unwrap();
                        assert_eq!(commands.len(), 1);
                        let command = &commands[0];
                        assert_eq!(Kind::from_command(command), Some(mode));
                        assert_eq!(command.contains(&"--gif".to_owned()), mode == Kind::Series);
                        assert_eq!(Target::selected(s.profile(), command).unwrap().session, "first");
                        assert_eq!(command.contains(&"--width=1280".to_owned()), mode != Kind::Shot);
                    });
                });
                cx.run_until_parked();
                cx.update(|window, cx| {
                    view.update(cx, |s, cx| {
                        s.profiles[0]["session"]["session"] = json!("replacement");
                        s.act(Action::Submit, window, cx);
                        assert!(s.error && s.message == tr("capture.changed"));
                        assert!(matches!(s.overlay, Overlay::Form(_)));
                        assert!(s.busy.is_none() && !s.captures.busy());
                        s.profiles[0] = profile();
                        s.act(Action::Close, window, cx);
                    });
                });
            }
        }
    }

    #[core::prelude::v1::test]
    fn custom_requests_use_the_manager_parser_and_keep_the_game_out_of_the_dialog() {
        let p = profile();
        let t = Target::read(&p).unwrap();
        let custom = |kind: Kind, fields: &[&str]| kind.custom(&t, &args(fields), true, true);
        let shot = custom(Kind::Shot, &["8192", ""]).unwrap();
        assert_eq!(shot, t.quick(&["shot", "--width=8192", "--format=jpeg"]));
        let native = Kind::Shot
            .custom(&t, &args(&["", ""]), false, false)
            .unwrap();
        assert_eq!(native, t.quick(&["shot"]));
        let series = custom(Kind::Series, &["", "1", "0,001", "1"]).unwrap();
        assert_eq!(
            series,
            t.quick(&[
                "series",
                "--height=1",
                "--duration=0.001s",
                "--interval=1ms",
                "--gif",
                "--format=jpeg"
            ])
        );
        let plain = Kind::Series
            .custom(&t, &args(&["1280", "720", "3600", "3600000"]), false, false)
            .unwrap();
        assert_eq!(
            plain,
            t.quick(&[
                "series",
                "--width=1280",
                "--height=720",
                "--duration=3600s",
                "--interval=3600000ms"
            ])
        );
        let gif = custom(Kind::Gif, &["1280", "720", "10", "100"]).unwrap();
        assert_eq!(
            gif,
            t.quick(&[
                "gif",
                "--width=1280",
                "--height=720",
                "--duration=10s",
                "--fps=100"
            ])
        );
        for invalid in ["0", "8193", "2.5", "--output", "-1", "4294967296"] {
            assert!(custom(Kind::Shot, &[invalid, ""]).is_err());
            assert!(custom(Kind::Shot, &["", invalid]).is_err());
        }
        for invalid in ["0", "101", "10.5", "--fps=1"] {
            let e = custom(Kind::Gif, &["", "", "5", invalid]).unwrap_err();
            assert_eq!(e.to_string(), tr("capture.fps_error"));
        }
        for invalid in ["", "NaN", "0.0001", "3600.001", "-42", "--session=other"] {
            assert!(custom(Kind::Gif, &["", "", invalid, "10"]).is_err());
        }
        for invalid in ["0", "3600001", "inf", "-1"] {
            assert!(custom(Kind::Series, &["", "", "5", invalid]).is_err());
        }
        for (kind, fields) in [
            (Kind::Gif, ["", "", "10.001", "100"]),
            (Kind::Series, ["1920", "1080", "1,001", "1"]),
        ] {
            let error = custom(kind, &fields).unwrap_err();
            assert_eq!(error.to_string(), tr("capture.samples_error"));
        }
    }

    #[core::prelude::v1::test]
    fn request_cannot_follow_a_different_profile_session_or_process() {
        let p = profile();
        let t = Target::read(&p).unwrap();
        let command = t.quick(&["gif"]);
        assert_eq!(Target::selected(&p, &command).unwrap(), t);
        for (field, replacement) in [
            ("session", json!("new")),
            ("pid", json!(52)),
            ("pid", json!(0)),
            ("state", json!("stopping")),
            ("state", json!("starting")),
            ("state", json!("busy")),
            ("state", json!("stopped")),
        ] {
            let mut changed = p.clone();
            changed["session"][field] = replacement;
            assert!(Target::selected(&changed, &command).is_err());
        }
        let mut other = p.clone();
        other["root"] = json!("E:/B");
        assert!(Target::selected(&other, &command).is_err());
        other = p.clone();
        other["offline"] = json!(true);
        assert!(Target::selected(&other, &command).is_err());
        assert!(Target::selected(&p, &args(&["gif", "-p", "E:/Local A"])).is_err());
    }

    #[core::prelude::v1::test]
    fn concurrent_receipts_remain_with_their_request_even_after_a_profile_switch() {
        let mut h = History::default();
        let a = Target::read(&profile()).unwrap();
        let b = Target {
            profile: "b".into(),
            root: "E:/B".into(),
            session: "second".into(),
            pid: 100,
        };
        let record = h.begin(a.clone(), Kind::Series).unwrap();
        let first = h.begin(a.clone(), Kind::Shot).unwrap();
        let other = h.begin(b, Kind::Gif).unwrap();
        h.finish(
            first,
            Ok(json!({"session":"first","pid":51,"path":"screen.png","width":32,"height":32})),
        );
        h.finish(first, Err(io::Error::other("duplicate reply")));
        assert!(h.busy());
        assert!(h.details("a").contains("screen.png"));
        assert!(!h.details("b").contains("screen.png"));
        h.finish(
            other,
            Ok(json!({"session":"first","pid":51,"path":"foreign.gif"})),
        );
        assert!(h.status("b").unwrap().1);
        assert!(!h.details("b").contains("foreign.gif"));
        h.finish(
            record,
            Ok(
                json!({"session":"first","pid":51,"path":"Frames","width":64,"height":32,
            "count":7,"missed_intervals":2,"complete":true,"gif":"Frames/replay.gif"}),
            ),
        );
        assert!(!h.busy());
        let details = h.details("a");
        assert!(details.contains("screen.png") && details.contains("Frames/replay.gif"));
        assert!(!details.contains("duplicate reply"));
        h.dismiss("a");
        assert!(h.status("a").is_none() && h.status("b").is_some());
        let ids = (0..12)
            .map(|_| h.begin(a.clone(), Kind::Shot).unwrap())
            .collect::<Vec<_>>();
        assert!(h.begin(a, Kind::Shot).is_err());
        for id in ids {
            h.finish(id, Err(io::Error::other("Capture publication queue full")));
        }
        assert!(!h.busy() && h.details("a").contains(&tr("errors.capture_busy")));
    }
}
