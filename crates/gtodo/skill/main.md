# gtodo

Todo を Markdown ファイルで管理する CLI。Neovim 版 (gtodo-md.nvim) と同じファイルを同時に使う。

## 必ず守ること

1. **タスクのファイル (`*.md`) を直接読み書きしない。** `gtodo` だけを使う。
2. **全件を取らず、絞って探す。** 依頼文の語で `gtodo search 語 --json` (本文の部分一致)。セクションなら `gtodo list today --json`。`gtodo list --json` は数百件になりうるので、絞れないときだけ使う。
3. **キーは出力の `key` を使い、推測しない。** `~` で始まるキーは `'~aeac1c'` のように `'` で囲む。書き込むと一時キーは使えなくなるので、以後は出力に出た 6 桁の ID を使う。
4. **候補が 2 つ以上か 0 なら、実行せずに利用者に聞く。** 追加の前にも search し、同じタスクがあれば `add` せずに `move` や `edit` を使う。
5. **書き込むコマンドは 1 回に 1 つ。** 終了コード 0 と出力の 1 行 (`added 8de066 to inbox.md` など) で成功が分かるので、確かめるために一覧を取り直さない。失敗 (0 以外) なら何も書かれていない。成功したコマンドを繰り返さない。
6. **削除のコマンドは無い。** 「消して」「削除して」「要らない」と言われても `cancel` を実行せず、キャンセルでよいか (または Neovim 版で行を消すか) を先に利用者に聞く。
7. **「〜終わった」「〜済んだ」は完了の依頼。** 聞き返さずに `done` する。ほかの変更も頼まれていれば、それも行う。

## よく使うコマンド

| 頼まれたこと | コマンド |
| --- | --- |
| 今日のタスク | `gtodo list today --json` |
| 探す | `gtodo search 牛乳 --json` (`+work`・`@office`・`wait:田中さん` も可。タグは完全一致。`--open` で未完了だけ。`'due:<=+7d'`・`priority:A`・`in:next`・除く `-@office` も可) |
| 追加 | `gtodo add 牛乳を買う --due tomorrow` (`--to today`、`-p work`、`-c office`、`--priority A`) |
| 完了 / 取り消し | `gtodo done KEY` / `gtodo undone KEY` |
| キャンセル / 戻す | `gtodo cancel KEY` / `gtodo restore KEY` (キーは `gtodo list cancelled --json`) |
| 今の操作を取り消す | `gtodo undo` (自分が直前にした操作だけ。ほかは利用者に確かめる) |
| 移す | `gtodo move KEY today` (today / next / waiting / someday) |
| 待ち先を変える | `gtodo move KEY waiting --wait 佐藤さん` |
| 本文・期日などを変える | `gtodo edit KEY 新しい本文` / `gtodo edit KEY --due fri` (`--due ""` で消す) / `gtodo edit KEY -p diy` (プロジェクト。`-c` は場所) |

期日の書き方: `today` `tomorrow` `+3d` `+2w` `fri` `2026-07-02` `7/2`

完了にしたタスクは、その日のうちは元の場所に `"status": "done"` で残る (done.md へ移るのは翌日)。

## 詳しい説明 (必要なときだけ出す)

- `gtodo --skill commands`: 上の表に無い操作 (プロジェクト・テンプレート・分割・件数など)、オプションの詳細、JSON の項目。
- `gtodo --skill errors`: `gtodo: error:` が出て対処が分からないとき。エラーの文言の行だけを見る。
