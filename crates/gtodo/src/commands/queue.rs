//! Queue ビュー。行と見出しは TUI の Queue と同じもの (`tui::queue::build`) を出力する。

use std::fmt::Write;

use anyhow::Result;
use gtodo_core::store::FileKind;

use crate::render::{KEY_WIDTH, tags};
use crate::tui::queue::{Line, build};
use crate::workspace::Workspace;

pub fn run(ws: &Workspace, wait: bool, out: &mut String) -> Result<()> {
    let inbox = ws.load(FileKind::Inbox)?;
    let todo = ws.load(FileKind::Todo)?;
    if wait {
        writeln!(out, "Queue (Wait) {}\n", ws.today)?;
    } else {
        writeln!(out, "Queue (Due)  {}\n", ws.today)?;
    }
    for line in build(wait, &inbox, &todo, &ws.names, ws.today) {
        match line {
            Line::Blank => writeln!(out)?,
            Line::Heading(text, _) => writeln!(out, "{text}")?,
            Line::Empty(text) => writeln!(out, "  {text}")?,
            Line::Item(item) => {
                let task = &item.row.task;
                let marker = if item.overdue { "⚠" } else { "▶" };
                writeln!(
                    out,
                    "  {:<KEY_WIDTH$}  {marker} {}{}{}",
                    item.row.key,
                    task.content,
                    tags(task),
                    item.suffix
                )?;
            }
        }
    }
    Ok(())
}
