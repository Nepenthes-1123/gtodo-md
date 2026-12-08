//! エージェント向けの使い方 (`gtodo --skill`)。
//!
//! 本文をバイナリに埋め込み、インストールしている版のコマンドと食い違わないようにする。
//! エージェントの skill の置き場所には、これを実行するよう書いた `skills/gtodo/SKILL.md` だけを置く。

use clap::ValueEnum;

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum Topic {
    /// Rules and the commands used most (read every time)
    Main,
    /// Every command and option, due dates and JSON fields
    Commands,
    /// What to do for each error
    Errors,
}

pub fn text(topic: Topic) -> &'static str {
    match topic {
        Topic::Main => include_str!("../../skill/main.md"),
        Topic::Commands => include_str!("../../skill/commands.md"),
        Topic::Errors => include_str!("../../skill/errors.md"),
    }
}
