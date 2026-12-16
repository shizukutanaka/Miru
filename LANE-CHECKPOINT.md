状態: 完了

済んだこと: ブランチ lane/miru-input-surfaces と起点 ea5d0dd を確認。InputEvent の全項目と session loop の隣接 control 入力を列挙し、不足していた scroll delta ±100、legacy key 0..=0xff、modifier mask 0x0f、layout 把握時の input display index 実在検査を miru-host input_handler に実装した。境界回帰テストを追加し、held-key cardinality テストを key domain と独立させた。miru-sandbox linux.rs の landlock 適用まわりは読み取り点検のみで、BestEffort compatibility と net_restricted 報告のずれ、allow_udp 未配線、ABI/version 差などを REPORT.md に整理した。
いまやっていること: なし。REPORT.md を作成済み。実装コミット c606aab4d703bf742b4ddeee104b07668b41ef64 済み。レポート/チェックポイントをコミットして lane/miru-input-surfaces を push するだけ。
次にやること: なし。
詰まっている点: なし。/tmp(tmpfs 512MiB)不足は TMPDIR=target/tmp で回避した。landlock の ABI v1-v3 実機経路はこの VM(kernel 7.0, ABI 8)では再現できないため、レポートでは未実測と明記した。
