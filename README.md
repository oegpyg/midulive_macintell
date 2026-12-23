<p align="center">
  <img src="docs/icon.png" width="128" height="128" alt="Midulive icon">
</p>

<h1 align="center">Midulive</h1>

<p align="center">
  <b>Go live everywhere at once. Native on macOS, light on your Mac.</b><br>
  A native alternative to OBS, written in Rust.
</p>

<p align="center">
  <a href="https://github.com/midudev/midulive/releases/latest"><b>Download for macOS</b></a>
  &nbsp;·&nbsp;
  <a href="docs/GUIDE.md">Guide</a>
  &nbsp;·&nbsp;
  <a href="docs/DEVELOPMENT.md">Build from source</a>
</p>

<p align="center">
  <img src="docs/screenshot.png" alt="Midulive with a horizontal and a vertical canvas, streaming to YouTube, Twitch, Kick and TikTok">
</p>

## Features

- **Multistream** to YouTube, Twitch, Kick, Instagram, TikTok, X, Facebook or any RTMP server. Encoded once, sent everywhere; a dropped destination reconnects on its own.
- **Horizontal and vertical at the same time**: a second 9:16 canvas with its own layout for TikTok, Instagram and YouTube Shorts.
- **Twitch and YouTube built in**: sign in and the stream key sets itself. Both chats in one panel, stream title and category without leaving the app, Twitch Enhanced Broadcasting.
- **Sources**: screen, window, camera, mic, images, video, text, countdowns, web pages and on-screen chat; choose a cut, fade, slide or horizontal wipe and set a duration for each source when showing or hiding it. The wipe reveals left-to-right when showing and hides right-to-left without moving the source. Scenes also support cut, fade and fade-to-black transitions.
- **Browser sources** can use WebKit by default or Chromium Embedded Framework (CEF) for pages that need Chromium's rendering. Choose the engine in the browser source properties. CEF is bundled with apps produced by `scripts/bundle.sh`; CEF browser subprocesses run with CEF's sandbox enabled.
- **Camera background removal** without a green screen, using Vision (and the Neural Engine on Apple Silicon).
- **Recording** to MP4 straight from the stream, no second encode. The file stays playable even if your Mac loses power. Instant replay keeps a configurable recent segment and adds it to the active scene as a video source. Toggle **Replay buffer** in the controls panel or **Settings → Recording → Instant replay** without stopping the stream or recording; the choice is saved. You can also change its duration (1–60 seconds) while live: the segment closes at the next keyframe after reaching the new duration. Re-enabling starts a fresh buffer and does not delete saved clips.
- **Built for long streams**: adaptive bitrate when your upload struggles, and cameras, mics and captures that recover by themselves.
- **Updates itself**: when a new version is out, an **Update** button shows up in the title bar. One click downloads it, checks it's signed and notarized, and restarts Midulive on it, showing what's new since the version you had. Never in the middle of a stream.
- In **English and Spanish**.

### Save highlights

Regular recordings are named `PadelGuarani YYYY-MM-DD HH-MM-SS.mp4`; a numeric suffix avoids overwriting an existing file.

Enable **Replay buffer**, then start streaming or recording. Once a segment is ready, click **Save highlight** (**Guardar repetición** in Spanish) in the top bar or **Controls** to keep it permanently in the recordings folder as `PadelGuarani Highlight … .mp4`, without changing the current scene. Each click saves a separate file; rotating or disabling the buffer does not delete these clips. Recording, replay and highlight saves show a brief, clickable confirmation in the bottom status bar instead of covering the preview; click it to reveal the file in Finder. Errors still show a notification. Later, add the saved clips as video sources to a summary scene. **Replay** remains a separate action that saves a clip and adds or updates the replay source in the active scene.

New replay sources loop automatically. To disable this, open the replay source's properties and turn off **Playback → Loop** (**Reproducción → Repetir en bucle**). Replacing the clip with another replay preserves the loop and mute settings.

While a replay source is visible, a red **REPLAY** badge appears at the top-right of its video in both preview and program output (stream/recording). The badge follows the video's position, size and opacity and disappears with the source; saved highlight files are not modified.

Video sources (including replays) offer **Playback speed** in their properties: 0.25×, 0.5×, 0.75×, 1×, 1.25×, 1.5× and 2×. Changes apply at the current playback position; audio stays synchronized but its pitch changes with the speed. New videos default to 1×, and updating a replay keeps its selected speed. Sources using the same video file share playback and use the fastest selected speed.

Countdown source properties include **When finished → Go to scene** (**Acción al terminar → Ir a escena**). Select a destination to switch scenes automatically once the visible countdown in the active scene reaches zero, using the configured scene transition. The default is **No action**. Paused, reset or hidden countdowns do not trigger a switch. If several finish together, the first eligible source in scene order wins; deleted destinations are logged and ignored.

Drag scenes up or down in the **Scenes** list to reorder them. The active scene stays unchanged; the saved order also determines scene-number shortcuts and next/previous navigation. Reordering supports undo and redo.

## Light by design

Midulive vs OBS Studio, streaming the same scene (4K screen, 4K camera, microphone and a web overlay):

|                    | Midulive     | OBS Studio 33 | Midulive uses |
| ------------------ | ------------ | ------------- | ------------- |
| CPU (one core)     | **27 %**     | 37 %          | 27 % less     |
| Memory             | **659 MB**   | 1,579 MB      | 58 % less     |
| GPU time           | **73 ms/s**  | 120 ms/s      | 39 % less     |
| Threads            | **46**       | 131           | 65 % less     |

<sub>Apple M4 Max. H.264 1080p30 at 6000 kbps CBR, hardware encoder, to a local RTMP server; average of 60 s. OBS Studio 33.0.3 with the OpenGL renderer; web overlay processes included.</sub>

Video never touches the CPU: capture, compositing (Metal), preview and hardware encoding (VideoToolbox) share the same GPU buffers. When nothing on screen changes, nothing is redrawn. No Electron, no Chromium, no ffmpeg.

## Install

With [Homebrew](https://brew.sh):

```sh
brew install --cask midudev/tap/midulive
```

Or by hand:

1. Download the latest `Midulive-…-macos-arm64.zip` from [Releases](https://github.com/midudev/midulive/releases/latest).
2. Unzip it and move **Midulive** to Applications.
3. Open it, add your stream keys in **Settings → Stream** (`⌘,`) and hold **Start Streaming**.

Requires macOS 14 or later on Apple Silicon.

## Build from source

```sh
git clone https://github.com/midudev/midulive && cd midulive
cargo run --release
```

On an Intel Mac running macOS 14 or later, this builds for the Mac's native `x86_64` architecture. The downloadable release above is currently Apple Silicon only. Camera background removal uses Vision but does not have access to an Apple Neural Engine on Intel Macs.

Signing in to Twitch or YouTube needs your own app credentials in `.env.local`: see [Development](docs/DEVELOPMENT.md#platform-credentials).

## Thanks

To [OBS Studio](https://obsproject.com) and everyone who has built it over the years. For more than a decade they have made live streaming free and open for everyone, and their work is the bar every streaming app is measured against. Midulive is an independent project that shares no code with OBS Studio, but it owes a lot to the path they opened. Thank you.

## License

Midulive is free software under the [GNU GPL v3](LICENSE), with two [additional terms](NOTICE.md):

- **Credit**: anything built from Midulive must say *"Based on Midulive by midudev"* in its About window.
- **Name and icon**: forks need their own name and icon. See [TRADEMARKS.md](TRADEMARKS.md).

Third-party notices are in [THIRD_PARTY_LICENSES.md](THIRD_PARTY_LICENSES.md); bundled Chromium/CEF attributions are in `CEF-CREDITS.html` inside the app. Platform logos are trademarks of their owners.
