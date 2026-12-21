use super::*;
use crate::inspection::{Report, Request, Section};

impl Desktop {
    pub(super) fn inspection_panel(
        &self,
        report: &Arc<Report>,
        section: usize,
        page: usize,
        cx: &mut Context<Self>,
    ) -> Div {
        let mut body = col().gap_3();
        if !report.subject.is_empty() {
            body = body.child(strong(report.subject.clone()));
        }
        if report.title == "inspect.save" {
            body = body.child(note(tr("inspect.warning")).text_color(rgb(colors().warning)));
            if !self.unavailable() && self.selection == report.subject {
                body = body.child(
                    row()
                        .flex_wrap()
                        .child(btn(
                            "restore-preview",
                            tr("inspect.restore"),
                            Action::Form(Form::Restore),
                            cx,
                        ))
                        .child(btn(
                            "inspect-export",
                            tr("action.export_file"),
                            Action::Form(Form::SaveExport),
                            cx,
                        )),
                );
            }
        }
        let Some(current) = report.sections.get(section) else {
            return body.child(note(tr("inspect.empty")));
        };
        let mut tabs = row().flex_wrap();
        for (i, part) in report.sections.iter().enumerate() {
            tabs = tabs.child(
                link(
                    ("inspect-tab", i),
                    Action::ShowInspection(report.clone(), i, 0),
                    cx,
                )
                .child(format!("{} · {}", tr(part.label), part.cards.len()))
                .when(i == section, |v| {
                    v.text_color(rgb(colors().accent))
                        .bg(rgb(colors().selected))
                }),
            );
        }
        body = body.child(tabs);
        if current.label == "inspect.observations" {
            body = body.child(note(tr("inspect.observed_hint")));
        } else if current.label == "inspect.literals" {
            body = body.child(note(tr("inspect.literal_hint")));
        } else if current.label == "inspect.outcomes" {
            body = body.child(note(tr("inspect.outcomes_hint")));
        }
        let pages = current.pages();
        let page = page.min(pages.saturating_sub(1));
        if pages > 1 {
            body = body.child(
                row()
                    .when(page > 0, |v| {
                        v.child(btn(
                            "inspect-back",
                            tr("resources.previous"),
                            Action::ShowInspection(report.clone(), section, page - 1),
                            cx,
                        ))
                    })
                    .child(note(format!("{} / {pages}", page + 1)))
                    .when(page + 1 < pages, |v| {
                        v.child(btn(
                            "inspect-next",
                            tr("resources.next"),
                            Action::ShowInspection(report.clone(), section, page + 1),
                            cx,
                        ))
                    }),
            );
        }
        let mut index = 0usize;
        for item in current
            .cards
            .iter()
            .skip(page * Section::PAGE_SIZE)
            .take(Section::PAGE_SIZE)
        {
            let mut card = col().gap_1().child(line());
            if !item.name.is_empty() {
                card = card.child(strong(item.name.clone()));
            }
            if let Some(status) = item.status {
                card = card.child(caption(tr(status)));
            }
            for (label, value) in &item.facts {
                card = card.child(info_row(label, value.clone()));
            }
            if !item.buttons.is_empty() {
                let mut actions = row().flex_wrap();
                for (label, request) in &item.buttons {
                    let mut text = tr(label);
                    if let Request::Edit(edit) = request
                        && !edit.source.is_empty()
                    {
                        text.push_str(&format!(" · {}", edit.source));
                    }
                    actions = actions.child(btn(
                        ("inspect-action", index),
                        text,
                        Action::Inspect(request.clone()),
                        cx,
                    ));
                    index += 1;
                }
                card = card.child(actions);
            }
            body = body.child(card);
        }
        body
    }
}
