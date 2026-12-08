mod commands;
mod render;
mod tui;
mod workspace;
mod writing;

use std::io::{self, Write};
use std::path::PathBuf;
use std::process::ExitCode;

use anyhow::Result;
use chrono::Local;
use clap::{CommandFactory, Parser, Subcommand};
use gtodo_core::config::{self, Platform, ProcessEnv};
use gtodo_core::task::Status;

use crate::commands::add::{Fields, To};
use crate::commands::edit::Fields as EditFields;
use crate::commands::list::Target;
use crate::commands::move_task::To as MoveTo;
use crate::commands::project::ProjectCommand;
use crate::commands::skill::Topic as SkillTopic;
use crate::commands::template::TemplateCommand;
use crate::workspace::Workspace;

/// GTD-style todo manager backed by Markdown, compatible with gtodo-md.nvim.
#[derive(Debug, Parser)]
#[command(name = "gtodo", version)]
struct Cli {
    /// Data directory [default: GTODO_DATA_DIR, data_dir in config.json, $XDG_DATA_HOME/gtodo-md, or Neovim's old default stdpath("data")/gtodo-md if only that exists]
    #[arg(long, global = true, value_name = "DIR")]
    data_dir: Option<PathBuf>,

    /// Print how to use gtodo, for coding agents (TOPIC: main, commands or errors)
    #[arg(long, value_enum, value_name = "TOPIC", num_args = 0..=1, default_missing_value = "main")]
    skill: Option<SkillTopic>,

    // 省略すると TUI を開く。
    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Open the TUI (also opens when no command is given)
    Tui,
    /// Add a task (to inbox.md unless --to is given)
    Add {
        /// Task text; +project, @context, due:, wait: and a leading (A) are read as in task lines
        #[arg(required = true, num_args = 1..)]
        text: Vec<String>,
        /// Where to add the task
        #[arg(long, value_enum, default_value_t = To::Inbox)]
        to: To,
        /// Due date (today, tomorrow, +3d, fri, 2026-07-02, ...)
        #[arg(long)]
        due: Option<String>,
        /// Project (+project)
        #[arg(short, long)]
        project: Option<String>,
        /// Context (@context)
        #[arg(short, long)]
        context: Option<String>,
        /// Priority (A-Z)
        #[arg(long)]
        priority: Option<char>,
    },
    /// Mark a task as completed (it moves to done.md on the next day)
    Done {
        /// Key shown by `gtodo list`: an ID (or its first 4+ characters) or a ~ temporary key
        task: String,
    },
    /// Mark a completed task as not completed (before it moves to done.md)
    Undone {
        /// Key shown by `gtodo list`: an ID (or its first 4+ characters) or a ~ temporary key
        task: String,
    },
    /// Move a task to cancelled.md
    Cancel {
        /// Key shown by `gtodo list`: an ID (or its first 4+ characters) or a ~ temporary key
        task: String,
    },
    /// Change a task in inbox.md or todo.md (only what is given; the rest is kept)
    Edit {
        /// Key shown by `gtodo list`: an ID (or its first 4+ characters) or a ~ temporary key
        task: String,
        /// New description; +project, @context, due:, wait: and a leading (A) change those values
        text: Vec<String>,
        /// Due date (today, tomorrow, +3d, fri, 2026-07-02, ...); "" removes it
        #[arg(long)]
        due: Option<String>,
        /// Project (+project); "" removes it
        #[arg(short, long)]
        project: Option<String>,
        /// Context (@context); "" removes it
        #[arg(short, long)]
        context: Option<String>,
        /// Priority (A-Z); "" removes it
        #[arg(long)]
        priority: Option<String>,
    },
    /// Move a task in inbox.md or todo.md to a section of todo.md
    Move {
        /// Key shown by `gtodo list`: an ID (or its first 4+ characters) or a ~ temporary key
        task: String,
        #[arg(value_enum)]
        to: MoveTo,
        /// Who you are waiting for (only with waiting; "" removes it, omitted keeps it)
        #[arg(long, value_name = "WHO")]
        wait: Option<String>,
    },
    /// List tasks (inbox.md and todo.md by default)
    List {
        #[arg(value_enum)]
        target: Option<Target>,
        /// Print as JSON
        #[arg(long)]
        json: bool,
    },
    /// Search inbox.md, todo.md and done.md (all terms must match)
    Search {
        /// A word in the description (part of it matches; case and full/half width are ignored), +project, @context or wait:who
        #[arg(value_name = "TERM")]
        terms: Vec<String>,
        /// Only open tasks
        #[arg(long, conflicts_with = "done")]
        open: bool,
        /// Only completed tasks
        #[arg(long)]
        done: bool,
        /// Print as JSON
        #[arg(long)]
        json: bool,
    },
    /// Show open tasks grouped by due date
    Queue {
        /// Group by the person being waited for (wait:) instead
        #[arg(long)]
        wait: bool,
    },
    /// Move due tasks to Today and sort todo.md
    Sort,
    /// Show task counts for status lines
    Stats {
        /// Print as JSON
        #[arg(long)]
        json: bool,
    },
    /// Print a shell completion script (e.g. `gtodo completions bash > ~/.local/share/bash-completion/completions/gtodo`)
    Completions {
        #[arg(value_enum)]
        shell: clap_complete::Shell,
    },
    /// Project files (projects/<tag>.md): list, show, create, archive and restore
    Project {
        #[command(subcommand)]
        command: ProjectCommand,
    },
    /// Task templates (templates/<name>.md): list, create, insert into inbox.md, archive and restore
    Template {
        #[command(subcommand)]
        command: TemplateCommand,
    },
    /// Replace a task with subtasks that inherit what they do not say (+project, @context, due:, wait:, ...)
    Split {
        /// Key shown by `gtodo list`: an ID (or its first 4+ characters) or a ~ temporary key
        task: String,
        /// Project for the subtasks (promotes the task to a project; its file is created if missing); "" removes it.
        /// Without this, the subtasks keep the task's project
        #[arg(long, short)]
        project: Option<String>,
        /// Subtasks, one argument each; +project, @context, due:, wait: and a leading (A) are read as in task lines
        #[arg(required = true)]
        subtasks: Vec<String>,
    },
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    let mut out = String::new();
    let result = run(cli, &mut out);

    // 出力先が先に閉じられた場合 (`gtodo list | head` など) は正常終了として扱う。
    match io::stdout().lock().write_all(out.as_bytes()) {
        Err(e) if e.kind() != io::ErrorKind::BrokenPipe => {
            eprintln!("gtodo: error: failed to write output: {e}");
            return ExitCode::FAILURE;
        }
        _ => {}
    }
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("gtodo: error: {e:#}");
            ExitCode::FAILURE
        }
    }
}

fn run(cli: Cli, out: &mut String) -> Result<()> {
    // エージェントが最初に読むので、データディレクトリが無くても出せるよう、決める前に返す。
    if let Some(topic) = cli.skill {
        out.push_str(commands::skill::text(topic));
        return Ok(());
    }
    let command = cli.command.unwrap_or(Command::Tui);
    // データディレクトリが無くても (インストールした直後でも) 作れるよう、決める前に返す。
    if let Command::Completions { shell } = command {
        let mut script = Vec::new();
        clap_complete::generate(shell, &mut Cli::command(), "gtodo", &mut script);
        out.push_str(&String::from_utf8(script)?);
        return Ok(());
    }
    if let Command::Tui = command {
        let mut warnings = Vec::new();
        let data_dir = config::resolve_data_dir(cli.data_dir, &ProcessEnv, Platform::current(), &mut |m| {
            warnings.push(m)
        })?;
        let keys = config::tui_config_path(&ProcessEnv, Platform::current());
        return tui::run(data_dir, warnings, keys);
    }

    let mut warn = |msg: String| eprintln!("gtodo: warning: {msg}");
    let data_dir = config::resolve_data_dir(cli.data_dir, &ProcessEnv, Platform::current(), &mut warn)?;
    let today = Local::now().date_naive();
    let ws = Workspace::open(data_dir, today, &mut warn)?;

    match command {
        Command::Tui | Command::Completions { .. } => unreachable!("handled above"),
        Command::Add {
            text,
            to,
            due,
            project,
            context,
            priority,
        } => {
            let fields = Fields {
                due,
                project,
                context,
                priority,
            };
            commands::add::run(&ws, &text.join(" "), to, fields, &mut warn, out)
        }
        Command::Done { task } => commands::done::done(&ws, &task, &mut warn, out),
        Command::Undone { task } => commands::done::undone(&ws, &task, &mut warn, out),
        Command::Cancel { task } => commands::cancel::run(&ws, &task, &mut warn, out),
        Command::Edit {
            task,
            text,
            due,
            project,
            context,
            priority,
        } => {
            let fields = EditFields {
                due,
                project,
                context,
                priority,
            };
            commands::edit::run(&ws, &task, &text.join(" "), fields, &mut warn, out)
        }
        Command::Move { task, to, wait } => commands::move_task::run(&ws, &task, to, wait, &mut warn, out),
        Command::List { target, json } => commands::list::run(&ws, target, json, out),
        Command::Search {
            terms,
            open,
            done,
            json,
        } => {
            let status = match (open, done) {
                (true, _) => Some(Status::Open),
                (_, true) => Some(Status::Done),
                _ => None,
            };
            commands::search::run(&ws, &terms, status, json, out)
        }
        Command::Queue { wait } => commands::queue::run(&ws, wait, out),
        Command::Sort => commands::sort::run(&ws, &mut warn, out),
        Command::Stats { json } => commands::stats::run(&ws, json, out),
        Command::Project { command } => commands::project::run(&ws, command, &mut warn, out),
        Command::Template { command } => commands::template::run(&ws, command, &mut warn, out),
        Command::Split {
            task,
            project,
            subtasks,
        } => commands::split::run(&ws, &task, project, &subtasks, &mut warn, out),
    }
}
