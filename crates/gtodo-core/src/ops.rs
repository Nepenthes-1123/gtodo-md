//! `data_dir` のファイルを読み、[`crate::logic`] の操作をして書き戻す (Lua 版 `logic/` の各ファイル操作)。
//!
//! ロックは取らない。Neovim 版の自動処理と重ならないよう、呼び出し元が
//! [`crate::lock::Lock`] を持ったまま呼ぶ。

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};

use chrono::NaiveDate;

use crate::atomic::{self, WriteError};
use crate::document::{Document, Item, Section, TaskItem};
use crate::guard::{self, Landmarks};
use crate::key::{self, FindError};
use crate::logic::{completion, due, history, sort};
use crate::lua_compat;
use crate::project;
use crate::recurring;
use crate::sections::{SectionKey, SectionNames};
use crate::split;
use crate::store::{self, DataDir, FileKind, RawFile, ReadError, Stamp};
use crate::task::{self, Status, Task};
use crate::template;

#[derive(Debug, thiserror::Error)]
pub enum OpError {
    #[error(transparent)]
    Read(#[from] ReadError),
    #[error(transparent)]
    Write(#[from] WriteError),
    #[error(transparent)]
    Find(#[from] FindError),
    #[error("{key:?} is in {}; tasks moved there cannot be changed", file.file_name())]
    Archived { key: String, file: FileKind },
    #[error("no task in cancelled.md matches the key {0:?}")]
    NotCancelled(String),
    #[error("{0} is already completed")]
    AlreadyCompleted(String),
    #[error("{0} is not completed")]
    NotCompleted(String),
    #[error("{0} is completed; completed tasks cannot be moved")]
    MoveCompleted(String),
    #[error("{0} is completed; completed tasks cannot be split")]
    SplitCompleted(String),
    #[error("no subtasks were given, so nothing was split")]
    NoSubtasks,
    #[error(transparent)]
    Project(#[from] ProjectError),
    /// 書き換えた行を読み直すと別のタスクになる (本文の先頭の `(C)` が、優先度を消すと優先度として読まれるなど)。
    #[error("the edited task would be read back differently, so it was not written: {0}")]
    Unwritable(String),
    /// 2 ファイルにまたがる移動で、追記した後の削除に失敗した。削除できなかったタスクは両方のファイルにある。
    #[error(
        "the tasks were added to {} but some could not be removed from where they were, so they may appear in both files; remove the duplicates by hand: {source}",
        added.display()
    )]
    PartiallyMoved { added: PathBuf, source: WriteError },
}

/// 手で編集した内容 ([`write_edited`]) を書かなかった理由。
#[derive(Debug, thiserror::Error)]
pub enum EditedError {
    /// Neovim 版の保存時の検証に通らない。直せば書ける。
    #[error("{}", .0.join("; "))]
    Invalid(Vec<String>),
    #[error(transparent)]
    Write(#[from] WriteError),
}

/// 手で編集できるファイル (TUI の `$EDITOR`)。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EditTarget {
    Data(FileKind),
    /// プロジェクトファイル。タグは [`project::check_tag`] を通ったもの。
    Project(String),
    /// テンプレート。名前は [`template::check_name`] を通ったもの。
    Template(String),
}

impl EditTarget {
    pub fn path(&self, data_dir: &DataDir) -> PathBuf {
        match self {
            EditTarget::Data(kind) => data_dir.path(*kind),
            EditTarget::Project(tag) => project::path(data_dir, tag),
            EditTarget::Template(name) => template::path(data_dir, name),
        }
    }

    /// 知らせに出す名前 (データディレクトリからの相対パス。`todo.md`・`projects/site.md`)。
    pub fn name(&self) -> String {
        match self {
            EditTarget::Data(kind) => kind.file_name().to_string(),
            EditTarget::Project(tag) => format!("{}/{tag}.md", project::DIR),
            EditTarget::Template(name) => format!("{}/{name}.md", template::DIR),
        }
    }

    /// ファイル名 (`todo.md`・`site.md`)。編集するコピーに同じ名前を付けるため。
    pub fn file_name(&self) -> String {
        match self {
            EditTarget::Data(kind) => kind.file_name().to_string(),
            EditTarget::Project(tag) => format!("{tag}.md"),
            EditTarget::Template(name) => format!("{name}.md"),
        }
    }
}

/// 利用者が手で編集した内容 `edited` で `target` のファイルを置き換える (TUI の `$EDITOR`)。
/// `original` は編集を始めたときに読んだ内容。
///
/// Neovim 版の保存時の検証と同じ規則 ([`guard::hand_edit_problems`]・[`project::hand_edit_problems`]) で
/// 確かめ、通らなければ書かない。読んだときからファイルが変わっていれば書かない ([`WriteError::Changed`])。
/// 内容は手を加えずに (改行も ID も変えずに) 書く。Neovim 版で `:w` したときと同じく、並べ替えや期日の
/// チェックもしない。
pub fn write_edited(
    data_dir: &DataDir,
    names: &SectionNames,
    target: &EditTarget,
    original: &RawFile,
    edited: &[u8],
) -> Result<(), EditedError> {
    // 読めない文字があると、以後 gtodo がこのファイルを読めなくなる。
    let after =
        std::str::from_utf8(edited).map_err(|_| EditedError::Invalid(vec!["the file is not valid UTF-8".into()]))?;
    let before = store::split_lines(&String::from_utf8_lossy(&original.bytes));
    let after = store::split_lines(after);
    let problems = match target {
        EditTarget::Data(kind) => guard::hand_edit_problems(*kind, &before, &after, names),
        EditTarget::Project(tag) => project::hand_edit_problems(tag, &before, &after),
        // テンプレートは Neovim 版にも保存時の検証が無い。
        EditTarget::Template(_) => Vec::new(),
    };
    if !problems.is_empty() {
        return Err(EditedError::Invalid(problems));
    }
    atomic::write_bytes(&target.path(data_dir), edited, original.stamp.as_ref())?;
    Ok(())
}

/// プロジェクトファイルを作れない・書き換えられないとき。
#[derive(Debug, thiserror::Error)]
pub enum ProjectError {
    #[error(transparent)]
    Tag(#[from] project::TagError),
    #[error("no project file for {0:?} (projects/{0}.md)")]
    NotFound(String),
    #[error("{} already exists", .0.display())]
    Exists(PathBuf),
    #[error("projects/{tag}.md: {source}")]
    Status { tag: String, source: project::StatusError },
    #[error(transparent)]
    Read(#[from] ReadError),
    #[error(transparent)]
    Write(#[from] WriteError),
}

/// テンプレートを作れない・動かせないとき。
#[derive(Debug, thiserror::Error)]
pub enum TemplateError {
    #[error(transparent)]
    Name(#[from] template::NameError),
    #[error("no template named {0:?}")]
    NotFound(String),
    #[error("{} already exists", .0.display())]
    Exists(PathBuf),
    #[error("template {0:?} is archived; restore it or choose a different name")]
    Archived(String),
    #[error("failed to {op} {}: {source}", path.display())]
    Io {
        op: &'static str,
        path: PathBuf,
        source: std::io::Error,
    },
    #[error(transparent)]
    Write(#[from] WriteError),
}

/// `templates/<name>.md` を Lua 版と同じ記法メモで作る。すでにあればエラー (上書きしない)。作ったパスを返す。
/// アーカイブした同じ名前のテンプレートがあれば作らない (Lua 版と同じ。作るとどちらも動かせなくなるため)。
pub fn create_template(data_dir: &DataDir, name: &str) -> Result<PathBuf, TemplateError> {
    let name = template::check_name(name)?;
    if template::archived_path(data_dir, name).exists() {
        return Err(TemplateError::Archived(name.to_string()));
    }
    let path = template::path(data_dir, name);
    let dir = data_dir.root().join(template::DIR);
    std::fs::create_dir_all(&dir).map_err(|source| TemplateError::Io {
        op: "create",
        path: dir,
        source,
    })?;
    match atomic::write_bytes(&path, template::seed().as_bytes(), None) {
        Ok(_) => Ok(path),
        Err(WriteError::Changed { .. }) => Err(TemplateError::Exists(path)),
        Err(e) => Err(e.into()),
    }
}

/// テンプレートをアーカイブする (`templates/archive/` へ動かす)。`restore` なら戻す。
/// 行き先に同じ名前のファイルがあれば動かさない (上書きしない)。
pub fn move_template(data_dir: &DataDir, name: &str, restore: bool) -> Result<(), TemplateError> {
    let name = template::check_name(name)?;
    let (src, dst) = if restore {
        (template::archived_path(data_dir, name), template::path(data_dir, name))
    } else {
        (template::path(data_dir, name), template::archived_path(data_dir, name))
    };
    if !src.is_file() {
        return Err(TemplateError::NotFound(name.to_string()));
    }
    if let Some(dir) = dst.parent() {
        std::fs::create_dir_all(dir).map_err(|source| TemplateError::Io {
            op: "create",
            path: dir.to_path_buf(),
            source,
        })?;
    }
    move_no_replace(&src, &dst)
}

/// `src` を `dst` へ動かす。`dst` がすでにあれば動かさない (Lua 版 `io.move_file_no_replace` と同じ手順)。
///
/// 先に `dst` を排他的に作って場所を押さえてから、`src` をその上に rename する。確かめてから動かすと、
/// その間に他のプロセスが作った `dst` を置き換えて消してしまうため。
///
/// 中身を書くのではなくファイルを動かすだけなので、`atomic.rs` (読んだ時点との照合と一時ファイルからの
/// 置き換え) は通さない。rename 自体がアトミックで、行き先は排他的に押さえてある。
fn move_no_replace(src: &Path, dst: &Path) -> Result<(), TemplateError> {
    match std::fs::OpenOptions::new().write(true).create_new(true).open(dst) {
        Ok(_) => {}
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
            return Err(TemplateError::Exists(dst.to_path_buf()));
        }
        Err(source) => {
            return Err(TemplateError::Io {
                op: "create",
                path: dst.to_path_buf(),
                source,
            });
        }
    }
    std::fs::rename(src, dst).map_err(|source| {
        // 押さえただけの空のファイルを残さない (src にはまだ触れていない)。
        let _ = std::fs::remove_file(dst);
        TemplateError::Io {
            op: "move",
            path: src.to_path_buf(),
            source,
        }
    })
}

/// テンプレートから作ったタスクを inbox.md の末尾へ足す。足したタスクの ID を返す。
///
/// Lua 版は行をそのまま末尾へ足すが、ここでは `add_task` と同じく文書として書く (ID はほかのタスクと
/// 重ならないものを先に決め、知らせた ID と書いた ID が食い違わないようにする)。
pub fn insert_tasks(
    data_dir: &DataDir,
    names: &SectionNames,
    today: NaiveDate,
    tasks: Vec<Task>,
) -> Result<Vec<String>, OpError> {
    let mut inbox = Loaded::read(data_dir, FileKind::Inbox, names, today)?;
    let todo = Loaded::read(data_dir, FileKind::Todo, names, today)?;
    let mut ids = Vec::new();
    for mut task in tasks {
        let id = loop {
            let id = unused_id(&[&inbox.doc, &todo.doc]);
            if !ids.contains(&id) {
                break id;
            }
        };
        task.id = Some(id.clone());
        ids.push(id);
        inbox.doc.preamble.push(Item::Task(Box::new(TaskItem {
            line: task.clone().serialize(),
            task,
            lnum: 0,
        })));
    }
    inbox.write()?;
    Ok(ids)
}

/// [`create_recurring`] の結果。
#[derive(Debug, Default)]
pub struct RecurringOutcome {
    /// inbox.md へ足したタスクの ID (足した順)。
    pub ids: Vec<String>,
    /// タスクを足したテンプレートと、その回の日。
    pub created: Vec<(String, NaiveDate)>,
    /// 飛ばしたテンプレートと、その理由。
    pub skipped: Vec<(String, String)>,
    /// 新しい記録 (`.state.json` の `recurring`)。呼び出し元が、inbox.md へ書いた後に記録する。
    pub records: BTreeMap<String, String>,
}

/// 定期タスクのテンプレート (`templates/*.md` のうち `type: recurring` のもの) から、`today` の分までの
/// タスクを inbox.md へ足す (Lua 版 `recurring.lua` と同じ規則)。
///
/// `recorded` (どの日まで確かめたか) より後で今日までに当たる日のうち、最後の 1 回分だけを足す。
/// 記録の無いテンプレートは今日の分だけを見る。相対の期日はその回の日から数える。`{{名前}}` は
/// フロントマターの `values:` の値で埋め、値の無い名前やタグにできない値があれば、そのテンプレートは
/// 飛ばして記録も進めない。テンプレートは名前の順に読む (Lua 版と同じ結果にするため)。
///
/// 新しい記録は、アーカイブ・削除したテンプレートの分を含めずに作り直す (復元したときに、アーカイブして
/// いた間の回をさかのぼって作らないように)。記録は前へだけ進める (時計が戻っても戻さない)。
/// `.state.json` へは書かない: 呼び出し元が、inbox.md へ書いた後に記録する (先に記録すると、足す前に
/// 止まったときにその回が失われる。後なら重複で済む — `append_then_remove` と同じ判断)。
pub fn create_recurring(
    data_dir: &DataDir,
    names: &SectionNames,
    today: NaiveDate,
    recorded: &BTreeMap<String, String>,
) -> Result<RecurringOutcome, OpError> {
    let dir = data_dir.root().join(template::DIR);
    let mut template_names = template::list_names(&dir).map_err(|source| ReadError::Io {
        path: dir.clone(),
        source,
    })?;
    template_names.sort();

    let mut outcome = RecurringOutcome::default();
    let mut tasks = Vec::new();
    let today_str = today.format("%Y-%m-%d").to_string();
    for name in template_names {
        let def = match store::read_file(&template::path(data_dir, &name)) {
            Ok(file) => recurring::read_definition(&file.lines),
            Err(e) => {
                // 読めないものは、直るまで記録を動かさない (Lua 版は読めないと空のテンプレートとして扱う)。
                outcome.skipped.push((name.clone(), e.to_string()));
                if let Some(last) = recorded.get(&name) {
                    outcome.records.insert(name, last.clone());
                }
                continue;
            }
        };
        if let Some(error) = def.error {
            // 直るまで記録は動かさない (直った後に、逃した回の最後の 1 回分を作る)。
            outcome.skipped.push((name.clone(), error));
            if let Some(last) = recorded.get(&name) {
                outcome.records.insert(name, last.clone());
            }
            continue;
        }
        let (true, Some(rules)) = (def.recurring, def.rules.as_deref()) else {
            continue;
        };
        let last = recorded.get(&name);
        let after = last.and_then(|d| NaiveDate::parse_from_str(d, "%Y-%m-%d").ok());
        let mut advance = true;
        if let Some(occurrence) = recurring::latest_occurrence(rules, after, today) {
            match placeholder_values(&def) {
                Ok(values) => {
                    let found = template::tasks(&def.body, occurrence, &values);
                    if found.is_empty() {
                        outcome.skipped.push((name.clone(), "no task lines".into()));
                    } else {
                        tasks.extend(found);
                        outcome.created.push((name.clone(), occurrence));
                    }
                }
                Err(reason) => {
                    outcome.skipped.push((name.clone(), reason));
                    advance = false;
                }
            }
        }
        let record = match last {
            // 時計が戻った場合でも、記録は前へだけ進める (日付の文字列は辞書順で比べられる)。
            Some(last) if !advance || last.as_str() > today_str.as_str() => last.clone(),
            None if !advance => continue,
            _ => today_str.clone(),
        };
        outcome.records.insert(name, record);
    }
    if !tasks.is_empty() {
        outcome.ids = insert_tasks(data_dir, names, today, tasks)?;
    }
    Ok(outcome)
}

/// テンプレートの `{{名前}}` に入れる値を、フロントマターの `values:` から決める。
fn placeholder_values(def: &recurring::Definition) -> Result<HashMap<String, String>, String> {
    let mut values = HashMap::new();
    for name in template::placeholder_names(&def.body) {
        let raw = def
            .values
            .get(&name)
            .ok_or_else(|| format!("no value for {{{{{name}}}}} under 'values:'"))?;
        let value = template::check_value(&name, raw).map_err(|e| e.to_string())?;
        values.insert(name, value);
    }
    Ok(values)
}

/// `projects/<tag>.md` を Lua 版と同じ雛形で作る。すでにあればエラー (上書きしない)。作ったパスを返す。
pub fn create_project(data_dir: &DataDir, tag: &str, today: NaiveDate) -> Result<PathBuf, ProjectError> {
    let tag = project::check_tag(tag)?;
    let path = project::path(data_dir, &tag);
    let dir = data_dir.root().join(project::DIR);
    std::fs::create_dir_all(&dir).map_err(|source| WriteError::Io {
        op: "create",
        path: dir,
        source,
    })?;
    match atomic::write_bytes(&path, project::template(&tag, today).as_bytes(), None) {
        Ok(_) => Ok(path),
        // 書く直前にできていた (確かめてから書くまでの間に、他のプロセスが作ったものを含む)。
        Err(WriteError::Changed { .. }) => Err(ProjectError::Exists(path)),
        Err(e) => Err(e.into()),
    }
}

/// `projects/<tag>.md` の `status:` を書き換える (アーカイブ・復元)。書き換えたか (すでにその値なら偽) を返す。
pub fn set_project_status(data_dir: &DataDir, tag: &str, status: &str) -> Result<bool, ProjectError> {
    // Neovim 版で作った、作るときの規則に合わない名前のファイルもアーカイブできるように。
    let tag = project::check_existing(lua_compat::trim(tag))?;
    let path = project::path(data_dir, &tag);
    let file = store::read_file(&path)?;
    let Some(stamp) = file.stamp else {
        return Err(ProjectError::NotFound(tag));
    };
    let lines = project::with_status(&file.lines, status).map_err(|source| ProjectError::Status {
        tag: tag.clone(),
        source,
    })?;
    match lines {
        Some(lines) => {
            atomic::write_lines(&path, &lines, file.crlf, Some(&stamp))?;
            Ok(true)
        }
        None => Ok(false),
    }
}

/// 無いファイルを Lua 版 `io.ensure_files` と同じ雛形で作る。
///
/// 雛形が無いまま他の操作をすると、見出しの無いファイルができる。Neovim 版はファイルがあれば
/// 雛形を作らないため、`# Todo` やセクションの見出しが欠けたまま残る。
pub fn ensure_files(data_dir: &DataDir, names: &SectionNames) -> Result<(), WriteError> {
    for kind in [FileKind::Inbox, FileKind::Todo, FileKind::Done, FileKind::Cancelled] {
        let path = data_dir.path(kind);
        let exists = Stamp::of(&path)
            .map_err(|source| WriteError::Io {
                op: "check",
                path: path.clone(),
                source,
            })?
            .is_some();
        if !exists {
            match atomic::write_lines(&path, &template(kind, names), false, None) {
                // 確かめた後に Neovim 版が作った。Neovim 版は雛形をロックを取らずに作る。
                Ok(_) | Err(WriteError::Changed { .. }) => {}
                Err(e) => return Err(e),
            }
        }
    }
    Ok(())
}

fn template(kind: FileKind, names: &SectionNames) -> Vec<String> {
    let title = |t: &str| vec![t.to_string(), String::new()];
    match kind {
        FileKind::Inbox => title("# Inbox"),
        FileKind::Done => title("# Done"),
        FileKind::Cancelled => title("# Cancelled"),
        // Lua 版はこのファイルだけ末尾に空行を付けない。
        FileKind::Todo => std::iter::once("# Todo".to_string())
            .chain(
                SectionKey::ALL
                    .into_iter()
                    .flat_map(|k| [String::new(), format!("## {}", names.name(k))]),
            )
            .collect(),
    }
}

/// タスクの追加先。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Destination {
    /// inbox.md の、最初の `##` 見出しより前の末尾。
    Inbox,
    /// todo.md のセクションの末尾。
    Section(SectionKey),
}

/// タスクを追加し、付けた ID を返す (Lua 版 `init.lua` の `add_or_edit_task` の新規追加)。
/// todo.md へ加えたら並べ替える。inbox.md への追加後の期日のチェックは呼び出し元が行う。
///
/// セクションの見出しが無ければ末尾に作る。作らずに加えると、書き出すときにそのセクションが
/// 書かれずタスクが消える (Lua 版も末尾に作る。以前は失っていた)。
pub fn add_task(
    data_dir: &DataDir,
    names: &SectionNames,
    today: NaiveDate,
    mut task: Task,
    to: Destination,
) -> Result<String, OpError> {
    let kind = match to {
        Destination::Inbox => FileKind::Inbox,
        Destination::Section(_) => FileKind::Todo,
    };
    let mut file = Loaded::read(data_dir, kind, names, today)?;
    // 書き出すときにファイル内の重複として振り直されると、利用者に知らせた ID と食い違うため、
    // 使われていない ID を先に決める。inbox のタスクは期日が来ると todo.md へ移るので、両方を避ける。
    let other = match kind {
        FileKind::Inbox => FileKind::Todo,
        _ => FileKind::Inbox,
    };
    let other = Loaded::read(data_dir, other, names, today)?;
    let id = unused_id(&[&file.doc, &other.doc]);
    task.id = Some(id.clone());
    let item = Item::Task(Box::new(TaskItem {
        line: task.clone().serialize(),
        task,
        lnum: 0,
    }));

    match to {
        Destination::Inbox => file.doc.preamble.push(item),
        Destination::Section(key) => {
            section_items(&mut file.doc, names.name(key)).push(item);
            sort::sort_sections(&mut file.doc);
        }
    }
    file.write()?;
    Ok(id)
}

/// 名前のセクションの項目を返す。見出しが無ければ末尾に作る。
fn section_items<'a>(doc: &'a mut Document, name: &str) -> &'a mut Vec<Item> {
    let i = match doc.sections.iter().position(|s| s.name == name) {
        Some(i) => i,
        None => {
            doc.sections.push(Section {
                name: name.to_string(),
                items: Vec::new(),
            });
            doc.sections.len() - 1
        }
    };
    &mut doc.sections[i].items
}

/// どの文書でも使われていない ID を発行する。
fn unused_id(docs: &[&Document]) -> String {
    let used: HashSet<&str> = docs
        .iter()
        .flat_map(|doc| doc.tasks().filter_map(|(_, t)| t.task.id.as_deref()))
        .collect();
    loop {
        let id = task::generate_id();
        if !used.contains(id.as_str()) {
            return id;
        }
    }
}

/// キーで指定したタスクを完了にする (Lua 版 `editor.lua` の完了トグル)。完了にしたタスクを返す。
pub fn complete(data_dir: &DataDir, names: &SectionNames, today: NaiveDate, key: &str) -> Result<Task, OpError> {
    set_status(data_dir, names, today, key, Status::Done)
}

/// キーで指定した完了済みのタスクを未完了に戻す (Lua 版 `editor.lua` の完了トグル)。戻したタスクを返す。
///
/// done.md へ移った後のタスクは対象にしない (Lua 版も done.md からは戻さない)。
pub fn reopen(data_dir: &DataDir, names: &SectionNames, today: NaiveDate, key: &str) -> Result<Task, OpError> {
    set_status(data_dir, names, today, key, Status::Open)
}

/// 操作の対象を inbox.md と todo.md から探す。見つからなければ done.md と cancelled.md も探し、
/// そこにあれば、`gtodo list` し直すよう案内する代わりにその旨を伝える (日付が変わった後の
/// 日次の整理で、完了にしたタスクが done.md へ移っていることがある)。
fn locate(
    data_dir: &DataDir,
    names: &SectionNames,
    today: NaiveDate,
    inbox: &Document,
    todo: &Document,
    key: &str,
) -> Result<key::Location, OpError> {
    match key::find(&[(FileKind::Inbox, inbox), (FileKind::Todo, todo)], key) {
        // 短すぎるキーも、手で書いた短い ID と完全に一致するタスクが移った後かもしれない。
        Err(e @ (FindError::NotFound(_) | FindError::LineChanged(_) | FindError::TooShort(_))) => {
            for kind in [FileKind::Done, FileKind::Cancelled] {
                let archive = Loaded::read(data_dir, kind, names, today)?;
                if !matches!(
                    key::find(&[(kind, &archive.doc)], key),
                    Err(FindError::NotFound(_) | FindError::LineChanged(_) | FindError::TooShort(_))
                ) {
                    return Err(OpError::Archived {
                        key: key.to_string(),
                        file: kind,
                    });
                }
            }
            Err(e.into())
        }
        other => Ok(other?),
    }
}

fn set_status(
    data_dir: &DataDir,
    names: &SectionNames,
    today: NaiveDate,
    key: &str,
    status: Status,
) -> Result<Task, OpError> {
    let mut inbox = Loaded::read(data_dir, FileKind::Inbox, names, today)?;
    let mut todo = Loaded::read(data_dir, FileKind::Todo, names, today)?;
    let at = locate(data_dir, names, today, &inbox.doc, &todo.doc, key)?;
    let id = unused_id(&[&inbox.doc, &todo.doc]);
    let file = match at.file {
        FileKind::Inbox => &mut inbox,
        _ => &mut todo,
    };

    let items = file.items_mut(at.section);
    let Item::Task(item) = &mut items[at.index] else {
        unreachable!("key::find only returns tasks");
    };
    match (item.task.status, status) {
        (Status::Done, Status::Done) => return Err(OpError::AlreadyCompleted(key.to_string())),
        (Status::Open, Status::Open) => return Err(OpError::NotCompleted(key.to_string())),
        _ => {}
    }
    let task = &mut item.task;
    task.status = status;
    task.completed_at = match status {
        Status::Done => Some(today.format("%Y-%m-%d").to_string()),
        Status::Open => None,
    };
    // 書き出すときにファイル内の重複として振り直されると、利用者に知らせた ID と食い違うため、先に決める。
    task.id.get_or_insert(id);
    let result = task.clone();
    let (lnum, line) = (item.lnum, task.clone().serialize());

    match at.file {
        // Lua 版と同じく、todo.md では書き戻す前にそのセクションだけを並べ替える。
        FileKind::Todo => {
            sort::sort_items(items);
            file.write()?;
        }
        // Lua 版はバッファの 1 行だけを書き換えて保存する。ファイル全体を整形し直すと、
        // 開いている Neovim のバッファの他の行まで書き換わる。
        _ => {
            file.lines[lnum - 1] = line;
            file.write_lines()?;
        }
    }
    Ok(result)
}

/// キーで指定したタスクを cancelled.md の今月の見出しへ移す (Lua 版 `editor.lua` の
/// `cancel_current_task`)。移したタスクを返す。
pub fn cancel(data_dir: &DataDir, names: &SectionNames, today: NaiveDate, key: &str) -> Result<Task, OpError> {
    let mut inbox = Loaded::read(data_dir, FileKind::Inbox, names, today)?;
    let mut todo = Loaded::read(data_dir, FileKind::Todo, names, today)?;
    let at = locate(data_dir, names, today, &inbox.doc, &todo.doc, key)?;
    let id = unused_id(&[&inbox.doc, &todo.doc]);
    let file = match at.file {
        FileKind::Inbox => &mut inbox,
        _ => &mut todo,
    };
    let Item::Task(item) = file.items_mut(at.section).remove(at.index) else {
        unreachable!("key::find only returns tasks");
    };
    let mut task = item.task;
    task.cancelled = Some(today.format("%Y-%m-%d").to_string());
    task.id.get_or_insert(id);
    let result = task.clone();

    let cancelled_path = data_dir.path(FileKind::Cancelled);
    let append = || -> Result<(), OpError> {
        let cancelled = store::read_file(&cancelled_path)?;
        let mut lines = cancelled.lines.clone();
        // 完了タスクと違い、タスクの日付ではなくキャンセルした日の月へ入れる (Lua 版と同じ)。
        let month = today.format("%Y-%m").to_string();
        history::insert_tasks(&mut lines, "Cancelled", &month, &mut [task]);
        write_history(&cancelled_path, FileKind::Cancelled, &cancelled, &lines, names)
    };
    let remove = || -> Result<(), OpError> {
        match at.file {
            FileKind::Todo => file.write()?,
            // set_status で 1 行だけを書き換えるのと同じ理由。
            _ => {
                file.lines.remove(item.lnum - 1);
                file.write_lines()?;
            }
        }
        Ok(())
    };
    append_then_remove(data_dir.root(), cancelled_path.clone(), append, remove)?;
    Ok(result)
}

/// キーで指定したタスクを cancelled.md から inbox.md の末尾へ戻す。戻したタスクを返す
/// (Neovim 版には無い操作)。inbox.md への追加後の期日のチェックは呼び出し元が行う。
///
/// 元のセクションではなく inbox へ戻すのは、一度やめたものを、今どう扱うか決め直せるようにするため
/// (元のセクションは cancelled.md に残らない)。キャンセル日のほかは、書かれていたまま残す。
pub fn restore(data_dir: &DataDir, names: &SectionNames, today: NaiveDate, key: &str) -> Result<Task, OpError> {
    let mut cancelled = Loaded::read(data_dir, FileKind::Cancelled, names, today)?;
    let mut inbox = Loaded::read(data_dir, FileKind::Inbox, names, today)?;
    let todo = Loaded::read(data_dir, FileKind::Todo, names, today)?;
    let at = match key::find(&[(FileKind::Cancelled, &cancelled.doc)], key) {
        Err(FindError::NotFound(_) | FindError::LineChanged(_)) => {
            return Err(OpError::NotCancelled(key.to_string()));
        }
        other => other?,
    };
    let Item::Task(item) = &cancelled.items_mut(at.section)[at.index] else {
        unreachable!("key::find only returns tasks");
    };
    let lnum = item.lnum;
    let mut task = item.task.clone();
    task.cancelled = None;
    // 字下げは元の場所での見た目なので引き継がない。
    task.indent = String::new();
    let used = |doc: &Document| doc.tasks().any(|(_, t)| t.task.id.is_some() && t.task.id == task.id);
    if task.id.is_none() || used(&inbox.doc) || used(&todo.doc) {
        task.id = Some(unused_id(&[&inbox.doc, &todo.doc, &cancelled.doc]));
    }
    let result = task.clone();
    inbox.doc.preamble.push(Item::Task(Box::new(TaskItem {
        line: task.clone().serialize(),
        task,
        lnum: 0,
    })));

    let added = inbox.path.clone();
    // 月の見出しは、タスクが無くなっても残す (見出しの行は Neovim 版でも削除から守られている)。
    let remove = || {
        cancelled.lines.remove(lnum - 1);
        cancelled.write_lines()
    };
    append_then_remove(data_dir.root(), added, || inbox.write(), remove)?;
    Ok(result)
}

/// [`move_task`] で、移動先が Waiting のときの待ち先 (`wait:`) の扱い。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Wait {
    /// 今の待ち先を残す (Neovim 版で、待ち先の入力欄を初期値のまま確定したときと同じ)。
    Keep,
    Set(String),
    /// 待ち先を消す (Neovim 版で、入力欄を空にして確定したときと同じ)。
    Remove,
}

/// [`move_task`] の結果。どれも操作したタスクを持つ。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Moved {
    /// 別のセクションへ移した。
    Moved(Task),
    /// Waiting にあるタスクの待ち先だけを変えた。
    WaitChanged(Task),
    /// すでに移動先のセクションにあり、何も書かなかった。
    AlreadyThere(Task),
}

/// キーで指定したタスクを todo.md のセクションへ移す (Lua 版 `editor.lua` の
/// `move_current_task_to`)。
///
/// 移動先が Waiting でなければ待ち先を消す (`wait` は見ない)。すでに Waiting にあるタスクは、
/// 待ち先を変えるときだけ書く。移した後は、移動元と移動先のセクションを並べ替える
/// (inbox.md からの移動では移動先だけ)。
///
/// 移動先の見出しが無ければ末尾に作る。作らずに加えると、inbox.md から移すときにタスクが
/// どちらのファイルからも消える (Lua 版も末尾に作る。以前は失っていた)。
pub fn move_task(
    data_dir: &DataDir,
    names: &SectionNames,
    today: NaiveDate,
    key: &str,
    to: SectionKey,
    wait: Wait,
) -> Result<Moved, OpError> {
    let mut inbox = Loaded::read(data_dir, FileKind::Inbox, names, today)?;
    let mut todo = Loaded::read(data_dir, FileKind::Todo, names, today)?;
    let at = locate(data_dir, names, today, &inbox.doc, &todo.doc, key)?;
    let id = unused_id(&[&inbox.doc, &todo.doc]);
    let target = names.name(to);
    let same = at.file == FileKind::Todo && at.section.map(|i| todo.doc.sections[i].name.as_str()) == Some(target);
    let file = match at.file {
        FileKind::Inbox => &mut inbox,
        _ => &mut todo,
    };

    let items = file.items_mut(at.section);
    let Item::Task(item) = &mut items[at.index] else {
        unreachable!("key::find only returns tasks");
    };
    // 完了したタスクは次の日次の整理で done.md へ移るため、セクションを変える意味が無い (Lua 版と同じ)。
    if item.task.status == Status::Done {
        return Err(OpError::MoveCompleted(key.to_string()));
    }
    let new_wait = match (to, wait) {
        (SectionKey::Waiting, Wait::Keep) => item.task.wait.clone(),
        (SectionKey::Waiting, Wait::Set(w)) => Some(w),
        _ => None,
    };
    if same {
        if to != SectionKey::Waiting || new_wait == item.task.wait {
            return Ok(Moved::AlreadyThere(item.task.clone()));
        }
        // Lua 版は待ち先だけを変えるときは並べ替えない。
        item.task.wait = new_wait;
        item.task.id.get_or_insert(id);
        let result = item.task.clone();
        file.write()?;
        return Ok(Moved::WaitChanged(result));
    }

    let Item::Task(item) = items.remove(at.index) else {
        unreachable!("key::find only returns tasks");
    };
    let lnum = item.lnum;
    let mut task = item.task;
    task.wait = new_wait;
    // 書き出すときにファイル内の重複として振り直されると、利用者に知らせた ID と食い違うため、先に決める。
    task.id.get_or_insert(id);
    let result = task.clone();
    let moved = Item::Task(Box::new(TaskItem {
        line: task.clone().serialize(),
        task,
        lnum: 0,
    }));

    match at.file {
        FileKind::Todo => {
            sort::sort_items(todo.items_mut(at.section));
            let items = section_items(&mut todo.doc, target);
            items.push(moved);
            sort::sort_items(items);
            todo.write()?;
        }
        _ => {
            // Lua 版は todo.md に見出しが 1 つも無ければ、すべてのセクションの見出しを書く。
            if todo.doc.sections.is_empty() {
                for k in SectionKey::ALL {
                    section_items(&mut todo.doc, names.name(k));
                }
            }
            let items = section_items(&mut todo.doc, target);
            items.push(moved);
            sort::sort_items(items);
            let added = todo.path.clone();
            // set_status で 1 行だけを書き換えるのと同じ理由。
            let remove = || {
                inbox.lines.remove(lnum - 1);
                inbox.write_lines()
            };
            append_then_remove(data_dir.root(), added, || todo.write(), remove)?;
        }
    }
    Ok(Moved::Moved(result))
}

/// [`edit_task`] で変える項目。`None` の項目は変えない。`Some(None)` はその項目を消す。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Changes {
    pub content: Option<String>,
    pub priority: Option<Option<char>>,
    pub project: Option<Option<String>>,
    pub context: Option<Option<String>>,
    pub due: Option<Option<String>>,
    pub wait: Option<Option<String>>,
}

impl Changes {
    pub fn is_empty(&self) -> bool {
        *self == Changes::default()
    }

    pub fn apply(&self, task: &mut Task) {
        fn set<T: Clone>(field: &mut T, change: &Option<T>) {
            if let Some(value) = change {
                *field = value.clone();
            }
        }
        set(&mut task.content, &self.content);
        set(&mut task.priority, &self.priority);
        set(&mut task.project, &self.project);
        set(&mut task.context, &self.context);
        set(&mut task.due, &self.due);
        set(&mut task.wait, &self.wait);
    }
}

/// [`edit_task`] の結果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Edited {
    pub task: Task,
    /// タスクのあるファイル (inbox.md か todo.md)。
    pub file: FileKind,
}

/// キーで指定したタスクを書き換える (Lua 版 `init.lua` の `add_or_edit_task` の編集)。
/// 作成日の無いタスクには今日を付ける (Lua 版と同じ)。
///
/// 書き換えた後の期日のチェックと並べ替えは呼び出し元が行う。
pub fn edit_task(
    data_dir: &DataDir,
    names: &SectionNames,
    today: NaiveDate,
    key: &str,
    changes: &Changes,
) -> Result<Edited, OpError> {
    let mut inbox = Loaded::read(data_dir, FileKind::Inbox, names, today)?;
    let mut todo = Loaded::read(data_dir, FileKind::Todo, names, today)?;
    let at = locate(data_dir, names, today, &inbox.doc, &todo.doc, key)?;
    let id = unused_id(&[&inbox.doc, &todo.doc]);
    let file = match at.file {
        FileKind::Inbox => &mut inbox,
        _ => &mut todo,
    };

    let Item::Task(item) = &file.items_mut(at.section)[at.index] else {
        unreachable!("key::find only returns tasks");
    };
    let lnum = item.lnum;
    let mut task = item.task.clone();
    changes.apply(&mut task);
    task.created.get_or_insert_with(|| today.format("%Y-%m-%d").to_string());
    // serialize は ID の無いタスクに発行するが、clone に付くため返すタスクに残らない。
    task.id.get_or_insert(id);
    let line = task.clone().serialize();
    if Task::parse_at(&line, today).as_ref() != Some(&task) {
        return Err(OpError::Unwritable(line));
    }
    // Lua 版は todo.md でもその 1 行だけを書き換える。並べ替えは後の期日のチェックと合わせて行う。
    file.lines[lnum - 1] = line;
    file.write_lines()?;
    Ok(Edited { task, file: at.file })
}

/// 分割でサブタスクに付けるプロジェクト。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SplitProject {
    /// 元のタスクのプロジェクトのまま。
    Keep,
    /// このプロジェクトにする (プロジェクトへの昇格)。[`project::check_tag`] で確かめる。
    Set(String),
    /// プロジェクトを外す。
    Remove,
}

/// 分割した結果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Split {
    pub file: FileKind,
    /// 書いたサブタスク (ID 付き)。
    pub tasks: Vec<Task>,
    /// プロジェクトファイルが無かったので作ったときのパス。
    pub created_project: Option<PathBuf>,
}

/// `key` のタスクを、`subtasks` (書かれていない項目は元のタスクから引き継ぐ) で置き換える (Lua 版の分割)。
/// 元のタスクは消え、同じ位置にサブタスクが並ぶ。サブタスクにプロジェクトが付き、そのファイルが無ければ作る
/// (Lua 版と同じ。作れない名前のプロジェクトを元のタスクから引き継いだときは作らない)。
///
/// Lua 版と同じく、その行だけを書き換える (並べ替えは呼び出し元が期日のチェックと合わせて行う)。
pub fn split_task(
    data_dir: &DataDir,
    names: &SectionNames,
    today: NaiveDate,
    key: &str,
    project: &SplitProject,
    subtasks: Vec<Task>,
) -> Result<Split, OpError> {
    if subtasks.is_empty() {
        return Err(OpError::NoSubtasks);
    }
    let project = match project {
        SplitProject::Set(tag) => Some(Some(project::check_tag(tag).map_err(ProjectError::from)?)),
        SplitProject::Remove => Some(None),
        SplitProject::Keep => None,
    };
    let mut inbox = Loaded::read(data_dir, FileKind::Inbox, names, today)?;
    let mut todo = Loaded::read(data_dir, FileKind::Todo, names, today)?;
    let at = locate(data_dir, names, today, &inbox.doc, &todo.doc, key)?;
    // サブタスクの ID は、どの文書とも、互いにも重ならないものを先に決める。
    let mut ids: Vec<String> = Vec::new();
    while ids.len() < subtasks.len() {
        let id = unused_id(&[&inbox.doc, &todo.doc]);
        if !ids.contains(&id) {
            ids.push(id);
        }
    }
    let file = match at.file {
        FileKind::Inbox => &mut inbox,
        _ => &mut todo,
    };
    let Item::Task(item) = &file.items_mut(at.section)[at.index] else {
        unreachable!("key::find only returns tasks");
    };
    let parent = item.task.clone();
    let lnum = item.lnum;
    if parent.status == Status::Done {
        return Err(OpError::SplitCompleted(key.to_string()));
    }
    let project = project.unwrap_or_else(|| parent.project.clone());
    let mut tasks = Vec::new();
    let mut lines = Vec::new();
    for (child, id) in subtasks.into_iter().zip(ids) {
        let mut task = split::inherit(&parent, child, project.as_deref());
        task.id = Some(id);
        let line = task.clone().serialize();
        if Task::parse_at(&line, today).as_ref() != Some(&task) {
            return Err(OpError::Unwritable(line));
        }
        lines.push(line);
        tasks.push(task);
    }
    file.lines.splice(lnum - 1..lnum, lines);
    file.write_lines()?;

    let created_project = match project.as_deref().map(project::check_tag) {
        Some(Ok(tag)) if !project::path(data_dir, &tag).exists() => match create_project(data_dir, &tag, today) {
            Ok(path) => Some(path),
            // 確かめた後に他のプロセスが作った。
            Err(ProjectError::Exists(_)) => None,
            Err(e) => return Err(e.into()),
        },
        _ => None,
    };
    Ok(Split {
        file: at.file,
        tasks,
        created_project,
    })
}

/// todo.md の各セクションのタスクを並べ替える。
pub fn sort_todo(data_dir: &DataDir, names: &SectionNames, today: NaiveDate) -> Result<(), OpError> {
    let mut todo = Loaded::read(data_dir, FileKind::Todo, names, today)?;
    sort::sort_sections(&mut todo.doc);
    todo.write()?;
    Ok(())
}

/// 期日が来たタスクを Today へ移す ([`due::promote_due`])。
pub fn check_dues(
    data_dir: &DataDir,
    names: &SectionNames,
    today: NaiveDate,
    auto_move_inbox: bool,
) -> Result<due::DueOutcome, OpError> {
    let mut inbox = Loaded::read(data_dir, FileKind::Inbox, names, today)?;
    let mut todo = Loaded::read(data_dir, FileKind::Todo, names, today)?;
    let outcome = due::promote_due(&mut inbox.doc, &mut todo.doc, names, today, auto_move_inbox);

    if outcome.inbox_changed {
        let added = todo.path.clone();
        append_then_remove(data_dir.root(), added, || todo.write(), || inbox.write())?;
    } else if outcome.todo_changed {
        todo.write()?;
    }
    Ok(outcome)
}

/// 完了したタスクを done.md の完了月の見出しへ移す ([`completion::take_completed`])。移した数を返す。
pub fn move_completed(data_dir: &DataDir, names: &SectionNames, today: NaiveDate) -> Result<usize, OpError> {
    let mut inbox = Loaded::read(data_dir, FileKind::Inbox, names, today)?;
    let mut todo = Loaded::read(data_dir, FileKind::Todo, names, today)?;
    let mut completed = completion::take_completed(&mut inbox.doc, &mut todo.doc, names, today);
    let count = completed.count();
    if count == 0 {
        return Ok(0);
    }

    let done_path = data_dir.path(FileKind::Done);
    let append = || -> Result<(), OpError> {
        let done = store::read_file(&done_path)?;
        let mut lines = done.lines.clone();
        for (month, tasks) in &mut completed.months {
            history::insert_tasks(&mut lines, "Done", month, tasks);
        }
        write_history(&done_path, FileKind::Done, &done, &lines, names)
    };
    let remove = || -> Result<(), OpError> {
        if completed.inbox_changed {
            inbox.write()?;
        }
        if completed.todo_changed {
            todo.write()?;
        }
        Ok(())
    };
    append_then_remove(data_dir.root(), done_path.clone(), append, remove)?;
    Ok(count)
}

/// done.md・cancelled.md へ追記した `lines` を書く。
fn write_history(
    path: &Path,
    kind: FileKind,
    read: &store::ReadFile,
    lines: &[String],
    names: &SectionNames,
) -> Result<(), OpError> {
    let before = Landmarks::of(kind, &read.lines, names);
    before.check(path, &Landmarks::of(kind, lines, names), names)?;
    atomic::write_lines(path, lines, read.crlf, read.stamp.as_ref())?;
    Ok(())
}

/// 読み込んだファイルと、書き戻すために必要な読んだ時点の状態。
struct Loaded {
    path: PathBuf,
    /// 読んだときの行。1 行だけを書き換えるときに使う。
    lines: Vec<String>,
    doc: Document,
    stamp: Option<Stamp>,
    crlf: bool,
    kind: FileKind,
    names: SectionNames,
    /// 読んだときにあった見出し。[`Loaded::lines`] は書き換えるため、読んだ時点で集めておく。
    landmarks: Landmarks,
}

impl Loaded {
    fn read(data_dir: &DataDir, kind: FileKind, names: &SectionNames, today: NaiveDate) -> Result<Loaded, ReadError> {
        let path = data_dir.path(kind);
        let file = store::read_file(&path)?;
        Ok(Loaded {
            doc: Document::parse(&file.lines, names, today),
            landmarks: Landmarks::of(kind, &file.lines, names),
            lines: file.lines,
            path,
            stamp: file.stamp,
            crlf: file.crlf,
            kind,
            names: names.clone(),
        })
    }

    /// 文書を整形し直して書く。
    fn write(&mut self) -> Result<(), WriteError> {
        let lines = self.doc.serialize();
        self.write_checked(&lines)
    }

    /// [`Loaded::lines`] をそのまま書く。
    fn write_lines(&mut self) -> Result<(), WriteError> {
        let lines = std::mem::take(&mut self.lines);
        let result = self.write_checked(&lines);
        self.lines = lines;
        result
    }

    fn write_checked(&mut self, lines: &[String]) -> Result<(), WriteError> {
        let after = Landmarks::of(self.kind, lines, &self.names);
        self.landmarks.check(&self.path, &after, &self.names)?;
        self.stamp = Some(atomic::write_lines(&self.path, lines, self.crlf, self.stamp.as_ref())?);
        Ok(())
    }

    fn items_mut(&mut self, section: Option<usize>) -> &mut Vec<Item> {
        match section {
            Some(i) => &mut self.doc.sections[i].items,
            None => &mut self.doc.preamble,
        }
    }
}

/// 2 ファイルにまたがる移動を、追記してから削除する順で書く (Lua 版 `logic/write_pair.lua`)。
///
/// 2 ファイルを同時に置き換える手段は無く、途中での失敗は避けられない。追記が先なら、追記に
/// 失敗しても何も変わらず、削除に失敗してもタスクは両方に残る (重複は目で見て消せる)。
/// 削除が先だと、後の追記に失敗したときタスクがどちらのファイルにも残らない。
fn append_then_remove<A, R, EA, ER>(dir: &Path, added: PathBuf, append: A, remove: R) -> Result<(), OpError>
where
    A: FnOnce() -> Result<(), EA>,
    R: FnOnce() -> Result<(), ER>,
    EA: Into<OpError>,
    ER: Into<OpError>,
{
    append().map_err(Into::into)?;
    sync_dir(dir);
    remove().map_err(|e| match e.into() {
        OpError::Write(source) => OpError::PartiallyMoved { added, source },
        other => other,
    })
}

/// 追記と削除の 2 回の rename がディスクに残る順序を固定する。順序はファイルシステム任せで、
/// 削除だけが先に残った状態でクラッシュすると、タスクがどちらのファイルにも無くなる。
///
/// Windows にはディレクトリを fsync する手段が無いため何もしない (Lua 版と同じく、順序は保証されない)。
/// 失敗しても続ける (同時にクラッシュしない限り害が無いため。Lua 版と同じ)。
pub(crate) fn sync_dir(dir: &Path) {
    #[cfg(unix)]
    if let Ok(d) = std::fs::File::open(dir) {
        let _ = d.sync_all();
    }
    #[cfg(not(unix))]
    let _ = dir;
}

#[cfg(test)]
mod tests {
    use std::fs;
    #[cfg(unix)]
    use std::os::unix::fs::{PermissionsExt, symlink};

    use super::*;

    fn today() -> NaiveDate {
        NaiveDate::from_ymd_opt(2026, 2, 3).unwrap()
    }

    /// `name` を、書き込めないディレクトリにある実体へのリンクにする (読めるが、書くと失敗する)。
    /// 権限を無視して書けてしまう環境 (root で実行したときなど) では書き込みの失敗を作れないため、
    /// リンクを作らずに `false` を返す (呼び出し元はテストを飛ばす)。
    #[cfg(unix)]
    #[must_use]
    fn make_unwritable(dir: &Path, name: &str, content: &str) -> bool {
        let ro = dir.join(format!("ro-{name}"));
        fs::create_dir(&ro).unwrap();
        fs::write(ro.join(name), content).unwrap();
        fs::set_permissions(&ro, fs::Permissions::from_mode(0o500)).unwrap();
        if fs::write(ro.join(".probe"), "").is_ok() {
            fs::set_permissions(&ro, fs::Permissions::from_mode(0o700)).unwrap();
            eprintln!("skipped: permissions are not enforced for this user (running as root?)");
            return false;
        }
        symlink(ro.join(name), dir.join(name)).unwrap();
        true
    }

    #[cfg(unix)]
    fn restore_permissions(dir: &Path) {
        for entry in fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() && !path.is_symlink() {
                fs::set_permissions(&path, fs::Permissions::from_mode(0o700)).unwrap();
            }
        }
    }

    #[test]
    fn hand_edits_are_written_as_they_are_after_the_neovim_checks() {
        let dir = tempfile::tempdir().unwrap();
        let data_dir = DataDir::new(dir.path());
        let names = SectionNames::default();
        let path = data_dir.path(FileKind::Todo);
        let todo = "# Todo\r\n## Today\r\n## Next\r\n## Waiting\r\n## Someday\r\n";
        fs::write(&path, todo).unwrap();
        let original = store::read_raw(&path).unwrap();
        let todo_target = EditTarget::Data(FileKind::Todo);

        // 足りないセクションがあれば書かない。
        let err = write_edited(&data_dir, &names, &todo_target, &original, b"## Today\n").unwrap_err();
        assert_eq!(
            err.to_string(),
            "required sections are missing: ## Next, ## Waiting, ## Someday"
        );
        let err = write_edited(&data_dir, &names, &todo_target, &original, b"\xff").unwrap_err();
        assert!(matches!(err, EditedError::Invalid(_)), "{err}");
        assert_eq!(fs::read_to_string(&path).unwrap(), todo);

        // 改行・ID の無いタスク・末尾の改行の無さも、書かれたまま。並べ替えもしない。
        let edited = "# Todo\r\n## Today\r\n- [ ] b\r\n- [ ] a due:2026-01-01\r\n## Next\r\n## Waiting\r\n## Someday";
        write_edited(&data_dir, &names, &todo_target, &original, edited.as_bytes()).unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), edited);

        // 読んだときから変わっていれば書かない。
        let err = write_edited(&data_dir, &names, &todo_target, &original, todo.as_bytes()).unwrap_err();
        assert!(matches!(err, EditedError::Write(WriteError::Changed { .. })), "{err}");
        assert_eq!(fs::read_to_string(&path).unwrap(), edited);
    }

    #[test]
    fn a_cancelled_task_comes_back_to_the_inbox() {
        let dir = tempfile::tempdir().unwrap();
        let data_dir = DataDir::new(dir.path());
        let names = SectionNames::default();
        let write = |name: &str, text: &str| fs::write(dir.path().join(name), text).unwrap();
        let read = |name: &str| fs::read_to_string(dir.path().join(name)).unwrap();
        write("inbox.md", "# Inbox\n\n- [ ] 受信 id:111111\n");
        write("todo.md", "# Todo\n\n## Today\n\n- [ ] 別 id:aaaaaa\n");
        write(
            "cancelled.md",
            "# Cancelled\n\n## 2026-01\n\n- [ ] やめた +p wait:bob cancelled:2026-01-11 id:bbbbbb\n- [ ] 重なる cancelled:2026-01-12 id:aaaaaa\n",
        );

        let task = restore(&data_dir, &names, today(), "bbbbbb").unwrap();
        assert_eq!(task.content, "やめた");
        assert_eq!(
            read("inbox.md"),
            "# Inbox\n\n- [ ] 受信 id:111111\n- [ ] やめた +p wait:bob id:bbbbbb\n"
        );
        // 他のタスクと重なる ID は付け直す。
        let task = restore(&data_dir, &names, today(), "aaaaaa").unwrap();
        assert_ne!(task.id.as_deref(), Some("aaaaaa"));
        assert_eq!(read("cancelled.md"), "# Cancelled\n\n## 2026-01\n\n");
        // cancelled.md に無いタスクは戻せない。
        for key in ["111111", "bbbbbb", "~123456"] {
            let err = restore(&data_dir, &names, today(), key).unwrap_err();
            assert!(matches!(err, OpError::NotCancelled(_)), "{err}");
        }
    }

    #[test]
    fn project_files_are_created_once_and_archived_by_their_status_line() {
        let dir = tempfile::tempdir().unwrap();
        let data_dir = DataDir::new(dir.path());
        let path = create_project(&data_dir, "+site", today()).unwrap();
        assert_eq!(path, dir.path().join("projects/site.md"));
        assert_eq!(fs::read_to_string(&path).unwrap(), project::template("site", today()));
        // 上書きしない。
        fs::write(&path, "---\ntitle: 手で書いた\nstatus: active\n---\n").unwrap();
        assert!(matches!(
            create_project(&data_dir, "site", today()),
            Err(ProjectError::Exists(_))
        ));
        assert!(matches!(
            create_project(&data_dir, "../x", today()),
            Err(ProjectError::Tag(project::TagError::Unsafe { .. }))
        ));
        assert!(!dir.path().join("x.md").exists());

        assert!(set_project_status(&data_dir, "site", project::ARCHIVED).unwrap());
        assert_eq!(
            fs::read_to_string(&path).unwrap(),
            "---\ntitle: 手で書いた\nstatus: archived\n---\n",
            "only the status line changes"
        );
        assert!(!set_project_status(&data_dir, "site", project::ARCHIVED).unwrap());
        assert!(matches!(
            set_project_status(&data_dir, "none", project::ARCHIVED),
            Err(ProjectError::NotFound(_))
        ));
        fs::write(&path, "# 見出しだけ\n").unwrap();
        assert!(matches!(
            set_project_status(&data_dir, "site", project::ACTIVE),
            Err(ProjectError::Status { .. })
        ));
    }

    #[test]
    fn hand_edits_of_project_files_follow_the_neovim_checks() {
        let dir = tempfile::tempdir().unwrap();
        let data_dir = DataDir::new(dir.path());
        let path = create_project(&data_dir, "site", today()).unwrap();
        let original = store::read_raw(&path).unwrap();
        let target = EditTarget::Project("site".into());
        assert_eq!(target.name(), "projects/site.md");
        let text = String::from_utf8(original.bytes.clone()).unwrap();
        let err = write_edited(
            &data_dir,
            &SectionNames::default(),
            &target,
            &original,
            text.replace("tag: site", "tag: other").as_bytes(),
        )
        .unwrap_err();
        assert_eq!(err.to_string(), "tag must be the file name (site)");
        let edited = text.replace("title:", "title: サイト改修");
        write_edited(
            &data_dir,
            &SectionNames::default(),
            &target,
            &original,
            edited.as_bytes(),
        )
        .unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), edited);
    }

    #[test]
    fn templates_are_created_archived_and_restored_without_overwriting() {
        let dir = tempfile::tempdir().unwrap();
        let data_dir = DataDir::new(dir.path());
        let path = create_template(&data_dir, "weekly").unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), template::seed());
        assert!(matches!(
            create_template(&data_dir, "weekly"),
            Err(TemplateError::Exists(_))
        ));
        assert!(matches!(
            create_template(&data_dir, "../x"),
            Err(TemplateError::Name(_))
        ));

        move_template(&data_dir, "weekly", false).unwrap();
        assert!(!path.exists());
        let archived = template::archived_path(&data_dir, "weekly");
        assert_eq!(fs::read_to_string(&archived).unwrap(), template::seed());
        // アーカイブした名前では作らない (Lua 版と同じ)。
        assert!(matches!(
            create_template(&data_dir, "weekly"),
            Err(TemplateError::Archived(_))
        ));
        // 戻す先に同じ名前があれば動かさない。
        fs::write(&path, "別の内容\n").unwrap();
        assert!(matches!(
            move_template(&data_dir, "weekly", true),
            Err(TemplateError::Exists(_))
        ));
        assert_eq!(fs::read_to_string(&path).unwrap(), "別の内容\n");
        assert!(archived.exists());
        fs::remove_file(&path).unwrap();
        move_template(&data_dir, "weekly", true).unwrap();
        assert!(path.exists() && !archived.exists());
        assert!(matches!(
            move_template(&data_dir, "none", false),
            Err(TemplateError::NotFound(_))
        ));
    }

    #[test]
    fn template_tasks_are_appended_to_the_inbox_with_new_ids() {
        let dir = tempfile::tempdir().unwrap();
        let data_dir = DataDir::new(dir.path());
        fs::write(data_dir.path(FileKind::Inbox), INBOX).unwrap();
        fs::write(data_dir.path(FileKind::Todo), TODO).unwrap();
        let names = SectionNames::default();
        let lines: Vec<String> = ["- [ ] 準備 +site", "- [ ] 連絡 id:aaaaaa"].map(String::from).to_vec();
        let tasks = template::tasks(&lines, today(), &std::collections::HashMap::new());
        let ids = insert_tasks(&data_dir, &names, today(), tasks).unwrap();
        assert_eq!(ids.len(), 2);
        assert!(!ids.contains(&"aaaaaa".to_string()), "the template's ID is not reused");
        let inbox = fs::read_to_string(data_dir.path(FileKind::Inbox)).unwrap();
        assert_eq!(
            inbox,
            format!(
                // 書き出しは `gtodo add` と同じ (見出しの後に空行を置く。Lua 版の write_todo_file と同じ)。
                "# Inbox\n\n- [ ] 受信 due:2026-02-01 id:aaaaaa\n- [ ] 準備 +site id:{}\n- [ ] 連絡 id:{}\n",
                ids[0], ids[1]
            )
        );
    }

    #[test]
    fn a_split_task_is_replaced_in_place_by_its_subtasks() {
        let dir = tempfile::tempdir().unwrap();
        let data_dir = DataDir::new(dir.path());
        let names = SectionNames::default();
        fs::write(data_dir.path(FileKind::Inbox), "# Inbox\n").unwrap();
        let todo = "# Todo\n\n## Today\n\n- [ ] 前\n- [ ] (A) 発表 @office due:2026-03-01 id:bbbbbb\n- [x] 済み id:cccccc\n\n## Next\n\n## Waiting\n\n## Someday\n";
        fs::write(data_dir.path(FileKind::Todo), todo).unwrap();
        let subtasks = ["- [ ] 資料", "- [ ] 練習 @home"]
            .map(|l| Task::parse_at(l, today()).unwrap())
            .to_vec();
        let split = split_task(
            &data_dir,
            &names,
            today(),
            "bbbbbb",
            &SplitProject::Set("+talk".into()),
            subtasks,
        )
        .unwrap();
        assert_eq!(split.file, FileKind::Todo);
        let ids: Vec<&str> = split.tasks.iter().map(|t| t.id.as_deref().unwrap()).collect();
        assert_ne!(ids[0], ids[1]);
        assert!(!ids.contains(&"bbbbbb"));
        assert_eq!(
            fs::read_to_string(data_dir.path(FileKind::Todo)).unwrap(),
            todo.replace(
                "- [ ] (A) 発表 @office due:2026-03-01 id:bbbbbb\n",
                &format!(
                    "- [ ] 資料 +talk @office due:2026-03-01 id:{}\n- [ ] 練習 +talk @home due:2026-03-01 id:{}\n",
                    ids[0], ids[1]
                )
            ),
            "only the line is replaced"
        );
        // プロジェクトのファイルが無ければ作る。
        assert_eq!(split.created_project, Some(dir.path().join("projects/talk.md")));
        assert!(dir.path().join("projects/talk.md").exists());

        let one = || vec![Task::parse_at("- [ ] x", today()).unwrap()];
        assert!(matches!(
            split_task(&data_dir, &names, today(), "cccccc", &SplitProject::Keep, one()),
            Err(OpError::SplitCompleted(_))
        ));
        assert!(matches!(
            split_task(
                &data_dir,
                &names,
                today(),
                ids[0],
                &SplitProject::Set("a b".into()),
                one()
            ),
            Err(OpError::Project(ProjectError::Tag(_)))
        ));
        assert!(matches!(
            split_task(&data_dir, &names, today(), ids[0], &SplitProject::Keep, Vec::new()),
            Err(OpError::NoSubtasks)
        ));
        // プロジェクトを外せる。
        let split = split_task(&data_dir, &names, today(), ids[0], &SplitProject::Remove, one()).unwrap();
        assert_eq!(
            (split.tasks[0].project.as_deref(), &split.created_project),
            (None, &None)
        );
    }

    const INBOX: &str = "# Inbox\n- [ ] 受信 due:2026-02-01 id:aaaaaa\n";
    const TODO: &str = "# Todo\n\n## Today\n\n- [x] 完了 completed_at:2026-02-01 id:bbbbbb\n";

    #[cfg(unix)]
    fn run(dir: &Path, op: fn(&DataDir) -> Result<(), OpError>) -> Result<(), OpError> {
        let result = op(&DataDir::new(dir));
        restore_permissions(dir);
        result
    }

    fn check_dues(d: &DataDir) -> Result<(), OpError> {
        super::check_dues(d, &SectionNames::default(), today(), true).map(drop)
    }

    fn move_completed(d: &DataDir) -> Result<(), OpError> {
        super::move_completed(d, &SectionNames::default(), today()).map(drop)
    }

    #[cfg(unix)]
    #[test]
    fn a_due_task_stays_in_the_inbox_when_todo_cannot_be_written() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("inbox.md"), INBOX).unwrap();
        if !make_unwritable(dir.path(), "todo.md", "# Todo\n") {
            return;
        }

        assert!(matches!(run(dir.path(), check_dues), Err(OpError::Write(_))));
        assert_eq!(fs::read_to_string(dir.path().join("inbox.md")).unwrap(), INBOX);
    }

    #[cfg(unix)]
    #[test]
    fn a_due_task_is_left_in_both_files_when_the_inbox_cannot_be_written() {
        let dir = tempfile::tempdir().unwrap();
        if !make_unwritable(dir.path(), "inbox.md", INBOX) {
            return;
        }
        fs::write(dir.path().join("todo.md"), "# Todo\n").unwrap();

        let err = run(dir.path(), check_dues).unwrap_err();
        assert!(
            matches!(&err, OpError::PartiallyMoved { added, .. } if added.ends_with("todo.md")),
            "{err}"
        );
        assert!(
            fs::read_to_string(dir.path().join("todo.md"))
                .unwrap()
                .contains("id:aaaaaa")
        );
        assert_eq!(fs::read_to_string(dir.path().join("inbox.md")).unwrap(), INBOX);
    }

    #[cfg(unix)]
    #[test]
    fn a_completed_task_stays_in_todo_when_done_cannot_be_written() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("todo.md"), TODO).unwrap();
        if !make_unwritable(dir.path(), "done.md", "# Done\n") {
            return;
        }

        assert!(matches!(run(dir.path(), move_completed), Err(OpError::Write(_))));
        assert_eq!(fs::read_to_string(dir.path().join("todo.md")).unwrap(), TODO);
    }

    #[cfg(unix)]
    #[test]
    fn a_completed_task_is_left_in_both_files_when_todo_cannot_be_written() {
        let dir = tempfile::tempdir().unwrap();
        if !make_unwritable(dir.path(), "todo.md", TODO) {
            return;
        }

        let err = run(dir.path(), move_completed).unwrap_err();
        assert!(
            matches!(&err, OpError::PartiallyMoved { added, .. } if added.ends_with("done.md")),
            "{err}"
        );
        assert!(
            fs::read_to_string(dir.path().join("done.md"))
                .unwrap()
                .contains("id:bbbbbb")
        );
        assert_eq!(fs::read_to_string(dir.path().join("todo.md")).unwrap(), TODO);
    }

    #[test]
    fn tasks_already_moved_to_done_or_cancelled_are_reported_as_such() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(
            dir.path().join("done.md"),
            "# Done\n\n## 2026-02\n\n- [x] 済み id:dddddd\n",
        )
        .unwrap();
        fs::write(
            dir.path().join("cancelled.md"),
            "# Cancelled\n\n## 2026-02\n\n- [ ] 取りやめ id:cccccc\n- [ ] 手書き id:zz\n",
        )
        .unwrap();
        let data_dir = DataDir::new(dir.path());
        let complete = |key| complete(&data_dir, &SectionNames::default(), today(), key);
        for (key, file) in [
            ("dddddd", FileKind::Done),
            ("cccccc", FileKind::Cancelled),
            ("zz", FileKind::Cancelled),
        ] {
            let err = complete(key).unwrap_err();
            assert!(matches!(&err, OpError::Archived { file: f, .. } if *f == file), "{err}");
        }
        let err = complete("eeeeee").unwrap_err();
        assert!(matches!(err, OpError::Find(FindError::NotFound(_))), "{err}");
        let err = complete("ccc").unwrap_err();
        assert!(
            matches!(err, OpError::Find(FindError::TooShort(_))),
            "a short prefix of an archived ID is not taken as that task: {err}"
        );
    }

    /// 見出しが別名 (現在の名前でない) のセクションのタスクも操作できる (Lua 版は以前、見つけられずに何も書かなかった)。
    #[test]
    fn tasks_under_an_alias_heading_can_be_completed() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(
            dir.path().join("todo.md"),
            "# Todo\n\n## Today\n\n- [ ] 今日 id:aaaaaa\n",
        )
        .unwrap();
        let names = SectionNames::from_last(&[Some("今日".into()), None, None, None]).unwrap();
        complete(&DataDir::new(dir.path()), &names, today(), "aaaaaa").unwrap();
        assert_eq!(
            fs::read_to_string(dir.path().join("todo.md")).unwrap(),
            "# Todo\n\n## 今日\n\n- [x] 今日 completed_at:2026-02-03 id:aaaaaa\n"
        );
    }

    fn assert_crlf(path: &Path) {
        let text = fs::read_to_string(path).unwrap();
        assert_eq!(text.matches('\n').count(), text.matches("\r\n").count(), "{text:?}");
    }

    #[test]
    fn crlf_is_kept_when_one_inbox_line_is_rewritten() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("inbox.md"), "# Inbox\r\n\r\n- [ ] 受信 id:aaaaaa\r\n").unwrap();
        complete(&DataDir::new(dir.path()), &SectionNames::default(), today(), "aaaaaa").unwrap();
        assert_crlf(&dir.path().join("inbox.md"));
    }

    #[test]
    fn crlf_is_kept_in_cancelled_md() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("todo.md"), TODO).unwrap();
        fs::write(dir.path().join("cancelled.md"), "# Cancelled\r\n").unwrap();
        super::cancel(&DataDir::new(dir.path()), &SectionNames::default(), today(), "bbbbbb").unwrap();
        assert_crlf(&dir.path().join("cancelled.md"));
    }

    #[cfg(unix)]
    fn cancel(d: &DataDir) -> Result<(), OpError> {
        super::cancel(d, &SectionNames::default(), today(), "bbbbbb").map(drop)
    }

    #[cfg(unix)]
    #[test]
    fn a_cancelled_task_stays_in_todo_when_cancelled_cannot_be_written() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("todo.md"), TODO).unwrap();
        if !make_unwritable(dir.path(), "cancelled.md", "# Cancelled\n") {
            return;
        }

        assert!(matches!(run(dir.path(), cancel), Err(OpError::Write(_))));
        assert_eq!(fs::read_to_string(dir.path().join("todo.md")).unwrap(), TODO);
    }

    #[cfg(unix)]
    #[test]
    fn a_cancelled_task_is_left_in_both_files_when_todo_cannot_be_written() {
        let dir = tempfile::tempdir().unwrap();
        if !make_unwritable(dir.path(), "todo.md", TODO) {
            return;
        }

        let err = run(dir.path(), cancel).unwrap_err();
        assert!(
            matches!(&err, OpError::PartiallyMoved { added, .. } if added.ends_with("cancelled.md")),
            "{err}"
        );
        assert!(
            fs::read_to_string(dir.path().join("cancelled.md"))
                .unwrap()
                .contains("id:bbbbbb")
        );
        assert_eq!(fs::read_to_string(dir.path().join("todo.md")).unwrap(), TODO);
    }

    const MOVE_INBOX: &str = "# Inbox\n- [ ] 受信 id:aaaaaa\n";

    fn move_to_next(d: &DataDir) -> Result<(), OpError> {
        move_task(
            d,
            &SectionNames::default(),
            today(),
            "aaaaaa",
            SectionKey::Next,
            Wait::Keep,
        )
        .map(drop)
    }

    #[cfg(unix)]
    #[test]
    fn a_moved_inbox_task_stays_in_the_inbox_when_todo_cannot_be_written() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("inbox.md"), MOVE_INBOX).unwrap();
        if !make_unwritable(dir.path(), "todo.md", "# Todo\n\n## Next\n") {
            return;
        }

        assert!(matches!(run(dir.path(), move_to_next), Err(OpError::Write(_))));
        assert_eq!(fs::read_to_string(dir.path().join("inbox.md")).unwrap(), MOVE_INBOX);
    }

    #[cfg(unix)]
    #[test]
    fn a_moved_inbox_task_is_left_in_both_files_when_the_inbox_cannot_be_written() {
        let dir = tempfile::tempdir().unwrap();
        if !make_unwritable(dir.path(), "inbox.md", MOVE_INBOX) {
            return;
        }
        fs::write(dir.path().join("todo.md"), "# Todo\n\n## Next\n").unwrap();

        let err = run(dir.path(), move_to_next).unwrap_err();
        assert!(
            matches!(&err, OpError::PartiallyMoved { added, .. } if added.ends_with("todo.md")),
            "{err}"
        );
        assert!(
            fs::read_to_string(dir.path().join("todo.md"))
                .unwrap()
                .contains("id:aaaaaa")
        );
        assert_eq!(fs::read_to_string(dir.path().join("inbox.md")).unwrap(), MOVE_INBOX);
    }

    /// todo.md に書き出してから inbox.md から消す (Lua 版は以前、書き出さないまま消してタスクを失っていた)。
    #[test]
    fn a_task_moved_from_the_inbox_to_a_missing_section_is_kept_under_a_new_heading() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("inbox.md"), MOVE_INBOX).unwrap();
        fs::write(dir.path().join("todo.md"), "# Todo\n\n## Today\n").unwrap();
        move_to_next(&DataDir::new(dir.path())).unwrap();
        assert_eq!(
            fs::read_to_string(dir.path().join("todo.md")).unwrap(),
            "# Todo\n\n## Today\n\n## Next\n\n- [ ] 受信 id:aaaaaa\n"
        );
        assert_eq!(fs::read_to_string(dir.path().join("inbox.md")).unwrap(), "# Inbox\n");
    }

    /// 見出しが別名 (現在の名前でない) のセクションのタスクも操作できる (Lua 版は以前、見つけられずに何も書かなかった)。
    #[test]
    fn tasks_under_an_alias_heading_can_be_moved() {
        let dir = tempfile::tempdir().unwrap();
        let todo = "# Todo\n\n## Today\n\n- [ ] 今日 id:aaaaaa\n\n## Next\n";
        fs::write(dir.path().join("todo.md"), todo).unwrap();
        let names = SectionNames::from_last(&[Some("今日".into()), None, None, None]).unwrap();
        let data_dir = DataDir::new(dir.path());
        let move_to = |to| move_task(&data_dir, &names, today(), "aaaaaa", to, Wait::Keep).unwrap();

        assert!(matches!(move_to(SectionKey::Today), Moved::AlreadyThere(_)));
        assert_eq!(fs::read_to_string(dir.path().join("todo.md")).unwrap(), todo);
        assert!(matches!(move_to(SectionKey::Next), Moved::Moved(_)));
        assert_eq!(
            fs::read_to_string(dir.path().join("todo.md")).unwrap(),
            "# Todo\n\n## 今日\n\n## Next\n\n- [ ] 今日 id:aaaaaa\n"
        );
    }

    #[test]
    fn completed_tasks_are_not_moved() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("todo.md"), TODO).unwrap();
        let err = move_task(
            &DataDir::new(dir.path()),
            &SectionNames::default(),
            today(),
            "bbbbbb",
            SectionKey::Next,
            Wait::Keep,
        )
        .unwrap_err();
        assert!(matches!(err, OpError::MoveCompleted(_)), "{err}");
        assert_eq!(fs::read_to_string(dir.path().join("todo.md")).unwrap(), TODO);
    }

    #[test]
    fn crlf_is_kept_when_a_task_is_moved_out_of_the_inbox() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("inbox.md"), MOVE_INBOX.replace('\n', "\r\n")).unwrap();
        fs::write(dir.path().join("todo.md"), "# Todo\r\n\r\n## Next\r\n").unwrap();
        move_to_next(&DataDir::new(dir.path())).unwrap();
        assert_crlf(&dir.path().join("inbox.md"));
        assert_crlf(&dir.path().join("todo.md"));
    }

    #[test]
    fn crlf_line_endings_are_kept_in_every_written_file() {
        let dir = tempfile::tempdir().unwrap();
        let crlf = |s: &str| s.replace('\n', "\r\n");
        fs::write(dir.path().join("inbox.md"), crlf(INBOX)).unwrap();
        fs::write(dir.path().join("todo.md"), crlf(TODO)).unwrap();
        fs::write(dir.path().join("done.md"), crlf("# Done\n")).unwrap();

        let data_dir = DataDir::new(dir.path());
        check_dues(&data_dir).unwrap();
        move_completed(&data_dir).unwrap();

        for file in ["inbox.md", "todo.md", "done.md"] {
            let text = fs::read_to_string(dir.path().join(file)).unwrap();
            assert_eq!(
                text.matches('\n').count(),
                text.matches("\r\n").count(),
                "{file}: {text:?}"
            );
        }
        let todo = fs::read_to_string(dir.path().join("todo.md")).unwrap();
        assert!(todo.contains("id:aaaaaa") && !todo.contains("id:bbbbbb"), "{todo:?}");
        assert!(
            fs::read_to_string(dir.path().join("done.md"))
                .unwrap()
                .contains("id:bbbbbb")
        );
    }

    fn new_task(content: &str) -> Task {
        Task {
            content: content.into(),
            created: Some("2026-02-03".into()),
            ..Task::default()
        }
    }

    #[test]
    fn added_inbox_tasks_go_after_the_last_task_before_any_heading() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(
            dir.path().join("inbox.md"),
            "# Inbox\n\n- [ ] 既存 id:aaaaaa\n\n## メモ\n\n- [ ] 見出しの下 id:bbbbbb\n",
        )
        .unwrap();
        let id = add_task(
            &DataDir::new(dir.path()),
            &SectionNames::default(),
            today(),
            new_task("追加"),
            Destination::Inbox,
        )
        .unwrap();
        assert_eq!(
            fs::read_to_string(dir.path().join("inbox.md")).unwrap(),
            format!(
                "# Inbox\n\n- [ ] 既存 id:aaaaaa\n- [ ] 追加 created:2026-02-03 id:{id}\n\n\
                 ## メモ\n\n- [ ] 見出しの下 id:bbbbbb\n"
            )
        );
    }

    #[test]
    fn added_todo_tasks_are_sorted_into_their_section() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(
            dir.path().join("todo.md"),
            "# Todo\n\n## Today\n\n## Next\n\n- [ ] 期日なし id:aaaaaa\n",
        )
        .unwrap();
        let task = Task {
            due: Some("2026-03-01".into()),
            ..new_task("期日あり")
        };
        let id = add_task(
            &DataDir::new(dir.path()),
            &SectionNames::default(),
            today(),
            task,
            Destination::Section(SectionKey::Next),
        )
        .unwrap();
        assert_eq!(
            fs::read_to_string(dir.path().join("todo.md")).unwrap(),
            format!(
                "# Todo\n\n## Today\n\n## Next\n\n\
                 - [ ] 期日あり due:2026-03-01 created:2026-02-03 id:{id}\n- [ ] 期日なし id:aaaaaa\n"
            )
        );
    }

    /// 見出しの無いセクションへ加えたタスクも書き出す (Lua 版は以前、書き出さずに失っていた)。
    #[test]
    fn a_missing_section_is_created_at_the_end_instead_of_losing_the_task() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("todo.md"), "# Todo\n\n## Today\n").unwrap();
        let id = add_task(
            &DataDir::new(dir.path()),
            &SectionNames::default(),
            today(),
            new_task("待ち"),
            Destination::Section(SectionKey::Waiting),
        )
        .unwrap();
        assert_eq!(
            fs::read_to_string(dir.path().join("todo.md")).unwrap(),
            format!("# Todo\n\n## Today\n\n## Waiting\n\n- [ ] 待ち created:2026-02-03 id:{id}\n")
        );
    }

    /// Lua 版はバッファのその 1 行だけを書き換えて保存するため、他の行は整形し直さない。
    #[test]
    fn editing_rewrites_only_the_line_of_the_task() {
        let dir = tempfile::tempdir().unwrap();
        let todo = "# Todo\r\n## Next\r\n- [ ] (B) 後 id:aaaaaa\r\n- [ ] 直す id:bbbbbb\r\n\r\n\r\n";
        fs::write(dir.path().join("todo.md"), todo).unwrap();
        let changes = Changes {
            content: Some("直した".into()),
            ..Changes::default()
        };
        let edited = edit_task(
            &DataDir::new(dir.path()),
            &SectionNames::default(),
            today(),
            "bbbbbb",
            &changes,
        )
        .unwrap();
        assert_eq!(edited.file, FileKind::Todo);
        assert_eq!(
            fs::read_to_string(dir.path().join("todo.md")).unwrap(),
            "# Todo\r\n## Next\r\n- [ ] (B) 後 id:aaaaaa\r\n- [ ] 直した created:2026-02-03 id:bbbbbb\r\n\r\n\r\n"
        );
    }

    #[test]
    fn an_edit_that_would_be_read_back_differently_is_not_written() {
        let dir = tempfile::tempdir().unwrap();
        let inbox = "# Inbox\n\n- [ ] (B) (C) 本文 created:2026-01-01 id:aaaaaa\n";
        fs::write(dir.path().join("inbox.md"), inbox).unwrap();
        let changes = Changes {
            priority: Some(None),
            ..Changes::default()
        };
        let err = edit_task(
            &DataDir::new(dir.path()),
            &SectionNames::default(),
            today(),
            "aaaaaa",
            &changes,
        )
        .unwrap_err();
        assert!(matches!(err, OpError::Unwritable(_)), "{err}");
        assert_eq!(fs::read_to_string(dir.path().join("inbox.md")).unwrap(), inbox);
    }

    fn assert_would_remove<T: std::fmt::Debug>(result: Result<T, impl Into<OpError>>, missing: &str) {
        match result.map_err(Into::into) {
            Err(OpError::Write(WriteError::WouldRemove { missing: m, .. })) => assert_eq!(m, missing),
            other => panic!("{other:?}"),
        }
    }

    /// gtodo の不具合で見出しを落とした内容になっても、ファイルには書かない。
    #[test]
    fn writes_that_would_remove_a_heading_that_was_read_are_refused() {
        let dir = tempfile::tempdir().unwrap();
        let data_dir = DataDir::new(dir.path());
        let names = SectionNames::default();
        let todo = "# Todo\n\n## Today\n\n## Next\n\n- [ ] 次 id:aaaaaa\n";
        let inbox = "# Inbox\n\n- [ ] 受信 id:bbbbbb\n";
        fs::write(dir.path().join("todo.md"), todo).unwrap();
        fs::write(dir.path().join("inbox.md"), inbox).unwrap();

        let mut file = Loaded::read(&data_dir, FileKind::Todo, &names, today()).unwrap();
        file.doc.sections.retain(|s| s.name != "Next");
        assert_would_remove(file.write(), "## Next");
        assert_eq!(fs::read_to_string(dir.path().join("todo.md")).unwrap(), todo);

        let mut file = Loaded::read(&data_dir, FileKind::Inbox, &names, today()).unwrap();
        file.lines.remove(0);
        assert_would_remove(file.write_lines(), "# Inbox");
        assert_eq!(fs::read_to_string(dir.path().join("inbox.md")).unwrap(), inbox);

        let done = "# Done\n\n## 2026-01\n\n- [x] 済み id:cccccc\n";
        fs::write(dir.path().join("done.md"), done).unwrap();
        let path = data_dir.path(FileKind::Done);
        let read = store::read_file(&path).unwrap();
        let lines = vec!["# Done".to_string()];
        assert_would_remove(
            write_history(&path, FileKind::Done, &read, &lines, &names),
            "## 2026-01",
        );
        assert_eq!(fs::read_to_string(&path).unwrap(), done);
    }

    /// 見出しを落とす書き込みが追記の側で止まれば何も変わらず、削除の側で止まれば、追記は済んで
    /// 重複が残ったことを知らせる。
    #[test]
    fn a_refused_write_in_a_two_file_move_is_reported_like_other_write_errors() {
        let dir = tempfile::tempdir().unwrap();
        let refused = || WriteError::WouldRemove {
            path: dir.path().join("x.md"),
            missing: "## Next".into(),
        };
        let added = dir.path().join("todo.md");
        let remove = || -> Result<(), WriteError> { panic!("nothing is removed when nothing was added") };
        let err = append_then_remove(dir.path(), added.clone(), || Err(refused()), remove).unwrap_err();
        assert!(matches!(err, OpError::Write(WriteError::WouldRemove { .. })), "{err}");

        let err = append_then_remove(dir.path(), added, || Ok::<_, WriteError>(()), || Err(refused())).unwrap_err();
        assert!(
            matches!(
                err,
                OpError::PartiallyMoved {
                    source: WriteError::WouldRemove { .. },
                    ..
                }
            ),
            "{err}"
        );
    }

    /// 期待値は Lua 版 `io.ensure_files` が書く内容 (`title .. "\n"`)。
    #[test]
    fn missing_files_are_created_from_the_same_templates_as_lua() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("done.md"), "既存").unwrap();
        let names = SectionNames::from_last(&[Some("今日".into()), None, None, None]).unwrap();
        ensure_files(&DataDir::new(dir.path()), &names).unwrap();

        let read = |name: &str| fs::read_to_string(dir.path().join(name)).unwrap();
        assert_eq!(read("inbox.md"), "# Inbox\n\n");
        assert_eq!(
            read("todo.md"),
            "# Todo\n\n## 今日\n\n## Next\n\n## Waiting\n\n## Someday\n"
        );
        assert_eq!(read("done.md"), "既存");
        assert_eq!(read("cancelled.md"), "# Cancelled\n\n");
    }

    #[test]
    fn nothing_is_written_when_nothing_changes() {
        let dir = tempfile::tempdir().unwrap();
        let todo = "# Todo\n\n## Today\n\n- [ ] A id:aaaaaa\n";
        fs::write(dir.path().join("todo.md"), todo).unwrap();
        let before = Stamp::of(&dir.path().join("todo.md")).unwrap();

        let data_dir = DataDir::new(dir.path());
        let names = SectionNames::default();
        sort_todo(&data_dir, &names, today()).unwrap();
        assert_eq!(super::check_dues(&data_dir, &names, today(), true).unwrap().moved, 0);
        assert_eq!(super::move_completed(&data_dir, &names, today()).unwrap(), 0);

        assert_eq!(Stamp::of(&dir.path().join("todo.md")).unwrap(), before);
        assert!(!dir.path().join("inbox.md").exists());
        assert!(!dir.path().join("done.md").exists());
    }
}
