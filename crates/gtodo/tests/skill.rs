//! エージェント向けの使い方 (`gtodo --skill` と、それを実行させる `skills/gtodo/SKILL.md`) が
//! CLI と食い違っていないこと、エージェントのコンテキストを圧迫しない大きさに収まっていることの確認。

use std::fs;
use std::process::Command;

fn read(path: &str) -> String {
    let path = format!("{}/{path}", env!("CARGO_MANIFEST_DIR"));
    fs::read_to_string(&path).unwrap_or_else(|e| panic!("failed to read {path}: {e}"))
}

/// `gtodo --skill` が出力する本文 (`main`・`commands`・`errors`)。
fn topic(name: &str) -> String {
    read(&format!("skill/{name}.md"))
}

/// エージェントの skill の置き場所に置くファイル。
fn installed_skill() -> String {
    read("../../skills/gtodo/SKILL.md")
}

fn gtodo(args: &[&str]) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_gtodo"))
        .args(args)
        .env_remove("GTODO_DATA_DIR")
        .output()
        .unwrap()
}

fn help(args: &[&str]) -> String {
    let out = Command::new(env!("CARGO_BIN_EXE_gtodo"))
        .args(args)
        .arg("--help")
        .output()
        .unwrap();
    assert!(out.status.success(), "gtodo {args:?} --help failed");
    String::from_utf8(out.stdout).unwrap()
}

// clap の定義はバイナリクレートの中にあり結合テストから参照できないため、--help の出力から読む。
fn subcommands_of(args: &[&str]) -> Vec<String> {
    let help = help(args);
    let Some(commands) = help.split("Commands:\n").nth(1) else {
        return Vec::new();
    };
    commands
        .split("\n\n")
        .next()
        .unwrap()
        .lines()
        .filter_map(|line| line.split_whitespace().next())
        .filter(|name| *name != "help")
        .map(String::from)
        .collect()
}

/// `project list` のようなサブコマンドの下のコマンドも含めた、すべてのコマンド。
fn all_commands() -> Vec<Vec<String>> {
    let mut commands = Vec::new();
    for top in subcommands_of(&[]) {
        let nested = subcommands_of(&[top.as_str()]);
        if nested.is_empty() {
            commands.push(vec![top]);
        } else {
            commands.extend(nested.into_iter().map(|sub| vec![top.clone(), sub]));
        }
    }
    assert!(commands.len() > 10, "failed to read commands from --help: {commands:?}");
    commands
}

fn long_options(command: &[String]) -> Vec<String> {
    let args: Vec<&str> = command.iter().map(String::as_str).collect();
    let mut options: Vec<String> = help(&args)
        .split(|c: char| c.is_whitespace() || matches!(c, ',' | '[' | ']' | '(' | ')' | '<' | '='))
        .filter(|word| word.len() > 2 && word.starts_with("--"))
        .filter(|word| !matches!(*word, "--help" | "--version"))
        .map(String::from)
        .collect();
    options.sort();
    options.dedup();
    assert!(
        options.iter().any(|o| o == "--data-dir"),
        "failed to read the options of `gtodo {}` from --help",
        command.join(" ")
    );
    options
}

#[test]
fn skill_commands_describe_every_command_and_option() {
    let commands_md = topic("commands");
    for command in all_commands() {
        let name = command.join(" ");
        assert!(
            commands_md.contains(&format!("`gtodo {name}")),
            "commands.md does not describe `gtodo {name}`"
        );
        for option in long_options(&command) {
            assert!(
                commands_md.contains(&option),
                "commands.md does not describe {option} of `gtodo {name}`"
            );
        }
    }
}

#[test]
fn skill_prints_each_topic_without_a_data_directory() {
    // エージェントが最初に実行するため、データディレクトリが無くても出せて、何も作らない。
    let missing = tempfile::tempdir().unwrap();
    let data_dir = missing.path().join("none");
    let data_dir = data_dir.to_str().unwrap();
    for (args, name) in [
        (&["--skill"][..], "main"),
        (&["--skill", "main"], "main"),
        (&["--skill", "commands"], "commands"),
        (&["--skill", "errors"], "errors"),
    ] {
        let out = gtodo(&[&["--data-dir", data_dir], args].concat());
        assert!(
            out.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert_eq!(String::from_utf8(out.stdout).unwrap(), topic(name), "{args:?}");
    }
    assert!(!missing.path().join("none").exists(), "nothing is created");
    assert!(!gtodo(&["--skill", "nothing"]).status.success());
}

#[test]
fn installed_skill_runs_gtodo_skill_and_its_description_stays_small() {
    // description はどの会話にも読み込まれるため短くし、本文はコマンドに任せる。
    let skill = installed_skill();
    assert!(
        skill.contains("gtodo --skill"),
        "SKILL.md does not tell agents to run `gtodo --skill`"
    );
    assert!(skill.len() <= 1024, "SKILL.md is {} bytes (limit 1024)", skill.len());
    let description = skill
        .lines()
        .find_map(|line| line.strip_prefix("description: "))
        .expect("SKILL.md has a description");
    assert!(
        description.len() <= 512,
        "the description is {} bytes (limit 512)",
        description.len()
    );
}

#[test]
fn skill_main_stays_small_and_names_the_other_topics() {
    // main は skill を使うたびに読まれるため、詳細は必要なときだけ出す commands と errors に置く。
    let main = topic("main");
    assert!(main.len() <= 4096, "main.md is {} bytes (limit 4096)", main.len());
    for name in ["commands", "errors"] {
        assert!(
            main.contains(&format!("`gtodo --skill {name}`")),
            "main.md does not name `gtodo --skill {name}`"
        );
    }
}
