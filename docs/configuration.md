# 設定リファレンス

Nix では `programs.beanKey.settings` に、TOML と同じキー・構造で設定します。Linux と macOS で同じ設定を使用します。設定の検証契約や障害時の振る舞いは [spec.md](spec.md) を参照してください。

## 最小設定と配置

Nix では module を読み込んで次の指定だけで動作します。

```nix
programs.beanKey.enable = true;
```

`settings` の既定値は `{ }` です。この場合は空の TOML を生成し、すべての項目に既定値が適用されます。手書きの TOML も空ファイルで有効です。任意項目を使わない場合は `null` を書かずキーごと省略してください。設定はデーモン起動時に読み込みます。Nix が生成する TOML はビルド時に `beankey-daemon --check-config` で検証されるため、スキーマに合わない設定は `switch` の前に失敗します。

| 環境 | 設定ファイルのパス |
| --- | --- |
| NixOS module | `/etc/beankey/config.toml` |
| Linux（Home Manager） | `$XDG_CONFIG_HOME/beankey/config.toml`（未指定・空・相対パスの場合は `$HOME/.config/beankey/config.toml`） |
| macOS（Home Manager / 単体インストーラ） | `~/.config/beankey/config.toml` |

Linux のフロントエンドはユーザー設定（`$XDG_CONFIG_HOME/beankey/config.toml` または `$HOME/.config/beankey/config.toml`）を優先し、未配置の場合のみ `/etc/beankey/config.toml` を使用します。Nix で管理している設定は生成物を直接編集せず、`programs.beanKey.settings` を変更してください。

macOS で旧バージョンの手書き設定を使っていた場合は、アップデート前に `~/Library/Application Support/beanKey/config.toml` を新しい配置先へ移してください。

## 設定例

`settings` 内の項目はすべて省略できます。

```nix
programs.beanKey = {
  enable = true;
  useBeanKeyTheme = true; # Linux のみ。macOS ではこの行を省略します。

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

`settings` から生成される TOML は次と同じ内容です。

```toml
[conversion]
input_style = "roman_to_kana"
type_backslash = false
type_half_space = false
punctuation_style = "kuten_and_toten"

[learning]
mode = "input_and_output"
max_count = 65536

[zenz]
inference_limit = 5
```

## Nix の導入 option

NixOS module（`beanKey.nixosModules.default`）および Home Manager module（`beanKey.homeModules.default`）の `programs.beanKey` 直下の option です。導入用 option は TOML には出力しません。

| option | 型 | 既定値 | 説明 |
| --- | --- | --- | --- |
| `enable` | `bool` | `false` | OS に対応する beanKey フロントエンドとデーモンを導入します。 |
| `useBeanKeyTheme` | `bool` | `false` | Linux 専用。同梱の Fcitx5 Classic UI テーマ（フォント・テーマ・アクセントカラー既定値）を適用します。macOS では無視されます。 |
| `settings` | TOML 互換 attribute set | `{ }` | デーモンへ渡す設定。明示した項目だけを TOML へ出力します。 |

## 変換

TOML の `[conversion]`、Nix の `settings.conversion` で入力方式と候補生成を設定します。

| キー | 型 | 既定値 | 説明 |
| --- | --- | --- | --- |
| `input_style` | enum | `"roman_to_kana"` | 入力方式。`"direct"`, `"roman_to_kana"`, `"azik"`, `"kana_jis"`, `"kana_us"`, `"custom"` |
| `custom_input_table` | string（省略可） | 未指定 | `input_style = "custom"` で既定として使うカスタム入力テーブル名 |
| `custom_input_tables` | table | `{ }` | 入力テーブル名と TSV ファイルパスの対応 |
| `keyboard_language` | enum | `"japanese"` | 外国語補完に使うキーボード言語。`"none"`, `"japanese"`, `"english_us"`, `"greek"` |
| `n_best` | 1〜100 の整数 | `10` | 一度に要求する変換候補数 |
| `japanese_prediction` | enum | `"disabled"` | 日本語予測の動作。`"automatic"`, `"manual"`, `"disabled"` |
| `foreign_prediction` | enum | `"disabled"` | 英語・ギリシャ語予測の動作。`"automatic"`, `"manual"`, `"disabled"` |
| `full_width_roman` | `bool` | `true` | 全角英数候補を生成 |
| `half_width_kana` | `bool` | `false` | 半角カナ候補を生成 |
| `typography` | `bool` | `false` | タイポグラフィ候補を生成 |
| `typo_correction` | enum | `"automatic"` | 辞書による入力訂正の動作。`"enabled"`, `"automatic"`, `"disabled"` |
| `live_conversion` | `bool` | `true` | 入力中に最良の完全一致候補を表示 |
| `type_backslash` | `bool` | `false` | 円記号キーで `¥` ではなく `\` を入力 |
| `type_half_space` | `bool` | `false` | `Space` を半角、`Shift+Space` を全角スペースに設定 |
| `option_direct_full_width_input` | `bool` | `false` | 未入力時の `Alt` または `Shift+Alt` で英数字や記号を直接全角入力 |
| `punctuation_style` | enum | `"kuten_and_toten"` | コンマキーとピリオドキーの句読点（下表参照） |
| `user_dictionary` | パス文字列（省略可） | 未指定 | JSON ユーザー辞書のパス |
| `user_dictionary_directory` | パス文字列（省略可） | 未指定 | azooKey 形式ユーザー辞書ディレクトリのパス |

### 句読点

| 値 | コンマキー | ピリオドキー |
| --- | --- | --- |
| `"kuten_and_toten"` | `、` | `。` |
| `"kuten_and_comma"` | `，` | `。` |
| `"period_and_toten"` | `、` | `．` |
| `"period_and_comma"` | `，` | `．` |

### カスタム入力テーブルとユーザー辞書

`input_style = "custom"` を使う場合は、`custom_input_tables` へ TSV ファイルを登録し、その名前を `custom_input_table` へ指定します。

```nix
programs.beanKey.settings.conversion = {
  input_style = "custom";
  custom_input_table = "my-table";
  custom_input_tables.my-table = "/home/me/.config/beankey/my-input-table.tsv";
  user_dictionary = "/home/me/.config/beankey/user.json";
  user_dictionary_directory = "/home/me/.local/share/azookey/user-dictionary";
};
```

可変なホームディレクトリ上のファイルを Nix で指定する場合は、Nix store へ取り込まれないよう絶対パスの文字列で指定してください。Nix の path 値で指定すると Nix store へ取り込まれます。

## 学習

TOML の `[learning]`、Nix の `settings.learning` で候補選択の学習を設定します。

| キー | 型 | 既定値 | 説明 |
| --- | --- | --- | --- |
| `mode` | enum | `"input_and_output"` | 学習データの読み書き方法。`"input_and_output"`（読み書き）、`"only_output"`（読み込みのみ）、`"nothing"`（読み書きなし） |
| `max_count` | 整数 | `65536` | 永続化する学習レコード数の上限。`mode = "nothing"` のときのみ `0` を許容し、それ以外は `1` 以上 |

## Zenzai

TOML の `[zenz]`、Nix の `settings.zenz` で同梱の固定 GGUF モデルによる候補評価を設定します。モデル自体を差し替える設定はありません。

| キー | 型 | 既定値 | 説明 |
| --- | --- | --- | --- |
| `inference_limit` | 0 以上の整数 | `5` | prefix 修正を繰り返す回数の上限。`0` では再探索しない |
| `rich_candidates` | `bool` | `false` | rich candidate を要求 |
| `predictive_input` | `bool` | `false` | Zenzai の次入力予測を有効化 |
| `profile` | string（省略可） | 未指定 | 利用者プロフィール条件 |
| `topic` | string（省略可） | 未指定 | 話題や分野の条件 |
| `style` | string（省略可） | 未指定 | 文体の条件 |
| `preference` | string（省略可） | 未指定 | 表記の優先条件 |
| `enable_alignment_separator` | `bool` | `true` | prompt にアラインメント区切りを追加 |
| `personalization` | table（省略可） | 未指定 | EfficientNGram による個人化設定（下表参照） |

`[zenz.personalization]` を指定する場合は 3 項目すべて必須です。

| キー | 型 | 説明 |
| --- | --- | --- |
| `base_ngram` | パス文字列 | ベース EfficientNGram ファイル群の prefix |
| `personal_ngram` | パス文字列 | 個人 EfficientNGram ファイル群の prefix |
| `alpha` | 有限かつ 0 以上の浮動小数点数 | 補間強度 |

## 言語モデル入力訂正

TOML の `[lm_typo]`、Nix の `settings.lm_typo` で EfficientNGram による入力訂正を設定します。

| キー | 型 | 既定値 | 説明 |
| --- | --- | --- | --- |
| `enabled` | `bool` | `false` | 言語モデル入力訂正を有効化 |
| `ngram` | table（省略可） | 未指定 | 使用する EfficientNGram を明示指定する場合の設定。省略時は同梱の固定 n-gram と tokenizer を使用 |
| `beam_size` | 1〜256 の整数 | `16` | 探索時のビーム幅 |
| `top_k` | 1〜256 の整数 | `32` | 各ステップで探索する token 数の上限 |
| `n_best` | 1〜64 の整数 | `3` | 返す入力訂正候補数 |
| `max_steps` | 0〜128 の整数（省略可） | 未指定 | decode step 数の上限。省略時は自動決定 |
| `substitution_cost` | 有限かつ 0 以上の浮動小数点数 | `2.0` | 文字置換の channel cost |
| `deletion_cost` | 有限かつ 0 以上の浮動小数点数 | `3.0` | 文字削除の channel cost |
| `transposition_cost` | 有限かつ 0 以上の浮動小数点数 | `2.0` | 隣接文字入れ替えの channel cost |

`beam_size`、`top_k`、`n_best`、`max_steps`、各 cost、および `ngram` の妥当性は `enabled` の値にかかわらず常に検証します。`[lm_typo.ngram]` を明示する場合は 4 項目すべて必須です。

| キー | 型 | 説明 |
| --- | --- | --- |
| `prefix` | パス文字列 | EfficientNGram ファイル群の prefix |
| `tokenizer` | パス文字列 | 対応する tokenizer JSON のパス |
| `n` | 2 以上の整数 | n-gram の次数 |
| `discount` | 0.0 以上 1.0 未満の有限の浮動小数点数 | ディスカウント係数 |

## 推論の固定プロファイル

`[inference]` は通常、省略します。デーモンは固定値のみを受け付けます。

| キー | 型 | 固定値 |
| --- | --- | --- |
| `context_size` | 整数 | `512` |
| `batch_size` | 整数 | `512` |
| `micro_batch_size` | 整数 | `64` |
| `flash_attention` | `bool` | `true` |
