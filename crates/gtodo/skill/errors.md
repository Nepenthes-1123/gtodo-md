# gtodo のエラーと対処

`gtodo: error:` の後の文言で探し、該当する行だけを見る。

| エラー | 対処 |
| --- | --- |
| `data directory not found` | データの場所が無い。作らずに利用者に確かめる |
| `no task in inbox.md or todo.md has the key` | キーの誤り。search か list を取り直す |
| `no task without an ID matches "~...` | 一時キーが使えなくなった。search か list を取り直す |
| `matches more than one task` | 同じ ID が複数ある。利用者に Neovim 版で片方の `id:` を消してもらう |
| `is too short` | ID を 6 桁すべて渡す |
| `is in done.md` / `is in cancelled.md` | 移った後のタスクは変えられない。cancelled.md なら `gtodo restore KEY` で戻せるので、利用者に聞く |
| `no task in cancelled.md matches` | `gtodo list cancelled --json` でキーを取り直す |
| `nothing to undo` / `so it cannot be undone` | 取り消せない。何も書かれていない。`undone`・`restore`・`move` などで戻せるか考える |
| `was undone only in` | 一部だけ取り消された。利用者に伝え、原因が無くなってから `gtodo undo` をもう一度実行する |
| `no filter named` | エラーか `gtodo filter list` に出た名前を使う |
| `cannot read the due date in` / `cannot read the priority in` / `unknown place in` / `mixes different kinds` | 検索の条件の書き誤り。エラーに出た書き方に直す |
| `is already completed` / `is not completed` | すでにその状態。成功として扱う |
| `completed tasks cannot be moved` | 先に `gtodo undone KEY` |
| `is held by another process` | 少し待って 1 回だけ再実行する。続くなら利用者に伝える |
| `was changed by another process after it was read` | 何も書かれていない。search か list を取り直して再実行する |
| `invalid due date` | 期日の書き方を直す (`today` `+3d` `fri` `2026-07-02` など) |
| `cannot be written as wait:` | 待ち先から空白や記号を除く (`bob smith` → `bob_smith`) |
| `--wait can only be used when moving to waiting` | `--wait` を外すか、移す先を `waiting` にする |
| `nothing to change` | `edit` に本文かオプションを渡す |
| `cannot be set when` | 本文に `id:`・`completed_at:`・`done:`・`cancelled:`・`from:` を書かない |
| `created: cannot be changed` | 本文から `created:` を除く |
| `value cannot be written in a task line` | プロジェクト名などに空白を入れない。優先度は大文字 1 文字 |
| `would be read back differently` | 本文の先頭が `(A)` のように読まれる。本文を変えて再実行する |
| `--priority takes one letter` | `--priority A` のように 1 文字 |
| `must be a single line` / `must not be empty` | 本文を 1 行にする / 空にしない |
| `cannot be used as a project file name` | エラーに出た名前を使う |
| `already exists` | すでにある。作らずにそれを使う |
| `no project file` / `no template named` | 名前の誤り。`project list` / `template list` で確かめる |
| `give a value for every placeholder` | エラーに出た名前ごとに `--set 名前=値` を渡す。値が分からなければ利用者に聞く |
| `has no task lines` | テンプレートにタスク行が無い。利用者に伝える |
| `the section names Neovim used last are invalid` | 利用者の設定の問題。`gtodo.json` を作らずに利用者に伝える |
| `remove the duplicates by hand` | 途中まで書いた。再実行せずに利用者に伝える |
| `this is a bug in gtodo` | 再実行せずに利用者に伝える |
