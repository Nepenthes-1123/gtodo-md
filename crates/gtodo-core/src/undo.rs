//! 直前の操作の取り消し。操作ごとに、変わったファイルの操作前の内容を [`DataDir::undo_file`] に記録し、
//! 取り消すときに書き戻す (CLI と TUI で共有する。Neovim 版は読み書きしない)。
//!
//! 書き戻すのは、操作が変えたすべてのファイルが操作の直後と同じ内容のときだけ。後から Neovim 版・日次の整理
//! などが書き換えていれば、その変更を潰さないよう、何も書かずにエラーにする。
//!
//! ロックは取らない。呼び出し元が [`crate::lock::Lock`] を持ったまま呼ぶ。

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;

use serde_json::{Value, json};

use crate::atomic::{self, WriteError};
use crate::key::fnv1a;
use crate::ops::sync_dir;
use crate::store::{self, DataDir, FileKind, RawFile, ReadError, Stamp};
use crate::task::Task;

/// 記録の対象。done.md は日次の整理のほか、TUI で手で編集したときに変わる。
const FILES: [FileKind; 4] = [FileKind::Inbox, FileKind::Todo, FileKind::Done, FileKind::Cancelled];

/// 続けて取り消せる回数の上限。
const MAX_ENTRIES: usize = 20;
/// 記録に残す内容の合計の上限 (バイト)。操作のたびに全体を書くので、大きなファイルで遅くしない。
/// 直前の 1 回分は、超えていても残す。
const MAX_BYTES: usize = 4 * 1024 * 1024;

const VERSION: u64 = 1;

#[derive(Debug, thiserror::Error)]
pub enum UndoError {
    #[error("nothing to undo")]
    Nothing,
    #[error("{} was changed after \"{label}\", so it cannot be undone; nothing was written", path.display())]
    Changed { path: PathBuf, label: String },
    #[error("the undo history {} cannot be read: {reason}; nothing was undone", path.display())]
    Broken { path: PathBuf, reason: String },
    #[error(transparent)]
    Read(#[from] ReadError),
    #[error(transparent)]
    Write(#[from] WriteError),
    /// 一部のファイルだけを戻したところで失敗し、そのファイルを元へ戻すこともできなかった。記録は残すので、
    /// 原因が無くなれば、もう一度取り消すと残りも戻る。
    #[error(
        "\"{label}\" was undone only in {}, so some tasks may appear in two files; undo again to finish, or remove the duplicates by hand if the files were changed by others",
        restored.join(", ")
    )]
    Partial {
        label: String,
        restored: Vec<String>,
        source: WriteError,
    },
}

/// 操作の前のファイルの内容。
#[derive(Debug)]
pub struct Snapshot(Vec<(FileKind, Option<Vec<u8>>)>);

impl Snapshot {
    pub fn take(data_dir: &DataDir) -> Result<Snapshot, ReadError> {
        FILES
            .into_iter()
            .map(|kind| Ok((kind, content(&store::read_raw(&data_dir.path(kind))?))))
            .collect::<Result<_, _>>()
            .map(Snapshot)
    }
}

fn content(raw: &RawFile) -> Option<Vec<u8>> {
    raw.stamp.is_some().then(|| raw.bytes.clone())
}

/// 内容が同じかを比べるための値 (長さとハッシュ)。操作の後の内容まで残すと記録が倍になるため。
#[derive(Debug, Clone, PartialEq, Eq)]
struct Digest(String);

impl Digest {
    fn of(bytes: &[u8]) -> Digest {
        Digest(format!("{}-{:016x}", bytes.len(), fnv1a(bytes)))
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Change {
    kind: FileKind,
    before: String,
    after: Digest,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Entry {
    label: String,
    files: Vec<Change>,
    /// 操作が変えなかったファイルの、操作の直後の内容。戻し済みのファイルを飛ばしてよいかを確かめるのに使う。
    others: Vec<(FileKind, Option<Digest>)>,
}

impl Entry {
    fn size(&self) -> usize {
        self.files.iter().map(|f| f.before.len()).sum()
    }

    fn to_json(&self) -> Value {
        let files: Vec<Value> = self
            .files
            .iter()
            .map(|f| json!({ "name": f.kind.file_name(), "before": f.before, "after": f.after.0 }))
            .collect();
        let others: Vec<Value> = self
            .others
            .iter()
            .map(|(kind, after)| json!({ "name": kind.file_name(), "after": after.as_ref().map(|d| &d.0) }))
            .collect();
        json!({ "label": self.label, "files": files, "others": others })
    }

    fn from_json(value: &Value) -> Option<Entry> {
        let files = value["files"]
            .as_array()?
            .iter()
            .map(|f| {
                let name = f["name"].as_str()?;
                Some(Change {
                    // 知っている名前だけを受け付ける (書かれたパスへは書かない)。
                    kind: FILES.into_iter().find(|k| k.file_name() == name)?,
                    before: f["before"].as_str()?.to_string(),
                    after: Digest(f["after"].as_str()?.to_string()),
                })
            })
            .collect::<Option<Vec<_>>>()?;
        let others = value["others"]
            .as_array()?
            .iter()
            .map(|f| {
                let name = f["name"].as_str()?;
                let kind = FILES.into_iter().find(|k| k.file_name() == name)?;
                Some((kind, f["after"].as_str().map(|d| Digest(d.to_string()))))
            })
            .collect::<Option<Vec<_>>>()?;
        Some(Entry {
            others,
            label: value["label"].as_str()?.to_string(),
            files,
        })
    }
}

/// `before` を取ってから今までに変わったファイルを、`label` の操作として記録する。何も変わっていなければ記録しない。
pub fn record(data_dir: &DataDir, before: Snapshot, label: &str) -> Result<(), UndoError> {
    let after = Snapshot::take(data_dir)?;
    let (mut files, mut others) = (Vec::new(), Vec::new());
    for ((kind, before), (_, after)) in before.0.into_iter().zip(after.0) {
        if before == after {
            others.push((kind, after.as_deref().map(Digest::of)));
            continue;
        }
        let path = data_dir.undo_file();
        // 操作の前に無かったファイル・読めない文字のあるファイルは、元の内容を記録できない。書き込む前の準備で
        // ファイルを作り、読めないファイルは操作も断るので、普通は起きない。
        let (Some(before), Some(after)) = (before, after) else {
            let reason = format!("{} was created or removed", kind.file_name());
            return Err(UndoError::Broken { path, reason });
        };
        let before = String::from_utf8(before).map_err(|_| UndoError::Broken {
            path,
            reason: format!("{} was not valid UTF-8", kind.file_name()),
        })?;
        files.push(Change {
            kind,
            before,
            after: Digest::of(&after),
        });
    }
    if files.is_empty() {
        return Ok(());
    }
    let raw = store::read_raw(&data_dir.undo_file())?;
    // 壊れた記録は捨てて作り直す (取り消しのためだけのもので、残しても使えない)。
    let mut entries = parse(&raw).unwrap_or_default();
    entries.push(Entry {
        label: label.to_string(),
        files,
        others,
    });
    write(data_dir, &raw, trim(entries))
}

/// 新しいものから、上限に収まる分だけを残す (直前の 1 回分は必ず残す)。
fn trim(mut entries: Vec<Entry>) -> Vec<Entry> {
    let mut total = 0;
    let keep = entries
        .iter()
        .rev()
        .take(MAX_ENTRIES)
        .take_while(|e| {
            let first = total == 0;
            total += e.size().max(1);
            first || total <= MAX_BYTES
        })
        .count();
    entries.split_off(entries.len() - keep)
}

/// 取り消した結果。
#[derive(Debug)]
pub struct Undone {
    /// 取り消した操作。
    pub label: String,
    /// ファイルは戻したが、記録から除けなかった理由 (次も同じ操作を取り消そうとし、何も変えずに記録から除く)。
    pub not_recorded: Option<WriteError>,
}

/// 記録にある最後の操作を取り消す。続けて呼ぶと、その前の操作を取り消す。
pub fn undo(data_dir: &DataDir) -> Result<Undone, UndoError> {
    let raw = store::read_raw(&data_dir.undo_file())?;
    let mut entries = parse(&raw).map_err(|reason| UndoError::Broken {
        path: data_dir.undo_file(),
        reason,
    })?;
    let entry = entries.pop().ok_or(UndoError::Nothing)?;

    // 1 つでも変わっていれば、どれも書かない。すでに操作の前の内容になっているファイル (前回の取り消しが途中で
    // 止まったときなど) は、戻し済みとして飛ばす。
    let mut files = Vec::new();
    for change in &entry.files {
        let path = data_dir.path(change.kind);
        let now = store::read_raw(&path)?;
        if now.stamp.is_some() && now.bytes == change.before.as_bytes() {
            continue;
        }
        if now.stamp.is_none() || Digest::of(&now.bytes) != change.after {
            return Err(UndoError::Changed {
                path,
                label: entry.label,
            });
        }
        files.push((path, change, now));
    }
    // 前回の取り消しが途中で止まったのでなく、後の操作や日次の整理がタスクを記録に無いファイルへ移した結果、たまたま
    // 操作の前の内容に戻っていることがある。そのまま取り消すとタスクが重複するので、ほかのファイルも変わっていない
    // ときだけ飛ばす。
    if files.len() < entry.files.len() {
        for (kind, after) in &entry.others {
            let path = data_dir.path(*kind);
            if content(&store::read_raw(&path)?).as_deref().map(Digest::of) != *after {
                return Err(UndoError::Changed {
                    path,
                    label: entry.label,
                });
            }
        }
    }
    // 2 ファイルにまたがる移動と同じく、途中で止まってもタスクを失わない順に書く。
    let contents: Vec<[Counts; 2]> = files
        .iter()
        .map(|(_, change, now)| [count(&String::from_utf8_lossy(&now.bytes)), count(&change.before)])
        .collect();
    let order = safest_order(&contents);

    let mut restored: Vec<(&PathBuf, &Change, &RawFile, Stamp)> = Vec::new();
    for (path, change, now) in order.into_iter().map(|i| &files[i]) {
        // 操作の前の内容そのものへ戻すので、見出しが消えていないか (`guard.rs`) は確かめない
        // (キャンセルで作った cancelled.md の月の見出しなどは、取り消すと消えるのが正しい)。
        match atomic::write_bytes(path, change.before.as_bytes(), now.stamp.as_ref()) {
            Ok(stamp) => restored.push((path, change, now, stamp)),
            Err(source) => {
                // 書いたファイルを後ろから元へ戻し、何も取り消さなかったことにする。
                while let Some((path, _, now, stamp)) = restored.last() {
                    if atomic::write_bytes(path, &now.bytes, Some(stamp)).is_err() {
                        return Err(UndoError::Partial {
                            label: entry.label.clone(),
                            restored: restored
                                .iter()
                                .map(|(_, c, ..)| c.kind.file_name().to_string())
                                .collect(),
                            source,
                        });
                    }
                    restored.pop();
                }
                return Err(source.into());
            }
        }
        sync_dir(data_dir.root());
    }
    let not_recorded = match write(data_dir, &raw, entries) {
        Ok(()) => None,
        Err(UndoError::Write(e)) => Some(e),
        Err(e) => return Err(e),
    };
    Ok(Undone {
        label: entry.label,
        not_recorded,
    })
}

/// タスクの数。本文だけのものと、ほかの項目も合わせたものの両方で数える (本文だけだと、同名で項目の違うタスクの
/// 片方が消えても気付かず、項目も合わせたものだけだと、操作で項目が変わったタスクを追えない)。
/// ID・キャンセル日・字下げは、操作で付いたり変わったりするので見ない。
type Counts = HashMap<String, usize>;

fn count(text: &str) -> Counts {
    let mut counts = Counts::new();
    for mut task in store::split_lines(text).iter().filter_map(|l| Task::parse(l)) {
        *counts.entry(task.content.clone()).or_default() += 1;
        (task.cancelled, task.indent) = (None, String::new());
        // タスク行は `- [` で始まるので、本文だけのキーとは重ならない。
        *counts.entry(task.to_line_without_id()).or_default() += 1;
    }
    counts
}

/// 途中のどこで止まっても、足りないタスクが最も少なくなる書き順。`files` はファイルごとの \[今の内容, 戻した後の内容\]。
///
/// 「タスクが増えるファイルから」「移ったタスクを消すファイルを後に」のような規則では、同名のタスクや ID の付け直しが
/// 重なったときに順序を誤ってタスクを失った。ファイルは高々 4 つなので、すべての順を試して途中の状態を直接数える。
fn safest_order(files: &[[Counts; 2]]) -> Vec<usize> {
    let contents: HashSet<&String> = files.iter().flatten().flat_map(HashMap::keys).collect();
    // `written` のファイルだけを戻した状態で、取り消しの前にも後にもあるのに足りないタスクの数。
    let missing = |written: &[usize]| -> usize {
        let total = |restored: &dyn Fn(usize) -> bool, content: &String| -> usize {
            let side = |i: usize| usize::from(restored(i));
            let counts = files.iter().enumerate().map(|(i, f)| f[side(i)].get(content));
            counts.flatten().sum()
        };
        contents
            .iter()
            .map(|c| {
                let needed = total(&|_| false, c).min(total(&|_| true, c));
                needed.saturating_sub(total(&|i| written.contains(&i), c))
            })
            .sum()
    };
    // 同じなら、先に作った順 (`FILES` の順に近いもの) を選ぶ。
    orders(files.len())
        .into_iter()
        .min_by_key(|order| (1..order.len()).map(|n| missing(&order[..n])).sum::<usize>())
        .unwrap_or_default()
}

/// `0..n` のすべての並べ方 (辞書順)。
fn orders(n: usize) -> Vec<Vec<usize>> {
    let mut orders = vec![Vec::new()];
    for _ in 0..n {
        orders = orders
            .iter()
            .flat_map(|order: &Vec<usize>| {
                let rest = (0..n).filter(|i| !order.contains(i));
                rest.map(|i| [order.as_slice(), &[i]].concat()).collect::<Vec<_>>()
            })
            .collect();
    }
    orders
}

fn parse(raw: &RawFile) -> Result<Vec<Entry>, String> {
    if raw.stamp.is_none() {
        return Ok(Vec::new());
    }
    let value: Value = serde_json::from_slice(&raw.bytes).map_err(|e| e.to_string())?;
    if value["version"].as_u64() != Some(VERSION) {
        return Err("it was written by another version of gtodo".into());
    }
    value["entries"]
        .as_array()
        .and_then(|entries| entries.iter().map(Entry::from_json).collect())
        .ok_or_else(|| "it has an unexpected form".into())
}

fn write(data_dir: &DataDir, raw: &RawFile, entries: Vec<Entry>) -> Result<(), UndoError> {
    let entries: Vec<Value> = entries.iter().map(Entry::to_json).collect();
    let text = json!({ "version": VERSION, "entries": entries }).to_string();
    atomic::write_bytes(&data_dir.undo_file(), text.as_bytes(), raw.stamp.as_ref())?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;

    struct Fixture(
        #[expect(dead_code, reason = "dropping it removes the directory")] tempfile::TempDir,
        DataDir,
    );

    impl Fixture {
        fn new() -> Fixture {
            let dir = tempfile::tempdir().unwrap();
            let data_dir = DataDir::new(dir.path());
            for kind in FILES {
                fs::write(data_dir.path(kind), format!("{} 0\n", kind.file_name())).unwrap();
            }
            Fixture(dir, data_dir)
        }

        fn read(&self, kind: FileKind) -> String {
            fs::read_to_string(self.1.path(kind)).unwrap()
        }

        /// `label` の操作で `kind` を `text` にしたことにする。
        fn change(&self, label: &str, files: &[(FileKind, &str)]) {
            let before = Snapshot::take(&self.1).unwrap();
            for (kind, text) in files {
                fs::write(self.1.path(*kind), text).unwrap();
            }
            record(&self.1, before, label).unwrap();
        }
    }

    #[test]
    fn operations_are_undone_from_the_last_one() {
        let f = Fixture::new();
        f.change("one", &[(FileKind::Inbox, "1\n")]);
        f.change("two", &[(FileKind::Inbox, "2\r\n"), (FileKind::Todo, "2")]);
        f.change("nothing", &[]);
        assert_eq!(undo(&f.1).unwrap().label, "two");
        assert_eq!(
            (f.read(FileKind::Inbox), f.read(FileKind::Todo)),
            ("1\n".into(), "todo.md 0\n".into())
        );
        assert_eq!(undo(&f.1).unwrap().label, "one");
        assert_eq!(f.read(FileKind::Inbox), "inbox.md 0\n");
        assert!(matches!(undo(&f.1), Err(UndoError::Nothing)));
    }

    #[test]
    fn nothing_is_written_when_any_of_the_files_was_changed_later() {
        let f = Fixture::new();
        f.change("move", &[(FileKind::Inbox, "1\n"), (FileKind::Todo, "1\n")]);
        fs::write(f.1.path(FileKind::Todo), "neovim\n").unwrap();
        let err = undo(&f.1).unwrap_err();
        assert!(
            matches!(&err, UndoError::Changed { path, .. } if path.ends_with("todo.md")),
            "{err}"
        );
        assert_eq!(
            (f.read(FileKind::Inbox), f.read(FileKind::Todo)),
            ("1\n".into(), "neovim\n".into())
        );
        // 元の内容に戻れば、取り消せる。
        fs::write(f.1.path(FileKind::Todo), "1\n").unwrap();
        undo(&f.1).unwrap();
    }

    /// `kind` を読めるが書けない状態にし、実体の場所を返す。root では権限で失敗させられないので、実体を長い名前に
    /// して、その隣に一時ファイルを作れなくする。
    #[cfg(unix)]
    fn block(f: &Fixture, kind: FileKind) -> PathBuf {
        block_named(f, kind, 'x')
    }

    #[cfg(unix)]
    fn block_named(f: &Fixture, kind: FileKind, name: char) -> PathBuf {
        let real = f.1.root().join(name.to_string().repeat(250));
        fs::rename(f.1.path(kind), &real).unwrap();
        std::os::unix::fs::symlink(&real, f.1.path(kind)).unwrap();
        real
    }

    #[cfg(unix)]
    #[test]
    fn a_failure_in_the_second_file_puts_the_first_one_back() {
        let f = Fixture::new();
        // inbox.md は件数が増え、別のタスクが todo.md へ移る操作。
        fs::write(f.1.path(FileKind::Inbox), "- [ ] 親 id:aaaaaa\n- [ ] 用件 id:bbbbbb\n").unwrap();
        fs::write(f.1.path(FileKind::Todo), "").unwrap();
        let (inbox, todo) = ("- [ ] 1\n- [ ] 2\n- [ ] 3\n- [ ] 4\n", "- [ ] 用件 id:bbbbbb\n");
        f.change("split", &[(FileKind::Inbox, inbox), (FileKind::Todo, todo)]);
        for kind in [FileKind::Inbox, FileKind::Todo] {
            let real = block(&f, kind);
            assert!(matches!(undo(&f.1), Err(UndoError::Write(_))), "{kind:?}");
            assert_eq!(
                (f.read(FileKind::Inbox), f.read(FileKind::Todo)),
                (inbox.into(), todo.into())
            );
            fs::remove_file(f.1.path(kind)).unwrap();
            fs::rename(real, f.1.path(kind)).unwrap();
        }
        undo(&f.1).unwrap();
        assert!(f.read(FileKind::Inbox).contains("bbbbbb"));
    }

    /// 両方のファイルに元からある同名のタスクを、移ったタスクと数えると順序を誤る。
    #[cfg(unix)]
    #[test]
    fn the_file_that_loses_a_moved_task_is_written_last() {
        let f = Fixture::new();
        let inbox = "- [ ] 親 id:aaaaaa\n- [ ] 用件 id:bbbbbb\n";
        fs::write(f.1.path(FileKind::Inbox), inbox).unwrap();
        fs::write(f.1.path(FileKind::Todo), "- [ ] 買う id:c11111\n- [ ] 送る id:c22222\n").unwrap();
        f.change(
            "split",
            &[
                (FileKind::Inbox, "- [ ] 買う id:d11111\n- [ ] 送る id:d22222\n"),
                (
                    FileKind::Todo,
                    "- [ ] 用件 id:bbbbbb\n- [ ] 買う id:c11111\n- [ ] 送る id:c22222\n",
                ),
            ],
        );
        // 両方とも書けないとき、先に書こうとしたファイルのエラーになる。
        let inbox = block_named(&f, FileKind::Inbox, 'x');
        let todo = block_named(&f, FileKind::Todo, 'y');
        let err = undo(&f.1).unwrap_err().to_string();
        let names = |real: PathBuf, link: &str| err.contains(link) || err.contains(real.to_str().unwrap());
        assert!(names(inbox, "inbox.md") && !names(todo, "todo.md"), "{err}");
    }

    #[test]
    fn a_file_back_to_its_old_content_is_not_taken_for_a_half_finished_undo() {
        let f = Fixture::new();
        // 復元したタスクを、後の整理が todo.md へ移した。
        f.change("restore", &[(FileKind::Inbox, "task\n"), (FileKind::Cancelled, "")]);
        fs::write(f.1.path(FileKind::Inbox), "inbox.md 0\n").unwrap();
        fs::write(f.1.path(FileKind::Todo), "task\n").unwrap();
        let err = undo(&f.1).unwrap_err();
        assert!(
            matches!(&err, UndoError::Changed { path, .. } if path.ends_with("todo.md")),
            "{err}"
        );
        assert_eq!(f.read(FileKind::Cancelled), "");
    }

    #[test]
    fn the_order_never_drops_a_task_on_the_way() {
        let order = |files: &[(&str, &str)]| {
            let counts: Vec<_> = files.iter().map(|(now, before)| [count(now), count(before)]).collect();
            safest_order(&counts)
        };
        assert_eq!(orders(3).len(), 6);
        // 復元で ID が付け直されたタスク: cancelled.md へ戻してから inbox.md から消す。
        assert_eq!(
            order(&[
                ("- [ ] 別件 id:aaaaaa\n- [ ] 大事 id:bbbbbb\n", "- [ ] 別件 id:aaaaaa\n"),
                ("", "- [ ] 大事 cancelled:2026-12-01 id:aaaaaa\n"),
            ]),
            [1, 0]
        );
        // 復元と期日の昇格が重なり、昇格したタスクと同名のものが元から todo.md にある (inbox・todo・cancelled)。
        assert_eq!(
            order(&[
                ("- [ ] 別件 id:a00006\n", "- [ ] 買う due:2027-01-01 id:a00002\n"),
                (
                    "- [ ] 買う due:2027-01-01 id:a00002\n- [ ] 買う id:a00009\n",
                    "- [ ] 買う\n",
                ),
                ("", "- [ ] 別件 cancelled:2026-12-01 id:a00006\n"),
            ]),
            [2, 0, 1]
        );
        // 復元したタスクと昇格したタスクが同名で、項目が違う。
        assert_eq!(
            order(&[
                (
                    "- [ ] 買う +work id:a00006\n",
                    "- [ ] 買う +home due:2027-01-01 id:a00002\n"
                ),
                ("- [ ] 買う +home due:2027-01-01 id:a00002\n", ""),
                ("", "- [ ] 買う +work cancelled:2026-12-01 id:a00006\n"),
            ]),
            [2, 0, 1]
        );
    }

    #[test]
    fn a_half_finished_undo_can_be_finished() {
        let f = Fixture::new();
        f.change("move", &[(FileKind::Inbox, "1\n"), (FileKind::Todo, "1\n")]);
        fs::write(f.1.path(FileKind::Inbox), "inbox.md 0\n").unwrap();
        undo(&f.1).unwrap();
        assert_eq!(f.read(FileKind::Todo), "todo.md 0\n");
        assert!(matches!(undo(&f.1), Err(UndoError::Nothing)));
    }

    #[test]
    fn a_broken_history_is_an_error_for_undo_and_replaced_by_the_next_operation() {
        let f = Fixture::new();
        for text in [
            "{",
            r#"{"version":2,"entries":[]}"#,
            r#"{"version":1,"entries":[{"label":"x","files":[{"name":"../x","before":"","after":""}]}]}"#,
        ] {
            fs::write(f.1.undo_file(), text).unwrap();
            assert!(matches!(undo(&f.1), Err(UndoError::Broken { .. })), "{text}");
        }
        f.change("one", &[(FileKind::Inbox, "1\n")]);
        assert_eq!(undo(&f.1).unwrap().label, "one");
    }

    #[test]
    fn old_operations_are_dropped_by_count_and_size() {
        let entry = |label: usize, size: usize| Entry {
            label: label.to_string(),
            files: vec![Change {
                kind: FileKind::Inbox,
                before: "x".repeat(size),
                after: Digest::of(b""),
            }],
            others: Vec::new(),
        };
        let labels = |entries: Vec<Entry>| trim(entries).into_iter().map(|e| e.label).collect::<Vec<_>>();
        let kept = labels((0..MAX_ENTRIES + 3).map(|i| entry(i, 0)).collect());
        assert_eq!((kept.len(), kept[0].as_str()), (MAX_ENTRIES, "3"));
        assert_eq!(labels(vec![entry(0, 1), entry(1, MAX_BYTES + 1)]), ["1"]);
        assert_eq!(labels(vec![entry(0, MAX_BYTES), entry(1, 1), entry(2, 1)]), ["1", "2"]);
    }

    #[cfg(unix)]
    #[test]
    fn the_history_is_only_readable_by_its_owner() {
        use std::os::unix::fs::PermissionsExt;
        let f = Fixture::new();
        f.change("one", &[(FileKind::Inbox, "1\n")]);
        f.change("two", &[(FileKind::Inbox, "2\n")]);
        let mode = fs::metadata(f.1.undo_file()).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
    }
}
