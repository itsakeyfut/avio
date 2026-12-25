# Installing avio

avio links against the FFmpeg libraries (libav*). Install FFmpeg's development files before you build
the crates.

```toml
[dependencies]
avio = "0.19"

# Or pick individual primitives, without the engine
ff-probe  = "0.19"
ff-decode = "0.19"
ff-encode = "0.19"
```

You need the development libraries of FFmpeg 7.x or 8.x.

## Installing FFmpeg

**Windows**, with [vcpkg](https://vcpkg.io/):

```powershell
vcpkg install "ffmpeg[avcodec,avformat,avfilter,swscale,swresample,drawtext]:x64-windows"
$env:VCPKG_ROOT = "C:\vcpkg"
```

The `drawtext` feature also builds freetype. The default configuration leaves freetype out, and
without it every text clip fails when its filter graph is built.

**macOS**:

```sh
brew install ffmpeg
```

**Linux** (Debian, Ubuntu):

```sh
sudo apt install libavcodec-dev libavformat-dev libavutil-dev libswscale-dev libswresample-dev
```

## Feature flags of `avio`

The editing engine (`Timeline`, `Clip`, `Editor`, `render`), reading media information, and analysis
are always available. The flags add the following:

| Feature | Default | Adds |
|---|:---:|---|
| `hwaccel` | on | Export with hardware encoders (NVENC, QSV, AMF, VideoToolbox, VA-API) |
| `preview` | | `TimelinePlayer` and the `Scene` types, for real-time playback |
| `serde` | | Serializing and deserializing the editing model with serde |
| `gpl` | | GPL-licensed codecs (libx264, libx265) |

If you only need the primitives, depend on the `ff-*` crates you use. Each has flags of its own
(`tokio`, `srt`, `render-gpu` and others), listed on its docs.rs page.

## Versions

Every crate in the workspace, `avio` and the `ff-*` crates, shares one version number, and they are
published together.

## Platforms

| Platform | Hardware acceleration |
|---|---|
| Windows | NVENC/NVDEC, QSV, AMF |
| macOS | VideoToolbox |
| Linux | VA-API, NVENC/NVDEC, QSV |

avio needs Rust 1.93.0 (edition 2024) or later.

## License

The crates are dual-licensed under MIT and Apache-2.0. FFmpeg itself is licensed under LGPL 2.1 or
later by default. Turning on the `gpl` feature lets you use GPL-licensed codecs.
