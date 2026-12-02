# Lumen

A lightweight, clean, Apple-inspired MP3 & WAV music player built in Rust with `eframe`/`egui`, `rodio`, and `souvlaki`.

## Features
- **Clean 3-Column Desktop Layout:** Navigation & Playlists on the left, library views in the center, and Now Playing deck on the right.
- **Background Playback & MPRIS Integration:** Seamless track progression even when minimized, with full native desktop media widget support (KDE Plasma, GNOME, media keys).
- **Automatic Music Library & Organization:** Scans `~/Music` (with fallback to `./music`), supports browsing by Home, All Songs, Favorites, Artists, Albums, and custom playlists.
- **Embedded Cover Art & Live Lyrics:** Extracts album artwork directly from MP3 ID3 tags and optionally fetches synced/plain lyrics via LRCLIB.
- **Persistent State:** Automatically saves favorites, custom playlists, volume, and preferences locally in `~/Music/.lumen/`.
- **Multi-Language UI:** Switch seamlessly between English, German, Japanese, Spanish, French, and Russian in the Settings tab.
- **Full Unicode & CJK Support:** Renders Hiragana, Katakana, Kanji, Cyrillic, and crisp system typography.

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
