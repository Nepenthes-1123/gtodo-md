//! エージェント向けの skill (`skills/gtodo/`) が CLI と食い違っていないことの確認。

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
fn subcommands() -> Vec<String> {
    let help = help(&[]);
    let commands = help
        .split("Commands:\n")
        .nth(1)
        .expect("--help lists commands")
        .split("\n\n")
        .next()
        .unwrap();
    let names: Vec<String> = commands
        .lines()
        .filter_map(|line| line.split_whitespace().next())
        .filter(|name| *name != "help")
        .map(String::from)
        .collect();
    assert!(names.len() > 5, "failed to read commands from --help:\n{help}");
    names
}

fn long_options(command: &str) -> Vec<String> {
    let mut options: Vec<String> = help(&[command])
        .split(|c: char| c.is_whitespace() || matches!(c, ',' | '[' | ']' | '(' | ')' | '<' | '='))
        .filter(|word| word.len() > 2 && word.starts_with("--"))
        .filter(|word| !matches!(*word, "--help" | "--version"))
        .map(String::from)
        .collect();
    options.sort();
    options.dedup();
    assert!(
        options.iter().any(|o| o == "--data-dir"),
        "failed to read the options of `gtodo {command}` from --help"
    );
    options
}

#[test]
fn skill_shows_every_command() {
    let skill = skill_file("SKILL.md");
    for command in subcommands() {
        assert!(
            skill.contains(&format!("gtodo {command}")),
            "SKILL.md does not show `gtodo {command}`"
        );
    }
}

#[test]
fn skill_reference_describes_every_command_and_option() {
    let reference = skill_file("reference.md");
    for command in subcommands() {
        assert!(
            reference.contains(&format!("`gtodo {command}")),
            "reference.md does not describe `gtodo {command}`"
        );
        for option in long_options(&command) {
            assert!(
                reference.contains(&option),
                "reference.md does not describe {option} of `gtodo {command}`"
            );
        }
    }
}
