//! 画面の描画。
//!
//! 色は飾りに留め、意味は記号・太字・下線でも分かるようにする (`NO_COLOR` や色の少ない端末のため)。

use chrono::{Datelike, NaiveDate};
use gtodo_core::ops::Destination;
use gtodo_core::project;
use gtodo_core::search::Hit;
use gtodo_core::sections::SectionKey;
use gtodo_core::store::FileKind;
use gtodo_core::task::{Status, Task};
use gtodo_core::template::{self, Recurrence};
use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::calendar::{DateStyler, Monthly};
use ratatui::widgets::{Block, Borders, Clear, Paragraph};
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

use super::app::{App, Areas, Level, Mode, NewKind, Row, Screen, TABS, Tab};
use super::calendar::CalendarView;
use super::complete::Completion;
use super::form::{DESTINATIONS, Field, Form, preview_line};
use super::input::LineInput;
use super::kanban;
use super::keymap::{Action, Key, sequence_label};
use super::markdown::{self, Inline, Urls};
use super::queue::{self, Heading};
use super::search::{self, StatusFilter};
use crate::render::{context_tag, project_tag};

/// 選んでいる行の左端の印。
pub const GUTTER: &str = "▌";
/// メッセージ欄の最大の行数。
const MAX_MESSAGE_LINES: usize = 6;
/// 本文を切り詰めるときも残す幅。これより狭いときはタグの方を切る。
const MIN_CONTENT_WIDTH: usize = 10;
/// Queue で本文を切り詰めるときも残す幅 (右端の場所を優先する)。
const MIN_QUEUE_CONTENT_WIDTH: usize = 4;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Theme {
    pub color: bool,
}

impl Theme {
    /// `NO_COLOR` が空でない値で設定されていれば色を使わない (<https://no-color.org>)。
    pub fn from_env() -> Theme {
        Theme {
            color: std::env::var_os("NO_COLOR").is_none_or(|v| v.is_empty()),
        }
    }

    fn fg(&self, color: Color) -> Style {
        if self.color {
            Style::new().fg(color)
        } else {
            Style::new()
        }
    }

    fn accent(&self) -> Style {
        self.fg(Color::Cyan)
    }

    fn dim(&self) -> Style {
        Style::new().add_modifier(Modifier::DIM)
    }

    fn key(&self) -> Style {
        self.accent().add_modifier(Modifier::BOLD)
    }
}

pub fn draw(frame: &mut Frame, app: &mut App, theme: Theme) {
    let area = frame.area();
    app.areas = Areas::default();
    let messages = message_lines(app, theme, area.width as usize);
    let footer = footer_lines(app, theme, area.width as usize);
    let detail = detail_lines(app, theme, area);
    // 詳細欄は上に区切りの線を引く。
    let detail_height = if detail.is_empty() { 0 } else { detail.len() as u16 + 1 };
    let [tabs_area, list_area, detail_area, message_area, footer_area] = Layout::vertical([
        Constraint::Length(1),
        Constraint::Min(1),
        Constraint::Length(detail_height),
        Constraint::Length(messages.len() as u16),
        Constraint::Length(footer.len() as u16),
    ])
    .areas(area);
    if !detail.is_empty() {
        frame.render_widget(
            Paragraph::new(detail).block(Block::new().borders(Borders::TOP).border_style(theme.dim())),
            detail_area,
        );
    }

    match app.screen {
        Screen::List => {
            let (line, tabs) = tab_line(app, theme, tabs_area);
            frame.render_widget(Paragraph::new(line), tabs_area);
            app.areas.tabs = tabs;
            draw_list(frame, app, theme, list_area);
        }
        Screen::Queue => {
            let title = if app.queue.wait { "Queue (Wait)" } else { "Queue (Due) " };
            frame.render_widget(
                Paragraph::new(Span::styled(
                    format!(" {title} {}", app.today()),
                    theme.accent().add_modifier(Modifier::BOLD),
                )),
                tabs_area,
            );
            draw_queue(frame, app, theme, list_area);
        }
        Screen::Kanban => draw_kanban(frame, app, theme, tabs_area, list_area),
        Screen::Calendar => draw_calendar(frame, app, theme, tabs_area, list_area),
        Screen::Templates => {
            let title = if app.templates.archived {
                "Templates (archived)"
            } else {
                "Templates"
            };
            frame.render_widget(
                Paragraph::new(Span::styled(
                    format!(" {title} {}", app.templates.rows.len()),
                    theme.accent().add_modifier(Modifier::BOLD),
                )),
                tabs_area,
            );
            draw_templates(frame, app, theme, list_area);
        }
        Screen::Projects => {
            let title = if app.projects.archived {
                "Projects (archived)"
            } else {
                "Projects"
            };
            frame.render_widget(
                Paragraph::new(Span::styled(
                    format!(" {title} {}", app.projects.rows.len()),
                    theme.accent().add_modifier(Modifier::BOLD),
                )),
                tabs_area,
            );
            draw_projects(frame, app, theme, list_area);
        }
        Screen::Search => {
            let (cursor, input) = draw_search_bar(frame, app, theme, tabs_area);
            app.areas.search_input = Some(input);
            if app.search.typing && app.mode == Mode::Normal {
                frame.set_cursor_position(cursor);
            }
            draw_search(frame, app, theme, list_area);
        }
    }
    frame.render_widget(Paragraph::new(messages), message_area);
    frame.render_widget(Paragraph::new(footer), footer_area);

    if let Some((prompt, input)) = input_prompt(&app.mode) {
        let x = footer_area.x + (prompt.width() + input.cursor_width()) as u16;
        let y = footer_area.y + footer_area.height.saturating_sub(1);
        frame.set_cursor_position((x.min(area.right().saturating_sub(1)), y));
    }
    if let Mode::Form(form) = &app.mode {
        let form_area = Rect {
            height: area.height.saturating_sub(footer_area.height),
            ..area
        };
        draw_form(frame, form, app, theme, form_area);
    }
    if let Mode::ChooseLink { links, cursor } = &app.mode {
        draw_choice(frame, "リンクを開く", links, *cursor, theme, area);
    }
    if let Mode::ChooseFilter { filters, cursor } = &app.mode {
        let items: Vec<String> = filters.iter().map(|f| format!("{}  {}", f.name, f.query)).collect();
        draw_choice(frame, "保存した条件で検索", &items, *cursor, theme, area);
    }
    if app.mode == Mode::Help {
        // フッターは隠さない (スクロールの案内を出すため)。
        let help_area = Rect {
            height: area.height.saturating_sub(footer_area.height),
            ..area
        };
        draw_help(frame, app, theme, help_area);
    }
}

/// タブの行と、タブごとの場所 (クリックで選ぶため)。
fn tab_line(app: &App, theme: Theme, area: Rect) -> (Line<'static>, Vec<(Rect, usize)>) {
    let mut spans = Vec::new();
    let mut places = Vec::new();
    let mut x = area.x;
    for (i, tab) in TABS.iter().enumerate() {
        if i > 0 {
            spans.push(Span::styled("│", theme.dim()));
            x = x.saturating_add(1);
        }
        let text = format!(" {} {} {} ", i + 1, tab.label(&app.ws.names), app.tabs[i].rows.len());
        let width = text.width() as u16;
        places.push((
            Rect {
                x,
                y: area.y,
                width,
                height: 1,
            },
            i,
        ));
        x = x.saturating_add(width);
        let style = if i == app.current {
            theme.accent().add_modifier(Modifier::BOLD | Modifier::UNDERLINED)
        } else {
            Style::new()
        };
        spans.push(Span::styled(text, style));
    }
    (Line::from(spans), places)
}

fn draw_list(frame: &mut Frame, app: &mut App, theme: Theme, area: Rect) {
    let block = Block::new().borders(Borders::TOP).border_style(theme.dim());
    let inner = block.inner(area);
    frame.render_widget(block, area);

    let height = inner.height as usize;
    app.page_height = height;
    app.areas.rows = Some(inner);
    let tab = app.tab();
    let today = app.today();
    let view = app.view_mut();
    if view.rows.is_empty() {
        frame.render_widget(Paragraph::new(Span::styled("  タスクはありません", theme.dim())), inner);
        return;
    }
    view.offset = scroll_into_view(view.offset, view.cursor, view.cursor, view.rows.len(), height);

    let lines: Vec<Line> = view
        .rows
        .iter()
        .enumerate()
        .skip(view.offset)
        .take(height)
        .map(|(i, row)| row_line(row, i == view.cursor, tab, today, inner.width as usize, theme))
        .collect();
    frame.render_widget(Paragraph::new(lines), inner);
}

/// 選んでいる行 (`top..=bottom`) が見えるよう、表示を始める行を決める。全部は入らなければ `bottom`
/// (Queue では選んだタスク。`top` はその見出し) を優先する。
/// 最後の行より後ろが空かないよう、行数から高さを引いた位置より先へは進めない。
fn scroll_into_view(offset: usize, top: usize, bottom: usize, len: usize, height: usize) -> usize {
    let offset = if top < offset {
        top.max((bottom + 1).saturating_sub(height.max(1)))
    } else if height > 0 && bottom >= offset + height {
        bottom + 1 - height
    } else {
        offset
    };
    offset.min(len.saturating_sub(height.max(1)))
}

/// 一覧の 1 行。本文が入りきらなければ、タグ・期日を残して本文を `…` で切る。
pub fn row_line(row: &Row, selected: bool, tab: Tab, today: NaiveDate, width: usize, theme: Theme) -> Line<'static> {
    let task = &row.task;
    let done = task.status == Status::Done;
    let base = if done { theme.dim() } else { Style::new() };

    let mut head = vec![
        if selected {
            Span::styled(GUTTER, theme.accent())
        } else {
            Span::raw(" ")
        },
        Span::raw(" "),
        Span::styled(if done { "[x] " } else { "[ ] " }, base),
    ];
    if let Some(p) = task.priority {
        head.push(Span::styled(format!("({p}) "), base.add_modifier(Modifier::BOLD)));
    }
    let tail = tail_spans(task, tab, today, base, theme);

    let content_style = if selected {
        base.add_modifier(Modifier::BOLD)
    } else {
        base
    };
    let content = Content {
        text: &task.content,
        ranges: &[],
        style: content_style,
        mark: content_style,
        min_width: MIN_CONTENT_WIDTH,
        theme,
    };
    layout_row(head, content, tail, None, width)
}

/// 行の本文 (幅に合わせて切り詰める部分)。
struct Content<'a> {
    text: &'a str,
    /// 強調する範囲 (検索で当たった部分)。
    ranges: &'a [std::ops::Range<usize>],
    style: Style,
    mark: Style,
    /// 狭くても残す幅。
    min_width: usize,
    theme: Theme,
}

/// 一覧・Queue・検索の行を組み立てる。本文が入りきらなければ `…` で切り、タグなどは残す。
/// `place` があれば右端にそろえて出す (本文との間は 2 文字以上空ける)。
fn layout_row(
    head: Vec<Span<'static>>,
    content: Content,
    tail: Vec<Span<'static>>,
    place: Option<Span<'static>>,
    width: usize,
) -> Line<'static> {
    let place_room = place.as_ref().map_or(0, |p| p.width() + 2);
    let fixed: usize = head.iter().chain(&tail).map(Span::width).sum::<usize>() + place_room;
    let room = width.saturating_sub(fixed).max(content.min_width);
    let pieces = content_pieces(
        content.text,
        content.ranges,
        content.style,
        content.mark,
        content.theme,
        Urls::Short,
    );
    let (body, body_width) = fit(pieces, room, content.style);
    let mut spans = head;
    spans.extend(body);
    spans.extend(tail);
    if let Some(place) = place {
        let used = fixed - place_room + body_width + place.width();
        spans.push(Span::raw(" ".repeat(width.saturating_sub(used).max(2))));
        spans.push(place);
    }
    Line::from(spans)
}

/// 本文の後ろに出すタグと日付。
fn tail_spans(task: &Task, tab: Tab, today: NaiveDate, base: Style, theme: Theme) -> Vec<Span<'static>> {
    let mut spans = Vec::new();
    let value = |v: &Option<String>| v.as_deref().filter(|v| !v.is_empty()).map(str::to_string);
    let tags = Tags::of(task, today, base, theme);
    for tag in [tags.project, tags.context].into_iter().flatten() {
        spans.push(Span::raw(" "));
        spans.push(tag);
    }
    match tab {
        Tab::Done => {
            if let Some(d) = value(&task.completed_at) {
                spans.push(Span::styled(format!("  {d}"), theme.dim()));
            }
        }
        Tab::Cancelled => {
            if let Some(d) = value(&task.cancelled) {
                spans.push(Span::styled(format!("  {d}"), theme.dim()));
            }
        }
        _ => {
            for tag in [tags.due, tags.wait].into_iter().flatten() {
                spans.push(Span::raw("  "));
                spans.push(tag);
            }
        }
    }
    spans
}

/// タスクのタグの表示 (一覧の行とカンバンのカードで共有する。並べる順は呼び出し元が決める)。
struct Tags {
    project: Option<Span<'static>>,
    context: Option<Span<'static>>,
    /// 期日と残りの日数 (期限切れ・今日は強調する。完了したタスクでは強調しない)。
    due: Option<Span<'static>>,
    wait: Option<Span<'static>>,
}

impl Tags {
    fn of(task: &Task, today: NaiveDate, base: Style, theme: Theme) -> Tags {
        fn value(v: &Option<String>) -> Option<&str> {
            v.as_deref().filter(|v| !v.is_empty())
        }
        let due = value(&task.due).map(|due| {
            let (text, urgency) = due_label(due, today);
            let style = match (task.status, urgency) {
                (Status::Done, _) => base,
                (_, Urgency::Overdue) => theme.fg(Color::Red).add_modifier(Modifier::BOLD),
                (_, Urgency::Today) => theme.fg(Color::Yellow).add_modifier(Modifier::BOLD),
                (_, Urgency::Later) => base,
            };
            Span::styled(text, style)
        });
        Tags {
            project: project_tag(task).map(|p| Span::styled(p, base.patch(theme.fg(Color::Magenta)))),
            context: context_tag(task).map(|c| Span::styled(c, base.patch(theme.fg(Color::Green)))),
            due,
            wait: value(&task.wait).map(|w| Span::styled(format!("wait:{w}"), base.patch(theme.fg(Color::Blue)))),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Urgency {
    Overdue,
    Today,
    Later,
}

/// 期日の表示 (Neovim 版のカンバンと同じ文言)。日付として読めなければそのまま出す。
pub fn due_label(due: &str, today: NaiveDate) -> (String, Urgency) {
    let Ok(date) = NaiveDate::parse_from_str(due, "%Y-%m-%d") else {
        return (format!("due:{due}"), Urgency::Later);
    };
    let days = (date - today).num_days();
    match days {
        d if d < 0 => (format!("due:{due} ({}日超過)", -d), Urgency::Overdue),
        0 => (format!("due:{due} (今日)"), Urgency::Today),
        1 => (format!("due:{due} (明日)"), Urgency::Later),
        d => (format!("due:{due} ({d}日後)"), Urgency::Later),
    }
}

/// 表示幅 `width` に収まるよう切り詰める (超えた分は `…`)。
pub fn truncate(text: &str, width: usize) -> String {
    let (spans, _) = fit(vec![(text.to_string(), Style::new())], width, Style::new());
    spans.iter().map(|s| s.content.as_ref()).collect()
}

fn message_lines(app: &App, theme: Theme, width: usize) -> Vec<Line<'static>> {
    let mut lines = Vec::new();
    for m in &app.messages {
        let (prefix, style) = match m.level {
            Level::Info => ("", Style::new()),
            Level::Warning => ("warning: ", theme.fg(Color::Yellow)),
            Level::Error => ("error: ", theme.fg(Color::Red).add_modifier(Modifier::BOLD)),
        };
        for (i, text) in m.text.lines().enumerate() {
            let text = if i == 0 {
                format!("{prefix}{text}")
            } else {
                text.to_string()
            };
            lines.push(Line::styled(truncate(&text, width), style));
        }
    }
    if lines.len() > MAX_MESSAGE_LINES {
        let rest = lines.len() - (MAX_MESSAGE_LINES - 1);
        lines.truncate(MAX_MESSAGE_LINES - 1);
        lines.push(Line::styled(format!("… (+{rest})"), theme.dim()));
    }
    lines
}

/// Neovim 版の入力欄と同じ問いかけ。
const WAIT_PROMPT: &str = "Waiting for (empty to skip/remove): ";

/// Neovim 版の分割と同じ問いかけ。
const SPLIT_PROMPT: &str = "Project tag (empty for plain split): ";

/// 最下段の入力欄の問いかけと入力 (入力欄にいるときだけ)。
fn input_prompt(mode: &Mode) -> Option<(String, &LineInput)> {
    match mode {
        Mode::WaitInput { input, .. } => Some((WAIT_PROMPT.to_string(), input)),
        Mode::SplitProject { input, .. } => Some((SPLIT_PROMPT.to_string(), input)),
        Mode::NewName {
            kind: NewKind::Project,
            input,
        } => Some(("New project name: ".to_string(), input)),
        Mode::NewName {
            kind: NewKind::Template,
            input,
        } => Some(("New template name: ".to_string(), input)),
        Mode::NewName {
            kind: NewKind::Filter,
            input,
        } => Some(("Filter name: ".to_string(), input)),
        // Neovim 版のテンプレートの挿入と同じ問いかけ。
        Mode::InsertTemplate(insert) => Some((
            match insert.asking() {
                Some(name) => format!("Value for {{{{{name}}}}} (blank to omit): "),
                None => "Base Date (today, +3d, 2026-08-20, ...): ".to_string(),
            },
            &insert.input,
        )),
        _ => None,
    }
}

/// 最下段の入力欄の補完 (補完する入力欄のときだけ)。
fn input_completion(mode: &Mode) -> Option<&Completion> {
    match mode {
        Mode::WaitInput { completion, .. } | Mode::SplitProject { completion, .. } => Some(completion),
        Mode::InsertTemplate(insert) => Some(&insert.completion),
        _ => None,
    }
}

/// 補完する最下段の入力欄: 説明の行・候補の行 (一致する候補があるときだけ)・問いかけと入力の行。
/// 入力の後ろには、補完の提案の残りを薄く出す。
fn completing_prompt(note: String, app: &App, theme: Theme, width: usize) -> Vec<Line<'static>> {
    let mut lines = vec![Line::styled(note, theme.dim())];
    let Some((prompt, input)) = input_prompt(&app.mode) else {
        return lines;
    };
    let completion = input_completion(&app.mode);
    if let Some(completion) = completion {
        let (candidates, chosen) = completion.listing(input);
        if !candidates.is_empty() {
            let mut lead = hint_line(
                &[
                    ("Tab".to_string(), "補完".to_string()),
                    ("Ctrl-n/p".to_string(), "選ぶ".to_string()),
                ],
                theme,
            )
            .spans;
            lead.push(Span::styled("   候補 ", theme.dim()));
            lines.push(candidate_line(
                lead,
                &candidates,
                chosen,
                completion.sigil(),
                theme,
                width,
            ));
        }
    }
    let mut spans = vec![Span::styled(prompt, theme.key()), Span::raw(input.text().to_string())];
    if let Some(ghost) = completion.and_then(|c| c.ghost(input)) {
        spans.push(Span::styled(ghost, theme.dim()));
    }
    lines.push(Line::from(spans));
    lines
}

/// 補完の候補を `lead` の後ろに並べた行。`Tab` で入る候補 (`chosen`) は反転し、入りきらない分は `…` にする。
fn candidate_line(
    lead: Vec<Span<'static>>,
    candidates: &[&str],
    chosen: Option<usize>,
    sigil: Option<char>,
    theme: Theme,
    width: usize,
) -> Line<'static> {
    let mut used: usize = lead.iter().map(Span::width).sum();
    let mut spans = lead;
    let sigil = sigil.map(String::from).unwrap_or_default();
    for (i, c) in candidates.iter().enumerate() {
        let text = format!(" {sigil}{c} ");
        if used + text.width() > width {
            spans.push(Span::styled("…", theme.dim()));
            break;
        }
        used += text.width();
        spans.push(if chosen == Some(i) {
            Span::styled(text, theme.key().add_modifier(Modifier::REVERSED))
        } else {
            Span::raw(text)
        });
    }
    Line::from(spans)
}

fn footer_lines(app: &App, theme: Theme, width: usize) -> Vec<Line<'static>> {
    match &app.mode {
        Mode::WaitInput { row, .. } => completing_prompt(
            format!("→ {}: {}", app.ws.names.name(SectionKey::Waiting), row.task.content),
            app,
            theme,
            width,
        ),
        Mode::ConfirmCancel { content, .. } => vec![
            Line::styled(format!("→ cancelled.md: {content}"), theme.dim()),
            Line::from(Span::styled("Cancel this task? [y/N]", theme.key())),
        ],
        Mode::NewName { kind, input } => {
            let note = match kind {
                NewKind::Project => format!("→ {}/<name>.md (the same name as the +project tag)", project::DIR),
                NewKind::Template => format!("→ {}/<name>.md (letters, digits, - and _)", template::DIR),
                NewKind::Filter => format!("→ filters.toml: {}", app.search.input.text().trim()),
            };
            let prompt = input_prompt(&app.mode).map(|(p, _)| p).unwrap_or_default();
            vec![
                Line::styled(note, theme.dim()),
                Line::from(vec![
                    Span::styled(prompt, theme.key()),
                    Span::raw(input.text().to_string()),
                ]),
            ]
        }
        Mode::SplitProject { row, .. } => {
            completing_prompt(format!("→ split: {}", row.task.content), app, theme, width)
        }
        Mode::InsertTemplate(insert) => completing_prompt(
            format!("→ inbox.md: tasks from the template {}", insert.name),
            app,
            theme,
            width,
        ),
        Mode::FixEdit { name, problems } => vec![
            Line::styled(format!("{name}: {}", problems.join("; ")), theme.dim()),
            Line::from(Span::styled("Edit again? [y/n] (n discards your changes)", theme.key())),
        ],
        Mode::ChooseLink { .. } => {
            let hints = [("1〜9/Enter", "開く"), ("↑/↓", "選ぶ"), ("Esc", "取り消す")]
                .map(|(k, d)| (k.to_string(), d.to_string()));
            vec![hint_line(&hints, theme)]
        }
        Mode::ChooseFilter { .. } => {
            let hints = [("1〜9/Enter", "検索する"), ("↑/↓", "選ぶ"), ("Esc", "取り消す")]
                .map(|(k, d)| (k.to_string(), d.to_string()));
            vec![hint_line(&hints, theme)]
        }
        Mode::Help => {
            let scroll = [Action::Down, Action::Up]
                .iter()
                .filter_map(|a| app.keymap.label(*a))
                .collect::<Vec<_>>()
                .join("/");
            vec![hint_line(
                &[
                    (scroll, "スクロール".to_string()),
                    ("他のキー".to_string(), "閉じる".to_string()),
                ],
                theme,
            )]
        }
        Mode::Form(form) => {
            // 補完の提案が出ているときは、Tab はそれを入れる。
            let mut hints = if form.ghost(form.focus).is_some() {
                vec![
                    ("Tab".to_string(), "補完".to_string()),
                    ("↓".to_string(), "次の項目".to_string()),
                ]
            } else {
                vec![("Tab/↓".to_string(), "次の項目".to_string())]
            };
            hints.push(("S-Tab/↑".to_string(), "前の項目".to_string()));
            if form.focus == Field::Destination {
                hints.push(("←/→".to_string(), "追加先を選ぶ".to_string()));
            }
            if !form.candidates().0.is_empty() {
                hints.push(("Ctrl-n/p".to_string(), "候補を選ぶ".to_string()));
            }
            hints.push(("Enter".to_string(), "確定".to_string()));
            hints.push(("Esc".to_string(), "取り消す".to_string()));
            vec![hint_line(&hints, theme)]
        }
        Mode::Normal if app.screen == Screen::Search && app.search.typing => {
            let hints = [
                ("Enter", "結果へ"),
                ("↑/↓", "選ぶ"),
                ("Tab", "状態"),
                ("Ctrl-s", "条件を保存"),
                ("Esc", "一覧へ"),
            ]
            .map(|(k, d)| (k.to_string(), d.to_string()));
            vec![hint_line(&hints, theme)]
        }
        Mode::Normal if app.drag.as_ref().is_some_and(|d| d.moved) => vec![drag_line(app, theme)],
        Mode::Normal if !app.pending.is_empty() => {
            let mut hints: Vec<(String, String)> = app
                .keymap
                .continuations(&app.pending)
                .map(|(keys, action)| (sequence_label(keys), description(app, action)))
                .collect();
            hints.push(("Esc".to_string(), "取り消す".to_string()));
            vec![hint_line(&hints, theme)]
        }
        Mode::Normal => vec![hint_line(&fit_hints(normal_hints(app), width), theme)],
    }
}

fn hint_line(hints: &[(String, String)], theme: Theme) -> Line<'static> {
    let mut spans = Vec::new();
    for (i, (key, desc)) in hints.iter().enumerate() {
        if i > 0 {
            spans.push(Span::raw("  "));
        }
        spans.push(Span::styled(key.clone(), theme.key()));
        spans.push(Span::raw(format!(" {desc}")));
    }
    Line::from(spans)
}

/// 選んでいるタスクで押したときに起きることを出す。
fn normal_hints(app: &App) -> Vec<(Action, String, String)> {
    let mut hints = Vec::new();
    let mut add = |action: Action, desc: String| {
        if let Some(key) = app.keymap.label(action) {
            hints.push((action, key, desc));
        }
    };
    let names = &app.ws.names;
    let selected = app.selected();
    if let Some(selected) = selected.as_ref().filter(|s| s.writable()) {
        match selected.row.task.status {
            Status::Open => {
                add(Action::ToggleDone, "完了にする".to_string());
                for (action, key) in [
                    (Action::MoveToday, SectionKey::Today),
                    (Action::MoveNext, SectionKey::Next),
                    (Action::MoveWaiting, SectionKey::Waiting),
                    (Action::MoveSomeday, SectionKey::Someday),
                ] {
                    if selected.section == Some(key) {
                        if key == SectionKey::Waiting {
                            add(action, "待ち先を変える".to_string());
                        }
                        continue;
                    }
                    add(action, format!("{} へ", names.name(key)));
                }
            }
            Status::Done => add(Action::ToggleDone, "未完了に戻す".to_string()),
        }
        add(Action::Cancel, "キャンセル".to_string());
        add(Action::Edit, "編集".to_string());
    }
    // リンクは見るだけのタスク (done.md など) でも開ける。
    if selected
        .as_ref()
        .is_some_and(|s| !markdown::links(&s.row.task.content).is_empty())
    {
        add(Action::OpenLink, "リンクを開く".to_string());
    }
    if !matches!(app.screen, Screen::Projects | Screen::Templates) {
        add(Action::Add, "追加".to_string());
    }
    match app.screen {
        Screen::List => {
            if app.tab().writable() {
                add(Action::Sort, "並べ替え".to_string());
            }
            if app.tab() == Tab::Cancelled && selected.is_some() {
                add(Action::Archive, "Inbox へ戻す".to_string());
            }
            add(Action::OpenQueue, "Queue".to_string());
            add(Action::OpenKanban, "カンバン".to_string());
            add(Action::OpenProjects, "プロジェクト".to_string());
        }
        Screen::Templates => {
            if app.templates.selected().is_some() {
                if app.templates.archived {
                    add(Action::Archive, "復元".to_string());
                } else {
                    add(Action::Open, "挿入".to_string());
                    add(Action::EditFile, "編集".to_string());
                    add(Action::Archive, "アーカイブ".to_string());
                }
            }
            add(Action::Add, "追加".to_string());
            let view = if app.templates.archived {
                "使えるもの"
            } else {
                "アーカイブ済み"
            };
            add(Action::SwitchView, view.to_string());
            hints.push((Action::Back, "Esc".to_string(), "一覧へ".to_string()));
        }
        Screen::Projects => {
            if let Some(row) = app.projects.selected() {
                add(Action::Open, "タスクを検索".to_string());
                let edit = if row.has_file {
                    "ファイルを開く"
                } else {
                    "ファイルを作る"
                };
                add(Action::EditFile, edit.to_string());
                if row.has_file {
                    let archive = if app.projects.archived {
                        "復元"
                    } else {
                        "アーカイブ"
                    };
                    add(Action::Archive, archive.to_string());
                }
            }
            add(Action::Add, "追加".to_string());
            let view = if app.projects.archived {
                "進行中"
            } else {
                "アーカイブ済み"
            };
            add(Action::SwitchView, view.to_string());
            hints.push((Action::Back, "Esc".to_string(), "一覧へ".to_string()));
        }
        Screen::Queue => {
            if selected.is_some() {
                add(Action::Open, "一覧で開く".to_string());
            }
            let mode = if app.queue.wait { "期日別" } else { "待ち先別" };
            add(Action::SwitchView, mode.to_string());
            add(Action::Sort, "並べ替え".to_string());
            hints.push((Action::Back, "Esc".to_string(), "一覧へ".to_string()));
        }
        Screen::Kanban => {
            if selected.is_some() {
                add(Action::Open, "一覧で開く".to_string());
            }
            let short = |action| {
                app.keymap
                    .keys_for(action)
                    .map(sequence_label)
                    .min_by_key(|l| l.width())
            };
            add(Action::Sort, "並べ替え".to_string());
            if let (Some(prev), Some(next)) = (short(Action::PrevTab), short(Action::NextTab)) {
                hints.push((Action::NextTab, format!("{prev}/{next}"), "列".to_string()));
            }
            hints.push((Action::Back, "Esc".to_string(), "一覧へ".to_string()));
        }
        Screen::Calendar => {
            let short = |action| {
                app.keymap
                    .keys_for(action)
                    .map(sequence_label)
                    .min_by_key(|l| l.width())
            };
            for (first, second, what) in [
                (Action::PrevTab, Action::NextTab, "日"),
                (Action::Down, Action::Up, "週"),
                (Action::PageUp, Action::PageDown, "月"),
            ] {
                if let (Some(a), Some(b)) = (short(first), short(second)) {
                    hints.push((second, format!("{a}/{b}"), what.to_string()));
                }
            }
            hints.push((Action::Back, "Esc".to_string(), "一覧へ".to_string()));
        }
        Screen::Search => {
            if selected.is_some() {
                add(Action::Open, "一覧で開く".to_string());
            }
            add(Action::Search, "検索語".to_string());
            add(Action::SwitchView, "状態".to_string());
            hints.push((Action::Back, "Esc".to_string(), "一覧へ".to_string()));
        }
    }
    let mut add = |action: Action, desc: String| {
        if let Some(key) = app.keymap.label(action) {
            hints.push((action, key, desc));
        }
    };
    add(Action::Help, "ヘルプ".to_string());
    add(Action::Quit, "終了".to_string());
    hints
}

/// 幅に収まるまで、重要でない案内から外す。`?` (ヘルプ) は外さない (外したキーもヘルプで分かるように)。
fn fit_hints(mut hints: Vec<(Action, String, String)>, width: usize) -> Vec<(String, String)> {
    const DROP_ORDER: [Action; 21] = [
        Action::Quit,
        Action::OpenProjects,
        Action::Sort,
        Action::OpenKanban,
        Action::OpenQueue,
        Action::Search,
        Action::OpenLink,
        Action::Cancel,
        Action::Edit,
        Action::Back,
        Action::MoveSomeday,
        Action::MoveWaiting,
        Action::MoveNext,
        Action::MoveToday,
        Action::Add,
        Action::Archive,
        Action::EditFile,
        Action::Open,
        Action::SwitchView,
        Action::NextTab,
        Action::ToggleDone,
    ];
    let line_width = |hints: &[(Action, String, String)]| -> usize {
        let items: usize = hints.iter().map(|(_, k, d)| k.width() + 1 + d.width()).sum();
        items + 2 * hints.len().saturating_sub(1)
    };
    for action in DROP_ORDER {
        if line_width(&hints) <= width {
            break;
        }
        hints.retain(|(a, _, _)| *a != action);
    }
    hints.into_iter().map(|(_, k, d)| (k, d)).collect()
}

/// `?` のヘルプと、押しかけのキーの候補に出す説明。
fn description(app: &App, action: Action) -> String {
    let names = &app.ws.names;
    match action {
        Action::Down => "下へ".to_string(),
        Action::Up => "上へ".to_string(),
        Action::Top => "先頭へ".to_string(),
        Action::Bottom => "末尾へ".to_string(),
        Action::HalfPageDown => "半ページ下へ".to_string(),
        Action::HalfPageUp => "半ページ上へ".to_string(),
        Action::PageDown => "1 ページ下へ".to_string(),
        Action::PageUp => "1 ページ上へ".to_string(),
        Action::NextTab => "次のタブ".to_string(),
        Action::PrevTab => "前のタブ".to_string(),
        Action::GoTab(i) => format!("{} のタブ", TABS[i].label(names)),
        Action::MoveToday => format!("{} へ移す", names.name(SectionKey::Today)),
        Action::MoveNext => format!("{} へ移す", names.name(SectionKey::Next)),
        Action::MoveWaiting => format!(
            "{} へ移す (待ち先を入れる。{} にあれば待ち先を変える)",
            names.name(SectionKey::Waiting),
            names.name(SectionKey::Waiting)
        ),
        Action::MoveSomeday => format!("{} へ移す", names.name(SectionKey::Someday)),
        Action::ToggleDone => "完了と未完了を切り替える".to_string(),
        Action::Cancel => "キャンセルする (cancelled.md へ移す。確認あり)".to_string(),
        Action::Sort => "期日が来たタスクを移し、並べ替える".to_string(),
        Action::Add => {
            "タスクを追加する (追加先の初期値は開いているタブ)。プロジェクト・テンプレート画面では新しく作る".to_string()
        }
        Action::Edit => "タスクを編集する".to_string(),
        Action::Split => {
            "タスクを分割する (プロジェクトを尋ねてから、サブタスクを $EDITOR で書く。書かなかった項目は元のタスクから引き継ぐ)"
                .to_string()
        }
        Action::OpenQueue => "Queue を開く (期日・待ち先ごとの一覧)".to_string(),
        Action::OpenKanban => "カンバンを開く (h/l などのタブのキーで列を移る)".to_string(),
        Action::OpenCalendar => {
            "カレンダーを開く (期日のあるタスクを日ごとに出す。タブのキーで前後の日、上下のキーで前後の週、ページのキーで前後の月を選ぶ)"
                .to_string()
        }
        Action::OpenLink => "リンクを開く (複数あれば選ぶ)".to_string(),
        Action::Search => {
            "検索 (本文の語・+project・@context・wait:・due:・priority:・in:。頭の - で除く。結果の中では入力欄へ戻る)"
                .to_string()
        },
        Action::SwitchView => {
            "表示を切り替える (Queue は期日別と待ち先別、検索はすべて・未完了・完了、プロジェクト・テンプレートはアーカイブ済み)"
                .to_string()
        }
        Action::Open => {
            "Queue・検索・カンバン: 選んでいるタスクを一覧で開く。プロジェクト画面: そのプロジェクトのタスクを検索する。テンプレート画面: inbox.md へ挿入する"
                .to_string()
        }
        Action::OpenProjects => "プロジェクト画面を開く (選んでいるタスクのプロジェクトを選ぶ)".to_string(),
        Action::OpenTemplates => "テンプレート画面を開く".to_string(),
        Action::Archive => {
            "プロジェクト・テンプレート画面: アーカイブする (アーカイブしたものの表示では復元する)。Cancelled のタブ: タスクを inbox.md へ戻す"
                .to_string()
        }
        Action::Undo => "直前の操作を取り消す (続けて押すと、その前の操作も)".to_string(),
        Action::OpenFilters => "保存した条件で検索する (条件は検索の入力欄で Ctrl-s を押すと保存できる)".to_string(),
        Action::EditFile => {
            "ファイルを $EDITOR で開く (選んでいるタスクの行へ。プロジェクト・テンプレート画面ではそのファイル。保存前に Neovim 版と同じ検証をする)"
                .to_string()
        }
        Action::Back => "一覧へ戻る".to_string(),
        Action::Help => "このヘルプ".to_string(),
        Action::Quit => "終了 (Ctrl-c でも)".to_string(),
    }
}

/// ヘルプの行 (キー, 説明)。同じ動作のキーは 1 行にまとめる。
///
/// タブの番号のキーが既定のまま (`1`〜`7`) なら 1 行にまとめる (24 行の端末にヘルプが収まるように)。
pub fn help_entries(app: &App) -> Vec<(String, String)> {
    let digits_only = (0..TABS.len()).all(|i| {
        let keys: Vec<&[Key]> = app.keymap.keys_for(Action::GoTab(i)).collect();
        keys.len() == 1 && keys[0] == [Key::char(char::from(b'1' + i as u8))]
    });
    let mut entries = Vec::new();
    for action in Action::configurable() {
        if digits_only && matches!(action, Action::GoTab(_)) {
            if action == Action::GoTab(0) {
                entries.push((format!("1〜{}", TABS.len()), "番号のタブへ".to_string()));
            }
            continue;
        }
        let keys: Vec<String> = app.keymap.keys_for(action).map(sequence_label).collect();
        if !keys.is_empty() {
            entries.push((keys.join(" / "), description(app, action)));
        }
    }
    // Esc は割り当てを変えられない (入力欄やヘルプでも同じ意味で使うため)。
    entries.push((
        "Esc".to_string(),
        "押しかけのキー・入力・確認を取り消す。Queue からは一覧へ戻る (終了はしない)".to_string(),
    ));
    entries
}

fn draw_help(frame: &mut Frame, app: &mut App, theme: Theme, area: Rect) {
    let entries = help_entries(app);
    let key_width = entries.iter().map(|(k, _)| k.width()).max().unwrap_or(0);
    let lines: Vec<Line> = entries
        .iter()
        .map(|(keys, desc)| {
            let pad = " ".repeat(key_width - keys.width());
            Line::from(vec![
                Span::raw(" "),
                Span::styled(keys.clone(), theme.key()),
                Span::raw(format!("{pad}  {desc}")),
            ])
        })
        .collect();
    let content_width = lines.iter().map(Line::width).max().unwrap_or(0) + 2;
    let width = (content_width as u16 + 2).min(area.width);
    let height = (lines.len() as u16 + 2).min(area.height);
    let visible = usize::from(height.saturating_sub(2));
    app.help_scroll = app.help_scroll.min(lines.len().saturating_sub(visible));
    let popup = Rect {
        x: area.x + (area.width - width) / 2,
        y: area.y + (area.height - height) / 2,
        width,
        height,
    };
    frame.render_widget(Clear, popup);
    frame.render_widget(
        Paragraph::new(lines)
            .scroll((app.help_scroll as u16, 0))
            .block(Block::bordered().title(" ヘルプ ").border_style(theme.accent())),
        popup,
    );
}

/// フォームの項目名の幅 (「プロジェクト」「コンテキスト」)。
const FORM_LABEL_WIDTH: usize = 12;

fn field_label(field: Field) -> &'static str {
    match field {
        Field::Text => "本文",
        Field::Due => "期日",
        Field::Project => "プロジェクト",
        Field::Context => "コンテキスト",
        Field::Priority => "優先度",
        Field::Destination => "追加先",
        Field::Wait => "待ち先",
    }
}

fn destination_label(destination: Destination, app: &App) -> &str {
    match destination {
        Destination::Inbox => "Inbox",
        Destination::Section(key) => app.ws.names.name(key),
    }
}

/// 入力欄に見せる部分と、その中のカーソルの位置。入りきらなければ、カーソルが見えるよう先頭を隠す。
fn visible_input(text: &str, cursor_width: usize, width: usize) -> (String, usize) {
    let width = width.max(1);
    let mut skipped = 0;
    let mut start = 0;
    for (i, c) in text.char_indices() {
        if cursor_width - skipped < width {
            break;
        }
        skipped += c.width().unwrap_or(0);
        start = i + c.len_utf8();
    }
    (truncate_plain(&text[start..], width), cursor_width - skipped)
}

/// 表示幅 `width` ごとに区切る。
fn wrap_plain(text: &str, width: usize) -> Vec<String> {
    let width = width.max(1);
    let mut parts = vec![String::new()];
    let mut used = 0;
    for c in text.chars() {
        let w = c.width().unwrap_or(0);
        if used + w > width {
            parts.push(String::new());
            used = 0;
        }
        parts.last_mut().expect("never empty").push(c);
        used += w;
    }
    parts
}

/// `width` を超えた分を切り捨てる (`…` は付けない。入力欄の末尾にカーソルを置けるように)。
fn truncate_plain(text: &str, width: usize) -> String {
    let mut out = String::new();
    let mut used = 0;
    for c in text.chars() {
        let w = c.width().unwrap_or(0);
        if used + w > width {
            break;
        }
        out.push(c);
        used += w;
    }
    out
}

fn draw_form(frame: &mut Frame, form: &Form, app: &App, theme: Theme, area: Rect) {
    let width = area.width.saturating_sub(4).clamp(area.width.min(40), 100);
    let inner_width = usize::from(width.saturating_sub(2));
    // ガター (2)・項目名・空白 (2)
    let value_x = 2 + FORM_LABEL_WIDTH + 2;
    let value_width = inner_width.saturating_sub(value_x);

    let mut lines = vec![Line::raw("")];
    let mut cursor = None;
    for field in form.fields() {
        let focused = form.focus == field;
        let label = field_label(field);
        let mut spans = vec![
            if focused {
                Span::styled(GUTTER, theme.accent())
            } else {
                Span::raw(" ")
            },
            Span::raw(" "),
            Span::styled(
                format!(
                    "{label}{}  ",
                    " ".repeat(FORM_LABEL_WIDTH.saturating_sub(label.width()))
                ),
                if focused { theme.key() } else { theme.dim() },
            ),
        ];
        if field == Field::Destination {
            // 選んでいるものは前後の空白を括弧にする (色が無くても分かり、幅も変わらない)。
            for d in DESTINATIONS {
                let name = destination_label(d, app);
                if d == form.destination() {
                    spans.push(Span::styled(
                        format!("[{name}]"),
                        theme.key().add_modifier(Modifier::UNDERLINED),
                    ));
                } else {
                    spans.push(Span::raw(format!(" {name} ")));
                }
            }
        } else if let Some(input) = form.input(field) {
            let prefix = match field {
                Field::Project => "+",
                Field::Context => "@",
                _ => "",
            };
            spans.push(Span::styled(prefix, theme.dim()));
            let room = value_width.saturating_sub(prefix.width());
            let (shown, at) = visible_input(input.text(), input.cursor_width(), room);
            let shown_width = shown.width();
            spans.push(Span::raw(shown));
            if focused {
                cursor = Some((value_x + prefix.width() + at, lines.len()));
                // 補完の提案の残り (Tab で入る)。提案はカーソルが末尾にあるときだけ出る。
                if let Some(ghost) = form.ghost(field) {
                    let room = room.saturating_sub(shown_width);
                    spans.push(Span::styled(truncate_plain(&ghost, room), theme.dim()));
                }
            }
            if field == Field::Due
                && let Some(due) = form.due()
            {
                let hint = match due {
                    Ok(date) => Span::styled(format!("  → {}", due_label(&date, app.today()).0), theme.dim()),
                    Err(_) => Span::styled(
                        "  読めない日付".to_string(),
                        theme.fg(Color::Red).add_modifier(Modifier::BOLD),
                    ),
                };
                if shown_width + hint.width() <= room {
                    spans.push(hint);
                }
            }
        }
        lines.push(Line::from(spans));
    }

    lines.push(Line::raw(""));
    lines.push(Line::styled("  書き込む行", theme.dim()));
    match form.preview() {
        // 確定前に全体を確かめられるよう、切らずに折り返す。
        Ok(task) => {
            for part in wrap_plain(&preview_line(&task), inner_width.saturating_sub(4)) {
                lines.push(Line::raw(format!("  {part}")));
            }
        }
        Err(e) => lines.push(Line::styled(
            truncate(&format!("  error: {e}"), inner_width),
            theme.fg(Color::Red).add_modifier(Modifier::BOLD),
        )),
    }
    let (candidates, chosen) = form.candidates();
    if !candidates.is_empty() {
        let sigil = form.completion(form.focus).and_then(|c| c.sigil());
        let lead = vec![Span::styled("  候補 ", theme.dim())];
        lines.push(Line::raw(""));
        lines.push(candidate_line(lead, &candidates, chosen, sigil, theme, inner_width));
    }

    let height = (lines.len() as u16 + 2).min(area.height);
    let popup = Rect {
        x: area.x + (area.width - width) / 2,
        y: area.y + (area.height - height) / 2,
        width,
        height,
    };
    let title = if form.is_add() { " 追加 " } else { " 編集 " };
    frame.render_widget(Clear, popup);
    frame.render_widget(
        Paragraph::new(lines).block(Block::bordered().title(title).border_style(theme.accent())),
        popup,
    );
    if let Some((x, y)) = cursor
        && y + 1 < usize::from(height)
    {
        let x = (popup.x + 1 + x as u16).min(popup.right().saturating_sub(2));
        frame.set_cursor_position((x, popup.y + 1 + y as u16));
    }
}

fn draw_queue(frame: &mut Frame, app: &mut App, theme: Theme, area: Rect) {
    let block = Block::new().borders(Borders::TOP).border_style(theme.dim());
    let inner = block.inner(area);
    frame.render_widget(block, area);
    let height = usize::from(inner.height);
    app.page_height = height;
    app.areas.rows = Some(inner);

    let q = &mut app.queue;
    let cursor_line = q.items().nth(q.cursor).map(|(i, _)| i);
    let (top, bottom) = match cursor_line {
        // 上へ移ったときは、そのタスクの見出しまで見せる。
        Some(line) => {
            let mut top = line;
            while top > 0 && !matches!(q.lines[top - 1], queue::Line::Item(_)) {
                top -= 1;
            }
            (top, line)
        }
        None => (0, 0),
    };
    q.offset = scroll_into_view(q.offset, top, bottom, q.lines.len(), height);

    let selected_line = cursor_line;
    let width = usize::from(inner.width);
    let lines: Vec<Line> = q
        .lines
        .iter()
        .enumerate()
        .skip(q.offset)
        .take(height)
        .map(|(i, line)| match line {
            queue::Line::Blank => Line::raw(""),
            queue::Line::Heading(text, kind) => {
                let style = match kind {
                    Heading::Overdue => theme.fg(Color::Red).add_modifier(Modifier::BOLD),
                    Heading::Today | Heading::Invalid | Heading::Person => {
                        theme.fg(Color::Yellow).add_modifier(Modifier::BOLD)
                    }
                    Heading::Upcoming => theme.fg(Color::Blue).add_modifier(Modifier::BOLD),
                    Heading::Far => theme.dim(),
                };
                Line::styled(format!(" {text}"), style)
            }
            queue::Line::Empty(text) => Line::styled(format!("  {text}"), theme.fg(Color::Green)),
            queue::Line::Item(item) => queue_item_line(item, Some(i) == selected_line, width, theme),
        })
        .collect();
    frame.render_widget(Paragraph::new(lines), inner);
}

/// 1 か月の暦の大きさ。`Monthly` は 1 日を、区切りの空白 1 文字と日付 2 文字で描き (日曜から)、
/// 大きさを変えられない。月の見出し・曜日の見出しと、最も多い 6 週の分。
const MONTH_WIDTH: u16 = 21;
const MONTH_HEIGHT: u16 = 8;
/// 月と月の間 (横・縦)。
const MONTH_GAP: (u16, u16) = (2, 1);
/// 並べる月の数の上限 (1 年分)。
const MAX_MONTHS: usize = 12;
/// 暦の下に、選んでいる日のタスクのために少なくとも残す行。
const CALENDAR_LIST_MIN: u16 = 4;

/// 並べる月の数と、横に並べる数。暦は大きさを変えられないので、広い端末では月を増やす。
/// 1 年分が入るなら、行ごとの月の数がそろうよう、12 を割り切れる数で並べる。
fn calendar_layout(width: u16, height: u16) -> (usize, usize) {
    let fit_columns = usize::from((width + MONTH_GAP.0) / (MONTH_WIDTH + MONTH_GAP.0)).max(1);
    let fit_rows =
        usize::from((height.saturating_sub(CALENDAR_LIST_MIN) + MONTH_GAP.1) / (MONTH_HEIGHT + MONTH_GAP.1)).max(1);
    if fit_columns * fit_rows < MAX_MONTHS {
        return (fit_columns * fit_rows, fit_columns);
    }
    let columns = [12, 6, 4, 3, 2, 1]
        .into_iter()
        .find(|&c| c <= fit_columns && MAX_MONTHS.div_ceil(c) <= fit_rows)
        .unwrap_or(fit_columns);
    (MAX_MONTHS, columns)
}

/// カレンダーの画面。入るだけの月 (最大 12 か月) を並べ、その下に選んでいる日が期日のタスクを出す。
fn draw_calendar(frame: &mut Frame, app: &mut App, theme: Theme, title_area: Rect, area: Rect) {
    let today = app.today();
    frame.render_widget(
        Paragraph::new(Span::styled(
            format!(" Calendar  {today}"),
            theme.accent().add_modifier(Modifier::BOLD),
        )),
        title_area,
    );
    let block = Block::new().borders(Borders::TOP).border_style(theme.dim());
    let inner = block.inner(area);
    frame.render_widget(block, area);

    let (shown, columns) = calendar_layout(inner.width, inner.height);
    // 横だけ中央にそろえる (縦は上に詰め、下を選んでいる日のタスクに使う)。
    let width = columns as u16 * (MONTH_WIDTH + MONTH_GAP.0) - MONTH_GAP.0;
    let left = inner.x + inner.width.saturating_sub(width) / 2;
    app.calendar.keep_in_view(shown);
    let view = &app.calendar;
    let mut days = Vec::new();
    for n in 0..shown {
        let Some(first) = view.month(n) else { break };
        let (column, row) = ((n % columns) as u16, (n / columns) as u16);
        let place = Rect {
            x: left + column * (MONTH_WIDTH + MONTH_GAP.0),
            y: inner.y + row * (MONTH_HEIGHT + MONTH_GAP.1),
            width: MONTH_WIDTH,
            height: MONTH_HEIGHT,
        }
        .intersection(inner);
        draw_month(frame, view, first, today, theme, place, &mut days);
    }
    let rows = shown.div_ceil(columns) as u16;
    let used = (rows * (MONTH_HEIGHT + MONTH_GAP.1)).min(inner.height);
    let list = Rect {
        y: inner.y + used,
        height: inner.height - used,
        ..inner
    };
    draw_calendar_tasks(frame, view, today, theme, list);
    app.areas.days = days;
}

/// 1 か月の暦 (`first` はその月の 1 日)。格子は ratatui の `Monthly` で描き、月と曜日の見出しは日本語で
/// 自分で描く (`Monthly` の見出しは英語で、文言を変えられないため)。描いた日の場所を `days` に足す。
fn draw_month(
    frame: &mut Frame,
    view: &CalendarView,
    first: NaiveDate,
    today: NaiveDate,
    theme: Theme,
    place: Rect,
    days: &mut Vec<(Rect, NaiveDate)>,
) {
    let Some(display) = time_date(first) else {
        return;
    };
    let [title, header, grid] =
        Layout::vertical([Constraint::Length(1), Constraint::Length(1), Constraint::Min(0)]).areas(place);
    let selected = (first.year(), first.month()) == (view.date.year(), view.date.month());
    let title_style = if selected {
        theme.key()
    } else {
        Style::new().add_modifier(Modifier::BOLD)
    };
    frame.render_widget(
        Paragraph::new(Span::styled(
            format!("{}年{}月", first.year(), first.month()),
            title_style,
        ))
        .alignment(ratatui::layout::Alignment::Center),
        title,
    );
    let weekdays: String = queue::WEEKDAYS.iter().map(|w| format!(" {w}")).collect();
    frame.render_widget(Paragraph::new(Span::styled(weekdays, theme.dim())), header);
    frame.render_widget(Monthly::new(display, DayStyles { view, today, theme }), grid);
    // `Monthly` は日曜から、1 日を区切りの空白 1 文字と日付 2 文字で並べる (描いた場所を返さない)。
    let lead = first.weekday().num_days_from_sunday();
    for day in first.iter_days().take_while(|d| d.month() == first.month()) {
        let n = lead + day.day0();
        let cell = Rect {
            x: grid.x + (n % 7) as u16 * 3,
            y: grid.y + (n / 7) as u16,
            width: 3,
            height: 1,
        }
        .intersection(grid);
        if !cell.is_empty() {
            days.push((cell, day));
        }
    }
}

/// カレンダーの暦の下の、選んでいる日が期日のタスク。入りきらないタスクは、数だけ出す。
fn draw_calendar_tasks(frame: &mut Frame, view: &CalendarView, today: NaiveDate, theme: Theme, area: Rect) {
    let date = view.date;
    let tasks = view.tasks();
    let weekday = queue::WEEKDAYS[date.weekday().num_days_from_sunday() as usize];
    let mark = if date == today { " 今日" } else { "" };
    let mut lines = vec![Line::styled(
        format!(
            " {}/{}/{} ({weekday}){mark}  {} 件",
            date.year(),
            date.month(),
            date.day(),
            tasks.len()
        ),
        theme.key(),
    )];
    if tasks.is_empty() {
        lines.push(Line::styled("  この日が期日のタスクはありません", theme.dim()));
    }
    let width = usize::from(area.width);
    lines.extend(tasks.iter().map(|item| queue_item_line(item, false, width, theme)));
    let room = usize::from(area.height);
    if lines.len() > room && room >= 2 {
        let hidden = lines.len() - (room - 1);
        lines.truncate(room - 1);
        lines.push(Line::styled(format!("  ほか {hidden} 件"), theme.dim()));
    }
    frame.render_widget(Paragraph::new(lines), area);
}

/// カレンダーの日の装飾。期日のタスクがある日は太字 (期限切れの日は赤)、今日は下線、選んでいる日は反転
/// (色が無くても見分けられるように)。
struct DayStyles<'a> {
    view: &'a CalendarView,
    today: NaiveDate,
    theme: Theme,
}

impl DateStyler for DayStyles<'_> {
    fn get_style(&self, date: time::Date) -> Style {
        let Some(date) = NaiveDate::from_ymd_opt(date.year(), u8::from(date.month()).into(), date.day().into()) else {
            return Style::new();
        };
        let mut style = Style::new();
        if self.view.days.contains_key(&date) {
            let base = if date < self.today {
                self.theme.fg(Color::Red)
            } else {
                self.theme.accent()
            };
            style = base.add_modifier(Modifier::BOLD);
        }
        if date == self.today {
            style = style.add_modifier(Modifier::UNDERLINED);
        }
        if date == self.view.date {
            style = style.add_modifier(Modifier::REVERSED);
        }
        style
    }
}

/// `Monthly` が使う日付 (`time` の型) にする。`time` が扱えない年なら `None`。
fn time_date(date: NaiveDate) -> Option<time::Date> {
    let month = time::Month::try_from(u8::try_from(date.month()).ok()?).ok()?;
    time::Date::from_calendar_date(date.year(), month, u8::try_from(date.day()).ok()?).ok()
}

/// Queue のタスクの行。右端にどこにあるかを出す (inbox でまだ振り分けていないものが分かるように)。
fn queue_item_line(item: &queue::Item, selected: bool, width: usize, theme: Theme) -> Line<'static> {
    let task = &item.row.task;
    let base = if item.overdue {
        theme.fg(Color::Red)
    } else if item.far {
        theme.dim()
    } else {
        Style::new()
    };
    let head = vec![
        if selected {
            Span::styled(GUTTER, theme.accent())
        } else {
            Span::raw(" ")
        },
        Span::raw(" "),
        Span::styled(if item.overdue { "⚠ " } else { "▶ " }, base),
    ];
    let mut tail = Vec::new();
    for tag in [project_tag(task), context_tag(task)].into_iter().flatten() {
        tail.push(Span::styled(format!(" {tag}"), base));
    }
    if !item.suffix.is_empty() {
        tail.push(Span::styled(item.suffix.clone(), base));
    }
    let place = Span::styled(item.place.clone(), theme.dim());

    let content_style = if selected {
        base.add_modifier(Modifier::BOLD)
    } else {
        base
    };
    // 狭くても右端の場所を残すため、一覧より本文を短くしてよい。
    let content = Content {
        text: &task.content,
        ranges: &[],
        style: content_style,
        mark: content_style,
        min_width: MIN_QUEUE_CONTENT_WIDTH,
        theme,
    };
    layout_row(head, content, tail, Some(place), width)
}

/// 検索の入力欄と状態の行。入力欄のカーソルの位置を返す。
/// 入力欄のカーソルの位置と、入力欄 (右端の絞り込みと件数を除く) の場所を返す。
fn draw_search_bar(frame: &mut Frame, app: &App, theme: Theme, area: Rect) -> ((u16, u16), Rect) {
    let search = &app.search;
    let mut right = vec![];
    for status in [StatusFilter::All, StatusFilter::Open, StatusFilter::Done] {
        right.push(if status == search.status {
            Span::styled(format!("[{}]", status.label()), theme.key())
        } else {
            Span::styled(format!(" {} ", status.label()), theme.dim())
        });
    }
    right.push(Span::raw(format!(" {} 件 ", search.results.len())));
    let right_width: usize = right.iter().map(Span::width).sum();
    let room = usize::from(area.width).saturating_sub(right_width + 3);
    let (shown, at) = visible_input(search.input.text(), search.input.cursor_width(), room);
    let pad = room.saturating_sub(shown.width());
    let mut spans = vec![Span::styled(" /", theme.key()), Span::raw(" "), Span::raw(shown)];
    spans.push(Span::raw(" ".repeat(pad)));
    spans.extend(right);
    frame.render_widget(Paragraph::new(Line::from(spans)), area);
    let input = Rect {
        width: ((room + 3) as u16).min(area.width),
        ..area
    };
    ((area.x + 3 + at as u16, area.y), input)
}

fn draw_search(frame: &mut Frame, app: &mut App, theme: Theme, area: Rect) {
    let mut block = Block::new().borders(Borders::TOP).border_style(theme.dim());
    // 読めない条件は無視して絞り込むので、効いていないことが分かるようにする。
    if let Some(problem) = &app.search.query.problem {
        block = block.title(Span::styled(
            truncate(&format!(" ignored: {problem} "), usize::from(area.width)),
            theme.key(),
        ));
    }
    let inner = block.inner(area);
    frame.render_widget(block, area);
    let height = usize::from(inner.height);
    app.page_height = height;
    app.areas.rows = Some(inner);
    let today = app.today();
    let search = &mut app.search;
    if search.results.is_empty() {
        frame.render_widget(
            Paragraph::new(Span::styled("  一致するタスクはありません", theme.dim())),
            inner,
        );
        return;
    }
    search.offset = scroll_into_view(
        search.offset,
        search.cursor,
        search.cursor,
        search.results.len(),
        height,
    );
    let width = usize::from(inner.width);
    let lines: Vec<Line> = search
        .results
        .iter()
        .enumerate()
        .skip(search.offset)
        .take(height)
        .map(|(i, found)| {
            let entry = search.entry(found);
            // 当たった部分は、画面に出す行についてだけ求める。
            let ranges = search.query.highlight(&entry.row.task.content);
            search_row_line(entry, &found.hit, &ranges, i == search.cursor, today, width, theme)
        })
        .collect();
    frame.render_widget(Paragraph::new(lines), inner);
}

/// 検索の結果の行。当たった部分は太字と下線で示し (色に頼らない)、右端にどこにあるかを出す。
fn search_row_line(
    entry: &search::Entry,
    hit: &Hit,
    ranges: &[std::ops::Range<usize>],
    selected: bool,
    today: NaiveDate,
    width: usize,
    theme: Theme,
) -> Line<'static> {
    let task = &entry.row.task;
    let done = task.status == Status::Done;
    let base = if done { theme.dim() } else { Style::new() };
    let mark = theme
        .fg(Color::Yellow)
        .add_modifier(Modifier::BOLD | Modifier::UNDERLINED);
    let mut head = vec![
        if selected {
            Span::styled(GUTTER, theme.accent())
        } else {
            Span::raw(" ")
        },
        Span::raw(" "),
        Span::styled(if done { "[x] " } else { "[ ] " }, base),
    ];
    if let Some(p) = task.priority {
        head.push(Span::styled(format!("({p}) "), base.add_modifier(Modifier::BOLD)));
    }
    let mut tail = Vec::new();
    for (tag, matched) in [(project_tag(task), hit.project), (context_tag(task), hit.context)] {
        if let Some(tag) = tag {
            tail.push(Span::raw(" "));
            tail.push(Span::styled(tag, if matched { mark } else { base }));
        }
    }
    if entry.file == FileKind::Done {
        if let Some(d) = task.completed_at.as_deref().filter(|d| !d.is_empty()) {
            tail.push(Span::styled(format!("  {d}"), theme.dim()));
        }
    } else if let Some(due) = task.due.as_deref().filter(|d| !d.is_empty()) {
        tail.push(Span::styled(format!("  {}", due_label(due, today).0), base));
    }
    if let Some(w) = task.wait.as_deref().filter(|w| !w.is_empty()) {
        tail.push(Span::raw("  "));
        tail.push(Span::styled(format!("wait:{w}"), if hit.wait { mark } else { base }));
    }
    let place = Span::styled(entry.place.clone(), theme.dim());

    let content_style = if selected {
        base.add_modifier(Modifier::BOLD)
    } else {
        base
    };
    let content = Content {
        text: &task.content,
        ranges,
        style: content_style,
        mark,
        min_width: MIN_QUEUE_CONTENT_WIDTH,
        theme,
    };
    layout_row(head, content, tail, Some(place), width)
}

/// 本文を markdown として整えた部分と、その装飾。`ranges` (検索で当たった元の本文の範囲) は
/// `mark` で強調する。URL を短くした部分などは、当たっていれば全体を強調する。
fn content_pieces(
    text: &str,
    ranges: &[std::ops::Range<usize>],
    base: Style,
    mark: Style,
    theme: Theme,
    urls: Urls,
) -> Vec<(String, Style)> {
    let mut pieces: Vec<(String, Style)> = Vec::new();
    let overlaps = |r: &std::ops::Range<usize>| ranges.iter().any(|m| m.start < r.end && r.start < m.end);
    for segment in markdown::render(text, urls, !theme.color).segments {
        let style = inline_style(base, segment.style, theme);
        if !segment.verbatim {
            let style = if overlaps(&segment.source) {
                style.patch(mark)
            } else {
                style
            };
            pieces.push((segment.text, style));
            continue;
        }
        // 元の本文そのままの部分は、当たった文字だけを強調する。
        for (i, c) in segment.text.char_indices() {
            let at = segment.source.start + i;
            let s = if ranges.iter().any(|r| r.contains(&at)) {
                style.patch(mark)
            } else {
                style
            };
            match pieces.last_mut() {
                Some((text, last)) if *last == s => text.push(c),
                _ => pieces.push((c.to_string(), s)),
            }
        }
    }
    pieces
}

/// markdown の装飾を文字の装飾にする。コードは色で示す (色を使わないときは `` ` `` を残してある)。
fn inline_style(base: Style, inline: Inline, theme: Theme) -> Style {
    let mut style = base;
    if inline.bold {
        style = style.add_modifier(Modifier::BOLD);
    }
    if inline.italic {
        style = style.add_modifier(Modifier::ITALIC);
    }
    if inline.strike {
        style = style.add_modifier(Modifier::CROSSED_OUT);
    }
    if inline.code {
        style = style.patch(theme.fg(Color::LightYellow));
    }
    if inline.link {
        style = style.add_modifier(Modifier::UNDERLINED).patch(theme.fg(Color::Blue));
    }
    style
}

/// 幅 `width` に収まるよう切り詰める (超えた分は `…`)。作った幅も返す。
fn fit(pieces: Vec<(String, Style)>, width: usize, base: Style) -> (Vec<Span<'static>>, usize) {
    let total: usize = pieces.iter().map(|(t, _)| t.width()).sum();
    let cut = total > width;
    let limit = if cut { width.saturating_sub(1) } else { width };
    let mut spans = Vec::new();
    let mut used = 0;
    'pieces: for (text, style) in pieces {
        let mut kept = String::new();
        for c in text.chars() {
            let w = c.width().unwrap_or(0);
            if used + w > limit {
                if !kept.is_empty() {
                    spans.push(Span::styled(kept, style));
                }
                break 'pieces;
            }
            kept.push(c);
            used += w;
        }
        spans.push(Span::styled(kept, style));
    }
    if cut {
        spans.push(Span::styled("…", base));
        used += 1;
    }
    (spans, used)
}

/// 幅 `width` ごとに折り返し、`max_lines` 行を超えるなら最後の行の末尾を `…` にする。
fn wrap_pieces(pieces: Vec<(String, Style)>, width: usize, max_lines: usize, base: Style) -> Vec<Line<'static>> {
    let width = width.max(1);
    let mut lines: Vec<Vec<(String, Style)>> = vec![Vec::new()];
    let mut used = 0;
    for (text, style) in pieces {
        let text = Span::raw(text);
        for symbol in graphemes(&text) {
            let w = symbol.width();
            if used + w > width {
                if lines.len() == max_lines {
                    // 入りきらない。最後の行の末尾を `…` にする。
                    let last = lines.last_mut().expect("never empty");
                    while used + 1 > width {
                        let Some((removed, _)) = last.pop() else { break };
                        used -= removed.width();
                    }
                    last.push(("…".to_string(), base));
                    return lines.into_iter().map(to_line).collect();
                }
                lines.push(Vec::new());
                used = 0;
            }
            lines.last_mut().expect("never empty").push((symbol.to_string(), style));
            used += w;
        }
    }
    lines.into_iter().map(to_line).collect()
}

/// 端末が 1 文字として描く単位 (書記素) に分ける。幅を 1 文字 (char) ずつ数えると、異体字セレクタの
/// 付いた絵文字 (⚠️) や ZWJ でつないだ絵文字で、描かれる幅と食い違う。分け方は描くときと同じにする
/// (ratatui の分け方を使う)。
fn graphemes<'a>(text: &'a Span<'a>) -> impl Iterator<Item = &'a str> {
    text.styled_graphemes(Style::new()).map(|g| g.symbol)
}

/// 書記素の並びを、同じスタイルの続きごとに 1 つにまとめて行にする。
fn to_line(pieces: Vec<(String, Style)>) -> Line<'static> {
    let mut spans: Vec<(String, Style)> = Vec::new();
    for (text, style) in pieces {
        match spans.last_mut() {
            Some((t, s)) if *s == style => t.push_str(&text),
            _ => spans.push((text, style)),
        }
    }
    Line::from(spans.into_iter().map(|(t, s)| Span::styled(t, s)).collect::<Vec<_>>())
}

/// カードを落とすと移る列の見出し (色に頼らず、反転で示す)。
fn drop_target_style(theme: Theme) -> Style {
    theme.key().add_modifier(Modifier::REVERSED)
}

/// カードを持ち上げている間の最下段。離したときに起きることを出す。
fn drag_line(app: &App, theme: Theme) -> Line<'static> {
    let Some(drag) = &app.drag else {
        return Line::raw("");
    };
    let Some(card) = app.kanban.columns[drag.from]
        .iter()
        .find(|card| card.row.key == drag.key)
    else {
        return Line::styled("ほかのプログラムがカードを変えたので、離しても移さない", theme.key());
    };
    if drag.from == kanban::DONE {
        // 未完了に戻せるのは、日次の整理を待っている (done.md へ移す前の) カードだけ。
        let back = matches!(card.file, FileKind::Inbox | FileKind::Todo)
            .then(|| app.keymap.label(Action::ToggleDone))
            .flatten();
        let text = match back {
            Some(key) => format!("Done のカードは動かせない (未完了に戻すのは {key})"),
            None => "Done のカードは動かせない".to_string(),
        };
        return Line::styled(text, theme.key());
    }
    let content = &card.row.task.content;
    let names = &app.ws.names;
    let text = match app.drop_target() {
        Some(column) => {
            let what = match kanban::drop_action(column) {
                Action::ToggleDone => "完了にする".to_string(),
                Action::MoveWaiting => format!("{} へ移す (待ち先を尋ねる)", names.name(SectionKey::Waiting)),
                _ => format!("{} へ移す", names.name(kanban::SECTION_COLUMNS[column])),
            };
            format!("離すと、{what}: {content}")
        }
        None => format!("ほかの列の上で離すと移す (ここで離すとやめる): {content}"),
    };
    Line::styled(text, theme.key())
}

/// カンバンの見出し (列の名前と枚数)。
fn kanban_title(app: &App, column: usize) -> String {
    let name = match kanban::SECTION_COLUMNS.get(column) {
        Some(key) => app.ws.names.name(*key),
        None => "Done",
    };
    format!(" {name} ({}) ", app.kanban.columns[column].len())
}

fn draw_kanban(frame: &mut Frame, app: &mut App, theme: Theme, title_area: Rect, area: Rect) {
    let (visible, column_width) = kanban::layout(usize::from(area.width));
    let first = kanban::first_visible(app.kanban.focus, visible, app.kanban.first_column);
    app.kanban.first_column = first;

    // 1 行目: 画面の名前と、入らずに左右へ送った列。
    let mut pieces: Vec<(String, Option<usize>)> = Vec::new();
    let mut hidden = |columns: std::ops::Range<usize>, before: &str, after: &str| {
        if columns.is_empty() {
            return;
        }
        pieces.push((before.to_string(), None));
        for (i, column) in columns.enumerate() {
            if i > 0 {
                pieces.push((" · ".to_string(), None));
            }
            pieces.push((kanban_title(app, column).trim().to_string(), Some(column)));
        }
        pieces.push((after.to_string(), None));
    };
    hidden(0..first, "   ◀ ", "");
    hidden(first + visible..kanban::COLUMNS, "   ", " ▶");
    let head = Span::styled(" Kanban", theme.accent().add_modifier(Modifier::BOLD));
    let mut x = title_area.x.saturating_add(head.width() as u16);
    let mut spans = vec![head];
    let target = app.drop_target();
    for (text, column) in pieces {
        let width = text.width() as u16;
        let mut style = theme.dim();
        if let Some(column) = column {
            let place = Rect {
                x,
                y: title_area.y,
                width,
                height: 1,
            };
            app.areas.column_names.push((place, column));
            if target == Some(column) {
                style = drop_target_style(theme);
            }
        }
        x = x.saturating_add(width);
        spans.push(Span::styled(text, style));
    }
    frame.render_widget(Paragraph::new(Line::from(spans)), title_area);

    let block = Block::new().borders(Borders::TOP).border_style(theme.dim());
    let inner = block.inner(area);
    frame.render_widget(block, area);
    let today = app.today();
    let mut page = 1;
    for slot in 0..visible.min(kanban::COLUMNS - first) {
        let column = first + slot;
        let x = inner.x + (slot * (column_width + 1)) as u16;
        let rect = Rect {
            x,
            y: inner.y,
            width: (column_width as u16).min(inner.right().saturating_sub(x)),
            height: inner.height,
        };
        app.areas.columns.push((rect, column));
        let shown = draw_kanban_column(frame, app, theme, column, rect, today);
        if column == app.kanban.focus {
            page = shown;
        }
    }
    app.page_height = page.max(1);
}

/// 列を描き、入りきったカードの枚数を返す (半ページ・1 ページの移動に使う)。
fn draw_kanban_column(
    frame: &mut Frame,
    app: &mut App,
    theme: Theme,
    column: usize,
    area: Rect,
    today: NaiveDate,
) -> usize {
    let focused = column == app.kanban.focus;
    let title_style = if app.drop_target() == Some(column) {
        drop_target_style(theme)
    } else if focused {
        theme.key().add_modifier(Modifier::UNDERLINED)
    } else {
        theme.dim().add_modifier(Modifier::BOLD)
    };
    let title = truncate(&kanban_title(app, column), usize::from(area.width));
    frame.render_widget(
        Paragraph::new(Line::styled(title, title_style)).alignment(ratatui::layout::Alignment::Center),
        Rect { height: 1, ..area },
    );
    let body = Rect {
        y: area.y + 1,
        height: area.height.saturating_sub(1),
        ..area
    };
    let cards = &app.kanban.columns[column];
    if cards.is_empty() {
        frame.render_widget(Paragraph::new(Span::styled("  (no tasks)", theme.dim())), body);
        return 0;
    }
    let inner_width = usize::from(area.width.saturating_sub(2));
    // 中身は見えるあたりのカードについてだけ作る (Done の列は数万枚になりうる)。高さを
    // 測るのに作ったものは、描くときに使い回す。
    let mut built: std::collections::HashMap<usize, Vec<Line<'static>>> = std::collections::HashMap::new();
    let height = |built: &mut std::collections::HashMap<usize, Vec<Line<'static>>>, i: usize| {
        built
            .entry(i)
            .or_insert_with(|| card_lines(&cards[i], inner_width, today, theme))
            .len() as u16
            + 2
    };

    // 選んでいるカードが全部見えるよう、表示する最初のカードをずらす。選んでいるカードから
    // 上へ、入るだけ数えたところが、選んでいるカードが見える一番上。
    let cursor = app.kanban.cursors[column].min(cards.len() - 1);
    let mut top = cursor;
    let mut used = height(&mut built, cursor);
    while top > 0 {
        let h = height(&mut built, top - 1);
        if used + h > body.height {
            break;
        }
        used += h;
        top -= 1;
    }
    let mut offset = app.kanban.offsets[column].clamp(top, cursor);
    // 最後のカードの下が空くなら、空かなくなるまで上のカードを出す (一番下を選んだまま端末を高くしたら、
    // 隠れていた上のカードを出す)。下を数えるのは列が埋まるまで (Done の列は数万枚になりうる)。
    let mut below: u16 = 0;
    for i in offset..cards.len() {
        below = below.saturating_add(height(&mut built, i));
        if below > body.height {
            break;
        }
    }
    while offset > 0 && below <= body.height {
        let h = height(&mut built, offset - 1);
        if below.saturating_add(h) > body.height {
            break;
        }
        below += h;
        offset -= 1;
    }
    app.kanban.offsets[column] = offset;
    if focused {
        app.kanban.card_overflow = None;
    }

    let mut y = body.y;
    let mut shown = 0;
    for (i, card) in cards.iter().enumerate().skip(offset) {
        if y >= body.bottom() {
            break;
        }
        let mut height = height(&mut built, i);
        let mut sides = Borders::ALL;
        let whole = y + height <= body.bottom();
        if !whole {
            // 入りきらないカードは、下の枠を除いて入る分だけ描く。描かないと、下にまだカードがあるのに
            // 列が空いて見える (本文を切らないので、空きが何十行にもなる)。
            height = body.bottom() - y;
            sides = Borders::TOP | Borders::LEFT | Borders::RIGHT;
        }
        let selected = focused && i == cursor;
        let lines = built
            .remove(&i)
            .unwrap_or_else(|| card_lines(card, inner_width, today, theme));
        // 選んでいるカードが列より高いときは、枠を全部描き、中を送れるようにする。隠れている行の数を
        // 上下の枠に出す (カードの中を送れることが分かるように)。列が 3 行より低いと、枠だけで中身が
        // 入らないので、下の枠を除いて入る分だけ描く。
        let mut scroll = 0;
        let (mut above, mut below) = (None, None);
        if selected && !whole && body.height >= 3 {
            let overflow = lines.len().saturating_sub(usize::from(body.height.saturating_sub(2)));
            scroll = app.kanban.card_scroll().min(overflow);
            app.kanban.card_overflow = Some((column, card.row.key.clone(), overflow));
            height = body.bottom() - y;
            sides = Borders::ALL;
            above = (scroll > 0).then(|| Line::from(format!(" ↑ {scroll} 行 ")).right_aligned());
            below =
                (scroll < overflow).then(|| Line::from(format!(" ↓ あと {} 行 ", overflow - scroll)).right_aligned());
        }
        let mut border = if selected {
            Block::new()
                .borders(sides)
                .border_type(ratatui::widgets::BorderType::Thick)
                .border_style(theme.accent())
        } else {
            Block::new().borders(sides).border_style(theme.dim())
        };
        if let Some(title) = above {
            border = border.title_top(title);
        }
        if let Some(title) = below {
            border = border.title_bottom(title);
        }
        let place = Rect { y, height, ..body };
        frame.render_widget(Paragraph::new(lines).scroll((scroll as u16, 0)).block(border), place);
        app.areas.cards.push((place, column, i));
        y += height;
        // 半ページ・1 ページの移動は、全部入ったカードで数える (列より高いカードだけのときは 1 枚)。
        if whole || shown == 0 {
            shown += 1;
        }
    }
    shown
}

/// カードの中身。本文と、期日・待ち先・タグ・完了日の行。
/// `[ ]` は出さない (どの列にあるかが完了したかを表すため。Neovim 版と同じ)。
fn card_lines(card: &kanban::Card, width: usize, today: NaiveDate, theme: Theme) -> Vec<Line<'static>> {
    let task = &card.row.task;
    let from_done_md = card.file == FileKind::Done;
    let base = if from_done_md { theme.dim() } else { Style::new() };
    // Neovim 版は本文を 1 行で切るが、ここでは本文もタグも切らずに折り返す。カンバンは
    // すべてのタスクを 1 つの画面で見渡すためのもので、切ると詳細欄で 1 枚ずつ読むことになる。
    let mut pieces = Vec::new();
    if let Some(p) = task.priority {
        pieces.push((format!("({p}) "), base.add_modifier(Modifier::BOLD)));
    }
    pieces.extend(content_pieces(&task.content, &[], base, base, theme, Urls::Short));
    let mut lines = wrap_pieces(pieces, width, usize::MAX, base);

    let value = |v: &Option<String>| v.as_deref().filter(|v| !v.is_empty()).map(str::to_string);
    // 期日・待ち先・タグの順 (ROADMAP の決定事項)。完了したカードの期日は出さない (完了日を出す)。
    let t = Tags::of(task, today, base, theme);
    let due = t.due.filter(|_| task.status == Status::Open);
    let mut tags: Vec<Span> = [due, t.wait, t.project, t.context].into_iter().flatten().collect();
    if let Some(d) = value(&task.done) {
        tags.push(Span::styled(format!("done:{d}"), theme.dim()));
    } else if let Some(d) = value(&task.completed_at) {
        tags.push(Span::styled(format!("completed:{d}"), theme.dim()));
    }
    if !tags.is_empty() {
        lines.extend(wrap_tags(tags, width));
    }
    lines
}

/// タグを、タグの区切りで幅 `width` ごとに折り返す。1 つで幅を超えるタグ (期日と残りの日数など) は
/// タグの中の空白で、空白の無い部分がなお幅を超えれば文字の区切りで折り返す。
fn wrap_tags(tags: Vec<Span<'static>>, width: usize) -> Vec<Line<'static>> {
    let width = width.max(1);
    // (語, 語のスタイル, 前の語との間の空白のスタイル)
    let mut words: Vec<(String, Style, Style)> = Vec::new();
    for tag in tags {
        if tag.width() <= width {
            words.push((tag.content.into_owned(), tag.style, Style::new()));
            continue;
        }
        for (i, word) in tag.content.split(' ').filter(|w| !w.is_empty()).enumerate() {
            let space = if i == 0 { Style::new() } else { tag.style };
            words.push((word.to_string(), tag.style, space));
        }
    }
    let mut lines: Vec<Vec<(String, Style)>> = vec![Vec::new()];
    let mut used = 0;
    for (word, style, space) in words {
        if used > 0 && used + 1 + word.width() > width {
            lines.push(Vec::new());
            used = 0;
        }
        if used > 0 {
            lines.last_mut().expect("never empty").push((" ".to_string(), space));
            used += 1;
        }
        let word = Span::raw(word);
        for symbol in graphemes(&word) {
            let w = symbol.width();
            if used > 0 && used + w > width {
                lines.push(Vec::new());
                used = 0;
            }
            lines.last_mut().expect("never empty").push((symbol.to_string(), style));
            used += w;
        }
    }
    lines.into_iter().map(to_line).collect()
}

/// 詳細欄の行数の上限 (本文の行)。この下にタグの行が 1 行付く。
const DETAIL_BODY_LINES: usize = 3;
/// 詳細欄を出す端末の高さの下限 (低い端末では一覧の行を優先する)。
const DETAIL_MIN_HEIGHT: u16 = 16;

/// 選んでいるタスクの全文 (URL も短くしない) と、すべてのタグの行。カードや一覧の行が
/// 切れても、ここで全部読めるようにする。選んでいなければ空。
fn detail_lines(app: &App, theme: Theme, area: Rect) -> Vec<Line<'static>> {
    if area.height < DETAIL_MIN_HEIGHT {
        return Vec::new();
    }
    let Some(selected) = app.selected() else {
        return Vec::new();
    };
    let task = &selected.row.task;
    let width = usize::from(area.width);
    let mut pieces = vec![(
        if task.status == Status::Done { "[x] " } else { "[ ] " }.to_string(),
        theme.dim(),
    )];
    if let Some(p) = task.priority {
        pieces.push((format!("({p}) "), Style::new().add_modifier(Modifier::BOLD)));
    }
    pieces.extend(content_pieces(
        &task.content,
        &[],
        Style::new(),
        Style::new(),
        theme,
        Urls::Full,
    ));
    let mut lines = wrap_pieces(pieces, width, DETAIL_BODY_LINES, Style::new());

    fn value(v: &Option<String>) -> Option<&str> {
        v.as_deref().filter(|v| !v.is_empty())
    }
    let mut tags: Vec<String> = [project_tag(task), context_tag(task)].into_iter().flatten().collect();
    if let Some(due) = value(&task.due) {
        tags.push(due_label(due, app.today()).0);
    }
    for (name, v) in [
        ("wait", &task.wait),
        ("created", &task.created),
        ("completed_at", &task.completed_at),
        ("done", &task.done),
        ("cancelled", &task.cancelled),
    ] {
        if let Some(v) = value(v) {
            tags.push(format!("{name}:{v}"));
        }
    }
    if !tags.is_empty() {
        lines.push(Line::styled(truncate(&tags.join("  "), width), theme.dim()));
    }
    lines
}

/// 番号か矢印で選ぶ小窓。入りきらなければ、選んでいるものが見えるように送る。
fn draw_choice(frame: &mut Frame, title: &str, items: &[String], cursor: usize, theme: Theme, area: Rect) {
    let width = (area.width.saturating_sub(4)).min(100);
    let inner = usize::from(width.saturating_sub(4));
    let height = (items.len() as u16 + 2).min(area.height);
    let visible = usize::from(height.saturating_sub(2)).max(1);
    let lines: Vec<Line> = items
        .iter()
        .enumerate()
        .skip((cursor + 1).saturating_sub(visible))
        .take(visible)
        .map(|(i, text)| {
            let selected = i == cursor;
            let number = if i < 9 { format!("{}", i + 1) } else { " ".to_string() };
            Line::from(vec![
                if selected {
                    Span::styled(GUTTER, theme.accent())
                } else {
                    Span::raw(" ")
                },
                Span::styled(format!("{number} "), theme.key()),
                Span::styled(
                    truncate(text, inner.saturating_sub(3)),
                    if selected {
                        Style::new().add_modifier(Modifier::BOLD)
                    } else {
                        Style::new()
                    },
                ),
            ])
        })
        .collect();
    let popup = Rect {
        x: area.x + (area.width - width) / 2,
        y: area.y + (area.height - height) / 2,
        width,
        height,
    };
    frame.render_widget(Clear, popup);
    frame.render_widget(
        Paragraph::new(lines).block(
            Block::bordered()
                .title(format!(" {title} "))
                .border_style(theme.accent()),
        ),
        popup,
    );
}

/// テンプレート画面。名前・挿入されるタスクの数・尋ねるプレースホルダーを 1 行に並べる。
fn draw_templates(frame: &mut Frame, app: &mut App, theme: Theme, area: Rect) {
    let block = Block::new().borders(Borders::TOP).border_style(theme.dim());
    let inner = block.inner(area);
    frame.render_widget(block, area);
    let height = usize::from(inner.height);
    app.page_height = height;
    app.areas.rows = Some(inner);
    let width = usize::from(inner.width);
    let view = &mut app.templates;
    if view.rows.is_empty() {
        let text = if view.archived {
            "  アーカイブしたテンプレートはありません"
        } else {
            "  テンプレートはありません (a で作る)"
        };
        frame.render_widget(Paragraph::new(Line::styled(text, theme.dim())), inner);
        return;
    }
    view.offset = scroll_into_view(view.offset, view.cursor, view.cursor, view.rows.len(), height);
    let name_width = view.rows.iter().map(|r| r.name.width()).max().unwrap_or(0);
    let lines: Vec<Line> = view
        .rows
        .iter()
        .enumerate()
        .skip(view.offset)
        .take(height)
        .map(|(i, row)| {
            let selected = i == view.cursor;
            let mut text = format!(
                "{}{}  {} task(s)",
                row.name,
                " ".repeat(name_width - row.name.width()),
                row.tasks
            );
            for name in &row.placeholders {
                text.push_str(&format!("  {{{{{name}}}}}"));
            }
            match &row.recurrence {
                Some(Recurrence::Valid { repeat, next }) => {
                    text.push_str(&format!("  repeat: {repeat}"));
                    if let Some(next) = next {
                        text.push_str(&format!(" (next {})", next.format("%Y-%m-%d")));
                    }
                }
                Some(Recurrence::Invalid(error)) => text.push_str(&format!("  recurring: {error}")),
                None => {}
            }
            let style = if selected {
                Style::new().add_modifier(Modifier::BOLD)
            } else {
                Style::new()
            };
            let gutter = if selected {
                Span::styled(GUTTER, theme.accent())
            } else {
                Span::raw(" ")
            };
            Line::from(vec![
                gutter,
                Span::raw(" "),
                Span::styled(truncate(&text, width.saturating_sub(2)), style),
            ])
        })
        .collect();
    frame.render_widget(Paragraph::new(lines), inner);
}

/// プロジェクト画面。進捗のバー (Neovim 版と同じ形)・名前・タイトル・期日を 1 行に並べる。
fn draw_projects(frame: &mut Frame, app: &mut App, theme: Theme, area: Rect) {
    let block = Block::new().borders(Borders::TOP).border_style(theme.dim());
    let inner = block.inner(area);
    frame.render_widget(block, area);
    let height = usize::from(inner.height);
    app.page_height = height;
    app.areas.rows = Some(inner);
    let width = usize::from(inner.width);
    let view = &mut app.projects;
    if view.rows.is_empty() {
        let text = if view.archived {
            "  アーカイブしたプロジェクトはありません"
        } else {
            "  プロジェクトはありません (a で作る)"
        };
        frame.render_widget(Paragraph::new(Line::styled(text, theme.dim())), inner);
        return;
    }
    view.offset = scroll_into_view(view.offset, view.cursor, view.cursor, view.rows.len(), height);
    let lines: Vec<Line> = view
        .rows
        .iter()
        .enumerate()
        .skip(view.offset)
        .take(height)
        .map(|(i, row)| {
            let selected = i == view.cursor;
            let mut text = format!("{}  {}", row.progress.bar(), row.tag);
            match (&row.title, row.has_file) {
                (Some(title), _) => text.push_str(&format!("  {title}")),
                (None, false) => text.push_str("  (ファイルなし)"),
                (None, true) => {}
            }
            if let Some(due) = &row.due {
                text.push_str(&format!("  due:{due}"));
            }
            let style = match (selected, row.has_file) {
                (true, _) => Style::new().add_modifier(Modifier::BOLD),
                (false, false) => theme.dim(),
                (false, true) => Style::new(),
            };
            let gutter = if selected {
                Span::styled(GUTTER, theme.accent())
            } else {
                Span::raw(" ")
            };
            Line::from(vec![
                gutter,
                Span::raw(" "),
                Span::styled(truncate(&text, width.saturating_sub(2)), style),
            ])
        })
        .collect();
    frame.render_widget(Paragraph::new(lines), inner);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn date(s: &str) -> NaiveDate {
        NaiveDate::parse_from_str(s, "%Y-%m-%d").unwrap()
    }

    #[test]
    fn due_labels_match_the_neovim_kanban() {
        let today = date("2026-11-16");
        assert_eq!(
            due_label("2026-11-14", today),
            ("due:2026-11-14 (2日超過)".into(), Urgency::Overdue)
        );
        assert_eq!(
            due_label("2026-11-16", today),
            ("due:2026-11-16 (今日)".into(), Urgency::Today)
        );
        assert_eq!(
            due_label("2026-11-17", today),
            ("due:2026-11-17 (明日)".into(), Urgency::Later)
        );
        assert_eq!(
            due_label("2026-11-20", today),
            ("due:2026-11-20 (4日後)".into(), Urgency::Later)
        );
        assert_eq!(due_label("someday", today), ("due:someday".into(), Urgency::Later));
    }

    #[test]
    fn a_long_input_scrolls_to_keep_the_cursor_visible() {
        assert_eq!(visible_input("abc", 3, 10), ("abc".to_string(), 3));
        assert_eq!(visible_input("abcdefgh", 8, 5), ("efgh".to_string(), 4));
        assert_eq!(visible_input("日本語です", 10, 6), ("です".to_string(), 4));
        // カーソルが先頭寄りなら、末尾を切るだけ。
        assert_eq!(visible_input("abcdefgh", 2, 5), ("abcde".to_string(), 2));
    }

    #[test]
    fn scrolling_keeps_the_selection_visible_without_space_below_the_last_row() {
        // 40 行・高さ 20。上へ移ると選んだ行を先頭に、下へ移ると末尾に出す。見えていれば動かさない。
        assert_eq!(scroll_into_view(10, 5, 5, 40, 20), 5);
        assert_eq!(scroll_into_view(0, 25, 25, 40, 20), 6);
        assert_eq!(scroll_into_view(3, 10, 10, 40, 20), 3);
        // Queue は見出し (8) から選んだタスク (9) までを見せる。
        assert_eq!(scroll_into_view(10, 8, 9, 40, 20), 8);
        // 見出しまで入らないほど低ければ、選んだタスクを優先する。
        assert_eq!(scroll_into_view(10, 8, 9, 40, 1), 9);
        assert_eq!(scroll_into_view(10, 7, 9, 40, 2), 8);
        // 一番下を選んだまま端末を高くしたら、隠れていた上の行を出す。
        assert_eq!(scroll_into_view(20, 39, 39, 40, 45), 0);
        assert_eq!(scroll_into_view(20, 39, 39, 40, 30), 10);
        // 高さが 0 でも、選んだ行より先へは進めず、行数を超えない。
        assert_eq!(scroll_into_view(5, 3, 3, 10, 0), 3);
        assert_eq!(scroll_into_view(5, 9, 9, 10, 0), 5);
    }

    #[test]
    fn wrap_splits_by_display_width() {
        assert_eq!(wrap_plain("abcdef", 4), ["abcd", "ef"]);
        assert_eq!(wrap_plain("日本語", 4), ["日本", "語"]);
        assert_eq!(wrap_plain("", 4), [""]);
    }

    /// `content_pieces` で整えて `fit` で切る (一覧の行と同じ)。
    fn highlighted(
        text: &str,
        ranges: &[std::ops::Range<usize>],
        width: usize,
        base: Style,
        mark: Style,
    ) -> (Vec<Span<'static>>, usize) {
        let pieces = content_pieces(text, ranges, base, mark, Theme { color: false }, Urls::Short);
        fit(pieces, width, base)
    }

    fn plain(lines: &[Line]) -> Vec<String> {
        lines
            .iter()
            .map(|l| l.spans.iter().map(|s| s.content.as_ref()).collect())
            .collect()
    }

    #[test]
    fn wrapping_keeps_two_lines_and_marks_the_cut() {
        let p = |t: &str| vec![(t.to_string(), Style::new())];
        assert_eq!(plain(&wrap_pieces(p("abcdef"), 3, 2, Style::new())), ["abc", "def"]);
        assert_eq!(plain(&wrap_pieces(p("abcdefg"), 3, 2, Style::new())), ["abc", "de…"]);
        assert_eq!(
            plain(&wrap_pieces(
                p("(A) とても長いタスクの本文がここに続く"),
                12,
                2,
                Style::new()
            )),
            ["(A) とても長", "いタスクの…"]
        );
        assert_eq!(plain(&wrap_pieces(p("短い"), 12, 2, Style::new())), ["短い"]);
    }

    #[test]
    fn tags_wrap_between_tags_and_a_tag_wider_than_the_card_breaks_at_its_space() {
        let tags = || ["due:2026-11-20 (4日後)", "+work", "@office"].map(Span::raw).to_vec();
        assert_eq!(plain(&wrap_tags(tags(), 40)), ["due:2026-11-20 (4日後) +work @office"]);
        assert_eq!(
            plain(&wrap_tags(tags(), 24)),
            ["due:2026-11-20 (4日後)", "+work @office"]
        );
        assert_eq!(
            plain(&wrap_tags(tags(), 21)),
            ["due:2026-11-20", "(4日後) +work @office"]
        );
        // 空白の無い部分もなお幅を超えれば、文字の区切りで折り返す。
        assert_eq!(
            plain(&wrap_tags(tags(), 8)),
            ["due:2026", "-11-20", "(4日後)", "+work", "@office"]
        );
    }

    #[test]
    fn a_tag_breaks_before_a_wide_character_that_crosses_the_edge_and_never_leaves_an_empty_line() {
        let tag = || vec![Span::raw("wait:田中")];
        assert_eq!(plain(&wrap_tags(tag(), 6)), ["wait:", "田中"]);
        // 全角の文字より狭くても、1 行に 1 文字ずつ置き、空の行を作らない。
        assert_eq!(plain(&wrap_tags(tag(), 1)), ["w", "a", "i", "t", ":", "田", "中"]);
    }

    #[test]
    fn wrapping_counts_an_emoji_with_a_variation_selector_or_joiners_as_one_wide_character() {
        let widths = |lines: &[Line]| lines.iter().map(Line::width).collect::<Vec<_>>();
        // ⚠️ (U+26A0 と異体字セレクタ) は、端末では幅 2 の 1 文字として描かれる。
        let body = wrap_pieces(vec![("⚠️".repeat(30), Style::new())], 38, usize::MAX, Style::new());
        assert_eq!(widths(&body), [38, 22]);
        assert_eq!(plain(&body).concat(), "⚠️".repeat(30));
        let cut = wrap_pieces(vec![("⚠️".repeat(3), Style::new())], 4, 1, Style::new());
        assert_eq!(plain(&cut), ["⚠️…"]);
        assert_eq!(
            plain(&wrap_tags(vec![Span::raw("wait:⚠️⚠️⚠️")], 8)),
            ["wait:⚠️", "⚠️⚠️"]
        );
        // ZWJ でつないだ家族の絵文字も幅 2 の 1 文字で、途中で割らない。
        let family = "wait:👨\u{200d}👩\u{200d}👧".to_string();
        assert_eq!(plain(&wrap_tags(vec![Span::raw(family.clone())], 8)), [family]);
    }

    #[test]
    fn markdown_in_a_row_is_styled_and_a_match_inside_a_url_marks_the_link() {
        let (base, mark) = (Style::new(), Style::new().add_modifier(Modifier::REVERSED));
        let text = "**重要** [仕様](https://example.com/spec/v2) を読む";
        // 「spec」は URL の中にだけある。見えているリンクの文字を強調する。
        let at = text.find("spec").unwrap();
        let (spans, _) = highlighted(text, &[std::ops::Range { start: at, end: at + 4 }], 40, base, mark);
        let parts: Vec<(String, bool, bool)> = spans
            .iter()
            .map(|s| {
                (
                    s.content.to_string(),
                    s.style.add_modifier.contains(Modifier::BOLD),
                    s.style.add_modifier.contains(Modifier::REVERSED),
                )
            })
            .collect();
        assert_eq!(
            parts,
            [
                ("重要".to_string(), true, false),
                (" ".to_string(), false, false),
                ("仕様".to_string(), false, true),
                (" を読む".to_string(), false, false),
            ]
        );
    }

    #[test]
    fn highlights_are_cut_with_the_content_and_the_ellipsis_is_not_marked() {
        use std::ops::Range;

        let (base, mark) = (Style::new(), Style::new().add_modifier(Modifier::UNDERLINED));
        let text = "会議の資料を作る";
        // 「資料」は 6〜12 バイト目。幅 9 では「会議の資…」になる。
        let (spans, width) = highlighted(text, &[Range { start: 9, end: 15 }], 9, base, mark);
        let parts: Vec<(String, bool)> = spans.iter().map(|s| (s.content.to_string(), s.style == mark)).collect();
        assert_eq!(
            parts,
            [
                ("会議の".to_string(), false),
                ("資".to_string(), true),
                ("…".to_string(), false)
            ]
        );
        assert_eq!(width, 9);
        // 当たった部分が切った先だけにあれば、強調は出ない。
        let (spans, _) = highlighted(text, &[Range { start: 18, end: 24 }], 9, base, mark);
        assert!(spans.iter().all(|s| s.style == base));
        // 入りきれば切らない。
        let (spans, width) = highlighted("abc", &[Range { start: 1, end: 2 }], 10, base, mark);
        assert_eq!(spans.len(), 3);
        assert_eq!(width, 3);
    }

    #[test]
    fn truncate_counts_display_width() {
        assert_eq!(truncate("abc", 3), "abc");
        assert_eq!(truncate("abcd", 3), "ab…");
        assert_eq!(truncate("日本語", 5), "日本…");
        assert_eq!(truncate("日本語", 4), "日…");
    }
}
