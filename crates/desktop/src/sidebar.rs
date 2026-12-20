use super::*;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Row {
    Group(usize, usize),
    Profile(usize),
}

#[derive(Default)]
pub struct Sidebar {
    pub layout: Layout,
    pub revision: u64,
    pub rows: Vec<Row>,
    pub active: Vec<usize>,
    pub jump: bool,
    pub animate: bool,
}

pub fn live(profile: &Value) -> bool {
    let session = &profile["session"];
    session.n("pid") > 0 && matches!(session.s("state"), "running" | "menu" | "hidden")
}

impl Sidebar {
    fn rebuild(&mut self, profiles: &[Value], query: &str) {
        self.layout.reconcile(profiles);
        self.rows.clear();
        self.active.clear();
        for (i, mut rows) in self.layout.buckets(profiles).into_iter().enumerate() {
            let group = &self.layout.groups[i];
            self.active.extend(rows.iter().copied().filter(|&n| {
                let session = &profiles[n]["session"];
                session.n("pid") > 0 && session.s("state") != "busy"
            }));
            if !query.is_empty() {
                rows.retain(|&n| {
                    let p = &profiles[n];
                    [p.s("name"), group.as_str()]
                        .into_iter()
                        .chain(strings(p.items("badges")))
                        .any(|s| s.to_lowercase().contains(query))
                });
                if rows.is_empty() {
                    continue;
                }
            }
            if self.layout.groups.len() > 1 {
                self.rows.push(Row::Group(i, rows.len()));
                if query.is_empty() && self.layout.collapsed.contains(group) {
                    continue;
                }
            }
            self.rows.extend(rows.into_iter().map(Row::Profile));
        }
    }
}

pub fn motion_enabled() -> bool {
    use windows_sys::Win32::UI::WindowsAndMessaging::*;
    let mut enabled = 0i32;
    unsafe {
        SystemParametersInfoW(
            SPI_GETCLIENTAREAANIMATION,
            0,
            (&mut enabled as *mut i32).cast(),
            0,
        ) != 0
            && enabled != 0
    }
}

impl Desktop {
    pub fn profile_anchor(&self) -> Option<(bool, String)> {
        let offset = self.profiles_scroll.logical_scroll_top();
        if offset.item_ix == 0 && offset.offset_in_item == px(0.) {
            return None;
        }
        match *self.sidebar.rows.get(offset.item_ix)? {
            Row::Group(i, _) => Some((true, self.sidebar.layout.groups.get(i)?.clone())),
            Row::Profile(i) => Some((false, self.profiles.get(i)?.s("id").to_owned())),
        }
    }
    pub fn restore_profile_anchor(&self, anchor: Option<(bool, String)>) {
        let Some((group, key)) = anchor else { return };
        if let Some(i) = self.sidebar.rows.iter().position(|row| match *row {
            Row::Group(i, _) => group && self.sidebar.layout.groups[i] == key,
            Row::Profile(i) => !group && self.profiles[i].s("id") == key,
        }) {
            let mut pos = self.profiles_scroll.logical_scroll_top();
            pos.item_ix = i;
            self.profiles_scroll.scroll_to(pos);
        }
    }
    pub fn profiles_visible(&self, _: &App) -> Vec<usize> {
        self.sidebar
            .rows
            .iter()
            .filter_map(|row| match row {
                Row::Profile(i) => Some(*i),
                _ => None,
            })
            .collect()
    }
    pub fn rebuild_sidebar(&mut self, top: bool, cx: &App) {
        let query = self.search.read(cx).text.trim().to_lowercase();
        let scroll = &self.profiles_scroll;
        let mut offset = scroll.logical_scroll_top();
        self.sidebar.rebuild(&self.profiles, &query);
        let count = self.sidebar.rows.len();
        scroll.reset(count);
        if !top && count > 0 {
            offset.item_ix = offset.item_ix.min(count - 1);
            scroll.scroll_to(offset);
        }
        if self.sidebar.jump
            && self
                .profiles_visible(cx)
                .iter()
                .any(|&i| self.profiles[i].s("id") == self.profile_id)
        {
            self.reveal_profile();
            self.sidebar.jump = false;
        }
    }
    pub fn reveal_profile(&self) {
        if let Some(ix) = self.sidebar.rows.iter().position(
            |row| matches!(row,Row::Profile(i) if self.profiles[*i].s("id")==self.profile_id),
        ) {
            if self.profiles_scroll.bounds_for_item(ix).is_some() {
                self.profiles_scroll.scroll_to_reveal_item(ix)
            } else {
                // GPUI doesn't know unmeasured row heights until first paint.
                self.profiles_scroll.scroll_to(ListOffset {
                    item_ix: ix,
                    offset_in_item: px(0.),
                })
            }
        }
    }
    pub fn layout_command(&self, parts: &[&str]) -> Vec<String> {
        let mut cmd = args(&[
            "profile",
            "layout",
            "--expect",
            &self.sidebar.revision.to_string(),
        ]);
        cmd.extend(args(parts));
        cmd
    }
    pub fn reorder_profiles(
        &mut self,
        source: &str,
        target: &str,
        after: bool,
        cx: &mut Context<Self>,
    ) {
        if self.busy.is_some() || !self.search.read(cx).text.trim().is_empty() || source == target {
            return;
        }
        let mut cmd = self.layout_command(&["move", source, target]);
        if after {
            cmd.push("--after".into());
        }
        self.submit(vec![cmd], cx);
    }
    pub fn move_neighbor(&mut self, key: &str, down: bool, cx: &mut Context<Self>) {
        let groups = key.starts_with('@');
        let sequence = self
            .sidebar
            .rows
            .iter()
            .filter_map(|row| match row {
                Row::Group(i, _) if groups => Some(format!("@{}", self.sidebar.layout.groups[*i])),
                Row::Profile(i) if !groups && !self.profiles[*i].b("offline") => {
                    Some(self.profiles[*i].s("id").to_owned())
                }
                _ => None,
            })
            .collect::<Vec<_>>();
        if let Some(i) = sequence.iter().position(|id| id == key)
            && let Some(target) = sequence.get(if down { i + 1 } else { i.saturating_sub(1) })
        {
            self.reorder_profiles(key, target, down, cx);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[::core::prelude::v1::test]
    fn hidden_matches_are_revealed_without_changing_the_saved_state() {
        let mut s = Sidebar::default();
        let profiles = vec![
            json!({"id":"a","name":"Русский Тест","group":"Lab","session":{"state":"running","pid":8,"hidden":true}}),
            json!({"id":"b","name":"Research","group":"Lab","session":{"state":"busy"}}),
            json!({"id":"c","name":"First","group":"","session":{"state":"starting","pid":9}}),
        ];
        s.layout.collapsed.insert("Lab".to_owned());
        s.rebuild(&profiles, "");
        assert_eq!(s.active, [0, 2]);
        assert!(live(&profiles[0]));
        assert!(!live(&profiles[1]) && !live(&profiles[2]));
        let initial = s.rows.clone();
        assert_eq!(
            initial,
            [Row::Group(0, 2), Row::Group(1, 1), Row::Profile(2)]
        );
        s.rebuild(&profiles, "рус");
        assert_eq!(s.rows, [Row::Group(0, 1), Row::Profile(0)]);
        s.rebuild(&profiles, "");
        assert_eq!(s.rows, initial);
    }
}
