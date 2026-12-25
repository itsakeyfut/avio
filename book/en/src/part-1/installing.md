# Installing avio

avio links against the FFmpeg libraries (libav*), so FFmpeg's development files have to be installed
before the crates build.

```toml
[dependencies]
avio = "0.18"

# Or pick individual primitives, without the engine
ff-probe  = "0.18"
ff-decode = "0.18"
ff-encode = "0.18"
```

FFmpeg 7.x or 8.x development libraries must be installed on your system.

## FFmpeg

**Windows**, with [vcpkg](https://vcpkg.io/):

```powershell
vcpkg install "ffmpeg[avcodec,avformat,avfilter,swscale,swresample,drawtext]:x64-windows"
$env:VCPKG_ROOT = "C:\vcpkg"
```

The `drawtext` feature adds freetype, which the default triplet does not build; without it every text
clip fails when its filter graph is built.

**macOS**:

```sh
brew install ffmpeg
```

**Linux** (Debian, Ubuntu):

```sh
sudo apt install libavcodec-dev libavformat-dev libavutil-dev libswscale-dev libswresample-dev
```

## Feature flags of `avio`

The editing engine (`Timeline`, `Clip`, `Editor`, `render`), probing and analysis are always present.
The flags add opt-in capabilities:

| Feature | Default | Enables |
|---|:---:|---|
| `hwaccel` | yes | Hardware-accelerated export (NVENC, QSV, AMF, VideoToolbox, VA-API) |
| `preview` | | The real-time `TimelinePlayer` and `Scene` types |
| `serde` | | serde (de)serialization of the editing model |
| `gpl` | | GPL-only codecs (libx264, libx265) |

For work with the primitives alone, depend on the `ff-*` crate directly; each carries its own flags
(`tokio`, `srt`, `render-gpu` and others), listed on its docs.rs page.

## Versioning

All crates in the workspace, `avio` and the `ff-*` family, share one version and are published
together. Their version numbers move in lockstep.

## Platforms

| Platform | Hardware acceleration |
|---|---|
| Windows | NVENC/NVDEC, QSV, AMF |
| macOS | VideoToolbox |
| Linux | VA-API, NVENC/NVDEC, QSV |

The minimum supported Rust version is 1.93.0 (edition 2024).

## Licence

The crates are dual-licensed under MIT or Apache-2.0. FFmpeg itself is LGPL 2.1 or later by default; the
`gpl` feature enables GPL-licensed codecs.
