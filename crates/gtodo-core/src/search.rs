//! 検索の書き方と一致の規則。CLI の `gtodo search` と TUI の検索で共有する。
//!
//! - 空白 (全角を含む) で区切った条件のすべてに当たるタスクを出す (AND)。頭に `-` を付けた条件は、当たるものを除く。
//! - 本文の語は部分一致 (日本語には単語の区切りが無いため)。本文だけを見て、`created:` や
//!   `id:` などのタグは見ない (`2026` でほぼすべてが当たるため)。
//! - `+project`・`@context`・`wait:` はタグの値と比べる。確定した語は完全一致、打っている途中の
//!   最後の語 (TUI で、後ろに空白が無いもの) だけは前方一致 (打つたびに絞り込むため)。
//! - `due:` (期日)・`priority:` (優先度)・`in:` (場所) でも絞り込む。
//! - 本文の語のほかは、`,` で区切るとどれか 1 つに当たればよい (`@home,@phone`)。括弧や、項目をまたぐ OR は無い。
//! - 大文字小文字と全角半角は区別しない (NFKC と小文字にそろえてから比べる)。ひらがなと
//!   カタカナは区別する (同じとみなすと意図しないものまで当たるため)。

use std::cmp::Ordering;
use std::ops::Range;

use chrono::NaiveDate;
use unicode_normalization::UnicodeNormalization;
use unicode_normalization::char::{canonical_combining_class, decompose_compatible};

use crate::date;
use crate::sections::SectionKey;
use crate::store::FileKind;
use crate::task::{Status, Task};

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum SearchError {
    #[error("{0:?} has no name after it (write +project, @context or wait:who)")]
    EmptyTag(String),
    #[error("{0:?} mixes different kinds of conditions; , separates values of the same kind (@home,@phone)")]
    Mixed(String),
    #[error("cannot read the due date in {0:?} (write due:today, due:<=+7d, due:overdue, due:any or due:none)")]
    Due(String),
    #[error("cannot read the priority in {0:?} (write priority:A, priority:A,B or priority:none)")]
    Priority(String),
    #[error("unknown place in {0:?} (write in:inbox, in:todo, in:today, in:next, in:waiting, in:someday or in:done)")]
    Place(String),
}

/// 比べるための形 (NFKC と小文字) にして `out` に足す。まとまりごとに、`out` での開始位置と
/// 元の文字列での範囲を `segment` に渡す。
///
/// 元の文字列を「基底の文字と、それに続く結合する文字」のまとまりごとに正規化する。
/// 半角カナの濁点 (`ﾞ`) のように、正規化すると前の文字と合わさるものを分けないため。
/// まとまりごとに正規化しても、文字列全体を正規化したものとほぼ同じになる
/// (違うのは、結合文字を挟まずに合わさる、ハングルの字母などの並び)。
fn fold_into(s: &str, out: &mut String, mut segment: impl FnMut(usize, Range<usize>)) {
    let mut flush = |out: &mut String, range: Range<usize>| {
        segment(out.len(), range.clone());
        let part = &s[range];
        // 結合する文字の付かない ASCII は、正規化しても変わらない (数万件を読むので速くする)。
        if let [b] = part.as_bytes() {
            out.push(char::from(b.to_ascii_lowercase()));
        } else {
            out.extend(part.nfkc().flat_map(char::to_lowercase));
        }
    };
    let mut start = 0;
    for (i, c) in s.char_indices().skip(1) {
        if c.is_ascii() || !combines(c) {
            flush(out, start..i);
            start = i;
        }
    }
    if start < s.len() {
        flush(out, start..s.len());
    }
}

/// 比べるための形と、元の文字列への対応 (当たった場所を強調するときにだけ作る)。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct Folded {
    text: String,
    /// まとまりごとの (`text` での開始位置, 元の文字列での範囲)。
    spans: Vec<(usize, Range<usize>)>,
}

impl Folded {
    fn new(s: &str) -> Folded {
        let mut text = String::new();
        let mut spans = Vec::new();
        fold_into(s, &mut text, |at, range| spans.push((at, range)));
        Folded { text, spans }
    }

    /// `needle` (正規化したもの) が現れる元の文字列の範囲。重なる範囲はまとめる。
    fn find_all(&self, needle: &str) -> Vec<Range<usize>> {
        if needle.is_empty() {
            return Vec::new();
        }
        self.text
            .match_indices(needle)
            .map(|(at, m)| self.original(at)..self.original_end(at + m.len()))
            .collect()
    }

    /// `text` の位置 `at` を含むまとまりの、元の文字列での開始位置。
    fn original(&self, at: usize) -> usize {
        let i = self.spans.partition_point(|(start, _)| *start <= at).saturating_sub(1);
        self.spans.get(i).map_or(0, |(_, r)| r.start)
    }

    /// `text` の位置 `end` (排他) の直前の文字を含むまとまりの、元の文字列での終わり。
    fn original_end(&self, end: usize) -> usize {
        let i = self.spans.partition_point(|(start, _)| *start < end).saturating_sub(1);
        self.spans.get(i).map_or(0, |(_, r)| r.end)
    }
}

/// 前の文字と合わさる文字か (互換分解の先頭が結合文字)。
fn combines(c: char) -> bool {
    let mut first = None;
    decompose_compatible(c, |d| {
        first.get_or_insert(d);
    });
    first.is_some_and(|d| canonical_combining_class(d) != 0)
}

/// 正規化した文字列。
fn fold(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    fold_into(s, &mut out, |_, _| {});
    out
}

/// タグの条件。
#[derive(Debug, Clone, PartialEq, Eq)]
struct Term {
    /// 正規化した値 (`+`・`@`・`wait:` を除く)。
    value: String,
    /// 前方一致で比べるか (打っている途中の最後の語)。
    prefix: bool,
}

impl Term {
    /// `value` は正規化したもの。
    fn matches(&self, value: Option<&str>) -> bool {
        value.is_some_and(|v| {
            if self.prefix {
                v.starts_with(&self.value)
            } else {
                v == self.value
            }
        })
    }
}

/// 期日の条件。日付でない期日 (`due:someday` など) は [`Due::Any`] にだけ当たる。
#[derive(Debug, Clone, PartialEq, Eq)]
enum Due {
    Any,
    None,
    /// 期日を過ぎた未完了のタスク (Queue の期限切れと同じ)。
    Overdue(NaiveDate),
    /// 期日と日付を比べた結果が、どれかに当たる。
    Compare(&'static [Ordering], NaiveDate),
}

impl Due {
    /// `value` は `due:` を除いて正規化したもの。相対的な日付は `today` から決める。
    fn parse(value: &str, today: NaiveDate) -> Option<Due> {
        match value {
            "any" => return Some(Due::Any),
            "none" => return Some(Due::None),
            "overdue" => return Some(Due::Overdue(today)),
            _ => {}
        }
        let operators: [(&str, &'static [Ordering]); 5] = [
            ("<=", &[Ordering::Less, Ordering::Equal]),
            (">=", &[Ordering::Greater, Ordering::Equal]),
            ("<", &[Ordering::Less]),
            (">", &[Ordering::Greater]),
            ("", &[Ordering::Equal]),
        ];
        let (orderings, rest) = operators
            .into_iter()
            .find_map(|(op, orderings)| Some((orderings, value.strip_prefix(op)?)))?;
        // 実在しない日付 (`2026-02-30`) は、桁がそろっていても断る。
        let date = date::parse_due_date(rest, today)?;
        Some(Due::Compare(orderings, parse_ymd(&date)?))
    }

    fn matches(&self, task: &Indexed) -> bool {
        match (self, task.due) {
            (Due::Any, due) => due != TaskDue::None,
            (Due::None, due) => due == TaskDue::None,
            (Due::Overdue(today), TaskDue::Date(due)) => task.status == Status::Open && due < *today,
            (Due::Compare(orderings, date), TaskDue::Date(due)) => orderings.contains(&due.cmp(date)),
            _ => false,
        }
    }
}

fn parse_ymd(s: &str) -> Option<NaiveDate> {
    NaiveDate::parse_from_str(s, "%Y-%m-%d").ok()
}

/// 場所の条件。CLI の `gtodo list` と同じ名前で書く (セクション名の設定によらない)。
const PLACES: [&str; 7] = ["inbox", "todo", "today", "next", "waiting", "someday", "done"];

/// タスクのある場所。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Place {
    pub file: FileKind,
    /// todo.md の管理対象のセクションなら、そのキー。
    pub section: Option<SectionKey>,
}

impl Place {
    fn is(self, name: &str) -> bool {
        match name {
            "inbox" => self.file == FileKind::Inbox,
            "todo" => self.file == FileKind::Todo,
            "done" => self.file == FileKind::Done,
            _ => {
                let key = match name {
                    "today" => SectionKey::Today,
                    "next" => SectionKey::Next,
                    "waiting" => SectionKey::Waiting,
                    _ => SectionKey::Someday,
                };
                self.file == FileKind::Todo && self.section == Some(key)
            }
        }
    }
}

/// 条件の種類と値。値のどれか 1 つに当たればよい。
#[derive(Debug, Clone, PartialEq, Eq)]
enum Condition {
    /// 本文に含まれる語 (正規化したもの)。
    Word(String),
    Project(Vec<Term>),
    Context(Vec<Term>),
    Wait(Vec<Term>),
    Due(Vec<Due>),
    /// `None` は優先度の無いタスク。
    Priority(Vec<Option<char>>),
    /// [`PLACES`] の名前。
    Place(Vec<&'static str>),
}

impl Condition {
    fn matches(&self, task: &Indexed) -> bool {
        let tag = |terms: &[Term], value: &Option<String>| terms.iter().any(|t| t.matches(value.as_deref()));
        match self {
            Condition::Word(w) => task.content.contains(w.as_str()),
            Condition::Project(terms) => tag(terms, &task.project),
            Condition::Context(terms) => tag(terms, &task.context),
            Condition::Wait(terms) => tag(terms, &task.wait),
            Condition::Due(dues) => dues.iter().any(|d| d.matches(task)),
            Condition::Priority(list) => list.contains(&task.priority),
            Condition::Place(names) => names.iter().any(|n| task.place.is(n)),
        }
    }
}

/// 本文の語ではない条件の書き出し。
const PREFIXES: [&str; 6] = ["+", "@", "wait:", "due:", "priority:", "in:"];

/// 検索の条件。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Query {
    /// 当たらなければならない条件。
    required: Vec<Condition>,
    /// 当たってはならない条件 (頭に `-` を付けたもの)。
    excluded: Vec<Condition>,
    pub status: Option<Status>,
    /// 打っている途中の入力 (TUI) で、読めずに無視した条件の理由 (最初の 1 つ)。
    pub problem: Option<SearchError>,
}

impl Query {
    /// 書かれた検索語を読む。相対的な期日は `today` から決める。
    ///
    /// `live` は打っている途中の入力 (TUI) で、最後の語が空白で終わっていなければタグを前方一致にする。
    /// 読めない条件は無視して [`Query::problem`] に入れ (最後の語は、打ち終えるまで入れない)、
    /// 値の無いタグ (`+` だけ) はただ無視する。そうでなければ (CLI)、どちらもエラー。
    pub fn parse(input: &str, live: bool, today: NaiveDate) -> Result<Query, SearchError> {
        let mut query = Query::default();
        let open_end = live && !input.ends_with(char::is_whitespace);
        let tokens: Vec<&str> = input.split(char::is_whitespace).filter(|t| !t.is_empty()).collect();
        for (i, token) in tokens.iter().enumerate() {
            let typing = open_end && i + 1 == tokens.len();
            let folded = fold(token);
            // `-` だけなら本文の語。
            let (excluded, body) = match folded.strip_prefix('-').filter(|rest| !rest.is_empty()) {
                Some(rest) => (true, rest),
                None => (false, folded.as_str()),
            };
            // 除く条件は、打っている途中でも前方一致にしない (`-@o` で @office まで消え、打ち終えると戻る)。
            match read_condition(token, body, typing && !excluded, today) {
                Ok(condition) if excluded => query.excluded.push(condition),
                Ok(condition) => query.required.push(condition),
                Err(e) if !live => return Err(e),
                Err(SearchError::EmptyTag(_)) => {}
                Err(_) if typing => {}
                Err(e) => {
                    query.problem.get_or_insert(e);
                }
            }
        }
        Ok(query)
    }

    /// 状態だけを指定した検索 (CLI の `--open`・`--done` だけのとき)。
    pub fn with_status(mut self, status: Option<Status>) -> Query {
        self.status = status;
        self
    }

    /// `task` が当たれば、どこが当たったかを返す。
    pub fn matches(&self, task: &Indexed) -> Option<Hit> {
        if self.status.is_some_and(|s| s != task.status)
            || !self.required.iter().all(|c| c.matches(task))
            || self.excluded.iter().any(|c| c.matches(task))
        {
            return None;
        }
        let mut hit = Hit::default();
        for condition in &self.required {
            match condition {
                Condition::Project(_) => hit.project = true,
                Condition::Context(_) => hit.context = true,
                Condition::Wait(_) => hit.wait = true,
                _ => {}
            }
        }
        Some(hit)
    }

    /// 本文 `content` の中で、検索の語が当たった範囲 (重なる範囲はまとめる)。強調して見せるのに使う。
    ///
    /// 元の文字列への対応は大きいので、読み込んだときには作らず、画面に出す行についてだけ求める。
    pub fn highlight(&self, content: &str) -> Vec<Range<usize>> {
        let words: Vec<&str> = self
            .required
            .iter()
            .filter_map(|c| match c {
                Condition::Word(w) => Some(w.as_str()),
                _ => None,
            })
            .collect();
        if words.is_empty() {
            return Vec::new();
        }
        let folded = Folded::new(content);
        let mut ranges: Vec<Range<usize>> = words.iter().flat_map(|w| folded.find_all(w)).collect();
        ranges.sort_by_key(|r| (r.start, r.end));
        ranges.dedup_by(|b, a| {
            // 並べてあるので、後ろの方 (b) の始まりは前の方 (a) と同じか後。
            if b.start <= a.end {
                a.end = a.end.max(b.end);
                true
            } else {
                false
            }
        });
        ranges
    }
}

/// 1 つの条件を読む。`token` は書かれたまま (エラーに出す)、`body` は正規化して頭の `-` を除いたもの。
fn read_condition(token: &str, body: &str, typing: bool, today: NaiveDate) -> Result<Condition, SearchError> {
    let Some(prefix) = PREFIXES.into_iter().find(|p| body.starts_with(p)) else {
        return Ok(Condition::Word(body.to_string()));
    };
    // 2 つ目からの値は、書き出しを省いてもよい (`@home,@phone`・`@home,phone`)。
    let mut values = Vec::new();
    for part in body.split(',') {
        // 書き出しの後は、ほかの種類の書き出しに見えても値 (`wait:@bob`)。`due:today,+3d` の `+` も期日の値。
        let value = part.strip_prefix(prefix);
        let other = |p: &str| part.starts_with(p) && !(prefix == "due:" && p == "+");
        if value.is_none() && PREFIXES.into_iter().any(other) {
            return Err(SearchError::Mixed(token.to_string()));
        }
        values.push(value.unwrap_or(part));
    }
    let tags = || -> Result<Vec<Term>, SearchError> {
        let last = values.len() - 1;
        values
            .iter()
            .enumerate()
            .map(|(i, value)| {
                let prefix = typing && i == last;
                if value.is_empty() && !prefix {
                    return Err(SearchError::EmptyTag(token.to_string()));
                }
                Ok(Term {
                    value: value.to_string(),
                    prefix,
                })
            })
            .collect()
    };
    Ok(match prefix {
        "+" => Condition::Project(tags()?),
        "@" => Condition::Context(tags()?),
        "wait:" => Condition::Wait(tags()?),
        "due:" => Condition::Due(
            values
                .iter()
                .map(|v| Due::parse(v, today))
                .collect::<Option<_>>()
                .ok_or_else(|| SearchError::Due(token.to_string()))?,
        ),
        "priority:" => Condition::Priority(
            values
                .iter()
                .map(|v| match v.as_bytes() {
                    b"none" => Some(None),
                    [c] if c.is_ascii_lowercase() => Some(Some(char::from(c.to_ascii_uppercase()))),
                    _ => None,
                })
                .collect::<Option<_>>()
                .ok_or_else(|| SearchError::Priority(token.to_string()))?,
        ),
        _ => Condition::Place(
            values
                .iter()
                .map(|v| PLACES.into_iter().find(|p| p == v))
                .collect::<Option<_>>()
                .ok_or_else(|| SearchError::Place(token.to_string()))?,
        ),
    })
}

/// 検索のために正規化しておいたタスク。読み込んだときに 1 回だけ作る。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Indexed {
    /// 正規化した本文 (元の文字列への対応は持たない。[`Query::highlight`] を参照)。
    content: String,
    /// タグの値は正規化したものを持つ (`@` は除く)。
    project: Option<String>,
    context: Option<String>,
    wait: Option<String>,
    status: Status,
    priority: Option<char>,
    due: TaskDue,
    place: Place,
}

/// タスクの期日。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TaskDue {
    None,
    Date(NaiveDate),
    /// 日付として読めない期日 (Queue でも別に分ける)。
    Unreadable,
}

impl Indexed {
    pub fn new(task: &Task, place: Place) -> Indexed {
        let value = |v: &Option<String>| v.as_deref().filter(|v| !v.is_empty()).map(fold);
        Indexed {
            content: fold(&task.content),
            project: value(&task.project),
            context: value(&task.context).map(|c| c.trim_start_matches('@').to_string()),
            wait: value(&task.wait),
            status: task.status,
            priority: task.priority,
            due: match task.due.as_deref().filter(|d| !d.is_empty()) {
                None => TaskDue::None,
                Some(due) => parse_ymd(due).map_or(TaskDue::Unreadable, TaskDue::Date),
            },
            place,
        }
    }
}

/// 当たったタグ。強調して見せるのに使う (本文の範囲は [`Query::highlight`])。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Hit {
    pub project: bool,
    pub context: bool,
    pub wait: bool,
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 2026-02-03 (火)。
    fn today() -> NaiveDate {
        NaiveDate::from_ymd_opt(2026, 2, 3).unwrap()
    }

    const NEXT: Place = Place {
        file: FileKind::Todo,
        section: Some(SectionKey::Next),
    };

    fn task(line: &str) -> Indexed {
        Indexed::new(&Task::parse_at(line, today()).unwrap(), NEXT)
    }

    fn live(input: &str) -> Query {
        Query::parse(input, true, today()).unwrap()
    }

    fn cli(input: &str) -> Result<Query, SearchError> {
        Query::parse(input, false, today())
    }

    /// CLI の検索として `query` が `line` (Next のタスク) に当たるか。
    fn found(query: &str, line: &str) -> bool {
        cli(query).unwrap().matches(&task(line)).is_some()
    }

    fn hit(query: &str, line: &str) -> Option<Vec<String>> {
        let t = Task::parse(line).unwrap();
        let q = live(query);
        q.matches(&Indexed::new(&t, NEXT))?;
        Some(
            q.highlight(&t.content)
                .iter()
                .map(|r| t.content[r.clone()].to_string())
                .collect(),
        )
    }

    #[test]
    fn words_match_parts_of_the_content_ignoring_case_and_width() {
        assert_eq!(hit("議事", "- [ ] 会議の議事録を書く"), Some(vec!["議事".into()]));
        assert_eq!(hit("readme", "- [ ] README を直す"), Some(vec!["README".into()]));
        assert_eq!(hit("ＡＢＣ", "- [ ] abcの件"), Some(vec!["abc".into()]));
        assert_eq!(hit("abc", "- [ ] ＡＢＣの件"), Some(vec!["ＡＢＣ".into()]));
        // 半角カナと濁点は、全角の 1 文字として当たり、元の 2 文字を強調する。
        assert_eq!(hit("ガス", "- [ ] ｶﾞｽ代を払う"), Some(vec!["ｶﾞｽ".into()]));
        // ひらがなとカタカナは区別する。
        assert_eq!(hit("がす", "- [ ] ガス代を払う"), None);
    }

    #[test]
    fn all_words_must_match_and_full_width_spaces_separate_them() {
        assert!(hit("会議　資料", "- [ ] 会議の資料を作る").is_some());
        assert_eq!(hit("会議 予算", "- [ ] 会議の資料を作る"), None);
        assert_eq!(
            hit("資料 会議", "- [ ] 会議の資料を作る"),
            Some(vec!["会議".into(), "資料".into()])
        );
    }

    #[test]
    fn tags_and_dates_in_the_line_are_not_searched_as_words() {
        assert_eq!(
            hit("2026", "- [ ] 本文 due:2026-01-02 created:2026-01-01 id:abcdef"),
            None
        );
        assert_eq!(hit("work", "- [ ] 本文 +work"), None);
    }

    #[test]
    fn tags_match_exactly_unless_still_being_typed() {
        let line = "- [ ] 本文 +Work @office wait:田中さん";
        assert!(hit("+work ", line).is_some(), "case is ignored");
        assert_eq!(hit("+wo ", line), None, "a finished tag must match exactly");
        assert!(hit("+wo", line).is_some(), "the tag being typed matches as a prefix");
        assert!(hit("@off", line).is_some());
        assert!(hit("wait:田中", line).is_some());
        assert_eq!(hit("wait:田中 ", line), None);
        assert!(
            hit("＋ｗｏｒｋ ＠ｏｆｆｉｃｅ", line).is_some(),
            "full-width tags fold too"
        );
        assert_eq!(hit("+home", line), None);
        assert_eq!(hit("+work", "- [ ] タグなし"), None);
        // 打ち始めの `+` だけでも、プロジェクトのあるタスクに絞る。
        assert!(hit("+", line).is_some());
        assert_eq!(hit("+", "- [ ] タグなし"), None);
        assert!(
            hit("+ ", "- [ ] タグなし").is_some(),
            "a finished empty tag is ignored while typing"
        );
    }

    #[test]
    fn the_cli_reads_every_term_as_finished() {
        let q = cli("+wo").unwrap();
        assert!(q.matches(&task("- [ ] x +work")).is_none());
        assert!(cli("+work").unwrap().matches(&task("- [ ] x +work")).is_some());
        assert_eq!(cli("+"), Err(SearchError::EmptyTag("+".into())));
        assert_eq!(cli("wait:"), Err(SearchError::EmptyTag("wait:".into())));
    }

    #[test]
    fn an_empty_query_matches_everything_and_status_filters() {
        let open = task("- [ ] 未完了");
        let done = task("- [x] 完了");
        assert!(live("").matches(&open).is_some());
        let q = live("").with_status(Some(Status::Done));
        assert!(q.matches(&open).is_none());
        assert!(q.matches(&done).is_some());
    }

    #[test]
    fn hits_name_the_matched_tags() {
        let t = task("- [ ] 本文 +work @office wait:bob");
        let h = live("本 +work @office wait:b").matches(&t).unwrap();
        assert_eq!((h.project, h.context, h.wait), (true, true, true));
        let h = live("本").matches(&t).unwrap();
        assert_eq!((h.project, h.context, h.wait), (false, false, false));
    }

    #[test]
    fn overlapping_and_repeated_matches_are_merged() {
        assert_eq!(hit("ab abc", "- [ ] xabcx"), Some(vec!["abc".into()]));
        assert_eq!(hit("a", "- [ ] aXa"), Some(vec!["a".into(), "a".into()]));
    }

    #[test]
    fn folding_keeps_the_way_back_to_the_original() {
        assert_eq!(fold("ｱｲｳｴｵﾞ"), "アイウエオ\u{3099}");
        assert_eq!(fold("ABCé\u{301}"), "abcé\u{301}".nfkc().collect::<String>());
        let f = Folded::new("Ⅻ月");
        assert_eq!(f.text, "xii月");
        assert_eq!(f.find_all("ii"), vec![Range { start: 0, end: 3 }]);
    }

    #[test]
    fn commas_mean_any_of_the_same_kind() {
        for query in ["@home,@phone", "@home,phone", "＠home，@PHONE"] {
            assert!(found(query, "- [ ] x @phone"), "{query}");
            assert!(!found(query, "- [ ] x @office"), "{query}");
        }
        assert!(
            found("wait:@bob", "- [ ] x wait:@bob"),
            "the value may look like another kind"
        );
        assert!(found("wait:bob,alice", "- [ ] x wait:alice"));
        assert!(!found("+a +b", "- [ ] x +a"), "spaces still mean all of them");
        assert!(found("a,b", "- [ ] xa,bx"), "a comma in a word is a part of the word");
        assert_eq!(cli("@home,+work"), Err(SearchError::Mixed("@home,+work".into())));
        assert_eq!(cli("@home,"), Err(SearchError::EmptyTag("@home,".into())));
        // 打っている途中は、最後の値だけが前方一致。
        assert!(hit("@home,ph", "- [ ] x @phone").is_some());
        assert!(hit("@ho,phone", "- [ ] x @home").is_none());
    }

    #[test]
    fn a_leading_minus_excludes() {
        assert!(!found("-@office", "- [ ] x @office"));
        assert!(found("-@office", "- [ ] x @home"));
        assert!(found("-@office", "- [ ] x"));
        assert!(!found("資料 -下書き", "- [ ] 資料の下書き"));
        assert!(!found("-@home,phone", "- [ ] x @phone"));
        assert!(found("-", "- [ ] a-b"), "a minus alone is a word");
        // 除く語は強調しない。打っている途中のタグは前方一致にしない。
        assert_eq!(hit("資料 -予算", "- [ ] 資料"), Some(vec!["資料".into()]));
        assert!(hit("-@off", "- [ ] x @office").is_some());
        assert!(hit("-@", "- [ ] x @office").is_some());
    }

    #[test]
    fn due_dates_are_compared() {
        let due = |d: &str| format!("- [ ] x due:{d}");
        for (query, yes, no) in [
            ("due:today", "2026-02-03", "2026-02-04"),
            ("due:2026/2/10", "2026-02-10", "2026-02-09"),
            ("due:<=+7d", "2026-02-10", "2026-02-11"),
            ("due:<fri", "2026-02-05", "2026-02-06"),
            ("due:>today", "2026-02-04", "2026-02-03"),
            ("due:>=today", "2026-02-03", "2026-02-02"),
            ("due:overdue", "2026-02-02", "2026-02-03"),
            ("due:overdue,today", "2026-02-03", "2026-02-04"),
            ("due:+1d,+2d", "2026-02-05", "2026-02-06"),
        ] {
            assert!(found(query, &due(yes)), "{query} {yes}");
            assert!(!found(query, &due(no)), "{query} {no}");
            assert!(!found(query, "- [ ] x"), "{query} without a due date");
        }
        assert!(
            !found("due:overdue", "- [x] x due:2026-01-01"),
            "completed tasks are not overdue"
        );
        assert!(found("due:none", "- [ ] x"));
        assert!(!found("due:none", &due("2026-02-03")));
        // 読めない期日は、あるものとして扱うが、日付とは比べない。
        assert!(found("due:any", "- [ ] x due:maybe"));
        assert!(!found("due:none", "- [ ] x due:maybe"));
        assert!(!found("due:<=2099-01-01", "- [ ] x due:2026-02-30"));
        for bad in ["due:", "due:soon", "due:2026-02-30", "due:<=", "due:<=none"] {
            assert_eq!(cli(bad), Err(SearchError::Due(bad.into())), "{bad}");
        }
    }

    #[test]
    fn priorities_and_places_narrow() {
        assert!(found("priority:a", "- [ ] (A) x"));
        assert!(found("priority:B,A", "- [ ] (A) x"));
        assert!(!found("priority:A", "- [ ] x"));
        assert!(found("priority:none", "- [ ] x"));
        assert!(!found("-priority:none", "- [ ] x"));
        assert_eq!(cli("priority:AB"), Err(SearchError::Priority("priority:AB".into())));

        assert!(found("in:next", "- [ ] x"));
        assert!(found("in:todo", "- [ ] x"));
        assert!(found("in:today,next", "- [ ] x"));
        assert!(!found("in:inbox,done", "- [ ] x"));
        assert_eq!(cli("in:cancelled"), Err(SearchError::Place("in:cancelled".into())));
    }

    #[test]
    fn unreadable_conditions_are_ignored_and_reported_once_typed() {
        let typing = live("資料 due:<=to");
        assert_eq!(typing.problem, None);
        assert!(typing.matches(&task("- [ ] 資料")).is_some());
        let typed = live("due:soon in:x 資料");
        assert_eq!(typed.problem, Some(SearchError::Due("due:soon".into())));
        assert!(typed.matches(&task("- [ ] 資料")).is_some());
        assert_eq!(live("+ ").problem, None);
    }
}
