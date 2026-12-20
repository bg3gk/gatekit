//! A single-line GPUI editor. Native IME ranges are UTF-16, selection offsets
//! in the editor and the shaped line are UTF-8 byte indexes.
use super::*;
use std::ops::Range;

pub(super) struct Field {
    pub text: String,
    hint: &'static str,
    pub(super) focus: FocusHandle,
    anchor: usize,
    caret: usize,
    marked: Option<Range<usize>>,
    layout: Option<(ShapedLine, Pixels)>,
}

fn byte(text: &str, utf16: usize) -> usize {
    let mut n = 0;
    for (pos, ch) in text.char_indices() {
        n += ch.len_utf16();
        if n > utf16 {
            return pos;
        }
    }
    text.len()
}

impl Field {
    pub fn new(hint: &'static str, cx: &mut Context<Self>) -> Self {
        Self {
            text: String::new(),
            hint,
            focus: cx.focus_handle().tab_stop(true),
            anchor: 0,
            caret: 0,
            marked: None,
            layout: None,
        }
    }
    pub fn set(&mut self, value: String, cx: &mut Context<Self>) {
        self.text = value;
        self.caret = self.text.len();
        self.anchor = self.caret;
        self.layout = None;
        self.marked = None;
        cx.notify();
    }
    fn selection(&self) -> Range<usize> {
        self.anchor.min(self.caret)..self.anchor.max(self.caret)
    }
    fn to_native(&self, r: Range<usize>) -> Range<usize> {
        self.text[..r.start].encode_utf16().count()..self.text[..r.end].encode_utf16().count()
    }
    fn bytes(&self, r: Range<usize>) -> Range<usize> {
        byte(&self.text, r.start)..byte(&self.text, r.end)
    }
    fn edit(&mut self, r: Range<usize>, text: &str, cx: &mut Context<Self>) {
        let text = text.replace(['\r', '\n', '\t', '\0'], "");
        if self.text.len() - r.len() + text.len() > 131072 {
            return;
        }
        self.caret = r.start + text.len();
        self.anchor = self.caret;
        self.text.replace_range(r, &text);
        self.marked = None;
        self.layout = None;
        cx.notify()
    }
    fn key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let key = &event.keystroke;
        let r = self.selection();
        let prev = self.text[..self.caret]
            .char_indices()
            .next_back()
            .map_or(0, |(i, _)| i);
        let next = self.caret
            + self.text[self.caret..]
                .chars()
                .next()
                .map_or(0, char::len_utf8);
        match (key.modifiers.control, key.key.as_str()) {
            (true, "a") => {
                self.anchor = 0;
                self.caret = self.text.len();
            }
            (true, "c" | "x") => {
                if !r.is_empty() {
                    cx.write_to_clipboard(ClipboardItem::new_string(self.text[r.clone()].into()));
                    if key.key == "x" {
                        self.edit(r, "", cx)
                    }
                }
            }
            (true, "v") => {
                if let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) {
                    self.edit(r, &text, cx)
                }
            }
            (_, "delete" | "backspace") => {
                let range = if !r.is_empty() {
                    r
                } else if key.key == "delete" {
                    self.caret..next
                } else {
                    prev..self.caret
                };
                self.edit(range, "", cx)
            }
            (_, k @ ("home" | "end" | "left" | "right")) => {
                self.caret = match k {
                    "home" => 0,
                    "end" => self.text.len(),
                    "left" if !key.modifiers.shift && !r.is_empty() => r.start,
                    "right" if !key.modifiers.shift && !r.is_empty() => r.end,
                    "left" => prev,
                    _ => next,
                };
                if !key.modifiers.shift {
                    self.anchor = self.caret
                }
            }
            _ => return,
        }
        cx.stop_propagation();
        window.notify_text_input_changed(&self.focus);
        cx.notify();
    }
    fn hit(&self, x: Pixels) -> usize {
        self.layout
            .as_ref()
            .map_or(self.text.len(), |(line, left)| {
                line.closest_index_for_x(x - *left).min(self.text.len())
            })
    }
}

impl EntityInputHandler for Field {
    fn text_for_range(
        &mut self,
        r: Range<usize>,
        actual: &mut Option<Range<usize>>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<String> {
        let r = self.bytes(r);
        *actual = Some(self.to_native(r.clone()));
        self.text.get(r).map(str::to_owned)
    }
    fn selected_text_range(
        &mut self,
        _: bool,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        Some(UTF16Selection {
            range: self.to_native(self.selection()),
            reversed: self.caret < self.anchor,
        })
    }
    fn marked_text_range(&self, _: &mut Window, _: &mut Context<Self>) -> Option<Range<usize>> {
        self.marked.clone().map(|r| self.to_native(r))
    }
    fn unmark_text(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        self.marked = None;
        cx.notify()
    }
    fn replace_text_in_range(
        &mut self,
        r: Option<Range<usize>>,
        text: &str,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let r = r
            .map(|r| self.bytes(r))
            .or_else(|| self.marked.clone())
            .unwrap_or_else(|| self.selection());
        self.edit(r, text, cx)
    }
    fn replace_and_mark_text_in_range(
        &mut self,
        r: Option<Range<usize>>,
        text: &str,
        selected: Option<Range<usize>>,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let r = r
            .map(|r| self.bytes(r))
            .or_else(|| self.marked.clone())
            .unwrap_or_else(|| self.selection());
        let start = r.start;
        self.edit(r, text, cx);
        if self.caret > start {
            self.marked = Some(start..self.caret);
            if let Some(s) = selected {
                let part = &self.text[start..self.caret];
                self.anchor = start + byte(part, s.start);
                self.caret = start + byte(part, s.end);
            }
        }
    }
    fn bounds_for_range(
        &mut self,
        r: Range<usize>,
        bounds: Bounds<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        let (line, left) = self.layout.as_ref()?;
        let r = self.bytes(r);
        let start = line.x_for_index(r.start);
        Some(Bounds::new(
            point(*left + start, bounds.top()),
            size(line.x_for_index(r.end) - start, bounds.size.height),
        ))
    }
    fn character_index_for_point(
        &mut self,
        p: Point<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<usize> {
        Some(self.text[..self.hit(p.x)].encode_utf16().count())
    }
}
impl Render for Field {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let entity = cx.entity();
        let active = self.focus.is_focused(window);
        let text: SharedString = if self.text.is_empty() {
            match self.hint {
                hint if hint.starts_with("forms.") || hint.starts_with("profile.") => {
                    crate::tr(hint).into()
                }
                _ => self.hint.into(),
            }
        } else {
            self.text.clone().into()
        };
        let color = if self.text.is_empty() {
            colors().muted
        } else {
            colors().text
        };
        let selection = self.selection();
        let caret = self.caret;
        let focus = self.focus.clone();
        div()
            .id("editor")
            .h(unit(32.))
            .w_full()
            .px_3()
            .flex()
            .items_center()
            .rounded_md()
            .bg(rgb(colors().well))
            .border_1()
            .border_color(rgb(if active {
                colors().accent
            } else {
                colors().line
            }))
            .track_focus(&self.focus)
            .cursor(CursorStyle::IBeam)
            .on_key_down(cx.listener(Self::key))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|s, e: &MouseDownEvent, w, c| {
                    w.focus(&s.focus, c);
                    s.caret = s.hit(e.position.x);
                    if !e.modifiers.shift {
                        s.anchor = s.caret
                    }
                    if e.click_count >= 2 {
                        s.anchor = 0;
                        s.caret = s.text.len()
                    }
                    c.notify();
                }),
            )
            .child(
                div().w_full().h(unit(20.)).overflow_hidden().child(
                    canvas(
                        |_, _, _| (),
                        move |bounds, _, window, cx| {
                            let run = TextRun {
                                len: text.len(),
                                font: window.text_style().font(),
                                color: rgb(color).into(),
                                background_color: None,
                                underline: None,
                                strikethrough: None,
                            };
                            let line =
                                window
                                    .text_system()
                                    .shape_line(text, unit(BASE), &[run], None);
                            let offset =
                                (line.x_for_index(caret) - bounds.size.width + px(2.)).max(px(0.));
                            let left = bounds.left() - offset;
                            window.handle_input(
                                &focus,
                                ElementInputHandler::new(bounds, entity.clone()),
                                cx,
                            );
                            if active {
                                let x = line.x_for_index(selection.start);
                                let width = (line.x_for_index(selection.end) - x).max(px(1.));
                                window.paint_quad(fill(
                                    Bounds::new(
                                        point(left + x, bounds.top() + px(1.)),
                                        size(width, unit(18.)),
                                    ),
                                    rgb(if selection.is_empty() {
                                        colors().accent
                                    } else {
                                        colors().outline
                                    }),
                                ));
                            }
                            let _ = line.paint(
                                point(left, bounds.top()),
                                unit(20.),
                                TextAlign::Left,
                                None,
                                window,
                                cx,
                            );
                            entity.update(cx, |s, _| s.layout = Some((line, left)));
                        },
                    )
                    .size_full(),
                ),
            )
    }
}

#[::core::prelude::v1::test]
fn unicode_offsets_do_not_split_surrogate_pairs() {
    let s = "ф🗺a";
    assert_eq!([0, 1, 2, 3, 4, 5].map(|i| byte(s, i)), [0, 2, 2, 6, 7, 7]);
}
