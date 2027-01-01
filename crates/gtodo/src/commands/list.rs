use std::fmt::Write;

use anyhow::Result;
use clap::ValueEnum;
use gtodo_core::search::Query;
use gtodo_core::sections::SectionKey;
use gtodo_core::store::FileKind;
use gtodo_core::task::Status;
use gtodo_core::view::{Entry, entries};

use crate::commands::search::index;
use crate::render::{KEY_WIDTH, TaskJson, key_of, summary};
use crate::workspace::Workspace;

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum Target {
    Inbox,
    /// All sections of todo.md
    Todo,
    Today,
    Next,
    Waiting,
    Someday,
    Done,
    Cancelled,
}

impl Target {
    fn file(self) -> FileKind {
        match self {
            Target::Inbox => FileKind::Inbox,
            Target::Done => FileKind::Done,
            Target::Cancelled => FileKind::Cancelled,
            Target::Todo | Target::Today | Target::Next | Target::Waiting | Target::Someday => FileKind::Todo,
        }
    }

    fn section(self) -> Option<SectionKey> {
        match self {
            Target::Today => Some(SectionKey::Today),
            Target::Next => Some(SectionKey::Next),
            Target::Waiting => Some(SectionKey::Waiting),
            Target::Someday => Some(SectionKey::Someday),
            _ => None,
        }
    }
}

/// `filter` は保存した条件。inbox.md と todo.md では未完了のタスクだけを出す (今できることを選ぶためのもの)。
/// done.md と cancelled.md では、状態によらず出す。
pub fn run(ws: &Workspace, target: Option<Target>, filter: Option<Query>, json: bool, out: &mut String) -> Result<()> {
    let targets = match target {
        Some(t) => vec![t],
        None => vec![Target::Inbox, Target::Todo],
    };

    let docs = targets
        .iter()
        .map(|t| ws.load(t.file()).map(|doc| (*t, doc)))
        .collect::<Result<Vec<_>>>()?;
    let mut selected: Vec<Entry> = Vec::new();
    for (target, doc) in &docs {
        let section = target.section().map(|k| ws.names.name(k));
        selected.extend(entries(target.file(), doc).filter(|e| section.is_none() || e.section == section));
    }

    if let Some(query) = filter {
        selected.retain(|e| {
            let open_only = matches!(e.file, FileKind::Inbox | FileKind::Todo);
            (!open_only || e.task().status == Status::Open) && query.matches(&index(ws, e)).is_some()
        });
    }

    if json {
        let rows: Vec<_> = selected.iter().map(TaskJson::new).collect();
        writeln!(out, "{}", serde_json::to_string_pretty(&rows)?)?;
        return Ok(());
    }

    if selected.is_empty() {
        writeln!(out, "No tasks.")?;
        return Ok(());
    }
    let mut current_group: Option<(FileKind, Option<&str>)> = None;
    for entry in &selected {
        let group = (entry.file, entry.section);
        if current_group != Some(group) {
            if current_group.is_some() {
                writeln!(out)?;
            }
            match entry.section {
                Some(section) => writeln!(out, "{} / {section}", entry.file.file_name())?,
                None => writeln!(out, "{}", entry.file.file_name())?,
            }
            current_group = Some(group);
        }
        writeln!(out, "  {:<KEY_WIDTH$}  {}", key_of(entry), summary(entry.task()))?;
    }
    Ok(())
}
