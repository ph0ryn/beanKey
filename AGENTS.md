# AGENTS.md

このファイルは、コードを読む・変更する前に知っておくべき目的、参照基準、責務境界、制約を記す。作業時にコードや各文書で確認する処理手順、公開名の一覧、revision・hash の具体値は転記しない。

## プロジェクトの範囲

- beanKey は、NixOS と macOS で動作するかな漢字変換器である。
- Fcitx5 と macOS は対等なフロントエンドとし、公式 azooKey Desktop と操作・使用感をほぼ互換にする。OS による軽微な差は許容するが、一時的な制約は記録して将来の互換対象に含める。片方を従属させず、共通の操作感のために両方を変更できる。
- 固定した原作で確認できるかな漢字変換機能を 1 機能ずつ実装し、最終的にはすべてを対象にする。MVP や v1 などの別成果範囲は設けない。
- 変換本体と daemon は Rust、Fcitx5 addon は薄い C++20 の層、macOS は InputMethodKit と Objective-C++ で実装する。製品コードを Swift に依存させない。
- Linux の候補表示は Fcitx5 標準 UI に委ねる。macOS は候補・注釈・予測だけの非アクティブパネルを同梱 Fcitx5 テーマに合わせ、入力先からフォーカスを奪わない。独自設定 GUI は含めない。

## 参照基準

| 参照元 | 基準にするもの |
| --- | --- |
| AzooKeyKanaKanjiConverter | かな漢字変換と Zenzai |
| azooKey Desktop | 日本語入力の操作、状態遷移、表示 |
| fcitx5-mozc | Fcitx5 API との連携、daemon 起動 |

- いずれも固定版を基準とする。具体的な固定 revision は [development.md](docs/development.md) で確認する。
- 変換ライブラリの候補アクションを Desktop の操作仕様と混同しない。日本語入力の操作・表示は Desktop を基準にし、Mozc 固有 protocol は流用しない。
- Mozc の source、library、daemon、package へ依存しない。生成済み絵文字辞書に含まれる Mozc 由来データは、資産の attribution として扱う。
- 他の AzooKeyKanaKanjiConverter の Linux 向け移植は、設計や実装の参考にしない。
- 原作調査で確認できていない仕様は推測で決めず、未決事項として残す。

## 責務と依存境界

| 所有者 | 責務と制約 |
| --- | --- |
| [converter](crates/converter/) | OS 非依存の変換ロジック、辞書、候補生成、学習、入力訂正、Zenzai の prompt と再探索。daemon、フロントエンド、IPC、llama.cpp C API へ依存しない。 |
| [llama](crates/llama/) | llama.cpp の FFI 境界とモデル操作。固有の型・ポインタを外へ露出せず、daemon・フロントエンド・IPC へ依存しない。変換アルゴリズムを持たない。 |
| [cli](crates/cli/) | 利用者操作による固定モデルの取得、SHA-256 検証、ZIP 展開、原子的配置、取得状態の表示、稼働中 daemon への反映。converter、llama、IPC の変換状態へ依存しない。 |
| [daemon](crates/daemon/) | IPC セッション、入力状態遷移、利用者設定、converter と llama の接続・進行。辞書探索や候補順位付けは converter に委ねる。 |
| [fcitx5](fcitx5/)・[macos](macos/) | OS の入力 API、キーの意味的操作への正規化、UI、daemon 起動。変換・推論を実装せず、Rust crate へ直接 link しない。 |
| [ipc](ipc/) | 通信仕様と両フロントエンドの共有 C++ transport。OS の UI や変換状態遷移を持たない。 |
| [nix](nix/) | package、固定資産の同梱、NixOS・Home Manager 統合。アプリケーションロジック、プロジェクト文書、テストデータを置かない。 |

- 上記と逆向きの依存が必要になった場合は、責務の置き場所を先に見直す。
- フロントエンドと daemon は Unix domain socket 上の Protobuf で通信する。[beankey.proto](ipc/beankey.proto) を通信仕様の唯一の正本とし、内部実装の都合だけで拡張しない。OS 固有の key symbol ではなく、意味的操作をやり取りする。

### 起動・障害・安全性

- daemon はフロントエンドが必要時に直接起動する。systemd service、socket activation、LaunchAgent は利用しない。
- Linux では daemon と Fcitx5 addon を別 package とし、addon から固定した daemon 実行ファイルパスを参照する。macOS では app bundle に同梱した daemon を起動する。どちらも runtime の `PATH` 検索には依存しない。
- フロントエンドはパッケージまたは app bundle に同梱した固定パスの `beankey` CLI を直接起動してモデルを取得させ、daemon へは `--models-directory` で固定の保存先を渡す。どちらも runtime の `PATH` 検索には依存しない。
- 準備中や通信失敗時は未処理のキーを入力先へ返す。通信失敗時はセッションと UI を reset し、フロントエンド内でキーを buffer・再送しない。Fcitx5 では、daemon 応答が consumed とした場合だけキーを処理済みにする。
- daemon はユーザー単位で待ち受け、接続 peer の UID を検証する。process lock を生存中保持し、lock 取得後にだけ同一 UID の stale socket を除去する。
- メッセージのサイズ上限、protocol version、payload を検証し、不正な要求は接続単位の明示的な protocol error として扱う。
- 同一セッションの要求順序とセッション間の独立性を保ち、共有 llama.cpp context への推論は直列化する。
- macOS installer は入力ソースの有効化・選択を変更しない。

## 依存と配布の方針

- llama.cpp の取得・静的ビルドは、version を完全固定した Cargo 依存の `llama-cpp-sys-2` に任せる。OS や Nix・通常の Cargo build で別 source を選ばず、feature 方針も揃える。原作と同じ llama.cpp revision であることは要求しない。
- llama.cpp の system library、外部 backend directory、独自 C shim、source の vendor・再包装・独自 derivation は追加しない。CPU backend を維持し、macOS では Metal を有効にする。host 固有 ISA の暗黙有効化や OpenMP、不要な GPU toolkit への依存を避ける。
- 英語・ギリシャ語補完は `spellbook` と固定した Hunspell 形式辞書を使い、Hunspell 本体へ依存しない。対話的な補完の遅延を抑えるため、n-gram 候補生成は無効にする。
- Zenzai の対応モデルは `zenz-v3.2-small-gguf` の Q5_K_M のみとし、入力訂正の既定モデルには固定した n-gram（`input_n5_lm_v1`）を用いる。これらは package に同梱せず、`beankey setup` による利用者操作時だけ固定の配布元から取得して OS 標準のユーザーデータディレクトリへ配置する。モデルの差し替え・任意パス指定の設定や、daemon・フロントエンドが自動でダウンロードする仕組みは追加しない。
- 辞書・絵文字辞書・tokenizer・Hunspell 形式辞書は固定資産として package に同梱し、モデルと n-gram は固定の配布元・revision・hash から取得する。生成済み辞書を直接 package し、辞書生成器や別形式への変換は含めない。更新時は互換性と license を確認する。
- 直接配布する資産の取得元、固定 revision・hash、license、attribution、変更有無は [THIRD_PARTY_NOTICES.txt](THIRD_PARTY_NOTICES.txt) で管理し、必要な license 本文・notice を package へ添付する。同ファイルは静的 link した `llama-cpp-sys-2`・同梱 llama.cpp・`rsmarisa` など Cargo 経由で組み込む依存の license 本文・notice の配布先も兼ねる。Cargo 依存の一覧や資産の由来は重複登録しないが、静的 link した依存の license 本文・notice は省略しない。

## 設定と OS 統合

- 変換・学習設定は両 OS で同じ TOML schema を使い、既定値と検証は daemon に集約する。設定用環境変数や OS 別 schema を追加しない。
- NixOS・Home Manager は導入 option と TOML 生成を共有する。Nix は daemon と同じキー・構造で明示された項目だけを書き出し、schema、名前変換、既定値、検証を重複定義しない。導入 option は変換設定と分離する。
- package に同梱する固定資産と取得したモデルの path、および socket 名を TOML の設定項目にしない。
- 利用者設定をフロントエンドの package へ埋め込まない。設定のリンク切れやアクセスエラーを、別設定への切り替えで隠さない。

## 実装と検証

- 新しい crate は、独立した責務と依存境界が必要になってから追加する。共通化だけを目的とした `common`、`shared`、`utils` crate や、実装が存在しない将来用ファイルは作らない。
- Protobuf・FFI の生成物、ビルド成果物、モデルファイルは Git にコミットしない。
- テストは責務を所有する crate・ディレクトリに置く。ルートの `tests/` は複数の境界を跨ぐテストに限る。
- 辞書・tokenizer のテストは同梱の固定資産、モデル・n-gram のテストは `beankey setup` で取得した固定資産を製品と同じ配置で使う。ファイルや依存の存在だけを確認する先行テストではなく、実際の利用境界で検証する。モデル未取得でも通るオフライン検証と、取得済みモデルを使う検証を分ける。
- 検証の観点と合格基準は [verification.md](docs/verification.md)、開発環境とビルド・テスト手順は [development.md](docs/development.md) を参照する。

## 文書の責任

| 文書 | 責務（正本） |
| --- | --- |
| [README.md](README.md) | 概要、導入、機能、設定例、ドキュメント入口、開発コマンド、ライセンス |
| [usage.md](docs/usage.md) | 利用者向けの操作方法、キー操作一覧、状態ごとの動作 |
| [configuration.md](docs/configuration.md) | 利用者向けの設定配置、Nix 導入 option、TOML 設定項目と既定値 |
| [spec.md](docs/spec.md) | 対象範囲、設定・通信・障害時の外部契約 |
| [architecture.md](docs/architecture.md) | コンポーネント、依存境界、プロセス・IPC 構造、OS 統合、配布資産構造 |
| [verification.md](docs/verification.md) | 検証方針、自動テスト・チェックの合格基準、検証済み・未確認範囲 |
| [development.md](docs/development.md) | 開発環境、ビルド・テスト実行手順、参照実装の固定 revision、資産管理元 |

- 利用方法・仕様・確定した設計・検証手順は対応する文書で管理し、このファイルへ転記しない。このファイルは、開発の前提・制約・参照先が変わる場合に更新する。
