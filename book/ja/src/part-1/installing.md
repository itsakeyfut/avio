# avio のインストール

avio は FFmpeg のライブラリ（libav*）にリンクするため、クレートをビルドする前に FFmpeg の開発用ファイルを入れておく必要があります。

```toml
[dependencies]
avio = "0.18"

# Or pick individual primitives, without the engine
ff-probe  = "0.18"
ff-decode = "0.18"
ff-encode = "0.18"
```

FFmpeg 7.x または 8.x の開発用ライブラリがシステムに入っている必要があります。

## FFmpeg

**Windows**（[vcpkg](https://vcpkg.io/) を使う場合）:

```powershell
vcpkg install "ffmpeg[avcodec,avformat,avfilter,swscale,swresample,drawtext]:x64-windows"
$env:VCPKG_ROOT = "C:\vcpkg"
```

`drawtext` フィーチャーは freetype を加えます。既定のトリプレットは freetype をビルドしないので、これがないとテキストクリップはすべてフィルタグラフの構築時に失敗します。

**macOS**:

```sh
brew install ffmpeg
```

**Linux**（Debian、Ubuntu）:

```sh
sudo apt install libavcodec-dev libavformat-dev libavutil-dev libswscale-dev libswresample-dev
```

## `avio` のフィーチャーフラグ

編集エンジン（`Timeline`、`Clip`、`Editor`、`render`）、プローブ、解析は常に含まれます。フラグは追加の機能を有効にします。

| フィーチャー | 既定 | 有効になるもの |
|---|:---:|---|
| `hwaccel` | 有効 | ハードウェアアクセラレーションによる書き出し（NVENC、QSV、AMF、VideoToolbox、VA-API） |
| `preview` | | リアルタイムの `TimelinePlayer` と `Scene` 型 |
| `serde` | | 編集モデルの serde による（デ）シリアライズ |
| `gpl` | | GPL のみのコーデック（libx264、libx265） |

プリミティブだけを使う場合は、`ff-*` クレートに直接依存してください。各クレートには独自のフラグ（`tokio`、`srt`、`render-gpu` など）があり、それぞれの docs.rs ページに載っています。

## バージョン

ワークスペースのすべてのクレート（`avio` と `ff-*` 群）は一つのバージョンを共有し、まとめて公開されます。バージョン番号はそろって動きます。

## プラットフォーム

| プラットフォーム | ハードウェアアクセラレーション |
|---|---|
| Windows | NVENC/NVDEC、QSV、AMF |
| macOS | VideoToolbox |
| Linux | VA-API、NVENC/NVDEC、QSV |

対応する Rust の最低バージョンは 1.93.0（edition 2024）です。

## ライセンス

クレートは MIT と Apache-2.0 のデュアルライセンスです。FFmpeg 自体は既定で LGPL 2.1 以降で、`gpl` フィーチャーを使うと GPL ライセンスのコーデックが有効になります。
