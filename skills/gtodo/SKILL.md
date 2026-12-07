---
name: gtodo
description: gtodo コマンドで Markdown の Todo (gtodo-md / gtodo-md.nvim のデータ) を読み書きする。利用者がタスク・Todo・やること・Inbox・Today・GTD について、一覧・検索・追加・完了・キャンセル・移動・編集を頼んだときに使う。「タスク」と言わなくても、「〜終わった」「〜をやめる」「〜待ちに変えて」「期限を〜にして」のように、やることの状態や期日や待ち先を変える依頼なら使う。Use for listing, searching, adding, completing, cancelling, moving or editing tasks with the gtodo CLI.
---

# gtodo

`gtodo` は Markdown ファイル (`inbox.md`・`todo.md` など) で Todo を管理する CLI。
Neovim 版 (gtodo-md.nvim) と同じファイルを同時に使う。

## 必ず守ること

1. **タスクのファイル (`*.md`) を直接読み書きしない。** 必ず `gtodo` コマンドを使う。直接書くと Neovim 版の編集を壊す。
2. **タスクを読むときは `--json` を付ける。** `gtodo list --json` / `gtodo search ... --json` / `gtodo stats --json`。表示用の出力を解析しない。
3. **キーは推測しない。** 既存のタスクを操作するときは、先に `gtodo list --json` で `key` を取り、それを渡す。
4. **追加する前に、同じタスクが無いか確かめる。** 「〜を今日やることにして」「〜の期限を〜にして」は、既存のタスクを移す・変える依頼であることが多い。`gtodo list --json` に似た `content` のタスクがあれば、`add` せずに `move` や `edit` を使う。
5. **書き込むコマンドの出力に出た ID を使う。** `~` で始まるキーは一時キーで、書き込むと使えなくなる。書き込んだ後は、出力に出た 6 桁の ID を使うか、`gtodo list --json` を取り直す。
6. **`~` で始まるキーは必ず `'` で囲む。** 例: `gtodo done '~aeac1c'`。囲まないとシェルがホームディレクトリとして展開して失敗する。
7. **終了コードを確かめる。** 0 なら成功。0 以外なら失敗で、何も書き込まれていない。
   - 成功したコマンドは繰り返さない (同じタスクが 2 回追加される)。
   - 標準エラーの `gtodo: warning: ...` や `gtodo: moved ...` は知らせであり、失敗ではない。
   - 書き込むコマンドは 1 回に 1 つだけ実行する。`;` でつながず、成功を確かめてから次を実行する。
8. **`cancel` は元に戻せない。** どのタスクか曖昧なときは、実行する前に利用者に確かめる。

## 頼まれたこと → コマンド

| 頼まれたこと | コマンド |
| --- | --- |
| タスクを見たい | `gtodo list --json` (inbox と todo のすべて) |
| 今日のタスク | `gtodo list today --json` |
| Inbox だけ | `gtodo list inbox --json` |
| 完了・キャンセルしたタスク | `gtodo list done --json` / `gtodo list cancelled --json` (下の注意を参照) |
| プロジェクトやコンテキストで探す | `gtodo search +work @office --json` (未完了だけなら `--open`) |
| 件数だけ | `gtodo stats --json` |
| 期日ごとの一覧を利用者に見せる | `gtodo queue` (人間向けの表示。期日で判断するときは `list --json` の `due` を使う) |
| タスクを追加 | `gtodo add 本文` (Inbox へ) / `gtodo add 本文 --to today` |
| 期日・プロジェクト付きで追加 | `gtodo add 資料を作る --due fri -p work -c office --priority A` |
| 完了にする | `gtodo done <key>` |
| 完了を取り消す | `gtodo undone <key>` |
| やめる (キャンセル) | `gtodo cancel <key>` |
| 別のセクションへ移す・今日やることにする | `gtodo move <key> next` / `gtodo move <key> today` (today / next / waiting / someday) |
| 誰かの返事待ちにする | `gtodo move <key> waiting --wait 田中さん` |
| 本文や期日を変える | `gtodo edit <key> 新しい本文` / `gtodo edit <key> --due tomorrow` |
| 期日を消す | `gtodo edit <key> --due ""` |
| 期日が来たものを Today へ集めて並べ替える | `gtodo sort` |

`done` で完了にしたタスクは、その日のうちは元の場所に `"status": "done"` で残る。done.md へ移るのは翌日なので、今日完了にしたタスクは `gtodo list done` には出ない。今日完了にしたものは `gtodo list --json` で `status` が `done` のタスクを見る。

これ以外の操作 (タスクの削除、`projects/*.md` の操作など) は CLI にはない。ファイルを直接編集せず、利用者に Neovim 版で行うよう伝える。

## 既存のタスクを操作する手順

1. `gtodo list --json` (または `gtodo search ... --json`) を実行する。
2. 結果の `content` (本文) を見て、利用者が言ったタスクを選ぶ。
   - 候補が 2 つ以上あるときや、見つからないときは、推測せず利用者に聞く。
3. 選んだタスクの `key` を使ってコマンドを実行する。例: `gtodo done 77e6e8`
4. 終了コードと出力を確かめて、結果を利用者に伝える。

## 出力の例

```console
$ gtodo add 牛乳を買う +home
added 77e6e8 to inbox.md

$ gtodo list inbox --json
[
  {
    "key": "77e6e8",
    "file": "inbox.md",
    "section": null,
    "status": "open",
    "content": "牛乳を買う",
    "project": "home",
    "due": null,
    ...
  },
  {
    "key": "~aeac1c",
    "content": "手で書いたタスク",
    ...
  }
]

$ gtodo done 77e6e8
completed 77e6e8: 牛乳を買う

$ gtodo move '~aeac1c' next
moved 07d3fa to Next: 手で書いたタスク      ← 一時キーのタスクに ID 07d3fa が付いた。以後は 07d3fa を使う

$ gtodo done zzzzzz
gtodo: error: no task in inbox.md or todo.md has the key "zzzzzz"      ← 終了コード 1
```

## もっと詳しく

オプションの一覧、期日の書き方、JSON の各項目、エラーごとの対処は [reference.md](reference.md) を読む。
エラーが出て対処が分からないときは、まず reference.md の「エラーと対処」を見る。
