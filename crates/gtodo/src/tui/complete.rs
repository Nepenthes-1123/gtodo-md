//! 入力欄の補完。
//!
//! 打った文字で始まる候補を並べ、そのうち 1 つの残りを入力の後ろに薄く出す (ここでは「提案」と呼ぶ)。
//! `Tab` で提案を入れ、`Ctrl-n`/`Ctrl-p` で提案する候補を替える。提案が無いとき (欄が空・一致する候補が
//! 無い・打った文字がすでに候補と同じ) は何もしないので、フォームでは `Tab` を次の項目へ移るのに使える。
//!
//! 打った文字がすでに候補と同じなら、それより長い候補 (`work` に対する `workshop`) があっても提案しない
//! (`Tab` で入れた直後にもう一度 `Tab` を押すと、さらに長い候補へ進んでしまわないように)。
//! 長い方は `Ctrl-n` で選べる。

use ratatui::crossterm::event::KeyCode;

use super::input::{Edit, LineInput};
use super::keymap::Key;

/// 入力欄に出す候補の一覧 (使われているタグなどから作る)。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Candidates {
    pub projects: Vec<String>,
    pub contexts: Vec<String>,
    /// 待ち先 (`wait:` の値)。
    pub waits: Vec<String>,
}

impl Candidates {
    pub fn project(&self) -> Completion {
        Completion::new(self.projects.clone(), Some('+'))
    }

    pub fn context(&self) -> Completion {
        Completion::new(self.contexts.clone(), Some('@'))
    }

    pub fn wait(&self) -> Completion {
        Completion::new(self.waits.clone(), None)
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Completion {
    candidates: Vec<String>,
    /// 値の前に書いてよい記号 (`+`・`@`)。候補と比べる前に外す。
    sigil: Option<char>,
    /// `Ctrl-n`/`Ctrl-p` で選んだ候補 ([`Completion::completable`] の中の位置)。打つと選び直しになる。
    chosen: Option<usize>,
}

impl Completion {
    pub fn new(candidates: Vec<String>, sigil: Option<char>) -> Completion {
        Completion {
            candidates,
            sigil,
            chosen: None,
        }
    }

    /// 打った文字のうち候補と比べる部分 (前の空白と記号を除く) と、その始まりの位置。
    fn typed<'a>(&self, text: &'a str) -> (usize, &'a str) {
        let start = text.len() - text.trim_start().len();
        let rest = &text[start..];
        match self.sigil.and_then(|s| rest.strip_prefix(s)) {
            Some(core) => (text.len() - core.len(), core),
            None => (start, rest),
        }
    }

    /// 打った文字で始まる候補 (大文字小文字は区別しない)。打った文字と同じものも含む。
    pub fn matches(&self, text: &str) -> Vec<&str> {
        let typed = self.typed(text).1.trim_end().to_lowercase();
        self.candidates
            .iter()
            .map(String::as_str)
            .filter(|c| c.to_lowercase().starts_with(&typed))
            .collect()
    }

    /// 候補の前に付けて見せる記号 (`+`・`@`。待ち先には無い)。
    pub fn sigil(&self) -> Option<char> {
        self.sigil
    }

    /// 並べて見せる候補 ([`Completion::matches`]) と、そのうち `Tab` で入るもの (提案) の位置。
    pub fn listing(&self, input: &LineInput) -> (Vec<&str>, Option<usize>) {
        let matches = self.matches(input.text());
        let chosen = self
            .suggestion(input)
            .and_then(|s| matches.iter().position(|m| *m == s));
        (matches, chosen)
    }

    /// 入れられる候補 (一致する候補のうち、打った文字より長いもの)。打っている途中でなければ空。
    fn completable(&self, input: &LineInput) -> Vec<&str> {
        let text = input.text();
        let typed = self.typed(text).1;
        // カーソルが途中にあるときや、打ち終えて空白を入れたときは提案しない。
        if !input.cursor_at_end() || typed.ends_with(char::is_whitespace) {
            return Vec::new();
        }
        let typed = typed.to_lowercase();
        self.matches(text)
            .into_iter()
            .filter(|c| c.to_lowercase() != typed)
            .collect()
    }

    /// 選んでいなければ提案する候補の位置 (打った文字が空か、すでに候補と同じなら無し)。
    fn default_index(&self, input: &LineInput) -> Option<usize> {
        let text = input.text();
        let typed = self.typed(text).1.to_lowercase();
        let exact = self.matches(text).iter().any(|c| c.to_lowercase() == typed);
        (!typed.is_empty() && !exact).then_some(0)
    }

    /// `Tab` で入る候補。
    pub fn suggestion(&self, input: &LineInput) -> Option<&str> {
        let completable = self.completable(input);
        let index = self.chosen.or_else(|| self.default_index(input))?;
        completable.get(index).copied()
    }

    /// 入力の後ろに薄く出す、提案の残り。
    pub fn ghost(&self, input: &LineInput) -> Option<String> {
        let suggestion = self.suggestion(input)?;
        let typed = self.typed(input.text()).1.chars().count();
        Some(suggestion.chars().skip(typed).collect())
    }

    /// 提案する候補を次 (`delta` が正) か前へ替える。
    pub fn cycle(&mut self, input: &LineInput, delta: isize) {
        let len = self.completable(input).len() as isize;
        if len == 0 {
            return;
        }
        let next = match self.chosen.or_else(|| self.default_index(input)) {
            Some(i) => (i as isize + delta).rem_euclid(len),
            None if delta > 0 => 0,
            None => len - 1,
        };
        self.chosen = Some(next as usize);
    }

    /// 提案を入れる (打った記号は残す)。入れたら `true`。
    pub fn accept(&mut self, input: &mut LineInput) -> bool {
        let Some(suggestion) = self.suggestion(input) else {
            return false;
        };
        let start = self.typed(input.text()).0;
        let text = format!("{}{suggestion}", &input.text()[..start]);
        *input = LineInput::new(&text);
        self.chosen = None;
        true
    }

    /// 入力が変わったときに呼ぶ (選んでいた候補を忘れる)。
    pub fn reset(&mut self) {
        self.chosen = None;
    }

    /// 1 つだけの入力欄のキー。`Tab` で提案を入れ、`Ctrl-n`/`Ctrl-p` で替え、他のキーは入力欄へ渡す。
    pub fn handle(&mut self, input: &mut LineInput, key: Key) -> Edit {
        match (key.code, key.ctrl) {
            (KeyCode::Tab, false) => {
                self.accept(input);
            }
            (KeyCode::Char('n'), true) => self.cycle(input, 1),
            (KeyCode::Char('p'), true) => self.cycle(input, -1),
            _ => {
                self.reset();
                return input.handle(key);
            }
        }
        Edit::Continue
    }

    /// 貼り付けた文字列を入れる。
    pub fn paste(&mut self, input: &mut LineInput, text: &str) {
        self.reset();
        input.paste(text);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn projects() -> Completion {
        Completion::new(vec!["work".into(), "workshop".into(), "writing".into()], Some('+'))
    }

    fn typed(c: &mut Completion, text: &str) -> LineInput {
        let mut input = LineInput::default();
        for ch in text.chars() {
            c.handle(&mut input, Key::char(ch));
        }
        input
    }

    #[test]
    fn the_first_longer_match_is_suggested_and_tab_inserts_it() {
        let mut c = projects();
        let mut input = typed(&mut c, "wr");
        assert_eq!(c.matches(input.text()), ["writing"]);
        assert_eq!(c.ghost(&input).as_deref(), Some("iting"));
        c.handle(&mut input, Key::plain(KeyCode::Tab));
        assert_eq!(input.text(), "writing");
        assert!(input.cursor_at_end());
        // 入れた後は提案しない (もう一度 Tab を押しても変わらない)。
        assert_eq!(c.ghost(&input), None);
        assert!(!c.accept(&mut input));
    }

    #[test]
    fn nothing_is_suggested_for_an_empty_input_until_a_candidate_is_chosen() {
        let mut c = projects();
        let mut input = LineInput::default();
        assert_eq!(c.matches(""), ["work", "workshop", "writing"]);
        assert_eq!(c.suggestion(&input), None);
        c.handle(&mut input, Key::ctrl('p'));
        assert_eq!(c.suggestion(&input), Some("writing"));
        assert_eq!(c.ghost(&input).as_deref(), Some("writing"));
        c.handle(&mut input, Key::plain(KeyCode::Tab));
        assert_eq!(input.text(), "writing");
    }

    #[test]
    fn ctrl_n_and_ctrl_p_change_the_suggestion_without_changing_the_input() {
        let mut c = projects();
        let mut input = typed(&mut c, "w");
        assert_eq!(c.suggestion(&input), Some("work"));
        c.handle(&mut input, Key::ctrl('n'));
        assert_eq!(c.suggestion(&input), Some("workshop"));
        c.handle(&mut input, Key::ctrl('n'));
        c.handle(&mut input, Key::ctrl('n'));
        assert_eq!(c.suggestion(&input), Some("work"), "wraps around");
        c.handle(&mut input, Key::ctrl('p'));
        assert_eq!(c.suggestion(&input), Some("writing"));
        assert_eq!(input.text(), "w");
        // 打つと選び直しになる。
        c.handle(&mut input, Key::char('o'));
        assert_eq!(c.suggestion(&input), Some("work"));
    }

    #[test]
    fn an_exact_match_is_not_extended_unless_a_longer_one_is_chosen() {
        let mut c = projects();
        let mut input = typed(&mut c, "WORK");
        assert_eq!(c.matches(input.text()), ["work", "workshop"]);
        assert_eq!(c.suggestion(&input), None);
        c.handle(&mut input, Key::ctrl('n'));
        assert_eq!(c.ghost(&input).as_deref(), Some("shop"));
        c.handle(&mut input, Key::plain(KeyCode::Tab));
        assert_eq!(input.text(), "workshop");
    }

    #[test]
    fn the_sigil_and_leading_spaces_are_kept_and_case_is_ignored() {
        let mut c = projects();
        let mut input = typed(&mut c, " +WR");
        assert_eq!(c.ghost(&input).as_deref(), Some("iting"));
        c.handle(&mut input, Key::plain(KeyCode::Tab));
        assert_eq!(input.text(), " +writing");
        // 記号の無い候補 (待ち先) では + も打った文字のうち。
        let mut waits = Completion::new(vec!["+x".into(), "bob".into()], None);
        let input = typed(&mut waits, "+");
        assert_eq!(waits.suggestion(&input), Some("+x"));
    }

    #[test]
    fn nothing_is_suggested_after_a_space_or_with_the_cursor_inside() {
        let mut c = projects();
        let mut input = typed(&mut c, "wr ");
        assert_eq!(c.suggestion(&input), None);
        c.handle(&mut input, Key::plain(KeyCode::Backspace));
        assert_eq!(c.suggestion(&input), Some("writing"));
        c.handle(&mut input, Key::plain(KeyCode::Left));
        assert_eq!(c.suggestion(&input), None);
        c.handle(&mut input, Key::plain(KeyCode::Tab));
        assert_eq!(input.text(), "wr");
    }

    #[test]
    fn multibyte_candidates_are_completed_by_characters() {
        let mut c = Completion::new(vec!["田中さん".into()], None);
        let mut input = typed(&mut c, "田");
        assert_eq!(c.ghost(&input).as_deref(), Some("中さん"));
        c.handle(&mut input, Key::plain(KeyCode::Tab));
        assert_eq!(input.text(), "田中さん");
    }
}
