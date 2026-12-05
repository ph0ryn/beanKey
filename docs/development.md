# 開発ガイド

この文書は、beanKey の開発環境構築、ビルド、テスト実行、参照実装・資産の確認手順を説明します。検証の観点と合格基準は [verification.md](verification.md) を参照してください。

## 開発環境

`nix develop` を使用すると、Rust ツールチェーン、CMake、Ninja、C/C++ コンパイラ、Protobuf、bindgen 用 libclang に加え、固定テスト資産の環境変数（`BEANKEY_TEST_MODEL`、`BEANKEY_TEST_INPUT_NGRAM`）が設定されたシェルに入れます。Linux では Fcitx5 開発ライブラリも含まれます。

```sh
nix develop
```

Nix を使わずにビルドする場合は、リポジトリの Git submodule を初期化した上で、次のツールと固定資産を用意します。

- Rust ツールチェーン（edition 2024、MSRV 1.85）
- CMake（3.20 以上）、Ninja、C/C++ コンパイラ、Protobuf コンパイラ
- bindgen が読み込める libclang（標準パスにない場合は `LIBCLANG_PATH` で指定）
- Linux では Fcitx5Core（5.1.21 以上）、macOS では Command Line Tools
- 固定 GGUF モデルと固定入力訂正 n-gram（[nix/assets.nix](../nix/assets.nix) の定義に従い取得し、CMake の `-DBEANKEY_MODEL` / `-DBEANKEY_INPUT_NGRAM` または環境変数 `BEANKEY_TEST_MODEL` / `BEANKEY_TEST_INPUT_NGRAM` で指定）

辞書の読み込みには Rust の `rsmarisa`、外国語補完には `spellbook` を使うため、ネイティブの MARISA ライブラリや Hunspell 本体は不要です。

## ビルドとテスト

### Nix flake チェック（推奨）

ビルド、Rust テスト、C++/Objective-C++ テスト、パッケージ検証、モジュール検証を一括で実行します。

```sh
nix flake check --print-build-logs
```

### Rust ワークスペーステスト

```sh
nix develop --command cargo test --locked --workspace --all-targets
```

### CMake によるローカルビルドとテスト

フロントエンドとデーモンをまとめてビルドし、CTest を実行します。`nix develop` 内では固定モデルと n-gram の環境変数が自動で参照されます。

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
- モデル・n-gram の取得定義: [nix/assets.nix](../nix/assets.nix)
- ハッシュ検証とインストール配置: [CMakeLists.txt](../CMakeLists.txt)（ローカルビルド）、[nix/packages.nix](../nix/packages.nix)（Nix パッケージ）
