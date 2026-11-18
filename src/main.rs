use eframe::egui::{
    self, Color32, ColorImage, FontId, RichText, Rounding, Sense, Stroke, TextureHandle,
    TextureOptions, Vec2,
};
use id3::TagLike;
use rodio::buffer::SamplesBuffer;
use rodio::{Decoder, OutputStream, OutputStreamHandle, Sink, Source};
use std::collections::{BTreeMap, BTreeSet};
use std::env;
use std::fs::{self, File};
use std::io::BufReader;
use std::path::{Path, PathBuf};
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
    Albums,
    FolderPlaylist(String),
    CustomPlaylist(String),
    Settings,
}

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

struct LumenApp {
    tracks: Vec<Track>,
    folder_playlists: Vec<String>,
    custom_playlists: CustomPlaylistMap,
    new_playlist_name: String,
    favorites: FavoriteSet,
    active_tab: ActiveTab,
    language: Language,
    repeat_mode: RepeatMode,
    search_query: String,
    current_track: Option<usize>,
    is_playing: bool,
    volume: f32,
    music_dir: PathBuf,
    status_message: String,

    // Audio Decoding & Seeking State
    current_samples: Vec<f32>,
    sample_rate: u32,
    channels: u16,
    playback_position: f32,
    track_duration: f32,
    playback_start_instant: Option<Instant>,

    _stream: OutputStream,
    stream_handle: OutputStreamHandle,
    sink: Option<Sink>,
}

impl LumenApp {
    fn new(cc: &eframe::CreationContext<'_>) -> Self {
        Self::configure_fonts(&cc.egui_ctx);
        Self::configure_apple_theme(&cc.egui_ctx);

        let (_stream, stream_handle) =
        OutputStream::try_default().expect("Failed to initialize audio output");

        let music_dir = Self::resolve_music_dir();
        let (tracks, folder_playlists) = Self::scan_music_folder(&music_dir, &cc.egui_ctx);

        let mut app = Self {
            tracks,
            folder_playlists,
            custom_playlists: CustomPlaylistMap::new(),
            new_playlist_name: String::new(),
            favorites: FavoriteSet::new(),
            active_tab: ActiveTab::Home,
            language: Language::English,
            repeat_mode: RepeatMode::Off,
            search_query: String::new(),
            current_track: None,
            is_playing: false,
            volume: 0.75,
            music_dir,
            status_message: String::new(),
            current_samples: Vec::new(),
            sample_rate: 44100,
            channels: 2,
            playback_position: 0.0,
            track_duration: 0.0,
            playback_start_instant: None,
            _stream,
            stream_handle,
            sink: None,
        };

        app.load_state();
        if app.custom_playlists.is_empty() {
            app.custom_playlists.insert(String::from("Chill Mix"), PathList::new());
        }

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
        let fav_content = self.favorites.iter()
        .map(|p| p.to_string_lossy().to_string())
        .collect::<Vec<_>>()
        .join("\n");
        let _ = fs::write(fav_path, fav_content);

        let settings_path = dir.join("settings.txt");
        let _ = fs::write(settings_path, format!("volume={}\nlanguage={:?}", self.volume, self.language));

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
                        self.volume = v.clamp(0.0, 1.0);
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
                        self.custom_playlists.entry(pl.clone()).or_default().push(p);
                    }
                }
            }
        }
    }

    fn tr<'a>(&self, en: &'a str, de: &'a str, ja: &'a str, es: &'a str, fr: &'a str) -> &'a str {
        match self.language {
            Language::English => en,
            Language::German => de,
            Language::Japanese => ja,
            Language::Spanish => es,
            Language::French => fr,
        }
    }

    fn perceived_volume(&self) -> f32 {
        (self.volume * self.volume).clamp(0.0, 1.0)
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
        let font_root = Path::new("/usr/share/fonts");

        if let Some(ui_path) = Self::find_font_file(
            font_root,
            &["inter-regular", "notosans-regular", "notosans[wght]", "cantarell", "liberationsans-regular"],
        ) {
            if let Ok(data) = fs::read(ui_path) {
                fonts.font_data.insert("system_ui".to_owned(), egui::FontData::from_owned(data));
                fonts.families.entry(egui::FontFamily::Proportional).or_default().insert(0, "system_ui".to_owned());
            }
        }
        ctx.set_fonts(fonts);
    }

    fn configure_apple_theme(ctx: &egui::Context) {
        let mut visuals = egui::Visuals::light();
        visuals.panel_fill = Color32::from_rgb(250, 250, 252);
        visuals.window_fill = Color32::WHITE;
        visuals.widgets.noninteractive.bg_fill = Color32::WHITE;
        visuals.widgets.inactive.bg_fill = Color32::from_rgb(240, 240, 245);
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
                            let raw_stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or("Unknown Track");
                            let mut title = raw_stem.to_string();
                            let mut artist = String::from("Unknown Artist");
                            let mut album = String::from("Unknown Album");
                            let mut cover = None;

                            if ext_lower == "mp3" {
                                if let Ok(tag) = id3::Tag::read_from_path(&path) {
                                    if let Some(t) = tag.title() { if !t.trim().is_empty() { title = t.trim().to_string(); } }
                                    if let Some(a) = tag.artist() { if !a.trim().is_empty() { artist = a.trim().to_string(); } }
                                    if let Some(al) = tag.album() { if !al.trim().is_empty() { album = al.trim().to_string(); } }
                                    if let Some(pic) = tag.pictures().next() {
                                        if let Ok(dyn_img) = image::load_from_memory(&pic.data) {
                                            let thumb = dyn_img.thumbnail(256, 256);
                                            let rgba = thumb.to_rgba8();
                                            let size = [rgba.width() as usize, rgba.height() as usize];
                                            let color_img = ColorImage::from_rgba_unmultiplied(size, rgba.as_flat_samples().as_slice());
                                            cover = Some(ctx.load_texture(format!("cover_{}", tracks.len()), color_img, TextureOptions::LINEAR));
                                        }
                                    }
                                }
                            }
                            let folder_playlist = if current_dir == root_dir {
                                String::from("General")
                            } else {
                                current_dir.file_name().and_then(|s| s.to_str()).unwrap_or("Folder").to_string()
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
                                        duration: None,
                            });
                        }
                    }
                }
            }
        }
    }

    fn play_track_from_position(&mut self, index: usize, start_secs: f32) {
        if index >= self.tracks.len() {
            return;
        }

        if let Some(old_sink) = self.sink.take() {
            old_sink.stop();
        }

        let track_path = self.tracks[index].path.clone();

        if let Some(curr) = self.current_track {
            if curr != index {
                self.tracks[curr].cover = None;
            }
        }

        if self.current_track != Some(index) || self.current_samples.is_empty() {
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
                    self.tracks[index].duration = Some(Duration::from_secs_f32(self.track_duration));
                }
            }
        }

        let total_channels = self.channels as usize;
        let sample_offset = (start_secs * self.sample_rate as f32 * total_channels as f32) as usize;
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
        } else if !self.tracks.is_empty() {
            self.play_track(0);
        }
    }

    fn get_active_queue(&self) -> Vec<usize> {
        let query_lower = self.search_query.to_lowercase();
        let mut queue = Vec::new();

        match &self.active_tab {
            ActiveTab::CustomPlaylist(pl_name) => {
                if let Some(paths) = self.custom_playlists.get(pl_name) {
                    for path in paths {
                        if let Some(track_idx) = self.tracks.iter().position(|t| &t.path == path) {
                            let t = &self.tracks[track_idx];
                            if query_lower.is_empty() || t.title.to_lowercase().contains(&query_lower) || t.artist.to_lowercase().contains(&query_lower) {
                                queue.push(track_idx);
                            }
                        }
                    }
                }
            }
            ActiveTab::Favorites => {
                for (idx, t) in self.tracks.iter().enumerate() {
                    if self.favorites.contains(&t.path) {
                        if query_lower.is_empty() || t.title.to_lowercase().contains(&query_lower) || t.artist.to_lowercase().contains(&query_lower) {
                            queue.push(idx);
                        }
                    }
                }
            }
            ActiveTab::FolderPlaylist(pl) => {
                for (idx, t) in self.tracks.iter().enumerate() {
                    if &t.folder_playlist == pl {
                        if query_lower.is_empty() || t.title.to_lowercase().contains(&query_lower) || t.artist.to_lowercase().contains(&query_lower) {
                            queue.push(idx);
                        }
                    }
                }
            }
            _ => {
                for (idx, t) in self.tracks.iter().enumerate() {
                    if query_lower.is_empty() || t.title.to_lowercase().contains(&query_lower) || t.artist.to_lowercase().contains(&query_lower) {
                        queue.push(idx);
                    }
                }
            }
        }
        queue
    }

    fn handle_track_finished(&mut self) {
        let queue = self.get_active_queue();
        if queue.is_empty() {
            self.is_playing = false;
            return;
        }

        let current_queue_pos = self.current_track.and_then(|curr| queue.iter().position(|&i| i == curr));

        match self.repeat_mode {
            RepeatMode::One => {
                if let Some(idx) = self.current_track {
                    self.play_track(idx);
                }
            }
            RepeatMode::All => {
                if let Some(pos) = current_queue_pos {
                    let next_pos = (pos + 1) % queue.len();
                    self.play_track(queue[next_pos]);
                } else {
                    self.play_track(queue[0]);
                }
            }
            RepeatMode::Off => {
                if let Some(pos) = current_queue_pos {
                    if pos + 1 < queue.len() {
                        self.play_track(queue[pos + 1]);
                    } else {
                        self.is_playing = false;
                        self.playback_position = self.track_duration;
                    }
                } else {
                    self.play_track(queue[0]);
                }
            }
        }
    }

    fn next_track(&mut self) {
        let queue = self.get_active_queue();
        if queue.is_empty() { return; }
        let pos = self.current_track.and_then(|curr| queue.iter().position(|&i| i == curr)).unwrap_or(0);
        let next_pos = (pos + 1) % queue.len();
        self.play_track(queue[next_pos]);
    }

    fn prev_track(&mut self) {
        let queue = self.get_active_queue();
        if queue.is_empty() { return; }
        let pos = self.current_track.and_then(|curr| queue.iter().position(|&i| i == curr)).unwrap_or(0);
        let prev_pos = if pos == 0 { queue.len() - 1 } else { pos - 1 };
        self.play_track(queue[prev_pos]);
    }

    fn format_time(secs: f32) -> String {
        let total_secs = secs.max(0.0) as u64;
        let mins = total_secs / 60;
        let s = total_secs % 60;
        format!("{:02}:{:02}", mins, s)
    }

    fn draw_artwork(ui: &mut egui::Ui, size: f32, color: Color32, cover: Option<&TextureHandle>, is_active: bool) {
        let (rect, _) = ui.allocate_exact_size(Vec2::splat(size), Sense::hover());
        let painter = ui.painter();
        let rounding = Rounding::same(size * 0.16);
        if let Some(tex) = cover {
            painter.image(tex.id(), rect, egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)), Color32::WHITE);
            painter.rect_stroke(rect, rounding, Stroke::new(1.0_f32, Color32::from_black_alpha(25)));
        } else {
            painter.rect_filled(rect, rounding, color);
            let icon_text = if is_active { "ılı" } else { "♪" };
            painter.text(rect.center(), egui::Align2::CENTER_CENTER, icon_text, FontId::proportional(size * 0.44), Color32::WHITE);
        }
    }
}

impl eframe::App for LumenApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        ctx.request_repaint_after(Duration::from_millis(if self.is_playing { 50 } else { 250 }));

        if self.is_playing {
            if let Some(start) = self.playback_start_instant {
                let current_pos = self.playback_position + start.elapsed().as_secs_f32();
                if current_pos >= self.track_duration && self.track_duration > 0.0 {
                    self.handle_track_finished();
                }
            }
            if let Some(sink) = &self.sink {
                if sink.empty() {
                    self.handle_track_finished();
                }
            }
        }

        // 1. LEFT SIDEBAR
        egui::SidePanel::left("sidebar_nav")
        .exact_width(210.0)
        .resizable(false)
        .frame(
            egui::Frame::none()
            .fill(Color32::from_rgb(240, 240, 245))
            .stroke(Stroke::new(1.0_f32, Color32::from_rgb(225, 225, 230)))
            .inner_margin(egui::Margin::symmetric(14.0, 16.0)),
        )
        .show(ctx, |ui| {
            ui.label(RichText::new("Lumen").font(FontId::proportional(22.0)).strong().color(Color32::from_rgb(29, 29, 31)));
            ui.add_space(14.0);

            let nav_items = [
                (ActiveTab::Home, "Home"),
              (ActiveTab::AllSongs, "All Songs"),
              (ActiveTab::Favorites, "Favorites"),
              (ActiveTab::Artists, "Artists"),
              (ActiveTab::Albums, "Albums"),
            ];

            for (tab, label) in nav_items {
                let selected = self.active_tab == tab;
                let fill = if selected { Color32::from_rgb(250, 45, 72) } else { Color32::TRANSPARENT };
                let text_color = if selected { Color32::WHITE } else { Color32::from_rgb(29, 29, 31) };
                if ui.add(egui::Button::new(RichText::new(label).size(13.5).color(text_color)).fill(fill).rounding(Rounding::same(8.0)).min_size(Vec2::new(ui.available_width(), 30.0))).clicked() {
                    self.active_tab = tab;
                }
                ui.add_space(3.0);
            }

            ui.add_space(12.0);
            ui.label(RichText::new(self.tr("PLAYLISTS", "PLAYLISTEN", "プレイリスト", "LISTAS", "LISTES")).size(11.0).strong().color(Color32::from_rgb(134, 134, 139)));
            ui.add_space(5.0);

            ui.horizontal(|ui| {
                ui.add(egui::TextEdit::singleline(&mut self.new_playlist_name).hint_text("New playlist...").desired_width(136.0));
                if ui.add(egui::Button::new(RichText::new("+").strong().color(Color32::WHITE)).fill(Color32::from_rgb(250, 45, 72)).rounding(Rounding::same(6.0)).min_size(Vec2::new(26.0, 24.0))).clicked() {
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
            egui::ScrollArea::vertical().id_salt("pl_scroll").max_height(180.0).show(ui, |ui| {
                for pl in &custom_names {
                    let count = self.custom_playlists.get(pl).map(|v| v.len()).unwrap_or(0);
                    let tab = ActiveTab::CustomPlaylist(pl.clone());
                    let selected = self.active_tab == tab;
                    let fill = if selected { Color32::from_rgb(250, 45, 72) } else { Color32::TRANSPARENT };
                    let text_color = if selected { Color32::WHITE } else { Color32::from_rgb(29, 29, 31) };
                    if ui.add(egui::Button::new(RichText::new(format!("{} ({})", pl, count)).size(13.0).color(text_color)).fill(fill).rounding(Rounding::same(8.0)).min_size(Vec2::new(ui.available_width(), 28.0))).clicked() {
                        self.active_tab = tab;
                    }
                    ui.add_space(2.0);
                }
            });

            ui.with_layout(egui::Layout::bottom_up(egui::Align::Min), |ui| {
                let selected = self.active_tab == ActiveTab::Settings;
                let fill = if selected { Color32::from_rgb(250, 45, 72) } else { Color32::WHITE };
                let text_color = if selected { Color32::WHITE } else { Color32::from_rgb(29, 29, 31) };
                if ui.add(egui::Button::new(RichText::new("Settings").size(13.5).color(text_color)).fill(fill).rounding(Rounding::same(8.0)).min_size(Vec2::new(ui.available_width(), 34.0))).clicked() {
                    self.active_tab = ActiveTab::Settings;
                }
            });
        });

        // 2. RIGHT SIDEBAR (NOW PLAYING & VOLUME)
        egui::SidePanel::right("now_playing_panel")
        .exact_width(250.0)
        .resizable(false)
        .frame(egui::Frame::none().fill(Color32::WHITE).stroke(Stroke::new(1.0_f32, Color32::from_rgb(225, 225, 230))).inner_margin(egui::Margin::symmetric(20.0, 20.0)))
        .show(ctx, |ui| {
            ui.vertical_centered(|ui| {
                ui.label(RichText::new("NOW PLAYING").size(11.0).strong().color(Color32::from_rgb(134, 134, 139)));
                ui.add_space(16.0);
                if let Some(idx) = self.current_track {
                    if let Some(track) = self.tracks.get(idx) {
                        Self::draw_artwork(ui, 180.0, track.accent_color, track.cover.as_ref(), self.is_playing);
                        ui.add_space(16.0);
                        ui.add(egui::Label::new(RichText::new(&track.title).size(16.0).strong().color(Color32::from_rgb(29, 29, 31))).truncate());
                        ui.add_space(4.0);
                        ui.add(egui::Label::new(RichText::new(&track.artist).size(13.0).color(Color32::from_rgb(134, 134, 139))).truncate());
                    }
                } else {
                    Self::draw_artwork(ui, 180.0, Color32::from_rgb(230, 230, 235), None, false);
                    ui.add_space(16.0);
                    ui.label(RichText::new("Not Playing").size(15.5).strong().color(Color32::from_rgb(134, 134, 139)));
                }
                ui.add_space(16.0);

                let mut current_pos = self.playback_position;
                if self.is_playing {
                    if let Some(start) = self.playback_start_instant {
                        current_pos = self.playback_position + start.elapsed().as_secs_f32();
                    }
                }
                current_pos = current_pos.clamp(0.0, self.track_duration.max(0.01));

                ui.horizontal(|ui| {
                    ui.label(RichText::new(Self::format_time(current_pos)).size(11.0).color(Color32::from_rgb(134, 134, 139)));
                    let slider = egui::Slider::new(&mut current_pos, 0.0..=self.track_duration.max(0.01)).show_value(false).trailing_fill(true);
                    let slider_resp = ui.add_sized(Vec2::new(125.0, 14.0), slider);
                    ui.label(RichText::new(Self::format_time(self.track_duration)).size(11.0).color(Color32::from_rgb(134, 134, 139)));

                    if slider_resp.drag_stopped() || slider_resp.clicked() {
                        if let Some(idx) = self.current_track {
                            self.play_track_from_position(idx, current_pos);
                        }
                    }
                });

                ui.add_space(14.0);
                ui.horizontal(|ui| {
                    if ui.add(egui::Button::new(RichText::new("Prev").size(14.0)).frame(false)).clicked() { self.prev_track(); }
                    let play_icon = if self.is_playing { "Pause" } else { "Play" };
                    if ui.add(egui::Button::new(RichText::new(play_icon).size(13.0).color(Color32::WHITE)).fill(Color32::from_rgb(250, 45, 72)).rounding(Rounding::same(24.0)).min_size(Vec2::new(48.0, 32.0))).clicked() {
                        self.toggle_play_pause();
                    }
                    if ui.add(egui::Button::new(RichText::new("Next").size(14.0)).frame(false)).clicked() { self.next_track(); }
                });

                ui.add_space(14.0);
                ui.horizontal(|ui| {
                    ui.add_space(10.0);
                    ui.label(RichText::new("Vol").size(12.0));
                    let vol_slider = egui::Slider::new(&mut self.volume, 0.0..=1.0).show_value(false).trailing_fill(true);
                    if ui.add_sized(Vec2::new(135.0, 18.0), vol_slider).changed() {
                        if let Some(sink) = &self.sink {
                            sink.set_volume(self.perceived_volume());
                        }
                        self.save_state();
                    }
                });
            });
        });

        // 3. CENTER PANEL
        egui::CentralPanel::default()
        .frame(egui::Frame::none().fill(Color32::from_rgb(250, 250, 252)).inner_margin(egui::Margin::symmetric(20.0, 18.0)))
        .show(ctx, |ui| {
            if self.active_tab == ActiveTab::Home {
                ui.label(RichText::new("Welcome Back").font(FontId::proportional(24.0)).strong().color(Color32::from_rgb(29, 29, 31)));
                ui.add_space(12.0);
                ui.label(RichText::new("Recently played and quick picks").size(13.0).color(Color32::from_rgb(134, 134, 139)));
                ui.add_space(16.0);

                let track_indices: Vec<usize> = self.tracks.iter().enumerate().take(6).map(|(i, _)| i).collect();
                egui::ScrollArea::vertical().show(ui, |ui| {
                    ui.heading(RichText::new("Quick Recommendations").size(16.0));
                    ui.add_space(8.0);
                    ui.horizontal_wrapped(|ui| {
                        for idx in track_indices {
                            if let Some(track) = self.tracks.get(idx) {
                                let title = track.title.clone();
                                let accent_color = track.accent_color;
                                let cover = track.cover.clone();

                                // FIX: Fixed-size container cards to avoid vertical stretching
                                ui.allocate_ui_with_layout(Vec2::new(140.0, 170.0), egui::Layout::top_down(egui::Align::Min), |ui| {
                                    egui::Frame::none()
                                    .fill(Color32::WHITE)
                                    .stroke(Stroke::new(1.0_f32, Color32::from_rgb(225, 225, 230)))
                                    .rounding(Rounding::same(12.0))
                                    .inner_margin(egui::Margin::same(10.0))
                                    .show(ui, |ui| {
                                        ui.set_width(120.0);
                                        ui.vertical_centered(|ui| {
                                            Self::draw_artwork(ui, 100.0, accent_color, cover.as_ref(), false);
                                            ui.add_space(6.0);
                                            ui.add(egui::Label::new(RichText::new(&title).size(12.0).strong()).truncate());
                                            ui.add_space(4.0);
                                            if ui.small_button("Play").clicked() {
                                                self.play_track(idx);
                                            }
                                        });
                                    });
                                });
                                ui.add_space(8.0);
                            }
                        }
                    });
                });
                return;
            }

            if self.active_tab == ActiveTab::Artists {
                ui.label(RichText::new("Artists").font(FontId::proportional(24.0)).strong());
                ui.add_space(10.0);
                let mut artists = BTreeSet::new();
                for t in &self.tracks { artists.insert(t.artist.clone()); }
                egui::ScrollArea::vertical().show(ui, |ui| {
                    for artist in artists {
                        ui.label(RichText::new(artist).size(15.0));
                        ui.add_space(6.0);
                    }
                });
                return;
            }

            if self.active_tab == ActiveTab::Albums {
                ui.label(RichText::new("Albums").font(FontId::proportional(24.0)).strong());
                ui.add_space(10.0);
                let mut albums = BTreeSet::new();
                for t in &self.tracks { albums.insert(t.album.clone()); }
                egui::ScrollArea::vertical().show(ui, |ui| {
                    for album in albums {
                        ui.label(RichText::new(album).size(15.0));
                        ui.add_space(6.0);
                    }
                });
                return;
            }

            if self.active_tab == ActiveTab::Settings {
                ui.label(RichText::new("Settings").font(FontId::proportional(24.0)).strong());
                ui.add_space(14.0);
                if ui.button("Clear RAM Cache").clicked() {
                    for t in &mut self.tracks { t.cover = None; }
                    ctx.memory_mut(|mem| mem.caches = Default::default());
                }
                return;
            }

            let heading = match &self.active_tab {
                ActiveTab::AllSongs => "All Songs".to_string(),
              ActiveTab::Favorites => "Favorites".to_string(),
              ActiveTab::FolderPlaylist(name) => format!("Folder: {}", name),
              ActiveTab::CustomPlaylist(name) => format!("Playlist: {}", name),
              _ => "Songs".to_string(),
            };

            ui.horizontal(|ui| {
                ui.label(RichText::new(heading).font(FontId::proportional(22.0)).strong());
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.add(egui::TextEdit::singleline(&mut self.search_query).hint_text("Search...").desired_width(140.0));
                });
            });
            ui.add_space(12.0);

            let queue = self.get_active_queue();
            egui::ScrollArea::vertical().show(ui, |ui| {
                let mut play_idx = None;
                for &idx in &queue {
                    let track = &self.tracks[idx];
                    let is_current = self.current_track == Some(idx);
                    ui.horizontal(|ui| {
                        if ui.button(if is_current && self.is_playing { "Pause" } else { "Play" }).clicked() {
                            play_idx = Some(idx);
                        }
                        ui.add(egui::Label::new(RichText::new(&track.title).strong()).truncate());
                        ui.add(egui::Label::new(RichText::new(&track.artist).color(Color32::GRAY)).truncate());
                    });
                    ui.add_space(4.0);
                }
                if let Some(idx) = play_idx {
                    self.play_track(idx);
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
    eframe::run_native("Lumen", options, Box::new(|cc| Ok(Box::new(LumenApp::new(cc)))))
}
