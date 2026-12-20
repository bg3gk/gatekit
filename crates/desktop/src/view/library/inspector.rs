use super::*;

impl Desktop {
    fn resource_source(&self, step: &Value) -> String {
        let source = step.s("source");
        if source == "bg3" {
            return "BG3".into();
        }
        let row = (step.n("position") as usize)
            .checked_sub(1)
            .and_then(|index| self.rows().get(index))
            .filter(|row| row.s("priority") == source);
        if let Some(row) = row {
            let title = row.s(if row.b("package") { "title" } else { "name" });
            if !title.is_empty() {
                return title.into();
            }
        }
        source.to_owned()
    }

    pub(super) fn inspector(&self, mut card: Div, item: &Value, cx: &mut Context<Self>) -> Div {
        const PER_PAGE: usize = 16;
        let indices = item.items("references");
        if indices.is_empty() {
            return card;
        }
        let query = self.filter.read(cx).text.trim().to_lowercase();
        let filter = !query.is_empty() && item.s("resources").to_lowercase().contains(&query);
        let matches = indices
            .iter()
            .filter_map(|i| {
                let entry = &self.content["conflicts"][i.as_u64()? as usize];
                (!filter || entry.s("key").to_lowercase().contains(&query)).then_some(entry)
            })
            .collect::<Vec<_>>();
        let pages = matches.len().div_ceil(PER_PAGE);
        let current = self.resource_page.min(pages.saturating_sub(1));
        card = card.child(line()).child(heading(tr("resources.preview")));
        if pages > 1 {
            card = card.child(
                row()
                    .flex_wrap()
                    .when(current > 0, |v| {
                        v.child(
                            link("previous", Action::ResourcePage(current - 1), cx)
                                .child(tr("resources.previous")),
                        )
                    })
                    .child(note(format!("{} / {pages}", current + 1)))
                    .when(current + 1 < pages, |v| {
                        v.child(
                            link("next", Action::ResourcePage(current + 1), cx)
                                .child(tr("resources.next")),
                        )
                    }),
            );
        }
        for conflict in matches.into_iter().skip(current * PER_PAGE).take(PER_PAGE) {
            let status = match conflict.s("status") {
                "override" => ("resources.override", colors().accent),
                "merged" => ("resources.merged", colors().green),
                _ => ("resources.conflict", colors().error),
            };
            card = card.child(row_label(conflict, status));
            for step in conflict.items("history") {
                let position = step.n("position");
                let origin = step.s("source");
                let operation = tr(&format!(
                    "operations.{}",
                    step.s("operation").to_ascii_lowercase()
                ));
                let active = origin == conflict.s("source");
                card = card.child(
                    col()
                        .gap_1()
                        .pl_2()
                        .child(row_step(
                            position,
                            self.resource_source(step),
                            &operation,
                            active,
                        ))
                        .when(!step.s("field").is_empty(), |v| {
                            v.child(info_row("resources.field", step.s("field").to_owned()))
                        })
                        .when(!step.s("anchor").is_empty(), |v| {
                            v.child(info_row("resources.anchor", step.s("anchor").to_owned()))
                        })
                        .when(!step.s("value").is_empty(), |v| {
                            v.child(div().child(step.s("value").to_owned()))
                        }),
                );
            }
            if !conflict.s("source").is_empty()
                && let Some(winner) = conflict
                    .items("history")
                    .iter()
                    .rev()
                    .find(|step| step.s("source") == conflict.s("source"))
            {
                card = card.child(info_row("resources.source", self.resource_source(winner)));
            }
            if !conflict["result"].is_null() {
                let result = &conflict["result"];
                card = card.child(info_row(
                    "resources.final",
                    result
                        .as_str()
                        .map_or_else(|| result.to_string(), str::to_owned),
                ));
            }
            let reason = conflict.s("reason_code");
            if reason == "invalid_change" {
                let reason = conflict.s("reason");
                let text = if let Some((target, detail)) = reason.split_once(": ") {
                    format!("{target} · {}", i18n::diagnostic(detail))
                } else {
                    i18n::diagnostic(reason)
                };
                card = card.child(note(text).text_color(rgb(colors().error)));
            }
            card = card.child(note(if reason.is_empty() {
                i18n::diagnostic(conflict.s("reason"))
            } else {
                tr(&format!("reason.{reason}"))
            }));
        }
        card
    }
}

fn row_step(position: u64, source: String, operation: &str, active: bool) -> Div {
    row()
        .flex_wrap()
        .when(position > 0, |v| v.child(note(format!("#{position}"))))
        .child(strong(source).when(active, |s| s.text_color(rgb(colors().accent))))
        .child(note(operation.to_owned()))
}

fn row_label(conflict: &Value, (status, color): (&str, u32)) -> Div {
    col()
        .gap_1()
        .child(strong(conflict.s("key").to_owned()).font(assets::mono()))
        .child(
            row()
                .flex_wrap()
                .child(note(tr(&format!("kind.{}", conflict.s("kind")))))
                .child(note(tr(status)).text_color(rgb(color))),
        )
}
