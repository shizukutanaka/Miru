# REPORT — miru-session-remote-bounds

## 概要

本レーンでは、Miru の残存2面を点検した。

1. `miru-host` のセッション入力面で、main `ce66c52` の対象から漏れた値域・形状の検証がないか。
2. `miru-mcp` の remote bridge が受け取る応答側データで、サイズ・形状の上限または検証がない面がないか。

結論として、既存の transport / file transfer / clipboard / input 上限は多くの面を既に覆っていた。一方で、次の残存 gap を是正した。

- `QosHint` の未知 mode と `min_quality > 100` を拒否。
- `ClipboardFormat::Text` の invalid UTF-8 を lossy 変換せず拒否。
- `SelectDisplay` で存在しない display index を拒否。
- file transfer の `max_session_bytes` を session ループへ配線し、複数転送・再送 chunk を含むセッション合計書込み量を制限。
- remote bridge の video decode path を JPEG-only に限定し、VP9/VP8 frame を native decoder へ渡す前に拒否。

プロトコル定義、通信形式、版数、仕様文書の変更は行っていない。wire message の型や符号化は変更していない。remote bridge が handshake で advertise する codec 集合の実装選択のみを狭めた。

## 起点変更の実測

`ce66c52` は merge commit で、実変更は `57e19f5` 側にあった。実測した既覆面は次の通り。

- `miru-host/src/input_handler.rs`
  - mouse/scroll 座標の protocol 値域 `0.0..=1.0`
  - scroll delta の finite 検査
  - Text event の 4096 chars 上限
  - key code の 64 bytes 上限
  - held key tracking の 256 entries 上限
- `miru-mcp/src/remote_bridge.rs`
  - decoded frame dimension / RGB byte budget
  - JPEG decode 前の dimension preflight
  - PNG 出力 32 MiB cap
  - 不正 frame を stale capture ではなく error として返す方向付け

したがって、これらの面は本レーンで重複実装せず、残っている semantic validation と decode-path validation だけを対象にした。

## 入力面・応答面の一覧

### miru-host セッション入力面

| 面 | 判定 | 根拠・対応 |
|---|---|---|
| `Msg::InputEvent` | ce66c52 で覆済み | rate limit 1000 events/sec、座標 0.0–1.0、finite scroll、Text 4096 chars、key code 64 bytes、held keys 256 entries。本レーンでは変更なし。 |
| `Msg::ClipboardSync` size | 既存の枠組みで覆済み | viewer から host への clipboard は session ループで 16 MiB cap。 |
| `ClipboardFormat::Text` shape | 本レーンで是正 | Text payload は text なので invalid UTF-8 を `String::from_utf8_lossy` で書き換えず、OS clipboard へ入れる前に拒否。HTML/Image は opaque bytes であり、既存 16 MiB cap の対象なので追加値域検証は行わない。 |
| `Msg::SelectDisplay` | 本レーンで是正 | advertised display layout に存在しない index を拒否。未知 index 連投による capture 再初期化を止めた。 |
| `Msg::RequestClipboard` | 問題なし | payload を持たず、host clipboard を送り返すだけ。host 側 push clipboard text は 1 MiB に truncate される。 |
| `Msg::OpenUrl` | 既存の枠組みで覆済み | `http://` / `https://` のみ許可、URL は 2048 bytes cap。 |
| `Msg::QosHint` | 本レーンで是正 | mode は `quality` / `balanced` / `smooth` のみ許可。`min_quality` は documented range 0–100 に限定。`max_fps` は `u8` であり、0 は既存実装で override なしを意味するため追加制限なし。 |
| `Msg::FileTransfer` concurrent count | 既存の枠組みで覆済み | in-flight transfer は 8 件まで。 |
| `Msg::FileTransfer` per-file size / offset / hash / path | 既存の枠組みで覆済み | per-file 10 GiB default、declared size を超える chunk は abort、SHA-256 hex 形式検査、filename sanitization、safe path resolution、temp file cleanup。 |
| `Msg::FileTransfer` session total bytes | 本レーンで是正 | `FileTransferConfig::max_session_bytes` (default 100 GiB) が未接続だったため、session loop に byte counter を追加。Start が budget を超える場合は即拒否し、chunk 受信時に実際に書き込んだ bytes を累計する。重複/再送 chunk も保守的に消費量として数える。 |
| `Msg::Pong` / `Msg::Close` | 問題なし | QoS/終端制御のみで、large allocation や OS 入力へ直接到達しない。transport frame cap が先行する。 |

### remote bridge 応答側

| 面 | 判定 | 根拠・対応 |
|---|---|---|
| transport frame size | 既存の枠組みで覆済み | relay receive は 4 MiB payload + 4 byte header cap、send 側も mirror cap。QUIC/connection 側にも対応する上限がある。relay server 側にも oversized frame drop がある。 |
| signal/handshake 応答 | 既存の枠組みで覆済み | handshake は timeout 付きで、固定長 key/signature parse と signature verification を行う。追加の unbounded retention は見つからなかった。 |
| `Msg::VideoFrame` metadata dimensions | ce66c52 で覆済み | width/height を decode 前に検査するが、hostile peer が metadata で嘘をつけるため、単独では十分ではない。 |
| JPEG frame bytes | ce66c52 で覆済み | `image` crate の dimension/allocation limits、32 MiB PNG output cap、失敗時は stale frame ではなく rejection。 |
| VP9/VP8 frame bytes | 本レーンで是正 | compressed bitstream 内の実寸法を native decode 前に安全に検証できないため、remote bridge の negotiation を JPEG-only に限定。非 JPEG frame は native decode に入る前に拒否。`miru-codec` 依存を miru-mcp から除去。 |
| `Msg::ClipboardSync` response | 既存の枠組みで覆済み | Text のみ 1 MiB まで保持、UTF-8 変換に失敗した場合は保持しない。非 Text は remote bridge の clipboard text cache に入れない。 |
| `Msg::Close` / その他の message | 問題なし | Close で受信 loop を抜け、その他の message は保持せず無視する。large allocation を追加しない。 |
| MCP stdio input | 既存の枠組みで覆済み | line reader は 8 MiB cap で overlong line を drain/resync する。 |
| MCP tool input/output | 既存の枠組みで覆済み | key type text 4096 chars、clipboard write 1 MiB、clipboard read 1 MiB truncate、open_url http/https、tool capability/rate limit。 |

## 是正内容と根拠

### 1. `QosHint` の protocol domain validation

変更: `crates/miru-host/src/session.rs`

`apply_hint` は未知 mode を静かに `balanced` へ倒し、`min_quality` は `u8` なので documented range 0–100 を超える値を受け入れていた。viewer の preference は capture/encoder control に影響するため、適用前に明示 validation を入れた。

- mode は `quality` / `balanced` / `smooth` のみ。
- `min_quality <= 100` のみ。
- 不正な hint は接続を落とさず warn して無視する。既存の session 内エラー処理方針に合わせた。

### 2. Text clipboard の invalid UTF-8 reject

変更: `crates/miru-host/src/input_handler.rs`

`ClipboardFormat::Text` は opaque binary ではなく text payload なので、invalid UTF-8 を lossy conversion で書き換えると、peer が送った bytes と異なる内容を host clipboard に置くことになる。OS clipboard injection の前に `std::str::from_utf8` で拒否するようにした。

### 3. `SelectDisplay` の display index 実在検査

変更: `crates/miru-host/src/session.rs`

従来は任意の `u8` index で capture 再初期化を試行できた。advertised display layout に存在しない index は semantic error なので、capturer 生成前に拒否するようにした。これにより、未知 index 連投による capture re-init churn を防ぐ。

### 4. file transfer の session total byte budget

変更: `crates/miru-host/src/session.rs`, `crates/miru-host/src/safe_fs.rs`

`FileTransferConfig::max_session_bytes` は default 100 GiB で定義されていたが、session layer から参照されていなかった。per-file cap だけでは、複数 file を連続転送することで session 内の総書込み量を無制限にできた。

session loop に `file_transfer_session_bytes` を追加し、chunk 書込みごとに累計する。Start 時点で session budget を超える size なら早期拒否し、chunk 時点で残 budget を超えるなら transfer を abort して temp file を消す。重複/再送 chunk も実際に write した bytes として保守的に数える。

### 5. remote bridge の JPEG-only decode path

変更: `crates/miru-mcp/src/remote_bridge.rs`, `crates/miru-mcp/Cargo.toml`, `Cargo.lock`

従来の remote bridge は VP9/VP8/JPEG を advertise し、VP9/VP8 は native decode 後の width/height を検査していた。しかし hostile host は frame metadata の width/height に嘘をつける。VP9/VP8 の実寸法は compressed bitstream 内にあり、native decode 前の検査を正確に行うには decoder の header/reference-frame state の一部をこちらで再実装する必要がある。post-decode validation では、検査より前に decoder が出力 buffer を確保する可能性がある。

remote bridge の用途は interactive video viewport ではなく MCP screenshot なので、decode 前に `image` crate で dimension/allocation preflight できる JPEG に限定した。frame codec が JPEG 以外なら native decode path に入る前に拒否する。これに伴い、miru-mcp から未使用となった `miru-codec` 依存を除去した。

## 追加した回帰テスト

### miru-host

- `valid_qos_hints_are_accepted`
- `qos_hint_quality_above_protocol_range_is_rejected`
- `unknown_qos_hint_mode_is_rejected`
- `select_display_index_must_exist_in_advertised_layout`
- `file_transfer_start_larger_than_session_budget_is_rejected`
- `file_transfer_session_budget_counts_rewritten_chunks`
- `invalid_utf8_text_clipboard_is_rejected_before_os_injection`

### miru-mcp

- `bridge_advertises_only_self_validating_jpeg_decode_path`
- `non_jpeg_frame_codec_is_rejected_before_native_decode`

## テスト結果

### 対象テスト

最終ソースに対して実行した結果。

- `cargo test -p miru-host`
  - unit: 46 passed / 0 failed / 0 ignored
  - `tests/loopback.rs`: 0 passed / 0 failed / 1 ignored
  - `tests/token_issue.rs`: 0 tests
  - 合計: 46 passed / 0 failed / 1 ignored
- `cargo test -p miru-mcp`
  - unit: 31 passed / 0 failed / 0 ignored
  - integration `tests/local_bridge_e2e.rs`: 8 passed / 0 failed / 0 ignored
  - 合計: 39 passed / 0 failed / 0 ignored

### 全走

最終ソースに対して `cargo test --workspace` を miru-client を除外せず実行した。

- 43 test result groups
- 300 passed / 0 failed / 2 ignored
- compiler warnings: 0

frontend も実行した。

- `cd crates/miru-client/ui && npx vitest run`
- 8 test files passed
- 79 passed / 2 skipped / 0 failed

## 未検証事項

- 実機の multi-monitor 環境で `SelectDisplay` 正常切替と capture 再初期化の挙動は未検証。今回の検証は index validation の unit test と既存 test suite。
- remote bridge の JPEG-only negotiation を実際の外部 host / relay / MCP client と通した end-to-end 検証は未実施。検証は codec advertisement / frame codec validation の unit test と local bridge e2e。
- VP9/VP8 decode path 本体は miru-client 側に残っており、本レーンでは変更していない。miru-client の interactive video path に同種の pre-decode dimension 問題があるかは本レーンの実機検証範囲外。
- `cargo clippy --all-targets -- -D warnings` は未実行。
- repo-wide `cargo fmt` は既存の unrelated formatting churn が大きいため実行せず、変更ファイルは compile/test で検証した。formatting 差分の完全な std 準拠は未検証。
- fuzz / bench / ignored loopback test は今回実行していない。

## ループへの還元

- security config field が `#[allow(dead_code)]` 付きで残っている場合は、「将来接続予定」ではなく未配線の制御面として audit queue に載せる価値がある。今回の `max_session_bytes` が該当した。
- サイズ上限だけでなく semantic domain validation を checklist に残す必要がある。`QosHint.mode` は size 的には小さくても未知値の silent fallback が制御意味を変える例だった。
- response-side validation は「metadata preflight」だけでは不十分な場合がある。compressed media では metadata と bitstream 内の実寸法が分離できるため、self-validating decode path か bitstream parser 付き preflight のどちらかを要求するとよい。
- codec negotiation の advertisement を狭めることは wire protocol を変えずに attack surface を減らせる。ただし、interactive viewer と tool/screenshot consumer で要求が違うため、consumer ごとの最適 codec 集合を別々に監査するとよい。
- 全 workspace test をローカルで再現するには miru-client の system library と frontend dist が必要。今回は `gdk-3.0` 系の導入と frontend build で通過した。次のレーンでは環境準備を先に済ませると待ち時間を削れる。

## 選ばなかった案と理由

### VP9/VP8 bitstream dimension preflight parser を実装する案

選ばなかった。VP9/VP8 の寸法は uncompressed header だけでなく frame type / reference state に依存し、正確な preflight は decoder state の一部を複製する。保守的に誤れば valid frame を落とし、緩くすれば hostile bitstream を通す。remote bridge の用途は screenshot なので、JPEG-only negotiation の方が小さく検証可能な解だった。

### VP9/VP8 decode を残して post-decode validation だけ強化する案

選ばなかった。decode 後の width/height 検査では、検査までに native decoder が出力用メモリを確保する可能性を排除できない。本レーンが対象にしたのはまさに decode 前の allocation risk だった。

### 不正な `QosHint` を接続切断にする案

選ばなかった。session 内の他の malformed input と同様、1つの不正 control message で接続全体を落とすと可用性を悪化させる。warn して無視する既存方針に揃えた。

### `QosHint.mode` の文字列長だけを制限する案

選ばなかった。長さ制限は memory/log 側の問題にはなるが、未知 mode が silently balanced へ倒れる semantic gap は解決しない。transport cap とログ truncateは既にあるため、今回必要だったのは enum domain validation だった。

### invalid UTF-8 clipboard を lossy のまま許容する案

選ばなかった。`ClipboardFormat::Text` は text として扱う以上、byte-level の malformed payload を replacement character で書き換えて OS clipboard に入れるべきではない。早期 reject の方が原因を追跡できる。

### file transfer を per-file cap のみで閉じる案

選ばなかった。per-file cap は単一 file のサイズを制限するが、複数 file の連続転送による session total を制限しない。既存 config に session budget がある以上、そちらを配線する方が仕様意図に近い。

### repo-wide `cargo fmt` を実行する案

選ばなかった。既存の unrelated formatting churn を大きく含み、本レーンの差分を読みにくくするため。変更ファイルは手動で最小限の整形に留めた。
