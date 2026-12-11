use boa_engine::{Context as JsContext, Source as JsSource};
use eframe::egui::{
    self, Color32, ColorImage, FontId, Layout, RichText, Rounding, Sense, Stroke, TextureHandle,
    TextureOptions, Vec2,
};
use id3::TagLike;
use rand::seq::SliceRandom;
use regex::Regex;
use rodio::{Decoder, OutputStream, OutputStreamHandle, Sink, Source};
use souvlaki::{MediaControlEvent, MediaControls, MediaMetadata, MediaPlayback, PlatformConfig};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::env;
use std::fs::{self, File};
use std::io::BufReader;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const CREATOR_YT_URL: &str = "https://www.youtube.com/channel/UC2OYrpS4BPRpqKoXeWTAAmg";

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

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum ThemeMode {
    LiquidGlass,
    AppleLight,
    DarkBlack,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum BackgroundPreset {
    ObsidianAura,
    AuroraNight,
    AppleFrost,
    PureBlack,
    CustomHex,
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

#[derive(Clone, Debug)]
struct LyricLine {
    time_secs: f32,
    text: String,
}

#[derive(Clone, Debug, Default)]
struct LyricsData {
    lines: Vec<LyricLine>,
    plain_text: String,
    is_synced: bool,
    detected_version: String,
}

#[derive(Clone)]
struct CustomCssTheme {
    bg_color: Option<Color32>,
    panel_color: Option<Color32>,
    accent_color: Option<Color32>,
    text_color: Option<Color32>,
    glass_alpha: u8,
    corner_radius: f32,
}

impl Default for CustomCssTheme {
    fn default() -> Self {
        Self {
            bg_color: None,
            panel_color: None,
            accent_color: None,
            text_color: None,
            glass_alpha: 175,
            corner_radius: 16.0,
        }
    }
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

struct AudioEngine {
    tracks: Vec<Track>,
    current_track: Option<usize>,
    is_playing: bool,
    volume: f32,
    repeat_mode: RepeatMode,
    shuffle_enabled: bool,
    active_queue: Vec<usize>,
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

        if let Ok(file) = File::open(&track_path) {
            if let Ok(decoder) = Decoder::new(BufReader::new(file)) {
                if let Some(dur) = decoder.total_duration() {
                    self.track_duration = dur.as_secs_f32();
                    self.tracks[index].duration = Some(dur);
                } else if let Some(cached) = self.tracks[index].duration {
                    self.track_duration = cached.as_secs_f32();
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
                    self.update_mpris();
                }
            }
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
        self.play_track(self.active_queue[next_pos]);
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
        self.play_track(self.active_queue[prev_pos]);
    }

    fn handle_track_finished(&mut self) {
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

struct DownloadedAvatar {
    artist: String,
    rgba: Vec<u8>,
    width: usize,
    height: usize,
}

struct LumenApp {
    folder_playlists: Vec<String>,
    custom_playlists: CustomPlaylistMap,
    new_playlist_name: String,
    favorites: FavoriteSet,
    active_tab: ActiveTab,
    language: Language,
    theme_mode: ThemeMode,
    bg_preset: BackgroundPreset,
    custom_bg_hex: String,
    bg_image_path_input: String,
    bg_texture: Option<TextureHandle>,
    custom_css: CustomCssTheme,
    js_script_content: String,
    search_query: String,
    music_dir: PathBuf,

    // Settings & Features
    online_avatars_enabled: bool,
    artist_avatars: HashMap<String, TextureHandle>,
    requested_avatars: HashSet<String>,
    avatar_tx: Sender<DownloadedAvatar>,
    avatar_rx: Receiver<DownloadedAvatar>,

    lyrics_enabled: bool,
    cozy_mode: bool,
    current_lyrics: Arc<Mutex<LyricsData>>,
    lyrics_track_path: Option<PathBuf>,

    // Shared Engine & Audio Output
    engine: Arc<Mutex<AudioEngine>>,
    _stream: OutputStream,
    mpris_rx: Receiver<MediaControlEvent>,
}

impl LumenApp {
    fn new(cc: &eframe::CreationContext<'_>) -> Self {
        Self::configure_fonts(&cc.egui_ctx);

        let (_stream, stream_handle) =
        OutputStream::try_default().expect("Failed to initialize audio output");

        let music_dir = Self::resolve_music_dir();
        let (tracks, folder_playlists) = Self::scan_music_folder(&music_dir, &cc.egui_ctx);
        let initial_queue: Vec<usize> = (0..tracks.len()).collect();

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

        let (avatar_tx, avatar_rx) = mpsc::channel();

        let engine = Arc::new(Mutex::new(AudioEngine {
            tracks,
            current_track: None,
            is_playing: false,
            volume: 0.75,
            repeat_mode: RepeatMode::All,
            shuffle_enabled: false,
            active_queue: initial_queue,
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
            theme_mode: ThemeMode::LiquidGlass,
            bg_preset: BackgroundPreset::ObsidianAura,
            custom_bg_hex: String::from("#0c101a"),
            bg_image_path_input: String::new(),
            bg_texture: None,
            custom_css: CustomCssTheme::default(),
            js_script_content: String::new(),
            search_query: String::new(),
            music_dir,
            online_avatars_enabled: true,
            artist_avatars: HashMap::new(),
            requested_avatars: HashSet::new(),
            avatar_tx,
            avatar_rx,
            lyrics_enabled: true,
            cozy_mode: true,
            current_lyrics: Arc::new(Mutex::new(LyricsData::default())),
            lyrics_track_path: None,
            engine: Arc::clone(&engine),
            _stream,
            mpris_rx,
        };

        app.ensure_external_assets();
        app.load_state(&cc.egui_ctx);
        app.reload_css_and_js();

        if app.custom_playlists.is_empty() {
            app.custom_playlists
            .insert(String::from("Cozy Evening"), PathList::new());
        }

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
        let _ = fs::create_dir_all(dir.join("avatars"));
        dir
    }

    fn ensure_external_assets(&self) {
        let dir = self.config_dir();
        let css_path = dir.join("theme.css");
        if !css_path.exists() {
            let default_css = r#"/* Lumen Custom CSS Theme Override */
            :root {
            --bg-color: #0b0d13;
            --panel-color: #141824;
            --accent-color: #fa2d48;
            --text-color: #f5f5f7;
            --glass-alpha: 175;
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

    fn reload_css_and_js(&mut self) {
        let dir = self.config_dir();
        if let Ok(css_str) = fs::read_to_string(dir.join("theme.css")) {
            self.custom_css = Self::parse_css_variables(&css_str);
        }
        if let Ok(js_str) = fs::read_to_string(dir.join("hooks.js")) {
            self.js_script_content = js_str;
        }
    }

    fn parse_hex_color(hex: &str) -> Option<Color32> {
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

    fn parse_css_variables(css: &str) -> CustomCssTheme {
        let mut theme = CustomCssTheme::default();
        for line in css.lines() {
            let clean = line.trim().trim_end_matches(';');
            if let Some((key, val)) = clean.split_once(':') {
                let k = key.trim();
                let v = val.trim();
                match k {
                    "--bg-color" => theme.bg_color = Self::parse_hex_color(v),
                    "--panel-color" => theme.panel_color = Self::parse_hex_color(v),
                    "--accent-color" => theme.accent_color = Self::parse_hex_color(v),
                    "--text-color" => theme.text_color = Self::parse_hex_color(v),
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

    fn run_js_title_hook(&self, title: &str, artist: &str, version: &str) -> String {
        if self.js_script_content.trim().is_empty() {
            return title.to_string();
        }
        let mut ctx = JsContext::default();
        let escaped_title = title.replace('"', "\\\"");
        let escaped_artist = artist.replace('"', "\\\"");
        let escaped_ver = version.replace('"', "\\\"");
        let call_code = format!(
            "{}\nformatTrackTitle(\"{}\", \"{}\", \"{}\");",
                                self.js_script_content, escaped_title, escaped_artist, escaped_ver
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

    fn load_background_image(&mut self, path_str: &str, ctx: &egui::Context) {
        let cleaned = path_str.trim().trim_matches('"');
        if cleaned.is_empty() {
            self.bg_texture = None;
            return;
        }
        let path = PathBuf::from(cleaned);
        if let Ok(bytes) = fs::read(&path) {
            if let Ok(dyn_img) = image::load_from_memory(&bytes) {
                let rgba = dyn_img.to_rgba8();
                let size = [rgba.width() as usize, rgba.height() as usize];
                let color_img =
                ColorImage::from_rgba_unmultiplied(size, rgba.as_flat_samples().as_slice());
                self.bg_texture = Some(ctx.load_texture(
                    "lumen_custom_bg",
                    color_img,
                    TextureOptions::LINEAR,
                ));
                self.bg_image_path_input = cleaned.to_string();
            }
        }
    }

    fn request_artist_avatar(&mut self, artist: &str) {
        if !self.online_avatars_enabled {
            return;
        }
        if artist.trim().is_empty() || artist.eq_ignore_ascii_case("unknown artist") {
            return;
        }
        if self.artist_avatars.contains_key(artist) || self.requested_avatars.contains(artist) {
            return;
        }
        self.requested_avatars.insert(artist.to_string());

        let artist_owned = artist.to_string();
        let tx = self.avatar_tx.clone();
        let cache_dir = self.config_dir().join("avatars");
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
                            for key in ["artworkUrl100", "artworkUrl60", "artistLinkUrl"] {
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

    fn process_downloaded_avatars(&mut self, ctx: &egui::Context) {
        while let Ok(av) = self.avatar_rx.try_recv() {
            let color_img = ColorImage::from_rgba_unmultiplied([av.width, av.height], &av.rgba);
            let tex = ctx.load_texture(
                format!("artist_pfp_{}", av.artist),
                    color_img,
                    TextureOptions::LINEAR,
            );
            self.artist_avatars.insert(av.artist, tex);
        }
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

        let (vol, shuffle) = self
        .engine
        .lock()
        .map(|e| (e.volume, e.shuffle_enabled))
        .unwrap_or((0.75, false));

        let settings_path = dir.join("settings.txt");
        let _ = fs::write(
            settings_path,
            format!(
                "volume={}\nshuffle={}\nlanguage={:?}\ntheme_mode={:?}\nbg_preset={:?}\ncustom_bg_hex={}\nbg_image={}\nonline_avatars={}\nlyrics_enabled={}\ncozy_mode={}\n",
                vol,
                shuffle,
                self.language,
                self.theme_mode,
                self.bg_preset,
                self.custom_bg_hex,
                self.bg_image_path_input,
                self.online_avatars_enabled,
                self.lyrics_enabled,
                self.cozy_mode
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

    fn load_state(&mut self, ctx: &egui::Context) {
        let dir = self.config_dir();

        if let Ok(content) = fs::read_to_string(dir.join("settings.txt")) {
            for line in content.lines() {
                if let Some(val) = line.strip_prefix("volume=") {
                    if let Ok(v) = val.parse::<f32>() {
                        if let Ok(mut eng) = self.engine.lock() {
                            eng.volume = v.clamp(0.0, 1.0);
                        }
                    }
                }
                if let Some(val) = line.strip_prefix("shuffle=") {
                    if let Ok(mut eng) = self.engine.lock() {
                        eng.shuffle_enabled = val.trim() == "true";
                    }
                }
                if let Some(val) = line.strip_prefix("online_avatars=") {
                    self.online_avatars_enabled = val.trim() == "true";
                }
                if let Some(val) = line.strip_prefix("lyrics_enabled=") {
                    self.lyrics_enabled = val.trim() == "true";
                }
                if let Some(val) = line.strip_prefix("cozy_mode=") {
                    self.cozy_mode = val.trim() == "true";
                }
                if let Some(val) = line.strip_prefix("custom_bg_hex=") {
                    if !val.trim().is_empty() {
                        self.custom_bg_hex = val.trim().to_string();
                    }
                }
                if let Some(val) = line.strip_prefix("bg_image=") {
                    if !val.trim().is_empty() {
                        self.load_background_image(val.trim(), ctx);
                    }
                }
                if let Some(val) = line.strip_prefix("bg_preset=") {
                    match val.trim() {
                        "AuroraNight" => self.bg_preset = BackgroundPreset::AuroraNight,
                        "AppleFrost" => self.bg_preset = BackgroundPreset::AppleFrost,
                        "PureBlack" => self.bg_preset = BackgroundPreset::PureBlack,
                        "CustomHex" => self.bg_preset = BackgroundPreset::CustomHex,
                        _ => self.bg_preset = BackgroundPreset::ObsidianAura,
                    }
                }
                if let Some(val) = line.strip_prefix("theme_mode=") {
                    match val.trim() {
                        "AppleLight" => self.theme_mode = ThemeMode::AppleLight,
                        "DarkBlack" => self.theme_mode = ThemeMode::DarkBlack,
                        _ => self.theme_mode = ThemeMode::LiquidGlass,
                    }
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

        if let Ok(content) = fs::read_to_string(dir.join("favorites.txt")) {
            for line in content.lines() {
                let p = PathBuf::from(line.trim());
                if !p.as_os_str().is_empty() && p.exists() {
                    self.favorites.insert(p);
                }
            }
        }

        if let Ok(content) = fs::read_to_string(dir.join("playlists.txt")) {
            let mut current_pl = None;
            for line in content.lines() {
                let line = line.trim();
                if line.starts_with('[') && line.ends_with(']') {
                    let name = &line[1..line.len() - 1];
                    current_pl = Some(name.to_string());
                    self.custom_playlists.entry(name.to_string()).or_default();
                } else if let Some(ref pl) = current_pl {
                    if !line.is_empty() {
                        self.custom_playlists
                        .entry(pl.clone())
                        .or_default()
                        .push(PathBuf::from(line));
                    }
                }
            }
        }
    }

    fn detect_track_version(title: &str) -> String {
        let lower = title.to_lowercase();
        if lower.contains("radio edit") || lower.contains("radio version") || lower.contains("(radio)") {
            "Radio Edit".to_string()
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
        } else {
            "Original".to_string()
        }
    }

    fn strip_version_tags(title: &str) -> String {
        let re = Regex::new(r"(?i)\s*[\(\[](radio edit|radio version|radio|original|clean|explicit|remastered|remix|acoustic|live)[\)\]]").unwrap();
        re.replace_all(title, "").trim().to_string()
    }

    fn parse_lrc(lrc_raw: &str) -> Vec<LyricLine> {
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

    fn trigger_lyrics_fetch(&mut self, track_path: &Path, artist: &str, title: &str, duration: f32) {
        if !self.lyrics_enabled {
            return;
        }
        if self.lyrics_track_path.as_deref() == Some(track_path) {
            return;
        }
        self.lyrics_track_path = Some(track_path.to_path_buf());

        let detected_version = Self::detect_track_version(title);
        let clean_title = Self::strip_version_tags(title);

        if let Ok(mut l) = self.current_lyrics.lock() {
            *l = LyricsData {
                lines: Vec::new(),
                plain_text: self
                .tr(
                    "Syncing lyrics...",
                    "Synchronisiere Lyrics...",
                    "歌詞を同期中...",
                    "Sincronizando letras...",
                    "Synchronisation...",
                    "Синхронизация...",
                )
                .to_string(),
                is_synced: false,
                detected_version: detected_version.clone(),
            };
        }

        let lyrics_arc = Arc::clone(&self.current_lyrics);
        let artist_c = artist.to_string();
        let title_orig = title.to_string();
        let title_clean = clean_title;
        let version_clone = detected_version;
        let not_found_msg = self
        .tr(
            "No lyrics found for this version.",
            "Keine Lyrics für diese Version gefunden.",
            "歌詞が見つかりません",
            "Sin letras",
            "Aucunes paroles",
            "Текст не найден",
        )
        .to_string();

        std::thread::spawn(move || {
            let agent = ureq::AgentBuilder::new()
            .timeout(Duration::from_secs(5))
            .build();

            let mut best_synced: Option<String> = None;
            let mut best_plain: Option<String> = None;
            let mut matched_version_label = version_clone.clone();

            for candidate_title in [&title_orig, &title_clean] {
                if best_synced.is_some() {
                    break;
                }
                let url = format!(
                    "https://lrclib.net/api/get?artist_name={}&track_name={}&duration={}",
                    urlencoding::encode(&artist_c),
                                  urlencoding::encode(candidate_title),
                                  duration as u32
                );
                if let Ok(resp) = agent.get(&url).call() {
                    if let Ok(json) = resp.into_json::<serde_json::Value>() {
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

            if best_synced.is_none() {
                let search_url = format!(
                    "https://lrclib.net/api/search?q={}",
                    urlencoding::encode(&format!("{} {}", artist_c, title_clean))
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

                            let dur_diff = (item_dur - duration).abs();
                            let is_item_radio = item_name.to_lowercase().contains("radio");
                            let want_radio = version_clone == "Radio Edit";

                            let mut score = dur_diff;
                            if is_item_radio != want_radio {
                                score += 25.0;
                            }
                            if !has_synced {
                                score += 40.0;
                            }

                            if score < best_score {
                                best_score = score;
                                if is_item_radio && matched_version_label == "Original" && dur_diff < 4.0 {
                                    matched_version_label = "Radio Edit (Synced)".to_string();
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
            };

            if let Some(synced) = best_synced {
                let parsed = Self::parse_lrc(&synced);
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

    fn apply_theme_visuals(&self, ctx: &egui::Context) {
        let accent = self
        .custom_css
        .accent_color
        .unwrap_or(Color32::from_rgb(250, 45, 72));

        match self.theme_mode {
            ThemeMode::LiquidGlass => {
                let mut visuals = egui::Visuals::dark();
                visuals.panel_fill = Color32::TRANSPARENT;
                visuals.window_fill =
                Color32::from_rgba_unmultiplied(24, 28, 40, self.custom_css.glass_alpha);
                visuals.widgets.noninteractive.bg_fill =
                Color32::from_rgba_unmultiplied(30, 35, 50, 140);
                visuals.widgets.inactive.bg_fill =
                Color32::from_rgba_unmultiplied(255, 255, 255, 18);
                visuals.widgets.hovered.bg_fill =
                Color32::from_rgba_unmultiplied(255, 255, 255, 34);
                visuals.widgets.active.bg_fill = accent;
                visuals.selection.bg_fill = accent;
                visuals.widgets.noninteractive.fg_stroke = Stroke::new(
                    1.0_f32,
                    self.custom_css
                    .text_color
                    .unwrap_or(Color32::from_rgb(242, 244, 248)),
                );
                visuals.override_text_color = self.custom_css.text_color;
                ctx.set_visuals(visuals);
            }
            ThemeMode::AppleLight => {
                let mut visuals = egui::Visuals::light();
                visuals.panel_fill = Color32::TRANSPARENT;
                visuals.window_fill = Color32::from_rgba_unmultiplied(255, 255, 255, 215);
                visuals.widgets.noninteractive.bg_fill =
                Color32::from_rgba_unmultiplied(255, 255, 255, 195);
                visuals.widgets.inactive.bg_fill =
                Color32::from_rgba_unmultiplied(242, 242, 247, 210);
                visuals.widgets.hovered.bg_fill =
                Color32::from_rgba_unmultiplied(229, 229, 234, 230);
                visuals.widgets.active.bg_fill = accent;
                visuals.selection.bg_fill = accent;
                visuals.override_text_color = Some(Color32::from_rgb(24, 24, 27));
                ctx.set_visuals(visuals);
            }
            ThemeMode::DarkBlack => {
                let mut visuals = egui::Visuals::dark();
                let bg = self
                .custom_css
                .bg_color
                .unwrap_or(Color32::from_rgb(8, 8, 10));
                let panel = self
                .custom_css
                .panel_color
                .unwrap_or(Color32::from_rgb(16, 16, 20));
                visuals.panel_fill = bg;
                visuals.window_fill = panel;
                visuals.widgets.noninteractive.bg_fill = panel;
                visuals.widgets.inactive.bg_fill = Color32::from_rgb(26, 26, 32);
                visuals.widgets.hovered.bg_fill = Color32::from_rgb(38, 38, 46);
                visuals.widgets.active.bg_fill = accent;
                visuals.selection.bg_fill = accent;
                visuals.override_text_color = Some(
                    self.custom_css
                    .text_color
                    .unwrap_or(Color32::from_rgb(240, 240, 245)),
                );
                ctx.set_visuals(visuals);
            }
        }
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
                    if path.file_name().and_then(|s| s.to_str()) == Some(".lumen") {
                        continue;
                    }
                    Self::collect_tracks(root_dir, &path, tracks, playlist_set, palette, ctx);
                } else if path.is_file() {
                    if let Some(ext) = path.extension().and_then(|s| s.to_str()) {
                        let ext_lower = ext.to_lowercase();
                        if matches!(ext_lower.as_str(), "mp3" | "wav" | "flac" | "ogg") {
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

    fn compute_active_queue(&self, tracks: &[Track], shuffle_enabled: bool) -> Vec<usize> {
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
                    if self.favorites.contains(&t.path)
                        && (query_lower.is_empty()
                        || t.title.to_lowercase().contains(&query_lower)
                        || t.artist.to_lowercase().contains(&query_lower))
                        {
                            queue.push(idx);
                        }
                }
            }
            ActiveTab::FolderPlaylist(pl) => {
                for (idx, t) in tracks.iter().enumerate() {
                    if &t.folder_playlist == pl
                        && (query_lower.is_empty()
                        || t.title.to_lowercase().contains(&query_lower)
                        || t.artist.to_lowercase().contains(&query_lower))
                        {
                            queue.push(idx);
                        }
                }
            }
            ActiveTab::ArtistDetail(artist_name) => {
                for (idx, t) in tracks.iter().enumerate() {
                    if &t.artist == artist_name
                        && (query_lower.is_empty()
                        || t.title.to_lowercase().contains(&query_lower)
                        || t.artist.to_lowercase().contains(&query_lower))
                        {
                            queue.push(idx);
                        }
                }
            }
            ActiveTab::AlbumDetail(album_name) => {
                for (idx, t) in tracks.iter().enumerate() {
                    if &t.album == album_name
                        && (query_lower.is_empty()
                        || t.title.to_lowercase().contains(&query_lower)
                        || t.artist.to_lowercase().contains(&query_lower))
                        {
                            queue.push(idx);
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

        if shuffle_enabled && queue.len() > 1 {
            let mut rng = rand::thread_rng();
            queue.shuffle(&mut rng);
        }
        queue
    }

    fn format_time(secs: f32) -> String {
        let total_secs = secs.max(0.0) as u64;
        format!("{:02}:{:02}", total_secs / 60, total_secs % 60)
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
                Stroke::new(1.0_f32, Color32::from_rgba_unmultiplied(255, 255, 255, 45)),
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

    fn paint_background(&self, ctx: &egui::Context, accent: Color32) {
        let screen_rect = ctx.screen_rect();
        let painter = ctx.layer_painter(egui::LayerId::background());

        if let Some(bg_tex) = &self.bg_texture {
            painter.image(
                bg_tex.id(),
                          screen_rect,
                          egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
                          Color32::WHITE,
            );
            let scrim = if self.theme_mode == ThemeMode::AppleLight {
                Color32::from_rgba_unmultiplied(250, 250, 252, 120)
            } else {
                Color32::from_rgba_unmultiplied(10, 12, 18, 130)
            };
            painter.rect_filled(screen_rect, Rounding::ZERO, scrim);
            return;
        }

        match self.bg_preset {
            BackgroundPreset::ObsidianAura => {
                painter.rect_filled(
                    screen_rect,
                    Rounding::ZERO,
                    self.custom_css
                    .bg_color
                    .unwrap_or(Color32::from_rgb(11, 13, 20)),
                );
                painter.circle_filled(
                    egui::pos2(screen_rect.width() * 0.18, screen_rect.height() * 0.22),
                                      270.0,
                                      Color32::from_rgba_unmultiplied(accent.r(), accent.g(), accent.b(), 34),
                );
                painter.circle_filled(
                    egui::pos2(screen_rect.width() * 0.82, screen_rect.height() * 0.75),
                                      310.0,
                                      Color32::from_rgba_unmultiplied(90, 140, 255, 28),
                );
            }
            BackgroundPreset::AuroraNight => {
                painter.rect_filled(screen_rect, Rounding::ZERO, Color32::from_rgb(9, 14, 24));
                painter.circle_filled(
                    egui::pos2(screen_rect.width() * 0.25, screen_rect.height() * 0.30),
                                      290.0,
                                      Color32::from_rgba_unmultiplied(52, 211, 153, 30),
                );
                painter.circle_filled(
                    egui::pos2(screen_rect.width() * 0.78, screen_rect.height() * 0.68),
                                      320.0,
                                      Color32::from_rgba_unmultiplied(168, 85, 247, 32),
                );
            }
            BackgroundPreset::AppleFrost => {
                painter.rect_filled(
                    screen_rect,
                    Rounding::ZERO,
                    Color32::from_rgb(242, 244, 248),
                );
                painter.circle_filled(
                    egui::pos2(screen_rect.width() * 0.20, screen_rect.height() * 0.22),
                                      260.0,
                                      Color32::from_rgba_unmultiplied(accent.r(), accent.g(), accent.b(), 26),
                );
                painter.circle_filled(
                    egui::pos2(screen_rect.width() * 0.82, screen_rect.height() * 0.74),
                                      300.0,
                                      Color32::from_rgba_unmultiplied(0, 122, 255, 24),
                );
            }
            BackgroundPreset::PureBlack => {
                painter.rect_filled(screen_rect, Rounding::ZERO, Color32::from_rgb(6, 6, 8));
            }
            BackgroundPreset::CustomHex => {
                let col = Self::parse_hex_color(&self.custom_bg_hex)
                .or(self.custom_css.bg_color)
                .unwrap_or(Color32::from_rgb(14, 16, 24));
                painter.rect_filled(screen_rect, Rounding::ZERO, col);
            }
        }
    }
}

impl eframe::App for LumenApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.apply_theme_visuals(ctx);
        self.process_downloaded_avatars(ctx);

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

        let mut lyrics_request: Option<(PathBuf, String, String, f32)> = None;
        let mut current_accent = self
        .custom_css
        .accent_color
        .unwrap_or(Color32::from_rgb(250, 45, 72));

        let shuffle_active = self.engine.lock().map(|e| e.shuffle_enabled).unwrap_or(false);
        let computed_queue = {
            let eng = self.engine.lock().unwrap();
            self.compute_active_queue(&eng.tracks, shuffle_active)
        };

        if let Ok(mut eng) = self.engine.lock() {
            if !eng.shuffle_enabled || eng.active_queue.len() != computed_queue.len() {
                eng.active_queue = computed_queue;
            }
            if let Some(idx) = eng.current_track {
                if let Some(t) = eng.tracks.get(idx) {
                    current_accent = t.accent_color;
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

        self.paint_background(ctx, current_accent);

        let is_playing_now = self.engine.lock().map(|e| e.is_playing).unwrap_or(false);
        ctx.request_repaint_after(Duration::from_millis(if is_playing_now { 35 } else { 200 }));

        let accent = self
        .custom_css
        .accent_color
        .unwrap_or(Color32::from_rgb(250, 45, 72));
        let radius_val = self.custom_css.corner_radius.clamp(6.0, 22.0);
        let radius = Rounding::same(radius_val);

        let (sidebar_fill, panel_fill, center_fill, card_fill, border_stroke, primary_text, muted_text) =
        match self.theme_mode {
            ThemeMode::LiquidGlass => (
                Color32::from_rgba_unmultiplied(22, 26, 38, self.custom_css.glass_alpha),
                                       Color32::from_rgba_unmultiplied(20, 24, 35, self.custom_css.glass_alpha),
                                       Color32::from_rgba_unmultiplied(
                                           18,
                                           22,
                                           32,
                                           self.custom_css.glass_alpha.saturating_sub(25),
                                       ),
                                       Color32::from_rgba_unmultiplied(255, 255, 255, 16),
                                       Stroke::new(1.0_f32, Color32::from_rgba_unmultiplied(255, 255, 255, 38)),
                                       self.custom_css
                                       .text_color
                                       .unwrap_or(Color32::from_rgb(245, 246, 250)),
                                       Color32::from_rgb(162, 168, 184),
            ),
            ThemeMode::AppleLight => (
                Color32::from_rgba_unmultiplied(255, 255, 255, 210),
                                      Color32::from_rgba_unmultiplied(255, 255, 255, 220),
                                      Color32::from_rgba_unmultiplied(255, 255, 255, 185),
                                      Color32::from_rgba_unmultiplied(245, 245, 248, 225),
                                      Stroke::new(1.0_f32, Color32::from_rgba_unmultiplied(255, 255, 255, 235)),
                                      Color32::from_rgb(24, 24, 27),
                                      Color32::from_rgb(113, 113, 122),
            ),
            ThemeMode::DarkBlack => (
                Color32::from_rgb(14, 14, 18),
                                     Color32::from_rgb(12, 12, 15),
                                     Color32::from_rgb(10, 10, 13),
                                     Color32::from_rgb(22, 22, 28),
                                     Stroke::new(1.0_f32, Color32::from_rgb(38, 38, 46)),
                                     self.custom_css
                                     .text_color
                                     .unwrap_or(Color32::from_rgb(242, 242, 247)),
                                     Color32::from_rgb(142, 142, 152),
            ),
        };

        let outer_margin = if self.cozy_mode { 8.0 } else { 0.0 };
        let panel_rounding = if self.cozy_mode { radius } else { Rounding::ZERO };

        // 1. LEFT SIDEBAR
        egui::SidePanel::left("sidebar_nav")
        .exact_width(215.0)
        .resizable(false)
        .frame(
            egui::Frame::none()
            .fill(sidebar_fill)
            .rounding(panel_rounding)
            .outer_margin(egui::Margin::same(outer_margin))
            .stroke(border_stroke)
            .inner_margin(egui::Margin::symmetric(14.0, 16.0)),
        )
        .show(ctx, |ui| {
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new("Lumen")
                    .font(FontId::proportional(22.0))
                    .strong()
                    .color(primary_text),
                );
                if self.theme_mode != ThemeMode::DarkBlack {
                    ui.label(RichText::new("✦").size(14.0).color(accent));
                }
            });
            ui.add_space(14.0);

            let nav_items = [
                (ActiveTab::Home, self.tr("Home", "Startseite", "ホーム", "Inicio", "Accueil", "Главная")),
              (ActiveTab::AllSongs, self.tr("All Songs", "Alle Lieder", "すべての曲", "Todas las canciones", "Toutes les chansons", "Все треки")),
              (ActiveTab::Favorites, self.tr("Favorites", "Favoriten", "お気に入り", "Favoritos", "Favoris", "Избранное")),
              (ActiveTab::Artists, self.tr("Artists", "Künstler", "アーティスト", "Artistas", "Artistes", "Исполнители")),
              (ActiveTab::Albums, self.tr("Albums", "Alben", "アルバム", "Álbumes", "Albums", "Альбомы")),
            ];

            for (tab, label) in nav_items {
                let selected = self.active_tab == tab;
                let fill = if selected { accent } else { Color32::TRANSPARENT };
                let text_color = if selected { Color32::WHITE } else { primary_text };
                if ui
                    .add(
                        egui::Button::new(RichText::new(label).size(13.5).color(text_color))
                        .fill(fill)
                        .rounding(Rounding::same(10.0))
                        .min_size(Vec2::new(ui.available_width(), 32.0)),
                    )
                    .clicked()
                    {
                        self.active_tab = tab;
                    }
                    ui.add_space(3.0);
            }

            ui.add_space(12.0);
            ui.label(
                RichText::new(self.tr("PLAYLISTS", "PLAYLISTEN", "プレイリスト", "LISTAS", "LISTES", "ПЛЕЙЛИСТЫ"))
                .size(11.0)
                .strong()
                .color(muted_text),
            );
            ui.add_space(5.0);

            ui.horizontal(|ui| {
                let hint_new_pl = self
                .tr("New playlist...", "Neue Playlist...", "新しいプレイリスト...", "Nueva lista...", "Nouvelle liste...", "Новый плейлист...")
                .to_string();
                ui.add(
                    egui::TextEdit::singleline(&mut self.new_playlist_name)
                    .hint_text(hint_new_pl)
                    .desired_width(136.0),
                );
                if ui
                    .add(
                        egui::Button::new(RichText::new("+").strong().color(Color32::WHITE))
                        .fill(accent)
                        .rounding(Rounding::same(8.0))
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
                    let count = self.custom_playlists.get(pl).map(|v| v.len()).unwrap_or(0);
                    let tab = ActiveTab::CustomPlaylist(pl.clone());
                    let selected = self.active_tab == tab;
                    let fill = if selected { accent } else { Color32::TRANSPARENT };
                    let text_color = if selected { Color32::WHITE } else { primary_text };
                    if ui
                        .add(
                            egui::Button::new(
                                RichText::new(format!("{} ({})", pl, count))
                                .size(13.0)
                                .color(text_color),
                            )
                            .fill(fill)
                            .rounding(Rounding::same(10.0))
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
                let fill = if selected { accent } else { card_fill };
                let text_color = if selected { Color32::WHITE } else { primary_text };
                let settings_lbl = self.tr("Settings", "Einstellungen", "設定", "Configuración", "Paramètres", "Настройки");
                if ui
                    .add(
                        egui::Button::new(RichText::new(settings_lbl).size(13.5).color(text_color))
                        .fill(fill)
                        .stroke(border_stroke)
                        .rounding(Rounding::same(10.0))
                        .min_size(Vec2::new(ui.available_width(), 34.0)),
                    )
                    .clicked()
                    {
                        self.active_tab = ActiveTab::Settings;
                    }
            });
        });

        // 2. RIGHT SIDEBAR (NOW PLAYING, SYNCED LYRICS & CONTROLS)
        egui::SidePanel::right("now_playing_panel")
        .exact_width(275.0)
        .resizable(false)
        .frame(
            egui::Frame::none()
            .fill(panel_fill)
            .rounding(panel_rounding)
            .outer_margin(egui::Margin::same(outer_margin))
            .stroke(border_stroke)
            .inner_margin(egui::Margin::symmetric(16.0, 18.0)),
        )
        .show(ctx, |ui| {
            let (
                current_track_info,
                 is_playing,
                 mut current_pos,
                 track_duration,
                 mut volume,
                 repeat_mode,
                 shuffle_enabled,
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
                (
                    info,
                 eng.is_playing,
                 pos,
                 eng.track_duration,
                 eng.volume,
                 eng.repeat_mode,
                 eng.shuffle_enabled,
                )
            };

            ui.vertical_centered(|ui| {
                ui.label(
                    RichText::new(self.tr("NOW PLAYING", "WIEDERGABE", "再生中", "REPRODUCIENDO", "EN COURS", "СЕЙЧАС ИГРАЕТ"))
                    .size(11.0)
                    .strong()
                    .color(muted_text),
                );
                ui.add_space(12.0);

                if let Some((_idx, title, artist, accent_color, cover)) = &current_track_info {
                    Self::draw_artwork(ui, 150.0, *accent_color, cover.as_ref(), is_playing);
                    ui.add_space(12.0);

                    let lyrics_snapshot = self.current_lyrics.lock().map(|l| l.clone()).unwrap_or_default();
                    let display_title = self.run_js_title_hook(title, artist, &lyrics_snapshot.detected_version);

                    ui.add(
                        egui::Label::new(
                            RichText::new(display_title)
                            .size(15.0)
                            .strong()
                            .color(primary_text),
                        )
                        .truncate(),
                    );
                    ui.add_space(2.0);
                    ui.add(
                        egui::Label::new(
                            RichText::new(artist).size(12.5).color(muted_text),
                        )
                        .truncate(),
                    );

                    if !lyrics_snapshot.detected_version.is_empty() {
                        ui.add_space(4.0);
                        let badge_color = if lyrics_snapshot.detected_version.contains("Radio") {
                            Color32::from_rgb(255, 149, 0)
                        } else {
                            Color32::from_rgb(52, 199, 89)
                        };
                        egui::Frame::none()
                        .fill(Color32::from_rgba_unmultiplied(badge_color.r(), badge_color.g(), badge_color.b(), 35))
                        .rounding(Rounding::same(6.0))
                        .inner_margin(egui::Margin::symmetric(8.0, 2.0))
                        .show(ui, |ui| {
                            ui.label(
                                RichText::new(format!("● {}", lyrics_snapshot.detected_version))
                                .size(10.5)
                                .strong()
                                .color(badge_color),
                            );
                        });
                    }

                    if self.lyrics_enabled {
                        ui.add_space(10.0);
                        egui::Frame::none()
                        .fill(card_fill)
                        .stroke(border_stroke)
                        .rounding(Rounding::same(12.0))
                        .inner_margin(egui::Margin::same(10.0))
                        .show(ui, |ui| {
                            ui.set_width(230.0);
                            egui::ScrollArea::vertical()
                            .max_height(120.0)
                            .show(ui, |ui| {
                                if lyrics_snapshot.is_synced && !lyrics_snapshot.lines.is_empty() {
                                    let active_line_idx = lyrics_snapshot
                                    .lines
                                    .iter()
                                    .rposition(|l| l.time_secs <= current_pos + 0.15)
                                    .unwrap_or(0);

                                    for (i, line) in lyrics_snapshot.lines.iter().enumerate() {
                                        let is_current_line = i == active_line_idx;
                                        let text = if is_current_line {
                                            RichText::new(&line.text)
                                            .size(12.5)
                                            .strong()
                                            .color(accent)
                                        } else {
                                            RichText::new(&line.text)
                                            .size(11.0)
                                            .color(muted_text)
                                        };
                                        let resp = ui.label(text);
                                        if is_current_line {
                                            resp.scroll_to_me(Some(egui::Align::Center));
                                        }
                                        ui.add_space(3.0);
                                    }
                                } else {
                                    ui.label(
                                        RichText::new(&lyrics_snapshot.plain_text)
                                        .size(11.0)
                                        .color(muted_text),
                                    );
                                }
                            });
                        });
                    }
                } else {
                    Self::draw_artwork(ui, 150.0, card_fill, None, false);
                    ui.add_space(12.0);
                    ui.label(
                        RichText::new(self.tr("Not Playing", "Keine Wiedergabe", "再生していません", "Sin reproducción", "Aucune lecture", "Ничего не играет"))
                        .size(15.0)
                        .strong()
                        .color(muted_text),
                    );
                }

                ui.add_space(12.0);

                // Progress Bar
                ui.horizontal(|ui| {
                    let row_w = 205.0;
                    ui.add_space((ui.available_width() - row_w).max(0.0) / 2.0);
                    ui.label(RichText::new(Self::format_time(current_pos)).size(11.0).color(muted_text));
                    let slider = egui::Slider::new(&mut current_pos, 0.0..=track_duration.max(0.01))
                    .show_value(false)
                    .trailing_fill(true);
                    let slider_resp = ui.add_sized(Vec2::new(125.0, 14.0), slider);
                    ui.label(RichText::new(Self::format_time(track_duration)).size(11.0).color(muted_text));

                    if slider_resp.drag_stopped() || slider_resp.clicked() {
                        if let Some((idx, _, _, _, _)) = current_track_info {
                            if let Ok(mut eng) = self.engine.lock() {
                                eng.play_track_from_position(idx, current_pos);
                            }
                        }
                    }
                });

                ui.add_space(12.0);

                // Playback Controls + Shuffle + Repeat
                ui.horizontal(|ui| {
                    let btn_group_width = 196.0;
                    ui.add_space((ui.available_width() - btn_group_width).max(0.0) / 2.0);

                    let shuf_color = if shuffle_enabled { accent } else { muted_text };
                    if ui
                        .add_sized(
                            Vec2::new(28.0, 32.0),
                                   egui::Button::new(RichText::new("🔀").size(14.0).color(shuf_color)).frame(false),
                        )
                        .clicked()
                        {
                            if let Ok(mut eng) = self.engine.lock() {
                                eng.shuffle_enabled = !eng.shuffle_enabled;
                            }
                            self.save_state();
                        }

                        ui.add_space(4.0);

                        if ui
                            .add_sized(
                                Vec2::new(28.0, 32.0),
                                       egui::Button::new(RichText::new("⏮").size(16.0).color(primary_text)).frame(false),
                            )
                            .clicked()
                            {
                                if let Ok(mut eng) = self.engine.lock() {
                                    eng.prev_track();
                                }
                            }

                            ui.add_space(6.0);

                            let play_icon = if is_playing { "⏸" } else { "▶" };
                            let play_btn = egui::Button::new(RichText::new(play_icon).size(15.0).color(Color32::WHITE))
                            .fill(accent)
                            .rounding(Rounding::same(20.0))
                            .min_size(Vec2::new(42.0, 34.0));
                            if ui.add(play_btn).clicked() {
                                if let Ok(mut eng) = self.engine.lock() {
                                    eng.toggle_play_pause();
                                }
                            }

                            ui.add_space(6.0);

                            if ui
                                .add_sized(
                                    Vec2::new(28.0, 32.0),
                                           egui::Button::new(RichText::new("⏭").size(16.0).color(primary_text)).frame(false),
                                )
                                .clicked()
                                {
                                    if let Ok(mut eng) = self.engine.lock() {
                                        eng.next_track();
                                    }
                                }

                                ui.add_space(4.0);

                                let (rep_icon, rep_color) = match repeat_mode {
                                    RepeatMode::Off => ("🔁", muted_text),
                              RepeatMode::All => ("🔁", accent),
                              RepeatMode::One => ("🔂", accent),
                                };
                                if ui
                                    .add_sized(
                                        Vec2::new(28.0, 32.0),
                                               egui::Button::new(RichText::new(rep_icon).size(14.0).color(rep_color)).frame(false),
                                    )
                                    .clicked()
                                    {
                                        if let Ok(mut eng) = self.engine.lock() {
                                            eng.repeat_mode = match eng.repeat_mode {
                                                RepeatMode::Off => RepeatMode::All,
                                                RepeatMode::All => RepeatMode::One,
                                                RepeatMode::One => RepeatMode::Off,
                                            };
                                        }
                                    }
                });

                ui.add_space(12.0);

                // Volume Slider
                ui.horizontal(|ui| {
                    let vol_row_w = 180.0;
                    ui.add_space((ui.available_width() - vol_row_w).max(0.0) / 2.0);
                    ui.label(
                        RichText::new(self.tr("Vol", "Lautst.", "音量", "Vol.", "Vol.", "Громк."))
                        .size(11.5)
                        .color(muted_text),
                    );
                    let vol_slider = egui::Slider::new(&mut volume, 0.0..=1.0)
                    .show_value(false)
                    .trailing_fill(true);
                    if ui.add_sized(Vec2::new(130.0, 16.0), vol_slider).changed() {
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
            .fill(center_fill)
            .rounding(panel_rounding)
            .outer_margin(egui::Margin::same(outer_margin))
            .stroke(if self.cozy_mode { border_stroke } else { Stroke::NONE })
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
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new(self.tr("Welcome Back", "Willkommen zurück", "おかえりなさい", "Bienvenido", "Bienvenue", "С возвращением"))
                        .font(FontId::proportional(24.0))
                        .strong()
                        .color(primary_text),
                    );
                    ui.with_layout(Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.hyperlink_to(
                            RichText::new("▶ YouTube").size(12.5).strong().color(accent),
                                        CREATOR_YT_URL,
                        );
                    });
                });
                ui.add_space(6.0);

                let total_secs: f32 = tracks_snapshot
                .iter()
                .filter_map(|t| t.duration.map(|d| d.as_secs_f32()))
                .sum();
                let stats_text = format!(
                    "{} {} • {}: {}h {}m",
                    tracks_snapshot.len(),
                                         self.tr("songs in library", "Lieder in Bibliothek", "曲ライブラリ", "canciones", "chansons dans la bibliothèque", "треков"),
                                         self.tr("Total Playtime", "Gesamte Spielzeit", "総再生時間", "Tiempo total", "Temps total", "Общее время"),
                                         (total_secs / 3600.0) as u32,
                                         ((total_secs % 3600.0) / 60.0) as u32
                );
                ui.label(RichText::new(stats_text).size(13.0).color(muted_text));
                ui.add_space(18.0);

                egui::ScrollArea::vertical().show(ui, |ui| {
                    ui.heading(
                        RichText::new(self.tr("Recently Added", "Neu hinzugefügt", "新着の曲", "Canciones recientes", "Nouveaux morceaux", "Новые треки"))
                        .size(16.0)
                        .color(primary_text),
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
                                    Vec2::new(142.0, 188.0),
                                                           egui::Layout::top_down(egui::Align::Min),
                                                           |ui| {
                                                               egui::Frame::none()
                                                               .fill(card_fill)
                                                               .stroke(border_stroke)
                                                               .rounding(Rounding::same(14.0))
                                                               .inner_margin(egui::Margin::same(10.0))
                                                               .show(ui, |ui| {
                                                                   ui.set_width(122.0);
                                                                   ui.vertical_centered(|ui| {
                                                                       Self::draw_artwork(ui, 95.0, track.accent_color, track.cover.as_ref(), false);
                                                                       ui.add_space(6.0);
                                                                       ui.add(egui::Label::new(RichText::new(&track.title).size(12.0).strong().color(primary_text)).truncate());
                                                                       ui.add(egui::Label::new(RichText::new(&track.artist).size(10.5).color(muted_text)).truncate());
                                                                       ui.add_space(5.0);
                                                                       if ui
                                                                           .add(
                                                                               egui::Button::new(RichText::new(self.tr("Play", "Abspielen", "再生", "Reproducir", "Lire", "Играть")).size(11.5).color(Color32::WHITE))
                                                                               .fill(accent)
                                                                               .rounding(Rounding::same(8.0)),
                                                                           )
                                                                           .clicked()
                                                                           {
                                                                               if let Ok(mut eng) = self.engine.lock() {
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
                            RichText::new(self.tr("Your Favorites", "Deine Favoriten", "お気に入り", "Tus favoritos", "Vos favoris", "Ваше избранное"))
                            .size(16.0)
                            .color(primary_text),
                        );
                        ui.add_space(10.0);
                        for &idx in fav_indices.iter().take(5) {
                            let track = &tracks_snapshot[idx];
                            let is_current = current_track_idx == Some(idx);

                            egui::Frame::none()
                            .fill(card_fill)
                            .stroke(border_stroke)
                            .rounding(Rounding::same(10.0))
                            .inner_margin(egui::Margin::symmetric(10.0, 6.0))
                            .show(ui, |ui| {
                                ui.horizontal(|ui| {
                                    if ui.button(if is_current && is_playing { "⏸" } else { "▶" }).clicked() {
                                        if let Ok(mut eng) = self.engine.lock() {
                                            eng.play_track(idx);
                                        }
                                    }
                                    Self::draw_artwork(ui, 28.0, track.accent_color, track.cover.as_ref(), false);
                                    ui.add(egui::Label::new(RichText::new(&track.title).strong().color(primary_text)).truncate());
                                    ui.add(egui::Label::new(RichText::new(&track.artist).color(muted_text)).truncate());
                                });
                            });
                            ui.add_space(4.0);
                        }
                    }
                });
                return;
            }

            // ARTISTS LIST (with real fetched artist PFPs)
            if self.active_tab == ActiveTab::Artists {
                ui.label(
                    RichText::new(self.tr("Artists", "Künstler", "アーティスト", "Artistas", "Artistes", "Исполнители"))
                    .font(FontId::proportional(24.0))
                    .strong()
                    .color(primary_text),
                );
                ui.add_space(10.0);
                let mut artists = BTreeSet::new();
                for t in &tracks_snapshot {
                    artists.insert(t.artist.clone());
                }
                egui::ScrollArea::vertical().show(ui, |ui| {
                    for artist in artists {
                        if self.online_avatars_enabled {
                            self.request_artist_avatar(&artist);
                        }
                        egui::Frame::none()
                        .fill(card_fill)
                        .stroke(border_stroke)
                        .rounding(Rounding::same(10.0))
                        .inner_margin(egui::Margin::symmetric(10.0, 6.0))
                        .show(ui, |ui| {
                            ui.horizontal(|ui| {
                                let (rect, _) = ui.allocate_exact_size(Vec2::splat(34.0), Sense::hover());
                                if self.online_avatars_enabled {
                                    if let Some(tex) = self.artist_avatars.get(&artist) {
                                        ui.painter().image(
                                            tex.id(),
                                                           rect,
                                                           egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
                                                           Color32::WHITE,
                                        );
                                    } else {
                                        ui.painter().circle_filled(rect.center(), 17.0, accent);
                                        let initial = artist.chars().next().unwrap_or('♪').to_uppercase().to_string();
                                        ui.painter().text(rect.center(), egui::Align2::CENTER_CENTER, initial, FontId::proportional(14.0), Color32::WHITE);
                                    }
                                } else {
                                    ui.painter().circle_filled(rect.center(), 17.0, card_fill);
                                    ui.painter().text(rect.center(), egui::Align2::CENTER_CENTER, "♪", FontId::proportional(14.0), primary_text);
                                }
                                ui.add_space(6.0);
                                if ui.add(egui::Button::new(RichText::new(&artist).size(15.0).color(primary_text)).frame(false)).clicked() {
                                    self.active_tab = ActiveTab::ArtistDetail(artist.clone());
                                }
                            });
                        });
                        ui.add_space(5.0);
                    }
                });
                return;
            }

            // ARTIST DETAIL VIEW
            if let ActiveTab::ArtistDetail(ref artist_name) = self.active_tab.clone() {
                ui.horizontal(|ui| {
                    if ui.button(self.tr("← Back", "← Zurück", "← 戻る", "← Volver", "← Retour", "← Назад")).clicked() {
                        self.active_tab = ActiveTab::Artists;
                    }
                    ui.label(RichText::new(artist_name).font(FontId::proportional(22.0)).strong().color(primary_text));
                });
                ui.add_space(12.0);
                egui::ScrollArea::vertical().show(ui, |ui| {
                    for &idx in &active_queue {
                        let t = &tracks_snapshot[idx];
                        let is_current = current_track_idx == Some(idx);
                        ui.horizontal(|ui| {
                            if ui.button(if is_current && is_playing { "⏸" } else { "▶" }).clicked() {
                                if let Ok(mut eng) = self.engine.lock() {
                                    eng.play_track(idx);
                                }
                            }
                            Self::draw_artwork(ui, 32.0, t.accent_color, t.cover.as_ref(), false);
                            ui.add(egui::Label::new(RichText::new(&t.title).strong().color(primary_text)).truncate());
                            ui.add(egui::Label::new(RichText::new(&t.album).color(muted_text)).truncate());
                        });
                        ui.add_space(4.0);
                    }
                });
                return;
            }

            // ALBUMS LIST
            if self.active_tab == ActiveTab::Albums {
                ui.label(RichText::new(self.tr("Albums", "Alben", "アルバム", "Álbumes", "Albums", "Альбомы")).font(FontId::proportional(24.0)).strong().color(primary_text));
                ui.add_space(10.0);
                let mut albums = BTreeSet::new();
                for t in &tracks_snapshot {
                    albums.insert(t.album.clone());
                }
                egui::ScrollArea::vertical().show(ui, |ui| {
                    for album in albums {
                        if ui.add(egui::Button::new(RichText::new(&album).size(15.0).color(primary_text)).frame(false)).clicked() {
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
                    if ui.button(self.tr("← Back", "← Zurück", "← 戻る", "← Volver", "← Retour", "← Назад")).clicked() {
                        self.active_tab = ActiveTab::Albums;
                    }
                    ui.label(RichText::new(album_name).font(FontId::proportional(22.0)).strong().color(primary_text));
                });
                ui.add_space(12.0);
                egui::ScrollArea::vertical().show(ui, |ui| {
                    for &idx in &active_queue {
                        let t = &tracks_snapshot[idx];
                        let is_current = current_track_idx == Some(idx);
                        ui.horizontal(|ui| {
                            if ui.button(if is_current && is_playing { "⏸" } else { "▶" }).clicked() {
                                if let Ok(mut eng) = self.engine.lock() {
                                    eng.play_track(idx);
                                }
                            }
                            Self::draw_artwork(ui, 32.0, t.accent_color, t.cover.as_ref(), false);
                            ui.add(egui::Label::new(RichText::new(&t.title).strong().color(primary_text)).truncate());
                            ui.add(egui::Label::new(RichText::new(&t.artist).color(muted_text)).truncate());
                        });
                        ui.add_space(4.0);
                    }
                });
                return;
            }

            // SETTINGS PAGE
            if self.active_tab == ActiveTab::Settings {
                let mut settings_changed = false;

                ui.label(
                    RichText::new(self.tr("Settings", "Einstellungen", "設定", "Configuración", "Paramètres", "Настройки"))
                    .font(FontId::proportional(24.0))
                    .strong()
                    .color(primary_text),
                );
                ui.add_space(12.0);

                ui.horizontal_wrapped(|ui| {
                    ui.label(RichText::new("Theme:").strong().color(primary_text));
                    if ui.selectable_value(&mut self.theme_mode, ThemeMode::LiquidGlass, "Liquid Glass").changed() {
                        if self.bg_preset == BackgroundPreset::AppleFrost {
                            self.bg_preset = BackgroundPreset::ObsidianAura;
                        }
                        settings_changed = true;
                    }
                    if ui.selectable_value(&mut self.theme_mode, ThemeMode::AppleLight, "Apple Light").changed() {
                        self.bg_preset = BackgroundPreset::AppleFrost;
                        settings_changed = true;
                    }
                    if ui.selectable_value(&mut self.theme_mode, ThemeMode::DarkBlack, "Dark Black").changed() {
                        self.bg_preset = BackgroundPreset::PureBlack;
                        settings_changed = true;
                    }
                });

                ui.add_space(8.0);

                ui.horizontal_wrapped(|ui| {
                    ui.label(RichText::new("Background:").strong().color(primary_text));
                    if ui.selectable_value(&mut self.bg_preset, BackgroundPreset::ObsidianAura, "Obsidian Aura").changed() {
                        self.bg_texture = None;
                        settings_changed = true;
                    }
                    if ui.selectable_value(&mut self.bg_preset, BackgroundPreset::AuroraNight, "Aurora Night").changed() {
                        self.bg_texture = None;
                        settings_changed = true;
                    }
                    if ui.selectable_value(&mut self.bg_preset, BackgroundPreset::AppleFrost, "Apple Frost").changed() {
                        self.bg_texture = None;
                        settings_changed = true;
                    }
                    if ui.selectable_value(&mut self.bg_preset, BackgroundPreset::PureBlack, "Pure Black").changed() {
                        self.bg_texture = None;
                        settings_changed = true;
                    }
                    if ui.selectable_value(&mut self.bg_preset, BackgroundPreset::CustomHex, "Custom Hex").changed() {
                        self.bg_texture = None;
                        settings_changed = true;
                    }
                });

                if self.bg_preset == BackgroundPreset::CustomHex {
                    ui.add_space(4.0);
                    ui.horizontal(|ui| {
                        ui.label(RichText::new("Hex Color:").color(primary_text));
                        if ui.text_edit_singleline(&mut self.custom_bg_hex).changed() {
                            settings_changed = true;
                        }
                    });
                }

                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    ui.label(RichText::new("BG Image Path:").color(primary_text));
                    ui.text_edit_singleline(&mut self.bg_image_path_input);
                    if ui.button("Apply Image").clicked() {
                        self.load_background_image(&self.bg_image_path_input.clone(), ctx);
                        settings_changed = true;
                    }
                    if self.bg_texture.is_some() && ui.button("Clear Image").clicked() {
                        self.bg_texture = None;
                        self.bg_image_path_input.clear();
                        settings_changed = true;
                    }
                });

                ui.add_space(8.0);
                if ui.checkbox(&mut self.cozy_mode, "Cozy Floating Panels").changed() {
                    settings_changed = true;
                }

                ui.add_space(8.0);
                let avatars_label = self
                .tr(
                    "Download Online Artist Profile Pictures",
                    "Online-Künstler-Profilbilder herunterladen",
                    "オンラインアーティスト画像をダウンロード",
                    "Descargar fotos de artistas online",
                    "Télécharger les photos d'artistes en ligne",
                    "Скачивать фото артистов онлайн",
                )
                .to_owned();
                if ui.checkbox(&mut self.online_avatars_enabled, avatars_label).changed() {
                    settings_changed = true;
                }

                ui.add_space(8.0);
                let lyrics_label = self
                .tr(
                    "Enable Synced Lyrics & Version Check (Original / Radio)",
                    "Synced Lyrics & Versions-Check aktivieren (Original / Radio)",
                    "同期歌詞を有効にする",
                    "Activar letras sincronizadas",
                    "Activer les paroles synchronisées",
                    "Включить синхронизированный текст",
                )
                .to_owned();
                if ui.checkbox(&mut self.lyrics_enabled, lyrics_label).changed() {
                    self.lyrics_track_path = None;
                    settings_changed = true;
                }

                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    ui.label(RichText::new("Language / Sprache:").strong().color(primary_text));
                    egui::ComboBox::from_label("")
                    .selected_text(format!("{:?}", self.language))
                    .show_ui(ui, |ui| {
                        settings_changed |= ui.selectable_value(&mut self.language, Language::English, "English").changed();
                        settings_changed |= ui.selectable_value(&mut self.language, Language::German, "Deutsch").changed();
                        settings_changed |= ui.selectable_value(&mut self.language, Language::Japanese, "日本語").changed();
                        settings_changed |= ui.selectable_value(&mut self.language, Language::Spanish, "Español").changed();
                        settings_changed |= ui.selectable_value(&mut self.language, Language::French, "Français").changed();
                        settings_changed |= ui.selectable_value(&mut self.language, Language::Russian, "Русский").changed();
                    });
                });

                if settings_changed {
                    self.save_state();
                }

                ui.add_space(12.0);
                ui.horizontal_wrapped(|ui| {
                    if ui.button("🔄 Reload CSS & External JS").clicked() {
                        self.reload_css_and_js();
                    }
                    if ui.button("🎨 Open theme.css").clicked() {
                        let _ = open::that(self.config_dir().join("theme.css"));
                    }
                    if ui.button("⚡ Open hooks.js").clicked() {
                        let _ = open::that(self.config_dir().join("hooks.js"));
                    }
                    if ui
                        .button(self.tr("📁 Open Music Folder", "📁 Musik-Ordner öffnen", "📁 音楽フォルダーを開く", "📁 Abrir carpeta de música", "📁 Ouvrir le dossier musique", "📁 Открыть папку с музыкой"))
                        .clicked()
                        {
                            let _ = open::that(&self.music_dir);
                        }
                });

                ui.add_space(14.0);
                egui::Frame::none()
                .fill(card_fill)
                .stroke(border_stroke)
                .rounding(Rounding::same(10.0))
                .inner_margin(egui::Margin::symmetric(12.0, 8.0))
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.label(RichText::new("Creator YouTube:").strong().color(primary_text));
                        ui.hyperlink_to(CREATOR_YT_URL, CREATOR_YT_URL);
                    });
                });
                return;
            }

            // SONG LIST VIEW
            let heading = match &self.active_tab {
                ActiveTab::AllSongs => self.tr("All Songs", "Alle Lieder", "すべての曲", "Todas las canciones", "Toutes les chansons", "Все треки").to_string(),
              ActiveTab::Favorites => self.tr("Favorites", "Favoriten", "お気に入り", "Favoritos", "Favoris", "Избранное").to_string(),
              ActiveTab::FolderPlaylist(name) => format!("{}: {}", self.tr("Folder", "Ordner", "フォルダー", "Carpeta", "Dossier", "Папка"), name),
              ActiveTab::CustomPlaylist(name) => format!("{}: {}", self.tr("Playlist", "Playlist", "プレイリスト", "Lista", "Liste", "Плейлист"), name),
              _ => self.tr("Songs", "Lieder", "曲", "Canciones", "Chansons", "Песни").to_string(),
            };

            ui.horizontal(|ui| {
                ui.label(RichText::new(heading).font(FontId::proportional(22.0)).strong().color(primary_text));
                ui.with_layout(Layout::right_to_left(egui::Align::Center), |ui| {
                    let hint_search = self.tr("Search...", "Suchen...", "検索...", "Buscar...", "Rechercher...", "Поиск...").to_string();
                    ui.add(
                        egui::TextEdit::singleline(&mut self.search_query)
                        .hint_text(hint_search)
                        .desired_width(150.0),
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
                    let version_tag = Self::detect_track_version(&t.title);

                    egui::Frame::none()
                    .fill(if is_current {
                        Color32::from_rgba_unmultiplied(accent.r(), accent.g(), accent.b(), 28)
                    } else {
                        card_fill
                    })
                    .stroke(border_stroke)
                    .rounding(Rounding::same(10.0))
                    .inner_margin(egui::Margin::symmetric(10.0, 6.0))
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.with_layout(Layout::right_to_left(egui::Align::Center), |ui| {
                            let fav_icon = if is_fav { "♥" } else { "♡" };
                            if ui
                                .button(RichText::new(fav_icon).color(if is_fav { accent } else { primary_text }))
                                .clicked()
                                {
                                    toggle_fav = Some(t.path.clone());
                                }

                                ui.menu_button("➕", |ui| {
                                    for pl_name in &custom_pl_keys {
                                        if ui.button(pl_name).clicked() {
                                            add_to_pl = Some((pl_name.clone(), t.path.clone()));
                                            ui.close_menu();
                                        }
                                    }
                                });

                                ui.with_layout(Layout::left_to_right(egui::Align::Center), |ui| {
                                    if ui
                                        .button(if is_current && is_playing { "⏸" } else { "▶" })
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
                                                           is_current && is_playing,
                                        );

                                        let max_text_w = ui.available_width().max(60.0);
                                        ui.allocate_ui_with_layout(
                                            Vec2::new(max_text_w, 24.0),
                                                                   Layout::left_to_right(egui::Align::Center),
                                                                   |ui| {
                                                                       ui.spacing_mut().item_spacing.x = 5.0;
                                                                       ui.add(
                                                                           egui::Label::new(
                                                                               RichText::new(&t.title).strong().color(primary_text),
                                                                           )
                                                                           .truncate(),
                                                                       );
                                                                       if version_tag != "Original" {
                                                                           ui.label(
                                                                               RichText::new(format!("[{}]", version_tag))
                                                                               .size(10.5)
                                                                               .color(accent),
                                                                           );
                                                                       }
                                                                       ui.label(RichText::new("—").color(muted_text));
                                                                       ui.add(
                                                                           egui::Label::new(
                                                                               RichText::new(&t.artist).color(muted_text),
                                                                           )
                                                                           .truncate(),
                                                                       );
                                                                   },
                                        );
                                });
                        });
                    });
                    ui.add_space(5.0);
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

fn render_svg_rgba(svg_bytes: &[u8], size: u32) -> Option<(Vec<u8>, u32, u32)> {
    let opt = usvg::Options::default();
    let tree = usvg::Tree::from_data(svg_bytes, &opt).ok()?;
    let mut pixmap = tiny_skia::Pixmap::new(size, size)?;
    let scale_x = size as f32 / tree.size().width();
    let scale_y = size as f32 / tree.size().height();
    let transform = tiny_skia::Transform::from_scale(scale_x, scale_y);
    resvg::render(&tree, transform, &mut pixmap.as_mut());
    Some((pixmap.take(), size, size))
}

fn load_svg_icon(svg_bytes: &[u8]) -> Option<egui::IconData> {
    let (rgba, width, height) = render_svg_rgba(svg_bytes, 128)?;
    Some(egui::IconData {
        rgba,
         width,
         height,
    })
}

#[cfg(target_os = "linux")]
fn install_linux_wayland_desktop_icon(svg_bytes: &[u8]) {
    let Some(home) = env::var_os("HOME").map(PathBuf::from) else {
        return;
    };
    let Some((rgba, width, height)) = render_svg_rgba(svg_bytes, 128) else {
        return;
    };

    let icon_dir = home.join(".local/share/icons/hicolor/128x128/apps");
    let apps_dir = home.join(".local/share/applications");
    let _ = fs::create_dir_all(&icon_dir);
    let _ = fs::create_dir_all(&apps_dir);

    let icon_path = icon_dir.join("lumen.png");
    if let Some(img_buf) = image::RgbaImage::from_raw(width, height, rgba) {
        let _ = img_buf.save(&icon_path);
    }

    if let Ok(exe_path) = env::current_exe() {
        let desktop_entry = format!(
            "[Desktop Entry]\nType=Application\nName=Lumen\nComment=Lumen Music Player\nExec=\"{}\"\nIcon=lumen\nTerminal=false\nCategories=Audio;Music;Player;\nStartupWMClass=lumen\n",
            exe_path.display()
        );
        let _ = fs::write(apps_dir.join("lumen.desktop"), desktop_entry);
    }

    let _ = std::process::Command::new("gtk-update-icon-cache")
    .args(["-f", "-t", &home.join(".local/share/icons/hicolor").to_string_lossy()])
    .output();
}

fn main() -> eframe::Result<()> {
    let svg_bytes = include_bytes!("../logo-transparent.svg");

    #[cfg(target_os = "linux")]
    install_linux_wayland_desktop_icon(svg_bytes);

    let mut viewport = egui::ViewportBuilder::default()
    .with_inner_size(Vec2::new(1040.0, 680.0))
    .with_min_inner_size(Vec2::new(860.0, 540.0))
    .with_title("Lumen")
    .with_app_id("lumen");

    if let Some(icon) = load_svg_icon(svg_bytes) {
        viewport = viewport.with_icon(Arc::new(icon));
    }

    let options = eframe::NativeOptions {
        viewport,
        ..Default::default()
    };

    eframe::run_native(
        "Lumen",
        options,
        Box::new(|cc| Ok(Box::new(LumenApp::new(cc)))),
    )
}
