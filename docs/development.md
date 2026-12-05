# 開発ガイド

この文書は、beanKey の開発環境構築、ビルド、テスト実行、参照実装・資産の確認手順を説明します。検証の観点と合格基準は [verification.md](verification.md) を参照してください。

## 開発環境

`nix develop` を使用すると、Rust ツールチェーン、CMake、Ninja、C/C++ コンパイラ、`protoc`、bindgen 用 libclang が揃ったシェルに入れます。Linux では Fcitx5 開発ライブラリも含まれます。モデルは含まれないため、実モデルを使うテストは後述の手順で取得します。

```sh
nix develop
```

Nix を使わずにビルドする場合は、リポジトリの Git submodule を初期化した上で、次のツールと固定資産を用意します。

- Rust ツールチェーン（edition 2024、MSRV 1.85）
- CMake（3.20 以上）、Ninja、C/C++ コンパイラ、`protoc`（Rust デーモンのビルドで使う）
- bindgen が読み込める libclang（標準パスにない場合は `LIBCLANG_PATH` で指定）
- Linux では Fcitx5Core（5.1.19 以上）、macOS では Command Line Tools
- Zenzai モデルと入力訂正モデル（任意。実モデルを使うテストでは `beankey setup` で OS 標準の保存先へ取得します）

辞書の読み込みには Rust の `rsmarisa`、外国語補完には `spellbook` を使うため、ネイティブの MARISA ライブラリや Hunspell 本体は不要です。

Protobuf は Rust デーモンのビルドで `prost-build` が使う `protoc` のみを必要とし、C++ の Fcitx5 addon と Objective-C++ の macOS 入力メソッドは protobuf ランタイムにリンクしません。

## ビルドとテスト

### Nix flake チェック（推奨）

ビルド、Rust テスト、C++/Objective-C++ テスト、パッケージ検証、モジュール検証を一括で実行します。モデルを取得せずに完結します。

```sh
nix flake check --print-build-logs
```

### Rust ワークスペーステスト

モデルを必要としないテストを実行します。`#[ignore]` を付けた実モデルテストは実行されません。

```sh
nix develop --command cargo test --locked --workspace --all-targets
```

### 実モデルを使うテスト

`beankey setup` でモデルを取得したあと、`--ignored` を付けて実行します。テストは OS 標準のモデル保存先を既定で参照し、`BEANKEY_TEST_MODEL` と `BEANKEY_TEST_INPUT_NGRAM` で個別のパスへ上書きできます。

```sh
beankey setup
nix develop --command cargo test --locked --workspace --all-targets -- --ignored
```

パッケージを導入していない環境では、`beankey setup` の代わりに `cargo run -p beankey-cli -- setup` を実行します。

### CMake によるローカルビルドとテスト

フロントエンド、デーモン、`beankey` CLI をまとめてビルドし、CTest を実行します。モデルを使うテストを実行する場合は、先に `beankey setup` でモデルを取得してください。

```sh
nix develop --command sh -c '
  cmake -S . -B build -G Ninja -DCMAKE_BUILD_TYPE=Release
  cmake --build build
  ctest --test-dir build --output-on-failure
'
```

macOS のデスクトップセッション上で AppKit 結合テスト（`beankey-macos-session`）も実行する場合は、`-DBEANKEY_GUI_TESTS=ON` を指定します。

```sh
nix develop --command sh -c '
  cmake -S . -B build -G Ninja -DCMAKE_BUILD_TYPE=Release -DBEANKEY_GUI_TESTS=ON
  cmake --build build
  ctest --test-dir build --output-on-failure -R beankey-macos-session
'
```

### リリース配布物のビルド（非 Nix）

`protoc` を用意した環境で、Linux 用は tar.gz、macOS 用は未署名・未公証の Installer パッケージを生成します。Linux の Release ワークフローは Ubuntu 26.04 標準の `libfcitx5core-dev` を使います。

```sh
bash scripts/package-linux.sh x86_64 dist/beankey-linux-x86_64.tar.gz       # Linux
bash scripts/package-macos.sh aarch64 dist/beankey-macos-aarch64.pkg        # macOS
```

パッケージングスクリプトは CTest の合格に加え、Linux では `ldd` による外部 `libprotobuf`/`libabsl` 非依存、macOS では `otool -L` によるシステムライブラリ・フレームワーク以外への非依存を検証します。

### フォーマット

Nix ファイルの整形には `nix fmt`（`nixfmt`）を使用します。

## Cargo ビルド設定

[.cargo/config.toml](../.cargo/config.toml) はビルド時の可搬性設定です。

- x86 ビルドでホスト固有の追加 ISA（SSE4.2、AVX、AVX2、BMI2、FMA、F16C）が暗黙に有効にならないよう無効化します。
- macOS では `GGML_METAL_EMBED_LIBRARY=ON` を指定し、Metal shader source を実行ファイルへ埋め込みます。実行時には OS の Metal framework と C++ runtime への動的依存が残ります。

## 参照実装と資産の管理元

beanKey は次の固定版リポジトリを設計・動作の参照基準としています。

| 参照元 | 基準にする対象 |
| --- | --- |
| [AzooKeyKanaKanjiConverter](https://github.com/azooKey/AzooKeyKanaKanjiConverter/tree/93766c46e31fa6a18b7ced49dab31337780f6f45) | かな漢字変換と Zenzai |
| [azooKey Desktop](https://github.com/azooKey/azooKey-Desktop/tree/3ae5a4651c329d48fee9b9ec7ac1bcd60b940a12) | 日本語入力の操作、状態遷移、表示 |
| [fcitx5-mozc](https://github.com/fcitx/mozc/tree/3f8dea4bdf72c6af200ecdbe3d456871fb1d5e03/src/unix/fcitx5) | Fcitx5 API との連携、デーモン起動 |

直接配布する固定資産の取得元、固定 revision・hash、ライセンス、attribution は次のファイルで管理します。

- 資産台帳・ライセンス情報: [THIRD_PARTY_NOTICES.txt](../THIRD_PARTY_NOTICES.txt)
- 辞書 submodule の固定: [.gitmodules](../.gitmodules)
- モデル・n-gram の取得元、SHA-256 検証、ZIP 展開、原子的配置: [crates/cli](../crates/cli/)（`beankey setup`）
- インストール配置: [CMakeLists.txt](../CMakeLists.txt)（ローカルビルド）、[nix/packages.nix](../nix/packages.nix)（Nix パッケージ）
