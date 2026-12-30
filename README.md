> [!WARNING]
> **CERTIFIED AI SLOP — 100% Organic Neural Prompts Inside**
>
> This entire codebase was forged on pure enthusiasm, questionable amounts of coffee, and relentless AI prompting. Against all odds, it compiles in clean Rust with zero `clippy` warnings, ships as a tiny self-contained binary, and actually works. Use at your own risk — no warranties, no refunds.

# moeMusic

Minimalist cross-platform pure-Rust audio player, local library organizer, synchronized lyrics viewer, and modular BitTorrent/URL media client built with Rust (`egui` + `symphonia` + `cpal` + `librqbit`).

## Screenshots

<p align="center">
  <img src="docs/screenshots/player_view.png" alt="moeMusic Player View" width="850">
  <br>
  <sub>Player view with album art tinting, synchronized lyrics, translation, and modular visualizers</sub>
</p>

<p align="center">
  <img src="docs/screenshots/library_view.png" alt="moeMusic Library View" width="850">
  <br>
  <sub>Local library organizer with artist/album drill-down, tag editor, and audio specs</sub>
</p>

<p align="center">
  <img src="docs/screenshots/mini_player.png" alt="moeMusic Mini-Player Mode" width="850">
  <br>
  <sub>Compact always-on-top mini-player mode (Ctrl/Cmd+M)</sub>
</p>

## Features

- **Pure-Rust Audio Engine:** Gapless playback, equal-power track crossfade, smooth pause/resume, audio device hot-swap, and cubic Hermite resampling powered by `symphonia` + `cpal` (`FLAC`, `MP3`, `AAC`/`M4A`, `Ogg`/`Vorbis`, `Opus`, `WAV`).
- **Synchronized Lyrics & Translation:** Automatic local `.lrc` / embedded tags + `LRCLIB` lookup (synced-first with plain fallback), smooth scrolling, offset controls, one-click batch translation, and optional ambient backdrops (`NODES`, `SCAN`, `RAIN`).
- **Modular Visualizers & Album Art:** Real-time lock-free visualizers (`SCOPE`, `X-Y`, `MATRIX`, `RADIAL`, `LYRIC`, `TAPE`), cover tinting (`NORMAL`, `TINT`, `BRAILLE`, `ASCII`), and PNG quote **Share Cards**.
- **Local Library & Tagging:** Fast incremental scanner, `Artist/Album/Track` organizer with configurable `feat.` policy, built-in `EDIT TAGS` modal with Cover Art Archive lookup, and playback session restore.
- **Modular Desktop UI & Low Idle Overhead:** Four built-in themes (`Modular Dark`, `Phosphor CRT`, `Industrial Steel`, `Paper Light`), `TEXT` / `ASCII` / `PIXEL` button styles, compact Mini-Player (`Ctrl/Cmd+M`), `EN` / `RU` localization, runtime system CJK font fallback, sleep timer, and focus-aware frame pacing (<3% CPU in background, 0% idle).
- **Optional Media Client & OS Integration:** Magnet / `.torrent` album selector (`librqbit` with strictly enforced zero-upload / no-seeding mode), optional `yt-dlp`/`ffmpeg` support, native macOS Now Playing / Linux MPRIS2 (`souvlaki`), pure-Rust Discord Rich Presence, and a headless CLI companion (`moemusic`) with local IPC remote control.

## Requirements

- **Self-contained playback & library:** Audio decoding, local library scanning, tag editing, lyrics lookup, and BitTorrent transfers require **zero** external runtime dependencies.
- **Optional external tools:** `yt-dlp` and `ffmpeg` are only required if you use optional web URL downloads or container remuxing (can be detected from `PATH` or installed from `SETTINGS`).
- **Linux build libraries:**
  - Debian / Ubuntu: `sudo apt install libasound2-dev libdbus-1-dev pkg-config`
  - Arch Linux: `sudo pacman -S alsa-lib dbus pkgconf`

> [!NOTE]
> **macOS Gatekeeper:** Since release builds are ad-hoc signed rather than notarized with an Apple Developer certificate, macOS may quarantine the `.app` bundle on first download. Clear the quarantine attribute with:
> ```bash
> xattr -cr moeMusic.app
> ```

## Building from Source

Requires **Rust 1.88+** (edition `2024`).

```bash
# Build both `moemusic` (CLI) and `moemusic-gui` (desktop GUI)
cargo build --release --workspace

# Optional: assemble a native macOS app bundle at dist/moeMusic.app
./scripts/build_macos_app.sh
```

## CLI & Optional Integrations

`moeMusic` ships with a headless CLI companion (`moemusic`) that can play files directly or control a running `moemusic-gui` instance over local IPC:

```bash
moemusic status
moemusic toggle
moemusic play /path/to/album-or-track
moemusic scan
moemusic organize --dry-run
```

- **Discord Rich Presence (Optional):** Provide your own Discord Application ID in `SETTINGS -> SYSTEM INTEGRATION` to publish local "Listening to" presence over the local Discord IPC socket (pure Rust, zero external SDKs).

## Troubleshooting

- **macOS Gatekeeper / Quarantine:** If macOS blocks launching `moeMusic.app`, run `xattr -cr moeMusic.app` in Terminal.
- **macOS Optional Browser Cookies:** If you configure browser cookie import for `yt-dlp` (Safari / Orion), macOS TCC may require granting **Full Disk Access** to `moeMusic.app` (or your terminal) in *System Settings -> Privacy & Security -> Full Disk Access*.
- **Linux Wayland / Hyprland & PipeWire:** `moemusic-gui` sets Wayland `app_id` and MPRIS `dbus_name` to `moemusic` (matching `assets/moemusic.desktop`). Ensure PipeWire (`pipewire-alsa`) or ALSA is active for `cpal` output.

## Disclaimer

`moeMusic` is strictly a client tool for local audio playback, metadata management, public metadata/lyrics APIs (`LRCLIB`, `MusicBrainz` / `Cover Art Archive`), the standard BitTorrent protocol, and optional user-supplied tools (`yt-dlp`). It does not host, index, cache, or distribute any media files or copyrighted content, nor does it circumvent DRM. Users are solely responsible for complying with applicable laws in their jurisdiction.

## License & Credits

Licensed under the **GNU General Public License v3.0** — see [LICENSE](LICENSE) for full terms.

Crafted by **7angel**.
