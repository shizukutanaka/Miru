# LANE-CHECKPOINT — miru-session-remote-bounds

状態: 完了

## 済
- 作業ツリーとブランチ `lane/miru-session-remote-bounds` を確認。
- 起点コミット `ce66c52` が merge commit で、実変更は `57e19f5` 側にあることを確認。
- `57e19f5` の実変更範囲を実測: miru-host は `InputEvent` 値域・保持キー数、miru-mcp は JPEG/PNG 寸法・画素预算・PNG 出力上限と stale frame 抑止。
- miru-host セッションループの受信メッセージ面を棚卸し: InputEvent / ClipboardSync / SelectDisplay / RequestClipboard / OpenUrl / QosHint / FileTransfer / Pong / Close。
- remote_bridge 受信応答面を棚卸し: signal/handshake 応答、VideoFrame、ClipboardSync、Close、その他無視メッセージ。
- 残存是正を実装:
  - `QosHint` の protocol 値域外 (`min_quality > 100`、未知 mode) を拒否。
  - Text clipboard の invalid UTF-8 を lossy 変換せず拒否。
  - `SelectDisplay` の未知 display index を拒否し、無効 index による capture 再初期化を止めた。
  - file transfer の `max_session_bytes` を session loop に接続し、session total write bytes を制限。
  - miru-mcp remote_bridge の video codec negotiation を JPEG-only に限定し、非 JPEG frame を native decode へ入る前に拒否。それに伴い未使用の `miru-codec` 依存を除去。
- 入力面・応答面の一覧、是正根拠、テスト結果、未検証事項、ループへの還元、選ばなかった案を `REPORT.md` に記録。

## 検証済
- `cargo test -p miru-host`: 46 passed / 0 failed / 1 ignored。
- `cargo test -p miru-mcp`: unit 31 passed + integration 8 passed / 0 failed。
- `cargo test --workspace` (miru-client を除外しない全走): 300 passed / 0 failed / 2 ignored / 43 result groups。
- `cd crates/miru-client/ui && npx vitest run`: 79 passed / 2 skipped / 0 failed。

## 残
- commit / push のみ。
