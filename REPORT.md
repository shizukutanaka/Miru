# Patrol report — miru-mcp stdio 行長上限 (2026-12-13)

- Branch: `patrol/miru-mcp-stdio-line-cap` (base: main `f278305`)
- Commit: `6c088b1d6d87f931c687316aaf647c26553651cf`（実装コミット。本ファイルのハッシュ更新のみを行う後続コミットが先端になる場合があるため、正確な先端は `git rev-parse HEAD` で確認のこと）
- 変更ファイル: `crates/miru-mcp/src/lib.rs` のみ（`git diff --stat` で確認済み）

## 変更概要

`run_stdio` が `BufReader::lines()` で上限なしに行を読んでいたため、改行を含まない
入力でメモリが際限なく伸びる問題に対処した。あわせて、parse error 時に未検証の
行全体をログへ echo していたのをバイト長のみの記録に改めた。

1. 公開定数 `MAX_LINE_BYTES = 8 MiB` を導入。根拠コメント付き: 最大の正当
   ペイロードは `clipboard_write` の `text`（JSON schema `maxLength` = 1 MiB）
   であり、JSON エスケープとリクエスト封筒の余裕を見て 8 MiB。
2. 行読みを `read_line_capped` ヘルパーに分離。`AsyncBufRead::fill_buf` /
   `consume` ベースで、保持するのは最大 `MAX_LINE_BYTES` まで。上限超過の行は
   改行まで読み捨て（drain）し、`LineRead::TooLong { bytes }` を返すことで
   ストリーム再同期を可能にした。EOF 到達時は pending バイトの有無と
   oversized フラグで `Line` / `TooLong` / `Eof` を正しく区別する。
3. `run_stdio` 側は `TooLong` に対して JSON-RPC エラー応答
   （id: null、code: `PARSE_ERROR` -32700）を返して処理を継続する。
   プロセスは終了しない。ログには行のバイト長のみ出力。
4. parse error のログも行内容の echo をやめ `({n} byte line)` のみにした。
   クライアントへ返す serde のエラーメッセージは従来どおり。

## 判断メモ

- エラーコードは `PARSE_ERROR` を選択。上限超過の行はフレームとして受理
   できない = パース不能入力、という扱い。`INVALID_REQUEST` は「有効な JSON
   だが Request として不正」の意味合いが強く、ここでは行を読み切る前に
   拒否しているため不適と判断。
- UTF-8 不正行への挙動は従来どおり（`lines()` が `Err` を返すとループ脱出
   していたのと同じく、ログして終了）。今回の対象外なので挙動を変えていない。
- 上限値の前提（正当な最大行が 8 MiB に収まる）は崩れなかった:
  `clipboard_write` の text 上限 1 MiB を JSON 文字列としてエスケープしても
  制御文字・非 ASCII の worst case でも 6 倍（\uXXXX 化）に留まりうる点に
  留意したが、ツール側 schema はバイト長ではなく文字数上限であり、かつ
  エスケープが膨らむのは制御文字のみ（多バイト UTF-8 はそのまま通る）。
  8 MiB は 1 MiB ペイロードの最悪ケース（全バイトが `\uXXXX` 必須の制御
  文字）でも ~6 MiB + 封筒で収まる。

## テスト結果

`cargo test -p miru-mcp` — 全合格（lib 24 + e2e 8 + doc 0）。

新規回帰テスト（lib.rs `#[cfg(test)]`）:
- `lines_within_cap_are_read` — 上限内の行が通常どおり読める（`\n` / `\r\n` /
  終端改行なしの3形態）。
- `oversized_line_is_drained_and_stream_resyncs` — 上限超過行が `TooLong`
  になり、次の正常行が正しく読める（再同期）。
- `oversized_line_at_eof_still_reports_too_long` — 改行なしで EOF に達した
  超大行も `TooLong` として報告される。
- `line_exactly_at_cap_is_accepted` — 境界値（ちょうど cap）が受理される。
- `empty_input_is_eof` — 空入力で正常終了。

## ループへの還元

- 分類: 欠陥パターン P-03（形の検証に深さ上限がない）のトランスポート版。
  ツール入力側の上限は揃っていたが、入口の stdio フレーミングが無制限
  だった典型例。「個別フィールドの上限があっても、フレーム/行/メッセージ
  単位の上限が無ければ意味がない」という点検として再発点検に使える。
- 再発点検（次回種候補）: 同じパターンを他のトランスポート境界に当てる。
  例: miru-signal の WebSocket メッセージ長上限（ws read の
  `max_message_size` 相当が設定されているか）、miru-transport の
  QUIC ストリームの受信バッファ上限、relay 経路のフレーム長。
  また「ログへ未検証入力を echo する」箇所の横断 grep
  （`error!`/`warn!` の引数に生の `line`/`input`/`body` 変数）も安価に回せる。

## 選ばなかった案と理由

- `tokio::io::AsyncBufReadExt::read_until` で読んでから長さを見る案:
  `read_until` は内部で無制限にバッファへ積むため、肝心の DoS 条件を
  解消できない。却下。
- `tokio_util::codec::LinesCodec` / `FramedRead` 案: `max_length` 付きで
  同目的を果たせるが、依存クレートこそ既存（tokio-util は workspace に
  ある）でも miru-mcp 側の Cargo.toml への依存追加が必要になり、
  「依存の追加禁止」レーン指示に触れる。自前の 30 行ヘルパーで済むため不採用。
- 上限超過でプロセス終了する案: 脅威モデル上、stdio への 1 注入で
  サーバー全体を落とせる方が悪い。行単位拒否＋再同期を選択（指示どおり）。
- `INVALID_REQUEST` 使用: 上記「判断メモ」のとおり `PARSE_ERROR` を採用。
