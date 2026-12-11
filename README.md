# Lumen

A lightweight, clean, Apple-inspired music player built in Rust with `eframe`/`egui`, `rodio`, and `souvlaki`.

## Features
- **Clean 3-Column Desktop Layout:** Navigation & custom playlists on the left, library & settings in the center, and Now Playing + live lyrics on the right.
- **Themes & Customizable Backgrounds:** Switch between **Liquid Glass**, **Apple Light**, and **Dark Black** (including cozy floating panels), choose background presets or custom hex colors, load custom background images, and override styles via `~/.lumen` / `~/Music/.lumen/theme.css` and `hooks.js`.
- **Playback, Shuffle & MPRIS Integration:** Includes play/pause, previous/next, repeat modes, **shuffle**, volume control, seamless background track progression, and native media widget / media key support.
- **Music Library & Artist Profile Pictures:** Scans `~/Music` (with fallback to `./music`) for `MP3`, `WAV`, `FLAC`, and `OGG` files, supports Home, All Songs, Favorites, Artists, Albums, and custom playlists, and fetches/caches online artist profile pictures (`~/Music/.lumen/avatars/`).
- **Embedded Cover Art & Synced Lyrics:** Extracts MP3 ID3 cover art and fetches synced/plain lyrics via LRCLIB with track version detection (e.g., Original vs. Radio Edit).
- **Persistent State:** Automatically saves favorites, custom playlists, shuffle/volume settings, theme/background preferences, and UI language locally in `~/Music/.lumen/`.
- **Linux Wayland Icon & Desktop Entry:** Sets the `lumen` Wayland `app_id` and automatically installs `lumen.png` + `lumen.desktop` under `~/.local/share/`.
- **Multi-Language UI & Full Unicode/CJK Support:** Switch between English, German, Japanese, Spanish, French, and Russian, with support for Hiragana, Katakana, Kanji, Cyrillic, and crisp system typography.
- **Creator Channel:** [Lumen on YouTube](https://www.youtube.com/channel/UC2OYrpS4BPRpqKoXeWTAAmg)

---

## System Dependencies

Before compiling from source, install the Rust toolchain (`rustup` / `cargo`) and the required native system libraries for audio (ALSA), D-Bus (MPRIS media controls), and windowing (Wayland / X11 / OpenGL).

### Fedora / RHEL
```bash
sudo dnf install -y \
  alsa-lib-devel \
  dbus-devel \
  pkgconf-pkg-config \
  libxkbcommon-devel \
  wayland-devel \
  libX11-devel \
  libXcursor-devel \
  libXrandr-devel \
  libXi-devel \
  mesa-libGL-devel \
  google-noto-sans-cjk-ttc-fonts \
  rsms-inter-fonts
