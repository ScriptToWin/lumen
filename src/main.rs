use eframe::egui::{
    self, Color32, ColorImage, FontId, RichText, Rounding, Sense, Stroke, TextureHandle,
    TextureOptions, Vec2,
};
use id3::TagLike;
use rodio::buffer::SamplesBuffer;
use rodio::{Decoder, OutputStream, OutputStreamHandle, Sink, Source};
use souvlaki::{MediaControlEvent, MediaControls, MediaMetadata, MediaPlayback, PlatformConfig};
use std::collections::{BTreeMap, BTreeSet};
use std::env;
use std::fs::{self, File};
use std::io::BufReader;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

type PathList = Vec<PathBuf>;
type FavoriteSet = BTreeSet<PathBuf>;
type CustomPlaylistMap = BTreeMap<String, PathList>;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Language {
    English,
    German,
    Japanese,
    Spanish,
    French,
    Russian,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum RepeatMode {
    Off,
    All,
    One,
}

#[derive(Clone, PartialEq, Eq)]
enum ActiveTab {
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

#[derive(Clone)]
struct Track {
    title: String,
    artist: String,
    album: String,
    folder_playlist: String,
    extension: String,
    path: PathBuf,
    accent_color: Color32,
    cover: Option<TextureHandle>,
    duration: Option<Duration>,
}

// Shared audio & playback state so background threads can advance tracks when minimized
struct AudioEngine {
    tracks: Vec<Track>,
    current_track: Option<usize>,
    is_playing: bool,
    volume: f32,
    repeat_mode: RepeatMode,
    active_queue: Vec<usize>,
    current_samples: Vec<f32>,
    sample_rate: u32,
    channels: u16,
    playback_position: f32,
    track_duration: f32,
    playback_start_instant: Option<Instant>,
    stream_handle: OutputStreamHandle,
    sink: Option<Sink>,
    controls: Option<MediaControls>,
}

impl AudioEngine {
    fn perceived_volume(&self) -> f32 {
        (self.volume * self.volume).clamp(0.0, 1.0)
    }

    fn unload_current_samples(&mut self) {
        self.current_samples.clear();
        self.current_samples.shrink_to_fit();
    }

    fn update_mpris(&mut self) {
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

    fn play_track_from_position(&mut self, index: usize, start_secs: f32) {
        if index >= self.tracks.len() {
            return;
        }

        if let Some(old_sink) = self.sink.take() {
            old_sink.stop();
        }

        let track_path = self.tracks[index].path.clone();

        if self.current_track != Some(index) || self.current_samples.is_empty() {
            self.unload_current_samples();
            if let Ok(file) = File::open(&track_path) {
                if let Ok(decoder) = Decoder::new(BufReader::new(file)) {
                    self.sample_rate = decoder.sample_rate();
                    self.channels = decoder.channels();
                    self.current_samples = decoder.convert_samples::<f32>().collect();

                    if self.sample_rate > 0 && self.channels > 0 {
                        self.track_duration = self.current_samples.len() as f32
                        / (self.sample_rate as f32 * self.channels as f32);
                    } else {
                        self.track_duration = 0.0;
                    }
                    self.tracks[index].duration =
                    Some(Duration::from_secs_f32(self.track_duration));
                }
            }
        }

        let total_channels = self.channels as usize;
        let sample_offset =
        (start_secs * self.sample_rate as f32 * total_channels as f32) as usize;
        let sample_offset = sample_offset - (sample_offset % total_channels.max(1));
        let sample_offset = sample_offset.min(self.current_samples.len());

        let slice = self.current_samples[sample_offset..].to_vec();
        let source = SamplesBuffer::new(self.channels, self.sample_rate, slice);

        if let Ok(new_sink) = Sink::try_new(&self.stream_handle) {
            new_sink.set_volume(self.perceived_volume());
            new_sink.append(source);
            new_sink.play();
            self.sink = Some(new_sink);
            self.current_track = Some(index);
            self.is_playing = true;
            self.playback_position = start_secs;
            self.playback_start_instant = Some(Instant::now());
            self.update_mpris();
        }
    }

    fn play_track(&mut self, index: usize) {
        self.play_track_from_position(index, 0.0);
    }

    fn toggle_play_pause(&mut self) {
        if let Some(sink) = &self.sink {
            if self.is_playing {
                sink.pause();
                self.is_playing = false;
                if let Some(start) = self.playback_start_instant.take() {
                    self.playback_position += start.elapsed().as_secs_f32();
                }
            } else {
                sink.play();
                self.is_playing = true;
                self.playback_start_instant = Some(Instant::now());
            }
            self.update_mpris();
        } else if !self.tracks.is_empty() {
            let first = self.active_queue.first().copied().unwrap_or(0);
            self.play_track(first);
        }
    }

    fn pause(&mut self) {
        if self.is_playing {
            if let Some(sink) = &self.sink {
                sink.pause();
                self.is_playing = false;
                if let Some(start) = self.playback_start_instant.take() {
                    self.playback_position += start.elapsed().as_secs_f32();
                }
                self.update_mpris();
            }
        }
    }

    fn resume(&mut self) {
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

    fn next_track(&mut self) {
        if self.active_queue.is_empty() {
            return;
        }
        let pos = self
        .current_track
        .and_then(|curr| self.active_queue.iter().position(|&i| i == curr))
        .unwrap_or(0);
        let next_pos = (pos + 1) % self.active_queue.len();
        let next_idx = self.active_queue[next_pos];
        self.play_track(next_idx);
    }

    fn prev_track(&mut self) {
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
        let prev_idx = self.active_queue[prev_pos];
        self.play_track(prev_idx);
    }

    fn handle_track_finished(&mut self) {
        self.unload_current_samples();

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
                    let next_idx = self.active_queue[next_pos];
                    self.play_track(next_idx);
                } else {
                    let first = self.active_queue[0];
                    self.play_track(first);
                }
            }
            RepeatMode::Off => {
                if let Some(pos) = current_queue_pos {
                    if pos + 1 < self.active_queue.len() {
                        let next_idx = self.active_queue[pos + 1];
                        self.play_track(next_idx);
                    } else {
                        self.is_playing = false;
                        self.playback_position = self.track_duration;
                        self.update_mpris();
                    }
                } else {
                    let first = self.active_queue[0];
                    self.play_track(first);
                }
            }
        }
    }
}

struct LumenApp {
    folder_playlists: Vec<String>,
    custom_playlists: CustomPlaylistMap,
    new_playlist_name: String,
    favorites: FavoriteSet,
    active_tab: ActiveTab,
    language: Language,
    search_query: String,
    music_dir: PathBuf,

    // Settings & Features
    online_avatars_enabled: bool,
    lyrics_enabled: bool,
    current_lyrics: Arc<Mutex<String>>,
    lyrics_track_path: Option<PathBuf>,

    // Shared Engine & Audio Output
    engine: Arc<Mutex<AudioEngine>>,
    _stream: OutputStream,
    mpris_rx: Receiver<MediaControlEvent>,
}

impl LumenApp {
    fn new(cc: &eframe::CreationContext<'_>) -> Self {
        Self::configure_fonts(&cc.egui_ctx);
        Self::configure_apple_theme(&cc.egui_ctx);

        let (_stream, stream_handle) =
        OutputStream::try_default().expect("Failed to initialize audio output");

        let music_dir = Self::resolve_music_dir();
        let (tracks, folder_playlists) = Self::scan_music_folder(&music_dir, &cc.egui_ctx);
        let initial_queue: Vec<usize> = (0..tracks.len()).collect();

        // Setup KDE / MPRIS D-Bus Media Controls
        let (mpris_tx, mpris_rx) = mpsc::channel();
        let config = PlatformConfig {
            dbus_name: "lumen",
            display_name: "Lumen",
            hwnd: None,
        };
        let mut controls = MediaControls::new(config).ok();
        if let Some(ref mut ctrl) = controls {
            let tx = mpris_tx.clone();
            let _ = ctrl.attach(move |event: MediaControlEvent| {
                let _ = tx.send(event);
            });
        }

        let engine = Arc::new(Mutex::new(AudioEngine {
            tracks,
            current_track: None,
            is_playing: false,
            volume: 0.75,
            repeat_mode: RepeatMode::All, // Default All so playlists/queues continue automatically
            active_queue: initial_queue,
            current_samples: Vec::new(),
                                         sample_rate: 44100,
                                         channels: 2,
                                         playback_position: 0.0,
                                         track_duration: 0.0,
                                         playback_start_instant: None,
                                         stream_handle,
                                         sink: None,
                                         controls,
        }));

        let mut app = Self {
            folder_playlists,
            custom_playlists: CustomPlaylistMap::new(),
            new_playlist_name: String::new(),
            favorites: FavoriteSet::new(),
            active_tab: ActiveTab::Home,
            language: Language::English,
            search_query: String::new(),
            music_dir,
            online_avatars_enabled: false,
            lyrics_enabled: false,
            current_lyrics: Arc::new(Mutex::new(String::new())),
            lyrics_track_path: None,
            engine: Arc::clone(&engine),
            _stream,
            mpris_rx,
        };

        app.load_state();
        if app.custom_playlists.is_empty() {
            app.custom_playlists
            .insert(String::from("Chill Mix"), PathList::new());
        }

        // BACKGROUND THREAD: Advances songs even when minimized/unfocused on Linux/KDE
        let bg_engine = Arc::clone(&app.engine);
        let bg_ctx = cc.egui_ctx.clone();
        std::thread::spawn(move || loop {
            std::thread::sleep(Duration::from_millis(120));
            if let Ok(mut eng) = bg_engine.lock() {
                if eng.is_playing {
                    let mut finished = false;
                    if let Some(start) = eng.playback_start_instant {
                        let pos = eng.playback_position + start.elapsed().as_secs_f32();
                        if pos >= eng.track_duration && eng.track_duration > 0.0 {
                            finished = true;
                        }
                    }
                    if let Some(sink) = &eng.sink {
                        if sink.empty() {
                            finished = true;
                        }
                    }
                    if finished {
                        eng.handle_track_finished();
                        bg_ctx.request_repaint();
                    }
                }
            }
        });

        app
    }

    fn config_dir(&self) -> PathBuf {
        let dir = self.music_dir.join(".lumen");
        let _ = fs::create_dir_all(&dir);
        dir
    }

    fn save_state(&self) {
        let dir = self.config_dir();
        let fav_path = dir.join("favorites.txt");
        let fav_content = self
        .favorites
        .iter()
        .map(|p| p.to_string_lossy().to_string())
        .collect::<Vec<_>>()
        .join("\n");
        let _ = fs::write(fav_path, fav_content);

        let vol = self.engine.lock().map(|e| e.volume).unwrap_or(0.75);
        let settings_path = dir.join("settings.txt");
        let _ = fs::write(
            settings_path,
            format!(
                "volume={}\nlanguage={:?}\nonline_avatars={}\nlyrics_enabled={}\n",
                vol, self.language, self.online_avatars_enabled, self.lyrics_enabled
            ),
        );

        let pl_path = dir.join("playlists.txt");
        let mut pl_content = String::new();
        for (name, paths) in &self.custom_playlists {
            pl_content.push_str(&format!("[{}]\n", name));
            for p in paths {
                pl_content.push_str(&format!("{}\n", p.to_string_lossy()));
            }
        }
        let _ = fs::write(pl_path, pl_content);
    }

    fn load_state(&mut self) {
        let dir = self.config_dir();

        let settings_path = dir.join("settings.txt");
        if let Ok(content) = fs::read_to_string(settings_path) {
            for line in content.lines() {
                if let Some(val) = line.strip_prefix("volume=") {
                    if let Ok(v) = val.parse::<f32>() {
                        if let Ok(mut eng) = self.engine.lock() {
                            eng.volume = v.clamp(0.0, 1.0);
                        }
                    }
                }
                if let Some(val) = line.strip_prefix("online_avatars=") {
                    self.online_avatars_enabled = val.trim() == "true";
                }
                if let Some(val) = line.strip_prefix("lyrics_enabled=") {
                    self.lyrics_enabled = val.trim() == "true";
                }
                if let Some(val) = line.strip_prefix("language=") {
                    match val.trim() {
                        "German" => self.language = Language::German,
                        "Japanese" => self.language = Language::Japanese,
                        "Spanish" => self.language = Language::Spanish,
                        "French" => self.language = Language::French,
                        "Russian" => self.language = Language::Russian,
                        _ => self.language = Language::English,
                    }
                }
            }
        }

        let fav_path = dir.join("favorites.txt");
        if let Ok(content) = fs::read_to_string(fav_path) {
            for line in content.lines() {
                let p = PathBuf::from(line.trim());
                if !p.as_os_str().is_empty() && p.exists() {
                    self.favorites.insert(p);
                }
            }
        }

        let pl_path = dir.join("playlists.txt");
        if let Ok(content) = fs::read_to_string(pl_path) {
            let mut current_pl = None;
            for line in content.lines() {
                let line = line.trim();
                if line.starts_with('[') && line.ends_with(']') {
                    let name = &line[1..line.len() - 1];
                    current_pl = Some(name.to_string());
                    self.custom_playlists.entry(name.to_string()).or_default();
                } else if let Some(ref pl) = current_pl {
                    if !line.is_empty() {
                        let p = PathBuf::from(line);
                        self.custom_playlists
                        .entry(pl.clone())
                        .or_default()
                        .push(p);
                    }
                }
            }
        }
    }

    fn trigger_lyrics_fetch(&mut self, track_path: &Path, artist: &str, title: &str, duration: f32) {
        if !self.lyrics_enabled {
            return;
        }
        if self.lyrics_track_path.as_deref() == Some(track_path) {
            return;
        }
        self.lyrics_track_path = Some(track_path.to_path_buf());

        if let Ok(mut l) = self.current_lyrics.lock() {
            *l = self
            .tr(
                "Loading lyrics...",
                "Lade Lyrics...",
                "歌詞を読み込み中...",
                "Cargando letras...",
                "Chargement...",
                "Загрузка текста...",
            )
            .to_string();
        }

        let lyrics_arc = Arc::clone(&self.current_lyrics);
        let artist_c = artist.to_string();
        let title_c = title.to_string();
        let not_found_msg = self
        .tr(
            "No lyrics found.",
            "Keine Lyrics gefunden.",
            "歌詞が見つかりません",
            "Sin letras",
            "Aucunes paroles",
            "Текст не найден",
        )
        .to_string();

        std::thread::spawn(move || {
            let agent = ureq::AgentBuilder::new()
            .timeout(Duration::from_secs(4))
            .build();
            let url = format!(
                "https://lrclib.net/api/get?artist_name={}&track_name={}&duration={}",
                urlencoding::encode(&artist_c),
                              urlencoding::encode(&title_c),
                              duration as u32
            );

            let mut found_text = None;
            if let Ok(resp) = agent.get(&url).call() {
                if let Ok(json) = resp.into_json::<serde_json::Value>() {
                    if let Some(synced) = json.get("syncedLyrics").and_then(|v| v.as_str()) {
                        if !synced.trim().is_empty() {
                            found_text = Some(synced.to_string());
                        }
                    }
                    if found_text.is_none() {
                        if let Some(plain) = json.get("plainLyrics").and_then(|v| v.as_str()) {
                            if !plain.trim().is_empty() {
                                found_text = Some(plain.to_string());
                            }
                        }
                    }
                }
            }

            if found_text.is_none() {
                let search_url = format!(
                    "https://lrclib.net/api/search?q={}",
                    urlencoding::encode(&format!("{} {}", artist_c, title_c))
                );
                if let Ok(resp2) = agent.get(&search_url).call() {
                    if let Ok(arr) = resp2.into_json::<Vec<serde_json::Value>>() {
                        if let Some(first) = arr.first() {
                            if let Some(synced) =
                                first.get("syncedLyrics").and_then(|v| v.as_str())
                                {
                                    if !synced.trim().is_empty() {
                                        found_text = Some(synced.to_string());
                                    }
                                }
                                if found_text.is_none() {
                                    if let Some(plain) =
                                        first.get("plainLyrics").and_then(|v| v.as_str())
                                        {
                                            if !plain.trim().is_empty() {
                                                found_text = Some(plain.to_string());
                                            }
                                        }
                                }
                        }
                    }
                }
            }

            if let Ok(mut l) = lyrics_arc.lock() {
                *l = found_text.unwrap_or(not_found_msg);
            }
        });
    }

    fn tr<'a>(
        &self,
        en: &'a str,
        de: &'a str,
        ja: &'a str,
        es: &'a str,
        fr: &'a str,
        ru: &'a str,
    ) -> &'a str {
        match self.language {
            Language::English => en,
            Language::German => de,
            Language::Japanese => ja,
            Language::Spanish => es,
            Language::French => fr,
            Language::Russian => ru,
        }
    }

    fn resolve_music_dir() -> PathBuf {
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

    fn find_font_file(root: &Path, patterns: &[&str]) -> Option<PathBuf> {
        let entries = fs::read_dir(root).ok()?;
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                if let Some(found) = Self::find_font_file(&path, patterns) {
                    return Some(found);
                }
            } else if let Some(name) = path.file_name().and_then(|s| s.to_str()) {
                let lower = name.to_lowercase();
                if (lower.ends_with(".ttf") || lower.ends_with(".otf") || lower.ends_with(".ttc"))
                    && patterns.iter().any(|p| lower.contains(p))
                    {
                        return Some(path);
                    }
            }
        }
        None
    }

    fn configure_fonts(ctx: &egui::Context) {
        let mut fonts = egui::FontDefinitions::default();
        let font_roots = vec![
            Path::new("/usr/share/fonts"),
            Path::new("/usr/local/share/fonts"),
            Path::new("/Library/Fonts"),
            Path::new("C:\\Windows\\Fonts"),
        ];

        let mut loaded_ui = false;
        let mut loaded_cjk = false;

        for root in font_roots {
            if !root.exists() {
                continue;
            }
            if !loaded_ui {
                if let Some(ui_path) = Self::find_font_file(
                    root,
                    &[
                        "inter-regular",
                        "notosans-regular",
                        "notosans[wght]",
                        "cantarell",
                        "liberationsans-regular",
                        "segoe ui",
                    ],
                ) {
                    if let Ok(data) = fs::read(ui_path) {
                        fonts
                        .font_data
                        .insert("system_ui".to_owned(), egui::FontData::from_owned(data));
                        fonts
                        .families
                        .entry(egui::FontFamily::Proportional)
                        .or_default()
                        .insert(0, "system_ui".to_owned());
                        loaded_ui = true;
                    }
                }
            }
            if !loaded_cjk {
                if let Some(cjk_path) = Self::find_font_file(
                    root,
                    &[
                        "notosanscjk",
                        "notosansjp",
                        "ipag",
                        "takao",
                        "wqy",
                        "mplus",
                        "malgun",
                        "dejavusans",
                    ],
                ) {
                    if let Ok(data) = fs::read(cjk_path) {
                        fonts
                        .font_data
                        .insert("cjk_font".to_owned(), egui::FontData::from_owned(data));
                        fonts
                        .families
                        .entry(egui::FontFamily::Proportional)
                        .or_default()
                        .push("cjk_font".to_owned());
                        fonts
                        .families
                        .entry(egui::FontFamily::Monospace)
                        .or_default()
                        .push("cjk_font".to_owned());
                        loaded_cjk = true;
                    }
                }
            }
        }
        ctx.set_fonts(fonts);
    }

    fn configure_apple_theme(ctx: &egui::Context) {
        let mut visuals = egui::Visuals::light();
        visuals.panel_fill = Color32::from_rgb(250, 250, 252);
        visuals.window_fill = Color32::WHITE;
        visuals.widgets.noninteractive.bg_fill = Color32::WHITE;
        visuals.widgets.inactive.bg_fill = Color32::from_rgb(242, 242, 247);
        visuals.widgets.hovered.bg_fill = Color32::from_rgb(230, 230, 235);
        visuals.widgets.active.bg_fill = Color32::from_rgb(250, 45, 72);
        visuals.selection.bg_fill = Color32::from_rgb(250, 45, 72);
        ctx.set_visuals(visuals);
    }

    fn scan_music_folder(dir: &Path, ctx: &egui::Context) -> (Vec<Track>, Vec<String>) {
        let mut tracks = Vec::new();
        let mut playlist_set = BTreeSet::new();
        let palette = [
            Color32::from_rgb(250, 45, 72),
            Color32::from_rgb(0, 122, 255),
            Color32::from_rgb(175, 82, 222),
            Color32::from_rgb(255, 149, 0),
            Color32::from_rgb(52, 199, 89),
            Color32::from_rgb(90, 200, 250),
        ];

        Self::collect_tracks(dir, dir, &mut tracks, &mut playlist_set, &palette, ctx);
        tracks.sort_by(|a, b| a.title.to_lowercase().cmp(&b.title.to_lowercase()));
        let playlists = playlist_set.into_iter().collect::<Vec<_>>();
        (tracks, playlists)
    }

    fn collect_tracks(
        root_dir: &Path,
        current_dir: &Path,
        tracks: &mut Vec<Track>,
        playlist_set: &mut BTreeSet<String>,
        palette: &[Color32],
        ctx: &egui::Context,
    ) {
        if let Ok(entries) = fs::read_dir(current_dir) {
            for entry in entries.flatten() {
                let path = entry.path();
                if path.is_dir() {
                    Self::collect_tracks(root_dir, &path, tracks, playlist_set, palette, ctx);
                } else if path.is_file() {
                    if let Some(ext) = path.extension().and_then(|s| s.to_str()) {
                        let ext_lower = ext.to_lowercase();
                        if ext_lower == "mp3" || ext_lower == "wav" {
                            let raw_stem = path
                            .file_stem()
                            .and_then(|s| s.to_str())
                            .unwrap_or("Unknown Track");
                            let mut title = raw_stem.to_string();
                            let mut artist = String::from("Unknown Artist");
                            let mut album = String::from("Unknown Album");
                            let mut cover = None;
                            let mut duration = None;

                            if ext_lower == "mp3" {
                                if let Ok(tag) = id3::Tag::read_from_path(&path) {
                                    if let Some(t) = tag.title() {
                                        if !t.trim().is_empty() {
                                            title = t.trim().to_string();
                                        }
                                    }
                                    if let Some(a) = tag.artist() {
                                        if !a.trim().is_empty() {
                                            artist = a.trim().to_string();
                                        }
                                    }
                                    if let Some(al) = tag.album() {
                                        if !al.trim().is_empty() {
                                            album = al.trim().to_string();
                                        }
                                    }
                                    if let Some(pic) = tag.pictures().next() {
                                        if let Ok(dyn_img) = image::load_from_memory(&pic.data) {
                                            let thumb = dyn_img.thumbnail(256, 256);
                                            let rgba = thumb.to_rgba8();
                                            let size =
                                            [rgba.width() as usize, rgba.height() as usize];
                                            let color_img = ColorImage::from_rgba_unmultiplied(
                                                size,
                                                rgba.as_flat_samples().as_slice(),
                                            );
                                            cover = Some(ctx.load_texture(
                                                format!("cover_{}", tracks.len()),
                                                    color_img,
                                                    TextureOptions::LINEAR,
                                            ));
                                        }
                                    }
                                }
                            }

                            if let Ok(file) = File::open(&path) {
                                if let Ok(decoder) = Decoder::new(BufReader::new(file)) {
                                    if let Some(dur) = decoder.total_duration() {
                                        duration = Some(dur);
                                    }
                                }
                            }

                            let folder_playlist = if current_dir == root_dir {
                                String::from("General")
                            } else {
                                current_dir
                                .file_name()
                                .and_then(|s| s.to_str())
                                .unwrap_or("Folder")
                                .to_string()
                            };
                            playlist_set.insert(folder_playlist.clone());
                            let color_idx = tracks.len() % palette.len();
                            tracks.push(Track {
                                title,
                                artist,
                                album,
                                folder_playlist,
                                extension: ext_lower.to_uppercase(),
                                        path,
                                        accent_color: palette[color_idx],
                                        cover,
                                        duration,
                            });
                        }
                    }
                }
            }
        }
    }

    fn compute_active_queue(&self, tracks: &[Track]) -> Vec<usize> {
        let query_lower = self.search_query.to_lowercase();
        let mut queue = Vec::new();

        match &self.active_tab {
            ActiveTab::CustomPlaylist(pl_name) => {
                if let Some(paths) = self.custom_playlists.get(pl_name) {
                    for path in paths {
                        if let Some(track_idx) = tracks.iter().position(|t| &t.path == path) {
                            let t = &tracks[track_idx];
                            if query_lower.is_empty()
                                || t.title.to_lowercase().contains(&query_lower)
                                || t.artist.to_lowercase().contains(&query_lower)
                                {
                                    queue.push(track_idx);
                                }
                        }
                    }
                }
            }
            ActiveTab::Favorites => {
                for (idx, t) in tracks.iter().enumerate() {
                    if self.favorites.contains(&t.path) {
                        if query_lower.is_empty()
                            || t.title.to_lowercase().contains(&query_lower)
                            || t.artist.to_lowercase().contains(&query_lower)
                            {
                                queue.push(idx);
                            }
                    }
                }
            }
            ActiveTab::FolderPlaylist(pl) => {
                for (idx, t) in tracks.iter().enumerate() {
                    if &t.folder_playlist == pl {
                        if query_lower.is_empty()
                            || t.title.to_lowercase().contains(&query_lower)
                            || t.artist.to_lowercase().contains(&query_lower)
                            {
                                queue.push(idx);
                            }
                    }
                }
            }
            ActiveTab::ArtistDetail(artist_name) => {
                for (idx, t) in tracks.iter().enumerate() {
                    if &t.artist == artist_name {
                        if query_lower.is_empty()
                            || t.title.to_lowercase().contains(&query_lower)
                            || t.artist.to_lowercase().contains(&query_lower)
                            {
                                queue.push(idx);
                            }
                    }
                }
            }
            ActiveTab::AlbumDetail(album_name) => {
                for (idx, t) in tracks.iter().enumerate() {
                    if &t.album == album_name {
                        if query_lower.is_empty()
                            || t.title.to_lowercase().contains(&query_lower)
                            || t.artist.to_lowercase().contains(&query_lower)
                            {
                                queue.push(idx);
                            }
                    }
                }
            }
            _ => {
                for (idx, t) in tracks.iter().enumerate() {
                    if query_lower.is_empty()
                        || t.title.to_lowercase().contains(&query_lower)
                        || t.artist.to_lowercase().contains(&query_lower)
                        {
                            queue.push(idx);
                        }
                }
            }
        }
        queue
    }

    fn format_time(secs: f32) -> String {
        let total_secs = secs.max(0.0) as u64;
        let mins = total_secs / 60;
        let s = total_secs % 60;
        format!("{:02}:{:02}", mins, s)
    }

    fn draw_artwork(
        ui: &mut egui::Ui,
        size: f32,
        color: Color32,
        cover: Option<&TextureHandle>,
        is_active: bool,
    ) {
        let (rect, _) = ui.allocate_exact_size(Vec2::splat(size), Sense::hover());
        let painter = ui.painter();
        let rounding = Rounding::same(size * 0.16);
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
                Stroke::new(1.0_f32, Color32::from_black_alpha(25)),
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
}

impl eframe::App for LumenApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        // Handle incoming KDE Plasma / MPRIS D-Bus widget events
        while let Ok(event) = self.mpris_rx.try_recv() {
            if let Ok(mut eng) = self.engine.lock() {
                match event {
                    MediaControlEvent::Play => eng.resume(),
                    MediaControlEvent::Pause => eng.pause(),
                    MediaControlEvent::Toggle => eng.toggle_play_pause(),
                    MediaControlEvent::Next => eng.next_track(),
                    MediaControlEvent::Previous => eng.prev_track(),
                    MediaControlEvent::Stop => {
                        eng.pause();
                        eng.playback_position = 0.0;
                    }
                    _ => {}
                }
            }
        }

        // Sync active queue & trigger lyrics if track changed in background
        let mut lyrics_request: Option<(PathBuf, String, String, f32)> = None;
        if let Ok(mut eng) = self.engine.lock() {
            eng.active_queue = self.compute_active_queue(&eng.tracks);
            if let Some(idx) = eng.current_track {
                if let Some(t) = eng.tracks.get(idx) {
                    lyrics_request = Some((
                        t.path.clone(),
                                           t.artist.clone(),
                                           t.title.clone(),
                                           eng.track_duration,
                    ));
                }
            }
        }
        if let Some((path, artist, title, dur)) = lyrics_request {
            self.trigger_lyrics_fetch(&path, &artist, &title, dur);
        }

        let is_playing_now = self.engine.lock().map(|e| e.is_playing).unwrap_or(false);
        ctx.request_repaint_after(Duration::from_millis(if is_playing_now { 40 } else { 200 }));

        // 1. LEFT SIDEBAR
        egui::SidePanel::left("sidebar_nav")
        .exact_width(210.0)
        .resizable(false)
        .frame(
            egui::Frame::none()
            .fill(Color32::from_rgb(245, 245, 247))
            .stroke(Stroke::new(1.0_f32, Color32::from_rgb(228, 228, 233)))
            .inner_margin(egui::Margin::symmetric(14.0, 16.0)),
        )
        .show(ctx, |ui| {
            ui.label(
                RichText::new("Lumen")
                .font(FontId::proportional(22.0))
                .strong()
                .color(Color32::from_rgb(29, 29, 31)),
            );
            ui.add_space(14.0);

            let home_lbl = self.tr("Home", "Startseite", "ホーム", "Inicio", "Accueil", "Главная");
            let all_lbl = self.tr(
                "All Songs",
                "Alle Lieder",
                "すべての曲",
                "Todas las canciones",
                "Toutes les chansons",
                "Все треки",
            );
            let fav_lbl = self.tr(
                "Favorites",
                "Favoriten",
                "お気に入り",
                "Favoritos",
                "Favoris",
                "Избранное",
            );
            let art_lbl = self.tr(
                "Artists",
                "Künstler",
                "アーティスト",
                "Artistas",
                "Artistes",
                "Исполнители",
            );
            let alb_lbl = self.tr("Albums", "Alben", "アルバム", "Álbumes", "Albums", "Альбомы");

            let nav_items = [
                (ActiveTab::Home, home_lbl),
              (ActiveTab::AllSongs, all_lbl),
              (ActiveTab::Favorites, fav_lbl),
              (ActiveTab::Artists, art_lbl),
              (ActiveTab::Albums, alb_lbl),
            ];

            for (tab, label) in nav_items {
                let selected = self.active_tab == tab;
                let fill = if selected {
                    Color32::from_rgb(250, 45, 72)
                } else {
                    Color32::TRANSPARENT
                };
                let text_color = if selected {
                    Color32::WHITE
                } else {
                    Color32::from_rgb(29, 29, 31)
                };
                if ui
                    .add(
                        egui::Button::new(RichText::new(label).size(13.5).color(text_color))
                        .fill(fill)
                        .rounding(Rounding::same(8.0))
                        .min_size(Vec2::new(ui.available_width(), 30.0)),
                    )
                    .clicked()
                    {
                        self.active_tab = tab;
                    }
                    ui.add_space(3.0);
            }

            ui.add_space(12.0);
            ui.label(
                RichText::new(self.tr(
                    "PLAYLISTS",
                    "PLAYLISTEN",
                    "プレイリスト",
                    "LISTAS",
                    "LISTES",
                    "ПЛЕЙЛИСТЫ",
                ))
                .size(11.0)
                .strong()
                .color(Color32::from_rgb(134, 134, 139)),
            );
            ui.add_space(5.0);

            ui.horizontal(|ui| {
                let hint_new_pl = self
                .tr(
                    "New playlist...",
                    "Neue Playlist...",
                    "新しいプレイリスト...",
                    "Nueva lista...",
                    "Nouvelle liste...",
                    "Новый плейлист...",
                )
                .to_string();
                ui.add(
                    egui::TextEdit::singleline(&mut self.new_playlist_name)
                    .hint_text(hint_new_pl)
                    .desired_width(136.0),
                );
                if ui
                    .add(
                        egui::Button::new(
                            RichText::new("+").strong().color(Color32::WHITE),
                        )
                        .fill(Color32::from_rgb(250, 45, 72))
                        .rounding(Rounding::same(6.0))
                        .min_size(Vec2::new(26.0, 24.0)),
                    )
                    .clicked()
                    {
                        let trimmed = self.new_playlist_name.trim().to_string();
                        if !trimmed.is_empty() {
                            self.custom_playlists.entry(trimmed).or_default();
                            self.new_playlist_name.clear();
                            self.save_state();
                        }
                    }
            });

            ui.add_space(6.0);
            let custom_names = self.custom_playlists.keys().cloned().collect::<Vec<_>>();
            egui::ScrollArea::vertical()
            .id_source("pl_scroll")
            .max_height(180.0)
            .show(ui, |ui| {
                for pl in &custom_names {
                    let count =
                    self.custom_playlists.get(pl).map(|v| v.len()).unwrap_or(0);
                    let tab = ActiveTab::CustomPlaylist(pl.clone());
                    let selected = self.active_tab == tab;
                    let fill = if selected {
                        Color32::from_rgb(250, 45, 72)
                    } else {
                        Color32::TRANSPARENT
                    };
                    let text_color = if selected {
                        Color32::WHITE
                    } else {
                        Color32::from_rgb(29, 29, 31)
                    };
                    if ui
                        .add(
                            egui::Button::new(
                                RichText::new(format!("{} ({})", pl, count))
                                .size(13.0)
                                .color(text_color),
                            )
                            .fill(fill)
                            .rounding(Rounding::same(8.0))
                            .min_size(Vec2::new(ui.available_width(), 28.0)),
                        )
                        .clicked()
                        {
                            self.active_tab = tab;
                        }
                        ui.add_space(2.0);
                }
            });

            ui.with_layout(egui::Layout::bottom_up(egui::Align::Min), |ui| {
                let selected = self.active_tab == ActiveTab::Settings;
                let fill = if selected {
                    Color32::from_rgb(250, 45, 72)
                } else {
                    Color32::WHITE
                };
                let text_color = if selected {
                    Color32::WHITE
                } else {
                    Color32::from_rgb(29, 29, 31)
                };
                let settings_lbl = self.tr(
                    "Settings",
                    "Einstellungen",
                    "設定",
                    "Configuración",
                    "Paramètres",
                    "Настройки",
                );
                if ui
                    .add(
                        egui::Button::new(
                            RichText::new(settings_lbl).size(13.5).color(text_color),
                        )
                        .fill(fill)
                        .rounding(Rounding::same(8.0))
                        .min_size(Vec2::new(ui.available_width(), 34.0)),
                    )
                    .clicked()
                    {
                        self.active_tab = ActiveTab::Settings;
                    }
            });
        });

        // 2. RIGHT SIDEBAR (NOW PLAYING & VOLUME)
        egui::SidePanel::right("now_playing_panel")
        .exact_width(260.0)
        .resizable(false)
        .frame(
            egui::Frame::none()
            .fill(Color32::WHITE)
            .stroke(Stroke::new(1.0_f32, Color32::from_rgb(228, 228, 233)))
            .inner_margin(egui::Margin::symmetric(16.0, 20.0)),
        )
        .show(ctx, |ui| {
            let (
                current_track_info,
                 is_playing,
                 mut current_pos,
                 track_duration,
                 mut volume,
            ) = {
                let eng = self.engine.lock().unwrap();
                let info = eng.current_track.and_then(|idx| {
                    eng.tracks.get(idx).map(|t| {
                        (
                            idx,
                         t.title.clone(),
                         t.artist.clone(),
                         t.accent_color,
                         t.cover.clone(),
                        )
                    })
                });
                let mut pos = eng.playback_position;
                if eng.is_playing {
                    if let Some(start) = eng.playback_start_instant {
                        pos += start.elapsed().as_secs_f32();
                    }
                }
                pos = pos.clamp(0.0, eng.track_duration.max(0.01));
                (info, eng.is_playing, pos, eng.track_duration, eng.volume)
            };

            ui.vertical_centered(|ui| {
                ui.label(
                    RichText::new(self.tr(
                        "NOW PLAYING",
                        "WIEDERGABE",
                        "再生中",
                        "REPRODUCIENDO",
                        "EN COURS",
                        "СЕЙЧАС ИГРАЕТ",
                    ))
                    .size(11.0)
                    .strong()
                    .color(Color32::from_rgb(134, 134, 139)),
                );
                ui.add_space(14.0);

                if let Some((_idx, title, artist, accent_color, cover)) = &current_track_info
                {
                    Self::draw_artwork(ui, 160.0, *accent_color, cover.as_ref(), is_playing);
                    ui.add_space(14.0);
                    ui.add(
                        egui::Label::new(
                            RichText::new(title)
                            .size(15.0)
                            .strong()
                            .color(Color32::from_rgb(29, 29, 31)),
                        )
                        .truncate(),
                    );
                    ui.add_space(2.0);
                    ui.add(
                        egui::Label::new(
                            RichText::new(artist)
                            .size(12.5)
                            .color(Color32::from_rgb(134, 134, 139)),
                        )
                        .truncate(),
                    );

                    if self.lyrics_enabled {
                        ui.add_space(10.0);
                        egui::Frame::none()
                        .fill(Color32::from_rgb(245, 245, 247))
                        .rounding(Rounding::same(8.0))
                        .inner_margin(egui::Margin::same(8.0))
                        .show(ui, |ui| {
                            ui.set_width(220.0);
                            let lyrics_text = self
                            .current_lyrics
                            .lock()
                            .map(|l| l.clone())
                            .unwrap_or_default();
                            egui::ScrollArea::vertical()
                            .max_height(110.0)
                            .show(ui, |ui| {
                                ui.label(
                                    RichText::new(lyrics_text)
                                    .size(11.0)
                                    .color(Color32::from_rgb(60, 60, 65)),
                                );
                            });
                        });
                    }
                } else {
                    Self::draw_artwork(
                        ui,
                        160.0,
                        Color32::from_rgb(230, 230, 235),
                                       None,
                                       false,
                    );
                    ui.add_space(14.0);
                    ui.label(
                        RichText::new(self.tr(
                            "Not Playing",
                            "Keine Wiedergabe",
                            "再生していません",
                            "Sin reproducción",
                            "Aucune lecture",
                            "Ничего не играет",
                        ))
                        .size(15.0)
                        .strong()
                        .color(Color32::from_rgb(134, 134, 139)),
                    );
                }

                ui.add_space(14.0);

                // Centered Progress Bar
                ui.horizontal(|ui| {
                    let row_w = 195.0;
                    ui.add_space((ui.available_width() - row_w).max(0.0) / 2.0);
                    ui.label(
                        RichText::new(Self::format_time(current_pos))
                        .size(11.0)
                        .color(Color32::from_rgb(134, 134, 139)),
                    );
                    let slider = egui::Slider::new(
                        &mut current_pos,
                        0.0..=track_duration.max(0.01),
                    )
                    .show_value(false)
                    .trailing_fill(true);
                    let slider_resp = ui.add_sized(Vec2::new(115.0, 14.0), slider);
                    ui.label(
                        RichText::new(Self::format_time(track_duration))
                        .size(11.0)
                        .color(Color32::from_rgb(134, 134, 139)),
                    );

                    if slider_resp.drag_stopped() || slider_resp.clicked() {
                        if let Some((idx, _, _, _, _)) = current_track_info {
                            if let Ok(mut eng) = self.engine.lock() {
                                eng.play_track_from_position(idx, current_pos);
                            }
                        }
                    }
                });

                ui.add_space(16.0);

                // FIXED: Exact centered playback controls directly under slider
                ui.horizontal(|ui| {
                    let btn_group_width = 128.0;
                    ui.add_space((ui.available_width() - btn_group_width).max(0.0) / 2.0);

                    if ui
                        .add_sized(
                            Vec2::new(32.0, 34.0),
                                   egui::Button::new(
                                       RichText::new("⏮")
                                       .size(16.0)
                                       .color(Color32::from_rgb(29, 29, 31)),
                                   )
                                   .frame(false),
                        )
                        .clicked()
                        {
                            if let Ok(mut eng) = self.engine.lock() {
                                eng.prev_track();
                            }
                        }

                        ui.add_space(8.0);

                        let play_icon = if is_playing { "⏸" } else { "▶" };
                        let play_btn = egui::Button::new(
                            RichText::new(play_icon).size(15.0).color(Color32::WHITE),
                        )
                        .fill(Color32::from_rgb(250, 45, 72))
                        .rounding(Rounding::same(20.0))
                        .min_size(Vec2::new(42.0, 34.0));
                        if ui.add(play_btn).clicked() {
                            if let Ok(mut eng) = self.engine.lock() {
                                eng.toggle_play_pause();
                            }
                        }

                        ui.add_space(8.0);

                        if ui
                            .add_sized(
                                Vec2::new(32.0, 34.0),
                                       egui::Button::new(
                                           RichText::new("⏭")
                                           .size(16.0)
                                           .color(Color32::from_rgb(29, 29, 31)),
                                       )
                                       .frame(false),
                            )
                            .clicked()
                            {
                                if let Ok(mut eng) = self.engine.lock() {
                                    eng.next_track();
                                }
                            }
                });

                ui.add_space(16.0);

                // Centered Volume Slider
                ui.horizontal(|ui| {
                    let vol_row_w = 175.0;
                    ui.add_space((ui.available_width() - vol_row_w).max(0.0) / 2.0);
                    ui.label(
                        RichText::new(self.tr(
                            "Vol", "Lautst.", "音量", "Vol.", "Vol.", "Громк.",
                        ))
                        .size(11.5),
                    );
                    let vol_slider = egui::Slider::new(&mut volume, 0.0..=1.0)
                    .show_value(false)
                    .trailing_fill(true);
                    if ui.add_sized(Vec2::new(125.0, 16.0), vol_slider).changed() {
                        if let Ok(mut eng) = self.engine.lock() {
                            eng.volume = volume;
                            let p_vol = eng.perceived_volume();
                            if let Some(sink) = &eng.sink {
                                sink.set_volume(p_vol);
                            }
                        }
                        self.save_state();
                    }
                });
            });
        });

        // 3. CENTER PANEL
        egui::CentralPanel::default()
        .frame(
            egui::Frame::none()
            .fill(Color32::from_rgb(250, 250, 252))
            .inner_margin(egui::Margin::symmetric(20.0, 18.0)),
        )
        .show(ctx, |ui| {
            let (tracks_snapshot, current_track_idx, is_playing, active_queue) = {
                let eng = self.engine.lock().unwrap();
                (
                    eng.tracks.clone(),
                 eng.current_track,
                 eng.is_playing,
                 eng.active_queue.clone(),
                )
            };

            if self.active_tab == ActiveTab::Home {
                ui.label(
                    RichText::new(self.tr(
                        "Welcome Back",
                        "Willkommen zurück",
                        "おかえりなさい",
                        "Bienvenido",
                        "Bienvenue",
                        "С возвращением",
                    ))
                    .font(FontId::proportional(24.0))
                    .strong()
                    .color(Color32::from_rgb(29, 29, 31)),
                );
                ui.add_space(8.0);

                let mut total_secs = 0.0;
                for t in &tracks_snapshot {
                    if let Some(dur) = t.duration {
                        total_secs += dur.as_secs_f32();
                    }
                }
                let total_hours = (total_secs / 3600.0) as u32;
                let total_mins = ((total_secs % 3600.0) / 60.0) as u32;
                let stats_text = format!(
                    "{} {} | {}: {}h {}m",
                    tracks_snapshot.len(),
                                         self.tr(
                                             "songs in library",
                                             "Lieder in Bibliothek",
                                             "曲ライブラリ",
                                             "canciones",
                                             "chansons dans la bibliothèque",
                                             "треков"
                                         ),
                                         self.tr(
                                             "Total Playtime",
                                             "Gesamte Spielzeit",
                                             "総再生時間",
                                             "Tiempo total",
                                             "Temps total",
                                             "Общее время"
                                         ),
                                         total_hours,
                                         total_mins
                );
                ui.label(
                    RichText::new(stats_text)
                    .size(13.0)
                    .color(Color32::from_rgb(134, 134, 139)),
                );
                ui.add_space(20.0);

                egui::ScrollArea::vertical().show(ui, |ui| {
                    ui.heading(
                        RichText::new(self.tr(
                            "New Added Songs",
                            "Neu hinzugefügte Lieder",
                            "新着の曲",
                            "Canciones recientes",
                            "Nouveaux morceaux",
                            "Новые треки",
                        ))
                        .size(16.0),
                    );
                    ui.add_space(10.0);

                    let new_added_indices: Vec<usize> = tracks_snapshot
                    .iter()
                    .enumerate()
                    .rev()
                    .take(6)
                    .map(|(i, _)| i)
                    .collect();
                    ui.horizontal_wrapped(|ui| {
                        for idx in new_added_indices {
                            if let Some(track) = tracks_snapshot.get(idx) {
                                ui.allocate_ui_with_layout(
                                    Vec2::new(140.0, 185.0),
                                                           egui::Layout::top_down(egui::Align::Min),
                                                           |ui| {
                                                               egui::Frame::none()
                                                               .fill(Color32::WHITE)
                                                               .stroke(Stroke::new(
                                                                   1.0_f32,
                                                                   Color32::from_rgb(228, 228, 233),
                                                               ))
                                                               .rounding(Rounding::same(12.0))
                                                               .inner_margin(egui::Margin::same(10.0))
                                                               .show(ui, |ui| {
                                                                   ui.set_width(120.0);
                                                                   ui.vertical_centered(|ui| {
                                                                       Self::draw_artwork(
                                                                           ui,
                                                                           95.0,
                                                                           track.accent_color,
                                                                           track.cover.as_ref(),
                                                                                          false,
                                                                       );
                                                                       ui.add_space(6.0);
                                                                       ui.add(
                                                                           egui::Label::new(
                                                                               RichText::new(&track.title)
                                                                               .size(12.0)
                                                                               .strong(),
                                                                           )
                                                                           .truncate(),
                                                                       );
                                                                       ui.add(
                                                                           egui::Label::new(
                                                                               RichText::new(&track.artist)
                                                                               .size(10.5)
                                                                               .color(Color32::GRAY),
                                                                           )
                                                                           .truncate(),
                                                                       );
                                                                       ui.add_space(4.0);
                                                                       if ui
                                                                           .small_button(self.tr(
                                                                               "Play",
                                                                               "Abspielen",
                                                                               "再生",
                                                                               "Reproducir",
                                                                               "Lire",
                                                                               "Играть",
                                                                           ))
                                                                           .clicked()
                                                                           {
                                                                               if let Ok(mut eng) =
                                                                                   self.engine.lock()
                                                                                   {
                                                                                       eng.play_track(idx);
                                                                                   }
                                                                           }
                                                                   });
                                                               });
                                                           },
                                );
                                ui.add_space(8.0);
                            }
                        }
                    });

                    ui.add_space(20.0);

                    let fav_indices: Vec<usize> = tracks_snapshot
                    .iter()
                    .enumerate()
                    .filter(|(_, t)| self.favorites.contains(&t.path))
                    .map(|(i, _)| i)
                    .collect();
                    if !fav_indices.is_empty() {
                        ui.heading(
                            RichText::new(self.tr(
                                "Your Favorites",
                                "Deine Favoriten",
                                "お気に入り",
                                "Tus favoritos",
                                "Vos favoris",
                                "Ваше избранное",
                            ))
                            .size(16.0),
                        );
                        ui.add_space(10.0);
                        for &idx in fav_indices.iter().take(5) {
                            let track = &tracks_snapshot[idx];
                            let is_current = current_track_idx == Some(idx);

                            ui.horizontal(|ui| {
                                if ui
                                    .button(if is_current && is_playing {
                                        "⏸"
                                    } else {
                                        "▶"
                                    })
                                    .clicked()
                                    {
                                        if let Ok(mut eng) = self.engine.lock() {
                                            eng.play_track(idx);
                                        }
                                    }
                                    Self::draw_artwork(
                                        ui,
                                        28.0,
                                        track.accent_color,
                                        track.cover.as_ref(),
                                                       false,
                                    );
                                    ui.add(
                                        egui::Label::new(RichText::new(&track.title).strong())
                                        .truncate(),
                                    );
                                    ui.add(
                                        egui::Label::new(
                                            RichText::new(&track.artist).color(Color32::GRAY),
                                        )
                                        .truncate(),
                                    );
                            });
                            ui.add_space(4.0);
                        }
                    }
                });
                return;
            }

            // ARTISTS LIST
            if self.active_tab == ActiveTab::Artists {
                ui.label(
                    RichText::new(self.tr(
                        "Artists",
                        "Künstler",
                        "アーティスト",
                        "Artistas",
                        "Artistes",
                        "Исполнители",
                    ))
                    .font(FontId::proportional(24.0))
                    .strong(),
                );
                ui.add_space(10.0);
                let mut artists = BTreeSet::new();
                for t in &tracks_snapshot {
                    artists.insert(t.artist.clone());
                }
                egui::ScrollArea::vertical().show(ui, |ui| {
                    for artist in artists {
                        ui.horizontal(|ui| {
                            if self.online_avatars_enabled {
                                let (rect, _) =
                                ui.allocate_exact_size(Vec2::splat(32.0), Sense::hover());
                                ui.painter().circle_filled(
                                    rect.center(),
                                                           16.0,
                                                           Color32::from_rgb(220, 220, 225),
                                );
                                ui.painter().text(
                                    rect.center(),
                                                  egui::Align2::CENTER_CENTER,
                                                  "🌐",
                                                  FontId::proportional(14.0),
                                                  Color32::BLACK,
                                );
                            }
                            if ui
                                .add(
                                    egui::Button::new(RichText::new(&artist).size(15.0))
                                    .frame(false),
                                )
                                .clicked()
                                {
                                    self.active_tab = ActiveTab::ArtistDetail(artist);
                                }
                        });
                        ui.add_space(6.0);
                    }
                });
                return;
            }

            // ARTIST DETAIL VIEW
            if let ActiveTab::ArtistDetail(ref artist_name) = self.active_tab.clone() {
                ui.horizontal(|ui| {
                    if ui
                        .button(self.tr(
                            "← Back",
                            "← Zurück",
                            "← 戻る",
                            "← Volver",
                            "← Retour",
                            "← Назад",
                        ))
                        .clicked()
                        {
                            self.active_tab = ActiveTab::Artists;
                        }
                        ui.label(
                            RichText::new(format!(
                                "{} - {}",
                                self.tr(
                                    "Artist",
                                    "Künstler",
                                    "アーティスト",
                                    "Artista",
                                    "Artiste",
                                    "Исполнитель"
                                ),
                                artist_name
                            ))
                            .font(FontId::proportional(22.0))
                            .strong(),
                        );
                });
                ui.add_space(12.0);

                egui::ScrollArea::vertical().show(ui, |ui| {
                    for &idx in &active_queue {
                        let t = &tracks_snapshot[idx];
                        let is_current = current_track_idx == Some(idx);

                        ui.horizontal(|ui| {
                            if ui
                                .button(if is_current && is_playing {
                                    "⏸"
                                } else {
                                    "▶"
                                })
                                .clicked()
                                {
                                    if let Ok(mut eng) = self.engine.lock() {
                                        eng.play_track(idx);
                                    }
                                }
                                Self::draw_artwork(
                                    ui,
                                    32.0,
                                    t.accent_color,
                                    t.cover.as_ref(),
                                                   false,
                                );
                                ui.add(
                                    egui::Label::new(RichText::new(&t.title).strong()).truncate(),
                                );
                                ui.add(
                                    egui::Label::new(RichText::new(&t.album).color(Color32::GRAY))
                                    .truncate(),
                                );
                        });
                        ui.add_space(4.0);
                    }
                });
                return;
            }

            // ALBUMS LIST
            if self.active_tab == ActiveTab::Albums {
                ui.label(
                    RichText::new(self.tr(
                        "Albums",
                        "Alben",
                        "アルバム",
                        "Álbumes",
                        "Albums",
                        "Альбомы",
                    ))
                    .font(FontId::proportional(24.0))
                    .strong(),
                );
                ui.add_space(10.0);
                let mut albums = BTreeSet::new();
                for t in &tracks_snapshot {
                    albums.insert(t.album.clone());
                }
                egui::ScrollArea::vertical().show(ui, |ui| {
                    for album in albums {
                        if ui
                            .add(
                                egui::Button::new(RichText::new(&album).size(15.0))
                                .frame(false),
                            )
                            .clicked()
                            {
                                self.active_tab = ActiveTab::AlbumDetail(album);
                            }
                            ui.add_space(6.0);
                    }
                });
                return;
            }

            // ALBUM DETAIL VIEW
            if let ActiveTab::AlbumDetail(ref album_name) = self.active_tab.clone() {
                ui.horizontal(|ui| {
                    if ui
                        .button(self.tr(
                            "← Back",
                            "← Zurück",
                            "← 戻る",
                            "← Volver",
                            "← Retour",
                            "← Назад",
                        ))
                        .clicked()
                        {
                            self.active_tab = ActiveTab::Albums;
                        }
                        ui.label(
                            RichText::new(format!(
                                "{} - {}",
                                self.tr(
                                    "Album",
                                    "Album",
                                    "アルバム",
                                    "Álbum",
                                    "Album",
                                    "Альбом"
                                ),
                                album_name
                            ))
                            .font(FontId::proportional(22.0))
                            .strong(),
                        );
                });
                ui.add_space(12.0);

                egui::ScrollArea::vertical().show(ui, |ui| {
                    for &idx in &active_queue {
                        let t = &tracks_snapshot[idx];
                        let is_current = current_track_idx == Some(idx);

                        ui.horizontal(|ui| {
                            if ui
                                .button(if is_current && is_playing {
                                    "⏸"
                                } else {
                                    "▶"
                                })
                                .clicked()
                                {
                                    if let Ok(mut eng) = self.engine.lock() {
                                        eng.play_track(idx);
                                    }
                                }
                                Self::draw_artwork(
                                    ui,
                                    32.0,
                                    t.accent_color,
                                    t.cover.as_ref(),
                                                   false,
                                );
                                ui.add(
                                    egui::Label::new(RichText::new(&t.title).strong()).truncate(),
                                );
                                ui.add(
                                    egui::Label::new(
                                        RichText::new(&t.artist).color(Color32::GRAY),
                                    )
                                    .truncate(),
                                );
                        });
                        ui.add_space(4.0);
                    }
                });
                return;
            }

            // SETTINGS PAGE
            if self.active_tab == ActiveTab::Settings {
                ui.label(
                    RichText::new(self.tr(
                        "Settings",
                        "Einstellungen",
                        "設定",
                        "Configuración",
                        "Paramètres",
                        "Настройки",
                    ))
                    .font(FontId::proportional(24.0))
                    .strong(),
                );
                ui.add_space(14.0);

                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new(self.tr(
                            "Language / Sprache:",
                            "Language / Sprache:",
                            "言語 / Language:",
                            "Idioma / Language:",
                            "Langue / Language:",
                            "Язык / Language:",
                        ))
                        .strong(),
                    );
                    egui::ComboBox::from_label("")
                    .selected_text(format!("{:?}", self.language))
                    .show_ui(ui, |ui| {
                        ui.selectable_value(&mut self.language, Language::English, "English");
                        ui.selectable_value(&mut self.language, Language::German, "Deutsch");
                        ui.selectable_value(&mut self.language, Language::Japanese, "日本語");
                        ui.selectable_value(&mut self.language, Language::Spanish, "Español");
                        ui.selectable_value(&mut self.language, Language::French, "Français");
                        ui.selectable_value(&mut self.language, Language::Russian, "Русский");
                    });
                });

                ui.add_space(10.0);

                let avatars_text = self
                .tr(
                    "Download Online Artist Profile Pictures",
                    "Online-Künstler-Profilbilder herunterladen",
                    "オンラインアーティスト画像をダウンロード",
                    "Descargar fotos de artistas online",
                    "Télécharger les photos d'artistes en ligne",
                    "Скачивать фото артистов онлайн",
                )
                .to_owned();
                ui.checkbox(&mut self.online_avatars_enabled, avatars_text);

                ui.add_space(10.0);

                let lyrics_text = self
                .tr(
                    "Enable Lyrics in Sidebar (Optional)",
                    "Liedtexte in Sidebar aktivieren (Optional)",
                    "サイドバーに歌詞を表示 (オプション)",
                    "Activar letras en barra lateral (Opcional)",
                    "Activer les paroles (Optionnel)",
                    "Включить текст в сайдбаре (Опционально)",
                )
                .to_owned();
                if ui.checkbox(&mut self.lyrics_enabled, lyrics_text).changed() {
                    self.lyrics_track_path = None;
                }

                self.save_state();

                ui.add_space(14.0);
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new(self.tr(
                            "YouTube Channel:",
                            "YouTube Kanal:",
                            "YouTubeチャンネル:",
                            "Canal de YouTube:",
                            "Chaîne YouTube:",
                            "YouTube канал:",
                        ))
                        .strong(),
                    );
                    ui.hyperlink_to("CeyroVT (@CeyroVT)", "https://www.youtube.com/@CeyroVT");
                });

                ui.add_space(14.0);
                if ui
                    .button(self.tr(
                        "📁 Open Music Folder",
                        "📁 Musik-Ordner öffnen",
                        "📁 音楽フォルダーを開く",
                        "📁 Abrir carpeta de música",
                        "📁 Ouvrir le dossier musique",
                        "📁 Открыть папку с музыкой",
                    ))
                    .clicked()
                    {
                        let _ = open::that(&self.music_dir);
                    }
                    return;
            }

            let heading = match &self.active_tab {
                ActiveTab::AllSongs => self
                .tr(
                    "All Songs",
                    "Alle Lieder",
                    "すべての曲",
                    "Todas las canciones",
                    "Toutes les chansons",
                    "Все треки",
                )
                .to_string(),
              ActiveTab::Favorites => self
              .tr(
                  "Favorites",
                  "Favoriten",
                  "お気に入り",
                  "Favoritos",
                  "Favoris",
                  "Избранное",
              )
              .to_string(),
              ActiveTab::FolderPlaylist(name) => format!(
                  "{}: {}",
                  self.tr("Folder", "Ordner", "フォルダー", "Carpeta", "Dossier", "Папка"),
                                                         name
              ),
              ActiveTab::CustomPlaylist(name) => format!(
                  "{}: {}",
                  self.tr(
                      "Playlist",
                      "Playlist",
                      "プレイリスト",
                      "Lista",
                      "Liste",
                      "Плейлист"
                  ),
                  name
              ),
              _ => self
              .tr("Songs", "Lieder", "曲", "Canciones", "Chansons", "Песни")
              .to_string(),
            };

            ui.horizontal(|ui| {
                ui.label(RichText::new(heading).font(FontId::proportional(22.0)).strong());
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let hint_search = self
                    .tr(
                        "Search...",
                        "Suchen...",
                        "検索...",
                        "Buscar...",
                        "Rechercher...",
                        "Поиск...",
                    )
                    .to_string();
                    ui.add(
                        egui::TextEdit::singleline(&mut self.search_query)
                        .hint_text(hint_search)
                        .desired_width(140.0),
                    );
                });
            });
            ui.add_space(12.0);

            let custom_pl_keys: Vec<String> = self.custom_playlists.keys().cloned().collect();

            egui::ScrollArea::vertical().show(ui, |ui| {
                let mut toggle_fav = None;
                let mut add_to_pl = None;

                for &idx in &active_queue {
                    let t = &tracks_snapshot[idx];
                    let is_current = current_track_idx == Some(idx);
                    let is_fav = self.favorites.contains(&t.path);

                    ui.horizontal(|ui| {
                        if ui
                            .button(if is_current && is_playing {
                                "⏸"
                            } else {
                                "▶"
                            })
                            .clicked()
                            {
                                if let Ok(mut eng) = self.engine.lock() {
                                    eng.play_track(idx);
                                }
                            }
                            Self::draw_artwork(
                                ui,
                                32.0,
                                t.accent_color,
                                t.cover.as_ref(),
                                               false,
                            );

                            ui.horizontal(|ui| {
                                ui.spacing_mut().item_spacing.x = 4.0;
                                ui.add(
                                    egui::Label::new(RichText::new(&t.title).strong()).truncate(),
                                );
                                ui.label(RichText::new("—").color(Color32::GRAY));
                                ui.add(
                                    egui::Label::new(
                                        RichText::new(&t.artist).color(Color32::GRAY),
                                    )
                                    .truncate(),
                                );
                            });

                            ui.with_layout(
                                egui::Layout::right_to_left(egui::Align::Center),
                                           |ui| {
                                               let fav_icon = if is_fav { "♥" } else { "♡" };
                                               if ui.button(fav_icon).clicked() {
                                                   toggle_fav = Some(t.path.clone());
                                               }

                                               ui.menu_button("➕", |ui| {
                                                   for pl_name in &custom_pl_keys {
                                                       if ui.button(pl_name).clicked() {
                                                           add_to_pl =
                                                           Some((pl_name.clone(), t.path.clone()));
                                                           ui.close_menu();
                                                       }
                                                   }
                                               });
                                           },
                            );
                    });
                    ui.add_space(6.0);
                }

                if let Some(path) = toggle_fav {
                    if self.favorites.contains(&path) {
                        self.favorites.remove(&path);
                    } else {
                        self.favorites.insert(path);
                    }
                    self.save_state();
                }

                if let Some((pl_name, path)) = add_to_pl {
                    if let Some(list) = self.custom_playlists.get_mut(&pl_name) {
                        if !list.contains(&path) {
                            list.push(path);
                            self.save_state();
                        }
                    }
                }
            });
        });
    }
}

fn main() -> eframe::Result<()> {
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
        .with_inner_size(Vec2::new(980.0, 640.0))
        .with_min_inner_size(Vec2::new(840.0, 520.0))
        .with_title("Lumen"),
        ..Default::default()
    };
    eframe::run_native(
        "Lumen",
        options,
        Box::new(|cc| Ok(Box::new(LumenApp::new(cc)))),
    )
}
