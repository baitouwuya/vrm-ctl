[中文](README.md) | [English](README.en.md) | 日本語

# vrm-ctl

[![License](https://img.shields.io/badge/License-Apache_2.0-blue.svg)](LICENSE)

Windows および macOS にインストールされた **VRoid Studio** を自動操作するためのツールです。**CLI** と **MCP Server（stdio）** の両インターフェースを備え、コマンドや AI エージェントからキャラクター造形、プリセット選択、配色・テクスチャ編集、多視点レビュー・リファレンス比較、`.vroid` 保存、`.vrm` エクスポートまでを一貫して行えます。

> **前提条件・免責事項**
> - **対応プラットフォーム**：Windows 10/11（`x86_64`）および macOS（Apple Silicon `arm64` / `x86_64`）。
> - **非公式プロジェクト**：`vrm-ctl` は独立したサードパーティ製ツールであり、**ピクシブ株式会社（pixiv Inc.）**（VRoid / VRoid Studio）および **VRM コンソーシアム（VRM Consortium）**（VRM）とは一切関係・提携・公認されていません。
> - **VRoid Studio の別途インストールが必要**：本リポジトリには VRoid Studio の実行ファイル、3D モデル、テクスチャ、プリセット等は一切含まれていません。あらかじめ [VRoid 公式サイト](https://vroid.com/studio) または Steam からインストールしてください。標準以外のパスにインストールしている場合は、Windows では環境変数 `VROID_STUDIO_EXE`、macOS では `VROID_STUDIO_APP`（または `VROID_STUDIO_EXE`）を指定できます。
> - **ローカル利用とコンプライアンス**：ローカル環境に正規インストールされた VRoid Studio を対象とし、インストール先ディレクトリのファイルは変更しません。対象ソフトウェアの利用規約および適用法令を遵守のうえご利用ください。

## 主な機能

- **モデル管理・マルチインスタンス**：起動、ベースモデル新規作成（`female` / `male`）、`.vroid` の読み込み・保存・終了、元に戻す・やり直し（`undo` / `redo`）、クリーン終了（`quit`）、スタート画面モデルの一覧・起動、一時・無効な最近使った履歴のクリーンアップ（`clean-recents` / `--ephemeral`）、および複数インスタンスの分離実行（`--new-instance`、`--pid`）に対応。
- **造形パラメータ・身長調整**：顔・体・衣装・全般・表情の各パラメータ検索・リセット・一括編集（`params` / `set` / `reset`）。VRoid Studio の表示言語に依存しない安定したキー指定、上限突破（`--overdrive`）、センチメートル単位での身長調整（`height` / `--tolerance-cm`）をサポート。
- **プリセット一覧・サムネイルシート**：顔・髪型・衣装・体型のプリセット検索と適用（`presets` / `apply-preset`）に加え、番号付きサムネイル一覧画像（`preset-sheet`）を生成して視覚的に素早く選択可能。
- **カラー・テクスチャ編集**：肌・瞳・髪・衣装・マテリアルカラーの確認と変更（`colors` / `set-color`）、編集可能なテクスチャ／マテリアルのアンロック（`unlock-textures`）、スロット指定（`--slot`）での PNG エクスポート／インポート（`export-texture` / `import-texture`）、完全透明テクスチャの生成と検証（`transparent-texture`）。
- **髪・アクセサリー・表情・カメラ**：髪型やアクセサリーの調整（`hair` / `accessories`）、表情切替（`expression`）、プレビューカメラ制御（`camera`）。
- **スクリーンショット・多視点レビュー・リファレンス比較**：透視／正投影（`--ortho`）および透過背景（`--transparent`）での撮影（`screenshot`）、複数アングルのレビューシート生成（`review`）、2D 設定画との並列＋シルエット重ね合わせ比較画像の作成（`compare`）。
- **VRM エクスポート**：VRM 1.0 / VRM 0.x 形式での出力（`export-vrm`）。メタデータ設定、メッシュ・テクスチャ最適化、髪の結合オプション（`--hair-combination`）に対応。
- **キャラクター監査・宣言的バッチワークフロー**：
  - `audit`：モデル状態、身長、カラー、テクスチャ透過度、および出力済み VRM（ボーン・メッシュ・T ポーズ・不透明度アサーション）を自動チェック。
  - `spec`：1 つの JSON 定義ファイルから作成・プリセット・パラメータ・身長・配色・テクスチャ差し替え・保存・VRM 出力・監査まで一括実行。CLI では `--file` による JSON 入力と `--out-json` による構造化 JSON 出力にも対応。
- **MCP Server（`vrm-ctl mcp`）**：`stdio` 経由で **36 個の構造化ツール** と造形ガイドプロンプトを提供。マルチインスタンスの `pid` 指定に対応し、スクリーンショット・プリセット一覧・レビュー画像・リファレンス比較画像をネイティブ `image/png` で返却。

## ビルドとセットアップ

Rust ツールチェーンが必要です：

```bash
cargo build --release
```

ビルド出力先：
- **Windows**：`target\release\vrm-ctl.exe`
- **macOS**：`target/release/vrm-ctl`

以下のコマンドで VRoid Studio の検出状況とローカル環境を確認できます：

```bash
vrm-ctl doctor
```

## クイックスタート（CLI）

```bash
# 1. VRoid Studio を起動し、女性ベースモデルを新規作成（別ウィンドウ起動は --new-instance）
vrm-ctl launch --create female

# 2. 髪型プリセットの番号付きサムネイル一覧を作成し、番号指定で適用
vrm-ctl preset-sheet hair -c HairSet --limit 20 -o hair_presets.png
vrm-ctl apply-preset --area hair --category HairSet --index 15

# 3. 造形パラメータの検索・編集と身長調整（--file で JSON 入力も可）
vrm-ctl params face --search chin
vrm-ctl set --overdrive EyeScaleX=0.18 ChinRoundness=0.35
vrm-ctl set --file changes.json
vrm-ctl height 160

# 4. テクスチャのアンロック・入出力とカラー変更
vrm-ctl export-texture --slot Iris --unlock -o iris.png
vrm-ctl import-texture --slot Iris -i custom_iris.png
vrm-ctl set-color "colors/FaceSkin/MainColor=#FFF0E9"

# 5. 正投影レビューシート出力、2D 設定画との比較、VRM 1.0 エクスポート
vrm-ctl review --ortho -o review_ortho.png
vrm-ctl compare --ref ref_sheet.jpg --crop 0,0,700,2048 --view full_front -o compare.png
vrm-ctl export-vrm ./output/character.vrm --vrm-version 1

# 6. スタート画面の一時・無効な履歴をクリーンアップ
vrm-ctl clean-recents
```

## 宣言的ワークフロー（`spec`）

`vrm-ctl spec --file character.json`（必要に応じて `--quit-after`）でキャラクター構築の一連の工程をまとめて実行できます：

```json
{
  "source": { "create": "female" },
  "presets": [
    { "action": "apply", "preset_id": "face/EyeSet/6815d16be2f251ecf3dd6d1aa9615186f82f70a0.transferablegroup" },
    { "action": "clear_preset", "preset_id": "clothing/Tops/none" },
    { "action": "transparent_texture", "categories": ["InnerTop", "InnerBottom"], "verify": true }
  ],
  "params": [
    { "domain": "body", "changes": [{ "id": "body/WholeBody/003", "value": 0.20 }] },
    { "domain": "face", "changes": [{ "id": "EyeScaleX", "value": 0.12 }] }
  ],
  "height_cm": 158.0,
  "colors": {
    "colors/FaceSkin/MainColor": "#FFF0E9",
    "colors/BodySkin/MainColor": "#FFF0E9",
    "colors/Iris/RightEye": "#8EB8E0",
    "colors/Iris/LeftEye": "#F5B427"
  },
  "textures": [
    { "slot": "Iris", "path": "./custom_iris.png" }
  ],
  "save_vroid": { "path": "./output/character.vroid", "overwrite": true },
  "export_vrm": { "path": "./output/character.vrm", "version": 1 },
  "audit": {
    "assert_transparent": ["InnerTop", "InnerBottom"],
    "assert_vrm_opaque": ["Body"],
    "expected_height_cm": 158.0,
    "assert_vrm_t_pose": true
  }
}
```

## MCP 設定

macOS：

```json
{
  "mcpServers": {
    "vrm-ctl": {
      "command": "<path-to-vrm-ctl>/target/release/vrm-ctl",
      "args": ["mcp", "--auto-launch"]
    }
  }
}
```

Windows：

```json
{
  "mcpServers": {
    "vrm-ctl": {
      "command": "<path-to-vrm-ctl>\\target\\release\\vrm-ctl.exe",
      "args": ["mcp", "--auto-launch"]
    }
  }
}
```

## ライセンス

[Apache License 2.0](LICENSE) のもとで公開されています。商標に関する免責事項およびサードパーティ表記については [NOTICE](NOTICE) を参照してください。
