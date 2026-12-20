use super::*;

impl Desktop {
    pub(super) fn conflict_report(&self, report: &Value, cx: &mut Context<Self>) -> Div {
        let mut navigation = row().child(btn(
            "refresh-conflicts",
            tr("settings.reload"),
            self.conflicts(&["show"]),
            cx,
        ));
        if report.n("count") > 1 {
            for (direction, label) in [
                ("previous", "resources.previous"),
                ("next", "resources.next"),
            ] {
                navigation = navigation.child(btn(
                    direction,
                    tr(label),
                    self.conflicts(&["show", report.s(direction)]),
                    cx,
                ));
            }
        }
        let mut body = col().child(navigation).child(line());
        for (i, text) in strings(report.items("lines")).enumerate() {
            body = body.child(if i == 0 {
                strong(text.to_owned())
            } else {
                div().child(text.to_owned())
            });
        }
        if report.b("stale") || report.s("id").is_empty() {
            return body;
        }
        let id = report.s("id");
        if !report.items("alternatives").is_empty() {
            body = body.child(line()).child(caption(tr("menu.choose")));
            for (i, (key, label)) in strings(report.items("alternatives"))
                .zip(strings(report.items("labels")))
                .enumerate()
            {
                let button = btn(
                    ("preview-choice", i),
                    label.to_owned(),
                    self.conflicts(&["preview", id, key]),
                    cx,
                )
                .when(key == report.s("choice"), |b| {
                    b.border_color(rgb(colors().accent))
                });
                body = body.child(button);
            }
        }
        if !report.s("choice").is_empty() && report["preview"].is_object() {
            body = body.child(primary(
                "save-choice",
                tr("menu.apply_choice"),
                self.conflicts(&["apply", id, report.s("choice")]),
                cx,
            ));
        }
        if report["inputs"]["preference"].is_object() {
            body = body.child(btn(
                "reset-choice",
                tr("menu.clear_choice"),
                self.conflicts(&["reset", id]),
                cx,
            ));
        }
        body
    }
}
