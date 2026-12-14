# Miru FEATURE-MAP

作成基準: feature-map-rollout/STANDARD.md。値はすべてソース実測(grep/読解で裏取り済み)。
実測スナップショット: commit `cfee5acdbb3704c14224b89f346e79aaf249cd56` (origin/main)、バージョン v0.1.0。
「未確認」と明記した項目以外は、記載の識別子がリポジトリ内に実在することを確認済み。

注意: このリポジトリは GUI アプリ(Tauri)を含み、実機ディスプレイ上での操作計測は行えない。
「核の流れ」の操作数は**ソースから導いた設計上の値**であり、実機計測値ではない(実測欄は全て「未確認」)。

## 1. 機能一覧

### 1.1 ビューア UI(crates/miru-client/ui,Tauri v2 + React)

到達方法の表記: 画面遷移は `App.tsx` の view 状態。UI の文言は i18n キー(ja/en)で定義。

| 機能 | 到達方法 | 識別子(実在確認済み) | 備考 |
|---|---|---|---|
| 初回オンボーディング | 初回起動時に自動表示 | `OnboardingWizard`, ストレージキー `miru.onboarded` | 4 ステップ: welcome / fingerprint / trust_axes / ready。スキップ可 |
| 接続画面 | ナビ「接続」(nav.connect) | `ConnectScreen`, 入力 id `connect-device-id`(maxLength 9), `connect-signal-url` | デバイス ID は XXXX-XXXX 形式(8 桁 16 進大文字) |
| 接続実行 | 接続画面で ID 入力→接続ボタン | Tauri コマンド `connect` | シグナル URL は `miru.signal` に保存される |
| LAN ピア探索 | 接続画面の LAN 探索ボタン | Tauri コマンド `discover_lan_peers`, mDNS `_miru._tcp.local.` | 見つかったピアをワンクリックで接続先に入力 |
| 信頼済みピア一覧 | 接続画面下部 | Tauri コマンド `list_trusted_peers` | ワンクリック接続。`revoke_peer` コマンドは存在するが UI ボタンは無い |
| フィンガープリント表示 | タイトルバー / オンボーディング | Tauri コマンド `fingerprint` | 8 バイト hex のコロン区切り(16 桁 hex) |
| TOFU ペアリング確認 | 初回接続時にモーダル表示 | `PairingDialog`, Tauri コマンド `confirm_pairing` | ホスト側は初回接続を自動受入(TOFU)し警告バナーを表示。`MIRU_REQUIRE_PAIRING_CONFIRM=1` で未承認デバイスを拒否する strict モード。PIN 入力は dead code(`requirePin=false`、ConnectArgs.pin は削除済み。docs/FEATURE_AUDIT.md item 9) |
| セッション画面(映像表示) | 接続成功後自動遷移 | `SessionScreen` | キャンバス描画 |
| WebCodecs デコード | セッション中自動(対応 WebView) | `WebCodecsRenderer`, `webcodecsVp9Supported`, Tauri コマンド `set_decode_mode` | VP9/VP8 を WebView で HW デコード。失敗時は JPEG パスへ自動フォールバック(ADR 0013/0020) |
| マウス/キーボード/ホイール/タッチ入力送信 | セッション画面での操作 | Tauri コマンド `send_input`, `KeyTracker`, `TouchGestures` | Ctrl+W/Q/H/M はビューア側でブロック(`BLOCKED_CHORDS`)、ツールバーから明示送信可。ロングプレス 500ms = 右クリック(`LONG_PRESS_MS`) |
| マルチディスプレイ切替 | セッション画面のディスプレイタブ | `DisplayTabs`, Tauri コマンド `select_display` | — |
| クリップボード送受信 | セッション画面ツールバー | Tauri コマンド `send_clipboard`, `request_clipboard` | 受信はイベント `clipboard-sync` で自動反映 |
| 画質モード切替 | セッション画面の品質選択 | Tauri コマンド `send_qos_hint` | モード: quality / balanced / smooth |
| ファイル送信 | セッション画面のファイル選択 | Tauri コマンド `send_file` | UI/コマンド側上限 100 MiB。ただし既定のペアリング権限は Control であり、ファイル転送は Permission::Full のみ有効化されるため既定構成ではホスト側で処理されない(未確認: 権限昇格の経路) |
| 全画面表示 | ツールバーボタン | DOM Fullscreen API | — |
| 切断/再接続 | ツールバーの切断ボタン | Tauri コマンド `disconnect` | 自動再接続は最大 3 回(`MAX_RECONNECT_ATTEMPTS`)、バックオフ 2〜16 秒 equal jitter |
| 統計表示/品質インジケータ | セッション画面のステータス | Tauri コマンド `session_stats` | RTT >300ms または損失 >10% で poor、>150ms/>3% で warn。10 秒無フレームで stall 扱い |
| 音声ミュート切替 | ツールバーボタン | Tauri コマンド `set_audio_muted` | ホスト側は loopback/monitor デバイスがある場合のみ音声を送出。マイクにはフォールバックしない |
| 監査ログ画面 | ナビ「監査」(nav.audit) | Tauri コマンド `audit_summary`, `audit_entries` | 表示は最大 200 件 |
| コンステレーション画面 | ナビ | Tauri コマンド `constellation_devices` | デバイス一覧表示 |
| タイムライン画面 | ナビ | (timeline view) | — |
| エージェントトークン発行 | AI 連携画面 | Tauri コマンド `issue_agent_token` | TTL は最大 15 分にクランプ(MCP 側 `MAX_TTL_SECS` と共通) |
| 録画 | セッション画面 | Tauri コマンド `start_recording`, `stop_recording`, `list_recordings`, `get_recording_frame` | ビューア側録画。ホスト側にも録画あり(下表) |
| 言語切替 | UI 設定 | i18n locales `ja` / `en` | キー例 `nav.connect` |

### 1.2 ホスト / シグナル CLI(crates/miru-host, crates/miru-signal)

| 機能 | 到達方法 | 識別子 | 備考 |
|---|---|---|---|
| ホスト起動 | `cargo run -p miru-host` | 環境変数 `MIRU_SIGNAL` | 起動時にデバイス ID をバナー表示 |
| ホスト永続化(サービス) | `miru-host service` サブコマンド | `service install` / `service print-unit` | systemd unit 出力等 |
| 監査ログ検証/表示 | `miru-host audit verify` / `audit show` | feature `agent` 有効時のみ | hash-chain 検証 |
| エージェントトークン発行(CLI) | `miru-host token issue` | feature `agent` 有効時のみ | 要求 TTL は最大 15 分にクランプ |
| シグナルサーバ | `cargo run -p miru-signal` / docker-compose | 環境変数 `MIRU_RDV_PORT`(既定 21115), `MIRU_RELAY_PORT`(21117) | ランデブー + リレー |
| リレーセッション | シグナルが発行するトークンで接続 | トークン 32 hex 文字、ピア待機タイムアウト 30 秒 | リレーはバイナリ転送のみ |
| 署名付き登録の強制 | 環境変数 `MIRU_REQUIRE_SIGNED_REGISTER` | — | 公開ホスト名 `MIRU_PUBLIC_HOST` |
| リモート URL を開く | ビューア/MCP からの指示メッセージ | ホスト側 `MAX_URL_BYTES` 2048 | — |

### 1.3 MCP サーバ(crates/miru-mcp,LLM エージェント連携)

起動: stdio の MCP サーバ。プロトコルバージョン文字列 `"2024-11-05"`。
環境変数: `MIRU_AGENT_TOKEN`, `MIRU_SIGNAL`(既定 `ws://localhost:21115/ws`), `MIRU_HOST_DEVICE_ID`, `MIRU_ISSUER_PUBKEY`, `MIRU_AUDIT_LOG`, `MIRU_INSECURE_NO_PARENT_CHECK`, `MIRU_ALLOW_STUB`, `MIRU_DISPLAY_IDX`, `MIRU_FORCE_LOCAL`。

| ツール名 | 機能 | 必要 capability |
|---|---|---|
| `miru_screen_capture` | 画面キャプチャ取得(PNG、region 指定可) | ScreenRead |
| `miru_mouse_move` | マウス移動(正規化 0-1) | PointerMove |
| `miru_mouse_click` | クリック(left/right/middle、double 可) | PointerClick |
| `miru_scroll` | スクロール(dx/dy ±100 にクランプ) | PointerMove |
| `miru_key_type` | テキスト入力 | KeyType |
| `miru_key_combo` | キーコンボ | KeyCombo |
| `miru_clipboard_read` | クリップボード読取 | ClipboardRead |
| `miru_clipboard_write` | クリップボード書込 | ClipboardWrite |
| `miru_open_url` | URL を開く | OpenUrl |
| `miru_status` | 接続状態取得 | — |

セキュリティ機構: レートリミット(下表)、リプレイ防止 `ReplayGuard`(nonce 窓 1000、有効期間 30 秒)、audit への画面ハッシュ記録(Visual Prompt Injection 対策の provenance)、親プロセス検査(`MIRU_INSECURE_NO_PARENT_CHECK` で無効化可)。

### 1.4 内部プロトコル/クレート(ユーザー直接操作面を持たない主要機能)

| 機能 | 識別子 | 備考 |
|---|---|---|
| 暗号ハンドシェイク | `miru-common` X25519 ECDH + ChaCha20-Poly1305 | `PROTOCOL_VERSION` 1、リプレイ窓 `REPLAY_WINDOW` 128 |
| デバイス ID | `miru_common::session::DeviceId` | XXXX-XXXX(8 桁 16 進大文字) |
| コーデック | `miru-codec` | 既定ビルドは JPEG のみ。`vpx` feature で VP9/VP8、`ffmpeg` feature で HW コーデック(AV1/H265/H264、エンコーダが実際に開けた場合のみ)。`MAX_FRAME_DIM` 32768 |
| 映像キャプチャ | `miru-capture` | Windows DXGI / macOS CGDisplay / Linux X11。PipeWire(Wayland)は配線済みだが DMA-BUF zero-copy は未着手 |
| 音声 | `miru-audio` | Opus 48kHz、フレーム 960 サンプル(20ms)。mono/stereo/5.1/7.1 レイアウト対応。ホスト送出はステレオ 128kbps(loopback デバイスがある場合のみ) |
| QoS 適応 | `BbrQos`(miru-transport 内) | RTT/BW 窓 10 秒、調整間隔 200ms。bitrate 500〜50000kbps、fps 15/30 段階・上限 60。初期値 60fps/5000kbps |
| NAT 越え | STUN + UDP hole-punch(miru-transport) | 失敗時はリレーにフォールバック |
| LAN discovery | `miru-discovery` | mDNS ピア保持上限 `MAX_PEERS` 256 |
| コンステレーション | `miru-constellation` | Ed25519 署名によるデバイス参加。`MAX_JOIN_CLOCK_SKEW_SECS` 300、handoff トークン TTL 上限 `MAX_HANDOFF_TTL_SECS` 300 秒。handoff の UI 経路は未確認 |
| 入力注入 | `miru-input` | SendInput/CGEvent/uinput。ホスト側 `input_handler`: `MAX_EVENTS_PER_SEC` 1000、`MAX_TEXT_CHARS` 4096 |
| ホスト側録画 | `miru-host` recording | 上限既定 10 GiB(`DEFAULT_MAX_RECORDING_BYTES`)、環境変数 `MIRU_MAX_RECORDING_BYTES` |
| サンドボックス | `miru-sandbox` | — |
| 透明性レポート | `miru-transparency` | — |

## 2. 核の流れ(最初の成功まで)

前提: シグナルサーバとホストが既に起動済みで、ビューアと同一ネットワーク経路がある。
操作数の数え方: クリック/入力 1 アクション = 1 操作。オンボーディングはスキップ経路。

### 2.1 ビューアからの初回接続(設計上の値)

| ステップ | 操作 | 操作数(設計) | 操作数(実測) |
|---|---|---|---|
| 1 | アプリ起動→(初回のみ)オンボーディングをスキップ | 1 | 未確認 |
| 2 | 接続画面でデバイス ID を入力 | 1 | 未確認 |
| 3 | 接続ボタンを押す | 1 | 未確認 |
| 4 | フィンガープリントを目視比較し、ペアリング承認ボタンを押す(ホスト側でも承認) | 2 | 未確認 |
| 計 | — | **5** | **未確認** |

変動要素:
- オンボーディングを全ステップ踏む場合は +3 操作(計 8)。
- 2 回目以降(TOFU 済み)はステップ 4 が不要(計 3)。信頼済みピア一覧からのワンクリック接続なら計 2(起動+クリック)。
- シグナル URL が既定と異なる場合は URL 入力が +1。
- フルセットアップ(シグナル起動・ホスト起動を含む)はシェルコマンド 2 回が別途必要: `cargo run -p miru-signal` と `MIRU_SIGNAL=ws://localhost:21115/ws cargo run -p miru-host`。

### 2.2 MCP(エージェント)からの最初の成功(設計上の値)

| ステップ | 操作 | 操作数(設計) | 操作数(実測) |
|---|---|---|---|
| 1 | ビューアの AI 連携画面または `miru-host token issue`(feature `agent`)でトークン発行 | 1 | 未確認 |
| 2 | MCP クライアント設定に `MIRU_AGENT_TOKEN` 等の環境変数を記述 | 1 | 未確認 |
| 3 | MCP クライアントから `miru_screen_capture` を呼ぶ | 1 | 未確認 |
| 計 | — | **3** | **未確認** |

## 3. 上限と定数

### プロトコル/暗号
| 定数 | 値 | 場所 |
|---|---|---|
| プロトコルバージョン `PROTOCOL_VERSION` | 1 | miru-common |
| リプレイ窓 `REPLAY_WINDOW` | 128 | miru-common crypto |
| デバイス ID 形式 | XXXX-XXXX(8 桁 16 進大文字) | miru-common session |
| ハンドシェイクタイムアウト | 15 秒 | miru-host session.rs(`handshake timed out after 15 s`) |
| ビューア自動再接続 `MAX_RECONNECT_ATTEMPTS` | 3 回(バックオフ base 2s / cap 16s) | miru-client state.rs |
| ホストのシグナル再接続バックオフ | base 5 秒 / cap 120 秒(`SIGNAL_BACKOFF_BASE_SECS`/`SIGNAL_BACKOFF_MAX_SECS`) | miru-host session.rs |

### シグナルサーバ
| 定数 | 値 | 備考 |
|---|---|---|
| 接続レート制限 `CONNECT_RATE_LIMIT` | 20 回/60 秒/IP | — |
| 最大デバイス数 `DEFAULT_MAX_DEVICES` | 10,000 | env `MIRU_MAX_DEVICES` |
| 最大リレーセッション数 `DEFAULT_MAX_RELAY_SESSIONS` | 5,000 | env `MIRU_MAX_RELAY_SESSIONS` |
| リレーメッセージ上限 `MAX_RELAY_MSG_BYTES` | 4 MiB | — |
| ランデブー ping 間隔 `RENDEZVOUS_PING_INTERVAL` | 30 秒 | — |
| 送信タイムアウト `SEND_TIMEOUT` | 15 秒 | — |
| 未クレームスロット TTL `UNCLAIMED_SLOT_TTL` | 60 秒 | — |
| device_id 上限 | 256 バイト | 登録時検証 |
| pubkey / pub_addr / signature | 64 / 128 / 128 文字 | 登録時検証 |
| リレートークン | 32 hex 文字 | ピア待機 30 秒 |

### 映像/音声/入力
| 定数 | 値 | 場所 |
|---|---|---|
| 最大フレーム寸法 `MAX_FRAME_DIM` | 32768 px | miru-codec |
| QoS bitrate 範囲 | 500〜50,000 kbps | miru-transport BbrQos |
| QoS fps | 初期 60、下限 15/30 段階、上限 60 | 同上 |
| QoS 調整間隔 | 200ms(RTT/BW 窓 10 秒) | 同上 |
| WebCodecs デコードキュー上限 `MAX_QUEUE_BEFORE_DROP` | 4(超過でデルタフレーム破棄) | webcodecs-renderer.ts |
| 音声 | 48kHz / 20ms フレーム(960 サンプル) / ホスト送出 128kbps ステレオ | miru-audio |
| ホスト入力レート制限 `MAX_EVENTS_PER_SEC` | 1000 イベント/秒 | miru-host input_handler.rs |
| テキスト入力上限 `MAX_TEXT_CHARS` | 4096 文字 | 同上 |
| タッチロングプレス `LONG_PRESS_MS` | 500ms(右クリック) | touch-gestures.ts |
| タッチ移動スロップ `MOVE_SLOP` | 0.01(正規化座標) | 同上 |
| ブロックされるキーコード `BLOCKED_CHORDS` | Ctrl+W/Q/H/M(ツールバーから明示送信可) | key-tracker.ts |
| ディスプレイ数上限 | 16、名前 64 文字 | miru-common |

### ファイル/クリップボード/録画
| 定数 | 値 | 場所 |
|---|---|---|
| ファイル送信 UI/コマンド上限 | 100 MiB(`MAX_DATA_BYTES` = 100×1024×1024) | miru-client commands.rs, SessionScreen.tsx |
| ファイル転送の同時実行上限 `MAX_CONCURRENT_TRANSFERS` | 8 | miru-host session.rs |
| ファイル名重複の連番上限 `MAX_DEDUP` | 9999 | 同上 |
| ホスト側ファイルサイズ上限 | 10 GiB | miru-host |
| クリップボード: UI 送信側事前キャップ | 1 MiB | SessionScreen.tsx |
| クリップボード: Tauri コマンド上限 | 10 MiB | commands.rs |
| クリップボード: ホストが受け入れる viewer 送信上限 `MAX_VIEWER_CLIP_BYTES` | 16 MiB | miru-host session.rs |
| クリップボード: ホスト送出の切詰め | 1 MiB(`clip_truncate`) | 同上 |
| URL を開く上限 `MAX_URL_BYTES` | 2048 バイト | miru-host session.rs |
| ホスト録画上限 `DEFAULT_MAX_RECORDING_BYTES` | 10 GiB(env `MIRU_MAX_RECORDING_BYTES`) | miru-host recording.rs |

### MCP/エージェント
| 定数 | 値 | 場所 |
|---|---|---|
| stdio 行上限 `MAX_LINE_BYTES` | 8 MiB | miru-mcp |
| キー入力上限 `KEY_TYPE_MAX_CHARS` | 4096 文字 | miru-mcp |
| クリップボード上限 | 1 MiB | miru-mcp |
| リプレイ防止 nonce 窓 `NONCE_WINDOW` / 有効期間 `VALIDITY` | 1000 / 30 秒 | miru-mcp replay.rs |
| MCP プロトコルバージョン | "2024-11-05" | miru-mcp |
| トークン TTL 上限 `MAX_TTL_SECS` | 15 分 | miru-agent |

MCP レートリミット(burst / 日上限,`Policy::default_for`):
ScreenRead 10/s・1000/日,ClipboardRead 5/s・500/日,FileRead 5/s・500/日,
PointerMove 60/s・10000/日,PointerClick 10/s・1000/日,KeyType 20/s・5000/日,
KeyCombo 10/s・1000/日,ClipboardWrite 2/s・200/日,FileWrite 10/分・100/日,
OpenUrl 20/分・200/日,ShellExec 1/分・30/日。

### discovery / constellation
| 定数 | 値 | 場所 |
|---|---|---|
| LAN ピア保持上限 `MAX_PEERS` | 256 | miru-discovery |
| mDNS サービスタイプ | `_miru._tcp.local.` | miru-discovery |
| コンステレーション参加の時計ずれ許容 `MAX_JOIN_CLOCK_SKEW_SECS` | 300 秒 | miru-constellation |
| handoff トークン TTL 上限 `MAX_HANDOFF_TTL_SECS` | 300 秒 | miru-constellation |

## 4. 確かめ方

### テスト/検証コマンド
```bash
cargo test --workspace                                  # Rust 全テスト
cd crates/miru-client/ui && npm install && npm test     # フロントエンド vitest
scripts/verify-offline.sh                               # オフライン検証ゲート(レジストリ遮断環境用)
cargo test -p miru-host --test loopback -- --ignored    # E2E ループバック(要環境)
cargo clippy --all-targets -- -D warnings               # lint
```

### 動作確認(最短ループ)
```bash
cargo run -p miru-signal                                    # 端末1: シグナル(ports 21115/21117)
MIRU_SIGNAL=ws://localhost:21115/ws cargo run -p miru-host  # 端末2: ホスト(デバイス ID がバナー表示される)
cd crates/miru-client && cargo tauri dev                    # 端末3: ビューア
# ビューアでデバイス ID を入力→接続→フィンガープリント確認→映像が表示されれば成功
```

### この地図の値の検証方法
- 定数は `rg 'MAX_EVENTS_PER_SEC|MAX_CONCURRENT_TRANSFERS|CONNECT_RATE_LIMIT|DEFAULT_MAX_DEVICES|MAX_RELAY_MSG_BYTES'` 等でソースに直接当たれる。
- コマンド一覧は `rg 'tauri::command' crates/miru-client/src-tauri/src/commands.rs` と `lib.rs` の `invoke_handler`。
- UI の画面遷移は `crates/miru-client/ui/src/App.tsx`、入力 id は `ConnectScreen.tsx`。
- MCP ツール名は `crates/miru-mcp/src/server.rs` の `dispatch` マッチアーム。

### 未確認項目の一覧
- 核の流れの全操作数(実機 GUI 計測ができないため設計値のみ)。
- ファイル送信の権限昇格経路(既定ペアリング権限 Control ではファイル転送ハンドラが有効化されない。UI に権限変更経路は見当たらない)。
- コンステレーション handoff のユーザー操作経路(トークン機構は実装済みだが UI/CLI からの到達経路は未確認)。
- PipeWire(Wayland)キャプチャの実機動作(配線済み、DMA-BUF は未着手、通しの実機確認なし — docs/PRODUCT_ASSESSMENT.md)。
- HW エンコード(nvenc/vaapi 等)の実機動作(ffmpeg feature、GPU 実機での確認が残作業)。
- `miru-transparency` / `miru-sandbox` / `miru-bench` のユーザー向け到達経路(クレートは存在するが利用入口は未確認)。
