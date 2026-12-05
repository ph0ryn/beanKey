# 検証

この文書は、beanKey の成果物が仕様を満たしていることをどのように判定するかを定めます。検証コマンドの実行手順は [development.md](development.md) を参照してください。

## 検証方針

- テストは責務を所有する crate またはディレクトリに置きます。複数の境界を跨ぐテストに限り、リポジトリルートの `tests/` に置きます。
- 辞書・モデル・n-gram のテストは製品と同じ固定資産を使います。ファイルや依存の存在確認だけでなく、実際の読み込み・変換・推論・通信の境界で動作を検証します。
- 各機能は Linux（Fcitx5）と macOS の両方で、入力、候補生成、選択、確定、必要な永続化、異常時の状態復旧を外部から観測できる最小シナリオで検証します。
- 原作の候補列・内部 trace・prompt・token・logit との厳密一致を確かめる適合検証は、通常の機能検証とは分離して扱います。

## 自動検証と合格基準

| 対象 | 主なテスト・チェック | 合格基準 |
| --- | --- | --- |
| 変換コア（`crates/converter`） | 辞書バイナリ・検索・通常変換・文節・入力テーブル・学習・日本語/外国語予測・Zenzai 制約/予測・n-gram・絵文字・ユーザー辞書・タイポグラフィ・特殊候補の各テスト | 固定辞書と固定資産上で、期待する候補生成・状態遷移・学習永続化・入力訂正・制約維持がすべて通ること。 |
| 推論境界（`crates/llama`） | `model_assets`, `cache_assets` | 固定 GGUF モデルの読み込み、tokenize、decode、KV キャッシュ再利用が正常に動作すること。 |
| デーモン（`crates/daemon`） | `config`, `engine_assets`, `server_assets`, `zenz_model_assets` | 空 TOML の既定値適用、未知キー・不正値・非標準推論プロファイルの拒否、UID 検証とプロトコルエラー処理、固定モデルと固定 n-gram を用いたキー単位の変換・予測・入力訂正再生が通ること。 |
| 共有 IPC（`ipc`） | `beankey-client` | Unix domain socket 上の length-delimited Protobuf 送受信、応答 ID 検証、切断・タイムアウト時のエラー処理が通ること。 |
| Fcitx5 フロントエンド（`fcitx5`） | `beankey-key-event`, `beankey-engine`, `beankey-startup` | キー正規化（修飾キー含む）、セッション管理、候補・訂正一覧表示、共有接続喪失時のセッション無効化、デーモン自動起動が通ること。 |
| macOS フロントエンド（`macos`） | `beankey-macos-icon`, `beankey-macos-input`, `beankey-macos-config`, `beankey-macos-install`, `beankey-macos-menu` | キー正規化、設定パス解決、インストーラの既存設定保護と署名・配置、メニュー操作、バンドル資産構成が通ること。 |
| macOS セッション（`macos`） | `beankey-macos-session-headless`（WindowServer 不要） | モックした `IMKTextInput` を介して、marked text、候補選択、確定、通信失敗時の復旧、実デーモン接続が通ること。 |
| macOS AppKit 結合（`macos`） | `beankey-macos-session`（デスクトップセッション限定） | WindowServer が利用可能な環境で、marked text、候補選択、確定、通信失敗時の復旧、実デーモン接続が通ること。 |
| Nix パッケージとモジュール（`nix/checks.nix`） | `daemon-bundled-llama`, `runtime-assets`, `macos-config-separation`, `nixos-module`, `home-module`、固定モデル・n-gram が fixed-output derivation であることのアサーション | 外部 llama/ggml 動的ライブラリや外部パッケージへ依存していないこと、Linux デーモンの資産 symlink と macOS バンドルの資産実体化、macOS バンドルへ利用者設定が埋め込まれずランタイム資産が同梱されていること、NixOS / Home Manager の TOML 生成とモジュール構成が仕様どおりであること。 |

## 対応環境と検証範囲

- **CI（`nix flake check`）**: `x86_64-linux`、`aarch64-linux`、`aarch64-darwin` の 3 プラットフォームで、ビルド・Rust テスト・C++/Objective-C++ テスト・Nix チェックを実行します。
- **実環境での動作確認済み構成**: `x86_64-linux`（NixOS、Fcitx5、X11）。
- **受入検証・未確認の範囲**:
  - `aarch64-darwin`（Apple Silicon macOS）では、Nix パッケージビルド、自動テスト、AppKit 結合テスト、実デーモン接続を確認しています。通常アプリでの対話的な入力操作は継続的な受入検証の対象です。
  - Wayland、`aarch64-linux`、Intel Mac、NixOS 以外の Linux ディストリビューションでの実環境動作は未確認です。
  - 固定原作との候補列・内部 trace・prompt・token・logit の厳密な適合検証は未実施です。
