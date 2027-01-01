# gtodo のコマンド

`gtodo --skill` の詳細。必要な節だけを読む。

## ファイルとキー

| ファイル | 中身 |
| --- | --- |
| `inbox.md` | まだ整理していないタスク (`add` の既定の追加先) |
| `todo.md` | セクション Today / Next / Waiting / Someday |
| `done.md` | 完了したタスク (完了した翌日に移る) |
| `cancelled.md` | キャンセルしたタスク (`cancel` ですぐ移る) |
| `projects/<名前>.md` | プロジェクト (`project` で扱う) |
| `templates/<名前>.md` | テンプレート (`template` で扱う) |

- セクション名は利用者の設定で変わることがある (出力の `section` が `今日` など)。コマンドでは名前によらず `today` / `next` / `waiting` / `someday` と書く。
- キーは 6 桁の 16 進の ID。ID の無いタスクは `~` で始まる一時キーになる。一時キーのタスクを操作すると ID が付き、出力に出る。書き込みでファイルが書き直されると、ほかの ID の無いタスクにも ID が付くことがある。
- 書き込むコマンドは、その日の最初の実行で日次の整理 (完了したタスクを done.md へ、期日が来たタスクを Today へ) をする。標準エラーに `gtodo: moved ...` や `gtodo: warning: ...` が出ても失敗ではない。
- データの場所は利用者の設定で決まる。どのコマンドも `--data-dir DIR` で変えられるが、利用者に言われない限り付けない。
- 終了コード: 0 は成功、1 は失敗 (`gtodo: error: ...`、何も書かれていない)、2 は引数の誤り。

## 読むコマンド (ファイルを書き換えない)

- `gtodo list [TARGET] [--filter NAME] [--json]` — `TARGET` は `inbox` / `todo` / `today` / `next` / `waiting` / `someday` / `done` / `cancelled`。省くと inbox.md と todo.md の全件。`--filter` は保存した条件に当たるものだけ (inbox.md・todo.md では未完了だけ)。
- `gtodo search [TERM...] [--open | --done] [--json]` — inbox.md・todo.md・done.md から、すべての語に当たるタスク。語は本文の一部 (大文字小文字・全角半角を区別しない)、`+project`・`@context`・`wait:誰` (タグの値と完全一致)。
  - 期日: `due:DATE`・`'due:<=DATE'` (`<` `<=` `>` `>=`。`'` で囲む)・`due:overdue`・`due:any`・`due:none`。優先度: `priority:A`・`priority:none`。場所: `in:inbox|todo|today|next|waiting|someday|done` のどれか 1 つ。
  - 頭に `-` を付けると除く (`-@office`)。同じ種類なら `,` でどれか 1 つ (`@home,@phone`)。
- `gtodo filter list [--json]` — 利用者が名前を付けて保存した検索の条件 (`name`・`query`)。使うのは `gtodo list --filter NAME`。
- `gtodo stats [--json]` — Today と Inbox の未完了の件数。`{"inbox":1,"today":1}`
- `gtodo queue [--wait]` — 期日ごと (`--wait` は待ち先ごと) の人間向けの表示。JSON は無いので、判断には `list --json` の `due` と `wait` を使う。
- `gtodo project list [--archived] [--json]` — プロジェクトと進捗。
- `gtodo project show TAG [--json]` — プロジェクトの項目・進捗・未完了のタスク。
- `gtodo template list [--archived] [--json]` — テンプレートと、そのプレースホルダー (`placeholders`)。

## 書き込むコマンド

- `gtodo add TEXT... [--to inbox|today|next|waiting|someday] [--due DATE] [-p, --project NAME] [-c, --context NAME] [--priority A-Z]`
  - 出力: `added 8de066 to inbox.md`
  - 本文のタグも読む: `+project`・`@context`・`due:DATE`・`wait:WHO`・先頭の `(A)`。オプションが優先。`(` を含む本文は `"` で囲む。
  - Inbox に入れたタスクの期日がもう来ていれば Today へ移る (`moved 1 due task(s) to Today`)。
- `gtodo done KEY` / `gtodo undone KEY` — 完了にする / 取り消す。出力: `completed 8de066: 本文` / `reopened ...`。done.md へ移った後は取り消せない。
- `gtodo cancel KEY` — cancelled.md へ移す。
- `gtodo restore KEY` — cancelled.md から inbox.md へ戻す (キーは `list cancelled --json`)。出力: `restored 8de066 to inbox.md: 本文`
- `gtodo undo` — 直前の書き込みを取り消し、ファイルを前の内容に戻す。出力: `undid: completed: 本文`。利用者が TUI などでした操作も対象になるので、自分の直前の操作を取り消すときだけ使う。続けて実行すると、さらに前の操作を取り消す。
- `gtodo filter save NAME TERM...` — 検索の条件を保存する (`search` と同じ書き方)。利用者に頼まれたときだけ。
- `gtodo move KEY today|next|waiting|someday [--wait WHO]`
  - inbox.md か todo.md のタスクを移す。完了したタスクは移せない (先に `undone`)。Waiting 以外へ移すと `wait:` は消える。
  - `--wait` は `waiting` へ移すときだけ。省くと今の待ち先を残し、`--wait ""` で消す。待ち先に空白や `.` `,` `(` `)` は使えない。
- `gtodo edit KEY [TEXT...] [--due DATE] [-p, --project NAME] [-c, --context NAME] [--priority A-Z]`
  - 指定したものだけ変える。`TEXT` は本文を置き換える (タグだけなら本文は変えない)。`--due ""` などでその項目を消す。
  - 優先度だけを変えるときは `--priority`。inbox.md と todo.md のタスクだけ。
- `gtodo split KEY SUBTASK... [-p, --project NAME]`
  - タスクをサブタスクで置き換える。サブタスクは 1 つずつ引数で渡し、`add` と同じくタグも読む。書かなかったプロジェクト・期日などは元のタスクから引き継ぐ。
  - 出力: `split a1b2c3 into 2 task(s): 5f8991 8d7c92`。`-p` でサブタスクのプロジェクトを決める (ファイルが無ければ作る)。完了したタスクは分割できない。
- `gtodo sort` — 期日が来たタスクを Today へ移し、todo.md を並べ替える。
- `gtodo project new TAG` — `projects/TAG.md` を作る。名前に空白や `/` は使えない (エラーに直した名前が出る)。
- `gtodo project archive TAG` / `gtodo project restore TAG` — アーカイブする / 戻す。
- `gtodo template new NAME` — `templates/NAME.md` を作る (名前は英数字・`-`・`_`)。中身のタスク行は利用者が書く。
- `gtodo template insert NAME [--base DATE] [--set NAME=VALUE]...`
  - テンプレートのタスクを inbox.md へ足す。出力: `added 2 task(s) from weekly to inbox.md: 75a505 9bfdb3`
  - プレースホルダー (`template list --json` の `placeholders`) ごとに `--set project=site` を渡す。`due:+3d` などは `--base` の日付から数える。
- `gtodo template archive NAME` / `gtodo template restore NAME` — アーカイブする / 戻す。

エージェントが使わないもの: `gtodo tui` (利用者向けの画面。引数なしの `gtodo` でも開く)、`gtodo completions SHELL` (シェルの補完のスクリプト)。

## 期日 (DATE)

`today` / `t`、`tomorrow` / `tm`、`+3` / `+3d`、`+2w`・`+1m`・`+1y`、曜日 (`fri`・`monday`。今日と同じ曜日なら翌週)、`2026-07-02`・`2026/7/2`・`20260702`、`7-2`・`7/2` (今年)。`someday` や `来週` は使えない。JSON の `due` は `YYYY-MM-DD`。

## JSON の項目 (`list` / `search`)

タスクの配列 (無ければ `[]`)。値の無い項目は `null`。

- `key`: コマンドに渡すキー。`file`・`lnum`: ファイルと行番号。`section`: todo.md のセクション名 (done.md・cancelled.md では `2026-12` のような月、inbox.md では `null`)。
- `status`: `open` か `done`。`priority`: `A`〜`Z`。`content`: タグを除いた本文。`project`・`context`: `+`・`@` を除いた名前。
- `due`・`wait`・`created`・`completed_at`・`cancelled`: 期日・待ち先・作成日・完了日・キャンセル日。`id`: ID。`done`・`from`: 記録用 (使わなくてよい)。
