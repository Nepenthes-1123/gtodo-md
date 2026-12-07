# gtodo リファレンス

[SKILL.md](SKILL.md) の詳細。必要な節だけを読めばよい。

## ファイルとセクション

データディレクトリには次のファイルがある。CLI がすべてを扱う。ファイルを直接読み書きしない。

| ファイル | 中身 |
| --- | --- |
| `inbox.md` | まだ整理していないタスク (`add` の既定の追加先) |
| `todo.md` | セクション Today / Next / Waiting / Someday に分かれたタスク |
| `done.md` | 完了したタスク (完了した翌日の初回の書き込みで移る) |
| `cancelled.md` | キャンセルしたタスク (`cancel` ですぐ移る) |

- セクション名は利用者の設定で変わることがある (出力の `section` が `今日` などになる)。コマンドで指定するときは、名前によらず `today` / `next` / `waiting` / `someday` と書く。
- `projects/*.md` は CLI では扱えない。

## タスクのキー

- タスクには 6 桁の 16 進の ID (`id:`) がある。`list` の `key` はこの ID。
- ID の無いタスク (手で書いた行など) には、行の内容から作った一時キー (`~` + 6 桁) が付く。
  - 一時キーは行が書き換わると使えなくなる。Neovim 版が保存したときに ID を付けることもある。
  - `done` などで一時キーを指定すると、そのタスクに ID が付き、出力に表示される。以後はその ID を使う。
  - 書き込むコマンドがファイルを書き直すと、ほかの ID の無いタスクにも ID が付くことがある。書き込んだ後に別の一時キーを使うときは、`gtodo list --json` を取り直す。
  - シェルでは `'~aeac1c'` のように `'` で囲む (zsh などは囲まないと `~` をホームディレクトリとして展開して失敗する)。
- ID は他と区別できれば先頭の 4 文字以上だけで指定できる。ただし、エージェントは `key` をそのまま渡す。

## コマンド

すべてのコマンドに `--data-dir <DIR>` でデータディレクトリを指定できる。通常は不要 (設定ファイルから決まる)。

### 読むコマンド (ファイルを書き換えない)

- `gtodo list [TARGET] [--json]`
  - `TARGET`: `inbox` / `todo` (todo.md の全セクション) / `today` / `next` / `waiting` / `someday` / `done` / `cancelled`。省略すると inbox.md と todo.md。
- `gtodo search [TERM...] [--open | --done] [--json]`
  - `TERM` は `+project` か `@context`。複数書くとすべてに当てはまるもの (AND)。本文の言葉では探せない。本文で探すときは `list --json` の `content` を見る。
  - inbox.md・todo.md・done.md から探す (cancelled.md は含まない)。
  - `--open` は未完了だけ、`--done` は完了だけ。
- `gtodo stats [--json]` — Today の未完了と Inbox の未完了の件数。`{"inbox":1,"today":1}`
- `gtodo queue [--wait]` — 未完了のタスクを期日ごとに並べた人間向けの表示。`--wait` は待ち先 (`wait:`) ごと。JSON は無いので、エージェントは `list --json` の `due` と `wait` を使う。

### 書き込むコマンド

書き込むコマンドは、実行の前に次のことを自動で行う。標準エラーに `gtodo: moved ...` などと出ることがあるが、失敗ではない。

- 無いファイルを作る
- その日の最初の実行なら、日次の整理をする (完了したタスクを done.md へ、期日が来たタスクを Today へ移す)

コマンド:

- `gtodo add TEXT... [--to inbox|today|next|waiting|someday] [--due DATE] [-p, --project NAME] [-c, --context NAME] [--priority A-Z]`
  - 出力: `added 77e6e8 to inbox.md` / `added a7fd6b to Next`
  - 本文に書いたタグも読む: `+project`・`@context`・`due:DATE`・`wait:WHO`・先頭の `(A)`。オプションを付けたときはオプションが優先。
  - 例: `gtodo add "(A) 資料を作る +work @office due:fri"`
  - Inbox へ追加したタスクの期日がすでに来ていれば、Today へ移る (`moved 1 due task(s) to Today` と出る)。利用者の設定で移さない場合は、そのことが警告として出る。
- `gtodo done KEY` — 完了にする。出力: `completed 77e6e8: 牛乳を買う`。タスクはその場に残り、翌日に done.md へ移る。
- `gtodo undone KEY` — 完了を取り消す。出力: `reopened 77e6e8: 牛乳を買う`。done.md へ移った後は取り消せない。
- `gtodo cancel KEY` — cancelled.md へ移す。出力: `cancelled 77e6e8: 牛乳を買う`。**CLI では元に戻せない。**
- `gtodo move KEY today|next|waiting|someday [--wait WHO]`
  - inbox.md か todo.md のタスクを todo.md のセクションへ移す。完了したタスクは移せない (先に `undone`)。
  - 出力: `moved 07d3fa to Next: 本文` / `moved 232811 to Waiting (wait:田中さん): 本文`
  - Waiting 以外へ移すと `wait:` は消える。
  - `--wait` は移す先が `waiting` のときだけ使える。省略すると今の待ち先を残し、`--wait ""` で消す。すでに Waiting にあるタスクの待ち先を変えるときも使う。
  - 待ち先に空白や `.` `,` `(` `)` などは使えない (`田中さん`・`bob` は可、`bob smith` は不可)。
- `gtodo edit KEY [TEXT...] [--due DATE] [-p, --project NAME] [-c, --context NAME] [--priority A-Z]`
  - 指定したものだけを変え、それ以外は残す。出力: `edited a7fd6b: 新しい本文`
  - `TEXT` を渡すと本文を置き換える。`TEXT` にタグだけを書いた場合、本文は変えない。
  - `--due ""`・`-p ""`・`-c ""`・`--priority ""` でその項目を消す。
  - 優先度だけを変えるときは `--priority` を使う (本文の先頭の `(A)` は、後ろに本文があるときだけ優先度として読まれる)。
  - inbox.md と todo.md のタスクだけを編集できる。
- `gtodo sort` — 期日が来たタスクを Today へ移し、todo.md を並べ替える。何もなければ何も出力しない。

## 期日 (DATE) の書き方

| 書き方 | 意味 |
| --- | --- |
| `today` / `t` | 今日 |
| `tomorrow` / `tm` | 明日 |
| `+3` / `+3d` | 3 日後 |
| `+2w` / `+1m` / `+1y` | 2 週間後 / 1 か月後 / 1 年後 |
| `fri` / `monday` など | 次のその曜日 (今日と同じ曜日なら翌週) |
| `2026-07-02` / `2026/7/2` / `20260702` | その日 |
| `7-2` / `7/2` | 今年のその日 |

`someday` や `来週` のような書き方は使えない。ファイルには `YYYY-MM-DD` で書かれ、JSON の `due` もこの形。

## JSON の項目 (`list --json` / `search --json`)

タスクの配列。タスクが無いときは `[]`。値の無い項目は `null`。

| 項目 | 意味 |
| --- | --- |
| `key` | コマンドに渡すキー (ID か `~` で始まる一時キー) |
| `file` | `inbox.md` / `todo.md` / `done.md` / `cancelled.md` |
| `lnum` | ファイル内の行番号 |
| `section` | todo.md のセクション名 (`Today` など)。done.md・cancelled.md では `2026-12` のような月。inbox.md では `null` |
| `status` | `open` (未完了) か `done` (完了) |
| `priority` | `A`〜`Z` |
| `content` | 本文 (タグを除いたもの) |
| `project` / `context` | `+` / `@` を除いた名前 |
| `due` | 期日 `YYYY-MM-DD` |
| `wait` | 待ち先 |
| `created` / `completed_at` / `cancelled` | 作成日 / 完了日 / キャンセル日 |
| `id` | ID (無ければ `null`) |
| `done` / `from` | 記録用のタグ。気にしなくてよい |

## 終了コード

| コード | 意味 |
| --- | --- |
| 0 | 成功 |
| 1 | 失敗 (標準エラーに `gtodo: error: ...`)。何も書き込まれていない (下の「途中まで書いた」の例外を除く) |
| 2 | 引数の誤り (知らないコマンド・オプション・値) |

## エラーと対処

| エラー (`gtodo: error:` の後) | 対処 |
| --- | --- |
| `data directory not found: ...` | データディレクトリが無い。勝手に作らず、利用者に場所を確かめる |
| `no task in inbox.md or todo.md has the key "..."` | キーの誤り。`gtodo list --json` を取り直す |
| `no task without an ID matches "~..."; ... run gtodo list again` | 一時キーが使えなくなった。`gtodo list --json` を取り直す |
| `"..." matches more than one task: ...` | 同じ ID が複数ある。利用者に Neovim 版で片方の `id:` を消してもらう |
| `"..." is too short; ...` | ID を 6 桁すべて渡す |
| `"..." is in done.md; tasks moved there cannot be changed` | done.md・cancelled.md に移ったタスクは変えられない。利用者に伝える |
| `... is already completed` / `... is not completed` | すでにその状態。成功として扱ってよい |
| `... is completed; completed tasks cannot be moved` | 先に `gtodo undone KEY` してから `move` する |
| `... is held by another process ...; try again` | 少し待ってから 1 回だけ再実行する。続くなら利用者に伝える |
| `... was changed by another process after it was read; nothing was written` | `gtodo list --json` を取り直して、もう一度実行する |
| `invalid due date "..."` | 「期日の書き方」の形で渡す |
| `... cannot be written as wait: ...` | 待ち先から空白や記号を除く (`bob smith` → `bob_smith` など) |
| `--wait can only be used when moving to waiting` | `--wait` を外すか、移す先を `waiting` にする |
| `nothing to change: ...` | `edit` に新しい本文かオプションを渡す |
| `id: cannot be set when adding a task` など | 本文に `id:`・`completed_at:`・`done:`・`cancelled:`・`from:` を書かない |
| `the project, context, priority or wait: value cannot be written in a task line` | プロジェクト名などに空白を入れない。優先度は大文字 1 文字 |
| `the task text must be a single line` / `must not be empty` | 本文を 1 行にする / 空にしない |
| `unsupported search term "..."` | `search` には `+project` か `@context` だけを渡す |
| `the section names Neovim used last are invalid ...` | 利用者の設定の問題。`gtodo.json` を作らず、利用者に伝える |
| `the tasks were added to ... remove the duplicates by hand` | 途中まで書いた。再実行せず、そのまま利用者に伝える |
| `refusing to write ... (this is a bug in gtodo)` | 再実行せず、そのまま利用者に伝える |
