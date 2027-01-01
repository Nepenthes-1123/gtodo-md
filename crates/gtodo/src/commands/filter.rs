//! `gtodo filter`: 名前を付けて保存した検索条件の一覧と保存。使うのは `gtodo list --filter`。

use std::fmt::Write;
use std::path::PathBuf;

use anyhow::Result;
use chrono::NaiveDate;
use clap::Subcommand;

use crate::filters;

#[derive(Debug, Subcommand)]
pub enum FilterCommand {
    /// List the saved filters
    List {
        /// Print as JSON
        #[arg(long)]
        json: bool,
    },
    /// Save search terms under a name (to filters.toml next to config.json)
    Save {
        name: String,
        /// The same terms as `gtodo search`
        #[arg(required = true, value_name = "TERM")]
        terms: Vec<String>,
    },
}

pub fn run(
    command: FilterCommand,
    path: Option<PathBuf>,
    today: NaiveDate,
    warn: &mut impl FnMut(String),
    out: &mut String,
) -> Result<()> {
    let path = filters::require(path)?;
    match command {
        FilterCommand::List { json } => {
            let list = filters::load(&path, warn)?;
            if json {
                writeln!(out, "{}", serde_json::to_string_pretty(&list)?)?;
            } else if list.is_empty() {
                writeln!(out, "No filters.")?;
            }
            for f in list.iter().filter(|_| !json) {
                writeln!(out, "{}  {}", f.name, f.query)?;
            }
        }
        FilterCommand::Save { name, terms } => {
            let filter = filters::save(&path, &name, &terms.join(" "), today)?;
            writeln!(out, "saved the filter {} to {}", filter.name, path.display())?;
        }
    }
    Ok(())
}
