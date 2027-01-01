use std::fmt::Write;

use anyhow::Result;
use gtodo_core::ops;
use gtodo_core::task::Task;

use crate::workspace::Workspace;
use crate::writing;

pub fn run(ws: &Workspace, key: &str, warn: &mut impl FnMut(String), out: &mut String) -> Result<()> {
    let task = writing::with_undo(
        ws,
        false,
        warn,
        |t: &Task| format!("cancelled: {}", t.content),
        || Ok(ops::cancel(&ws.data_dir, &ws.names, ws.today, key)?),
    )?;
    writeln!(out, "cancelled {}: {}", task.id.unwrap_or_default(), task.content)?;
    Ok(())
}
