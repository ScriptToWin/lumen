use boa_engine::{Context as JsContext, Source as JsSource};
use eframe::egui::{self, Color32, ColorImage, FontId, Rounding, Sense, Stroke, TextureHandle, TextureOptions, Vec2};
use id3::TagLike;
use regex::Regex;
use rodio::{Decoder, OutputStreamHandle, Sink, Source};
use souvlaki::{MediaControlEvent, MediaControls, MediaMetadata, MediaPlayback, PlatformConfig};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::env;
use std::fs::{self, File};
use std::io::{BufReader, Read};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

pub const CREATOR_YT_URL: &str = "https://www.youtube.com/channel/UC2OYrpS4BPRpqKoXeWTAAmg";

pub type PathList = Vec<PathBuf>;
pub type FavoriteSet = BTreeSet<PathBuf>;
pub type CustomPlaylistMap = BTreeMap<String, PathList>;

// ─────────────────────────────────────────────────────────────────────────────
// MODELS
// ─────────────────────────────────────────────────────────────────────────────

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Language {
    English,
    German,
    Japanese,
    Spanish,
    French,
    Russian,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ThemeMode {
    LiquidGlass,
    AppleLight,
    DarkBlack,
    MidnightPurple,
    NordFrost,
    EmeraldForest,
    SunsetAmber,
    CyberNeon,
    RoseGold,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum BackgroundPreset {
    ObsidianAura,
    AuroraNight,
    AppleFrost,
    PureBlack,
    CustomHex,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum RepeatMode {
    Off,
    All,
    One,
}

#[derive(Clone, PartialEq, Eq)]
pub enum ActiveTab {
    Home,
    AllSongs,
    Favorites,
    Artists,
    ArtistDetail(String),
    Albums,
    AlbumDetail(String),
    FolderPlaylist(String),
    CustomPlaylist(String),
    Settings,
}

#[derive(Clone, Debug)]
pub struct LyricLine {
    pub time_secs: f32,
    pub text: String,
}

#[derive(Clone, Debug, Default)]
pub struct LyricsData {
    pub lines: Vec<LyricLine>,
    pub plain_text: String,
    pub is_synced: bool,
    pub detected_version: String,
    pub duration_note: String,
}

#[derive(Clone, Debug, Default)]
pub struct ListeningStats {
    pub total_listening_secs: f64,
    pub play_counts: HashMap<PathBuf, u32>,
}

impl ListeningStats {
    pub fn format_all_time(&self) -> String {
        let total = self.total_listening_secs.max(0.0) as u64;
        let hours = total / 3600;
        let mins = (total % 3600) / 60;
        let secs = total % 60;
        if hours > 0 {
            format!("{}h {}m", hours, mins)
        } else {
            format!("{}m {:02}s", mins, secs)
        }
    }
}

#[derive(Clone)]
pub struct CustomCssTheme {
    pub bg_color: Option<Color32>,
    pub panel_color: Option<Color32>,
    pub accent_color: Option<Color32>,
    pub text_color: Option<Color32>,
    pub glass_alpha: u8,
    pub corner_radius: f32,
}

impl Default for CustomCssTheme {
    fn default() -> Self {
        Self {
            bg_color: None,
            panel_color: None,
            accent_color: None,
            text_color: None,
            glass_alpha: 150,
            corner_radius: 16.0,
        }
    }
}

#[derive(Clone)]
pub struct Track {
    pub title: String,
    pub artist: String,
    pub album: String,
    pub folder_playlist: String,
    pub extension: String,
    pub path: PathBuf,
    pub accent_color: Color32,
    pub cover: Option<TextureHandle>,
    pub duration: Option<Duration>,
}

pub struct DownloadedAvatar {
    pub artist: String,
    pub rgba: Vec<u8>,
    pub width: usize,
    pub height: usize,
}

pub fn format_time(secs: f32) -> String {
    let total_secs = secs.max(0.0) as u64;
    format!("{:02}:{:02}", total_secs / 60, total_secs % 60)
}

pub fn parse_hex_color(hex: &str) -> Option<Color32> {
    let h = hex.trim().trim_start_matches('#');
    if h.len() == 6 {
        let r = u8::from_str_radix(&h[0..2], 16).ok()?;
        let g = u8::from_str_radix(&h[2..4], 16).ok()?;
        let b = u8::from_str_radix(&h[4..6], 16).ok()?;
        Some(Color32::from_rgb(r, g, b))
    } else {
        None
    }
}

pub fn draw_artwork(
    ui: &mut egui::Ui,
    size: f32,
    color: Color32,
    cover: Option<&TextureHandle>,
    is_active: bool,
) {
    let (rect, _) = ui.allocate_exact_size(Vec2::splat(size), Sense::hover());
    let painter = ui.painter();
    let rounding = Rounding::same(size * 0.18);
    if let Some(tex) = cover {
        painter.image(
            tex.id(),
            rect,
            egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
            Color32::WHITE,
        );
        painter.rect_stroke(
            rect,
            rounding,
            Stroke::new(1.0_f32, Color32::from_rgba_unmultiplied(255, 255, 255, 50)),
        );
    } else {
        painter.rect_filled(rect, rounding, color);
        let icon_text = if is_active { "ılı" } else { "♪" };
        painter.text(
            rect.center(),
            egui::Align2::CENTER_CENTER,
            icon_text,
            FontId::proportional(size * 0.44),
            Color32::WHITE,
        );
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// AUDIO ENGINE
// ─────────────────────────────────────────────────────────────────────────────

pub struct AudioEngine {
    pub tracks: Vec<Track>,
    pub current_track: Option<usize>,
    pub is_playing: bool,
    pub volume: f32,
    pub repeat_mode: RepeatMode,
    pub shuffle_enabled: bool,
    pub active_queue: Vec<usize>,
    pub playback_position: f32,
    pub track_duration: f32,
    pub playback_start_instant: Option<Instant>,
    pub stream_handle: OutputStreamHandle,
    pub sink: Option<Sink>,
    pub controls: Option<MediaControls>,
    pub stats: Arc<Mutex<ListeningStats>>,
}

impl AudioEngine {
    pub fn perceived_volume(&self) -> f32 {
        (self.volume * self.volume).clamp(0.0, 1.0)
    }

    pub fn flush_listening_time(&mut self) {
        if self.is_playing {
            if let Some(start) = self.playback_start_instant {
                let elapsed = start.elapsed().as_secs_f64();
                if elapsed > 0.0 {
                    self.playback_position += elapsed as f32;
                    self.playback_start_instant = Some(Instant::now());
                    if let Ok(mut st) = self.stats.lock() {
                        st.total_listening_secs += elapsed;
                    }
                }
            }
        }
    }

    pub fn current_position_secs(&self) -> f32 {
        let mut pos = self.playback_position;
        if self.is_playing {
            if let Some(start) = self.playback_start_instant {
                pos += start.elapsed().as_secs_f32();
            }
        }
        pos.clamp(0.0, self.track_duration.max(0.01))
    }

    fn record_play(&self, path: &PathBuf) {
        if let Ok(mut st) = self.stats.lock() {
            let entry = st.play_counts.entry(path.clone()).or_insert(0);
            *entry = entry.saturating_add(1);
        }
    }

    pub fn update_mpris(&mut self) {
        let Some(controls) = &mut self.controls else {
            return;
        };

        if let Some(idx) = self.current_track {
            if let Some(track) = self.tracks.get(idx) {
                let dur = if self.track_duration > 0.0 {
                    Some(Duration::from_secs_f32(self.track_duration))
                } else {
                    track.duration
                };

                let _ = controls.set_metadata(MediaMetadata {
                    title: Some(&track.title),
                    artist: Some(&track.artist),
                    album: Some(&track.album),
                    duration: dur,
                    cover_url: None,
                });

                let playback = if self.is_playing {
                    MediaPlayback::Playing { progress: None }
                } else {
                    MediaPlayback::Paused { progress: None }
                };
                let _ = controls.set_playback(playback);
                return;
            }
        }
        let _ = controls.set_playback(MediaPlayback::Stopped);
    }

    pub fn play_track_from_position(&mut self, index: usize, start_secs: f32) {
        if index >= self.tracks.len() {
            return;
        }

        self.flush_listening_time();

        if let Some(old_sink) = self.sink.take() {
            old_sink.stop();
        }

        let track_path = self.tracks[index].path.clone();

        if let Ok(file) = File::open(&track_path) {
            if let Ok(decoder) = Decoder::new(BufReader::new(file)) {
                if let Some(dur) = decoder.total_duration() {
                    self.track_duration = dur.as_secs_f32();
                    self.tracks[index].duration = Some(dur);
                } else if let Some(cached) = self.tracks[index].duration {
                    self.track_duration = cached.as_secs_f32();
                } else {
                    self.track_duration = 0.0;
                }

                let skip = Duration::from_secs_f32(start_secs.max(0.0));
                let skipped_source = decoder.skip_duration(skip);

                if let Ok(new_sink) = Sink::try_new(&self.stream_handle) {
                    new_sink.set_volume(self.perceived_volume());
                    new_sink.append(skipped_source);
                    new_sink.play();
                    self.sink = Some(new_sink);
                    self.current_track = Some(index);
                    self.is_playing = true;
                    self.playback_position = start_secs;
                    self.playback_start_instant = Some(Instant::now());
                    if start_secs <= 0.5 {
                        self.record_play(&track_path);
                    }
                    self.update_mpris();
                }
            }
        }
    }

    pub fn play_track(&mut self, index: usize) {
        self.play_track_from_position(index, 0.0);
    }

    pub fn toggle_play_pause(&mut self) {
        if self.is_playing {
            self.pause();
        } else {
            self.resume();
        }
    }

    pub fn pause(&mut self) {
        if self.is_playing {
            self.flush_listening_time();
            if let Some(sink) = &self.sink {
                sink.pause();
            }
            self.is_playing = false;
            self.playback_start_instant = None;
            self.update_mpris();
        }
    }

    pub fn resume(&mut self) {
        if !self.is_playing {
            if let Some(sink) = &self.sink {
                sink.play();
                self.is_playing = true;
                self.playback_start_instant = Some(Instant::now());
                self.update_mpris();
            } else if !self.tracks.is_empty() {
                let first = self.active_queue.first().copied().unwrap_or(0);
                self.play_track(first);
            }
        }
    }

    pub fn next_track(&mut self) {
        if self.active_queue.is_empty() {
            return;
        }
        let pos = self
            .current_track
            .and_then(|curr| self.active_queue.iter().position(|&i| i == curr))
            .unwrap_or(0);
        let next_pos = (pos + 1) % self.active_queue.len();
        self.play_track(self.active_queue[next_pos]);
    }

    pub fn prev_track(&mut self) {
        if self.active_queue.is_empty() {
            return;
        }
        let pos = self
            .current_track
            .and_then(|curr| self.active_queue.iter().position(|&i| i == curr))
            .unwrap_or(0);
        let prev_pos = if pos == 0 {
            self.active_queue.len() - 1
        } else {
            pos - 1
        };
        self.play_track(self.active_queue[prev_pos]);
    }

    pub fn handle_track_finished(&mut self) {
        self.flush_listening_time();
        self.playback_start_instant = None;

        if self.active_queue.is_empty() {
            self.is_playing = false;
            self.update_mpris();
            return;
        }

        let current_queue_pos = self
            .current_track
            .and_then(|curr| self.active_queue.iter().position(|&i| i == curr));

        match self.repeat_mode {
            RepeatMode::One => {
                if let Some(idx) = self.current_track {
                    self.play_track(idx);
                }
            }
            RepeatMode::All => {
                if let Some(pos) = current_queue_pos {
                    let next_pos = (pos + 1) % self.active_queue.len();
                    self.play_track(self.active_queue[next_pos]);
                } else {
                    self.play_track(self.active_queue[0]);
                }
            }
            RepeatMode::Off => {
                if let Some(pos) = current_queue_pos {
                    if pos + 1 < self.active_queue.len() {
                        self.play_track(self.active_queue[pos + 1]);
                    } else {
                        self.is_playing = false;
                        self.playback_position = self.track_duration;
                        self.update_mpris();
                    }
                } else {
                    self.play_track(self.active_queue[0]);
                }
            }
        }
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// LYRICS
// ─────────────────────────────────────────────────────────────────────────────

pub fn detect_track_version(title: &str) -> String {
    let lower = title.to_lowercase();
    if lower.contains("radio edit") || lower.contains("radio version") || lower.contains("(radio)") {
        "Radio Edit".to_string()
    } else if lower.contains("extended") || lower.contains("club mix") {
        "Extended".to_string()
    } else if lower.contains("clean") {
        "Clean Version".to_string()
    } else if lower.contains("explicit") {
        "Explicit".to_string()
    } else if lower.contains("remix") {
        "Remix".to_string()
    } else if lower.contains("acoustic") {
        "Acoustic".to_string()
    } else if lower.contains("live") {
        "Live".to_string()
    } else if lower.contains("instrumental") {
        "Instrumental".to_string()
    } else if lower.contains("remaster") {
        "Remastered".to_string()
    } else {
        "Original".to_string()
    }
}

pub fn strip_version_tags(title: &str) -> String {
    let re = Regex::new(
        r"(?i)\s*[\(\[](radio edit|radio version|radio|extended|club mix|original|clean|explicit|remastered|remaster|remix|acoustic|live|instrumental)[\)\]]",
    )
    .unwrap();
    re.replace_all(title, "").trim().to_string()
}

pub fn parse_lrc(lrc_raw: &str) -> Vec<LyricLine> {
    let re = Regex::new(r"\[(\d{1,2}):(\d{2})(?:\.(\d{1,3}))?\]").unwrap();
    let mut lines = Vec::new();

    for raw_line in lrc_raw.lines() {
        let mut timestamps = Vec::new();
        for cap in re.captures_iter(raw_line) {
            let mins: f32 = cap[1].parse().unwrap_or(0.0);
            let secs: f32 = cap[2].parse().unwrap_or(0.0);
            let frac: f32 = if let Some(m) = cap.get(3) {
                let s = m.as_str();
                let val: f32 = s.parse().unwrap_or(0.0);
                if s.len() == 3 {
                    val / 1000.0
                } else {
                    val / 100.0
                }
            } else {
                0.0
            };
            timestamps.push(mins * 60.0 + secs + frac);
        }

        let text = re.replace_all(raw_line, "").trim().to_string();
        if !timestamps.is_empty() {
            for ts in timestamps {
                lines.push(LyricLine {
                    time_secs: ts,
                    text: if text.is_empty() {
                        "♪".to_string()
                    } else {
                        text.clone()
                    },
                });
            }
        }
    }
    lines.sort_by(|a, b| {
        a.time_secs
            .partial_cmp(&b.time_secs)
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    lines
}

pub fn spawn_lyrics_fetch(
    lyrics_arc: Arc<Mutex<LyricsData>>,
    artist: String,
    title: String,
    duration: f32,
    loading_msg: String,
    not_found_msg: String,
) {
    let detected_version = detect_track_version(&title);
    let clean_title = strip_version_tags(&title);
    let dur_label = if duration > 0.0 {
        format!("len {}", format_time(duration))
    } else {
        String::new()
    };

    if let Ok(mut l) = lyrics_arc.lock() {
        *l = LyricsData {
            lines: Vec::new(),
            plain_text: loading_msg,
            is_synced: false,
            detected_version: detected_version.clone(),
            duration_note: dur_label.clone(),
        };
    }

    std::thread::spawn(move || {
        let agent = ureq::AgentBuilder::new()
            .timeout(Duration::from_secs(5))
            .build();

        let mut best_synced: Option<String> = None;
        let mut best_plain: Option<String> = None;
        let mut matched_version_label = detected_version.clone();
        let mut matched_dur_note = dur_label;

        if duration > 5.0 {
            for candidate_title in [&title, &clean_title] {
                if best_synced.is_some() {
                    break;
                }
                let url = format!(
                    "https://lrclib.net/api/get?artist_name={}&track_name={}&duration={}",
                    urlencoding::encode(&artist),
                    urlencoding::encode(candidate_title),
                    duration.round() as u32
                );
                if let Ok(resp) = agent.get(&url).call() {
                    if let Ok(json) = resp.into_json::<serde_json::Value>() {
                        let api_dur = json.get("duration").and_then(|v| v.as_f64()).unwrap_or(0.0) as f32;
                        if api_dur > 0.0 && (api_dur - duration).abs() <= 6.0 {
                            matched_dur_note = format!(
                                "{} / {} (✓)",
                                format_time(duration),
                                format_time(api_dur)
                            );
                            if let Some(synced) = json.get("syncedLyrics").and_then(|v| v.as_str()) {
                                if !synced.trim().is_empty() {
                                    best_synced = Some(synced.to_string());
                                }
                            }
                            if best_plain.is_none() {
                                if let Some(plain) = json.get("plainLyrics").and_then(|v| v.as_str()) {
                                    if !plain.trim().is_empty() {
                                        best_plain = Some(plain.to_string());
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }

        if best_synced.is_none() {
            let search_url = format!(
                "https://lrclib.net/api/search?q={}",
                urlencoding::encode(&format!("{} {}", artist, clean_title))
            );
            if let Ok(resp2) = agent.get(&search_url).call() {
                if let Ok(arr) = resp2.into_json::<Vec<serde_json::Value>>() {
                    let mut best_score = f32::MAX;
                    for item in &arr {
                        let item_name = item.get("trackName").and_then(|v| v.as_str()).unwrap_or("");
                        let item_dur = item.get("duration").and_then(|v| v.as_f64()).unwrap_or(0.0) as f32;
                        let has_synced = item
                            .get("syncedLyrics")
                            .and_then(|v| v.as_str())
                            .map(|s| !s.trim().is_empty())
                            .unwrap_or(false);

                        let dur_diff = if duration > 5.0 && item_dur > 0.0 {
                            (item_dur - duration).abs()
                        } else {
                            15.0
                        };

                        let item_ver = detect_track_version(item_name);
                        let edition_mismatch = item_ver != detected_version;

                        let mut score = dur_diff * 2.5;
                        if dur_diff > 7.0 {
                            score += 80.0;
                        }
                        if edition_mismatch {
                            score += 35.0;
                        }
                        if !has_synced {
                            score += 45.0;
                        }

                        if score < best_score {
                            best_score = score;
                            if duration > 5.0 && item_dur > 0.0 {
                                matched_dur_note = if dur_diff <= 6.0 {
                                    format!("{} / {} (✓)", format_time(duration), format_time(item_dur))
                                } else {
                                    format!(
                                        "{} vs {} (Δ {}s)",
                                        format_time(duration),
                                        format_time(item_dur),
                                        dur_diff.round() as u32
                                    )
                                };
                            }
                            if item_ver != "Original" && matched_version_label == "Original" && dur_diff < 5.0 {
                                matched_version_label = format!("{} (Synced)", item_ver);
                            }
                            if has_synced {
                                best_synced = item
                                    .get("syncedLyrics")
                                    .and_then(|v| v.as_str())
                                    .map(|s| s.to_string());
                            }
                            if let Some(plain) = item.get("plainLyrics").and_then(|v| v.as_str()) {
                                if !plain.trim().is_empty() {
                                    best_plain = Some(plain.to_string());
                                }
                            }
                        }
                    }
                }
            }
        }

        let mut final_data = LyricsData {
            lines: Vec::new(),
            plain_text: not_found_msg,
            is_synced: false,
            detected_version: matched_version_label,
            duration_note: matched_dur_note,
        };

        if let Some(synced) = best_synced {
            let parsed = parse_lrc(&synced);
            if !parsed.is_empty() {
                final_data.lines = parsed;
                final_data.is_synced = true;
            } else {
                final_data.plain_text = synced;
            }
        } else if let Some(plain) = best_plain {
            final_data.plain_text = plain;
        }

        if let Ok(mut l) = lyrics_arc.lock() {
            *l = final_data;
        }
    });
}

// ─────────────────────────────────────────────────────────────────────────────
// STORAGE & ASSETS
// ─────────────────────────────────────────────────────────────────────────────

pub fn resolve_music_dir() -> PathBuf {
    if let Ok(home) = env::var("HOME") {
        let user_music = PathBuf::from(home).join("Music");
        if user_music.exists() {
            return user_music;
        }
    }
    let local_music = PathBuf::from("./music");
    if !local_music.exists() {
        let _ = fs::create_dir_all(&local_music);
    }
    local_music
}

pub fn config_dir(music_dir: &Path) -> PathBuf {
    let dir = music_dir.join(".lumen");
    let _ = fs::create_dir_all(&dir);
    let _ = fs::create_dir_all(dir.join("avatars"));
    dir
}

pub fn ensure_external_assets(music_dir: &Path) {
    let dir = config_dir(music_dir);
    let css_path = dir.join("theme.css");
    if !css_path.exists() {
        let default_css = r#"/* Lumen Custom CSS Theme Override */
:root {
  --bg-color: #0b0d13;
  --panel-color: #141824;
  --accent-color: #fa2d48;
  --text-color: #f5f5f7;
  --glass-alpha: 150;
  --corner-radius: 16px;
}
"#;
        let _ = fs::write(&css_path, default_css);
    }

    let js_path = dir.join("hooks.js");
    if !js_path.exists() {
        let default_js = r#"// Lumen External JS Hook
function formatTrackTitle(title, artist, version) {
  if (version && version !== "Original") {
    return title + " [" + version + "]";
  }
  return title;
}
"#;
        let _ = fs::write(&js_path, default_js);
    }
}

pub fn parse_css_variables(css: &str) -> CustomCssTheme {
    let mut theme = CustomCssTheme::default();
    for line in css.lines() {
        let clean = line.trim().trim_end_matches(';');
        if let Some((key, val)) = clean.split_once(':') {
            let k = key.trim();
            let v = val.trim();
            match k {
                "--bg-color" => theme.bg_color = parse_hex_color(v),
                "--panel-color" => theme.panel_color = parse_hex_color(v),
                "--accent-color" => theme.accent_color = parse_hex_color(v),
                "--text-color" => theme.text_color = parse_hex_color(v),
                "--glass-alpha" => {
                    if let Ok(a) = v.parse::<u8>() {
                        theme.glass_alpha = a;
                    }
                }
                "--corner-radius" => {
                    if let Ok(r) = v.trim_end_matches("px").parse::<f32>() {
                        theme.corner_radius = r.clamp(4.0, 28.0);
                    }
                }
                _ => {}
            }
        }
    }
    theme
}

pub fn run_js_title_hook(js_script: &str, title: &str, artist: &str, version: &str) -> String {
    if js_script.trim().is_empty() {
        return title.to_string();
    }
    let mut ctx = JsContext::default();
    let escaped_title = title.replace('"', "\\\"");
    let escaped_artist = artist.replace('"', "\\\"");
    let escaped_ver = version.replace('"', "\\\"");
    let call_code = format!(
        "{}\nformatTrackTitle(\"{}\", \"{}\", \"{}\");",
        js_script, escaped_title, escaped_artist, escaped_ver
    );
    if let Ok(res) = ctx.eval(JsSource::from_bytes(call_code.as_bytes())) {
        if let Some(s) = res.as_string() {
            if let Ok(rust_str) = s.to_std_string() {
                if !rust_str.trim().is_empty() {
                    return rust_str;
                }
            }
        }
    }
    title.to_string()
}

pub fn load_background_image(path_str: &str, ctx: &egui::Context) -> Option<(TextureHandle, String)> {
    let cleaned = path_str.trim().trim_matches('"');
    if cleaned.is_empty() {
        return None;
    }
    let path = PathBuf::from(cleaned);
    let bytes = fs::read(&path).ok()?;
    let dyn_img = image::load_from_memory(&bytes).ok()?;
    let rgba = dyn_img.to_rgba8();
    let size = [rgba.width() as usize, rgba.height() as usize];
    let color_img = ColorImage::from_rgba_unmultiplied(size, rgba.as_flat_samples().as_slice());
    let tex = ctx.load_texture("lumen_custom_bg", color_img, TextureOptions::LINEAR);
    Some((tex, cleaned.to_string()))
}

pub fn spawn_artist_avatar_fetch(artist: &str, music_dir: &Path, tx: Sender<DownloadedAvatar>) {
    let artist_owned = artist.to_string();
    let cache_dir = config_dir(music_dir).join("avatars");
    let safe_file_name = format!(
        "{}.png",
        artist_owned
            .chars()
            .map(|c| if c.is_alphanumeric() { c } else { '_' })
            .collect::<String>()
    );
    let cache_path = cache_dir.join(safe_file_name);

    std::thread::spawn(move || {
        if let Ok(cached_bytes) = fs::read(&cache_path) {
            if let Ok(img) = image::load_from_memory(&cached_bytes) {
                let thumb = img.thumbnail(128, 128).to_rgba8();
                let _ = tx.send(DownloadedAvatar {
                    artist: artist_owned,
                    width: thumb.width() as usize,
                    height: thumb.height() as usize,
                    rgba: thumb.into_raw(),
                });
                return;
            }
        }

        let agent = ureq::AgentBuilder::new()
            .timeout(Duration::from_secs(5))
            .build();

        let mut img_url: Option<String> = None;

        let itunes_url = format!(
            "https://itunes.apple.com/search?term={}&entity=musicArtist&limit=1",
            urlencoding::encode(&artist_owned)
        );
        if let Ok(resp) = agent.get(&itunes_url).call() {
            if let Ok(json) = resp.into_json::<serde_json::Value>() {
                if let Some(first) = json
                    .get("results")
                    .and_then(|v| v.as_array())
                    .and_then(|a| a.first())
                {
                    for key in ["artworkUrl100", "artworkUrl60"] {
                        if let Some(u) = first.get(key).and_then(|v| v.as_str()) {
                            if u.contains("http") {
                                img_url = Some(u.to_string());
                                break;
                            }
                        }
                    }
                }
            }
        }

        if img_url.is_none() {
            let dz_url = format!(
                "https://api.deezer.com/search/artist?q={}&limit=1",
                urlencoding::encode(&artist_owned)
            );
            if let Ok(resp) = agent.get(&dz_url).call() {
                if let Ok(json) = resp.into_json::<serde_json::Value>() {
                    if let Some(first) = json
                        .get("data")
                        .and_then(|v| v.as_array())
                        .and_then(|a| a.first())
                    {
                        if let Some(pic) = first
                            .get("picture_medium")
                            .or_else(|| first.get("picture"))
                            .and_then(|v| v.as_str())
                        {
                            if !pic.trim().is_empty() {
                                img_url = Some(pic.to_string());
                            }
                        }
                    }
                }
            }
        }

        if let Some(url) = img_url {
            if let Ok(resp) = agent.get(&url).call() {
                let mut bytes = Vec::new();
                if resp.into_reader().read_to_end(&mut bytes).is_ok() {
                    if let Ok(img) = image::load_from_memory(&bytes) {
                        let thumb = img.thumbnail(128, 128).to_rgba8();
                        let _ = fs::write(&cache_path, &bytes);
                        let _ = tx.send(DownloadedAvatar {
                            artist: artist_owned,
                            width: thumb.width() as usize,
                            height: thumb.height() as usize,
                            rgba: thumb.into_raw(),
                        });
                    }
                }
            }
        }
    });
}

pub fn save_stats(music_dir: &Path, stats: &ListeningStats) {
    let dir = config_dir(music_dir);
    let mut out = format!("total_listening_secs={:.2}\n", stats.total_listening_secs);
    for (path, count) in &stats.play_counts {
        out.push_str(&format!("play|{}|{}\n", count, path.to_string_lossy()));
    }
    let _ = fs::write(dir.join("stats.txt"), out);
}

pub fn load_stats(music_dir: &Path) -> ListeningStats {
    let mut stats = ListeningStats::default();
    let path = config_dir(music_dir).join("stats.txt");
    if let Ok(content) = fs::read_to_string(path) {
        for line in content.lines() {
            if let Some(val) = line.strip_prefix("total_listening_secs=") {
                if let Ok(secs) = val.trim().parse::<f64>() {
                    stats.total_listening_secs = secs.max(0.0);
                }
            } else if let Some(rest) = line.strip_prefix("play|") {
                if let Some((cnt_str, p_str)) = rest.split_once('|') {
                    if let Ok(cnt) = cnt_str.trim().parse::<u32>() {
                        stats.play_counts.insert(PathBuf::from(p_str.trim()), cnt);
                    }
                }
            }
        }
    }
    stats
}

#[allow(clippy::too_many_arguments)]
pub fn save_state(
    music_dir: &Path,
    favorites: &FavoriteSet,
    custom_playlists: &CustomPlaylistMap,
    engine: &AudioEngine,
    language: Language,
    theme_mode: ThemeMode,
    bg_preset: BackgroundPreset,
    custom_bg_hex: &str,
    bg_image_path_input: &str,
    online_avatars_enabled: bool,
    lyrics_enabled: bool,
    cozy_mode: bool,
) {
    let dir = config_dir(music_dir);
    let fav_content = favorites
        .iter()
        .map(|p| p.to_string_lossy().to_string())
        .collect::<Vec<_>>()
        .join("\n");
    let _ = fs::write(dir.join("favorites.txt"), fav_content);

    let _ = fs::write(
        dir.join("settings.txt"),
        format!(
            "volume={}\nshuffle={}\nlanguage={:?}\ntheme_mode={:?}\nbg_preset={:?}\ncustom_bg_hex={}\nbg_image={}\nonline_avatars={}\nlyrics_enabled={}\ncozy_mode={}\n",
            engine.volume,
            engine.shuffle_enabled,
            language,
            theme_mode,
            bg_preset,
            custom_bg_hex,
            bg_image_path_input,
            online_avatars_enabled,
            lyrics_enabled,
            cozy_mode
        ),
    );

    let mut pl_content = String::new();
    for (name, paths) in custom_playlists {
        pl_content.push_str(&format!("[{}]\n", name));
        for p in paths {
            pl_content.push_str(&format!("{}\n", p.to_string_lossy()));
        }
    }
    let _ = fs::write(dir.join("playlists.txt"), pl_content);

    if let Ok(st) = engine.stats.lock() {
        save_stats(music_dir, &st);
    }
}

pub struct LoadedState {
    pub favorites: FavoriteSet,
    pub custom_playlists: CustomPlaylistMap,
    pub language: Language,
    pub theme_mode: ThemeMode,
    pub bg_preset: BackgroundPreset,
    pub custom_bg_hex: String,
    pub bg_image_path_input: String,
    pub bg_texture: Option<TextureHandle>,
    pub online_avatars_enabled: bool,
    pub lyrics_enabled: bool,
    pub lyrics_fullscreen: bool,
    pub cozy_mode: bool,
    pub volume: f32,
    pub shuffle: bool,
}

pub fn load_state(music_dir: &Path, ctx: &egui::Context) -> LoadedState {
    let dir = config_dir(music_dir);
    let mut favorites = FavoriteSet::new();
    let mut custom_playlists = CustomPlaylistMap::new();
    let mut language = Language::English;
    let mut theme_mode = ThemeMode::LiquidGlass;
    let mut bg_preset = BackgroundPreset::ObsidianAura;
    let mut custom_bg_hex = String::from("#0c101a");
    let mut bg_image_path_input = String::new();
    let mut bg_texture = None;
    let mut online_avatars_enabled = true;
    let mut lyrics_enabled = true;
    let mut cozy_mode = true;
    let mut volume = 0.75;
    let mut shuffle = false;

    if let Ok(content) = fs::read_to_string(dir.join("settings.txt")) {
        for line in content.lines() {
            if let Some(val) = line.strip_prefix("volume=") {
                if let Ok(v) = val.parse::<f32>() {
                    volume = v.clamp(0.0, 1.0);
                }
            }
            if let Some(val) = line.strip_prefix("shuffle=") {
                shuffle = val.trim() == "true";
            }
            if let Some(val) = line.strip_prefix("online_avatars=") {
                online_avatars_enabled = val.trim() == "true";
            }
            if let Some(val) = line.strip_prefix("lyrics_enabled=") {
                lyrics_enabled = val.trim() == "true";
            }
            if let Some(val) = line.strip_prefix("cozy_mode=") {
                cozy_mode = val.trim() == "true";
            }
            if let Some(val) = line.strip_prefix("custom_bg_hex=") {
                if !val.trim().is_empty() {
                    custom_bg_hex = val.trim().to_string();
                }
            }
            if let Some(val) = line.strip_prefix("bg_image=") {
                if !val.trim().is_empty() {
                    if let Some((tex, cleaned)) = load_background_image(val.trim(), ctx) {
                        bg_texture = Some(tex);
                        bg_image_path_input = cleaned;
                    }
                }
            }
            if let Some(val) = line.strip_prefix("bg_preset=") {
                match val.trim() {
                    "AuroraNight" => bg_preset = BackgroundPreset::AuroraNight,
                    "AppleFrost" => bg_preset = BackgroundPreset::AppleFrost,
                    "PureBlack" => bg_preset = BackgroundPreset::PureBlack,
                    "CustomHex" => bg_preset = BackgroundPreset::CustomHex,
                    _ => bg_preset = BackgroundPreset::ObsidianAura,
                }
            }
            if let Some(val) = line.strip_prefix("theme_mode=") {
                match val.trim() {
                    "AppleLight" => theme_mode = ThemeMode::AppleLight,
                    "DarkBlack" => theme_mode = ThemeMode::DarkBlack,
                    "MidnightPurple" => theme_mode = ThemeMode::MidnightPurple,
                    "NordFrost" => theme_mode = ThemeMode::NordFrost,
                    "EmeraldForest" => theme_mode = ThemeMode::EmeraldForest,
                    "SunsetAmber" => theme_mode = ThemeMode::SunsetAmber,
                    "CyberNeon" => theme_mode = ThemeMode::CyberNeon,
                    "RoseGold" => theme_mode = ThemeMode::RoseGold,
                    _ => theme_mode = ThemeMode::LiquidGlass,
                }
            }
            if let Some(val) = line.strip_prefix("language=") {
                match val.trim() {
                    "German" => language = Language::German,
                    "Japanese" => language = Language::Japanese,
                    "Spanish" => language = Language::Spanish,
                    "French" => language = Language::French,
                    "Russian" => language = Language::Russian,
                    _ => language = Language::English,
                }
            }
        }
    }

    if let Ok(content) = fs::read_to_string(dir.join("favorites.txt")) {
        for line in content.lines() {
            let trimmed = line.trim();
            if !trimmed.is_empty() {
                favorites.insert(PathBuf::from(trimmed));
            }
        }
    }

    if let Ok(content) = fs::read_to_string(dir.join("playlists.txt")) {
        let mut current: Option<String> = None;
        for line in content.lines() {
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            if trimmed.starts_with('[') && trimmed.ends_with(']') && trimmed.len() > 2 {
                let name = trimmed[1..trimmed.len() - 1].to_string();
                custom_playlists.entry(name.clone()).or_default();
                current = Some(name);
            } else if let Some(ref name) = current {
                custom_playlists
                    .entry(name.clone())
                    .or_default()
                    .push(PathBuf::from(trimmed));
            }
        }
    }

    LoadedState {
        lyrics_fullscreen: false,
        favorites,
        custom_playlists,
        language,
        theme_mode,
        bg_preset,
        custom_bg_hex,
        bg_image_path_input,
        bg_texture,
        online_avatars_enabled,
        lyrics_enabled,
        cozy_mode,
        volume,
        shuffle,
    }
}

pub fn scan_music_folder(dir: &Path, ctx: &egui::Context) -> (Vec<Track>, Vec<String>) {
    let mut tracks = Vec::new();
    let mut folders = BTreeSet::new();
    let palette = [
        Color32::from_rgb(250, 45, 72),
        Color32::from_rgb(48, 128, 255),
        Color32::from_rgb(155, 81, 224),
        Color32::from_rgb(0, 194, 146),
        Color32::from_rgb(255, 149, 0),
        Color32::from_rgb(235, 64, 122),
    ];

    let mut stack = vec![dir.to_path_buf()];
    while let Some(curr) = stack.pop() {
        let Ok(entries) = fs::read_dir(&curr) else { continue };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                let name = path.file_name().and_then(|s| s.to_str()).unwrap_or("");
                if !name.starts_with('.') {
                    stack.push(path);
                }
                continue;
            }
            let ext = path
                .extension()
                .and_then(|s| s.to_str())
                .unwrap_or("")
                .to_lowercase();
            if !matches!(ext.as_str(), "mp3" | "flac" | "wav" | "ogg" | "m4a") {
                continue;
            }

            let folder_playlist = path
                .parent()
                .and_then(|p| p.strip_prefix(dir).ok())
                .and_then(|r| r.components().next())
                .map(|c| c.as_os_str().to_string_lossy().to_string())
                .unwrap_or_else(|| "Root".to_string());
            if folder_playlist != "Root" {
                folders.insert(folder_playlist.clone());
            }

            let stem = path
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("Unknown")
                .to_string();
            let mut title = stem.clone();
            let mut artist = "Unknown Artist".to_string();
            let mut album = folder_playlist.clone();
            let mut cover = None;

            if ext == "mp3" {
                if let Ok(tag) = id3::Tag::read_from_path(&path) {
                    if let Some(t) = tag.title() {
                        if !t.trim().is_empty() {
                            title = t.to_string();
                        }
                    }
                    if let Some(a) = tag.artist() {
                        if !a.trim().is_empty() {
                            artist = a.to_string();
                        }
                    }
                    if let Some(al) = tag.album() {
                        if !al.trim().is_empty() {
                            album = al.to_string();
                        }
                    }
                    if let Some(pic) = tag.pictures().next() {
                        if let Ok(img) = image::load_from_memory(&pic.data) {
                            let thumb = img.thumbnail(128, 128).to_rgba8();
                            let ci = ColorImage::from_rgba_unmultiplied(
                                [thumb.width() as usize, thumb.height() as usize],
                                thumb.as_flat_samples().as_slice(),
                            );
                            cover = Some(ctx.load_texture(
                                format!("cover_{}", path.display()),
                                ci,
                                TextureOptions::LINEAR,
                            ));
                        }
                    }
                }
            }

            let duration = File::open(&path)
                .ok()
                .and_then(|f| Decoder::new(BufReader::new(f)).ok())
                .and_then(|d| d.total_duration());

            let idx = tracks.len();
            tracks.push(Track {
                title,
                artist,
                album,
                folder_playlist,
                extension: ext.to_uppercase(),
                path,
                accent_color: palette[idx % palette.len()],
                cover,
                duration,
            });
        }
    }

    tracks.sort_by(|a, b| a.title.to_lowercase().cmp(&b.title.to_lowercase()));
    (tracks, folders.into_iter().collect())
}

// ─────────────────────────────────────────────────────────────────────────────
// APP & UI
// ─────────────────────────────────────────────────────────────────────────────

pub struct LumenApp {
    pub lyrics_fullscreen: bool,
    pub music_dir: PathBuf,
    pub engine: Arc<Mutex<AudioEngine>>,
    pub media_rx: Receiver<MediaControlEvent>,
    pub avatar_tx: Sender<DownloadedAvatar>,
    pub avatar_rx: Receiver<DownloadedAvatar>,
    pub artist_avatars: HashMap<String, TextureHandle>,
    pub requested_avatars: BTreeSet<String>,
    pub folder_playlists: Vec<String>,
    pub favorites: FavoriteSet,
    pub custom_playlists: CustomPlaylistMap,
    pub active_tab: ActiveTab,
    pub language: Language,
    pub theme_mode: ThemeMode,
    pub bg_preset: BackgroundPreset,
    pub custom_bg_hex: String,
    pub bg_image_path_input: String,
    pub bg_texture: Option<TextureHandle>,
    pub online_avatars_enabled: bool,
    pub lyrics_enabled: bool,
    pub cozy_mode: bool,
    pub search_query: String,
    pub new_playlist_name: String,
    pub lyrics_arc: Arc<Mutex<LyricsData>>,
    pub last_lyrics_track: Option<PathBuf>,
    pub css_theme: CustomCssTheme,
    pub css_editor_text: String,
    pub js_hooks: String,
    pub last_stats_save: Instant,
}

fn tr_lang<'a>(lang: Language, en: &'a str, de: &'a str) -> &'a str {
    match lang {
        Language::German => de,
        _ => en,
    }
}

impl LumenApp {
    pub fn new(cc: &eframe::CreationContext<'_>) -> Self {
        let music_dir = resolve_music_dir();
        ensure_external_assets(&music_dir);
        let dir = config_dir(&music_dir);
        let css_raw = fs::read_to_string(dir.join("theme.css")).unwrap_or_default();
        let css_theme = parse_css_variables(&css_raw);
        let js_hooks = fs::read_to_string(dir.join("hooks.js")).unwrap_or_default();

        let loaded = load_state(&music_dir, &cc.egui_ctx);
        let stats = load_stats(&music_dir);
        let (tracks, folder_playlists) = scan_music_folder(&music_dir, &cc.egui_ctx);
        let active_queue: Vec<usize> = (0..tracks.len()).collect();

        let (_stream, stream_handle) =
            rodio::OutputStream::try_default().expect("No audio output device available");
        std::mem::forget(_stream);

        let (media_tx, media_rx) = mpsc::channel();
        let config = PlatformConfig {
            dbus_name: "lumen_music",
            display_name: "Lumen Music",
            hwnd: None,
        };
        let mut controls = MediaControls::new(config).ok();
        if let Some(c) = &mut controls {
            let _ = c.attach(move |event| {
                let _ = media_tx.send(event);
            });
        }

        let engine = Arc::new(Mutex::new(AudioEngine {
            tracks,
            current_track: None,
            is_playing: false,
            volume: loaded.volume,
            repeat_mode: RepeatMode::All,
            shuffle_enabled: loaded.shuffle,
            active_queue,
            playback_position: 0.0,
            track_duration: 0.0,
            playback_start_instant: None,
            stream_handle,
            sink: None,
            controls,
            stats: Arc::new(Mutex::new(stats)),
        }));

        let (avatar_tx, avatar_rx) = mpsc::channel();

        Self {
            music_dir,
            engine,
            media_rx,
            avatar_tx,
            avatar_rx,
            artist_avatars: HashMap::new(),
            requested_avatars: BTreeSet::new(),
            folder_playlists,
            favorites: loaded.favorites,
            custom_playlists: loaded.custom_playlists,
            active_tab: ActiveTab::Home,
            language: loaded.language,
            theme_mode: loaded.theme_mode,
            bg_preset: loaded.bg_preset,
            custom_bg_hex: loaded.custom_bg_hex,
            bg_image_path_input: loaded.bg_image_path_input,
            bg_texture: loaded.bg_texture,
            online_avatars_enabled: loaded.online_avatars_enabled,
            lyrics_enabled: loaded.lyrics_enabled,
            lyrics_fullscreen: false,
            cozy_mode: loaded.cozy_mode,
            search_query: String::new(),
            new_playlist_name: String::new(),
            lyrics_arc: Arc::new(Mutex::new(LyricsData::default())),
            last_lyrics_track: None,
            css_theme,
            css_editor_text: css_raw,
            js_hooks,
            last_stats_save: Instant::now(),
        }
    }


    fn accent(&self) -> Color32 {
        if let Some(c) = self.css_theme.accent_color {
            return c;
        }
        match self.theme_mode {
            ThemeMode::MidnightPurple => Color32::from_rgb(175, 110, 255),
            ThemeMode::NordFrost => Color32::from_rgb(136, 192, 208),
            ThemeMode::EmeraldForest => Color32::from_rgb(46, 204, 140),
            ThemeMode::SunsetAmber => Color32::from_rgb(255, 140, 66),
            ThemeMode::CyberNeon => Color32::from_rgb(0, 245, 212),
            ThemeMode::RoseGold => Color32::from_rgb(232, 160, 168),
            _ => Color32::from_rgb(250, 45, 72),
        }
    }

    fn panel_fill(&self) -> Color32 {
        match self.theme_mode {
            ThemeMode::AppleLight => Color32::from_rgba_unmultiplied(255, 255, 255, 215),
            ThemeMode::DarkBlack => Color32::from_rgb(14, 14, 18),
            ThemeMode::MidnightPurple => Color32::from_rgba_unmultiplied(24, 16, 40, 220),
            ThemeMode::NordFrost => Color32::from_rgba_unmultiplied(46, 52, 64, 225),
            ThemeMode::EmeraldForest => Color32::from_rgba_unmultiplied(14, 30, 24, 220),
            ThemeMode::SunsetAmber => Color32::from_rgba_unmultiplied(36, 22, 18, 220),
            ThemeMode::CyberNeon => Color32::from_rgba_unmultiplied(12, 16, 30, 220),
            ThemeMode::RoseGold => Color32::from_rgba_unmultiplied(36, 24, 28, 220),
            ThemeMode::LiquidGlass => {
                let base = self
                    .css_theme
                    .panel_color
                    .unwrap_or(Color32::from_rgb(20, 24, 36));
                Color32::from_rgba_unmultiplied(base.r(), base.g(), base.b(), self.css_theme.glass_alpha)
            }
        }
    }

    fn bg_fill(&self) -> Color32 {
        if let Some(c) = self.css_theme.bg_color {
            return c;
        }
        match self.theme_mode {
            ThemeMode::AppleLight => return Color32::from_rgb(242, 244, 248),
            ThemeMode::DarkBlack => return Color32::BLACK,
            ThemeMode::MidnightPurple => return Color32::from_rgb(14, 9, 24),
            ThemeMode::NordFrost => return Color32::from_rgb(36, 41, 51),
            ThemeMode::EmeraldForest => return Color32::from_rgb(9, 20, 16),
            ThemeMode::SunsetAmber => return Color32::from_rgb(24, 14, 12),
            ThemeMode::CyberNeon => return Color32::from_rgb(7, 9, 18),
            ThemeMode::RoseGold => return Color32::from_rgb(24, 16, 19),
            ThemeMode::LiquidGlass => {}
        }
        match self.bg_preset {
            BackgroundPreset::ObsidianAura => Color32::from_rgb(11, 13, 19),
            BackgroundPreset::AuroraNight => Color32::from_rgb(10, 18, 28),
            BackgroundPreset::AppleFrost => Color32::from_rgb(240, 242, 246),
            BackgroundPreset::PureBlack => Color32::BLACK,
            BackgroundPreset::CustomHex => {
                parse_hex_color(&self.custom_bg_hex).unwrap_or(Color32::from_rgb(11, 13, 19))
            }
        }
    }

    fn persist_state(&self) {
        if let Ok(eng) = self.engine.lock() {
            save_state(
                &self.music_dir,
                &self.favorites,
                &self.custom_playlists,
                &eng,
                self.language,
                self.theme_mode,
                self.bg_preset,
                &self.custom_bg_hex,
                &self.bg_image_path_input,
                self.online_avatars_enabled,
                self.lyrics_enabled,
                self.cozy_mode,
            );
        }
    }

    fn draw_track_row(&mut self, ui: &mut egui::Ui, idx: usize, play_count: Option<u32>) {
        let (title, artist, album, path, color, cover, dur_str, is_current, is_playing) = {
            let Ok(eng) = self.engine.lock() else { return };
            let Some(t) = eng.tracks.get(idx) else { return };
            let dur = t
                .duration
                .map(|d| format_time(d.as_secs_f32()))
                .unwrap_or_else(|| "--:--".to_string());
            (
                t.title.clone(),
                t.artist.clone(),
                t.album.clone(),
                t.path.clone(),
                t.accent_color,
                t.cover.clone(),
                dur,
                eng.current_track == Some(idx),
                eng.is_playing,
            )
        };

        let is_fav = self.favorites.contains(&path);
        let accent = self.accent();
        let row_bg = if is_current {
            Color32::from_rgba_unmultiplied(accent.r(), accent.g(), accent.b(), 36)
        } else {
            Color32::from_rgba_unmultiplied(255, 255, 255, 8)
        };

        egui::Frame::none()
            .fill(row_bg)
            .rounding(Rounding::same(10.0))
            .inner_margin(egui::Margin::symmetric(10.0, 6.0))
            .stroke(Stroke::new(
                1.0_f32,
                if is_current {
                    Color32::from_rgba_unmultiplied(accent.r(), accent.g(), accent.b(), 110)
                } else {
                    Color32::from_rgba_unmultiplied(255, 255, 255, 16)
                },
            ))
            .show(ui, |ui| {
                ui.set_min_height(54.0);
                ui.horizontal(|ui| {
                    draw_artwork(ui, 46.0, color, cover.as_ref(), is_current && is_playing);
                    ui.add_space(8.0);

                    let text_width = (ui.available_width() - 160.0).max(120.0);
                    ui.allocate_ui_with_layout(
                        Vec2::new(text_width, 46.0),
                        egui::Layout::top_down(egui::Align::Min),
                        |ui| {
                            let label = ui.add(
                                egui::Label::new(
                                    egui::RichText::new(&title)
                                        .size(16.0)
                                        .strong()
                                        .color(if is_current { accent } else { ui.visuals().text_color() }),
                                )
                                .truncate()
                                .sense(Sense::click()),
                            );
                            if label.clicked() {
                                if let Ok(mut eng) = self.engine.lock() {
                                    eng.play_track(idx);
                                }
                            }
                            ui.add(
                                egui::Label::new(
                                    egui::RichText::new(format!("{} • {}", artist, album))
                                        .size(13.0)
                                        .weak(),
                                )
                                .truncate(),
                            );
                        },
                    );

                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let fav_txt = if is_fav { "♥" } else { "♡" };
                        if ui.button(fav_txt).clicked() {
                            if is_fav {
                                self.favorites.remove(&path);
                            } else {
                                self.favorites.insert(path.clone());
                            }
                            self.persist_state();
                        }
                        if ui.button(if is_current && is_playing { "⏸" } else { "▶" }).clicked() {
                            if let Ok(mut eng) = self.engine.lock() {
                                if is_current {
                                    eng.toggle_play_pause();
                                } else {
                                    eng.play_track(idx);
                                }
                            }
                        }
                        ui.label(egui::RichText::new(dur_str).size(11.5).weak());
                        if let Some(cnt) = play_count {
                            ui.label(
                                egui::RichText::new(format!("{}x", cnt))
                                    .size(11.0)
                                    .color(accent),
                            );
                        }
                    });
                });
            });
        ui.add_space(4.0);
    }
}

impl eframe::App for LumenApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        while let Ok(av) = self.avatar_rx.try_recv() {
            let img = ColorImage::from_rgba_unmultiplied([av.width, av.height], &av.rgba);
            let tex = ctx.load_texture(format!("avatar_{}", av.artist), img, TextureOptions::LINEAR);
            self.artist_avatars.insert(av.artist, tex);
        }

        while let Ok(ev) = self.media_rx.try_recv() {
            if let Ok(mut eng) = self.engine.lock() {
                match ev {
                    MediaControlEvent::Toggle => eng.toggle_play_pause(),
                    MediaControlEvent::Play => eng.resume(),
                    MediaControlEvent::Pause => eng.pause(),
                    MediaControlEvent::Next => eng.next_track(),
                    MediaControlEvent::Previous => eng.prev_track(),
                    _ => {}
                }
            }
        }

        let mut current_meta: Option<(PathBuf, String, String, f32)> = None;
        let mut all_time_str = String::new();
        let mut pos_secs = 0.0;
        let mut dur_secs = 0.0;
        let mut is_playing = false;

        if let Ok(mut eng) = self.engine.lock() {
            eng.flush_listening_time();
            if eng.is_playing {
                if let Some(sink) = &eng.sink {
                    if sink.empty() {
                        eng.handle_track_finished();
                    }
                }
            }
            pos_secs = eng.current_position_secs();
            dur_secs = eng.track_duration;
            is_playing = eng.is_playing;
            if let Some(idx) = eng.current_track {
                if let Some(t) = eng.tracks.get(idx) {
                    current_meta = Some((t.path.clone(), t.artist.clone(), t.title.clone(), dur_secs));
                }
            }
            if let Ok(st) = eng.stats.lock() {
                all_time_str = st.format_all_time();
            }
        }

        if self.last_stats_save.elapsed() >= Duration::from_secs(10) {
            if let Ok(eng) = self.engine.lock() {
                if let Ok(st) = eng.stats.lock() {
                    save_stats(&self.music_dir, &st);
                }
            }
            self.last_stats_save = Instant::now();
        }

        if self.lyrics_enabled {
            if let Some((path, artist, title, dur)) = current_meta {
                if self.last_lyrics_track.as_ref() != Some(&path) {
                    self.last_lyrics_track = Some(path);
                    spawn_lyrics_fetch(
                        Arc::clone(&self.lyrics_arc),
                        artist,
                        title,
                        dur,
                        tr_lang(self.language, "Loading lyrics...", "Lade Lyrics...").to_string(),
                        tr_lang(self.language, "No lyrics found.", "Keine Lyrics gefunden.").to_string(),
                    );
                }
            }
        }

        let mut visuals = match self.theme_mode {
            ThemeMode::AppleLight => egui::Visuals::light(),
            _ => egui::Visuals::dark(),
        };
        visuals.panel_fill = self.bg_fill();
        visuals.window_rounding = Rounding::same(self.css_theme.corner_radius);
        ctx.set_visuals(visuals);

        let mut style = (*ctx.style()).clone();
        style.text_styles.insert(egui::TextStyle::Small, FontId::proportional(13.0));
        style.text_styles.insert(egui::TextStyle::Body, FontId::proportional(16.0));
        style.text_styles.insert(egui::TextStyle::Button, FontId::proportional(15.5));
        style.text_styles.insert(egui::TextStyle::Heading, FontId::proportional(26.0));
        style.text_styles.insert(egui::TextStyle::Monospace, FontId::monospace(13.5));
        ctx.set_style(style);

        let accent = self.accent();
        let panel_fill = self.panel_fill();

        egui::SidePanel::left("lumen_sidebar")
            .default_width(265.0)
            .min_width(240.0)
            .resizable(false)
            .frame(
                egui::Frame::none()
                    .fill(panel_fill)
                    .inner_margin(egui::Margin::same(12.0))
                    .stroke(Stroke::new(1.0_f32, Color32::from_rgba_unmultiplied(255, 255, 255, 22))),
            )
            .show(ctx, |ui| {
                ui.heading(egui::RichText::new("LUMEN").color(accent).strong());
                ui.label(egui::RichText::new(format!("⏱ {}", all_time_str)).size(12.0).weak());
                ui.add_space(10.0);

                ui.selectable_value(&mut self.active_tab, ActiveTab::Home, tr_lang(self.language, "⌂ Home", "⌂ Startseite"));
                ui.selectable_value(&mut self.active_tab, ActiveTab::AllSongs, tr_lang(self.language, "♪ All Songs", "♪ Alle Songs"));
                ui.selectable_value(&mut self.active_tab, ActiveTab::Favorites, tr_lang(self.language, "♥ Favorites", "♥ Favoriten"));
                ui.selectable_value(&mut self.active_tab, ActiveTab::Artists, tr_lang(self.language, "◎ Artists", "◎ Künstler"));
                ui.selectable_value(&mut self.active_tab, ActiveTab::Albums, tr_lang(self.language, "▤ Albums", "▤ Alben"));
                ui.selectable_value(&mut self.active_tab, ActiveTab::Settings, tr_lang(self.language, "⚙ Settings", "⚙ Einstellungen"));

                ui.add_space(12.0);
                ui.label(egui::RichText::new(tr_lang(self.language, "PLAYLISTS", "PLAYLISTS")).size(11.0).weak());
                for folder in &self.folder_playlists {
                    ui.selectable_value(
                        &mut self.active_tab,
                        ActiveTab::FolderPlaylist(folder.clone()),
                        format!("📁 {}", folder),
                    );
                }
                let custom_names: Vec<String> = self.custom_playlists.keys().cloned().collect();
                for name in custom_names {
                    ui.selectable_value(
                        &mut self.active_tab,
                        ActiveTab::CustomPlaylist(name.clone()),
                        format!("☰ {}", name),
                    );
                }
            });

        egui::SidePanel::right("lumen_now_playing")
            .default_width(290.0)
            .resizable(false)
            .frame(
                egui::Frame::none()
                    .fill(panel_fill)
                    .inner_margin(egui::Margin::same(12.0))
                    .stroke(Stroke::new(1.0_f32, Color32::from_rgba_unmultiplied(255, 255, 255, 22))),
            )
            .show(ctx, |ui| {
                let (title, artist, color, cover, ver) = {
                    let Ok(eng) = self.engine.lock() else { return };
                    if let Some(idx) = eng.current_track {
                        if let Some(t) = eng.tracks.get(idx) {
                            let v = detect_track_version(&t.title);
                            let hooked = run_js_title_hook(&self.js_hooks, &t.title, &t.artist, &v);
                            (hooked, t.artist.clone(), t.accent_color, t.cover.clone(), v)
                        } else {
                            (tr_lang(self.language, "Nothing playing", "Nichts läuft").to_string(), "-".to_string(), accent, None, "Original".to_string())
                        }
                    } else {
                        (tr_lang(self.language, "Nothing playing", "Nichts läuft").to_string(), "-".to_string(), accent, None, "Original".to_string())
                    }
                };

                ui.vertical_centered(|ui| {
                    draw_artwork(ui, 196.0, color, cover.as_ref(), is_playing);
                    ui.add_space(10.0);
                    ui.label(egui::RichText::new(title).size(18.0).strong());
                    ui.label(egui::RichText::new(format!("{} • {}", artist, ver)).size(13.5).weak());
                });

                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    if ui.button("⏮").clicked() {
                        if let Ok(mut eng) = self.engine.lock() {
                            eng.prev_track();
                        }
                    }
                    if ui.button(if is_playing { "⏸" } else { "▶" }).clicked() {
                        if let Ok(mut eng) = self.engine.lock() {
                            eng.toggle_play_pause();
                        }
                    }
                    if ui.button("⏭").clicked() {
                        if let Ok(mut eng) = self.engine.lock() {
                            eng.next_track();
                        }
                    }
                    ui.label(format!("{} / {}", format_time(pos_secs), format_time(dur_secs)));
                });

                ui.add_space(10.0);
                if self.lyrics_enabled {
                    let data = self.lyrics_arc.lock().ok().map(|l| l.clone()).unwrap_or_default();
                    egui::Frame::none()
                        .fill(Color32::from_rgba_unmultiplied(8, 10, 16, 150))
                        .rounding(Rounding::same(12.0))
                        .inner_margin(egui::Margin::same(10.0))
                        .stroke(Stroke::new(1.0_f32, Color32::from_rgba_unmultiplied(255, 255, 255, 26)))
                        .show(ui, |ui| {
                            ui.horizontal(|ui| {
                                ui.label(egui::RichText::new("~/lyrics").monospace().size(12.0).color(accent));
                                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                    if ui
                                        .small_button(if self.lyrics_fullscreen { "🗗" } else { "⛶" })
                                        .on_hover_text(tr_lang(self.language, "Toggle Lyrics Fullscreen", "Lyrics-Vollbild umschalten"))
                                        .clicked()
                                    {
                                        self.lyrics_fullscreen = !self.lyrics_fullscreen;
                                    }
                                    ui.label(egui::RichText::new(&data.duration_note).monospace().size(10.5).weak());
                                });
                            });
                            ui.separator();

                            egui::ScrollArea::vertical()
                                .id_source("lyrics_scroll")
                                .max_height(320.0)
                                .show(ui, |ui| {
                                    if data.is_synced && !data.lines.is_empty() {
                                        let active_idx = data
                                            .lines
                                            .iter()
                                            .rposition(|l| l.time_secs <= pos_secs + 0.15)
                                            .unwrap_or(0);
                                        for (i, line) in data.lines.iter().enumerate() {
                                            let is_active = i == active_idx;
                                            let txt = if is_active {
                                                format!("▸ {}", line.text)
                                            } else {
                                                line.text.clone()
                                            };
                                            let rt = egui::RichText::new(txt)
                                                .size(if is_active { 14.0 } else { 12.5 })
                                                .color(if is_active {
                                                    accent
                                                } else {
                                                    Color32::from_rgba_unmultiplied(220, 224, 235, 165)
                                                });
                                            let resp = ui.label(rt);
                                            if is_active {
                                                resp.scroll_to_me(Some(egui::Align::Center));
                                            }
                                            ui.add_space(4.0);
                                        }
                                    } else {
                                        ui.label(egui::RichText::new(&data.plain_text).size(12.5).weak());
                                    }
                                });
                        });
                }
            });

        egui::CentralPanel::default()
            .frame(
                egui::Frame::none()
                    .fill(self.bg_fill())
                    .inner_margin(egui::Margin::same(16.0)),
            )
            .show(ctx, |ui| {
                if let Some(tex) = &self.bg_texture {
                    let rect = ui.max_rect();
                    ui.painter().image(
                        tex.id(),
                        rect,
                        egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
                        Color32::from_rgba_unmultiplied(255, 255, 255, 70),
                    );
                }

                if self.lyrics_fullscreen && self.lyrics_enabled {
                    let data = self.lyrics_arc.lock().ok().map(|l| l.clone()).unwrap_or_default();
                    let (cur_title, cur_artist) = {
                        if let Ok(eng) = self.engine.lock() {
                            if let Some(idx) = eng.current_track {
                                if let Some(t) = eng.tracks.get(idx) {
                                    (t.title.clone(), t.artist.clone())
                                } else {
                                    (tr_lang(self.language, "Nothing playing", "Nichts läuft").to_string(), String::new())
                                }
                            } else {
                                (tr_lang(self.language, "Nothing playing", "Nichts läuft").to_string(), String::new())
                            }
                        } else {
                            (String::new(), String::new())
                        }
                    };

                    ui.horizontal(|ui| {
                        ui.vertical(|ui| {
                            ui.heading(egui::RichText::new(cur_title).size(24.0).strong());
                            if !cur_artist.is_empty() {
                                ui.label(egui::RichText::new(cur_artist).size(14.0).weak());
                            }
                        });
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if ui.button(tr_lang(self.language, "✕ Exit Fullscreen", "✕ Vollbild beenden")).clicked() {
                                self.lyrics_fullscreen = false;
                            }
                            if !data.duration_note.is_empty() {
                                ui.label(egui::RichText::new(&data.duration_note).monospace().size(12.0).weak());
                            }
                        });
                    });
                    ui.separator();
                    ui.add_space(10.0);

                    egui::ScrollArea::vertical()
                        .id_source("lyrics_fullscreen_scroll")
                        .show(ui, |ui| {
                            ui.vertical_centered(|ui| {
                                if data.is_synced && !data.lines.is_empty() {
                                    let active_idx = data
                                        .lines
                                        .iter()
                                        .rposition(|l| l.time_secs <= pos_secs + 0.15)
                                        .unwrap_or(0);
                                    for (i, line) in data.lines.iter().enumerate() {
                                        let is_active = i == active_idx;
                                        let rt = egui::RichText::new(&line.text)
                                            .size(if is_active { 28.0 } else { 19.0 })
                                            .strong()
                                            .color(if is_active {
                                                accent
                                            } else {
                                                Color32::from_rgba_unmultiplied(220, 224, 235, 130)
                                            });
                                        let resp = ui.label(rt);
                                        if is_active {
                                            resp.scroll_to_me(Some(egui::Align::Center));
                                        }
                                        ui.add_space(12.0);
                                    }
                                } else {
                                    ui.label(egui::RichText::new(&data.plain_text).size(20.0).weak());
                                }
                            });
                        });
                    return;
                }

                match self.active_tab.clone() {
                    ActiveTab::Home => {
                        ui.heading(tr_lang(self.language, "Home", "Startseite"));
                        ui.add_space(8.0);

                        egui::Frame::none()
                            .fill(panel_fill)
                            .rounding(Rounding::same(14.0))
                            .inner_margin(egui::Margin::same(14.0))
                            .stroke(Stroke::new(1.0_f32, Color32::from_rgba_unmultiplied(255, 255, 255, 25)))
                            .show(ui, |ui| {
                                ui.label(egui::RichText::new(tr_lang(self.language, "All-Time Listening Time", "All-Time Hörzeit")).size(12.0).weak());
                                ui.label(egui::RichText::new(&all_time_str).size(26.0).strong().color(accent));
                            });

                        ui.add_space(14.0);
                        ui.label(egui::RichText::new(tr_lang(self.language, "Most Played Songs", "Meistgespielte Songs")).size(16.0).strong());
                        ui.add_space(6.0);

                        let top_tracks: Vec<(usize, u32)> = {
                            let Ok(eng) = self.engine.lock() else { return };
                            let Ok(st) = eng.stats.lock() else { return };
                            let mut list: Vec<(usize, u32)> = eng
                                .tracks
                                .iter()
                                .enumerate()
                                .filter_map(|(i, t)| st.play_counts.get(&t.path).copied().map(|c| (i, c)))
                                .filter(|(_, c)| *c > 0)
                                .collect();
                            list.sort_by(|a, b| b.1.cmp(&a.1));
                            list.truncate(15);
                            list
                        };

                        egui::ScrollArea::vertical().show(ui, |ui| {
                            if top_tracks.is_empty() {
                                ui.label(egui::RichText::new(tr_lang(self.language, "Play some songs to see your top list here.", "Spiele Songs ab, damit hier deine Top-Songs erscheinen.")).weak());
                            } else {
                                for (idx, cnt) in top_tracks {
                                    self.draw_track_row(ui, idx, Some(cnt));
                                }
                            }
                        });
                    }
                    ActiveTab::AllSongs => {
                        ui.heading(tr_lang(self.language, "All Songs", "Alle Songs"));
                        ui.add(egui::TextEdit::singleline(&mut self.search_query).hint_text(tr_lang(self.language, "Search...", "Suchen...")));
                        ui.add_space(8.0);
                        let q = self.search_query.to_lowercase();
                        let indices: Vec<usize> = {
                            let Ok(eng) = self.engine.lock() else { return };
                            eng.tracks
                                .iter()
                                .enumerate()
                                .filter(|(_, t)| {
                                    q.is_empty()
                                        || t.title.to_lowercase().contains(&q)
                                        || t.artist.to_lowercase().contains(&q)
                                        || t.album.to_lowercase().contains(&q)
                                })
                                .map(|(i, _)| i)
                                .collect()
                        };
                        egui::ScrollArea::vertical().show(ui, |ui| {
                            for idx in indices {
                                self.draw_track_row(ui, idx, None);
                            }
                        });
                    }
                    ActiveTab::Favorites => {
                        ui.heading(tr_lang(self.language, "Favorites", "Favoriten"));
                        ui.add_space(8.0);
                        let indices: Vec<usize> = {
                            let Ok(eng) = self.engine.lock() else { return };
                            eng.tracks
                                .iter()
                                .enumerate()
                                .filter(|(_, t)| self.favorites.contains(&t.path))
                                .map(|(i, _)| i)
                                .collect()
                        };
                        egui::ScrollArea::vertical().show(ui, |ui| {
                            for idx in indices {
                                self.draw_track_row(ui, idx, None);
                            }
                        });
                    }
                    ActiveTab::FolderPlaylist(folder) => {
                        ui.heading(format!("📁 {}", folder));
                        ui.add_space(8.0);
                        let indices: Vec<usize> = {
                            let Ok(eng) = self.engine.lock() else { return };
                            eng.tracks
                                .iter()
                                .enumerate()
                                .filter(|(_, t)| t.folder_playlist == folder)
                                .map(|(i, _)| i)
                                .collect()
                        };
                        egui::ScrollArea::vertical().show(ui, |ui| {
                            for idx in indices {
                                self.draw_track_row(ui, idx, None);
                            }
                        });
                    }
                    ActiveTab::CustomPlaylist(name) => {
                        ui.heading(format!("☰ {}", name));
                        ui.add_space(8.0);
                        let paths = self.custom_playlists.get(&name).cloned().unwrap_or_default();
                        let indices: Vec<usize> = {
                            let Ok(eng) = self.engine.lock() else { return };
                            eng.tracks
                                .iter()
                                .enumerate()
                                .filter(|(_, t)| paths.contains(&t.path))
                                .map(|(i, _)| i)
                                .collect()
                        };
                        egui::ScrollArea::vertical().show(ui, |ui| {
                            for idx in indices {
                                self.draw_track_row(ui, idx, None);
                            }
                        });
                    }
                    ActiveTab::Settings => {
                        egui::ScrollArea::vertical().id_source("settings_scroll").show(ui, |ui| {
                            ui.heading(tr_lang(self.language, "Settings", "Einstellungen"));
                            ui.add_space(10.0);
                            ui.label(format!("{}: {}", tr_lang(self.language, "All-Time Listening Time", "All-Time Hörzeit"), all_time_str));
                            ui.add_space(12.0);

                            ui.label(egui::RichText::new(tr_lang(self.language, "Themes", "Themes")).size(17.0).strong());
                            ui.horizontal_wrapped(|ui| {
                                let themes = [
                                    (ThemeMode::LiquidGlass, "Liquid Glass"),
                                    (ThemeMode::AppleLight, "Apple Light"),
                                    (ThemeMode::DarkBlack, "Dark Black"),
                                    (ThemeMode::MidnightPurple, "Midnight Purple"),
                                    (ThemeMode::NordFrost, "Nord Frost"),
                                    (ThemeMode::EmeraldForest, "Emerald Forest"),
                                    (ThemeMode::SunsetAmber, "Sunset Amber"),
                                    (ThemeMode::CyberNeon, "Cyber Neon"),
                                    (ThemeMode::RoseGold, "Rose Gold"),
                                ];
                                for (mode, label) in themes {
                                    if ui.selectable_label(self.theme_mode == mode, label).clicked() {
                                        self.theme_mode = mode;
                                        self.persist_state();
                                    }
                                }
                            });

                            ui.add_space(12.0);
                            ui.checkbox(&mut self.lyrics_enabled, tr_lang(self.language, "Enable Lyrics", "Lyrics aktivieren"));
                            ui.checkbox(&mut self.online_avatars_enabled, tr_lang(self.language, "Online Artist Avatars", "Online Künstler-Avatare"));

                            ui.add_space(10.0);
                            ui.horizontal(|ui| {
                                ui.label(tr_lang(self.language, "Background image path:", "Hintergrundbild-Pfad:"));
                                ui.text_edit_singleline(&mut self.bg_image_path_input);
                                if ui.button(tr_lang(self.language, "Load", "Laden")).clicked() {
                                    if let Some((tex, cleaned)) = load_background_image(&self.bg_image_path_input, ctx) {
                                        self.bg_texture = Some(tex);
                                        self.bg_image_path_input = cleaned;
                                        self.persist_state();
                                    }
                                }
                            });

                            ui.add_space(16.0);
                            ui.separator();
                            ui.add_space(8.0);
                            ui.label(egui::RichText::new("Custom CSS (~/.lumen/theme.css)").size(17.0).strong());
                            ui.label(egui::RichText::new(format!("File: {}", config_dir(&self.music_dir).join("theme.css").display())).size(12.5).weak());
                            ui.add_space(6.0);
                            ui.add(
                                egui::TextEdit::multiline(&mut self.css_editor_text)
                                    .code_editor()
                                    .desired_rows(9)
                                    .desired_width(f32::INFINITY),
                            );
                            ui.add_space(6.0);
                            ui.horizontal(|ui| {
                                if ui.button(tr_lang(self.language, "Apply & Save CSS", "CSS anwenden & speichern")).clicked() {
                                    let css_path = config_dir(&self.music_dir).join("theme.css");
                                    let _ = fs::write(&css_path, &self.css_editor_text);
                                    self.css_theme = parse_css_variables(&self.css_editor_text);
                                }
                                if ui.button(tr_lang(self.language, "Reload from Disk", "Neu laden")).clicked() {
                                    let css_path = config_dir(&self.music_dir).join("theme.css");
                                    self.css_editor_text = fs::read_to_string(&css_path).unwrap_or_default();
                                    self.css_theme = parse_css_variables(&self.css_editor_text);
                                }
                            });

                            ui.add_space(16.0);
                            ui.separator();
                            ui.add_space(8.0);
                            ui.label(egui::RichText::new("JS Title Hook (hooks.js)").size(17.0).strong());
                            ui.add(
                                egui::TextEdit::multiline(&mut self.js_hooks)
                                    .code_editor()
                                    .desired_rows(6)
                                    .desired_width(f32::INFINITY),
                            );
                            if ui.button(tr_lang(self.language, "Save JS Hook", "JS Hook speichern")).clicked() {
                                let js_path = config_dir(&self.music_dir).join("hooks.js");
                                let _ = fs::write(&js_path, &self.js_hooks);
                            }
                        });
                    }
                    ActiveTab::Artists => {
                        ui.heading(tr_lang(self.language, "Artists", "Künstler"));
                        ui.add_space(8.0);
                        let artists: BTreeSet<String> = {
                            let Ok(eng) = self.engine.lock() else { return };
                            eng.tracks.iter().map(|t| t.artist.clone()).collect()
                        };
                        egui::ScrollArea::vertical().show(ui, |ui| {
                            for artist in artists {
                                if self.online_avatars_enabled && !self.requested_avatars.contains(&artist) {
                                    self.requested_avatars.insert(artist.clone());
                                    spawn_artist_avatar_fetch(&artist, &self.music_dir, self.avatar_tx.clone());
                                }
                                let av_tex = self.artist_avatars.get(&artist);
                                egui::Frame::none()
                                    .fill(Color32::from_rgba_unmultiplied(255, 255, 255, 10))
                                    .rounding(Rounding::same(12.0))
                                    .inner_margin(egui::Margin::symmetric(10.0, 8.0))
                                    .show(ui, |ui| {
                                        ui.horizontal(|ui| {
                                            draw_artwork(ui, 64.0, accent, av_tex, false);
                                            ui.add_space(12.0);
                                            if ui.add(
                                                egui::Label::new(
                                                    egui::RichText::new(&artist).size(18.0).strong()
                                                )
                                                .sense(Sense::click()),
                                            ).clicked() {
                                                self.active_tab = ActiveTab::ArtistDetail(artist.clone());
                                            }
                                        });
                                    });
                                ui.add_space(6.0);
                            }
                        });
                    }
                    ActiveTab::ArtistDetail(artist) => {
                        if ui.button("← Back").clicked() {
                            self.active_tab = ActiveTab::Artists;
                        }
                        ui.add_space(8.0);
                        ui.horizontal(|ui| {
                            let av_tex = self.artist_avatars.get(&artist);
                            draw_artwork(ui, 110.0, accent, av_tex, false);
                            ui.add_space(16.0);
                            ui.heading(egui::RichText::new(&artist).size(30.0).strong());
                        });
                        ui.add_space(10.0);
                        let indices: Vec<usize> = {
                            let Ok(eng) = self.engine.lock() else { return };
                            eng.tracks
                                .iter()
                                .enumerate()
                                .filter(|(_, t)| t.artist == artist)
                                .map(|(i, _)| i)
                                .collect()
                        };
                        egui::ScrollArea::vertical().show(ui, |ui| {
                            for idx in indices {
                                self.draw_track_row(ui, idx, None);
                            }
                        });
                    }
                    ActiveTab::Albums => {
                        ui.heading(tr_lang(self.language, "Albums", "Alben"));
                        let albums: BTreeSet<String> = {
                            let Ok(eng) = self.engine.lock() else { return };
                            eng.tracks.iter().map(|t| t.album.clone()).collect()
                        };
                        egui::ScrollArea::vertical().show(ui, |ui| {
                            for album in albums {
                                if ui.button(format!("▤ {}", album)).clicked() {
                                    self.active_tab = ActiveTab::AlbumDetail(album);
                                }
                            }
                        });
                    }
                    ActiveTab::AlbumDetail(album) => {
                        if ui.button("← Back").clicked() {
                            self.active_tab = ActiveTab::Albums;
                        }
                        ui.heading(&album);
                        let indices: Vec<usize> = {
                            let Ok(eng) = self.engine.lock() else { return };
                            eng.tracks
                                .iter()
                                .enumerate()
                                .filter(|(_, t)| t.album == album)
                                .map(|(i, _)| i)
                                .collect()
                        };
                        egui::ScrollArea::vertical().show(ui, |ui| {
                            for idx in indices {
                                self.draw_track_row(ui, idx, None);
                            }
                        });
                    }
                }
            });

        ctx.request_repaint_after(Duration::from_millis(250));
    }
}

fn main() -> eframe::Result<()> {
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([1180.0, 720.0])
            .with_title("Lumen Music"),
        ..Default::default()
    };
    eframe::run_native(
        "Lumen Music",
        options,
        Box::new(|cc| Ok(Box::new(LumenApp::new(cc)))),
    )
}
