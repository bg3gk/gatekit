//! Calendar dates use local civil time. Relative ages use elapsed seconds
//! across daylight-saving transitions. All visible labels share one wake-up.
use super::*;
use jiff::{Timestamp, tz::TimeZone};
use std::{cell::RefCell, time::Duration};

#[derive(Clone, Copy)]
pub struct Date {
    pub(super) seconds: Option<i64>,
    pub relative: bool,
    pub clock: bool,
    pub seconds_precision: bool,
}

#[derive(Default)]
pub struct Clock(RefCell<Option<(i64, Task<()>)>>);

impl Clock {
    fn schedule(&self, deadline: i64, cx: &mut Context<Desktop>) {
        let mut timer = self.0.borrow_mut();
        if timer.as_ref().is_some_and(|(at, _)| *at <= deadline) {
            return;
        }
        let delay = (deadline * 1000 - Timestamp::now().as_millisecond()).max(1);
        let task = cx.spawn(async move |view, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(delay as u64))
                .await;
            let _ = view.update(cx, |s, cx| {
                s.clock.0.borrow_mut().take();
                cx.notify();
            });
        });
        *timer = Some((deadline, task));
    }
}

impl Date {
    pub fn unix(seconds: u64) -> Self {
        Self {
            seconds: i64::try_from(seconds).ok(),
            relative: true,
            clock: false,
            seconds_precision: false,
        }
    }

    pub fn iso(source: &str) -> Self {
        Self {
            seconds: source.parse::<Timestamp>().ok().map(|t| t.as_second()),
            ..Self::unix(0)
        }
    }

    fn absolute(self, stamp: Timestamp, zone: TimeZone, precise: bool) -> String {
        let local = stamp.to_zoned(zone);
        let day = format!(
            "{} {} {:04}",
            local.day(),
            tr(&format!("date.month.m{}", local.month())),
            local.year()
        );
        if precise || (self.clock && self.seconds_precision) {
            format!(
                "{day}, {:02}:{:02}:{:02}",
                local.hour(),
                local.minute(),
                local.second()
            )
        } else if self.clock {
            format!("{day}, {:02}:{:02}", local.hour(), local.minute())
        } else {
            day
        }
    }

    fn format(
        self,
        now: i64,
        zone: impl FnOnce() -> TimeZone,
    ) -> (String, Option<Timestamp>, Option<i64>) {
        if self.seconds == Some(0) {
            return (tr("date.never"), None, None);
        }
        let Some(stamp) = self.seconds.and_then(|t| Timestamp::from_second(t).ok()) else {
            return (tr("date.unknown"), None, None);
        };
        let age = now - stamp.as_second();
        if !self.relative || !(0..604800).contains(&age) {
            return (self.absolute(stamp, zone(), false), Some(stamp), None);
        }
        let (step, key) = match age {
            0..60 => (60, "date.now"),
            60..3600 => (60, "date.minutes"),
            3600..86400 => (3600, "date.hours"),
            _ => (86400, "date.days"),
        };
        let text = if age < 60 {
            tr(key)
        } else {
            i18n::age(key, age / step)
        };
        (text, Some(stamp), Some(now + step - age % step))
    }

    pub fn label(
        self,
        id: impl Into<ElementId>,
        clock: &Clock,
        cx: &mut Context<Desktop>,
    ) -> Stateful<Div> {
        let (text, tip, next) = self.format(Timestamp::now().as_second(), TimeZone::system);
        if let Some(deadline) = next {
            clock.schedule(deadline, cx);
        }
        note(text).id(id).when_some(tip, |v, tip| {
            v.tooltip(move |_, cx| {
                cx.new(|_| Tip(self.absolute(tip, TimeZone::system(), true)))
                    .into()
            })
        })
    }

    pub fn fact(self, key: &'static str, clock: &Clock, cx: &mut Context<Desktop>) -> Div {
        row()
            .items_start()
            .child(note(tr(key)).w(unit(115.)).flex_none())
            .child(self.label(key, clock, cx).flex_1().min_w_0())
    }
}

#[cfg(test)]
mod tests {
    use super::{Date, TimeZone};
    use crate::i18n;

    #[test]
    fn boundaries_and_tooltip() {
        i18n::load("ru", false).unwrap();
        let date = Date::iso("2026-12-10T14:32:08Z");
        let then = date.seconds.unwrap();
        for (age, expected, next) in [
            (0, "Только что", Some(60)),
            (59, "Только что", Some(60)),
            (180, "3 мин назад", Some(240)),
            (7200, "2 часа назад", Some(10800)),
            (432000, "5 дней назад", Some(518400)),
            (604799, "6 дней назад", Some(604800)),
            (604800, "10 дек 2026", None),
        ] {
            let (text, tip, boundary) = date.format(then + age, || {
                assert!(
                    age >= 604800,
                    "Relative labels must not convert local time until hover"
                );
                TimeZone::UTC
            });
            assert_eq!(text, expected);
            assert_eq!(
                date.absolute(tip.unwrap(), TimeZone::UTC, true),
                "10 дек 2026, 14:32:08"
            );
            assert_eq!(boundary, next.map(|delta| then + delta));
        }
        i18n::load("en", false).unwrap();
        let precise = Date {
            relative: false,
            clock: true,
            seconds_precision: true,
            ..date
        };
        assert_eq!(
            precise.format(then, || TimeZone::UTC).0,
            "10 Dec 2026, 14:32:08"
        );
    }
}
