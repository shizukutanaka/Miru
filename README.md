# Miru (見る)

> AI 時代の安全な PC 制御 fabric — P2P リモートデスクトップ + AI エージェント基盤

[![License: MIT](https://img.shields.io/badge/License-MIT-blue.svg)](LICENSE)

**Miru の本体はリモートデスクトップではなく、AI エージェントに実機を触らせるための「権限と証跡」の層です。** 画面転送はその最初の利用例にすぎません。モデルの側（Claude / GPT / Gemini の computer use）には権限の発行・失効・監査の仕組みが無く、リモートデスクトップ製品の側はアカウントとクラウドが課金の前提になっています。Miru は capability トークン（TTL ≤15分・失効可能・capability 単位の rate limit）と、改ざんを検知できる監査ログを、運営サーバーなし・MIT ライセンスで提供します。

## なぜ Miru か

リモートデスクトップは 20 年間ほぼ変わっていない。Miru は 4 軸で刷新する:

### 1. AI エージェント First Class
- Capability-scoped Ed25519 トークン (11 capability / TTL ≤15 分 / hard cap)
- ClipboardRead / FileRead / FileWrite / ShellExec は Dangerous 分類 (現行 MCP では確認 UI 未実装のため auto-deny)
- Per-capability rate limit + 24h daily cap (ShellExec: 1/分 30/日)
- 改ざん検知 audit log + redaction matrix (KeyType → SHA-256 + len)
- Parent process check (起動元を allowlist で検証)
- Panic rotation: revocation list で全トークンを即時無効化

### 2. Verifiable End-to-End
- CoSignedCommitment (Ed25519 双方署名) + ローカル Merkle log
- Sigstore Rekor 互換の透明性ログ
- 後から「このセッションは改ざんされていない」を第三者証明可能

### 3. Device Constellation
- 全デバイスを Ed25519 署名グラフで束ねる
- Capability 広告 + mDNS discovery (中央サーバー不要)

### 4. Temporal (Time Travel)
- セッションを deterministic 記録 → スクラブ / 倍速 / ジャンプ

## 状態

```
Workspace:        16/17 crates compile を実測 (2026-12-16、Linux x86_64 / rustc 1.88)
                  miru-client は gdk-3.0 不在のため未検証
                  CI は未有効化 — .github/workflows-proposed/ に提案として同梱
Tests:            306 passing / 0 failing / 2 ignored を実測
                  (2026-12-16、miru-client 除く、default features、unit + integration + doc)
Sandbox:          seccomp syscall=true  ✅  (2026-12-16 実機確認)
Signal register:  Register: XXXX-XXXX  ✅  (同日、ws://127.0.0.1:21115/ws で実機確認)
```

### クレート一覧

| Crate | 役割 | Tests |
|-------|------|-------|
| `miru-agent` | Capability token / audit / redact / revocation | 48 |
| `miru-common` | Protocol / Crypto (AEAD + replay) | 58 |
| `miru-auth` | Ed25519 / Argon2id / TOFU log | 29 |
| `miru-mcp` | MCP server (stdio) | 39 |
| `miru-host` | Host daemon + token CLI | 52 |
| `miru-transparency` | Merkle + Rekor | 18 |
| `miru-constellation` | Device graph | 11 |
| `miru-transport` | QUIC + WS relay + handshake | 16 |
| `miru-sandbox` | landlock + seccomp + macOS/Win scaffolding | 4 |
| `miru-audio` | Opus 1/2/5.1/7.1 | 5 |
| `miru-signal` | Rendezvous + relay server | 3 |
| `miru-codec` | VP9 (feature `vpx`) + JPEG fallback + HW stubs | 8 |
| `miru-capture` | DXGI / SCK / X11 SHM | 3 |
| `miru-input` | SendInput / CGEvent / uinput | 11 |
| `miru-discovery` | mDNS | 0 |
| `miru-client` | Tauri viewer | — |
| `miru-bench` | Criterion benchmarks | 0 |

Tests は 2026-12-16 に `cargo test --workspace --exclude miru-client --no-fail-fast` を実行した際の、default features の unit + integration test passed 数 (doc test は状態節の総数にのみ含む)。状態節の ignored 2件は `miru-host` loopback 1件と `miru-agent` doc test 1件。`cargo test -p miru-host --features agent --no-fail-fast` では 58 passing / 0 failing / 1 ignored を別途実測した。

## セキュリティ

すべて [`docs/CRYPTO.md`](docs/CRYPTO.md) + [`docs/THREAT_MODEL.md`](docs/THREAT_MODEL.md) で仕様化。

| 項目 | 内容 |
|------|------|
| Key exchange | X25519 ephemeral (PFS) |
| AEAD | ChaCha20-Poly1305 / per-direction subkey / 128-bit replay window |
| Identity | Ed25519 + `verify_strict` (ZIP-215) — CI gate で非 strict 禁止 |
| PIN | Argon2id m=64MiB t=3 p=4 — RustDesk CVE-2026-30785 対策 |
| TLS | Full validation 強制 — CVE-2026-30794 対策 |
| TOFU | Hash-chained pin log — `miru-auth::fingerprint_log` |
| Token | Ed25519 signed / TTL ≤15min / revocation / rate limit |
| Sandbox | Linux: landlock + seccomp / macOS: hardened runtime / Windows: AppContainer |

## クイックスタート

```bash
# Linux 依存
sudo apt install libx11-dev libxcb-shm0-dev libopus-dev libvpx-dev \
                 libasound2-dev libgtk-3-dev pkg-config

# ビルド (rustc ≥ 1.88 — rust-toolchain.toml が自動選択)
cargo build --workspace --release

# シグナルサーバー
cargo run -p miru-signal

# ホスト (別ターミナル)
MIRU_SIGNAL=ws://127.0.0.1:21115/ws cargo run -p miru-host

# ヘッドレス / CI: Xvfb 使用
Xvfb :99 -screen 0 1920x1080x24 &
DISPLAY=:99 MIRU_SIGNAL=ws://127.0.0.1:21115/ws cargo run -p miru-host
```

### Claude Desktop と統合

AI エージェント連携は ADR 0022 により `miru-host` では default off。`token` / `audit` サブコマンドを使う場合は、先に feature を有効にしてビルドする:

```bash
cargo build -p miru-host --release --features agent
```

次に capability トークンを発行する (host の identity で署名される):

```bash
# 安全なデフォルト (画面読取 + ポインタ + タイプ、shell/file-write なし)
miru-host token issue

# capability を指定 (TTL は hard cap により最大 15 分)
miru-host token issue --cap screen_read,pointer_click,key_type
```

出力されたトークンを `~/Library/Application Support/Claude/claude_desktop_config.json` に設定:

```json
{
  "mcpServers": {
    "miru": {
      "command": "/usr/local/bin/miru-mcp",
      "env": {
        "MIRU_AGENT_TOKEN": "miru-agent.<発行されたトークン>",
        "DISPLAY": ":0"
      }
    }
  }
}
```

`$DISPLAY` を設定すると **実際のスクリーンをキャプチャして Claude に送れる**。
破壊的 capability (shell_exec/file_write) は明示指定が必要だが、現行 MCP では確認 UI 未実装のため実行時に auto-deny される。

## 監査ログの検証

AI エージェントの全操作は改ざん検知可能な hash-chain で記録される。
オフラインで整合性を検証できる:

```bash
# hash-chain 整合性を検証 (改ざん/切り詰めを検出)
miru-host audit verify

# 全エントリを表示 (検証してから出力)
miru-host audit show
```

改ざんされたログは `✗ Audit chain BROKEN` で exit 1。tip (最新エントリ) は
Rekor anchoring で外部固定される (ADR 0010 周辺)。

## ドキュメント

| ファイル | 内容 |
|----------|------|
| [`docs/THREAT_MODEL.md`](docs/THREAT_MODEL.md) | STRIDE per component |
| [`docs/CRYPTO.md`](docs/CRYPTO.md) | 全暗号 invariant + handshake transcript |
| [`docs/INCIDENT_RESPONSE.md`](docs/INCIDENT_RESPONSE.md) | P0-P3 + 5 scenarios |
| [`SECURITY.md`](SECURITY.md) | 報告手順 + 72時間以内の acknowledgment + 90日以内の coordinated disclosure |
| [`docs/UNWRAP_TRIAGE.md`](docs/UNWRAP_TRIAGE.md) | production unwrap/expect の削減トリアージ |
| [`docs/adr/`](docs/adr/) | ADR 0001-0022 (22件、設計判断記録) |
| [`docs/PRODUCT_REVIEW.md`](docs/PRODUCT_REVIEW.md) | v0.1.0 長所短所レビュー + 改善ロードマップ |

## ライセンス

MIT — 商用利用・統合 OK。
