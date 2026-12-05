# アーキテクチャ

この文書は、beanKey を構成するコンポーネント、依存境界、プロセス・IPC 構造、OS 統合、配布資産の設計を説明します。外部から観測可能な仕様と契約は [spec.md](spec.md)、設定項目の一覧は [configuration.md](configuration.md) を参照してください。

## 全体構成

```mermaid
flowchart LR
    app["Linux アプリケーション"] --> fcitx["Fcitx5"]
    fcitx --> addon["C++ アドオン"]
    macApp["macOS アプリケーション"] --> imk["InputMethodKit / Objective-C++"]
    addon --> transport["共有 C++ IPC transport"]
    imk --> transport
    transport -->|"Unix socket / Protobuf"| daemon["Rust デーモン"]
    daemon --> converter["変換コア"]
    daemon --> llama["llama.cpp 境界"]
    converter --> dictionary["辞書・絵文字・tokenizer"]
    llama --> models["利用者領域の固定モデル"]
    addon --> cli["beankey CLI"]
    imk --> cli
    upstream["固定モデルの配布元"] -->|"beankey setup"| cli
    cli -->|"SHA-256 検証・原子的配置"| models
    nix["NixOS module"] --> addon
    nix --> daemon
    home["Home Manager module"] -->|"macOS"| imk
    home -->|"Linux"| addon
    home --> daemon
```

Fcitx5 プロセスへロードするのは薄い C++20 アドオンだけです。macOS では InputMethodKit の Input Method が別プロセスで動作します。どちらも辞書変換、学習、Zenzai 推論、n-gram 入力訂正は共通の Rust デーモンで実行し、変換や推論の障害をフロントエンドから分離します。

## コンポーネントと依存境界

| 場所 | 責務 |
| --- | --- |
| `crates/converter` | 入力状態、辞書読み込み、ラティス探索、候補生成、学習、英語・ギリシャ語補完、n-gram 入力訂正、Zenzai 用 prompt と prefix 制約付き再探索 |
| `crates/llama` | `llama-cpp-sys-2` の FFI 境界、モデル読み込み、tokenize、decode、logit 取得 |
| `crates/cli` | 利用者操作による固定モデルの取得、SHA-256 検証、ZIP 展開、原子的配置、取得状態の表示、稼働中デーモンへの反映 |
| `crates/daemon` | TOML 設定の既定値と検証、Unix socket サーバー、Protobuf 処理、入力セッション管理、converter と llama の接続・進行 |
| `fcitx5` | Fcitx5 key event の意味的操作への正規化、プリエディット、候補 UI、確定、デーモン起動 |
| `macos` | InputMethodKit、キー正規化、UTF-16 変換、marked text、非アクティブ候補パネル、確定、デーモン起動 |
| `ipc` | 通信仕様の正本（[beankey.proto](../ipc/beankey.proto)）と、両フロントエンドで共有する C++ Unix socket transport |
| `nix` | パッケージ定義、固定資産の同梱、NixOS / Home Manager module、共有の導入 option と TOML 生成、flake checks |

各コンポーネントの依存境界は次のとおりです。

- `crates/converter` は OS 非依存の変換ロジックを所有し、daemon、フロントエンド、IPC、llama.cpp C API、NixOS 設定に依存しません。
- `crates/llama` は llama.cpp 固有の型、ポインタ、`unsafe` 処理を内部に閉じ込め、変換アルゴリズムと IPC を持ちません。
- `crates/cli` は固定モデルの取得・検証・配置と取得状態の表示だけを所有し、`converter`、`llama`、IPC の変換状態へ依存しません。
- `crates/daemon` は converter と llama を組み合わせるアプリケーション境界であり、辞書探索や候補順位付けを独自に実装しません。
- `fcitx5` と `macos` は Rust crate へ直接リンクせず、候補の生成や並べ替えを行いません。共有 C++ transport はキー操作、入力状態、候補 UI を知りません。

## 入力処理と Zenzai

1. フロントエンドが OS のキーイベントを入力・削除・移動・変換・確定などの意味的操作へ正規化します。
2. フロントエンドが入力コンテキストに対応する session ID とともに要求をデーモンへ送ります。
3. デーモンがセッション状態を更新し、`converter` へ変換を要求します。
4. Zenzai 評価が必要な場合、デーモンが `converter` と `llama` の反復を進行します。
   - `converter` が辞書ラティスから draft 候補を生成し、周辺文脈を含めた prompt を構築します。
   - `llama` が候補 token を評価し、モデルが別の token を選んだ場合はその位置までの UTF-8 prefix を返します。
   - `converter` が prefix を制約として辞書ラティスを再探索し、候補通過・全文確定・推論回数上限のいずれかまで繰り返します。
5. デーモンがプリエディット、候補、予測、確定文字列、処理済みフラグを返します。
6. フロントエンドが応答を Fcitx5 標準 UI / commit API、または InputMethodKit の marked text / `insertText` / 非アクティブ候補パネルへ反映します。

異なるセッションの辞書処理は独立していますが、共有する llama.cpp context への推論は直列化します。

## IPC とプロセスモデル

- 通信経路は明示した runtime root 配下の `beankey/daemon.sock` です。Linux の runtime root は `$XDG_RUNTIME_DIR`、macOS は `~/Library/Caches/beanKey/runtime` です。
- wire format は varint length-delimited Protobuf で、1 メッセージの上限は 1 MiB です。各 `Envelope` は `protocol_version`、`request_id`、`session_id`、および `payload` を持ち、OS 固有のキーシンボルではなく意味的操作を送ります。
- runtime directory は mode `0700`、socket は mode `0600` です。デーモンは Linux では `SO_PEERCRED`、macOS では `getpeereid` で peer UID を検証します。
- デーモンは生存中プロセスロックを保持し、ロック取得後にのみ同一 UID の stale socket を除去します。
- フロントエンドがソケットへ接続できない場合、デーモンを直接起動して再接続します。systemd service、socket activation、LaunchAgent は使いません。最後のクライアントが切断しセッションがなくなると、デーモンも終了します。
- フロントエンドからの同期要求には 5 秒のタイムアウトを設けています。
- macOS では接続とデーモン起動の準備をバックグラウンドで行い、接続世代が変わった後は旧セッションを使いません。準備後の要求と UI 更新はメインスレッドで直列処理します。

## macOS の入力境界

- InputMethodKit がクライアントごとに生成するコントローラとデーモンのセッションを 1 対 1 に対応させます。
- 候補パネルはフォーカスを奪わない非アクティブパネルとして表示し、キャレット座標と画面端に合わせて配置します。
- wire 上の Unicode scalar offset と Cocoa の UTF-16 offset は `macos` 内で変換します。
- 周辺文脈は選択位置の前後だけを取得し、編集中の marked text を除外します。クライアントが範囲を提供しない場合は未取得であることをデーモンへ伝えます。

## 設定と OS 統合

### 設定の所有権と生成

- 設定の既定値と検証は [crates/daemon/src/config.rs](../crates/daemon/src/config.rs) が所有します。
- NixOS と Home Manager は共通の [nix/settings.nix](../nix/settings.nix) で `programs.beanKey.settings` をそのまま TOML へ書き出します。未指定の項目は出力せず、導入用 option（`enable`, `useBeanKeyTheme`）は TOML に含めません。生成した TOML はビルド時に `beankey-daemon --check-config` で検証するため、スキーマに合わない設定は `switch` の時点で失敗します。
- 同梱する固定資産（辞書・絵文字辞書・tokenizer・Hunspell 形式辞書）はデーモン実行ファイルの正規化パスから `../share/beankey` を解決して読み込みます。Zenzai モデルと入力訂正 n-gram は利用者領域の固定パスから読み込みます。runtime root、学習ディレクトリ、モデルディレクトリはフロントエンドが起動引数（`beankey-daemon --config PATH --runtime-root PATH --learning-directory PATH --models-directory PATH`）でデーモンへ渡します。

### Linux 統合

- Fcitx5 アドオンとデーモンは別パッケージとしてビルドされ、アドオンへ固定されたデーモン実行ファイルパスから直接起動します。
- アドオンはデーモンパッケージの `bin/beankey` という固定パスから CLI を起動してモデルを取得させ、デーモンへは `${XDG_DATA_HOME:-~/.local/share}/beankey/models` を `--models-directory` で渡します。取得はトレイメニュー（`StatusArea`）の「Setup Zenzai model」「Setup typo correction model」から利用者が選んだときだけ実行します。
- アドオンは利用者の nixpkgs でビルドし、利用者の Fcitx5 本体と同じ C++20 ABI を使います。デーモンは flake 固定の nixpkgs でビルドした Cachix 配布物を使うため、`nixpkgs.follows` は必須ではありません。
- NixOS module は `/etc/beankey/config.toml`、Linux 用 Home Manager module は `xdg.configHome` 配下の `beankey/config.toml` へ設定を配置します。Fcitx5 の導入とテーマ設定は [nix/fcitx5.nix](../nix/fcitx5.nix) を共有します。
- アドオンは `$XDG_CONFIG_HOME/beankey/config.toml`（未指定・空・相対パスの場合は `$HOME/.config/beankey/config.toml`）を優先し、未配置の場合だけ `/etc/beankey/config.toml` を使用します。利用者設定をアドオンパッケージへ埋め込みません。
- 学習データなどの可変状態は XDG state directory に置き、Nix store 上の不変資産と分離します。

### macOS 統合

- macOS の app bundle（`beanKey.app`）は `Contents/Resources/beankey/` 配下に `bin/beankey-daemon`、`bin/beankey`、`share/beankey/` の同梱固定資産を配置します。Zenzai モデルと入力訂正 n-gram は同梱せず、利用者設定もバンドルに含めません。
- macOS のフロントエンドは app bundle 内の `Contents/Resources/beankey/bin/beankey` から CLI を起動してモデルを取得させ、デーモンへは `~/Library/Application Support/beanKey/models` を `--models-directory` で渡します。取得は入力メニューの「Zenzai モデルをセットアップ…」「入力訂正モデルをセットアップ…」から利用者が選んだときだけ実行します。
- Home Manager module は [macOS の設定パス](configuration.md#最小設定と配置) に生成 TOML を配置し、activation で `beankey-install` を実行します。パッケージや設定の変更時には起動中の旧 `beanKey` / `beankey-daemon` プロセスを停止します。
- 単体インストーラ（`beankey-install`）は `~/Library/Input Methods/beanKey.app` へ実体をコピーしてアドホック署名し、公開 TIS API で入力ソースとして登録します。設定ファイルもリンクもない場合だけコメントのみの空設定ファイルを生成します。
- 非 Nix のリリースは macOS 標準の Installer パッケージ（`.pkg`）として配布します。インストール先は現在のユーザーの `~/Library/Input Methods/beanKey.app` です。ビルド時にアプリをアドホック署名し、ログイン時に macOS が入力ソースを認識します。
- Nix ビルドの単体インストールでは、外部動的ライブラリの GC 削除を防ぐため `~/Library/Application Support/beanKey/package` に間接 GC root を作成します。
- 学習データは `~/Library/Application Support/beanKey/learning`、起動ログは `~/Library/Logs/beanKey/daemon.log` に保存します。

## ビルドと配布資産

- ルートの [CMakeLists.txt](../CMakeLists.txt) はローカルビルド向けのインストールルールを定義し、[nix/packages.nix](../nix/packages.nix) は同じ `share/beankey` の配置構成を Nix パッケージとして生成します。
- Linux のデーモンは同梱固定資産を store path への symlink として配置し、Rust の再ビルドで資産を再コピーしません。macOS の app bundle は `cp -aL` で実体を同梱し、`~/Library/Input Methods/beanKey.app` へコピーした後も自己完結するようにします。Zenzai モデルと入力訂正 n-gram はどちらの配布物にも含めず、利用者領域へ `beankey setup` が配置します。
- `share/beankey` には次の固定資産を同梱します。
  - 日本語辞書（`dictionary`）と絵文字辞書（`emoji-dictionary.txt`）— Git submodule で固定
  - 入力訂正用 tokenizer（`tokenizer.json`）— リポジトリ内固定コピー
  - 英語・ギリシャ語の Hunspell 形式辞書（`hunspell-english`, `hunspell-greek`）— リポジトリ内固定コピー
- `beankey` CLI はデーモンパッケージの `bin/beankey` と macOS app bundle の `Contents/Resources/beankey/bin/beankey` に配置します。フロントエンドはこの固定パスを起動し、runtime の `PATH` 検索を使いません。
- 取得したモデルは OS 標準のユーザーデータディレクトリ配下に固定レイアウトで配置します。macOS は `~/Library/Application Support/beanKey/models` に `zenzai/model.gguf` と `lm-typo/lm_*.marisa`、Linux は `${XDG_DATA_HOME:-~/.local/share}/beankey/models` に同じ構成を置きます。同じディレクトリ配下の一時ファイルへ取得・展開・SHA-256 検証を行い、検証後に rename で原子的に配置します。検証済みのファイルが配置済みなら再取得しません。
- `beankey setup` は `daemon.lock` に記録された稼働中デーモンの PID を確認し、デーモンが動作していれば終了を通知します。デーモンは通常の終了処理で学習データを flush して終了し、次回の入力・フォーカス時にフロントエンドが新しいモデルを読み込んで再起動します。IPC の拡張は不要です。
- llama.cpp は固定バージョンの Cargo 依存 `llama-cpp-sys-2` から静的ビルドします。CPU バックエンドを基本とし、macOS では Metal も有効にします。システムライブラリや外部 backend directory への切り替え経路は持ちません。
- 英語・ギリシャ語補完には Cargo 依存の `spellbook` を使い、affix ファイルの `SET` に従って UTF-8 へデコードした上で、呼び出し元と同じスレッドで同期的に prefix 一致候補を返します。辞書の欠損・不正なエンコーディング・デコード失敗・パース失敗時はロードを失敗させます。
- 製品のビルド・実行に Swift は使用しません。直接配布資産、ダウンロード提供するモデル、静的リンク依存のライセンス本文・notice は [THIRD_PARTY_NOTICES.txt](../THIRD_PARTY_NOTICES.txt) にまとめてパッケージへ同梱します。
