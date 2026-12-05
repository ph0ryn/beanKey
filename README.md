# beanKey

[azooKey Desktop](https://github.com/azooKey/azooKey-Desktop) の日本語入力体験を、NixOS 上の Fcitx5 と macOS で使うための日本語かな漢字変換エンジンです。

Linux と macOS の両方で共通の操作感と変換設定を利用できます。Zenzai の GGUF モデルである [zenz-v3.2-small-gguf](https://huggingface.co/Miwa-Keita/zenz-v3.2-small-gguf) と入力訂正モデル（`input_n5_lm_v1`）はパッケージに同梱せず、利用者の操作で取得します。

> [!note]
> 現在は実験的な段階です。設定や内部データ形式は、今後予告なく変わる可能性があります。

## Install

対応プラットフォームは `x86_64-linux`、`aarch64-linux`、`aarch64-darwin` です。実環境での動作確認済み構成は `x86_64-linux`（NixOS、Fcitx5、X11）です。`aarch64-darwin`（Apple Silicon macOS）ではパッケージビルド・自動テスト・AppKit 結合テストを確認しています。Wayland、`aarch64-linux`、Intel Mac、NixOS 以外の Linux ディストリビューションでは実環境未確認です。

`beanKey.inputs.nixpkgs.follows` を指定する必要はありません。デーモンは beanKey 自身が固定した nixpkgs でビルドした Cachix 配布物を使い、Fcitx5 アドオンは利用者の nixpkgs でビルドするため、利用者の Fcitx5 と C++20 ABI が一致します。`follows` を指定するとキャッシュ条件が変わり、ビルドが必要になる場合があります。

### Prebuilt Packages (Non-Nix)

お使いのプラットフォーム向けの配布ファイルを取得してください。[GitHub Releases](https://github.com/ph0ryn/beanKey/releases)

- **Linux（Fcitx5、`x86_64` / `aarch64`）**: Ubuntu 26.04 を基準にビルドしており、Fcitx5 5.1.19 以上が必要です。Ubuntu 24.04 標準の Fcitx5 では動作しません。ディストリビューションのパッケージマネージャーで Fcitx5 を導入したうえで、`beankey-linux-x86_64.tar.gz`（または `beankey-linux-aarch64.tar.gz`）を展開してインストーラを実行します。

  ```sh
  tar -xzf beankey-linux-x86_64.tar.gz
  cd beankey-linux-x86_64
  sudo ./install.sh
  ```

  `/usr/local` へデーモン・`beankey` CLI・辞書一式、Fcitx5 の addon ディレクトリへ `fcitx5-beankey.so` を配置します（`--addon-dir` で配置先を上書き可能）。導入後に `fcitx5 -r` で再起動し、`fcitx5-configtool` から `beanKey` を追加してください。アンインストールは `sudo ./install.sh --uninstall` で行えます。

- **macOS（Apple Silicon）**

  1. `beankey-macos-aarch64.pkg` をダブルクリックし、インストーラの案内に従ってください。未署名・未公証のパッケージです。macOS によって開けない場合は、システム設定の **プライバシーとセキュリティ → このまま開く** を選びます。[Apple サポート](https://support.apple.com/ja-jp/102445)
  2. インストール後、macOS からログアウトして再ログインします。
  3. システム設定の **キーボード → テキスト入力 → 編集 → ＋** で **日本語 → beanKey** を追加し、メニューバーの入力メニューから **beanKey** に切り替えます。

### Cachix (Optional)

[beankey の Cachix](https://beankey.cachix.org) を設定すると、キャッシュにあるビルド済みパッケージを取得できます。

```nix
nix.settings = {
  extra-substituters = [ "https://beankey.cachix.org" ];
  extra-trusted-public-keys = [
    "beankey.cachix.org-1:iE4tWJfPogk+oWopayLECdSsw+H1vqsVnMvmRPHSQ6k="
  ];
};
```

`nix.conf` を直接管理する場合は `/etc/nix/nix.conf` へ次を追記し、Nix daemon を再起動してください。

```ini
extra-substituters = https://beankey.cachix.org
extra-trusted-public-keys = beankey.cachix.org-1:iE4tWJfPogk+oWopayLECdSsw+H1vqsVnMvmRPHSQ6k=
```

### NixOS

NixOS flake へ `beanKey` を追加し、`beanKey.nixosModules.default` を読み込みます。

```nix
{
  inputs = {
    nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";
    beanKey.url = "github:ph0ryn/beankey";
  };

  outputs =
    { beanKey, nixpkgs, ... }:
    {
      nixosConfigurations.my-host = nixpkgs.lib.nixosSystem {
        system = "x86_64-linux";
        modules = [
          beanKey.nixosModules.default
          {
            programs.beanKey.enable = true;
          }
        ];
      };
    };
}
```

適用後に Fcitx5 を再起動し、Fcitx5 の入力メソッド設定から `beanKey` を追加してください。

### Home Manager (Linux / macOS)

Linux と macOS の両方で `beanKey.homeModules.default` を読み込み、`programs.beanKey` で設定します。

```nix
{
  imports = [ beanKey.homeModules.default ];
  programs.beanKey.enable = true;
}
```

- **Linux**: Fcitx5 と beanKey アドオン、ユーザーごとの変換設定を導入します。NixOS 管理から Home Manager へ移す場合は、`programs.beanKey` と既存の `i18n.inputMethod` 設定を Home Manager 側へ移し、NixOS 側では Fcitx5 を有効にしないでください。適用後に Fcitx5 を再起動し、入力メソッドに `beanKey` を追加します。
- **macOS**: 適用時に `~/Library/Input Methods/beanKey.app` を配置して入力ソースとして登録し、パッケージや設定の変更時には旧プロセスを自動停止します。システム設定の **キーボード → テキスト入力 → 編集 → 追加** から日本語の **beanKey** を追加してください。`useBeanKeyTheme` は Linux 専用で、macOS では常に同梱テーマに合わせた表示を使います。

### macOS (Standalone)

Nix を導入した Apple Silicon Mac で、リポジトリのチェックアウトからインストーラを実行します。

```sh
nix run .#macos-input-method
```

`~/Library/Input Methods/beanKey.app` へ実体をコピーし、ローカル署名と入力ソースの登録を行います（登録だけでは入力ソースの有効化・選択は変更しません）。システム設定の **キーボード → テキスト入力 → 編集 → 追加** から日本語の **beanKey** を追加してください。

アンインストールするときは、入力ソースから **beanKey** を外したうえで、`~/Library/Input Methods/beanKey.app` と `~/Library/Application Support/beanKey/package` を削除してください。取得済みモデルは `~/Library/Application Support/beanKey/models`、学習データは `~/Library/Application Support/beanKey/learning` に残ります。

### モデルのセットアップ

Zenzai モデルと入力訂正モデルは同梱されないため、利用者の操作で取得します。取得するまで辞書ベースのかな漢字変換は通常どおり動作し、デーモンや入力メソッドが自動でダウンロードすることはありません。

```sh
beankey setup            # Zenzai と入力訂正モデル
beankey setup zenzai     # Zenzai モデル
beankey setup lm-typo    # 入力訂正モデル
beankey status           # 取得状態と保存先
```

macOS ではメニューバーの入力メニューにある「Zenzai モデルをセットアップ…」「入力訂正モデルをセットアップ…」からも実行できます。`.pkg` で導入した場合、CLI は `~/Library/Input Methods/beanKey.app/Contents/Resources/beankey/bin/beankey` にあります。Fcitx5 ではシステムトレイのメニューにある「Setup Zenzai model」「Setup typo correction model」からも実行できます。保存先と詳しい操作は [操作方法](docs/usage.md#モデルのセットアップ) を参照してください。

## Features

- **多様な入力方式** — ローマ字、AZIK、かな入力（JIS / US）、カスタム入力テーブルで入力できます。
- **かな漢字変換** — 通常変換、ライブ変換、文節範囲の調整と文節単位の確定、文脈を考慮した候補提示を行えます。
- **表記変換と Unicode 入力** — ひらがな、カタカナ、半角カナ、全角英数、半角英数への一括変換と、Unicode コードポイント入力を行えます。
- **入力予測と入力訂正** — 日本語・英語・ギリシャ語の入力中予測と、辞書および言語モデルによる入力訂正を利用できます。言語モデル入力訂正は入力訂正モデルの取得後に有効になります。
- **学習とユーザー辞書** — 候補選択の学習・忘却・全消去に加え、ユーザー辞書を利用できます。
- **宣言的な導入と設定** — NixOS module と Home Manager module で、Linux と macOS に共通の設定を適用できます。

主なキー操作は次のとおりです。詳しい一覧と状態ごとの動作は [操作方法](docs/usage.md)、対象範囲と制約は [仕様](docs/spec.md) を参照してください。

| キー | 動作 |
| --- | --- |
| `Space` / `↓` | 変換を開始、または次の候補へ移動 |
| `Shift+Space` / `↑` | 候補選択中に前の候補へ移動 |
| `Enter` | 入力または選択中の範囲を確定 |
| `Escape` | 候補選択を戻す。入力中は文字列を取り消す |
| `Tab` | 表示中の予測を受け入れる |
| `1` から `9` | 表示中の候補を番号で選択 |

## Configuration

Nix では `programs.beanKey.settings` に、TOML と同じキーと構造で設定します。`settings` 内の項目はすべて省略でき、空の場合は既定値が使われます。

```nix
programs.beanKey = {
  enable = true;
  useBeanKeyTheme = true; # Linux のみ。macOS では省略します。

  settings = {
    conversion = {
      input_style = "roman_to_kana";
      type_backslash = false;
      type_half_space = false;
      punctuation_style = "kuten_and_toten";
    };
    learning = {
      mode = "input_and_output";
      max_count = 65536;
    };
    zenz.inference_limit = 5;
  };
};
```

手書きの TOML で管理する場合は、Linux では `$XDG_CONFIG_HOME/beankey/config.toml`（未配置時は `/etc/beankey/config.toml`）、macOS では `~/.config/beankey/config.toml` に配置します。すべての設定項目と既定値は [設定リファレンス](docs/configuration.md) を参照してください。

## Troubleshooting

- **macOS で初回導入や更新が反映されない**: 単体インストーラは起動中の旧プロセスを停止しません。ログアウトして再ログインしてください。
- **Zenzai や言語モデル入力訂正が使われない**: モデルが未取得です。`beankey status` で取得状態を確認し、`beankey setup` または各フロントエンドのメニューから取得してください。取得するまでは辞書ベースの変換が動作します。
- **入力開始直後に変換が反応しない**: デーモンは入力メソッドが必要時に自動起動します。初回の起動処理が終わるまでは、キーを溜めずにアプリケーションへそのまま返します。
- **macOS でデーモンの起動状態を確認したい**: 起動診断ログは `~/Library/Logs/beanKey/daemon.log` に記録されます。

## Documentation

- [usage.md](docs/usage.md)
- [configuration.md](docs/configuration.md)
- [spec.md](docs/spec.md)
- [architecture.md](docs/architecture.md)
- [verification.md](docs/verification.md)
- [development.md](docs/development.md)

## Development

`nix develop` は Rust ツールチェーン、CMake、Ninja、C/C++ コンパイラ、Protobuf、bindgen 用 libclang を用意します。モデルは含まれません。

Rust ワークスペースのテストを実行します。

```sh
nix develop --command cargo test --locked --workspace --all-targets
```

実モデルを使うテストは、`beankey setup` でモデルを取得したうえで `-- --ignored` を付けて実行します。

```sh
beankey setup
nix develop --command cargo test --locked --workspace --all-targets -- --ignored
```

全パッケージのビルドと検証を一括で実行します。

```sh
nix flake check --print-build-logs
```

CMake によるローカルビルドと非 Nix 環境の前提は [開発ガイド](docs/development.md) を参照してください。

## License

[MIT](LICENSE)

再配布資産のライセンスと出典は [THIRD_PARTY_NOTICES.txt](THIRD_PARTY_NOTICES.txt) を参照してください。
