//! TUI の状態とキー操作。
//!
//! 描画 (`draw.rs`) と端末 (`mod.rs`) から切り離してあり、画面を通さずに確かめられる。
//!
//! メモリ上のタスクは表示のためだけに持ち、書き戻さない。操作はロックを取ってからファイルを
//! 読み直し、タスクのキーで探して書く (CLI と同じ `ops`)。表示が古くても他のツールの変更を潰さない。

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::{Duration, Instant};

use anyhow::Result;
use chrono::NaiveDate;
use gtodo_core::atomic::WriteError;
use gtodo_core::config::{Platform, ProcessEnv};
use gtodo_core::document::Document;
use gtodo_core::input;
use gtodo_core::key::task_key;
use gtodo_core::lock::Lock;
use gtodo_core::logic::due::DueOutcome;
use gtodo_core::ops::{
    self, Destination, EditTarget, EditedError, Moved, ProjectError, SplitProject, TemplateError, Wait,
};
use gtodo_core::project;
use gtodo_core::recurring;
use gtodo_core::search::Query;
use gtodo_core::sections::{SectionKey, SectionNames};
use gtodo_core::split;
use gtodo_core::state::State;
use gtodo_core::store::{self, DataDir, FileKind, RawFile, Stamp};
use gtodo_core::task::{Status, Task};
use gtodo_core::template;
use gtodo_core::view::{self, SEARCH_FILES, entries};
use ratatui::crossterm::event::{KeyCode, KeyEvent, MouseButton, MouseEvent, MouseEventKind};
use ratatui::layout::{Position, Rect};

use super::calendar::{self, CalendarView};
use super::complete::{Candidates, Completion};
use super::editor::Editor;
use super::form::{Form, Outcome, Submit};
use super::input::{Edit, LineInput};
use super::kanban::{self, KanbanView};
use super::keymap::{Action, Fed, Key, Keymap, TAB_COUNT};
use super::markdown;
use super::projects::{self, ProjectsView};
use super::queue;
use super::search::{self, SearchView};
use super::templates::{self, TemplatesView};
use crate::commands::{add, edit, move_task};
use crate::filters::{self, Filter};
use crate::render::context_name;
use crate::workspace::Workspace;
use crate::writing;

/// 一覧のタブ。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tab {
    Inbox,
    Section(SectionKey),
    Done,
    Cancelled,
}

pub const TABS: [Tab; TAB_COUNT] = [
    Tab::Inbox,
    Tab::Section(SectionKey::Today),
    Tab::Section(SectionKey::Next),
    Tab::Section(SectionKey::Waiting),
    Tab::Section(SectionKey::Someday),
    Tab::Done,
    Tab::Cancelled,
];

/// 起動したときに開くタブ (Today)。
const START_TAB: usize = 1;

/// Done のタブの位置 (done.md のタスクを、プロジェクトの進捗を数えるのに使う)。
const DONE_TAB: usize = 5;

/// 続けて押したクリックを、ダブルクリックとみなす間隔 (Windows の既定と同じ)。
const DOUBLE_CLICK: Duration = Duration::from_millis(500);
/// ホイールの 1 目盛りで選択を動かす行数 (カンバンでは 1 枚)。
const WHEEL_ROWS: isize = 3;

impl Tab {
    pub fn file(self) -> FileKind {
        match self {
            Tab::Inbox => FileKind::Inbox,
            Tab::Section(_) => FileKind::Todo,
            Tab::Done => FileKind::Done,
            Tab::Cancelled => FileKind::Cancelled,
        }
    }

    /// タスクを操作できるか。done.md・cancelled.md は見るだけ (CLI も操作しない)。
    pub fn writable(self) -> bool {
        matches!(self, Tab::Inbox | Tab::Section(_))
    }

    pub fn label(self, names: &SectionNames) -> &str {
        match self {
            Tab::Inbox => "Inbox",
            Tab::Section(key) => names.name(key),
            Tab::Done => "Done",
            Tab::Cancelled => "Cancelled",
        }
    }
}

/// 一覧の 1 行。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Row {
    /// 操作のときにタスクを探すキー (ID、無ければ行の内容から作った一時キー)。
    pub key: String,
    /// 一覧のタブと検索で同じタスクを共有する (数万件を二重に持たないため)。
    pub task: Rc<Task>,
}

#[derive(Debug, Clone, Default)]
pub struct TabView {
    pub rows: Vec<Row>,
    pub cursor: usize,
    /// 表示している最初の行。
    pub offset: usize,
}

impl TabView {
    pub fn selected(&self) -> Option<&Row> {
        self.rows.get(self.cursor)
    }

    fn select_key(&mut self, key: &str) -> bool {
        match self.rows.iter().position(|r| r.key == key) {
            Some(i) => {
                self.cursor = i;
                true
            }
            None => false,
        }
    }

    fn clamp(&mut self) {
        self.cursor = self.cursor.min(self.rows.len().saturating_sub(1));
    }
}

/// キー入力の受け先。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Mode {
    Normal,
    Help,
    /// Waiting へ移す前に待ち先を尋ねている。
    WaitInput {
        row: Box<Row>,
        input: LineInput,
        /// 使われている待ち先の補完。
        completion: Completion,
    },
    /// キャンセルしてよいか尋ねている。
    ConfirmCancel {
        key: String,
        content: String,
    },
    /// 追加・編集のフォーム。
    Form(Box<Form>),
    /// 新しいプロジェクト・テンプレートの名前を尋ねている。
    NewName {
        kind: NewKind,
        input: LineInput,
    },
    /// 分割する前に、サブタスクのプロジェクトを尋ねている (初期値は元のタスクのプロジェクト)。
    SplitProject {
        row: Box<Row>,
        input: LineInput,
        completion: Completion,
    },
    /// テンプレートを挿入する前に、プレースホルダーの値と基準日を 1 つずつ尋ねている。
    InsertTemplate(Box<InsertTemplate>),
    /// 開くリンクを選んでいる (リンクが複数あるとき)。
    ChooseLink {
        links: Vec<String>,
        cursor: usize,
    },
    /// 保存した検索条件を選んでいる。
    ChooseFilter {
        filters: Vec<Filter>,
        cursor: usize,
    },
    /// `$EDITOR` で編集した内容が保存時の検証に通らず、もう一度編集するか尋ねている。
    FixEdit {
        /// データディレクトリからの相対パス (`todo.md`・`projects/site.md`)。
        name: String,
        problems: Vec<String>,
    },
}

/// 名前を尋ねて作るもの。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NewKind {
    Project,
    Template,
    /// 今の検索語を保存する条件。
    Filter,
}

/// テンプレートの挿入で尋ねていること。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InsertTemplate {
    pub name: String,
    lines: Vec<String>,
    /// 尋ねるプレースホルダー (現れた順)。
    pub placeholders: Vec<String>,
    /// 答えた値 (`placeholders` の前から順に)。すべて答えたら基準日を尋ねる。
    values: Vec<String>,
    /// フロントマターの `values:` に書いた値。尋ねるときの初期値にする (Neovim 版と同じ)。
    defaults: BTreeMap<String, String>,
    /// `{{project}}`・`{{context}}` を尋ねるときの候補。
    candidates: Candidates,
    pub input: LineInput,
    pub completion: Completion,
}

impl InsertTemplate {
    /// 今尋ねているプレースホルダー。`None` なら基準日を尋ねている。
    pub fn asking(&self) -> Option<&str> {
        self.placeholders.get(self.values.len()).map(String::as_str)
    }

    /// 次に尋ねることの入力欄を用意する (プレースホルダーなら `values:` の値、基準日なら `today` を初めから入れる)。
    /// `{{project}}`・`{{context}}` には使われているタグを補完する。
    fn ask_next(&mut self) {
        let (input, completion) = match self.asking() {
            Some(name) => (
                LineInput::new(self.defaults.get(name).map(String::as_str).unwrap_or_default()),
                match name {
                    "project" => self.candidates.project(),
                    "context" => self.candidates.context(),
                    _ => Completion::default(),
                },
            ),
            None => (LineInput::new("today"), Completion::default()),
        };
        self.input = input;
        self.completion = completion;
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Level {
    Info,
    Warning,
    Error,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Message {
    pub level: Level,
    pub text: String,
}

/// Waiting のタスクの期日が何日後までなら知らせるか (Neovim 版の `waiting_warning_days` の既定)。
const WAITING_WARNING_DAYS: u64 = 2;

/// 操作のときにロックが空くまで待つ時間。待つ間は画面が止まるため、CLI (2 秒) より短くする。
/// Neovim 版の自動処理がロックを持つのは数ミリ秒で、取れなければもう一度押せばよい。
const LOCK_WAIT: Duration = Duration::from_millis(300);

/// リンクを開く関数。
pub type Opener = Box<dyn Fn(&str) -> std::io::Result<()>>;

/// ファイル (と 1 始まりの行) をエディタで開き、閉じるまで待つ関数。エディタが正常に終わったかを返す。
pub type EditorRunner = Box<dyn Fn(&Path, Option<usize>) -> std::io::Result<bool>>;

/// `$EDITOR` で編集しているファイルのコピー。
///
/// 本物のファイルではなく一時ディレクトリのコピーを開く。そのまま開くと、エディタが保存した時点で
/// 書かれてしまい、Neovim 版の保存時の検証で止めることも、編集している間に Neovim 版などが書いた
/// 変更を潰さないよう確かめることもできないため。閉じた後に検証し、読んだときの状態と照らして書き戻す。
struct EditSession {
    purpose: Purpose,
    /// コピーを置いた一時ディレクトリ。セッションを捨てると一緒に消える。
    dir: tempfile::TempDir,
    copy: PathBuf,
    line: Option<usize>,
}

/// エディタで何を書いているか。
enum Purpose {
    /// データディレクトリのファイルのコピー。
    File {
        target: EditTarget,
        /// 編集を始めたときに読んだ内容と状態。
        original: RawFile,
    },
    /// 分割するタスクのサブタスク (Neovim 版のスクラッチバッファの代わり)。
    Split { key: String, project: SplitProject },
}

impl EditSession {
    /// 知らせに出す名前。
    fn name(&self) -> String {
        match &self.purpose {
            Purpose::File { target, .. } => target.name(),
            Purpose::Split { .. } => "the subtasks".to_string(),
        }
    }

    /// コピーを残す (書き戻せなかったときに、編集した内容を失わないため)。残した場所を返す。
    fn keep(self) -> PathBuf {
        let name = self.copy.file_name().map(|n| n.to_os_string()).unwrap_or_default();
        self.dir.keep().join(name)
    }
}

/// 今の画面。Queue は一覧から開く全画面で、`Esc` で一覧へ戻る。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Screen {
    List,
    Queue,
    Search,
    Kanban,
    Calendar,
    Projects,
    Templates,
}

/// Queue の状態。
#[derive(Debug, Clone, Default)]
pub struct QueueView {
    /// 待ち先別 (偽なら期日別)。
    pub wait: bool,
    pub lines: Vec<queue::Line>,
    /// 選んでいるタスク (タスクの行だけを数えた位置)。
    pub cursor: usize,
    /// 表示している最初の行 (見出しも数える)。
    pub offset: usize,
}

impl QueueView {
    /// タスクの行と、その行の位置。
    pub fn items(&self) -> impl Iterator<Item = (usize, &queue::Item)> {
        self.lines.iter().enumerate().filter_map(|(i, l)| match l {
            queue::Line::Item(item) => Some((i, item.as_ref())),
            _ => None,
        })
    }

    pub fn selected(&self) -> Option<&queue::Item> {
        self.items().nth(self.cursor).map(|(_, item)| item)
    }

    pub fn len(&self) -> usize {
        self.items().count()
    }

    fn select_key(&mut self, key: &str) -> bool {
        let found = self.items().position(|(_, item)| item.row.key == key);
        if let Some(i) = found {
            self.cursor = i;
        }
        found.is_some()
    }
}

/// 最後に描いた画面で、マウスで指せる場所。描くたびに作り直す。
#[derive(Debug, Clone, Default)]
pub struct Areas {
    /// 一覧のタブと、その番号。
    pub tabs: Vec<(Rect, usize)>,
    /// 行を並べた場所 (一覧・Queue・検索の結果・プロジェクト・テンプレート)。一番上は表示している最初の行。
    pub rows: Option<Rect>,
    /// 検索の入力欄。
    pub search_input: Option<Rect>,
    /// カンバンの列 (見出しを含む) と、その位置。
    pub columns: Vec<(Rect, usize)>,
    /// カンバンの 1 行目に名前だけを出した列 (左右に送った列) と、その位置。
    pub column_names: Vec<(Rect, usize)>,
    /// カンバンのカードと、その列・列の中の位置。
    pub cards: Vec<(Rect, usize, usize)>,
    /// カレンダーの日と、その日付。
    pub days: Vec<(Rect, NaiveDate)>,
}

/// カンバンでマウスのボタンを押したまま動かしているカード。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Drag {
    /// 持ち上げたカードの列。
    pub from: usize,
    /// 持ち上げたカードのタスクのキー (離すまでにファイルが読み直されても探し直せるように)。
    pub key: String,
    /// ポインタの下にある列 (列の外なら `None`)。
    pub over: Option<usize>,
    /// 押してからポインタを動かした (クリックしただけのときに、最下段を切り替えないため)。
    pub moved: bool,
}

impl Drag {
    /// カードを落とすと移る列。持ち上げた列の上や列の外にあるときは `None`。
    /// Done の列のカードは動かさない (未完了に戻すのは x。セクションの列へ落とすと、未完了に戻すのと
    /// 別のセクションへ移すのを 1 度にすることになる)。
    pub fn target(&self) -> Option<usize> {
        self.over
            .filter(|&column| column != self.from && self.from != kanban::DONE)
    }
}

/// マウスで指したもの。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Spot {
    Tab(usize),
    /// 今の画面で選べる行 (Queue ではタスクの行だけを数えた位置)。
    Row(usize),
    SearchInput,
    Column(usize),
    /// カンバンの 1 行目に名前だけを出した列。
    ColumnName(usize),
    /// カンバンのカード (列, 列の中の位置)。
    Card(usize, usize),
    /// カレンダーの日。
    Day(NaiveDate),
}

/// 選んでいるタスクと、それがどこにあるか。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Selected<'a> {
    pub row: &'a Row,
    pub file: FileKind,
    /// todo.md の管理対象のセクションにあれば、そのキー。
    pub section: Option<SectionKey>,
}

impl Selected<'_> {
    /// 操作できるか (done.md・cancelled.md は見るだけ)。
    pub fn writable(&self) -> bool {
        matches!(self.file, FileKind::Inbox | FileKind::Todo)
    }
}

/// 見張るファイル。順番は [`App::stamps`] の添字。
const WATCHED_DOCS: [FileKind; 4] = [FileKind::Inbox, FileKind::Todo, FileKind::Done, FileKind::Cancelled];
const SETTINGS: usize = 4;
const STATE: usize = 5;
const WATCHED: usize = 6;

pub struct App {
    pub ws: Workspace,
    pub keymap: Keymap,
    pub tabs: Vec<TabView>,
    pub current: usize,
    pub screen: Screen,
    pub queue: QueueView,
    pub search: SearchView,
    pub kanban: KanbanView,
    pub calendar: CalendarView,
    pub projects: ProjectsView,
    pub templates: TemplatesView,
    pub mode: Mode,
    /// 押しかけのキー列 (`g` の後など)。
    pub pending: Vec<Key>,
    pub messages: Vec<Message>,
    /// 一覧に表示できる行数。描画のたびに更新する (半ページ・1 ページの移動に使う)。
    pub page_height: usize,
    /// ヘルプの表示位置。描画するときに入りきる範囲へ収める。
    pub help_scroll: usize,
    /// 最後に描いた画面で、マウスで指せる場所 (描画が書く)。
    pub areas: Areas,
    /// 最後に行かカードをクリックした時刻と位置 (ダブルクリックを見分けるため)。
    last_click: Option<(Instant, Position)>,
    /// カンバンで持ち上げているカード。
    pub drag: Option<Drag>,
    data_dir: PathBuf,
    /// 保存した検索条件のファイル (`filters.toml`)。
    filters_path: Option<PathBuf>,
    /// リンクを開く (テストでは差し替えて、開いたものを記録する)。
    opener: Opener,
    /// ファイルをエディタで開く (テストでは差し替えて、編集したことにする)。
    editor: EditorRunner,
    /// 知らせに出すエディタの名前。
    editor_name: String,
    /// `$EDITOR` で編集しているファイル (もう一度編集するかを尋ねている間も持つ)。
    edit: Option<EditSession>,
    /// [`App::run_editor`] でエディタを開く。端末を明け渡す必要があるので、呼ぶのは `mod.rs`。
    editor_requested: bool,
    /// 書き戻せずに残した編集のコピー。終了した後にも標準エラーへ知らせる (画面の知らせは消えるため)。
    kept_copies: Vec<PathBuf>,
    /// 今日の日付を返す (テストでは日付を差し替える)。
    clock: Box<dyn Fn() -> NaiveDate>,
    today: NaiveDate,
    /// 最後に設定を開こうとしたときの日付。開けなかったときに毎回開き直さないため。
    opened_date: NaiveDate,
    quit: bool,
    /// 最後に読んだときの各ファイルの状態。`None` はまだ読んでいない。
    stamps: [Option<Option<Stamp>>; WATCHED],
    /// gtodo.json などが読めず、前の設定のまま表示している理由。直るまで書き込まない。
    config_error: Option<String>,
    rollover_pending: bool,
    /// 表示した設定の警告。読み直すたびに同じ警告を出さないため。
    seen_warnings: HashSet<String>,
    /// 期日が来ても inbox.md に残っているタスクを知らせた (日次の整理が警告した場合を含む) 日。
    inbox_noticed: Option<NaiveDate>,
    /// 期日の近い Waiting のタスクとして知らせたタスク (本文と期日) と、その日。同じタスクを何度も知らせないため。
    waiting_noticed: (Option<NaiveDate>, HashSet<String>),
    /// Queue を開いていない間に inbox.md・todo.md が変わり、作り直しが要る。
    queue_stale: bool,
    /// 検索を開いていない間に対象のファイルが変わり、絞り込み直しが要る。
    search_stale: bool,
    /// カンバンを開いていない間に todo.md・done.md が変わり、作り直しが要る。
    kanban_stale: bool,
    /// カレンダーを開いていない間に inbox.md・todo.md が変わり、作り直しが要る。
    calendar_stale: bool,
    /// inbox.md・todo.md・done.md が変わり、プロジェクトの進捗を数え直す必要がある。
    projects_stale: bool,
    /// Queue とカレンダーを作るために持っておく、最後に読んだ inbox.md と todo.md。
    inbox_doc: Document,
    todo_doc: Document,
}

impl App {
    /// `data_dir` を開く。開けなければ (ディレクトリが無い・gtodo.json が壊れているなど) エラー。
    /// 起動時の日次ロールオーバーも試みる (ロックが取れなければ次の [`App::tick`] でやり直す)。
    pub fn new(
        data_dir: PathBuf,
        clock: Box<dyn Fn() -> NaiveDate>,
        keymap: Keymap,
        warnings: Vec<String>,
    ) -> Result<App> {
        let mut warnings = warnings;
        let today = clock();
        // 読む前に取る。読んでいる間に書き換えられても、次の確認で読み直せる。
        let dir = DataDir::new(data_dir.clone());
        let config_stamps = [stamp(&dir.settings_file()), stamp(&dir.state_file())];
        let ws = Workspace::open(data_dir.clone(), today, &mut |m| warnings.push(m))?;
        let editor = Editor::from_env(&ProcessEnv, Platform::current());
        let editor_name = editor.name().to_string();
        let mut stamps = [None; WATCHED];
        stamps[SETTINGS] = Some(config_stamps[0]);
        stamps[STATE] = Some(config_stamps[1]);
        let mut app = App {
            ws,
            keymap,
            tabs: vec![TabView::default(); TAB_COUNT],
            current: START_TAB,
            screen: Screen::List,
            queue: QueueView::default(),
            search: SearchView::default(),
            kanban: KanbanView::default(),
            calendar: CalendarView::default(),
            projects: ProjectsView::default(),
            templates: TemplatesView::default(),
            mode: Mode::Normal,
            pending: Vec::new(),
            messages: Vec::new(),
            page_height: 10,
            help_scroll: 0,
            areas: Areas::default(),
            last_click: None,
            drag: None,
            data_dir,
            filters_path: None,
            opener: Box::new(|url| open::that_detached(url)),
            editor: Box::new(move |file, line| editor.command(file, line).status().map(|s| s.success())),
            editor_name,
            edit: None,
            editor_requested: false,
            kept_copies: Vec::new(),
            clock,
            today,
            opened_date: today,
            quit: false,
            stamps,
            config_error: None,
            rollover_pending: true,
            seen_warnings: HashSet::new(),
            inbox_noticed: None,
            waiting_noticed: (None, HashSet::new()),
            queue_stale: true,
            search_stale: true,
            kanban_stale: true,
            calendar_stale: true,
            projects_stale: true,
            inbox_doc: Document::default(),
            todo_doc: Document::default(),
        };
        for w in warnings {
            app.config_warning(w);
        }
        app.reload();
        app.try_rollover();
        app.notice_inbox_due();
        app.notice_waiting_due();
        Ok(app)
    }

    /// 保存した検索条件のファイルの場所を決める。
    pub fn set_filters_path(&mut self, path: Option<PathBuf>) {
        self.filters_path = path;
    }

    /// リンクを開く方法を差し替える (テスト用)。
    #[cfg(test)]
    pub fn set_opener(&mut self, opener: Opener) {
        self.opener = opener;
    }

    /// エディタを差し替える (テスト用)。
    #[cfg(test)]
    pub fn set_editor(&mut self, editor: EditorRunner) {
        self.editor = editor;
    }

    pub fn should_quit(&self) -> bool {
        self.quit
    }

    /// 書き戻せずに残した編集のコピー。終わるときに呼ぶ。編集の途中 (検証に通らず尋ねている間に
    /// `Ctrl-c` で終えたときなど) のものもコピーを残して返す (編集した内容を黙って消さないため)。
    pub fn finish(&mut self) -> Vec<PathBuf> {
        if let Some(session) = self.edit.take() {
            self.kept_copies.push(session.keep());
        }
        std::mem::take(&mut self.kept_copies)
    }

    pub fn tab(&self) -> Tab {
        TABS[self.current]
    }

    pub fn view(&self) -> &TabView {
        &self.tabs[self.current]
    }

    pub fn view_mut(&mut self) -> &mut TabView {
        &mut self.tabs[self.current]
    }

    pub fn today(&self) -> NaiveDate {
        self.today
    }

    /// 定期的な確認 (1 秒ごと)。日付が変わっていれば日次ロールオーバーを行い、
    /// ファイルが変わっていれば読み直す。
    pub fn tick(&mut self) {
        self.check_date();
        if let Mode::Form(form) = &mut self.mode {
            form.set_today(self.today);
        }
        if self.rollover_pending {
            self.try_rollover();
        }
        self.reload();
        self.notice_inbox_due();
        self.notice_waiting_due();
        if self.screen == Screen::Projects
            && (self.projects_stale || self.projects.signature != projects::signature(&self.projects_dir()))
        {
            self.refresh_projects();
        }
        if self.screen == Screen::Templates && self.templates.signature != projects::signature(&self.templates_dir()) {
            self.refresh_templates();
        }
    }

    /// 期日が近い (2 日後まで。過ぎたものを含む) Waiting のタスクを知らせる (Neovim 版の警告と同じ条件と文言)。
    /// 起動したとき・日付が変わったときと、まだ知らせていないタスクが加わったときに、該当するものをすべて出す。
    ///
    /// Neovim 版は 1 時間ごとに知らせ直すが、TUI の知らせは次のキー操作まで残るので、新しく該当したときだけにする。
    fn notice_waiting_due(&mut self) {
        let (day, noticed) = &mut self.waiting_noticed;
        if *day != Some(self.today) {
            *day = Some(self.today);
            noticed.clear();
        }
        let soon = view::waiting_due_soon(&self.todo_doc, &self.ws.names, self.today, WAITING_WARNING_DAYS);
        // タスクのキーではなく本文と期日で覚える。ID の無いタスクは、Neovim 版が ID を付けるとキーが変わり、
        // 同じタスクを知らせ直してしまうため。期日を変えたときは知らせ直す。
        let keys: Vec<String> = soon
            .iter()
            .map(|e| format!("{}\0{}", e.task().content, e.task().due.as_deref().unwrap_or_default()))
            .collect();
        if keys.iter().all(|k| noticed.contains(k)) {
            return;
        }
        noticed.extend(keys);
        let lines: Vec<String> = soon
            .iter()
            .map(|e| {
                format!(
                    "- {} (due: {})",
                    e.task().content,
                    e.task().due.as_deref().unwrap_or_default()
                )
            })
            .collect();
        self.message(Level::Warning, format!("Waiting tasks due soon:\n{}", lines.join("\n")));
    }

    /// `auto_move_inbox_to_today` が偽のとき、期日が来ても inbox.md に残っているタスクを知らせる。
    /// 1 日に 1 回 (起動したときと日付が変わったとき)、その日の日次の整理が済んでから確かめる。
    /// 日次の整理が同じタスクを警告していれば重ねない。
    fn notice_inbox_due(&mut self) {
        if self.ws.auto_move_inbox_to_today || self.rollover_pending || self.inbox_noticed == Some(self.today) {
            return;
        }
        self.inbox_noticed = Some(self.today);
        let count = queue::due_in_inbox(&self.inbox_doc, self.today);
        if count > 0 {
            let queue = self.keymap.label(Action::OpenQueue).unwrap_or_default();
            self.message(
                Level::Info,
                format!(
                    "{count} task(s) in inbox.md are due; they stay there because auto_move_inbox_to_today is off ({queue} to see them)"
                ),
            );
        }
    }

    /// 日付が変わっていれば、新しい日付で設定を開き直す (日次ロールオーバーは次の確認か、
    /// 書き込む前の準備で行う)。前の日付のままだと、その日の整理は済んでいると判定されて
    /// 何もせず、完了日なども前の日付になる。
    fn check_date(&mut self) {
        let today = (self.clock)();
        if today != self.today {
            self.today = today;
            self.rollover_pending = true;
            self.reload();
        }
    }

    pub fn handle_key(&mut self, event: KeyEvent) {
        // キーで選択を変えた後のクリックを、その前のクリックと続けてダブルクリックにしない。
        self.last_click = None;
        self.drag = None;
        let key = Key::from_event(&event);
        // 端末の生の入力では SIGINT が来ないため、Ctrl-c はどこでも終了にする。
        if key.ctrl && key.code == KeyCode::Char('c') {
            self.quit = true;
            return;
        }
        match self.mode {
            Mode::Normal => {}
            Mode::Help => return self.handle_help(key),
            Mode::WaitInput { .. } => return self.handle_wait_input(key),
            Mode::ConfirmCancel { .. } => return self.handle_confirm_cancel(key),
            Mode::Form(_) => return self.handle_form(key),
            Mode::ChooseLink { .. } => return self.handle_choose_link(key),
            Mode::ChooseFilter { .. } => return self.handle_choose_filter(key),
            Mode::FixEdit { .. } => return self.handle_fix_edit(key),
            Mode::NewName { .. } => return self.handle_new_name(key),
            Mode::InsertTemplate(_) => return self.handle_insert_template(key),
            Mode::SplitProject { .. } => return self.handle_split_project(key),
        }
        if self.screen == Screen::Search && self.search.typing {
            return self.handle_search_input(key);
        }
        if key.code == KeyCode::Esc && !key.ctrl && !key.alt {
            // 押しかけのキーがあれば取り消し、無ければ Queue などから一覧へ戻る。知らせはどちらでも消す。
            // 終了はしない (終了は q)。
            if self.pending.is_empty() {
                self.screen = Screen::List;
            }
            self.pending.clear();
            self.messages.clear();
            return;
        }
        if let Fed::Action(action) = self.keymap.feed(&mut self.pending, key) {
            self.messages.clear();
            self.perform(action);
        }
    }

    pub fn handle_paste(&mut self, text: &str) {
        match &mut self.mode {
            Mode::WaitInput { input, completion, .. } | Mode::SplitProject { input, completion, .. } => {
                completion.paste(input, text)
            }
            Mode::NewName { input, .. } => input.paste(text),
            Mode::InsertTemplate(insert) => insert.completion.paste(&mut insert.input, text),
            Mode::Form(form) => form.paste(text),
            Mode::Normal if self.screen == Screen::Search && self.search.typing => {
                self.search.input.paste(text);
                self.search.run(false, self.today);
            }
            _ => {}
        }
    }

    /// マウスの操作。クリックで選び、行やカードのダブルクリックは `Enter` と同じ。ホイールでは選択を動かす
    /// (カンバンではポインタの下の列を選んで 1 枚、カレンダーでは 1 週。描くときに選んでいる行が見えるよう表示をずらすので、
    /// 選択と別に表示だけを動かすことはしない)。ヘルプはホイールでスクロールし、クリックで閉じる。
    /// カンバンでは、カードを押したまま別の列まで動かして離すと、キーで移すときと同じ動作をする。
    /// 入力欄・確認・フォームを開いている間は使わない (キーで確定・取り消す)。
    pub fn handle_mouse(&mut self, event: MouseEvent, now: Instant) {
        let at = Position::new(event.column, event.row);
        let wheel: isize = match event.kind {
            MouseEventKind::Down(MouseButton::Left) => 0,
            MouseEventKind::ScrollDown => 1,
            MouseEventKind::ScrollUp => -1,
            MouseEventKind::Drag(MouseButton::Left) => return self.drag_over(at),
            MouseEventKind::Up(MouseButton::Left) => return self.drop_card(),
            _ => return,
        };
        match self.mode {
            Mode::Normal => {}
            Mode::Help if wheel == 0 => {
                self.mode = Mode::Normal;
                self.help_scroll = 0;
                self.pending.clear();
                return;
            }
            Mode::Help => {
                self.help_scroll = self.help_scroll.saturating_add_signed(wheel * WHEEL_ROWS);
                return;
            }
            _ => return,
        }
        self.pending.clear();
        self.messages.clear();
        if wheel == 0 {
            self.click(at, now);
            return;
        }
        self.last_click = None;
        if self.screen == Screen::Kanban {
            // 1 行目の列名は受けない。選ぶと列を左右に送り直すので、ポインタの下の名前が変わり、
            // 回すたびに 2 つの列を行き来する。
            if let Some(Spot::Card(column, _) | Spot::Column(column)) = self.spot_at(at) {
                self.kanban.focus = column;
                self.move_cursor(wheel);
            }
        } else if self.screen == Screen::Calendar {
            self.calendar.shift_days(7 * wheel as i64);
        } else {
            self.move_cursor(wheel * WHEEL_ROWS);
        }
    }

    fn click(&mut self, at: Position, now: Instant) {
        // 前に持ち上げたカードは忘れる (端末の外で離すと、離したことが届かないため)。
        self.drag = None;
        // 2 回目は、押した場所にあるものを引き直さずに、1 回目で選んだものを開く。1 回目の後の描き直しで
        // 行がずれる (詳細欄の高さ・知らせの欄・Queue の見出しが変わる) と、同じ位置に別の行が来るため。
        // 開いた後は記録を消す (3 回目のクリックを、もう一度のダブルクリックにしない)。
        if self
            .last_click
            .take()
            .is_some_and(|(t, place)| place == at && now.duration_since(t) <= DOUBLE_CLICK)
        {
            self.perform(Action::Open);
            return;
        }
        let Some(spot) = self.spot_at(at) else {
            return;
        };
        match spot {
            Spot::Tab(i) => self.perform(Action::GoTab(i)),
            Spot::SearchInput => self.search.typing = true,
            Spot::Column(column) | Spot::ColumnName(column) => self.kanban.focus = column,
            Spot::Day(date) => self.calendar.date = date,
            Spot::Card(column, i) => {
                self.kanban.focus = column;
                self.kanban.cursors[column] = i;
                self.drag = self.kanban.selected().map(|card| Drag {
                    from: column,
                    key: card.row.key.clone(),
                    over: Some(column),
                    moved: false,
                });
            }
            Spot::Row(i) => match self.screen {
                Screen::List => self.view_mut().cursor = i,
                Screen::Queue => self.queue.cursor = i,
                Screen::Search => {
                    self.search.cursor = i;
                    self.search.typing = false;
                }
                Screen::Projects => self.projects.cursor = i,
                Screen::Templates => self.templates.cursor = i,
                Screen::Kanban | Screen::Calendar => {}
            },
        }
        if matches!(spot, Spot::Row(_) | Spot::Card(..)) {
            self.last_click = Some((now, at));
        }
    }

    /// カードを持ち上げている間、ポインタの下の列を覚える (最下段に、離したときに起きることを出す)。
    fn drag_over(&mut self, at: Position) {
        if self.drag.is_none() {
            return;
        }
        let over = match self.spot_at(at) {
            Some(Spot::Card(column, _) | Spot::Column(column) | Spot::ColumnName(column)) => Some(column),
            _ => None,
        };
        if let Some(drag) = &mut self.drag {
            drag.over = over;
            drag.moved = true;
        }
        // 持ち上げるために押したことを、ダブルクリックの 1 回目に数えない。数えると、落とした直後に元の
        // 場所を押したとき、そこへ来た別のカードを開く。
        self.last_click = None;
    }

    /// 持ち上げたカードを、ポインタの下の列へ移す。同じ列や列の外で離したら何もしない。
    fn drop_card(&mut self) {
        let Some(drag) = self.drag.take() else {
            return;
        };
        let Some(to) = drag.target() else {
            return;
        };
        // 持ち上げてからファイルが読み直されて、カードの位置が変わっていることがある。
        self.kanban.focus = drag.from;
        if !self.kanban.select_key(&drag.key) {
            return self.message(
                Level::Warning,
                "the card was changed by another program while it was dragged".to_string(),
            );
        }
        self.perform(kanban::drop_action(to));
    }

    /// カードを落とすと移る列 (持ち上げた列の上や、列の外にあるときは `None`)。
    pub fn drop_target(&self) -> Option<usize> {
        self.drag.as_ref()?.target()
    }

    /// 最後に描いた画面で `at` にあるもの。
    fn spot_at(&self, at: Position) -> Option<Spot> {
        let areas = &self.areas;
        // カードは列の中にあるので、先に探す。
        if let Some(&(_, column, i)) = areas.cards.iter().find(|(r, ..)| r.contains(at)) {
            return Some(Spot::Card(column, i));
        }
        if let Some(&(_, column)) = areas.columns.iter().find(|(r, _)| r.contains(at)) {
            return Some(Spot::Column(column));
        }
        if let Some(&(_, column)) = areas.column_names.iter().find(|(r, _)| r.contains(at)) {
            return Some(Spot::ColumnName(column));
        }
        if let Some(&(_, i)) = areas.tabs.iter().find(|(r, _)| r.contains(at)) {
            return Some(Spot::Tab(i));
        }
        if areas.search_input.is_some_and(|r| r.contains(at)) {
            return Some(Spot::SearchInput);
        }
        if let Some(&(_, date)) = areas.days.iter().find(|(r, _)| r.contains(at)) {
            return Some(Spot::Day(date));
        }
        let rows = areas.rows.filter(|r| r.contains(at))?;
        let line = usize::from(at.y - rows.y);
        let (offset, len) = match self.screen {
            Screen::List => (self.view().offset, self.view().rows.len()),
            // 見出しと空行は選べない。
            Screen::Queue => {
                let line = self.queue.offset + line;
                return self.queue.items().position(|(i, _)| i == line).map(Spot::Row);
            }
            Screen::Search => (self.search.offset, self.search.results.len()),
            Screen::Projects => (self.projects.offset, self.projects.rows.len()),
            Screen::Templates => (self.templates.offset, self.templates.rows.len()),
            Screen::Kanban | Screen::Calendar => return None,
        };
        let row = offset + line;
        (row < len).then_some(Spot::Row(row))
    }

    fn perform(&mut self, action: Action) {
        let page = self.page_height.max(1) as isize;
        match action {
            // カレンダーでは、タブのキーで前後の日、上下のキーで前後の週、ページのキーで前後の月を選ぶ。
            Action::NextTab | Action::PrevTab | Action::Down | Action::Up | Action::PageDown | Action::PageUp
                if self.screen == Screen::Calendar =>
            {
                match action {
                    Action::NextTab => self.calendar.shift_days(1),
                    Action::PrevTab => self.calendar.shift_days(-1),
                    Action::Down => self.calendar.shift_days(7),
                    Action::Up => self.calendar.shift_days(-7),
                    Action::PageDown => self.calendar.shift_months(1),
                    _ => self.calendar.shift_months(-1),
                }
            }
            Action::Down => self.move_cursor(1),
            Action::Up => self.move_cursor(-1),
            Action::Top => self.move_cursor(isize::MIN),
            Action::Bottom => self.move_cursor(isize::MAX),
            Action::HalfPageDown => self.move_cursor((page / 2).max(1)),
            Action::HalfPageUp => self.move_cursor(-(page / 2).max(1)),
            Action::PageDown => self.move_cursor(page),
            Action::PageUp => self.move_cursor(-page),
            // カンバンでは列を移る。Queue などから押したときは一覧へ戻ってタブを選ぶ。
            Action::NextTab if self.screen == Screen::Kanban => {
                self.kanban.focus = (self.kanban.focus + 1).min(kanban::COLUMNS - 1);
            }
            Action::PrevTab if self.screen == Screen::Kanban => {
                self.kanban.focus = self.kanban.focus.saturating_sub(1);
            }
            Action::NextTab => {
                self.current = (self.current + 1) % TAB_COUNT;
                self.screen = Screen::List;
            }
            Action::PrevTab => {
                self.current = (self.current + TAB_COUNT - 1) % TAB_COUNT;
                self.screen = Screen::List;
            }
            Action::OpenKanban => {
                if self.screen != Screen::Kanban && self.kanban_stale {
                    self.kanban.rebuild(&self.tabs);
                    self.kanban_stale = false;
                }
                self.screen = Screen::Kanban;
            }
            Action::OpenCalendar => {
                // 開くたびに今日を選ぶ。
                if self.screen != Screen::Calendar {
                    self.calendar.open(self.today);
                    self.screen = Screen::Calendar;
                    if self.calendar_stale {
                        self.refresh_calendar();
                    }
                }
            }
            Action::GoTab(i) => {
                self.current = i.min(TAB_COUNT - 1);
                self.screen = Screen::List;
            }
            Action::OpenQueue => {
                // 開くたびに先頭 (期限切れ) から見せる。
                if self.screen != Screen::Queue {
                    self.queue.cursor = 0;
                    self.queue.offset = 0;
                    self.screen = Screen::Queue;
                    if self.queue_stale {
                        self.refresh_queue();
                    }
                }
            }
            Action::SwitchView => match self.screen {
                Screen::Queue => {
                    self.queue.wait = !self.queue.wait;
                    self.queue.offset = 0;
                    // 選んでいたタスクが切り替えた先にもあれば選んだまま、無ければ先頭。
                    if !self.refresh_queue() {
                        self.queue.cursor = 0;
                    }
                }
                Screen::Search => {
                    self.search.status = self.search.status.next();
                    self.search.run(true, self.today);
                }
                Screen::Projects => {
                    self.projects.archived = !self.projects.archived;
                    self.projects.cursor = 0;
                    self.projects.offset = 0;
                    self.refresh_projects();
                }
                Screen::Templates => {
                    self.templates.archived = !self.templates.archived;
                    self.templates.cursor = 0;
                    self.templates.offset = 0;
                    self.refresh_templates();
                }
                Screen::List | Screen::Kanban | Screen::Calendar => {}
            },
            Action::Search => self.open_search(),
            Action::OpenLink => self.open_link(),
            Action::Open if self.screen == Screen::Projects => self.search_project(),
            Action::Open if self.screen == Screen::Templates => self.start_insert_template(),
            Action::Open => self.open_in_list(),
            Action::OpenProjects => self.open_projects(),
            Action::OpenTemplates => self.open_templates(),
            Action::Archive if self.screen == Screen::Templates => self.archive_template(),
            Action::Archive if self.screen == Screen::List => self.restore_cancelled(),
            Action::Archive => self.archive_project(),
            Action::Undo => self.undo(),
            Action::OpenFilters => self.open_filters(),
            Action::EditFile if self.screen == Screen::Projects => self.edit_project(),
            Action::EditFile if self.screen == Screen::Templates => self.edit_template(),
            Action::Add if self.screen == Screen::Projects => {
                self.mode = Mode::NewName {
                    kind: NewKind::Project,
                    input: LineInput::new(""),
                };
            }
            Action::Add if self.screen == Screen::Templates => {
                self.mode = Mode::NewName {
                    kind: NewKind::Template,
                    input: LineInput::new(""),
                };
            }
            Action::EditFile => self.start_edit(),
            Action::Back => self.screen = Screen::List,
            Action::MoveToday => self.move_selected(SectionKey::Today, Wait::Keep),
            Action::MoveNext => self.move_selected(SectionKey::Next, Wait::Keep),
            Action::MoveSomeday => self.move_selected(SectionKey::Someday, Wait::Keep),
            Action::MoveWaiting => self.ask_wait(),
            Action::ToggleDone => self.toggle_done(),
            Action::Cancel => self.ask_cancel(),
            Action::Sort => self.sort(),
            Action::Add => self.open_add(),
            Action::Edit => self.open_edit(),
            Action::Split => self.ask_split(),
            Action::Help => self.mode = Mode::Help,
            Action::Quit => self.quit = true,
        }
    }

    fn move_cursor(&mut self, delta: isize) {
        // 列より高いカードは、1 つずつ動かすときにまずカードの中を送る (隠れた行を読めるように)。
        let one_step = matches!(delta, 1 | -1);
        if self.screen == Screen::Kanban && one_step && self.kanban.scroll_card(delta) {
            return;
        }
        let (len, cursor) = match self.screen {
            Screen::List => (self.view().rows.len(), &mut self.tabs[self.current].cursor),
            Screen::Queue => (self.queue.len(), &mut self.queue.cursor),
            Screen::Search => (self.search.results.len(), &mut self.search.cursor),
            Screen::Kanban => {
                let focus = self.kanban.focus;
                (self.kanban.columns[focus].len(), &mut self.kanban.cursors[focus])
            }
            Screen::Projects => (self.projects.rows.len(), &mut self.projects.cursor),
            Screen::Templates => (self.templates.rows.len(), &mut self.templates.cursor),
            // 日は perform で動かす。
            Screen::Calendar => return,
        };
        if len == 0 {
            return;
        }
        let before = *cursor;
        *cursor = cursor.saturating_add_signed(delta).min(len - 1);
        if self.screen == Screen::Kanban && *cursor != before {
            // 文書を読み進めるのと同じく、下から入ったカードは末尾から見せる (続けて k で上へ送れる)。
            self.kanban.enter_card(one_step && delta < 0);
        }
    }

    /// 今の画面で選んでいるタスク。
    pub fn selected(&self) -> Option<Selected<'_>> {
        match self.screen {
            Screen::List => {
                let tab = self.tab();
                self.view().selected().map(|row| Selected {
                    row,
                    file: tab.file(),
                    section: match tab {
                        Tab::Section(key) => Some(key),
                        _ => None,
                    },
                })
            }
            Screen::Queue => self.queue.selected().map(|item| Selected {
                row: &item.row,
                file: item.file,
                section: item.section,
            }),
            Screen::Search => self.search.selected().map(|(entry, _)| Selected {
                row: &entry.row,
                file: entry.file,
                section: entry.section,
            }),
            Screen::Kanban => self.kanban.selected().map(|card| Selected {
                row: &card.row,
                file: card.file,
                section: card.section,
            }),
            // 並んでいるのはタスクではなくプロジェクト・テンプレート。カレンダーは日を選ぶ。
            Screen::Projects | Screen::Templates | Screen::Calendar => None,
        }
    }

    /// 操作の対象にできる選択中のタスク。できなければ理由を知らせて `None`。
    fn target(&mut self) -> Option<Row> {
        let selected = self.selected()?;
        if !selected.writable() {
            let text = format!("tasks in {} cannot be changed", selected.file.file_name());
            self.message(Level::Warning, text);
            return None;
        }
        Some(selected.row.clone())
    }

    /// Queue で選んでいるタスクを、一覧のタブで選ぶ。
    /// Queue・検索で選んでいるタスクを、一覧のタブで選ぶ。
    fn open_in_list(&mut self) {
        if self.screen == Screen::List {
            return;
        }
        let Some(key) = self.selected().map(|s| s.row.key.clone()) else {
            return;
        };
        for i in 0..TAB_COUNT {
            if self.tabs[i].select_key(&key) {
                self.current = i;
                self.screen = Screen::List;
                return;
            }
        }
        self.message(
            Level::Warning,
            "the task is under another heading in todo.md, which no tab shows".to_string(),
        );
    }

    /// inbox.md か todo.md を読み直したとき・開いたときに、カレンダーを作り直す。
    fn refresh_calendar(&mut self) {
        self.calendar.days = calendar::build(&self.inbox_doc, &self.todo_doc, &self.ws.names, self.today);
        self.calendar_stale = false;
    }

    /// inbox.md か todo.md を読み直したとき・表示を切り替えたときに、Queue を作り直す。
    /// 選んでいたタスクがまだあれば選んだままにして真を返す。無ければ同じ位置に留める。
    fn refresh_queue(&mut self) -> bool {
        let selected = self.queue.selected().map(|i| i.row.key.clone());
        self.queue.lines = queue::build(
            self.queue.wait,
            &self.inbox_doc,
            &self.todo_doc,
            &self.ws.names,
            self.today,
        );
        self.queue_stale = false;
        let kept = selected.is_some_and(|k| self.queue.select_key(&k));
        if !kept {
            self.queue.cursor = self.queue.cursor.min(self.queue.len().saturating_sub(1));
        }
        kept
    }

    fn move_selected(&mut self, to: SectionKey, wait: Wait) {
        let Some(row) = self.movable() else { return };
        self.move_row(&row, to, wait);
    }

    /// 選んでいるタスクのうち、セクションを移せるもの。
    fn movable(&mut self) -> Option<Row> {
        let row = self.target()?;
        if row.task.status == Status::Done {
            self.message(Level::Warning, "completed tasks cannot be moved".to_string());
            return None;
        }
        Some(row)
    }

    /// `row` のタスクを移す。選んでいる行ではなくキーで探すので、尋ねている間に
    /// 他のツールがタスクを別のセクションへ移していても操作できる。
    fn move_row(&mut self, row: &Row, to: SectionKey, wait: Wait) {
        let name = self.ws.names.name(to).to_string();
        let key = row.key.clone();
        let moved = self.write_undoable(false, &|m| move_task::moved_label(m, &name), |ws| {
            Ok(ops::move_task(&ws.data_dir, &ws.names, ws.today, &key, to, wait)?)
        });
        match moved {
            Some(Moved::Moved(task)) => self.message(Level::Info, format!("moved to {name}: {}", task.content)),
            Some(Moved::WaitChanged(task)) => {
                let text = match &task.wait {
                    Some(w) => format!("set wait:{w}: {}", task.content),
                    None => format!("removed wait: from {}", task.content),
                };
                self.message(Level::Info, text);
                self.select_task(&task);
            }
            Some(Moved::AlreadyThere(task)) => {
                self.message(Level::Info, format!("already in {name}: {}", task.content))
            }
            None => {}
        }
    }

    fn ask_wait(&mut self) {
        let Some(row) = self.movable() else { return };
        let input = LineInput::new(row.task.wait.as_deref().unwrap_or_default());
        self.mode = Mode::WaitInput {
            row: Box::new(row),
            input,
            completion: self.candidates().wait(),
        };
    }

    fn handle_wait_input(&mut self, key: Key) {
        let Mode::WaitInput { input, completion, .. } = &mut self.mode else {
            return;
        };
        match completion.handle(input, key) {
            Edit::Continue => {}
            Edit::Abort => self.mode = Mode::Normal,
            Edit::Submit => match input::parse_wait(input.text(), self.today) {
                // 直せるように入力欄は閉じない。
                Err(e) => self.message(Level::Error, format!("{e:#}")),
                Ok(wait) => {
                    let Mode::WaitInput { row, .. } = std::mem::replace(&mut self.mode, Mode::Normal) else {
                        unreachable!("checked above");
                    };
                    self.messages.clear();
                    self.move_row(&row, SectionKey::Waiting, wait);
                }
            },
        }
    }

    /// ヘルプは上下の移動でスクロールし、それ以外のキーで閉じる (端末が低いと入りきらないため)。
    fn handle_help(&mut self, key: Key) {
        // 続けて押すキー (tui.toml で `down = "gj"` など) も使えるよう、押しかけのキーは一覧と共有する。
        let delta: isize = match self.keymap.feed(&mut self.pending, key) {
            Fed::Pending => return,
            Fed::Action(Action::Down) => 1,
            Fed::Action(Action::Up) => -1,
            Fed::Action(Action::HalfPageDown | Action::PageDown) => self.page_height.max(2) as isize / 2,
            Fed::Action(Action::HalfPageUp | Action::PageUp) => -(self.page_height.max(2) as isize / 2),
            _ => {
                self.mode = Mode::Normal;
                self.help_scroll = 0;
                self.pending.clear();
                return;
            }
        };
        self.help_scroll = self.help_scroll.saturating_add_signed(delta);
    }

    fn open_add(&mut self) {
        let candidates = self.candidates();
        // Queue から開いたときは inbox へ入れる (どのセクションとも決まっていないため)。
        let tab = match self.screen {
            Screen::List => self.tab(),
            Screen::Queue | Screen::Search | Screen::Calendar | Screen::Projects | Screen::Templates => Tab::Inbox,
            // 選んでいる列のセクションへ入れる (Done の列からは inbox へ)。
            Screen::Kanban => kanban::SECTION_COLUMNS
                .get(self.kanban.focus)
                .map_or(Tab::Inbox, |key| Tab::Section(*key)),
        };
        self.mode = Mode::Form(Box::new(Form::add(tab, &candidates, self.today)));
    }

    fn open_edit(&mut self) {
        let Some(row) = self.target() else { return };
        let tab = match self.selected().and_then(|s| s.section) {
            Some(key) => Tab::Section(key),
            None => Tab::Inbox,
        };
        let form = Form::edit(row, tab, &self.candidates(), self.today);
        self.mode = Mode::Form(Box::new(form));
    }

    /// 入力欄の候補。プロジェクト・コンテキスト・待ち先は使われているタグから、プロジェクトは
    /// projects/*.md の名前も (作りはしない)。
    fn candidates(&self) -> Candidates {
        let mut projects = BTreeSet::new();
        let mut contexts = BTreeSet::new();
        let mut waits = BTreeSet::new();
        for row in self.tabs.iter().flat_map(|t| &t.rows) {
            if let Some(p) = row.task.project.as_deref().filter(|p| !p.is_empty()) {
                projects.insert(p.to_string());
            }
            if let Some(c) = context_name(&row.task) {
                contexts.insert(c.to_string());
            }
            if let Some(w) = row.task.wait.as_deref().filter(|w| !w.is_empty()) {
                waits.insert(w.to_string());
            }
        }
        // アーカイブしたプロジェクトは候補から外す (Neovim 版と同じ)。読めないファイルは候補にしないだけ。
        let files = project::list(&self.ws.data_dir, &mut Vec::new()).unwrap_or_default();
        for file in &files {
            if file.archived {
                projects.remove(&file.tag);
            } else {
                projects.insert(file.tag.clone());
            }
        }
        Candidates {
            projects: projects.into_iter().collect(),
            contexts: contexts.into_iter().collect(),
            waits: waits.into_iter().collect(),
        }
    }

    fn handle_form(&mut self, key: Key) {
        let Mode::Form(form) = &mut self.mode else { return };
        match form.handle(key) {
            Outcome::Continue => {}
            Outcome::Abort => self.mode = Mode::Normal,
            Outcome::Submit(submit) => {
                self.mode = Mode::Normal;
                self.messages.clear();
                self.submit_form(submit);
            }
        }
    }

    fn submit_form(&mut self, submit: Submit) {
        match submit {
            Submit::Unchanged => self.message(Level::Info, "nothing changed".to_string()),
            Submit::Add(task, destination) => {
                let content = task.content.clone();
                let to_inbox = destination == Destination::Inbox;
                let added = self.write_undoable(to_inbox, &|_| format!("added: {content}"), |ws| {
                    let id = ops::add_task(&ws.data_dir, &ws.names, ws.today, *task, destination)?;
                    // 期日がすでに来ていれば Today へ移す (CLI の add と同じ)。失敗しても追加は済んでいる。
                    let dues = to_inbox.then(|| add::check_dues_and_sort(ws));
                    Ok((id, dues))
                });
                let Some((id, dues)) = added else { return };
                let name = match destination {
                    Destination::Inbox => "inbox.md".to_string(),
                    Destination::Section(key) => self.ws.names.name(key).to_string(),
                };
                self.message(Level::Info, format!("added to {name}: {content}"));
                self.report_after_write(dues, "added");
                self.select_key(&id);
            }
            Submit::Edit { key, changes } => {
                let label = |(t, _): &(Task, _)| format!("edited: {}", t.content);
                let edited = self.write_undoable(true, &label, |ws| {
                    let edited = ops::edit_task(&ws.data_dir, &ws.names, ws.today, &key, &changes)?;
                    let dues = edit::check_dues_and_sort(ws, edited.file == FileKind::Todo);
                    Ok((edited.task, dues))
                });
                let Some((task, dues)) = edited else { return };
                self.message(Level::Info, format!("edited: {}", task.content));
                self.report_after_write(Some(dues), "edited");
                self.select_task(&task);
            }
        }
    }

    /// 追加・編集の後の期日のチェックの結果を知らせる。
    fn report_after_write(&mut self, dues: Option<Result<DueOutcome>>, verb: &str) {
        match dues {
            Some(Ok(dues)) => {
                let (mut warnings, mut notes) = (Vec::new(), Vec::new());
                writing::report_dues(&self.ws, &dues, &mut |m| warnings.push(m), |m| notes.push(m));
                for n in notes {
                    self.message(Level::Info, n);
                }
                for w in warnings {
                    self.message(Level::Warning, w);
                }
            }
            // 書き込みは済んでいるため、失敗として扱うと利用者はもう一度書いてしまう。
            Some(Err(e)) => self.message(
                Level::Warning,
                format!("the task was {verb}, but checking due dates failed: {e:#}"),
            ),
            None => {}
        }
    }

    fn ask_cancel(&mut self) {
        let Some(row) = self.target() else { return };
        self.mode = Mode::ConfirmCancel {
            key: row.key,
            content: row.task.content.clone(),
        };
    }

    /// 選んでいるタスクのファイル (選んでいなければ開いているタブ・列のファイル) のコピーを作り、
    /// エディタで開くよう求める。カーソルはそのタスクの行に置く。
    fn start_edit(&mut self) {
        let (file, key) = match self.selected() {
            Some(selected) => (selected.file, Some(selected.row.key.clone())),
            None => match self.screen {
                Screen::List => (self.tab().file(), None),
                Screen::Kanban if self.kanban.focus >= kanban::SECTION_COLUMNS.len() => (FileKind::Done, None),
                _ => (FileKind::Todo, None),
            },
        };
        self.edit_file(EditTarget::Data(file), key);
    }

    /// `target` のコピーを作り、エディタで開くよう求める。`key` のタスクがあれば、カーソルをその行に置く。
    /// 無いファイルは雛形で作ってから開く (書き戻すときに、作られたファイルと食い違わないように)。
    fn edit_file(&mut self, target: EditTarget, key: Option<String>) {
        let path = target.path(&self.ws.data_dir);
        let mut original = store::read_raw(&path);
        if matches!(&original, Ok(raw) if raw.stamp.is_none()) {
            let created = self.write(false, |ws| match &target {
                // 無いデータファイルは、書き込む前の準備 (`ensure_files`) で作られる。
                EditTarget::Data(_) => Ok(()),
                EditTarget::Project(tag) => match ops::create_project(&ws.data_dir, tag, ws.today) {
                    Ok(_) | Err(ProjectError::Exists(_)) => Ok(()),
                    Err(e) => Err(e.into()),
                },
                EditTarget::Template(name) => match ops::create_template(&ws.data_dir, name) {
                    Ok(_) | Err(TemplateError::Exists(_)) => Ok(()),
                    Err(e) => Err(e.into()),
                },
            });
            if created.is_none() {
                return;
            }
            original = store::read_raw(&path);
        }
        let original = match original {
            Ok(raw) => raw,
            Err(e) => return self.message(Level::Error, e.to_string()),
        };
        let Ok(text) = std::str::from_utf8(&original.bytes) else {
            let text = format!("{} is not valid UTF-8", target.name());
            return self.message(Level::Error, text);
        };
        let line = key.and_then(|key| {
            store::split_lines(text)
                .iter()
                .position(|l| Task::parse(l).is_some_and(|t| task_key(&t, l) == key))
                .map(|i| i + 1)
        });
        // ファイル名は元と同じにする (エディタの色分けが効き、どのファイルか分かるように)。
        let session = tempfile::Builder::new()
            .prefix("gtodo-edit-")
            .tempdir()
            .and_then(|dir| {
                let copy = dir.path().join(target.file_name());
                fs::write(&copy, &original.bytes)?;
                Ok(EditSession {
                    purpose: Purpose::File { target, original },
                    dir,
                    copy,
                    line,
                })
            });
        match session {
            Ok(session) => {
                self.edit = Some(session);
                self.editor_requested = true;
            }
            Err(e) => self.message(Level::Error, format!("failed to make a copy to edit: {e}")),
        }
    }

    /// エディタで開くよう求められているか。
    pub fn editor_requested(&self) -> bool {
        self.editor_requested
    }

    /// エディタでコピーを開いて閉じるまで待ち、編集した内容を確かめて書き戻す。端末は呼び出し元が明け渡す。
    ///
    /// エディタを待つ間はロックを持たない (Neovim 版は 60 秒より古いロックを残骸とみなすため)。
    pub fn run_editor(&mut self) {
        self.editor_requested = false;
        let Some(session) = self.edit.take() else { return };
        let name = session.name();
        self.messages.clear();
        match (self.editor)(&session.copy, session.line) {
            Ok(true) => {}
            Ok(false) => {
                let result = match &session.purpose {
                    Purpose::File { .. } => format!("{name} was not changed"),
                    Purpose::Split { .. } => "the task was not split".to_string(),
                };
                let text = format!("the editor ({}) exited with an error; {result}", self.editor_name);
                self.message(Level::Warning, text);
                return self.reload();
            }
            Err(e) => {
                let text = format!("failed to start the editor ({}): {e}", self.editor_name);
                self.message(Level::Error, text);
                return self.reload();
            }
        }
        let edited = match fs::read(&session.copy) {
            Ok(bytes) => bytes,
            Err(e) => {
                self.message(Level::Error, format!("failed to read the edited copy: {e}"));
                return self.reload();
            }
        };
        match &session.purpose {
            Purpose::File { .. } => self.save_file(session, edited),
            Purpose::Split { .. } => self.save_split(session, &edited),
        }
    }

    /// 編集したファイルのコピーを確かめて書き戻す。
    fn save_file(&mut self, session: EditSession, edited: Vec<u8>) {
        let name = session.name();
        let Purpose::File { target, original } = &session.purpose else {
            return;
        };
        if edited == original.bytes {
            self.message(Level::Info, format!("{name} was not changed"));
            return self.reload();
        }
        enum Saved {
            Yes,
            Invalid(Vec<String>),
            Changed,
        }
        let saved = self.write_undoable(false, &|_| format!("edited {name}"), |ws| {
            match ops::write_edited(&ws.data_dir, &ws.names, target, original, &edited) {
                Ok(()) => Ok(Saved::Yes),
                Err(EditedError::Invalid(problems)) => Ok(Saved::Invalid(problems)),
                Err(EditedError::Write(WriteError::Changed { .. })) => Ok(Saved::Changed),
                Err(e) => Err(e.into()),
            }
        });
        match saved {
            Some(Saved::Yes) => self.message(Level::Info, format!("saved {name}")),
            Some(Saved::Invalid(problems)) => {
                self.message(Level::Error, format!("{name} was not saved: {}", problems.join("; ")));
                self.mode = Mode::FixEdit { name, problems };
                self.edit = Some(session);
            }
            // 書けなかった。編集した内容を失わないよう、コピーを残して場所を知らせる。
            // 場所は切り詰められないよう、行を分けて出す。
            Some(Saved::Changed) => {
                let kept = session.keep();
                let text = format!(
                    "{name} was changed while you were editing and was not saved. Your copy:\n{}",
                    kept.display()
                );
                self.message(Level::Error, text);
                self.kept_copies.push(kept);
            }
            None => self.keep_unsaved(session),
        }
    }

    /// 書いたサブタスクを読み、元のタスクを置き換える。
    fn save_split(&mut self, session: EditSession, edited: &[u8]) {
        let Purpose::Split { key, project } = &session.purpose else {
            return;
        };
        let read = match std::str::from_utf8(edited) {
            Ok(text) => split::read_subtasks(&store::split_lines(text), self.today),
            Err(_) => Err(vec!["the file is not valid UTF-8".to_string()]),
        };
        let subtasks = match read {
            Ok(subtasks) => subtasks,
            Err(problems) => {
                self.message(Level::Error, format!("the task was not split: {}", problems.join("; ")));
                self.mode = Mode::FixEdit {
                    name: session.name(),
                    problems,
                };
                self.edit = Some(session);
                return;
            }
        };
        if subtasks.is_empty() {
            self.message(
                Level::Info,
                "no subtasks were written, so nothing was split".to_string(),
            );
            return self.reload();
        }
        let label = |(s, _): &(ops::Split, _)| format!("split into {} task(s)", s.tasks.len());
        let done = self.write_undoable(true, &label, |ws| {
            let split = ops::split_task(&ws.data_dir, &ws.names, ws.today, key, project, subtasks)?;
            // 編集と同じく、期日をチェックし、todo.md なら並べ替える。分割は済んでいるので、失敗は分けて返す。
            let dues = edit::check_dues_and_sort(ws, split.file == FileKind::Todo);
            Ok((split, dues))
        });
        let Some((split, dues)) = done else {
            return self.keep_unsaved(session);
        };
        self.message(Level::Info, format!("split into {} task(s)", split.tasks.len()));
        if let Some(path) = &split.created_project {
            let name = path.file_name().map(|n| n.to_string_lossy()).unwrap_or_default();
            self.message(Level::Info, format!("created {}/{name}", project::DIR));
        }
        self.report_after_write(Some(dues), "split");
        if let Some(first) = split.tasks.first() {
            self.select_task(first);
        }
    }

    /// 書き込めなかった編集のコピーを残し、場所を知らせる。
    fn keep_unsaved(&mut self, session: EditSession) {
        let result = match &session.purpose {
            Purpose::File { target, .. } => format!("{} was not saved", target.name()),
            Purpose::Split { .. } => "the task was not split".to_string(),
        };
        let kept = session.keep();
        let text = format!("{result}. Your copy:\n{}", kept.display());
        self.message(Level::Warning, text);
        self.kept_copies.push(kept);
    }

    /// 分割を始める。サブタスクのプロジェクトを尋ねる (Neovim 版と同じく、初期値は元のタスクのプロジェクト)。
    fn ask_split(&mut self) {
        let Some(row) = self.target() else { return };
        if row.task.status == Status::Done {
            return self.message(Level::Warning, "completed tasks cannot be split".to_string());
        }
        let input = LineInput::new(row.task.project.as_deref().unwrap_or_default());
        self.mode = Mode::SplitProject {
            row: Box::new(row),
            input,
            completion: self.candidates().project(),
        };
    }

    /// サブタスクのプロジェクトの入力。`Enter` でサブタスクを書くファイルを `$EDITOR` で開き、`Esc` で取り消す。
    /// 空にするとプロジェクトを外す (Neovim 版と同じ)。
    fn handle_split_project(&mut self, key: Key) {
        let Mode::SplitProject { row, input, completion } = &mut self.mode else {
            return;
        };
        match key.code {
            KeyCode::Esc => self.mode = Mode::Normal,
            KeyCode::Enter => {
                let text = input.text().trim().to_string();
                let project = if text.is_empty() {
                    SplitProject::Remove
                } else if row.task.project.as_deref() == Some(text.trim_start_matches('+')) {
                    // 元のプロジェクトのままなら、名前を確かめない (Neovim 版で作った名前のままでも分割できるように。
                    // ファイル名に使えない名前なら、ファイルは作らない)。
                    SplitProject::Keep
                } else {
                    match project::check_tag(&text) {
                        Ok(tag) if row.task.project.as_deref() == Some(tag.as_str()) => SplitProject::Keep,
                        Ok(tag) => SplitProject::Set(tag),
                        // 直せるように、入力は残す。
                        Err(e) => return self.message(Level::Error, e.to_string()),
                    }
                };
                let row = row.clone();
                self.mode = Mode::Normal;
                let (seed, line) = split::seed(&row.task);
                let session = tempfile::Builder::new()
                    .prefix("gtodo-split-")
                    .tempdir()
                    .and_then(|dir| {
                        let copy = dir.path().join("subtasks.md");
                        fs::write(&copy, seed)?;
                        Ok(EditSession {
                            purpose: Purpose::Split { key: row.key, project },
                            dir,
                            copy,
                            line: Some(line),
                        })
                    });
                match session {
                    Ok(session) => {
                        self.edit = Some(session);
                        self.editor_requested = true;
                    }
                    Err(e) => self.message(Level::Error, format!("failed to make a file for the subtasks: {e}")),
                }
            }
            _ => {
                completion.handle(input, key);
            }
        }
    }

    /// 保存時の検証に通らなかったとき。`y` でもう一度編集し、`n`・`Esc` で編集した内容を捨てる。
    fn handle_fix_edit(&mut self, key: Key) {
        let Mode::FixEdit { name, .. } = &self.mode else {
            return;
        };
        let name = name.clone();
        if key.ctrl || key.alt {
            return;
        }
        match key.code {
            KeyCode::Char('y' | 'Y') => {
                self.mode = Mode::Normal;
                self.messages.clear();
                self.editor_requested = true;
            }
            KeyCode::Char('n' | 'N') | KeyCode::Esc => {
                self.mode = Mode::Normal;
                self.edit = None;
                self.messages.clear();
                self.message(Level::Info, format!("discarded the changes to {name}"));
            }
            _ => {}
        }
    }

    fn templates_dir(&self) -> PathBuf {
        let dir = self.ws.data_dir.root().join(template::DIR);
        if self.templates.archived {
            dir.join(template::ARCHIVE_DIR)
        } else {
            dir
        }
    }

    /// テンプレート画面を開く。
    fn open_templates(&mut self) {
        if self.screen != Screen::Templates {
            self.templates.cursor = 0;
            self.templates.offset = 0;
        }
        self.screen = Screen::Templates;
        self.refresh_templates();
    }

    /// テンプレートの一覧を読み直す。選んでいたテンプレートは選んだまま。
    fn refresh_templates(&mut self) {
        let mut warnings = Vec::new();
        let dir = self.templates_dir();
        let keep = self.templates.selected().map(|r| r.name.clone());
        // 読むだけなので、壊れた .state.json は記録が無いものとして扱う (壊れていることは日次の整理が知らせる)。
        let state = State::read(&self.ws.data_dir.state_file()).ok();
        let rollover = recurring::next_rollover(state.as_ref().and_then(State::last_opened), self.today);
        let records = (!self.templates.archived).then(|| state.as_ref().map(State::recurring).unwrap_or_default());
        self.templates.rows = templates::rows(&dir, self.today, rollover, records.as_ref(), &mut warnings);
        self.templates.signature = projects::signature(&dir);
        if !keep.is_some_and(|name| self.templates.select_name(&name)) {
            self.templates.cursor = self.templates.cursor.min(self.templates.rows.len().saturating_sub(1));
        }
        for w in warnings {
            self.config_warning(w);
        }
    }

    /// 選んでいるテンプレート (使えるものの表示のときだけ)。アーカイブしたものなら、理由を知らせて `None`。
    fn usable_template(&mut self) -> Option<String> {
        let name = self.templates.selected()?.name.clone();
        if self.templates.archived {
            let text = format!("{name} is archived; restore it (X) to use or edit it");
            self.message(Level::Warning, text);
            return None;
        }
        Some(name)
    }

    fn edit_template(&mut self) {
        if let Some(name) = self.usable_template() {
            self.edit_file(EditTarget::Template(name), None);
        }
    }

    /// 選んでいるテンプレートの挿入を始める。プレースホルダーがあれば値を、無ければ基準日を尋ねる。
    fn start_insert_template(&mut self) {
        let Some(name) = self.usable_template() else { return };
        let file = match store::read_file(&template::path(&self.ws.data_dir, &name)) {
            Ok(file) => file,
            Err(e) => return self.message(Level::Error, e.to_string()),
        };
        if template::tasks(&file.lines, self.today, &HashMap::new()).is_empty() {
            return self.message(
                Level::Warning,
                format!("template {name} has no task lines (E to edit it)"),
            );
        }
        let mut insert = InsertTemplate {
            name,
            placeholders: template::placeholder_names(&file.lines),
            defaults: template::default_values(&file.lines),
            lines: file.lines,
            values: Vec::new(),
            candidates: self.candidates(),
            input: LineInput::new(""),
            completion: Completion::default(),
        };
        insert.ask_next();
        self.mode = Mode::InsertTemplate(Box::new(insert));
    }

    /// テンプレートの挿入で尋ねている間のキー。`Enter` で次へ進み、最後 (基準日) で挿入する。`Esc` で取り消す。
    fn handle_insert_template(&mut self, key: Key) {
        let Mode::InsertTemplate(insert) = &mut self.mode else {
            return;
        };
        match key.code {
            KeyCode::Esc => self.mode = Mode::Normal,
            KeyCode::Enter => match insert.asking().map(str::to_string) {
                Some(name) => match template::check_value(&name, insert.input.text()) {
                    Ok(value) => {
                        insert.values.push(value);
                        insert.ask_next();
                    }
                    // 直せるように、入力は残す。
                    Err(e) => self.message(Level::Error, e.to_string()),
                },
                None => {
                    let base = match template::parse_base(insert.input.text(), self.today) {
                        Ok(base) => base,
                        Err(e) => return self.message(Level::Error, e.to_string()),
                    };
                    let Mode::InsertTemplate(insert) = std::mem::replace(&mut self.mode, Mode::Normal) else {
                        return;
                    };
                    self.insert_template(*insert, base);
                }
            },
            _ => {
                insert.completion.handle(&mut insert.input, key);
            }
        }
    }

    fn insert_template(&mut self, insert: InsertTemplate, base: NaiveDate) {
        let values: HashMap<String, String> = insert.placeholders.into_iter().zip(insert.values).collect();
        let tasks = template::tasks(&insert.lines, base, &values);
        let name = insert.name;
        if tasks.is_empty() {
            return self.message(Level::Warning, format!("template {name} has no task lines"));
        }
        self.messages.clear();
        let added = self.write_undoable(true, &|_| format!("added the tasks of {name}"), |ws| {
            let ids = ops::insert_tasks(&ws.data_dir, &ws.names, ws.today, tasks)?;
            // gtodo add と同じく、期日が来ていればこの場で Today へ移す。失敗しても挿入は済んでいる。
            Ok((ids, add::check_dues_and_sort(ws)))
        });
        let Some((ids, dues)) = added else { return };
        self.message(
            Level::Info,
            format!("added {} task(s) from {name} to inbox.md", ids.len()),
        );
        self.report_after_write(Some(dues), "added");
    }

    /// 選んでいるテンプレートをアーカイブする (アーカイブしたものの表示では復元する)。
    fn archive_template(&mut self) {
        let Some(name) = self.templates.selected().map(|r| r.name.clone()) else {
            return;
        };
        let restore = self.templates.archived;
        self.messages.clear();
        let moved = self.write(false, |ws| Ok(ops::move_template(&ws.data_dir, &name, restore)?));
        if moved.is_some() {
            let done = if restore { "restored" } else { "archived" };
            self.message(Level::Info, format!("{done} {name}"));
        }
        self.refresh_templates();
    }

    fn projects_dir(&self) -> PathBuf {
        self.ws.data_dir.root().join(project::DIR)
    }

    /// プロジェクト画面を開く。選んでいるタスクにプロジェクトがあれば、それを選ぶ
    /// (アーカイブしたプロジェクトなら、アーカイブしたものの表示で)。
    fn open_projects(&mut self) {
        let wanted = self
            .selected()
            .and_then(|s| s.row.task.project.clone())
            .filter(|p| !p.is_empty());
        let reopen = self.screen != Screen::Projects;
        self.screen = Screen::Projects;
        match wanted {
            Some(tag) => self.open_projects_at(&tag),
            None => {
                self.refresh_projects();
                if reopen {
                    self.projects.cursor = 0;
                    self.projects.offset = 0;
                }
            }
        }
    }

    /// `tag` のプロジェクトを選ぶ (アーカイブしたものなら、アーカイブしたものの表示で)。
    fn open_projects_at(&mut self, tag: &str) {
        self.refresh_projects();
        if !self.projects.select_tag(tag) {
            self.projects.archived = !self.projects.archived;
            self.refresh_projects();
            if !self.projects.select_tag(tag) {
                self.projects.archived = !self.projects.archived;
                self.refresh_projects();
            }
        }
    }

    /// プロジェクトの一覧と進捗を作り直す。選んでいたプロジェクトは選んだまま。
    fn refresh_projects(&mut self) {
        let mut warnings = Vec::new();
        let files = project::list(&self.ws.data_dir, &mut warnings).unwrap_or_else(|e| {
            warnings.push(format!("failed to read {}: {e}", self.projects_dir().display()));
            Vec::new()
        });
        let done = &self.tabs[DONE_TAB].rows;
        let progress = project::progress(
            project::tasks(&self.inbox_doc).chain(project::tasks(&self.todo_doc)),
            done.iter().map(|r| r.task.as_ref()),
        );
        let keep = self.projects.selected().map(|r| r.tag.clone());
        self.projects.rows = projects::rows(&files, &progress, self.projects.archived);
        self.projects.signature = projects::signature(&self.projects_dir());
        self.projects_stale = false;
        if !keep.is_some_and(|tag| self.projects.select_tag(&tag)) {
            self.projects.cursor = self.projects.cursor.min(self.projects.rows.len().saturating_sub(1));
        }
        for w in warnings {
            self.config_warning(w);
        }
    }

    /// 選んでいるプロジェクトのタスクを検索で開く (`+tag`)。
    fn search_project(&mut self) {
        let Some(tag) = self.projects.selected().map(|r| r.tag.clone()) else {
            return;
        };
        self.open_search();
        self.search.input = LineInput::new(&format!("+{tag} "));
        self.search.run(false, self.today);
        // 結果があれば、一覧と同じキーで操作できるよう結果の中へ移る。
        self.search.typing = self.search.results.is_empty();
    }

    /// 選んでいるプロジェクトのファイルを `$EDITOR` で開く (無ければ作ってから)。
    fn edit_project(&mut self) {
        let Some(row) = self.projects.selected() else {
            return;
        };
        // 作るときだけ、ファイル名として使えるかを確かめる (Neovim 版で作ったファイルは名前を直していないことがある)。
        let checked = if row.has_file {
            project::check_existing(&row.tag)
        } else {
            project::check_tag(&row.tag)
        };
        match checked {
            Ok(tag) => {
                self.projects_stale = true;
                self.edit_file(EditTarget::Project(tag), None);
            }
            Err(e) => self.message(Level::Error, e.to_string()),
        }
    }

    /// 新しいプロジェクト・テンプレートの名前の入力。`Enter` で作って `$EDITOR` で開き、`Esc` で取り消す。
    fn handle_new_name(&mut self, key: Key) {
        let Mode::NewName { kind, input } = &mut self.mode else {
            return;
        };
        let kind = *kind;
        match key.code {
            KeyCode::Esc => self.mode = Mode::Normal,
            KeyCode::Enter => {
                let text = input.text().to_string();
                match kind {
                    NewKind::Project => self.create_project(&text),
                    NewKind::Template => self.create_template(&text),
                    NewKind::Filter => self.save_filter(&text),
                }
            }
            _ => {
                input.handle(key);
            }
        }
    }

    fn create_project(&mut self, text: &str) {
        let tag = match project::check_tag(text) {
            Ok(tag) => tag,
            // 直せるように、入力は残す。
            Err(e) => return self.message(Level::Error, e.to_string()),
        };
        self.mode = Mode::Normal;
        self.messages.clear();
        if project::path(&self.ws.data_dir, &tag).exists() {
            // すでにあるなら、作らずにそれを選ぶ。
            self.message(Level::Info, format!("{}/{tag}.md already exists", project::DIR));
            self.open_projects_at(&tag);
            return;
        }
        let created = self.write(false, |ws| Ok(ops::create_project(&ws.data_dir, &tag, ws.today)?));
        if created.is_some() {
            self.message(Level::Info, format!("created {}/{tag}.md", project::DIR));
            self.projects.archived = false;
            self.refresh_projects();
            self.projects.select_tag(&tag);
            self.edit_file(EditTarget::Project(tag), None);
        }
    }

    /// テンプレートを作って開く。すでにあれば、作らずにそれを開く (Neovim 版の新しいテンプレートと同じ)。
    fn create_template(&mut self, text: &str) {
        let name = text.trim().to_string();
        if let Err(e) = template::check_name(&name) {
            return self.message(Level::Error, e.to_string());
        }
        if template::archived_path(&self.ws.data_dir, &name).exists() {
            // 直せるように、入力は残す。
            let text = format!("template {name:?} is archived; restore it or choose a different name");
            return self.message(Level::Error, text);
        }
        self.mode = Mode::Normal;
        self.messages.clear();
        if !template::path(&self.ws.data_dir, &name).exists() {
            let created = self.write(false, |ws| Ok(ops::create_template(&ws.data_dir, &name)?));
            if created.is_none() {
                return;
            }
            self.message(Level::Info, format!("created {}/{name}.md", template::DIR));
        }
        self.templates.archived = false;
        self.refresh_templates();
        self.templates.select_name(&name);
        self.edit_file(EditTarget::Template(name), None);
    }

    /// 選んでいるプロジェクトをアーカイブする (アーカイブしたものの表示では復元する)。
    fn archive_project(&mut self) {
        if self.screen != Screen::Projects {
            return;
        }
        let Some(row) = self.projects.selected() else { return };
        let tag = row.tag.clone();
        if !row.has_file {
            let text = format!(
                "{}/{tag}.md does not exist, so there is nothing to archive",
                project::DIR
            );
            return self.message(Level::Warning, text);
        }
        let (status, done, already) = if self.projects.archived {
            (project::ACTIVE, "restored", "active")
        } else {
            (project::ARCHIVED, "archived", "archived")
        };
        self.messages.clear();
        let changed = self.write(false, |ws| Ok(ops::set_project_status(&ws.data_dir, &tag, status)?));
        match changed {
            Some(true) => self.message(Level::Info, format!("{done} {tag}")),
            Some(false) => self.message(Level::Info, format!("{tag} is already {already}")),
            None => {}
        }
        self.refresh_projects();
    }

    fn handle_confirm_cancel(&mut self, key: Key) {
        let Mode::ConfirmCancel { key: task_key, .. } = &self.mode else {
            return;
        };
        let task_key = task_key.clone();
        self.mode = Mode::Normal;
        if key.ctrl || key.alt || !matches!(key.code, KeyCode::Char('y' | 'Y')) {
            return;
        }
        self.messages.clear();
        let cancelled = self.write_undoable(false, &|t: &Task| format!("cancelled: {}", t.content), |ws| {
            Ok(ops::cancel(&ws.data_dir, &ws.names, ws.today, &task_key)?)
        });
        if let Some(task) = cancelled {
            self.message(Level::Info, format!("cancelled: {}", task.content));
        }
    }

    fn toggle_done(&mut self) {
        let Some(row) = self.target() else { return };
        let key = row.key.clone();
        let result = match row.task.status {
            Status::Open => self
                .write_undoable(false, &|t: &Task| format!("completed: {}", t.content), |ws| {
                    Ok(ops::complete(&ws.data_dir, &ws.names, ws.today, &key)?)
                })
                .map(|t| ("completed", t)),
            Status::Done => self
                .write_undoable(false, &|t: &Task| format!("reopened: {}", t.content), |ws| {
                    Ok(ops::reopen(&ws.data_dir, &ws.names, ws.today, &key)?)
                })
                .map(|t| ("reopened", t)),
        };
        if let Some((verb, task)) = result {
            self.message(Level::Info, format!("{verb}: {}", task.content));
            self.select_task(&task);
        }
    }

    /// 選んでいるタスクのリンクを開く。複数あれば選ばせる。
    fn open_link(&mut self) {
        let Some(selected) = self.selected() else { return };
        let mut links = markdown::links(&selected.row.task.content);
        match links.len() {
            0 => self.message(Level::Warning, "the task has no links".to_string()),
            1 => self.open_url(&links.remove(0)),
            _ => self.mode = Mode::ChooseLink { links, cursor: 0 },
        }
    }

    /// 開くリンクを選ぶ。
    fn handle_choose_link(&mut self, key: Key) {
        let Mode::ChooseLink { links, cursor } = &mut self.mode else {
            return;
        };
        let chosen = match choose(&self.keymap, &mut self.pending, cursor, links.len(), key) {
            Choice::Moving => return,
            Choice::Chosen(i) => Some(links[i].clone()),
            Choice::Cancelled => None,
        };
        self.mode = Mode::Normal;
        if let Some(url) = chosen {
            self.open_url(&url);
        }
    }

    /// 直前の操作を取り消す (`gtodo undo` と同じ。CLI でした操作も取り消す)。
    fn undo(&mut self) {
        if let Some(e) = &self.config_error {
            let text = format!("{e}; fix it before changing tasks");
            return self.message(Level::Error, text);
        }
        let mut warnings = Vec::new();
        let result = writing::undo(&self.ws, LOCK_WAIT, &mut |w| warnings.push(w));
        self.reload();
        match result {
            Ok(undone) => self.message(Level::Info, format!("undid: {}", undone.label)),
            Err(e) => self.message(Level::Error, format!("{e:#}")),
        }
        for w in warnings {
            self.message(Level::Warning, w);
        }
    }

    /// Cancelled のタブで選んでいるタスクを inbox.md へ戻す (ほかのタブでは何もしない)。
    fn restore_cancelled(&mut self) {
        if self.tab() != Tab::Cancelled {
            return;
        }
        let Some(key) = self.view().selected().map(|r| r.key.clone()) else {
            return;
        };
        let label = |(t, _): &(Task, _)| format!("restored: {}", t.content);
        let restored = self.write_undoable(true, &label, |ws| {
            let task = ops::restore(&ws.data_dir, &ws.names, ws.today, &key)?;
            // 追加と同じく、期日が来ていれば Today へ移す。失敗しても復元は済んでいる。
            Ok((task, add::check_dues_and_sort(ws)))
        });
        let Some((task, dues)) = restored else { return };
        self.message(Level::Info, format!("restored to inbox.md: {}", task.content));
        self.report_after_write(Some(dues), "restored");
    }

    /// 保存した検索条件を選ぶ小窓を開く。手で直したものがすぐ使えるよう、開くたびに読む。
    fn open_filters(&mut self) {
        let mut warnings = Vec::new();
        let loaded = filters::require(self.filters_path.clone())
            .and_then(|path| filters::load(&path, &mut |w| warnings.push(w)));
        for w in warnings {
            self.config_warning(w);
        }
        match loaded {
            Err(e) => self.message(Level::Error, format!("{e:#}")),
            Ok(list) if list.is_empty() => self.message(
                Level::Info,
                "no filters are saved (type search terms with / and press Ctrl-s to save them)".to_string(),
            ),
            Ok(filters) => self.mode = Mode::ChooseFilter { filters, cursor: 0 },
        }
    }

    fn handle_choose_filter(&mut self, key: Key) {
        let Mode::ChooseFilter { filters, cursor } = &mut self.mode else {
            return;
        };
        let chosen = match choose(&self.keymap, &mut self.pending, cursor, filters.len(), key) {
            Choice::Moving => return,
            Choice::Chosen(i) => Some(filters[i].clone()),
            Choice::Cancelled => None,
        };
        self.mode = Mode::Normal;
        let Some(filter) = chosen else { return };
        if let Err(e) = filter.parse(self.today) {
            return self.message(Level::Error, format!("{e:#}"));
        }
        self.open_search();
        self.search.input = LineInput::new(&format!("{} ", filter.query));
        // 今できることを選ぶためのものなので、未完了に絞る (CLI の `list --filter` と同じ)。
        self.search.status = search::StatusFilter::Open;
        self.search.run(false, self.today);
        self.search.typing = self.search.results.is_empty();
    }

    /// 今の検索語を保存する前に、名前を尋ねる。
    fn ask_filter_name(&mut self) {
        self.messages.clear();
        let text = self.search.input.text().trim();
        if text.is_empty() {
            return self.message(Level::Warning, "type search terms to save them as a filter".to_string());
        }
        // 保存するときは打ち終えたものとして読むので、途中の条件もここで知らせる。
        if let Err(e) = Query::parse(text, false, self.today) {
            return self.message(Level::Error, e.to_string());
        }
        self.mode = Mode::NewName {
            kind: NewKind::Filter,
            input: LineInput::new(""),
        };
    }

    fn save_filter(&mut self, name: &str) {
        self.messages.clear();
        let query = self.search.input.text().to_string();
        let saved =
            filters::require(self.filters_path.clone()).and_then(|path| filters::save(&path, name, &query, self.today));
        match saved {
            Ok(filter) => {
                self.mode = Mode::Normal;
                self.message(Level::Info, format!("saved the filter {}", filter.name));
            }
            // 名前を直せるように、入力は残す。
            Err(e) => self.message(Level::Error, format!("{e:#}")),
        }
    }

    /// ブラウザなどで開く。開くのは http(s) と mailto だけ (本文に書かれたファイルのパスなどを、
    /// 関連付けられたアプリで実行しないため)。
    fn open_url(&mut self, url: &str) {
        let lower = url.to_ascii_lowercase();
        if !["http://", "https://", "mailto:"].iter().any(|p| lower.starts_with(p)) {
            self.message(
                Level::Warning,
                format!("only http(s) and mailto links are opened: {url}"),
            );
            return;
        }
        match (self.opener)(url) {
            Ok(()) => self.message(Level::Info, format!("opened {url}")),
            Err(e) => self.message(Level::Error, format!("failed to open {url}: {e}")),
        }
    }

    /// 検索を開く。前の検索語と状態は残す (続きから絞り込めるように)。
    fn open_search(&mut self) {
        if self.screen != Screen::Search && self.search_stale {
            self.search.run(true, self.today);
            self.search_stale = false;
        }
        self.screen = Screen::Search;
        self.search.typing = true;
    }

    /// 検索の入力欄にいる間のキー。文字は入力欄へ入れ、打つたびに絞り込む。
    fn handle_search_input(&mut self, key: Key) {
        match (key.code, key.ctrl) {
            (KeyCode::Esc, _) => {
                self.screen = Screen::List;
                self.messages.clear();
            }
            // 結果の中へ移り、一覧と同じキーで操作する。
            (KeyCode::Enter, _) => {
                if !self.search.results.is_empty() {
                    self.search.typing = false;
                }
            }
            (KeyCode::Down, _) | (KeyCode::Char('n'), true) => self.move_cursor(1),
            (KeyCode::Up, _) | (KeyCode::Char('p'), true) => self.move_cursor(-1),
            (KeyCode::Char('s'), true) => self.ask_filter_name(),
            (KeyCode::Tab, _) => self.perform(Action::SwitchView),
            _ => {
                let before = self.search.input.text().to_string();
                self.search.input.handle(key);
                if self.search.input.text() != before {
                    self.search.run(false, self.today);
                }
            }
        }
    }

    fn sort(&mut self) {
        if self.screen == Screen::List && !self.tab().writable() {
            return;
        }
        let dues = self.write_undoable(true, &|_| "sorted todo.md".to_string(), |ws| {
            let dues = ops::check_dues(&ws.data_dir, &ws.names, ws.today, ws.auto_move_inbox_to_today)?;
            ops::sort_todo(&ws.data_dir, &ws.names, ws.today)?;
            Ok(dues)
        });
        if let Some(dues) = dues {
            let (mut warnings, mut notes) = (Vec::new(), Vec::new());
            writing::report_dues(&self.ws, &dues, &mut |m| warnings.push(m), |m| notes.push(m));
            notes.push("sorted todo.md".to_string());
            for n in notes {
                self.message(Level::Info, n);
            }
            for w in warnings {
                self.message(Level::Warning, w);
            }
        }
    }

    /// 操作したタスクを選ぶ (完了にすると ID が付いてキーが変わるため、返ってきたタスクで探す)。
    fn select_task(&mut self, task: &Task) {
        if let Some(id) = task.id.as_deref() {
            self.select_key(id);
        }
    }

    /// 今の画面でキーのタスクを選ぶ。
    fn select_key(&mut self, key: &str) {
        match self.screen {
            Screen::List => self.view_mut().select_key(key),
            Screen::Queue => self.queue.select_key(key),
            Screen::Search => self.search.select_key(key),
            Screen::Kanban => self.kanban.select_key(key),
            Screen::Calendar | Screen::Projects | Screen::Templates => false,
        };
    }

    /// ロックを取り、CLI の書き込むコマンドと同じ準備をしてから `op` を実行し、読み直す。
    /// 失敗したら知らせて `None`。
    fn write<T>(&mut self, checks_dues: bool, op: impl FnOnce(&Workspace) -> Result<T>) -> Option<T> {
        self.write_with(checks_dues, None, op)
    }

    /// [`App::write`] と同じ。`op` が変えたことを `u` で取り消せるように記録する (`describe` は [`writing::with_undo`] と同じ)。
    fn write_undoable<T>(
        &mut self,
        checks_dues: bool,
        describe: writing::Describe<T>,
        op: impl FnOnce(&Workspace) -> Result<T>,
    ) -> Option<T> {
        self.write_with(checks_dues, Some(describe), op)
    }

    fn write_with<T>(
        &mut self,
        checks_dues: bool,
        describe: Option<writing::Describe<T>>,
        op: impl FnOnce(&Workspace) -> Result<T>,
    ) -> Option<T> {
        self.check_date();
        if let Some(e) = &self.config_error {
            let text = format!("{e}; fix it before changing tasks");
            self.message(Level::Error, text);
            return None;
        }
        let (mut warnings, mut notes) = (Vec::new(), Vec::new());
        let result = writing::ensure_writable(&self.ws)
            .and_then(|()| Ok(Lock::acquire(self.ws.data_dir.root(), LOCK_WAIT)?))
            .and_then(|lock| {
                writing::run_locked(
                    &self.ws,
                    lock,
                    checks_dues,
                    describe,
                    &mut |m| warnings.push(m),
                    &mut |m| notes.push(m),
                    || op(&self.ws),
                )
            });
        for n in notes {
            self.message(Level::Info, n);
        }
        for w in warnings {
            self.message(Level::Warning, w);
        }
        // 失敗しても読み直す (他で書き換えられていて見つからなかった場合に、今の内容を出すため)。
        self.reload();
        match result {
            Ok((value, prepared)) => {
                self.note_prepared(prepared);
                Some(value)
            }
            Err(e) => {
                self.message(Level::Error, format!("{e:#}"));
                None
            }
        }
    }

    fn try_rollover(&mut self) {
        if self.config_error.is_some() || writing::ensure_writable(&self.ws).is_err() {
            // 書き込めない理由は、読み込んだときに警告してある。
            self.rollover_pending = false;
            return;
        }
        let lock = match Lock::try_acquire(self.ws.data_dir.root()) {
            Ok(Some(lock)) => lock,
            // Neovim 版などが持っている。次の確認でやり直す。
            Ok(None) => return,
            Err(e) => {
                self.rollover_pending = false;
                self.message(Level::Error, e.to_string());
                return;
            }
        };
        self.rollover_pending = false;
        let (mut warnings, mut notes) = (Vec::new(), Vec::new());
        let result = writing::run_locked(
            &self.ws,
            lock,
            false,
            None,
            &mut |m| warnings.push(m),
            &mut |m| notes.push(m),
            || Ok(()),
        );
        for n in notes {
            self.message(Level::Info, n);
        }
        for w in warnings {
            self.message(Level::Warning, w);
        }
        match result {
            Ok(((), prepared)) => self.note_prepared(prepared),
            Err(e) => self.message(Level::Error, format!("{e:#}")),
        }
        self.reload();
    }

    /// 書き込む前の準備で日次の整理が inbox.md のタスクを警告したら、その日はもう知らせない。
    fn note_prepared(&mut self, prepared: writing::Prepared) {
        if prepared.inbox_due_warned {
            self.inbox_noticed = Some(self.today);
        }
    }

    /// 変わったファイルだけを読み直す。gtodo.json か .state.json が変わったとき (と日付が
    /// 変わったとき) は、セクション名などの設定から読み直す。
    fn reload(&mut self) {
        let mut now = [None; WATCHED];
        for (i, kind) in WATCHED_DOCS.iter().enumerate() {
            now[i] = Some(stamp(&self.ws.data_dir.path(*kind)));
        }
        now[SETTINGS] = Some(stamp(&self.ws.data_dir.settings_file()));
        now[STATE] = Some(stamp(&self.ws.data_dir.state_file()));

        let reopen = self.today != self.opened_date
            || now[SETTINGS] != self.stamps[SETTINGS]
            || now[STATE] != self.stamps[STATE];
        // 文書の解析は、セクション名と (相対的な期日を解決する) 日付で決まる。.state.json は
        // Neovim 版が通知のたびなどに書き換えるので、それだけで全部を読み直さない。
        let mut reparse = false;
        if reopen {
            self.opened_date = self.today;
            let mut warnings = Vec::new();
            match Workspace::open(self.data_dir.clone(), self.today, &mut |m| warnings.push(m)) {
                Ok(ws) => {
                    reparse = ws.names != self.ws.names || ws.today != self.ws.today;
                    self.ws = ws;
                    self.config_error = None;
                }
                Err(e) => {
                    let text = format!("{e:#}");
                    if self.config_error.as_ref() != Some(&text) {
                        self.message(Level::Error, format!("{text}; showing the tasks as read before"));
                    }
                    self.config_error = Some(text);
                }
            }
            for w in warnings {
                self.config_warning(w);
            }
        }
        let mut queue_changed = false;
        let mut search_changed = false;
        let mut kanban_changed = false;
        for (i, kind) in WATCHED_DOCS.iter().enumerate() {
            if reparse || now[i] != self.stamps[i] {
                self.load(*kind);
                queue_changed |= matches!(kind, FileKind::Inbox | FileKind::Todo);
                search_changed |= SEARCH_FILES.contains(kind);
                // カンバンに出るのは todo.md と done.md (inbox.md は出さない)。
                kanban_changed |= matches!(kind, FileKind::Todo | FileKind::Done);
                self.projects_stale |= matches!(kind, FileKind::Inbox | FileKind::Todo | FileKind::Done);
            }
        }
        if kanban_changed {
            if self.screen == Screen::Kanban {
                self.kanban.rebuild(&self.tabs);
            } else {
                self.kanban_stale = true;
            }
        }
        if search_changed {
            if self.screen == Screen::Search {
                self.search.run(true, self.today);
            } else {
                self.search_stale = true;
            }
        }
        // inbox.md と todo.md を読み終えてから作り直す。片方ずつ作り直すと、inbox.md から
        // todo.md へ移したタスクが途中でどちらにも無くなり、選んでいたタスクを見失う。
        if queue_changed || reparse {
            // 開いていない間は作り直さない (開くときに作る)。
            if self.screen == Screen::Queue {
                self.refresh_queue();
            } else {
                self.queue_stale = true;
            }
            if self.screen == Screen::Calendar {
                self.refresh_calendar();
            } else {
                self.calendar_stale = true;
            }
        }
        self.stamps = now;
    }

    fn load(&mut self, kind: FileKind) {
        let doc = match self.ws.load(kind) {
            Ok(doc) => doc,
            Err(e) => {
                self.message(Level::Error, format!("{e:#}"));
                Document::default()
            }
        };
        // 検索のための正規化は、読み込んだときに 1 回だけ行う (打つたびには行わない)。
        // 一覧のタブの行は検索の対象から作り、タスクを共有する。
        let index = SEARCH_FILES
            .contains(&kind)
            .then(|| search::index(kind, &doc, &self.ws.names));
        for (i, tab) in TABS.iter().enumerate() {
            if tab.file() != kind {
                continue;
            }
            let view = &mut self.tabs[i];
            let selected = view.selected().map(|r| r.key.clone());
            view.rows = match &index {
                Some(entries) => rows_from(*tab, entries),
                None => rows(*tab, &doc),
            };
            if !selected.is_some_and(|k| view.select_key(&k)) {
                view.clamp();
            }
        }
        if let Some(entries) = index {
            self.search.set_part(kind, entries);
        }
        match kind {
            FileKind::Inbox => self.inbox_doc = doc,
            FileKind::Todo => self.todo_doc = doc,
            _ => {}
        }
    }

    /// 警告を最下段に出す。
    pub fn warn(&mut self, text: String) {
        self.message(Level::Warning, text);
    }

    fn config_warning(&mut self, text: String) {
        if self.seen_warnings.insert(text.clone()) {
            self.message(Level::Warning, text);
        }
    }

    fn message(&mut self, level: Level, text: String) {
        let message = Message { level, text };
        if self.messages.last() != Some(&message) {
            self.messages.push(message);
        }
    }
}

/// 小窓の並びから選ぶキーの結果。
enum Choice {
    Moving,
    Chosen(usize),
    Cancelled,
}

/// 小窓の並びから選ぶ。矢印 (と下へ・上への動作のキー) で選んで `Enter`、または番号。それ以外のキーで取り消す。
fn choose(keymap: &Keymap, pending: &mut Vec<Key>, cursor: &mut usize, len: usize, key: Key) -> Choice {
    let step = match key.code {
        KeyCode::Down => 1,
        KeyCode::Up => -1,
        KeyCode::Enter => {
            pending.clear();
            return Choice::Chosen(*cursor);
        }
        KeyCode::Char(c @ '1'..='9') => {
            pending.clear();
            let i = c as usize - '1' as usize;
            return if i < len { Choice::Chosen(i) } else { Choice::Cancelled };
        }
        _ => match keymap.feed(pending, key) {
            Fed::Pending => return Choice::Moving,
            Fed::Action(Action::Down) => 1,
            Fed::Action(Action::Up) => -1,
            _ => {
                pending.clear();
                return Choice::Cancelled;
            }
        },
    };
    *cursor = cursor.saturating_add_signed(step).min(len - 1);
    Choice::Moving
}

fn stamp(path: &std::path::Path) -> Option<Stamp> {
    // 状態を取れないファイルは無いものとして扱う。取れるようになれば変わったとみなして読み直す。
    Stamp::of(path).ok().flatten()
}

/// 検索の対象でないファイル (cancelled.md) のタブに出すタスク。新しいものから (ファイルの末尾が新しい)。
fn rows(tab: Tab, doc: &Document) -> Vec<Row> {
    let mut rows: Vec<Row> = entries(tab.file(), doc)
        .map(|e| Row {
            key: task_key(e.task(), &e.item.line),
            task: Rc::new(e.task().clone()),
        })
        .collect();
    rows.reverse();
    rows
}

/// 検索の対象から、タブに出す行を作る (検索の対象は、一覧と同じ順に並べてある)。
fn rows_from(tab: Tab, entries: &[search::Entry]) -> Vec<Row> {
    entries
        .iter()
        .filter(|e| match tab {
            Tab::Section(key) => e.section == Some(key),
            _ => true,
        })
        .map(|e| e.row.clone())
        .collect()
}
