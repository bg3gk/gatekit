//! One gesture for both virtual lists. The owning view validates and persists the move.
use super::*;

#[derive(Clone)]
enum Area {
    Profiles(ListState, u64),
    Library(Page, ScrollHandle, Arc<Cancellation>),
}

impl Area {
    fn accepts(&self, other: &Self, from: &str, to: &str) -> bool {
        from != to
            && match (self, other) {
                (Self::Profiles(_, a), Self::Profiles(_, b)) => {
                    a == b && (!from.starts_with('@') || to.starts_with('@'))
                }
                (Self::Library(a, _, read), Self::Library(b, _, other)) => {
                    a == b && Arc::ptr_eq(read, other) && !read.is_cancelled()
                }
                _ => false,
            }
    }

    fn scroll(&self, pos: Point<Pixels>) -> bool {
        let bounds = match self {
            Self::Profiles(list, _) => list.viewport_bounds(),
            Self::Library(_, scroll, _) => scroll.bounds(),
        };
        if !bounds.contains(&pos) {
            return false;
        }
        let top = pos.y - bounds.top();
        let bottom = bounds.bottom() - pos.y;
        let speed = (unit(32.) - top.min(bottom)).max(px(0.)) * 0.42;
        let delta = if top < bottom { -speed } else { speed };
        if delta == px(0.) {
            return false;
        }
        match self {
            Self::Profiles(list, _) => {
                let old = list.scroll_px_offset_for_scrollbar();
                list.scroll_by(delta);
                old != list.scroll_px_offset_for_scrollbar()
            }
            Self::Library(_, scroll, _) => {
                let old = scroll.offset();
                let y = (old.y - delta).clamp(-scroll.max_offset().y, px(0.));
                scroll.set_offset(point(old.x, y));
                old.y != y
            }
        }
    }
}

#[derive(Clone)]
struct Drag {
    id: String,
    label: String,
    area: Area,
}

impl Render for Drag {
    fn render(&mut self, w: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        // The preview outlives its source row while the viewport scrolls.
        if self.area.scroll(w.mouse_position()) {
            w.on_next_frame(|w, cx| {
                if cx.has_active_drag() {
                    w.refresh();
                }
            });
        }
        div()
            .rounded_md()
            .px_3()
            .py_1()
            .max_w(unit(250.))
            .truncate()
            .bg(rgb(colors().panel))
            .text_color(rgb(colors().accent))
            .child(self.label.clone())
    }
}

pub fn profile(
    row: Stateful<Div>,
    id: String,
    label: String,
    s: &Desktop,
    cx: &mut Context<Desktop>,
) -> Stateful<Div> {
    sortable(
        row,
        Drag {
            id,
            label,
            area: Area::Profiles(s.profiles_scroll.clone(), s.sidebar.revision),
        },
        cx,
    )
}

pub fn library(
    row: Stateful<Div>,
    id: String,
    label: String,
    s: &Desktop,
    cx: &mut Context<Desktop>,
) -> Stateful<Div> {
    let area = Area::Library(
        s.page,
        s.items_scroll.0.borrow().base_handle.clone(),
        s.request.clone(),
    );
    sortable(row, Drag { id, label, area }, cx)
}

fn sortable(row: Stateful<Div>, target: Drag, cx: &mut Context<Desktop>) -> Stateful<Div> {
    let mut row = row
        .relative()
        .cursor_move()
        .on_drag(target.clone(), |drag, _, _, cx| cx.new(|_| drag.clone()));
    for after in [false, true] {
        let area = target.area.clone();
        let id = target.id.clone();
        let to = id.clone();
        let zone = div()
            .absolute()
            .left_0()
            .right_0()
            .h(relative(0.5))
            .when(after, |s| s.bottom_0())
            .when(!after, |s| s.top_0())
            .can_drop(move |value, _, _| {
                value
                    .downcast_ref::<Drag>()
                    .is_some_and(|drag| area.accepts(&drag.area, &drag.id, &id))
            })
            .drag_over::<Drag>(move |s, _, _, _| {
                let s = if after {
                    s.border_b_2()
                } else {
                    s.border_t_2()
                };
                s.border_color(rgb(colors().accent))
            })
            .on_drop(cx.listener(move |s, from: &Drag, w, cx| {
                if s.busy.is_some() || !matches!(s.overlay, Overlay::None) {
                    return;
                }
                match &from.area {
                    Area::Profiles(_, revision) if s.sidebar.revision == *revision => {
                        s.reorder_profiles(&from.id, &to, after, cx)
                    }
                    Area::Library(page, _, read)
                        if s.page == *page && Arc::ptr_eq(read, &s.request) =>
                    {
                        s.act(Action::Move(from.id.clone(), to.clone(), after), w, cx)
                    }
                    _ => {}
                }
            }));
        row = row.child(zone);
    }
    row
}

pub fn moved(mut ids: Vec<String>, from: &str, target: &str, after: bool) -> Option<Vec<String>> {
    let source = ids.iter().position(|s| s == from)?;
    let target = ids.iter().position(|s| s == target)?;
    let insert = target + usize::from(after) - usize::from(source < target);
    if source == target || source == insert {
        return None;
    }
    let id = ids.remove(source);
    ids.insert(insert, id);
    Some(ids)
}

#[cfg(test)]
mod tests {
    use super::{args, moved};

    #[test]
    fn move_uses_drop_edge_in_both_directions() {
        let drag = |from, to, after| moved(args(&["a", "b", "c"]), from, to, after);
        assert_eq!(drag("a", "c", true).unwrap(), ["b", "c", "a"]);
        assert_eq!(drag("a", "c", false).unwrap(), ["b", "a", "c"]);
        assert_eq!(drag("c", "a", false).unwrap(), ["c", "a", "b"]);
        assert_eq!(drag("c", "a", true).unwrap(), ["a", "c", "b"]);
        assert!(drag("x", "c", false).is_none());
        assert!(drag("a", "a", true).is_none());
        assert!(drag("a", "b", false).is_none());
        assert!(drag("b", "a", true).is_none());
    }
}
