# beanKey

[azooKey Desktop](https://github.com/azooKey/azooKey-Desktop) の日本語入力体験を、Linux（Fcitx5）と macOS で使えるかな漢字変換エンジンです。

Linux と macOS のどちらでも同じ操作感と設定で日本語を入力できます。基本の辞書ベース変換はインストール直後から使え、ニューラル変換の Zenzai（[zenz-v3.2-small-gguf](https://huggingface.co/Miwa-Keita/zenz-v3.2-small-gguf)）と言語モデルによる入力訂正（`input_n5_lm_v1`）は、必要に応じて後からダウンロードして有効にできます。

> [!note]
> 現在は実験的な段階です。設定項目や保存データの形式は、今後の更新で予告なく変わることがあります。

## Install

対応プラットフォームは `x86_64-linux`、`aarch64-linux`、`aarch64-darwin`（Apple Silicon Mac）です。実機で動作を確認できているのは `x86_64-linux`（NixOS / Fcitx5 / X11）のみで、Apple Silicon Mac・Wayland・`aarch64-linux`・NixOS 以外の Linux では実機検証がまだ不十分です（Intel Mac には対応していません）。

### Prebuilt Packages (Non-Nix)

[GitHub Releases](https://github.com/ph0ryn/beanKey/releases) から、お使いの環境向けのファイルを取得してください。

- **Linux（Fcitx5、`x86_64` / `aarch64`）**: Fcitx5 5.1.19 以上が必要です（Ubuntu 26.04 相当の環境向けのため、Ubuntu 24.04 標準の Fcitx5 では動作しません）。あらかじめディストリビューションのパッケージマネージャーで Fcitx5 を入れてから、`beankey-linux-x86_64.tar.gz`（または `beankey-linux-aarch64.tar.gz`）を展開してインストーラを実行します。

  ```sh
  tar -xzf beankey-linux-x86_64.tar.gz
  cd beankey-linux-x86_64
  sudo ./install.sh
  ```

  `/usr/local` にデーモン・`beankey` CLI・辞書一式が、Fcitx5 のアドオンディレクトリに `fcitx5-beankey.so` がインストールされます（インストール先は `--addon-dir` で変更できます）。完了後に `fcitx5 -r` で再起動し、`fcitx5-configtool` から `beanKey` を追加してください。アンインストールは `sudo ./install.sh --uninstall` で行えます。

- **macOS（Apple Silicon）**

  1. `beankey-macos-aarch64.pkg` をダブルクリックし、インストーラの案内に従って進めます。未署名・未公証のパッケージのため、macOS にブロックされた場合はシステム設定の **プライバシーとセキュリティ → このまま開く** を選んでください（手順の詳細は [Apple サポート](https://support.apple.com/ja-jp/102445) を参照）。
  2. インストール後、macOS からログアウトして再ログインします。
  3. システム設定の **キーボード → テキスト入力 → 編集 → ＋** から **日本語 → beanKey** を追加し、メニューバーの入力メニューで **beanKey** に切り替えます。

### Cachix (Optional)

[beankey の Cachix](https://beankey.cachix.org) を追加しておくと、ローカルでビルドせずにビルド済みパッケージをダウンロードできます。

```nix
nix.settings = {
  extra-substituters = [ "https://beankey.cachix.org" ];
  extra-trusted-public-keys = [
    "beankey.cachix.org-1:iE4tWJfPogk+oWopayLECdSsw+H1vqsVnMvmRPHSQ6k="
  ];
};
```

`nix.conf` を直接管理している場合は `/etc/nix/nix.conf` に次を追記し、Nix daemon を再起動してください。

```ini
extra-substituters = https://beankey.cachix.org
extra-trusted-public-keys = beankey.cachix.org-1:iE4tWJfPogk+oWopayLECdSsw+H1vqsVnMvmRPHSQ6k=
```

NixOS や Home Manager の flake で使うときは、`beanKey.inputs.nixpkgs.follows` を設定しないことをおすすめします。設定すると Cachix のキャッシュ条件が外れてローカルビルドが発生します（Fcitx5 アドオン側はお使いの `nixpkgs` に合わせてビルドされます）。

### NixOS

NixOS flake に `beanKey` を追加し、`beanKey.nixosModules.default` を読み込みます。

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

Linux・macOS のどちらでも `beanKey.homeModules.default` を読み込み、`programs.beanKey` で有効にします。

```nix
{
  imports = [ beanKey.homeModules.default ];
  programs.beanKey.enable = true;
}
```

- **Linux**: Fcitx5 と beanKey アドオンが導入され、ユーザーごとの変換設定が反映されます。NixOS 管理から Home Manager へ移行する場合は、`programs.beanKey` と既存の `i18n.inputMethod` 設定を Home Manager 側へ移し、NixOS 側では Fcitx5 を無効にしてください。適用後に Fcitx5 を再起動し、入力メソッドに `beanKey` を追加します。
- **macOS**: 適用すると `~/Library/Input Methods/beanKey.app` がインストールされて入力ソースに登録されます（更新時は旧プロセスも自動で再起動されます）。システム設定の **キーボード → テキスト入力 → 編集 → ＋** から **日本語 → beanKey** を追加してください。なお `useBeanKeyTheme` は Linux 専用で、macOS では常に同梱テーマに合わせた表示になります。

### macOS (Standalone)

Nix が入っている Apple Silicon Mac では、リポジトリをクローンして直接インストールすることもできます。

```sh
nix run .#macos-input-method
```

`~/Library/Input Methods/beanKey.app` にインストールされます。入力ソースは自動で有効にならないため、システム設定の **キーボード → テキスト入力 → 編集 → ＋** から **日本語 → beanKey** を追加してください。

アンインストールするときは、入力ソースから **beanKey** を外したうえで、`~/Library/Input Methods/beanKey.app` と `~/Library/Application Support/beanKey/package` を削除してください。ダウンロード済みのモデルは `~/Library/Application Support/beanKey/models`、学習データは `~/Library/Application Support/beanKey/learning` に残ります。

### Model Setup

Zenzai モデルと言語モデル入力訂正用のモデルは初期状態では入っていないため、使いたい場合は次のコマンドでダウンロードします。モデルを入れなくても辞書ベースのかな漢字変換はそのまま使え、バックグラウンドで勝手にダウンロードされることもありません。

```sh
beankey setup            # Zenzai と入力訂正モデル
beankey setup zenzai     # Zenzai モデル
beankey setup lm-typo    # 入力訂正モデル
beankey status           # 取得状態と保存先
```

コマンド以外にも、macOS ではメニューバーの入力メニューにある **Zenzai モデルをセットアップ…** / **入力訂正モデルをセットアップ…**、Fcitx5 ではシステムトレイのメニューにある **Setup Zenzai model** / **Setup typo correction model** から実行できます。`.pkg` でインストールした場合、`beankey` コマンドは `~/Library/Input Methods/beanKey.app/Contents/Resources/beankey/bin/beankey` にあります。保存先と詳しい手順は [操作方法](docs/usage.md#モデルのセットアップ) を参照してください。

## Features

- **多様な入力方式** — ローマ字、AZIK、かな入力（JIS / US）、カスタム入力テーブルに対応しています。
- **かな漢字変換** — 通常変換、ライブ変換、文節範囲の調整と文節単位の確定、Zenzai による文脈を考慮した候補提示が使えます。
- **表記変換と Unicode 入力** — ひらがな、カタカナ、半角カナ、全角英数、半角英数への一括変換と、Unicode コードポイント入力に対応しています。
- **入力予測と入力訂正** — 日本語・英語・ギリシャ語の入力中予測と、辞書および言語モデルによる入力訂正が使えます（言語モデル入力訂正は入力訂正モデルのセットアップ後に有効になります）。
- **学習とユーザー辞書** — 候補選択の学習・忘却・全消去と、ユーザー辞書の登録に対応しています。
- **宣言的な導入と設定** — NixOS module と Home Manager module で、Linux と macOS に同じ設定を適用できます。

主なキー操作は次のとおりです。詳しい一覧と状態ごとの動作は [操作方法](docs/usage.md)、対応範囲と制約は [仕様](docs/spec.md) を参照してください。

| キー | 動作 |
| --- | --- |
| `Space` / `↓` | 変換を開始、または次の候補へ移動 |
| `Shift+Space` / `↑` | 候補選択中に前の候補へ移動 |
| `Enter` | 入力または選択中の範囲を確定 |
| `Escape` | 候補選択を戻す。入力中は文字列を取り消す |
| `Tab` | 表示中の予測を受け入れる |
| `1` から `9` | 表示中の候補を番号で選択 |

## Configuration

Nix では `programs.beanKey.settings` に TOML と同じキー・構造で設定を書きます。省略した項目には既定値が使われます。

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

Nix を使わず TOML ファイルで設定する場合は、Linux では `$XDG_CONFIG_HOME/beankey/config.toml`（未配置時は `/etc/beankey/config.toml`）、macOS では `~/.config/beankey/config.toml` に置きます。すべての設定項目と既定値は [設定リファレンス](docs/configuration.md) を参照してください。

## Troubleshooting

- **macOS で初回導入や更新が反映されない**: `.pkg` や単体インストーラで導入・更新した直後は旧プロセスが残っていることがあります。macOS からログアウトして再ログインしてください。
- **Zenzai や言語モデル入力訂正が効かない**: モデルがまだダウンロードされていません。`beankey status` で状態を確認し、`beankey setup` またはメニューバー（macOS）・システムトレイ（Fcitx5）のメニューから取得してください。
- **入力開始直後に変換が反応しない**: 最初の入力時に変換デーモンがバックグラウンドで起動するため、起動が終わるまでの間はキー入力がそのままアプリに渡されます。少し待ってからもう一度入力してください。
- **macOS でデーモンの起動状態を確認したい**: 起動診断ログは `~/Library/Logs/beanKey/daemon.log` に出力されます。

## Documentation

- [usage.md](docs/usage.md)
- [configuration.md](docs/configuration.md)
- [spec.md](docs/spec.md)
- [architecture.md](docs/architecture.md)
- [verification.md](docs/verification.md)
- [development.md](docs/development.md)

## Development

`nix develop` で Rust ツールチェーン、CMake、Ninja、C/C++ コンパイラ、Protobuf、`bindgen` 用 `libclang` がそろった開発シェルを起動できます（モデルは含まれません）。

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
