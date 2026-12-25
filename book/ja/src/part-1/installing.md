# avio のインストール

avio は FFmpeg のライブラリ（libav*）にリンクして動きます。クレートをビルドする前に、FFmpeg の開発用ファイルをインストールしておいてください。

```toml
[dependencies]
avio = "0.18"

# Or pick individual primitives, without the engine
ff-probe  = "0.18"
ff-decode = "0.18"
ff-encode = "0.18"
```

必要なのは FFmpeg 7.x または 8.x の開発用ライブラリです。

## FFmpeg のインストール

**Windows**（[vcpkg](https://vcpkg.io/) を使う場合）:

```powershell
vcpkg install "ffmpeg[avcodec,avformat,avfilter,swscale,swresample,drawtext]:x64-windows"
$env:VCPKG_ROOT = "C:\vcpkg"
```

`drawtext` を付けると freetype も一緒にビルドされます。標準の設定では freetype がビルドされないため、これを付けないとテキストクリップを使ったときにフィルタグラフの構築で必ず失敗します。

**macOS**:

```sh
brew install ffmpeg
```

**Linux**（Debian、Ubuntu）:

```sh
sudo apt install libavcodec-dev libavformat-dev libavutil-dev libswscale-dev libswresample-dev
```

## `avio` のフィーチャーフラグ

編集エンジン（`Timeline`、`Clip`、`Editor`、`render`）、メディア情報の取得、解析機能は常に使えます。フラグを指定すると、次の機能が追加されます。

| フィーチャー | 既定 | 追加される機能 |
|---|:---:|---|
| `hwaccel` | 有効 | ハードウェアエンコーダーを使った書き出し（NVENC、QSV、AMF、VideoToolbox、VA-API） |
| `preview` | | リアルタイム再生用の `TimelinePlayer` と `Scene` 型 |
| `serde` | | 編集モデルの serde によるシリアライズとデシリアライズ |
| `gpl` | | GPL ライセンスのコーデック（libx264、libx265） |

プリミティブだけを使う場合は、必要な `ff-*` クレートに直接依存してください。各クレートにも専用のフラグ（`tokio`、`srt`、`render-gpu` など）があり、詳しくはそれぞれの docs.rs に載っています。

## バージョン

ワークスペース内のクレート（`avio` と `ff-*`）はすべて同じバージョン番号を使い、まとめて公開しています。

## 対応プラットフォーム

| プラットフォーム | ハードウェアアクセラレーション |
|---|---|
| Windows | NVENC/NVDEC、QSV、AMF |
| macOS | VideoToolbox |
| Linux | VA-API、NVENC/NVDEC、QSV |

Rust は 1.93.0（edition 2024）以降が必要です。

## ライセンス

クレートは MIT と Apache-2.0 のデュアルライセンスです。FFmpeg 自体は標準で LGPL 2.1 以降のライセンスです。`gpl` フィーチャーを有効にすると、GPL ライセンスのコーデックを使えるようになります。
