# CLAUDE.md

## プロジェクト概要

gtodo-md は Neovim プラグイン [gtodo-md.nvim](https://github.com/Nepenthes-1123/gtodo-md.nvim) の TUI/CLI 版 (Rust)。
Neovim 版と同じ `data_dir` を**同時に**共有できることを前提とする。進捗と決定事項は `ROADMAP.md` で管理する。

リポジトリ構成: 親ディレクトリの bare リポジトリ (`.git`) から作ったブランチごとの git worktree の1つ (`.main` が `main`)。

## コマンド

ホストには C リンカが無い (意図的に入れていない) ため、ビルド・テスト・clippy は Docker 上で実行する。
`cargo fmt` はリンカ不要なのでホストの cargo (mise) で実行してよい。

```sh
scripts/cargo-docker test
scripts/cargo-docker clippy --all-targets -- -D warnings
scripts/cargo-docker clippy --target x86_64-pc-windows-gnu --all-targets -- -D warnings   # Windows 向け
cargo fmt --all            # 列幅は 120 (rustfmt.toml)

# 生成物の再生成 (Neovim と gtodo-md.nvim のチェックアウトが必要)
nvim --clean --headless -l scripts/gen-golden-task.lua <path/to/gtodo-md.nvim>
nvim --clean --headless -l scripts/gen-golden-markdown.lua <path/to/gtodo-md.nvim>
nvim --clean --headless -l scripts/gen-golden-logic.lua <path/to/gtodo-md.nvim>
nvim --clean --headless -l scripts/gen-golden-recurring.lua <path/to/gtodo-md.nvim>
nvim --clean --headless -l scripts/gen-vim-charclass.lua > crates/gtodo-core/src/vim_class.rs
```

生成スクリプトは必ず `--clean` で実行すること。Vim の `\<` と `charclass()` はカレントバッファの `'iskeyword'` に依存するため、ユーザー設定が混ざると既定と異なる結果が記録される。

OS で分かれるコード (`#[cfg(unix)]` や `std::os::unix` を使うテストなど) を変えたら、Windows 向けの clippy も通す。
ホスト向けのビルドでは、Windows でだけ未使用になる import や `cfg` の付け忘れに気付けない。

## 構成

- `crates/gtodo-core` — Neovim に依存しない中核 (ライブラリ)。
  - `task.rs` — タスク行の文法。**ディスク上のタスク形式を知っているのはこのモジュールだけ**。他のモジュールがタグの正規表現を組んではならない (Lua 版ではこれを破って3件の静かな破損が起きた)。
  - `date.rs` — 期日表記の正規化。
  - `document.rs` — ファイル構造 (`header` / `preamble` / `sections`) の解析と書き出し。Lua 版 `io.parse_markdown` / `io.write_todo_file` の移植。
  - `sections.rs` — 管理対象セクションの名前と別名 (現在の名前・デフォルト名・Neovim 版が最後に起動したときの名前)。
  - `store.rs` — `data_dir` のファイル配置と読み込み。読む前の stat (`Stamp`) と改行コードを一緒に返す。
  - `atomic.rs` — ファイルのアトミックな置き換え (Lua 版 `atomic_replace` と同じ手順)。
  - `guard.rs` — 書く内容から、読んだときにあった見出し (トップヘッダー・必須セクション・`## YYYY-MM`) が消えていないかの確認 (Lua 版 `validate.lua` の保存時の検査に相当)。
  - `config.rs` — `config.json` と `data_dir` の場所の解決 (Neovim 版と共有する規則)。OS ごとの場所の規則は `Platform` で受け取り、どの OS 上でもテストする (パスの区切りや絶対パスの判定はホスト OS の規則になる)。
  - `settings.rs` — `data_dir/gtodo.json` (セクション名など、データの形と自動処理の設定。Neovim 版と共有する)。
  - `state.rs` — `.state.json` の読み書き。知らないキーも保ったまま書き戻す。`last_sections` は Neovim 版の記録であり、CLI から書き換えてはならない。`recurring` (定期タスクをどの日まで確かめたか) は両方のツールが読み書きする (空ならキーごと消す。Lua 版が空のテーブルを `[]` と書くため)。
  - `lock.rs` — `.gtodo.lock` (Neovim 版と共有する排他ロック)。
  - `logic/` — タスクリストに対する操作 (並べ替え・期日による昇格・完了タスクの取り出し・履歴への追記)。Lua 版 `logic/` の移植で、ファイルには触れない。
  - `daily.rs` — 日次ロールオーバー (完了タスクの移動・定期タスクの作成・期日による昇格・並べ替え。1 日 1 回を `.state.json` の `last_opened` で判定する)。定期タスクの記録は inbox.md へ書いた直後に書く (後の手順が失敗して整理をやり直すときに、同じ回を足し直さないため)。ロックは呼び出し元が持つ。
  - `ops.rs` — `data_dir` のファイルを読み、`logic/` の操作をして書き戻す。2 ファイルにまたがる移動の書き込み順 (追記してから削除) もここで固定する。ロックは呼び出し元が持つ。
  - `input.rs` — 利用者が入力したタスクの本文と項目 (期日・タグ・優先度・待ち先) の読み取りと検証。CLI の `add`・`edit`・`move --wait` と TUI のフォームで共有する (同じ入力がツールによって違うタスクにならないように)。
  - `key.rs` — タスクを指定するキー (ID、または行の内容から作る一時キー `~xxxxxx`) と、キーからのタスクの検索。一時キーのハッシュ (FNV-1a) を変えると既存のキーが無効になる。
  - `view.rs` — 読み取り専用のビュー (一覧・Queue・件数)。CLI と TUI で共有する。
  - `project.rs` — プロジェクトファイル (`projects/<tag>.md`) のフロントマター・雛形・名前の確かめ方・手で編集したときの検証・進捗の数え方 (Lua 版 `ui/project.lua` と `validate.lua` と同じ規則)。書き込み (作成・`status:` の書き換え) は `ops.rs`。
  - `template.rs` — テンプレート (`templates/<name>.md`) の名前・記法メモ・プレースホルダーの埋め方・挿入するタスクの作り方 (Lua 版 `ui/template.lua` と同じ規則)。書き込み (作成・アーカイブの移動・inbox.md への挿入) は `ops.rs`。
  - `recurring.rs` — 定期タスクの定義 (テンプレートのフロントマターの `type: recurring`・`repeat:`・`values:`) の読み取りと、「その日に作るか」「次に足す日」の判定 (Lua 版 `logic/recurring.lua` と同じ規則。ファイルには触れない)。テンプレートを読んで inbox.md へ足すのは `ops.rs` の `create_recurring`、どの日まで確かめたかの記録 (`.state.json` の `recurring`) は `daily.rs` が inbox.md へ書いた後に書く。
  - `split.rs` — タスクの分割で、サブタスクが元のタスクから引き継ぐ項目と、サブタスクを書くファイルの読み方 (Lua 版 `ui/split.lua` の分割)。書き込みは `ops.rs` の `split_task`。
  - `search.rs` — 検索の書き方と一致の規則 (本文の語は部分一致、期日・優先度・場所の条件、`-` の除外、`,` の OR、タグは完全一致・打っている途中は前方一致、NFKC と小文字にそろえて比べる)。CLI の `search` と TUI の検索で共有する。
  - `undo.rs` — 直前の操作の取り消し。変わったファイルの操作前の内容を `.gtodo-undo.json` (Neovim 版は読み書きしない) に積み、ファイルが操作の直後のままのときだけ書き戻す。元の内容そのものへ戻すので `guard.rs` は通さない (キャンセルで増えた月の見出しなどは消えるのが正しい)。
  - `lua_compat.rs` — Lua の `%s` / `vim.trim` と同じ範囲で空白を扱う補助。
  - `vim_class.rs` — `scripts/gen-vim-charclass.lua` の生成物。手で編集しない。
- `crates/gtodo` — CLI (`gtodo` コマンド) と TUI (`tui/`、`gtodo tui` と引数なしの `gtodo`)。`workspace.rs` が `data_dir` とその設定を読む。
  書き込むコマンドは必ず `writing.rs` の `with_lock` の中で書く (例外は、日次の整理を先にしない `writing::undo`) (ロック・無いファイルの作成・日次ロールオーバーを済ませるため)。タスクを変えるコマンドは、取り消せるように記録する `with_undo` を使う (TUI では `App::write_undoable`)。
  `filters.rs` は保存した検索条件 (`config.json` の隣の `filters.toml`) の読み書き。保存は末尾に足すだけで、利用者の書いた部分は書き直さない。
  TUI はロックの取り方 (待つ時間) と知らせの出し方を変えるため、同じ準備をする `run_locked` を使う (`with_lock` もこれを呼ぶ)。
  TUI はメモリ上のタスクを書き戻さない。操作のたびに `ops` でファイルを読み直し、タスクのキーで探して書く。
  - `tui/app.rs` — 状態とキー・マウスの操作 (描画と端末から切り離し、画面を通さずにテストする)。`draw.rs` — 描画 (クリックの行き先にするため、タブ・行・カード・カレンダーの日を描いた場所も記録する)。`keymap.rs` — 動作とキーの表 (最下段の案内とヘルプはここから作る)。`tui.toml` (`config.json` の隣) で動作ごとに置き換える (マウスを使うかも `tui.toml` の `[mouse]` で決め、ここで読む)。動作を足したら `Action::configurable`・`name` と README の表にも足す。`form.rs` — 追加・編集フォーム (core の `input` で読み、編集では変えた項目だけを渡す)。`complete.rs` — 入力欄の補完 (打った文字で始まる候補・その残りを薄く出す提案・`Tab` で入れる。フォームと最下段の入力欄で共有)。`queue.rs` — Queue の行 (core の `view::due_queue`・`wait_queue` から作る。CLI の `queue` もこの行を出力する)。`search.rs` — 検索の画面の状態 (正規化は読み込んだときに 1 回だけ、強調の範囲は描くときに求める)。`kanban.rs` — カンバンの列 (一覧のタブの行から作り、Done の列は done.md の全件を含む)。`calendar.rs` — カレンダーの画面の状態 (Queue の期日別と同じタスクを期日の日ごとに分ける。暦の格子は ratatui の `Monthly` で描き、入るだけの月を並べる)。`projects.rs` — プロジェクト画面の行 (core の `project::list` と進捗から作る。`projects/` は開いている間だけ 1 秒ごとに更新時刻を見て、変わったら読み直す)。`templates.rs` — テンプレート画面の行 (`templates/` か `templates/archive/` を読んで作る。開いている間だけ 1 秒ごとに更新時刻を見る)。`editor.rs` — `$VISUAL`・`$EDITOR` でファイルを開くコマンドを作る (`E` は一時ディレクトリのコピーを開き、閉じた後に core の `ops::write_edited` で検証して書き戻す)。`markdown.rs` — 本文の markdown を表示するときだけ整える (ファイル・フォーム・CLI の出力は元のまま)。整えた部分ごとに元の本文の範囲を持ち、検索の強調をそこに重ねる。
  - TUI のテストは `tui/tests.rs`。ratatui の `TestBackend` に描画して文字を比べる。
  **読むだけのコマンドはファイルを一切書き換えない** (書くと Neovim 側の未保存の編集が破棄されるため)。
  `tests/cli.rs` の `read_only_commands_never_create_or_modify_files` で固定している。
  結合テストは利用者の設定を読まないよう、`GTODO_CONFIG` に空の `config.json` を指定して実行する。
- `crates/gtodo/skill`・`skills/gtodo` — エージェント向けの skill。本文は `crates/gtodo/skill/` にあり、`gtodo --skill [main|commands|errors]` がバイナリに埋め込んだものを出力する (`commands/skill.rs`)。`main.md` (使うたびに読まれる。守ることとよく使うコマンドだけ)・`commands.md` (全コマンド)・`errors.md` (エラーごとの対処)。CLI のコマンド・オプション・出力・エラーメッセージを変えたら合わせて直す。
  `skills/gtodo/SKILL.md` は、利用者がエージェントの skill の置き場所へ入れる中継で、description と「`gtodo --skill` を実行する」だけを書く。
  守らせたいことは `main.md` の「必ず守ること」に書く。本文はツールの出力として読まれるため、ほかの節の箇条書きに置くと小さいモデルが守らないことがあった。
  `crates/gtodo/tests/skill.rs` で、すべてのコマンドとオプションが `commands.md` に載っていること・データディレクトリが無くても出力できること・`main.md` (4 KiB)・`SKILL.md` (1 KiB)・description (512 バイト) が上限に収まっていることを確かめる。説明の正しさは確かめない。

## 互換性の不変条件

- タスク行の解析結果・文字列化、ファイル構造の解析・書き出し、`logic/` の操作とタスクの完了・未完了・キャンセル (Lua 版 `editor.lua`) の結果は Lua 版と一致させる。`testdata/golden/*.json` は Lua 版から生成した期待値であり、Rust 側に合わせて手で書き換えてはならない。文法に関わる不一致は Lua 版を正として直す。ケースを増やすときは `task_cases.json` / `markdown/cases.json` / `logic/cases.json` / `recurring/cases.json` に足して再生成する。
- Lua 版の不具合と判断して挙動を変えた箇所は、ゴールデンテストに含めず、Rust 側の個別のテストと `ROADMAP.md` の決定事項に記録する。
- Vim の正規表現を移植するときは、`\s` は `[ \t]`、`\w` は `[0-9A-Za-z_]`、`[:space:]` は `[\t\n\x0B\x0C\r ]` に置き換える。Rust の `\s`/`\w`/`\b` は Unicode の範囲で判定するため、そのまま使うと全角スペースや日本語の直後で結果が変わる。`\<` は `task.rs` の `is_vim_word_start` を使う。
- 意図して Lua 版と挙動を変えた箇所は、コードコメントに理由を書く (例: `date.rs` の夏時間の扱い)。
- `data_dir` のファイルを書くときは必ず `atomic.rs` を通し、読んだときの `Stamp` を渡す (`fs::write` で直接書かない)。中身を書かずにファイルを動かすだけのとき (テンプレートのアーカイブ) は、`ops.rs` の `move_no_replace` (行き先を排他的に押さえてから rename) を使う。並行更新の検出とアトミックな置き換えが効かなくなり、Neovim 版の変更を潰す。
- 読んだファイルを書き戻すときは、`guard.rs` で読んだときの見出しが消えていないかを確かめてから書く (`ops.rs` の `Loaded` と `write_history` が行う)。新しい書き込み経路を足すときも通す。利用者が手で編集した内容 (TUI の `E`) は、代わりに Neovim 版の保存時の検証と同じ規則の `guard::hand_edit_problems` で確かめる (`ops::write_edited`)。取り消し (`undo.rs`) は例外。
- 2 ファイルにまたがる移動は必ず `ops.rs` の `append_then_remove` を通す (追記を先、削除を後)。順序が逆だと、後の書き込みに失敗したときタスクがどちらのファイルからも消える。
- `config.json` と `gtodo.json` は Neovim 版と共有する。知らないキーで止めてはならない (警告して無視する)。項目を足すときは ROADMAP の決定事項と README を更新し、Neovim 版でも同じ意味で読めるようにする。

## ローカライズ

コードコメントとドキュメントは日本語、識別子とエラー・警告のメッセージは英語。
Neovim 版の画面に対応する表示 (Queue の見出しなど) は Neovim 版の文言に合わせる。
