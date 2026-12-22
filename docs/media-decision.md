# Media engine decision

## Decision: `alhazen-core`

The brief's decision criterion is **binary size and dependency footprint**.
`alhazen-core` wins decisively on that criterion.

## Options evaluated

### `media-pp` (0.4.1)
A GStreamer-flavoured media pipeline **built on FFmpeg**, with GPU paths
(D3D11/D3D12/CUDA/Vulkan/Metal). Capable, but it links FFmpeg (or requires it at
build/runtime), pulling a large native dependency and its licensing surface into
the application. This directly conflicts with the lightweight, small-footprint
constraint.

### `alhazen-core` (0.9.1) — chosen
A native, UI-agnostic media engine. **Pure-Rust decoders** on all platforms plus
OS/GPU decoders where available (NVDEC / VA-API on Linux, loaded at runtime).
**No bundled FFmpeg, GStreamer, or browser engine.** FFmpeg is only an optional
last-resort backend discovered at runtime and run as a *separate process*
(`ffmpeg-cli`), so nothing is linked and its licence does not affect the app.

- Linux audio via `cpal` (`audio-output` feature, ALSA).
- Linux video: NVDEC and VA-API loaded at runtime; pure-Rust AV1/VP9/VP8/ProRes;
  H.264/HEVC via OS/GPU backends or the user's optional ffmpeg.
- Containers detected by content, not extension: MKV/WebM, MP4/MOV, MP3, AAC,
  FLAC, WAV, Ogg/Opus, MPEG-TS.
- API: `Player::open(Source, PlayerConfig)`, `play()`, `pause()`, `seek(Duration)`,
  `current_frame()`, `state()`, `position()`, `duration()`. There is no explicit
  `stop()`; playback ends via `PlayerEvent::Ended` or by dropping the player.

## Trade-off documented

- **Footprint**: alhazen-core keeps the default build pure-Rust and permissively
  licensed; media-pp would link FFmpeg. This is the deciding factor.
- **Codec coverage**: H.264/HEVC rely on OS/GPU backends (NVDEC/VA-API) or an
  optional user-installed ffmpeg, rather than a bundled FFmpeg. On a Linux
  desktop with VA-API/NVDEC this is transparent; on a machine with neither, the
  user can install ffmpeg for the fallback. This is an acceptable trade for the
  size/licensing win.
- **Maturity**: alhazen-core is pre-1.0 (0.9). Known gaps (DASH not playable,
  embedded subtitle tracks, HLS WebVTT) do not affect the local-file preview/
  playback feature set.

## Abstraction

The engine sits behind a `MediaPlayer` trait exposing only `open`, `play`,
`pause`, `seek`, `stop` (stop = pause + drop), so the engine can be swapped
without touching `ui` or `core`. `stop()` is implemented as pause-then-drop
because alhazen-core has no explicit stop.

## Build requirements

- Rust 1.92+ (workspace uses 1.95+).
- `nasm` on x86-64 for some decoders.
- ALSA headers (`libasound2-dev`) for audio output.
