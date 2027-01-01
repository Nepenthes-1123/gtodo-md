//! `gtodo undo` と `gtodo restore`: 直前の操作の取り消しと、キャンセルしたタスクの復元。

use std::fmt::Write;

use anyhow::Result;
use gtodo_core::ops;
use gtodo_core::undo;

use crate::commands::add::check_dues_and_sort;
use crate::workspace::Workspace;
use crate::writing;

pub fn undo(ws: &Workspace, warn: &mut impl FnMut(String), out: &mut String) -> Result<()> {
    let undone = writing::with_lock(ws, false, warn, || Ok(undo::undo(&ws.data_dir)?))?;
    if let Some(e) = undone.not_recorded {
        warn(format!("{e}; the undo history still has this operation"));
    }
    writeln!(out, "undid: {}", undone.label)?;
    Ok(())
}

/// cancelled.md のタスクを inbox.md へ戻す。`add` と同じく、期日が来ていれば Today へ移す。
pub fn restore(ws: &Workspace, key: &str, warn: &mut impl FnMut(String), out: &mut String) -> Result<()> {
    let (task, dues) = writing::with_undo(
        ws,
        true,
        warn,
        |(task, _): &(gtodo_core::task::Task, _)| format!("restored: {}", task.content),
        || {
            let task = ops::restore(&ws.data_dir, &ws.names, ws.today, key)?;
            Ok((task, check_dues_and_sort(ws)))
        },
    )?;
    let id = task.id.unwrap_or_default();
    writeln!(out, "restored {id} to inbox.md: {}", task.content)?;
    match dues {
        Ok(dues) => {
            let mut notes = Vec::new();
            writing::report_dues(ws, &dues, warn, |msg| notes.push(msg));
            for note in notes {
                writeln!(out, "{note}")?;
            }
        }
        // 復元は済んでいるため、失敗として返すと実行し直される。
        Err(e) => warn(format!("the task was restored, but checking due dates failed: {e:#}")),
    }
    Ok(())
}
