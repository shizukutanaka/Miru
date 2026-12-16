# REPORT — miru-input-surfaces

- Branch: `lane/miru-input-surfaces` (base: `ea5d0dd`)
- Implementation commit: `c606aab4d703bf742b4ddeee104b07668b41ef64`
  （本ファイルと LANE-CHECKPOINT.md を載せる後続コミットが先端になる。git のコミットハッシュは自身の内容に依存するため、先端コミット自身のフルハッシュを同一コミット内に自己参照することはできない。正確な先端は `git rev-parse HEAD` で確認のこと）

## 概要

本レーンでは、Miru main `ea5d0dd` 時点の残りのセッション入力面を実測で列挙し、`miru-host/src/input_handler.rs` に不足していた値域検証を追加した。あわせて `miru-sandbox/src/linux.rs` の landlock 適用まわりを読み取り点検した。landlock 側は指示通りコード変更していない。

実装した追加検証は次の4面。

- scroll delta `dx` / `dy` を finite であることに加えて `±100` notch に制限。
- legacy `key` (`keyCode`) を `0..=0xff` に制限。
- `modifiers` に Shift/Ctrl/Alt/Meta の 4 bit (`0x0f`) 以外が立つ入力を拒否。
- mouse/scroll 入力の `display` index を、host が layout を把握している場合は advertised display に存在する index のみに制限。

既存の正常な入力形式や wire protocol は変更していない。viewer が送信する通常の wheel notch、browser `keyCode`、modifier mask、存在する display index は従来通り受理される。

## 先行レーンで既に覆われていた面

main `ea5d0dd` に入っている先行レーン `57e19f5` / `0cae0e9` により、次の検証は既に存在した。

- mouse/scroll 座標 `x` / `y`: `0.0..=1.0`、NaN・±inf・範囲外は拒否。
- scroll delta: 非有限値は拒否。
- `Text`: 4096 chars 上限。
- key event の `code`: 64 bytes 上限。
- held key tracking: 256 entries 上限。
- viewer clipboard: 16 MiB 上限、`ClipboardFormat::Text` は invalid UTF-8 を拒否。
- `SelectDisplay`: advertised layout に存在しない index を拒否。
- `QosHint`: mode は `quality` / `balanced` / `smooth`、`min_quality <= 100`。

本レーンはこれらを重複実装せず、残っていた値域の穴だけを追加した。

## 入力項目 × 値域検証の対応表（実測）

### `InputEvent`（`miru-host/src/input_handler.rs`）

| 項目 | 値域・形状 | 検証状況 | 今回の対応 |
|---|---|---|---|
| `timestamp_ms` | `u64` | protocol 上の意味範囲はなく、 injection 判定には使われない。追加検証なし。 | なし |
| `MouseMove.x/y` | `0.0..=1.0`、NaN/±inf 不可 | 既存 | なし |
| `MouseMove.display` | advertised display index | layout 未把握時は従来通り pass-through。layout 把握後は未検証で `display_map` の primary fallback に落ちていた。 | layout 非空なら存在しない index を injection 前に拒否 |
| `MouseDown/MouseUp.button` | `Left/Right/Middle/X1/X2` | serde の closed enum で wire 上の未知値は deserialize できない。 | なし |
| `MouseDown/MouseUp.x/y` | `0.0..=1.0`、NaN/±inf 不可 | 既存 | なし |
| `MouseDown/MouseUp.display` | advertised display index | `MouseMove.display` と同じ gap | 同じく拒否 |
| `Scroll.x/y` | `0.0..=1.0`、NaN/±inf 不可 | 既存 | なし |
| `Scroll.display` | advertised display index | `MouseMove.display` と同じ gap | 同じく拒否 |
| `Scroll.dx/dy` | finite かつ `-100.0..=100.0` | finite 検査のみあり、有限でも `f32::MAX` 級は OS backend へ達し得た。 | ±100 の境界を追加。100 は MCP producer 側 clamp と一致 |
| `KeyDown/KeyUp.key` | legacy browser `keyCode` / Windows VK 相当として `0..=0xff` | `u32` の全値を受け、`code` が無い・未知の場合に OS 固有 key code 空間へ raw cast され得た。 | `0xff` を許し `0x100` 以上を拒否 |
| `KeyDown/KeyUp.modifiers` | bit0 Shift, bit1 Ctrl, bit2 Alt, bit3 Meta (`0x0f`) | 未割当 bit を含む `u8` を受けた。macOS では flags へ反映される。 | `!0x0f` の bit があれば拒否 |
| `KeyDown/KeyUp.code` | W3C UI Events physical key identifier、64 bytes まで | 長さ上限は既存。未知 identifier を whitelist 拒否しないのは意図的（将来の W3C 追加を阻害しない）。未知時は legacy key fallback の既存挙動。 | 境界内受理テストを追加 |
| `Text.text` | 4096 chars まで | 既存。Rust `String` なので UTF-8 形状は deserialize 時点で保証される。 | 境界内受理テストを追加 |
| held key tracking | 同時 256 entries まで | 既存。ただし従来テストは `key` に 256 以上を使っており、今回の key 上限と衝突した。 | テスト入力を valid key へ修正し、cardinality だけを試す形に維持 |

### session loop で受け付ける隣接 control 入力

これらは `input_handler` の外側だが、同じ viewer→host session の入口として実測した。

| メッセージ | 検証状況 |
|---|---|
| `ClipboardSync` | 16 MiB cap 済み。`Text` は invalid UTF-8 reject 済み。`Html` / `Image` は opaque bytes であり、size cap を超える format-specific validation は今回も入れていない。 |
| `SelectDisplay` | advertised layout に存在しない index を拒否済み。 |
| `RequestClipboard` | payload なし。host 側応答は 1 MiB truncation。 |
| `OpenUrl` | `http://` / `https://` のみ、2048 bytes cap。 |
| `QosHint` | mode enum 相当と `min_quality <= 100` は先行レーンで検証済み。`max_fps` は `u8` で 0=no cap。 |
| `FileTransfer` | concurrent 8 件、per-file size、session total bytes、declared size 超過、hash/path sanitization は先行レーンまでに整備済み。 |
| `Pong` | `u64 ts` を受け、saturating subtraction で RTT 推定に使う。wire 型以外の意味値域検証はないが、本レーンの対象は input handler の値域であり、ping 相関状態を持つ検証は別設計になるため今回は変更しなかった。 |
| `Close` | close reason は logging 時に 200 chars へ truncate。session を終了するだけで OS input へは到達しない。 |
| その他の `Msg` | session loop の `_ => {}` で無視され、input injection や file write へ到達しない。 |

## 実装内容

変更ファイルは `crates/miru-host/src/input_handler.rs` のみ。

1. `MAX_SCROLL_NOTCHES = 100.0` を追加し、finite check 通過後に `dx.abs()` / `dy.abs()` が 100 を超える scroll を拒否。
2. `MAX_LEGACY_KEY_CODE = 0xff` を追加し、legacy keyCode domain 外の `key` を拒否。
3. `VALID_MODIFIER_MASK = 0x0f` を追加し、未割当 modifier bit を拒否。
4. `validate_display_index` を追加し、host display layout が非空のとき mouse/scroll 系イベントの `display` が advertised index に存在しなければ拒否。layout が空の起動直後は、従来通り座標を推測 remap しない pass-through を維持した。
5. 不正入力は injection 前に `Err` で返し、session loop 側の既存方針（warn して接続は継続）に合わせた。

## 追加・修正した回帰テスト

- `input_display_index_boundary_is_enforced_before_injection`
  - 存在する最大 index 1 は受理、存在しない 2 は injection 前に拒否。
- `scroll_deltas_at_boundary_are_accepted`
  - `dx=100,dy=-100` と `dx=-100,dy=100` を受理。
- `scroll_deltas_outside_boundary_are_rejected_before_injection`
  - ±100 超過と `f32::MAX/MIN` を injection 前に拒否。
- `legacy_keycode_boundary_is_enforced_before_injection`
  - `key=0xff` は受理、`0x100` は拒否。
- `modifier_mask_boundary_is_enforced_before_injection`
  - `modifiers=0x0f` は受理、`0x10` は拒否。
- `text_and_key_code_at_length_boundaries_are_accepted`
  - Text 4096 chars と key code 64 bytes を受理。
- `held_key_tracking_has_a_cardinality_bound`
  - テストが key domain 外の値に依存しないよう修正。assertion や上限は弱めていない。

## landlock 適用まわりの読み取り点検（変更なし）

### 実測した適用箇所

- `miru-host/src/main.rs`: 起動初期化後に `Policy::host_daemon()` を適用。config dir を read-write、`/usr` `/lib` `/lib64` `/etc/ssl` `/etc/resolv.conf` を read-only にし、TCP bind 21115/21116/21117 を許可する。sandbox 失敗は non-fatal だが outcome をログに出す。
- `miru-mcp/src/main.rs`: audit log open 後に `Policy::agent_worker().add_rw(audit_dir)` を適用する。これも non-fatal。
- `miru-sandbox/src/linux.rs`: landlock の後に seccomp を適用する。seccomp は `allow_exec=false` で exec 系 syscall を拒否する。

この VM の kernel は `7.0.0-57-generic` で、直接 syscall probe では landlock ABI 8 が返った。使用している `landlock` crate 0.4.4 が知る ABI は V6 までだが、Miru のコードは `ABI::V4` に pin している。

### 所見 1（重要）: v3 fallback と `net_restricted` は BestEffort 互換処理により実効していない可能性が高い

`linux.rs` は「v4 (FS+net) が失敗したら v3 (FS-only) に fallback する」構造に見えるが、`landlock` crate の default compatibility は `CompatLevel::BestEffort` であり、未対応機能は silently ignored される。

そのため kernel ABI v1–v3 では、少なくとも crate 実装の読み取り上は次の経路になる。

1. `handle_access(net_access)` は network access 非対応でも compatibility error を返さず `Ok` 側へ進む。
2. `net_handled` は `true` のままなので、明示した fs-only fallback branch に入らない。
3. `requested_handled_net` には request が記録されるため、`NetPort` rule の consistency check は通る。
4. rule 個別の `try_compat` で非対応 network rule は silently dropped される。
5. ruleset は FS だけ enforced / network は未 enforcement の partial 状態になり得る。
6. それでも `net_handled=true` のまま `outcome.net_restricted = net_handled && outcome.fs_restricted` が評価されるため、network restriction が実際には無い kernel で `net=true` と報告され得る。

つまり、先行 commit `a422141` が直したつもりだった「v3 kernel で FS まで全滅する」経路は、crate の BestEffort 動作により元々その単純な形では発生しない可能性が高く、逆に fallback と `net_handled` フラグが kernel-version 差に対してほぼ機能していない。ここで実害が大きいのは FS 制御そのものより、operator 向けの `net_restricted` 報告が実態より強く出ることだと判断した。

是正には、network access だけ `HardRequirement` 相当で試してから fallback する、または enforcement status / compatibility state から net が実際に入ったかを判別する設計が必要になる。本レーンは landlock 変更禁止なので実装しなかった。

### 所見 2: kernel version のコメントが ABI 定義とずれている

`linux.rs` 冒頭は ABI v3 を kernel 6.1+、ABI v4 を kernel 6.4+ としている。`landlock` crate 0.4.4 の ABI 定義では v3 は Linux 6.2、v4 は Linux 6.7 とされている。運用判断に使うコメントなので、将来修正時に実 kernel/API 定義へ揃える必要がある。

### 所見 3: `ABI::V4` pin により V5/V6 の制御面は対象外

`ABI::V4` では network TCP bind/connect と v3 までの FS rights が対象になるが、crate 0.4.4 が知る v5 `AccessFs::IoctlDev` と v6 `Scope`（abstract UNIX socket / signal scoping）は扱わない。現行 kernel は ABI 8 を返したが、crate が知るのは v6 まで、さらに Miru が pin しているのは v4 なので、新しい kernel であってもこれらは有効化されない。

これは直ちに欠陥とは断定しない。landlock crate 自体が ABI pin を慎重に test して進める設計であり、network rule を必要とする最低条件として v4 を選んだ意図はある。ただし「v4 pin である」ことは security posture の一部なので、将来の sandbox lane で対象にするとよい。

### 所見 4: `Policy.allow_udp` は Linux 実装から参照されていない

`Policy` には `allow_udp` があるが、`linux.rs` で参照しているのは `allow_tcp_connect` と `allow_exec` だけで、`allow_udp` は landlock/seccomp いずれにも効いていない。現行の2つの constructor は両方 `allow_udp=true` なので今日の挙動差はないが、false にしても UDP を止められない設定面が残っている。

Landlock ABI v4 は TCP rule しか持たないため、UDP を本当に制限するには seccomp/network namespace 等の別層が必要である。少なくとも API 上の期待と実効性を揃える必要がある。前レーンの `max_session_bytes` と同型の「security config field はあるが配線がない/弱い」再発候補として記録する。

### 所見 5: outbound TCP は allow list が固定ポート

`allow_tcp_connect=true` の場合、Landlock rule は 80/443/21115/21116/21117/3478/5349 にだけ `ConnectTcp` を許可する。`MIRU_SIGNAL` は任意 URL/port を取り得るため、非標準ポートの self-hosted signal/relay では、sandbox 有効時に接続だけ落ちる運用があり得る。Policy には outbound connect port list がなく、この制限は caller から調整できない。

### 所見 6: read-write root には Execute も含まれる

read-write root の rule は `AccessFs::from_all(abi)` であり、`Execute` を含む。`allow_exec=false` の場合は直後の seccomp が exec 系 syscall を拒否するため、通常は実効的に実行できない。ただし seccomp 適用が失敗した arch/環境では、read-write root 内ファイルの execute を landlock 側では止めない。defense-in-depth としては read-write permission から Execute を外す案があるが、bitflag の正確な構成と既存アプリ互換の検証が必要なため本レーンでは変更しなかった。

## 検証結果

### 実走したもの

最終実装コミット `c606aab4d703bf742b4ddeee104b07668b41ef64` のソースに対して実行した。

- `CARGO_BUILD_JOBS=2 TMPDIR=$PWD/target/tmp cargo test -p miru-host`
  - unit: 52 passed / 0 failed / 0 ignored
  - `tests/loopback.rs`: 0 passed / 0 failed / 1 ignored
  - `tests/token_issue.rs`: 0 tests
- `CARGO_BUILD_JOBS=2 TMPDIR=$PWD/target/tmp cargo test -p miru-sandbox`
  - unit: 4 passed / 0 failed / 0 ignored
  - doc tests: 0 tests
- `git diff --check`: pass
- landlock ABI probe: この VM の kernel `7.0.0-57-generic` で direct syscall return `8`

### 未検証のもの

- `cargo clippy --all-targets -- -D warnings` は未実行。
- repo-wide `cargo fmt` は未実行。既存の unrelated formatting churn を避け、差分は最小化した。変更行は compile/test で検証した。
- ignored になっている `tests/loopback.rs` の E2E は未実行。
- 実 multi-monitor 環境での display 切替 race（layout 更新直前の valid だった入力が unknown になる時間窓）は未検証。
- landlock の runtime enforcement は、`apply()` を呼ぶと test process 自体が confinement されるため crate test では検証されていない。今回の所見は source/crate implementation の読み取りと kernel ABI probe に基づく。
- ABI v1/v2/v3 kernel 実機での `RulesetStatus::PartiallyEnforced` / `Outcome.net_restricted` の値は未実測。VM kernel は ABI 8 のため、この環境では v1–v3 経路を再現できない。

## ループへの還元

### (1) 分類

主たる入力側の欠陥は **P-13（壊れた1行・1値での全滅と無言の化け）** の (b)「範囲外の1値が黙って別の正常な値に化けて受理される」に分類する。finite だが巨大な scroll delta、legacy keyCode 空間外の `u32`、未割当 modifier bit、unknown display index が、拒否されず下流の OS injection または primary fallback へ進み得た。

landlock 側の `net_restricted` 報告は P-13 の (c)「失敗時に守りが開く側（fail-open）に倒れる」に近い。互換性 fallback 自体は意図的な fail-open だが、outcome が fallback を区別できないと、運用者は開いた守りを閉じていると誤認する。

### (2) 再発点検

- input path では `clamp` / fallback / lossy conversion を検証代替にしていないかを確認する。座標の `display_map` clamp は第二防衛線として残っているが、第一線は validate-then-inject に揃った。
- security config には「field があるのに caller/callee のどこからも参照されない」型が再発している。`max_session_bytes` は前レーンで配線し、今回は landlock の `allow_udp` が未配線として残った。次回以降、`rg "allow_" crates/miru-sandbox` のように config field から use site を逆向きに辿る点検を定型化するとよい。
- compat wrapper は「builder が Err を返すか」だけでなく、default compatibility が silently ignore するかを crate source まで確認する必要がある。関数名や自前コメントだけでは fallback の実効性を判断できない。

### (3) 次の種

1. landlock の compatibility 方針を明示し、`net_restricted` を actual enforcement に一致させる lane。ABI v3/v4/v5/unsupported を再現できる kernel matrix またはテスト用分離 process が必要。
2. `Policy.allow_udp` を実効化するか、API/docs から UDP 制御の期待を外す lane。必要なら seccomp/network namespace 単位の設計から行う。
3. sandbox の outbound TCP connect port を policy 化し、self-hosted non-standard port での regression test を作る lane。
4. multi-monitor display layout の race を実機または integration harness で確認し、unknown display reject が正常入力を落とさないかを確認する lane。

## 選ばなかった案と理由

### scroll delta を producer 側だけで clamp する案

選ばなかった。MCP producer は既に ±100 clamp しているが、host は任意 viewer を信頼できない。producer clamp は入力側の最終防御にならないため、host validate に揃えた。

### unknown display を `display_map` の primary fallback に任せる案

選ばなかった。layout があるのに unknown index を primary へ移すと、viewer が見ている画面と違う場所へ pointer input が出る。`SelectDisplay` は既に unknown index reject なので、input event 側も同じ semantic domain に揃えた。ただし layout 未取得時は従来通り pass-through にし、起動直後の正常入力を落とさない形にした。

### legacy `key` の値域を keymap 内の known VK だけに絞る案

選ばなかった。`key` は deprecated fallback であり、主要経路は W3C `code` だが、古い viewer との互換のために残っている。0–255 の legacy/VK domain 外は明確に不正だが、domain 内の unknown value まで拒否すると古い viewer の正常キーを壊す危険がある。

### modifier mask を backend が無視している現状に合わせて検証しない案

選ばなかった。Linux/Windows backend は現状ほぼ無視するが、macOS backend は flags へ反映する。未割当 bit を黙って通すと backend 間で意味がずれる。protocol 側で mask を固定する方が小さい。

### `code` を既知 W3C identifier whitelist に限定する案

選ばなかった。`code` は拡張可能な文字列 identifier で、既存の 64 bytes cap は将来の W3C 追加を意識したものだった。unknown code は既に keymap fallback によって明示的に扱われており、whitelist化は互換性リスクの方が大きい。

### landlock の修正までこのレーンで行う案

選ばなかった。レーン指示で landlock 側は読み取り点検と報告のみと明示されていた。特に compatibility 方針は security posture を変えるため、テスト matrix を用意した別 lane に分ける。
