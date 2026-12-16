//! カレンダーの画面の状態。出すのは Queue の期日別と同じタスク (inbox.md と todo.md の未完了で、
//! 期日を日付として読めるもの。core の `view::due_queue`) を、期日の日ごとに分けたもの。

use std::collections::BTreeMap;

use chrono::{Days, Months, NaiveDate};
use gtodo_core::document::Document;
use gtodo_core::sections::SectionNames;
use gtodo_core::store::FileKind;
use gtodo_core::view::{due_queue, entries};

use super::queue::{self, Item};

#[derive(Debug, Clone, Default)]
pub struct CalendarView {
    /// 選んでいる日。表示する月は、この日の月。
    pub date: NaiveDate,
    /// 期日ごとのタスク。
    pub days: BTreeMap<NaiveDate, Vec<Item>>,
}

impl CalendarView {
    /// 選んでいる日が期日のタスク。
    pub fn tasks(&self) -> &[Item] {
        self.days.get(&self.date).map_or(&[], Vec::as_slice)
    }

    /// 選ぶ日を `days` 日動かす。
    pub fn shift_days(&mut self, days: i64) {
        let n = Days::new(days.unsigned_abs());
        let moved = if days < 0 {
            self.date.checked_sub_days(n)
        } else {
            self.date.checked_add_days(n)
        };
        if let Some(date) = moved {
            self.date = date;
        }
    }

    /// 選ぶ日を `months` か月動かす。移った先の月に同じ日が無ければ、その月の末日にする。
    pub fn shift_months(&mut self, months: i32) {
        let n = Months::new(months.unsigned_abs());
        let moved = if months < 0 {
            self.date.checked_sub_months(n)
        } else {
            self.date.checked_add_months(n)
        };
        if let Some(date) = moved {
            self.date = date;
        }
    }
}

/// 期日ごとのタスク。同じ日の中は、期限切れなら Queue と同じ順、それ以外は inbox.md・todo.md の順。
pub fn build(
    inbox: &Document,
    todo: &Document,
    names: &SectionNames,
    today: NaiveDate,
) -> BTreeMap<NaiveDate, Vec<Item>> {
    let q = due_queue(
        entries(FileKind::Inbox, inbox).chain(entries(FileKind::Todo, todo)),
        today,
    );
    let mut days: BTreeMap<NaiveDate, Vec<Item>> = BTreeMap::new();
    for (e, overdue) in &q.overdue {
        let Some(date) = today.checked_sub_days(Days::new(overdue.unsigned_abs())) else {
            continue;
        };
        days.entry(date)
            .or_default()
            .push(queue::item(e, names, String::new(), true, false));
    }
    for (date, es) in &q.upcoming {
        days.entry(*date)
            .or_default()
            .extend(es.iter().map(|e| queue::item(e, names, String::new(), false, false)));
    }
    days
}

#[cfg(test)]
mod tests {
    use super::*;

    fn date(y: i32, m: u32, d: u32) -> NaiveDate {
        NaiveDate::from_ymd_opt(y, m, d).unwrap()
    }

    #[test]
    fn moving_a_month_from_the_end_of_a_month_lands_on_the_last_day_of_the_next() {
        let mut view = CalendarView {
            date: date(2027, 1, 31),
            ..CalendarView::default()
        };
        view.shift_months(1);
        assert_eq!(view.date, date(2027, 2, 28));
        view.shift_months(-1);
        assert_eq!(view.date, date(2027, 1, 28));
        view.shift_days(-28);
        assert_eq!(view.date, date(2026, 12, 31));
    }
}
