//! エージェント向けの skill (`skills/gtodo/`) が CLI と食い違っていないこと、
//! エージェントのコンテキストを圧迫しない大きさに収まっていることの確認。

use std::fs;
use std::process::Command;

fn skill_file(name: &str) -> String {
    let path = format!("{}/../../skills/gtodo/{name}", env!("CARGO_MANIFEST_DIR"));
    fs::read_to_string(&path).unwrap_or_else(|e| panic!("failed to read {path}: {e}"))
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
    let commands_md = skill_file("commands.md");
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
fn skill_entry_and_description_stay_small() {
    // SKILL.md は skill が使われるたびに、description はどの会話にも読み込まれるため、
    // 詳細は必要なときだけ読む commands.md と errors.md に置く。
    let skill = skill_file("SKILL.md");
    assert!(skill.len() <= 4096, "SKILL.md is {} bytes (limit 4096)", skill.len());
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
fn skill_links_only_to_files_that_exist() {
    let skill = skill_file("SKILL.md");
    for name in ["commands.md", "errors.md"] {
        assert!(
            skill.contains(&format!("]({name})")),
            "SKILL.md does not link to {name}"
        );
        skill_file(name);
    }
}
