use nih_plug::prelude::*;
use nih_plug_egui::{
    create_egui_editor,
    egui::{self, Vec2},
    resizable_window::ResizableWindow,
    EguiState,
};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

/// File dialog on its own thread, without COM. The COM dialog from rfd
/// made Waveform crash hard (0xC0000409 fail-fast) on its GUI thread.
#[cfg(windows)]
mod picker {
    use std::ffi::OsString;
    use std::os::windows::ffi::OsStringExt;
    use std::path::PathBuf;

    #[repr(C)]
    struct OpenFileNameW {
        l_struct_size: u32,
        hwnd_owner: usize,
        h_instance: usize,
        filter: *const u16,
        custom_filter: *mut u16,
        max_cust_filter: u32,
        filter_index: u32,
        file: *mut u16,
        max_file: u32,
        file_title: *mut u16,
        max_file_title: u32,
        initial_dir: *const u16,
        title: *const u16,
        flags: u32,
        file_offset: u16,
        file_extension: u16,
        def_ext: *const u16,
        cust_data: isize,
        hook: usize,
        template: *const u16,
        reserved: usize,
        reserved2: u32,
        flags_ex: u32,
    }

    // Windows compares lStructSize with its own sizeof; if it does not match,
    // the dialog does nothing. So check it at build time.
    const _: () = assert!(std::mem::size_of::<OpenFileNameW>() == 152);

    #[link(name = "comdlg32")]
    extern "system" {
        fn GetOpenFileNameW(ofn: *mut OpenFileNameW) -> i32;
    }

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    /// Dialog filters: pairs of "name\0pattern\0", terminated by an
    /// extra zero. So the same dialog can pick a score, a program or a
    /// soundfont.
    pub const SCORE: &str = "MuseScore\0*.mscz;*.mscx\0Alle bestanden\0*.*\0\0";
    pub const EXE: &str = "Programma's\0*.exe\0Alle bestanden\0*.*\0\0";
    pub const SOUNDFONT: &str = "Soundfont\0*.sf3;*.sf2\0Alle bestanden\0*.*\0\0";

    /// Blocks until the user picks; meant for a dedicated thread.
    pub fn pick(start: &str, filter: &str, title: &str) -> Option<PathBuf> {
        blocking_pick(start, filter, title)
    }

    fn blocking_pick(start: &str, filter_text: &str, title_text: &str) -> Option<PathBuf> {
        let filter: Vec<u16> = filter_text.encode_utf16().collect();
        let mut file = vec![0u16; 1024];
        // Start in the folder of the last picked file.
        let dir: Vec<u16> = if start.is_empty() { Vec::new() } else { wide(start) };
        let title = wide(title_text);
        let mut ofn = OpenFileNameW {
            l_struct_size: std::mem::size_of::<OpenFileNameW>() as u32,
            hwnd_owner: 0,
            h_instance: 0,
            filter: filter.as_ptr(),
            custom_filter: std::ptr::null_mut(),
            max_cust_filter: 0,
            filter_index: 1,
            file: file.as_mut_ptr(),
            max_file: file.len() as u32,
            file_title: std::ptr::null_mut(),
            max_file_title: 0,
            initial_dir: if dir.is_empty() {
                std::ptr::null()
            } else {
                dir.as_ptr()
            },
            title: title.as_ptr(),
            // EXPLORER | FILEMUSTEXIST | PATHMUSTEXIST | NOCHANGEDIR
            flags: 0x0008_0000 | 0x0000_1000 | 0x0000_0800 | 0x0000_0008,
            file_offset: 0,
            file_extension: 0,
            def_ext: std::ptr::null(),
            cust_data: 0,
            hook: 0,
            template: std::ptr::null(),
            reserved: 0,
            reserved2: 0,
            flags_ex: 0,
        };
        let ok = unsafe { GetOpenFileNameW(&mut ofn) };
        if ok == 0 {
            return None;
        }
        let len = file.iter().position(|&c| c == 0).unwrap_or(0);
        if len == 0 {
            None
        } else {
            Some(PathBuf::from(OsString::from_wide(&file[..len])))
        }
    }
}

#[cfg(not(windows))]
mod picker {
    use std::path::PathBuf;

    #[allow(dead_code)]
    pub const SCORE: &str = "";
    #[allow(dead_code)]
    pub const EXE: &str = "";
    #[allow(dead_code)]
    pub const SOUNDFONT: &str = "";

    pub fn pick(_start: &str, _filter: &str, _title: &str) -> Option<PathBuf> {
        None
    }
}

mod export;

/// Soundfont for the plugin audio. A choice made in the window wins, then
/// S2V_SOUNDFONT, then soundfont.sf3 in the data folder, then whatever sits
/// next to a found MuseScore installation.
static SOUNDFONT: Mutex<Option<PathBuf>> = Mutex::new(None);

fn set_soundfont_override(path: Option<PathBuf>) {
    if let Ok(mut g) = SOUNDFONT.lock() {
        *g = path;
    }
}

fn soundfont_override() -> Option<PathBuf> {
    SOUNDFONT.lock().ok().and_then(|g| g.clone())
}

fn soundfont() -> Option<PathBuf> {
    if let Some(p) = soundfont_override() {
        if p.is_file() {
            return Some(p);
        }
    }
    if let Ok(p) = std::env::var("S2V_SOUNDFONT") {
        let p = PathBuf::from(p);
        if p.is_file() {
            return Some(p);
        }
    }
    let own = data_dir().join("soundfont.sf3");
    if own.is_file() {
        return Some(own);
    }
    soundfonts_near_musescore().into_iter().next()
}

/// The sf3/sf2 files in a folder, General soundfonts first.
fn soundfonts_in(dir: &Path) -> Vec<PathBuf> {
    let mut found: Vec<PathBuf> = match std::fs::read_dir(dir) {
        Ok(entries) => entries
            .filter_map(|e| e.ok())
            .map(|e| e.path())
            .filter(|p| {
                p.is_file()
                    && p.extension()
                        .and_then(|e| e.to_str())
                        .map(|e| matches!(e.to_ascii_lowercase().as_str(), "sf3" | "sf2"))
                        .unwrap_or(false)
            })
            .collect(),
        Err(_) => Vec::new(),
    };
    found.sort_by_key(|p| {
        let name = p
            .file_name()
            .map(|n| n.to_string_lossy().to_ascii_lowercase())
            .unwrap_or_default();
        if name.starts_with("musescore_general") || name.starts_with("ms basic") {
            0
        } else {
            1
        }
    });
    found
}

/// Soundfonts that sit next to a found MuseScore: MuseScore looks for its own
/// sound in sound/ or share/sound/ next to the exe. That also works for a
/// portable install, without a path from this machine in the code.
fn soundfonts_near_musescore() -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = Vec::new();
    for engine in export::engines() {
        let Some(bin) = engine.exe.parent() else {
            continue;
        };
        let roots: Vec<&Path> = match bin.parent() {
            Some(root) => vec![root, bin],
            None => vec![bin],
        };
        for root in roots {
            for sub in ["sound", "share/sound", "soundfonts", "share/soundfonts"] {
                for p in soundfonts_in(&root.join(sub)) {
                    if !out.contains(&p) {
                        out.push(p);
                    }
                }
            }
        }
    }
    out
}

/// f64 in an atomic u64 (std has no AtomicF64).
struct AtomicF64(AtomicU64);

impl AtomicF64 {
    fn new(v: f64) -> Self {
        Self(AtomicU64::new(v.to_bits()))
    }

    fn load(&self, order: Ordering) -> f64 {
        f64::from_bits(self.0.load(order))
    }

    fn store(&self, v: f64, order: Ordering) {
        self.0.store(v.to_bits(), order);
    }
}

// ---------------------------------------------------------------------------
// Manifest written by the export
// ---------------------------------------------------------------------------

#[derive(Clone, serde::Deserialize)]
pub struct PageMeta {
    pub file: String,
}

#[derive(Clone, serde::Deserialize)]
pub struct MeasureBox {
    pub page: usize,
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
    pub time: f64,
}

#[derive(Clone, serde::Deserialize)]
pub struct PartMeta {
    pub id: String,
    pub name: String,
}

fn default_spatium() -> f32 {
    1.764
}

#[derive(Clone, serde::Deserialize)]
pub struct Manifest {
    pub page_w_mm: f32,
    pub page_h_mm: f32,
    /// MuseScore measure space in mm; how much room the clef takes at
    /// the start of a system before the first note begins.
    #[serde(default = "default_spatium")]
    pub spatium_mm: f32,
    pub duration: f64,
    pub pages: Vec<PageMeta>,
    pub measures: Vec<MeasureBox>,
    #[serde(default)]
    pub parts: Vec<PartMeta>,
    #[serde(default)]
    pub midi: Option<String>,
    #[serde(default)]
    pub score: String,
}

impl Manifest {
    fn measure_at(&self, t: f64) -> Option<usize> {
        if self.measures.is_empty() {
            return None;
        }
        let idx = match self
            .measures
            .binary_search_by(|m| m.time.partial_cmp(&t).unwrap_or(std::cmp::Ordering::Less))
        {
            Ok(i) => i,
            Err(0) => 0,
            Err(i) => i - 1,
        };
        Some(idx)
    }
}

// ---------------------------------------------------------------------------
// Settings that stay with the user (not with the project)
// ---------------------------------------------------------------------------

/// One score in the plugin's list: its own path, part switches and
/// start point on the host timeline. Every score works exactly
/// as it did before; only the start point and the list are new.
#[derive(Clone, Default, PartialEq, serde::Serialize, serde::Deserialize)]
struct ScoreEntry {
    path: String,
    #[serde(default)]
    hidden: Vec<String>,
    #[serde(default)]
    muted: Vec<String>,
    /// Transport time (seconds) at which bar 1 of this score starts. If the
    /// score sits at bar 60 in the DAW, this is the time of that bar line.
    #[serde(default)]
    start_s: f64,
}

/// What the plugin keeps in the host plugin state: per project/track which
/// scores and parts belonged to it. nih-plug writes this when the project is
/// saved and restores it on load.
#[derive(Clone, Default, serde::Serialize, serde::Deserialize)]
struct Memory {
    score: String,
    hidden: Vec<String>,
    muted: Vec<String>,
    /// All scores of this track, with their start point.
    #[serde(default)]
    scores: Vec<ScoreEntry>,
    #[serde(default)]
    active: usize,
}

#[derive(Clone, serde::Serialize, serde::Deserialize)]
struct UiSettings {
    /// The active score; `hidden` and `muted` belong to it.
    score: String,
    hidden: Vec<String>,
    muted: Vec<String>,
    plugin_audio: bool,
    volume: f32,
    /// Chosen MuseScore program (empty = search automatically).
    #[serde(default)]
    musescore: String,
    /// Chosen soundfont for the plugin audio (empty = search automatically).
    #[serde(default)]
    soundfont: String,
    /// Notes light on dark instead of black on white.
    #[serde(default)]
    dark: bool,
    /// All scores of this plugin. `score`, `hidden` and `muted` are the
    /// working copy of the active entry.
    #[serde(default)]
    scores: Vec<ScoreEntry>,
    #[serde(default)]
    active: usize,
}

impl Default for UiSettings {
    fn default() -> Self {
        Self {
            score: String::new(),
            hidden: Vec::new(),
            muted: Vec::new(),
            plugin_audio: false,
            volume: 0.7,
            musescore: String::new(),
            soundfont: String::new(),
            dark: false,
            scores: Vec::new(),
            active: 0,
        }
    }
}

fn data_dir() -> PathBuf {
    std::env::var("LOCALAPPDATA")
        .map(|p| PathBuf::from(p).join("ScoreToVideo"))
        .unwrap_or_else(|_| PathBuf::from("."))
}

/// Own output folder per score, so several scores can sit side by side.
/// The name is a hash of the path: short and always the same for the same
/// file.
fn score_dir(path: &str) -> PathBuf {
    let mut h = crc32fast::Hasher::new();
    h.update(path.as_bytes());
    data_dir().join("s").join(format!("{:08x}", h.finalize()))
}

impl UiSettings {
    fn path() -> PathBuf {
        data_dir().join("ui.json")
    }

    fn load() -> Self {
        let mut s: Self = std::fs::read_to_string(Self::path())
            .ok()
            .and_then(|t| serde_json::from_str(&t).ok())
            .unwrap_or_default();
        s.normalize();
        if let Some(e) = s.scores.get(s.active) {
            s.score = e.path.clone();
            s.hidden = e.hidden.clone();
            s.muted = e.muted.clone();
        }
        s
    }

    /// Keep the list in sync with the loose fields: a ui.json from before the
    /// multi-score version only has `score` and is converted here.
    fn normalize(&mut self) {
        if self.scores.is_empty() {
            if !self.score.trim().is_empty() {
                self.scores.push(ScoreEntry {
                    path: self.score.clone(),
                    hidden: self.hidden.clone(),
                    muted: self.muted.clone(),
                    start_s: 0.0,
                });
            }
            self.active = 0;
            return;
        }
        if self.active >= self.scores.len() {
            self.active = 0;
        }
    }

    /// Write the working copy back to the active entry.
    fn sync_active(&mut self) {
        self.normalize();
        if let Some(e) = self.scores.get_mut(self.active) {
            e.path = self.score.clone();
            e.hidden = self.hidden.clone();
            e.muted = self.muted.clone();
        }
    }

    fn save(&mut self) {
        self.sync_active();
        if let Ok(txt) = serde_json::to_string_pretty(self) {
            let _ = std::fs::create_dir_all(data_dir());
            let _ = std::fs::write(Self::path(), txt);
        }
    }
}

// ---------------------------------------------------------------------------
// Shared state between the audio thread, background jobs and the GUI
// ---------------------------------------------------------------------------

struct Clip {
    rate: f64,
    samples: Vec<f32>,
    /// Gain applied to the peak while rendering (for the status line).
    gain: f32,
}

/// Soft limiter: below 0.8 nothing changes, above it the peak
/// bends towards 1.0, so a high volume does not clip hard in the buffer.
fn soft_clip(x: f32) -> f32 {
    const KNEE: f32 = 0.8;
    let a = x.abs();
    if a <= KNEE {
        return x;
    }
    let over = (a - KNEE) / (1.0 - KNEE);
    x.signum() * (KNEE + (1.0 - KNEE) * over.tanh())
}

struct Shared {
    pos: AtomicF64,
    playing: AtomicBool,
    tempo: AtomicF64,
    sample_rate: AtomicF64,
    volume: AtomicF64,
    audio_on: AtomicBool,
    clip: Mutex<Option<Clip>>,
    clip_src: Mutex<String>,
    /// Which score index the clip belongs to. When automation switches score,
    /// the old sound must not keep playing.
    clip_score: AtomicU64,
    /// Start point (transport time) of the active score.
    start_s: AtomicF64,
    /// Transport time of the bar line the playhead is on; that way
    /// "set here" takes that bar exactly.
    bar_start_s: AtomicF64,
    rendering: AtomicBool,
    exporting: AtomicBool,
    status: Mutex<String>,
}

impl Default for Shared {
    fn default() -> Self {
        Self {
            pos: AtomicF64::new(0.0),
            playing: AtomicBool::new(false),
            tempo: AtomicF64::new(0.0),
            sample_rate: AtomicF64::new(48000.0),
            volume: AtomicF64::new(0.7),
            audio_on: AtomicBool::new(false),
            clip: Mutex::new(None),
            clip_src: Mutex::new(String::new()),
            clip_score: AtomicU64::new(0),
            start_s: AtomicF64::new(0.0),
            bar_start_s: AtomicF64::new(0.0),
            rendering: AtomicBool::new(false),
            exporting: AtomicBool::new(false),
            status: Mutex::new(String::new()),
        }
    }
}

impl Shared {
    fn set_status(&self, s: impl Into<String>) {
        if let Ok(mut st) = self.status.lock() {
            *st = s.into();
        }
    }

    fn status(&self) -> String {
        self.status.lock().map(|s| s.clone()).unwrap_or_default()
    }
}

/// Render the MIDI offline to mono samples, so the plugin can play along
/// sample-exactly at any transport position (also after seek and loop).
fn render_midi_to_clip(path: &Path, rate: f64, duration: f64) -> Result<Clip, String> {
    use rustysynth_ext as rs;

    let sf_path = soundfont().ok_or_else(|| {
        "no soundfont found (set S2V_SOUNDFONT or put soundfont.sf3 in the data folder)".to_string()
    })?;
    let mut sf_file = std::fs::File::open(&sf_path).map_err(|e| format!("soundfont: {e}"))?;
    let sound_font =
        Arc::new(rs::SoundFont::new(&mut sf_file).map_err(|e| format!("soundfont: {e}"))?);
    let settings = rs::SynthesizerSettings::new(rate as i32);
    let synth = rs::Synthesizer::new(&sound_font, &settings).map_err(|e| format!("synth: {e}"))?;
    let mut seq = rs::MidiFileSequencer::new(synth);

    let mut midi_file = std::fs::File::open(path).map_err(|e| format!("midi: {e}"))?;
    let midi = Arc::new(rs::MidiFile::new(&mut midi_file).map_err(|e| format!("midi: {e}"))?);
    seq.play(&midi, false);

    let total = ((duration + 3.0) * rate) as usize;
    let mut out: Vec<f32> = Vec::with_capacity(total);
    let mut left = vec![0.0f32; 4096];
    let mut right = vec![0.0f32; 4096];

    while out.len() < total && !seq.end_of_sequence() {
        seq.render(&mut left, &mut right);
        for i in 0..left.len() {
            out.push(0.5 * (left[i] + right[i]));
        }
    }

    // The synth scales its output by a fixed 0.5 and MuseScore exports quiet
    // (measured: peak around -10 dBFS), so even volume 1.5 stayed quiet.
    // Normalise the peak to -1 dBFS: louder, with headroom left for the
    // volume slider. Never more than 8x, so noise is not blown up.
    let peak = out.iter().fold(0.0f32, |a, s| a.max(s.abs()));
    let gain = if peak > 1.0e-4 {
        (0.89 / peak).clamp(0.25, 8.0)
    } else {
        1.0
    };
    if (gain - 1.0).abs() > 1.0e-3 {
        for s in out.iter_mut() {
            *s *= gain;
        }
    }

    Ok(Clip {
        rate,
        samples: out,
        gain,
    })
}

fn start_clip_render(shared: Arc<Shared>, midi: PathBuf, rate: f64, duration: f64) {
    if shared.rendering.swap(true, Ordering::SeqCst) {
        return;
    }
    if let Ok(mut src) = shared.clip_src.lock() {
        *src = midi.display().to_string();
    }
    shared.set_status("Rendering audio...");
    std::thread::spawn(move || {
        match render_midi_to_clip(&midi, rate, duration) {
            Ok(clip) => {
                let secs = clip.samples.len() as f64 / clip.rate;
                let gain_db = 20.0 * (clip.gain.max(1.0e-6) as f64).log10();
                if let Ok(mut guard) = shared.clip.lock() {
                    *guard = Some(clip);
                }
                shared.set_status(format!("Audio ready ({secs:.0} s, {gain_db:+.1} dB)"));
            }
            Err(e) => {
                if let Ok(mut src) = shared.clip_src.lock() {
                    src.clear();
                }
                shared.set_status(format!("Audio failed: {e}"));
            }
        }
        shared.rendering.store(false, Ordering::SeqCst);
    });
}

/// Exports the chosen score with the current part selection, inside the plugin.
fn start_export(
    shared: Arc<Shared>,
    dir: PathBuf,
    score: String,
    hidden: Vec<String>,
    muted: Vec<String>,
    force: bool,
) {
    let log = export::Log::new(&dir);

    // Nothing changed since the last export? Then re-rendering is wasted work.
    if !force && export::up_to_date(&dir, &score, &hidden, &muted, export::DEFAULT_DPI) {
        log.line("export skipped: output is already up to date");
        shared.set_status("Already up to date (nothing changed)");
        return;
    }
    if shared.exporting.swap(true, Ordering::SeqCst) {
        return;
    }
    shared.set_status("Exporteren...");
    std::thread::spawn(move || {
        let req = export::Request {
            score: &score,
            outdir: &dir,
            hide: &hidden,
            mute: &muted,
            dpi: export::DEFAULT_DPI,
        };
        let status_shared = shared.clone();
        let mut progress = move |line: &str| status_shared.set_status(line);
        match export::export(&req, &log, &mut progress) {
            Ok(s) => {
                log.line(&format!(
                    "export done with MuseScore {}: {} pages, {} bars, {:.1} s of music in {:.1} s",
                    s.engine_major, s.pages, s.measures, s.duration, s.seconds
                ));
                shared.set_status(format!(
                    "Export done (MuseScore {}): {} pages, {:.0} s",
                    s.engine_major, s.pages, s.duration
                ));
            }
            Err(e) => {
                log.line(&format!("EXPORT FAILED: {}", e.replace('\n', " | ")));
                let first = e.lines().next().unwrap_or("unknown error").to_string();
                shared.set_status(format!("Export failed: {first}"));
            }
        }
        shared.exporting.store(false, Ordering::SeqCst);
    });
}

// ---------------------------------------------------------------------------
// Params
// ---------------------------------------------------------------------------

/// Name of the automation parameter, as it appears in the host too.
const SCORE_PARAM: &str = "actieve score";

#[derive(Params)]
struct ViewerParams {
    #[persist = "editor-state"]
    editor_state: Arc<EguiState>,
    /// Remembered per project/track which score belongs to it.
    #[persist = "viewer-memory"]
    memory: Arc<Mutex<Memory>>,
    /// Which score from the list the plugin shows. This is the automation
    /// parameter: put a lane on it and the host switches scores.
    #[id = "score"]
    active_score: IntParam,
}

impl Default for ViewerParams {
    fn default() -> Self {
        Self {
            editor_state: EguiState::from_size(960, 700),
            memory: Arc::new(Mutex::new(Memory::default())),
            active_score: IntParam::new(
                SCORE_PARAM,
                0,
                IntRange::Linear {
                    min: 0,
                    max: 63,
                },
            ),
        }
    }
}

// ---------------------------------------------------------------------------
// GUI-state
// ---------------------------------------------------------------------------

/// Which of the two external files the dialog picks.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Tool {
    MuseScore,
    Soundfont,
}

struct ViewerState {
    shared: Arc<Shared>,
    egui_state: Arc<EguiState>,
    dir: PathBuf,
    ui: UiSettings,
    /// Comes from the host plugin state (per project/track).
    memory: Arc<Mutex<Memory>>,
    manifest: Option<Manifest>,
    textures: Vec<egui::TextureHandle>,
    loaded_at: Option<SystemTime>,
    error: Option<String>,
    scroll_mm: f32,
    sheet: Vec<SheetPage>,
    sheet_h_mm: f32,
    page_h_mm: f32,
    last_frame: Option<Instant>,
    last_check: Option<Instant>,
    last_sync: Option<Instant>,
    dirty: bool,
    picker: Arc<Mutex<Option<PathBuf>>>,
    picking: Arc<AtomicBool>,
    /// Result of the program picker (MuseScore or soundfont).
    tool_picker: Arc<Mutex<Option<(Tool, PathBuf)>>>,
    /// What is found right now, for the two rows in the window.
    engine_path: Option<PathBuf>,
    soundfont_path: Option<PathBuf>,
    /// Last seen value of the automation parameter.
    param_seen: i32,
    /// On open we set the parameter once to the remembered score, so
    /// a project with several scores opens on the row it was closed on.
    param_init: bool,
    /// Choice from the score list, picked up after the window is drawn.
    pending_select: Option<usize>,
}

impl ViewerState {
    fn new(shared: Arc<Shared>, egui_state: Arc<EguiState>, memory: Arc<Mutex<Memory>>) -> Self {
        let mut st = Self {
            shared,
            egui_state,
            dir: data_dir(),
            ui: UiSettings::load(),
            memory,
            manifest: None,
            textures: Vec::new(),
            loaded_at: None,
            error: None,
            scroll_mm: 0.0,
            sheet: Vec::new(),
            sheet_h_mm: 1.0,
            page_h_mm: 1.0,
            last_frame: None,
            last_check: None,
            last_sync: None,
            dirty: false,
            picker: Arc::new(Mutex::new(None)),
            picking: Arc::new(AtomicBool::new(false)),
            tool_picker: Arc::new(Mutex::new(None)),
            engine_path: None,
            soundfont_path: None,
            param_seen: 0,
            param_init: true,
            pending_select: None,
        };
        // What the host saved for this project wins over the last used score.
        st.adopt_memory();
        st.remember();
        st.param_seen = st.ui.active as i32;
        st.apply_tools();
        st.scan_tools();
        st.shared
            .start_s
            .store(st.start_s(), Ordering::Relaxed);
        export::Log::new(&st.dir).line(&format!(
            "--- S2V Viewer {} gestart ---",
            env!("CARGO_PKG_VERSION")
        ));
        st
    }

    /// Write score and part switches to the plugin state, so the host keeps
    /// them with this project/track.
    fn remember(&self) {
        let mut scores = self.ui.scores.clone();
        if let Some(e) = scores.get_mut(self.ui.active) {
            e.path = self.ui.score.clone();
            e.hidden = self.ui.hidden.clone();
            e.muted = self.ui.muted.clone();
        }
        if let Ok(mut mem) = self.memory.lock() {
            if mem.score != self.ui.score
                || mem.hidden != self.ui.hidden
                || mem.muted != self.ui.muted
                || mem.scores != scores
                || mem.active != self.ui.active
            {
                mem.score = self.ui.score.clone();
                mem.hidden = self.ui.hidden.clone();
                mem.muted = self.ui.muted.clone();
                mem.scores = scores;
                mem.active = self.ui.active;
            }
        }
    }

    /// If the host just loaded a project, that saved state wins over
    /// ui.json. Returns whether anything changed.
    fn adopt_memory(&mut self) -> bool {
        let Ok(mem) = self.memory.lock() else {
            return false;
        };
        let has_list = !mem.scores.is_empty();
        if !has_list && (mem.score.trim().is_empty() || mem.score == self.ui.score) {
            return false;
        }
        if has_list && mem.scores == self.ui.scores && mem.active == self.ui.active {
            return false;
        }
        let (score, hidden, muted) = (mem.score.clone(), mem.hidden.clone(), mem.muted.clone());
        let (scores, active) = (mem.scores.clone(), mem.active);
        drop(mem);
        if has_list {
            self.ui.scores = scores;
            self.ui.active = active.min(self.ui.scores.len().saturating_sub(1));
        }
        self.ui.score = score;
        self.ui.hidden = hidden;
        self.ui.muted = muted;
        self.ui.normalize();
        self.ui.save();
        self.param_seen = self.ui.active as i32;
        self.shared
            .start_s
            .store(self.start_s(), Ordering::Relaxed);
        true
    }

    /// Start point of the active score: the transport time bar 1 falls on.
    fn start_s(&self) -> f64 {
        self.ui
            .scores
            .get(self.ui.active)
            .map(|e| e.start_s)
            .unwrap_or(0.0)
    }

    /// Folder with this score's output. If it is not there yet, it is the folder
    /// the export is about to create. An export from before the multi-score
    /// version sits in the data folder itself and stays valid there.
    fn out_dir(&self, path: &str) -> PathBuf {
        let own = score_dir(path);
        if own.join("viewer.json").is_file() {
            return own;
        }
        let legacy = self.dir.join("viewer.json");
        if legacy.is_file() {
            if let Ok(txt) = std::fs::read_to_string(&legacy) {
                if let Ok(m) = serde_json::from_str::<Manifest>(&txt) {
                    if m.score == path {
                        return self.dir.clone();
                    }
                }
            }
        }
        own
    }

    fn manifest_path(&self) -> PathBuf {
        self.out_dir(&self.ui.score).join("viewer.json")
    }

    /// Switch score. Every score keeps its own part switches and
    /// start point; nothing about a score's own behaviour changes.
    fn select(&mut self, idx: usize, ctx: &egui::Context) {
        self.param_seen = idx as i32;
        if idx >= self.ui.scores.len() {
            return;
        }
        if idx == self.ui.active && self.manifest.is_some() {
            return;
        }
        self.ui.sync_active();
        self.ui.active = idx;
        let e = self.ui.scores[idx].clone();
        self.ui.score = e.path;
        self.ui.hidden = e.hidden;
        self.ui.muted = e.muted;
        self.ui.save();
        self.remember();
        self.dirty = false;
        // The previous score's sound does not belong here any more.
        self.shared.start_s.store(e.start_s, Ordering::Relaxed);
        if let Ok(mut c) = self.shared.clip.lock() {
            *c = None;
        }
        if let Ok(mut s) = self.shared.clip_src.lock() {
            s.clear();
        }
        self.manifest = None;
        self.textures.clear();
        self.loaded_at = None;
        self.load(ctx);
        // Not prepared yet? Export now; the loader picks it up as soon as
        // viewer.json exists.
        if self.manifest.is_none() && !self.ui.score.trim().is_empty() {
            self.export_now(false);
        }
    }

    /// Add a score to the list and use it right away.
    fn add_score(&mut self, path: PathBuf, ctx: &egui::Context) {
        let s = path.display().to_string();
        self.ui.sync_active();
        if let Some(i) = self.ui.scores.iter().position(|e| e.path == s) {
            self.select(i, ctx);
            return;
        }
        self.ui.scores.push(ScoreEntry {
            path: s,
            hidden: Vec::new(),
            muted: Vec::new(),
            start_s: 0.0,
        });
        let last = self.ui.scores.len() - 1;
        self.select(last, ctx);
    }

    /// Set the start point of the active score.
    fn set_start(&mut self, v: f64) {
        let v = v.max(0.0);
        self.ui.sync_active();
        if let Some(e) = self.ui.scores.get_mut(self.ui.active) {
            e.start_s = v;
        }
        self.shared.start_s.store(v, Ordering::Relaxed);
        self.ui.save();
        self.remember();
    }

    fn load(&mut self, ctx: &egui::Context) {
        let dir = self.out_dir(&self.ui.score);
        let path = dir.join("viewer.json");
        let stamp = std::fs::metadata(&path).and_then(|m| m.modified()).ok();
        let txt = match std::fs::read_to_string(&path) {
            Ok(t) => t,
            Err(e) => {
                self.error = Some(format!(
                    "No viewer.json in {}\n{}\nPick a score and press Apply.",
                    dir.display(),
                    e
                ));
                self.manifest = None;
                self.textures.clear();
                return;
            }
        };
        let man: Manifest = match serde_json::from_str(&txt) {
            Ok(m) => m,
            Err(e) => {
                self.error = Some(format!("cannot read viewer.json: {e}"));
                return;
            }
        };

        // Part ids are per score; clean up ids from a previous song.
        let known: Vec<String> = man.parts.iter().map(|p| p.id.clone()).collect();
        let before = (self.ui.hidden.len(), self.ui.muted.len());
        self.ui.hidden.retain(|id| known.contains(id));
        self.ui.muted.retain(|id| known.contains(id));
        if before != (self.ui.hidden.len(), self.ui.muted.len()) {
            self.ui.save();
            self.remember();
        }

        let mut textures = Vec::with_capacity(man.pages.len());
        for p in &man.pages {
            let fp = dir.join(&p.file);
            match image::open(&fp) {
                Ok(img) => {
                    let mut rgba = img.to_rgba8();
                    let (w, h) = (rgba.width(), rgba.height());
                    if w > 4 && h > 4 {
                        let corner = rgba.get_pixel(2, 2).0;
                        let lum = 0.299 * corner[0] as f32
                            + 0.587 * corner[1] as f32
                            + 0.114 * corner[2] as f32;
                        // MuseScore takes its display preferences along when exporting,
                        // so a dark theme produces light notes on dark - sometimes
                        // with a transparent background. So we check whether the
                        // *notes* are light: on an opaque page that is the opposite of
                        // the background, on a transparent page the visible pixels
                        // decide.
                        let strokes_light = if corner[3] > 200 {
                            lum < 96.0
                        } else {
                            let mut som = 0.0f32;
                            let mut n = 0.0f32;
                            for px in rgba.pixels() {
                                if px.0[3] > 200 {
                                    som += 0.299 * px.0[0] as f32
                                        + 0.587 * px.0[1] as f32
                                        + 0.114 * px.0[2] as f32;
                                    n += 1.0;
                                }
                            }
                            som / n.max(1.0) > 128.0
                        };
                        if strokes_light != self.ui.dark {
                            for px in rgba.pixels_mut() {
                                px.0[0] = 255 - px.0[0];
                                px.0[1] = 255 - px.0[1];
                                px.0[2] = 255 - px.0[2];
                            }
                        }
                        // Then put it on a real background: paper or dark.
                        // That keeps the notation readable even if the export itself
                        // shipped no background.
                        let paper: [u32; 3] = if self.ui.dark {
                            [24, 24, 24]
                        } else {
                            [255, 255, 255]
                        };
                        for px in rgba.pixels_mut() {
                            let a = px.0[3] as u32;
                            for (c, p) in paper.iter().enumerate() {
                                px.0[c] = ((px.0[c] as u32 * a + *p * (255 - a)) / 255) as u8;
                            }
                            px.0[3] = 255;
                        }
                        if textures.is_empty() {
                            export::Log::new(&self.dir).line(&format!(
                                "page {}: {w}x{h}, corner rgb({},{},{},a{}), notes {}, display {}",
                                p.file,
                                corner[0], corner[1], corner[2], corner[3],
                                if strokes_light { "light" } else { "dark" },
                                if self.ui.dark { "dark" } else { "paper" }
                            ));
                        }
                    }
                    let size = [rgba.width() as usize, rgba.height() as usize];
                    let raw = rgba.as_raw().clone();
                    let color = egui::ColorImage::from_rgba_unmultiplied(size, &raw);
                    textures.push(ctx.load_texture(
                        p.file.clone(),
                        color,
                        egui::TextureOptions::LINEAR,
                    ));
                }
                Err(e) => {
                    self.error = Some(format!("{}: {e}", fp.display()));
                    return;
                }
            }
        }

        let (sheet, sheet_h_mm) = build_sheet(&man);
        self.page_h_mm = man.page_h_mm;
        self.sheet = sheet;
        self.sheet_h_mm = sheet_h_mm;

        self.manifest = Some(man);
        self.textures = textures;
        self.loaded_at = stamp;
        self.error = None;
        self.scroll_mm = 0.0;
        self.last_frame = None;
        self.shared
            .clip_score
            .store(self.ui.active as u64, Ordering::Relaxed);

        // The MIDI belongs to this export; old audio must not stay.
        if let Ok(mut src) = self.shared.clip_src.lock() {
            src.clear();
        }
        if let Ok(mut clip) = self.shared.clip.lock() {
            *clip = None;
        }
    }

    fn reload_if_changed(&mut self, ctx: &egui::Context) {
        let now = Instant::now();
        let due = self
            .last_check
            .map(|t| now.duration_since(t) > Duration::from_millis(700))
            .unwrap_or(true);
        if !due {
            return;
        }
        self.last_check = Some(now);
        let path = self.manifest_path();
        let stamp = std::fs::metadata(&path).and_then(|m| m.modified()).ok();
        if self.manifest.is_none() || stamp != self.loaded_at {
            self.load(ctx);
        }
    }

    /// Keep the audio thread settings in line with the switches.
    fn sync_audio(&mut self) {
        self.shared.audio_on.store(self.ui.plugin_audio, Ordering::Relaxed);
        self.shared.volume.store(self.ui.volume as f64, Ordering::Relaxed);

        if !self.ui.plugin_audio {
            return;
        }
        let (midi, dur) = match self.manifest.as_ref() {
            Some(m) => match m.midi.as_ref() {
                Some(f) => (self.out_dir(&self.ui.score).join(f), m.duration),
                None => return,
            },
            None => return,
        };
        let want = midi.display().to_string();
        let current = self.shared.clip_src.lock().map(|s| s.clone()).unwrap_or_default();
        let has_clip = self.shared.clip.lock().map(|c| c.is_some()).unwrap_or(false);
        if current != want || !has_clip {
            if self.shared.rendering.load(Ordering::Relaxed) {
                return;
            }
            if !midi.exists() {
                return;
            }
            let rate = self.shared.sample_rate.load(Ordering::Relaxed);
            start_clip_render(self.shared.clone(), midi, rate, dur);
        }
    }

    /// Feed the choices from ui.json into the export and soundfont lookups.
    fn apply_tools(&self) {
        let ms = self.ui.musescore.trim().to_string();
        export::set_forced_exe(if ms.is_empty() {
            None
        } else {
            Some(PathBuf::from(ms))
        });
        let sf = self.ui.soundfont.trim().to_string();
        set_soundfont_override(if sf.is_empty() {
            None
        } else {
            Some(PathBuf::from(sf))
        });
    }

    /// Look again at which program and soundfont we would use now.
    fn scan_tools(&mut self) {
        self.engine_path = export::engines().into_iter().next().map(|e| e.exe);
        self.soundfont_path = soundfont();
    }

    /// Store a hand-picked program or soundfont and apply it right away.
    /// `None` clears the choice, then the plugin searches again.
    fn set_tool(&mut self, which: Tool, path: Option<PathBuf>) {
        let text = path
            .map(|p| p.display().to_string())
            .unwrap_or_default();
        match which {
            Tool::MuseScore => self.ui.musescore = text,
            Tool::Soundfont => self.ui.soundfont = text,
        }
        self.ui.save();
        self.apply_tools();
        self.scan_tools();
        if which == Tool::Soundfont {
            // Different soundfont: the rendered audio is no longer valid.
            if let Ok(mut src) = self.shared.clip_src.lock() {
                src.clear();
            }
            if let Ok(mut clip) = self.shared.clip.lock() {
                *clip = None;
            }
            self.shared.set_status("Soundfont changed");
        }
    }

    fn export_now(&mut self, force: bool) {
        if self.ui.score.trim().is_empty() {
            self.shared.set_status("Pick a score first.");
            return;
        }
        let dir = self.out_dir(&self.ui.score);
        start_export(
            self.shared.clone(),
            dir,
            self.ui.score.clone(),
            self.ui.hidden.clone(),
            self.ui.muted.clone(),
            force,
        );
    }

    fn part_hidden(&self, id: &str) -> bool {
        self.ui.hidden.iter().any(|x| x == id)
    }

    fn part_muted(&self, id: &str) -> bool {
        self.ui.muted.iter().any(|x| x == id)
    }

    fn toggle(list: &mut Vec<String>, id: &str, want: bool) {
        if want {
            if !list.iter().any(|x| x == id) {
                list.push(id.to_string());
            }
        } else {
            list.retain(|x| x != id);
        }
    }
}

/// One page as it sits in the continuous strip: where it starts and which
/// part of the page image is visible (empty page margins are cut away).
struct SheetPage {
    y_mm: f32,
    crop_top_mm: f32,
    crop_h_mm: f32,
}

fn build_sheet(man: &Manifest) -> (Vec<SheetPage>, f32) {
    // Cut away the space left above and below the systems of a page,
    // otherwise every page turn leaves a gap of tens of millimetres.
    const PAD_MM: f32 = 8.0;

    let mut pages = Vec::with_capacity(man.pages.len());
    let mut y = 0.0f32;
    for (i, _) in man.pages.iter().enumerate() {
        let mut top = f32::MAX;
        let mut bottom = 0.0f32;
        for m in man.measures.iter().filter(|m| m.page == i) {
            top = top.min(m.y);
            bottom = bottom.max(m.y + m.h);
        }
        let (crop_top, crop_bottom) = if top.is_finite() && bottom > top {
            // The first page keeps its top: the title sits there.
            let t = if i == 0 { 0.0 } else { (top - PAD_MM).max(0.0) };
            (t, (bottom + PAD_MM).min(man.page_h_mm))
        } else {
            (0.0, man.page_h_mm)
        };
        let h = (crop_bottom - crop_top).max(1.0);
        pages.push(SheetPage {
            y_mm: y,
            crop_top_mm: crop_top,
            crop_h_mm: h,
        });
        y += h;
    }
    (pages, y.max(1.0))
}

fn draw_page(ui: &mut egui::Ui, state: &mut ViewerState) {
    if state.manifest.is_none() {
        ui.vertical_centered(|ui| {
            ui.add_space(24.0);
            ui.heading("No score loaded yet");
            ui.add_space(6.0);
            if let Some(err) = state.error.as_deref() {
                ui.label(err);
            }
        });
        return;
    }

    let pos = state.shared.pos.load(Ordering::Relaxed);
    // The score starts where the user puts it: bar 1 at `start` seconds of
    // the timeline. Without a start point that is simply 0 and nothing changes.
    let start = state.start_s();
    let score_pos = pos - start;
    let playing = state.shared.playing.load(Ordering::Relaxed);

    let manifest = state.manifest.as_ref().unwrap();
    let idx = manifest.measure_at(score_pos).unwrap_or(0);
    let m = manifest.measures[idx].clone();
    let t0 = m.time;
    let t1 = manifest
        .measures
        .get(idx + 1)
        .map(|n| n.time)
        .unwrap_or_else(|| manifest.duration.max(t0 + 0.001));
    let frac = if t1 > t0 {
        ((score_pos - t0) / (t1 - t0)).clamp(0.0, 1.0) as f32
    } else {
        0.0
    };

    let page_w_mm = manifest.page_w_mm.max(1.0);
    let page_h_mm = state.page_h_mm.max(1.0);
    let sheet_h_mm = state.sheet_h_mm.max(1.0);

    let avail = ui.available_size();
    let (rect, _response) = ui.allocate_exact_size(avail, egui::Sense::hover());
    if rect.width() < 8.0 || rect.height() < 8.0 {
        return;
    }

    let px_per_mm = rect.width() / page_w_mm;
    let view_h_mm = rect.height() / px_per_mm;

    // Position of this bar in the continuous strip, not within one page.
    let (page_y_mm, crop_top_mm) = state
        .sheet
        .get(m.page)
        .map(|p| (p.y_mm, p.crop_top_mm))
        .unwrap_or((0.0, 0.0));
    let measure_y_mm = page_y_mm + (m.y - crop_top_mm);

    let target = (measure_y_mm + m.h * 0.5 - view_h_mm * 0.42)
        .clamp(0.0, (sheet_h_mm - view_h_mm).max(0.0));
    let dt = state
        .last_frame
        .map(|t| t.elapsed().as_secs_f32())
        .unwrap_or(0.016)
        .clamp(0.001, 0.1);
    state.last_frame = Some(Instant::now());
    if playing || (state.scroll_mm - target).abs() > 0.01 {
        let alpha = 1.0 - (-dt * 9.0).exp();
        state.scroll_mm += (target - state.scroll_mm) * alpha;
        ui.ctx().request_repaint();
    }

    let painter = ui.painter().with_clip_rect(rect);
    let bg = if state.ui.dark { 24 } else { 255 };
    painter.rect_filled(rect, 0.0, egui::Color32::from_gray(bg));

    // All pages as one strip, top to bottom; draw only what is on screen.
    for (i, p) in state.sheet.iter().enumerate() {
        let Some(tex) = state.textures.get(i) else {
            continue;
        };
        let top_px = rect.top() + (p.y_mm - state.scroll_mm) * px_per_mm;
        let h_px = p.crop_h_mm * px_per_mm;
        if top_px > rect.bottom() || top_px + h_px < rect.top() {
            continue;
        }
        let page_rect = egui::Rect::from_min_size(
            egui::pos2(rect.left(), top_px),
            egui::vec2(rect.width(), h_px),
        );
        let uv = egui::Rect::from_min_max(
            egui::pos2(0.0, p.crop_top_mm / page_h_mm),
            egui::pos2(1.0, (p.crop_top_mm + p.crop_h_mm) / page_h_mm),
        );
        painter.image(tex.id(), page_rect, uv, egui::Color32::WHITE);
    }

    // The cursor runs from the first note of this bar to the first note of
    // the next bar, or to the bar line if that starts a new system.
    // The distance from the bar line to the first note was measured on the
    // page image: at a system start the clef sits there (T/A/B, up to ~4.6 mm),
    // inside a system the first note starts at ~2.8 mm.
    let eerste_noot = |mm: &MeasureBox, i: usize| -> f32 {
        let vorige = i.checked_sub(1).and_then(|k| manifest.measures.get(k));
        let start = match vorige {
            None => true,
            Some(p) => p.page != mm.page || (p.y - mm.y).abs() > 2.0,
        };
        (manifest.spatium_mm * if start { 2.9 } else { 1.6 }).min(mm.w * 0.45)
    };
    let x0 = m.x + eerste_noot(&m, idx);
    let x1 = match manifest.measures.get(idx + 1) {
        // Same system: run on to the first note of the next bar.
        Some(nm) if nm.page == m.page && (nm.y - m.y).abs() <= 2.0 => {
            nm.x + eerste_noot(nm, idx + 1)
        }
        // New system or last bar: up to the bar line.
        _ => m.x + m.w,
    };
    let cx_mm = x0 + (x1 - x0) * frac;
    let cx = rect.left() + cx_mm * px_per_mm;
    let bar_w = (rect.width() * 0.005).clamp(2.0, 6.0);
    let top = rect.top() + (measure_y_mm - state.scroll_mm) * px_per_mm;
    let bottom = rect.top() + (measure_y_mm - state.scroll_mm + m.h) * px_per_mm;
    painter.rect_filled(
        egui::Rect::from_min_max(
            egui::pos2(cx - bar_w * 0.5, top),
            egui::pos2(cx + bar_w * 0.5, bottom),
        ),
        1.0,
        egui::Color32::from_rgb(0x2D, 0x7F, 0xF9),
    );

    let offset = if start.abs() > 0.0005 {
        format!("  (start {start:.2} s)")
    } else {
        String::new()
    };
    let info = format!(
        "bar {}/{}   {:.2} s{}   {:.0} bpm   v{}",
        idx + 1,
        manifest.measures.len(),
        score_pos,
        offset,
        state.shared.tempo.load(Ordering::Relaxed),
        env!("CARGO_PKG_VERSION")
    );
    painter.text(
        rect.left_top() + egui::vec2(8.0, 6.0),
        egui::Align2::LEFT_TOP,
        info,
        egui::FontId::proportional(13.0),
        egui::Color32::from_gray(200),
    );
}

/// This plugin's scores: which ones there are, which is active and where each
/// score starts on the timeline. The active row is the same as the value of the
/// automation parameter.
fn draw_scores(
    ui: &mut egui::Ui,
    state: &mut ViewerState,
    setter: &ParamSetter,
    params: &ViewerParams,
) {
    ui.heading("Scores");
    ui.small(format!(
        "automation-parameter \"{SCORE_PARAM}\": 0 = eerste score"
    ));
    ui.add_space(4.0);

    if state.ui.scores.is_empty() {
        ui.small("No score yet. Use Pick score...");
    }
    let mut want: Option<usize> = None;
    for (i, e) in state.ui.scores.iter().enumerate() {
        let actief = i == state.ui.active;
        let naam = Path::new(&e.path)
            .file_name()
            .map(|s| s.to_string_lossy().to_string())
            .unwrap_or_else(|| e.path.clone());
        ui.horizontal(|ui| {
            let teken = if actief { "●" } else { "○" };
            if ui
                .selectable_label(actief, format!("{teken} {}", i + 1))
                .on_hover_text(&e.path)
                .clicked()
            {
                want = Some(i);
            }
            let label = if e.start_s.abs() > 0.0005 {
                format!("{naam}  +{:.1} s", e.start_s)
            } else {
                naam
            };
            if ui
                .selectable_label(actief, label)
                .on_hover_text(&e.path)
                .clicked()
            {
                want = Some(i);
            }
        });
    }
    if let Some(i) = want {
        setter.set_parameter(&params.active_score, i as i32);
        state.pending_select = Some(i);
    }

    ui.add_space(6.0);
    if !state.ui.scores.is_empty() {
        let start = state.start_s();
        let mut value = start;
        let mut here = false;
        let mut zero = false;
        ui.horizontal(|ui| {
            ui.label("start:");
            ui.add(
                egui::DragValue::new(&mut value)
                    .speed(0.05)
                    .suffix(" s"),
            );
            here = ui
                .button("here")
                .on_hover_text(
                    "Put the playhead on the bar where this score starts (e.g. bar 60) and press here: bar 1 of the score then lands on that bar line.",
                )
                .clicked();
            zero = ui.button("0").on_hover_text("Back to the start of the timeline").clicked();
        });
        if here {
            value = state.shared.bar_start_s.load(Ordering::Relaxed);
        }
        if zero {
            value = 0.0;
        }
        if value != start {
            state.set_start(value);
        }
        ui.small(format!(
            "bar 1 of this score falls at {:.2} s of the timeline",
            state.start_s()
        ));
    }
    ui.add_space(10.0);
    ui.separator();
}

fn draw_parts(ui: &mut egui::Ui, state: &mut ViewerState) {
    let Some(manifest) = state.manifest.clone() else {
        return;
    };
    ui.heading("Parts");
    ui.small("show = on screen, sound = in the export/MIDI");
    ui.add_space(4.0);
    for p in &manifest.parts {
        let mut show = !state.part_hidden(&p.id);
        let mut sound = !state.part_muted(&p.id);
        ui.horizontal(|ui| {
            if ui.checkbox(&mut show, "").changed() {
                ViewerState::toggle(&mut state.ui.hidden, &p.id, !show);
                state.dirty = true;
            }
            if ui.checkbox(&mut sound, "").changed() {
                ViewerState::toggle(&mut state.ui.muted, &p.id, !sound);
                state.dirty = true;
            }
            ui.label(&p.name);
        });
    }
    ui.add_space(6.0);
    if state.dirty {
        ui.colored_label(egui::Color32::from_rgb(0xE0, 0xA0, 0x30), "Not applied");
    }
    if ui
        .add_enabled(
            !state.shared.exporting.load(Ordering::Relaxed),
            egui::Button::new("Apply"),
        )
        .clicked()
    {
        state.dirty = false;
        state.ui.save();
        state.remember();
        state.export_now(false);
    }
    ui.add_space(10.0);
    ui.separator();
    ui.heading("Plugin audio");
    let mut pee = state.ui.plugin_audio;
    if ui.checkbox(&mut pee, "Plugin-audio").changed() {
        state.ui.plugin_audio = pee;
        state.ui.save();
        if !pee {
            if let Ok(mut c) = state.shared.clip.lock() {
                *c = None;
            }
            if let Ok(mut s) = state.shared.clip_src.lock() {
                s.clear();
            }
        }
    }
    let mut vol = state.ui.volume;
    if ui
        .add(egui::Slider::new(&mut vol, 0.0..=1.5).text("volume"))
        .changed()
    {
        state.ui.volume = vol;
        state.ui.save();
    }
    let status = state.shared.status();
    if !status.is_empty() {
        ui.small(status);
    }
    ui.small(format!("log: {}", data_dir().join("log.txt").display()));
}

/// MuseScore and soundfont: the two things the plugin needs from the system.
/// They are searched automatically, but you can point at them yourself; that
/// choice is kept in ui.json.
fn draw_tools(ui: &mut egui::Ui, state: &mut ViewerState) {
    ui.add_space(10.0);
    ui.separator();
    ui.heading("MuseScore");
    ui.small("needed to render the score");
    tool_row(ui, state, Tool::MuseScore);
    ui.add_space(8.0);
    ui.heading("Soundfont");
    ui.small("needed for the plugin audio (.sf3/.sf2)");
    tool_row(ui, state, Tool::Soundfont);
}

fn tool_row(ui: &mut egui::Ui, state: &mut ViewerState, which: Tool) {
    let warn = egui::Color32::from_rgb(0xE0, 0x60, 0x40);
    let chosen = match which {
        Tool::MuseScore => state.ui.musescore.clone(),
        Tool::Soundfont => state.ui.soundfont.clone(),
    };
    let found = match which {
        Tool::MuseScore => state.engine_path.clone(),
        Tool::Soundfont => state.soundfont_path.clone(),
    };
    let shown = if chosen.trim().is_empty() {
        found
    } else {
        Some(PathBuf::from(chosen.trim()))
    };
    match &shown {
        Some(p) if p.is_file() => {
            ui.small(p.display().to_string());
        }
        Some(p) => {
            ui.colored_label(warn, format!("does not exist: {}", p.display()));
        }
        None => {
            ui.colored_label(warn, "not found");
        }
    }

    let mut rescan = false;
    let mut choose = false;
    let mut reset = false;
    let busy = state.picking.load(Ordering::Relaxed);
    ui.horizontal(|ui| {
        rescan = ui
            .button("Search")
            .on_hover_text("Search the default folders and PATH again")
            .clicked();
        choose = ui
            .add_enabled(!busy, egui::Button::new("Choose..."))
            .on_hover_text("Point at the program or file yourself")
            .clicked();
        if !chosen.trim().is_empty() {
            reset = ui
                .button("auto")
                .on_hover_text("Clear the choice and search again")
                .clicked();
        }
    });

    if rescan {
        state.scan_tools();
    }
    if reset {
        state.set_tool(which, None);
    }
    if choose {
        let start = shown
            .as_ref()
            .and_then(|p| p.parent())
            .map(|p| p.display().to_string())
            .unwrap_or_default();
        let slot = state.tool_picker.clone();
        let flag = state.picking.clone();
        flag.store(true, Ordering::SeqCst);
        std::thread::spawn(move || {
            let (filter, title) = match which {
                Tool::MuseScore => (picker::EXE, "Choose the MuseScore program"),
                Tool::Soundfont => (picker::SOUNDFONT, "Choose a soundfont"),
            };
            if let Some(p) = picker::pick(&start, filter, title) {
                if let Ok(mut s) = slot.lock() {
                    *s = Some((which, p));
                }
            }
            flag.store(false, Ordering::SeqCst);
        });
    }
}

// ---------------------------------------------------------------------------
// Plugin
// ---------------------------------------------------------------------------

struct Viewer {
    params: Arc<ViewerParams>,
    shared: Arc<Shared>,
}

impl Default for Viewer {
    fn default() -> Self {
        Self {
            params: Arc::new(ViewerParams::default()),
            shared: Arc::new(Shared::default()),
        }
    }
}

impl Plugin for Viewer {
    const NAME: &'static str = "S2V Viewer";
    const VENDOR: &'static str = "John Ruler";
    const URL: &'static str = "https://github.com/KobeMotmans/s2v-viewer";
    const EMAIL: &'static str = "noreply@example.com";
    const VERSION: &'static str = env!("CARGO_PKG_VERSION");
    const AUDIO_IO_LAYOUTS: &'static [AudioIOLayout] = &[AudioIOLayout {
        main_input_channels: std::num::NonZeroU32::new(2),
        main_output_channels: std::num::NonZeroU32::new(2),
        ..AudioIOLayout::const_default()
    }];
    const MIDI_INPUT: MidiConfig = MidiConfig::None;
    const SAMPLE_ACCURATE_AUTOMATION: bool = true;
    type SysExMessage = ();
    type BackgroundTask = ();

    fn params(&self) -> Arc<dyn Params> {
        self.params.clone()
    }

    fn editor(&mut self, _async_executor: AsyncExecutor<Self>) -> Option<Box<dyn Editor>> {
        let shared = self.shared.clone();
        let editor_state = self.params.editor_state.clone();
        let memory = self.params.memory.clone();
        let params = self.params.clone();
        create_egui_editor(
            editor_state.clone(),
            ViewerState::new(shared, editor_state.clone(), memory),
            |_ctx, _state| {},
            move |ctx, setter, state| {
                state.reload_if_changed(ctx);
                state.sync_audio();

                // Once a second while playing: where is the transport time,
                // which bar belongs to it and how long did the frame take? That shows
                // afterwards whether the cursor itself is slow or the drawing is.
                if state.shared.playing.load(Ordering::Relaxed)
                    && state
                        .last_sync
                        .map(|t| t.elapsed() > Duration::from_secs(1))
                        .unwrap_or(true)
                {
                    state.last_sync = Some(Instant::now());
                    let pos = state.shared.pos.load(Ordering::Relaxed);
                    let frame_ms = ctx.input(|i| i.unstable_dt) * 1000.0;
                    if let Some(m) = state.manifest.as_ref() {
                        let idx = m.measure_at(pos - state.start_s()).unwrap_or(0);
                        let t0 = m.measures[idx].time;
                        let t1 = m
                            .measures
                            .get(idx + 1)
                            .map(|n| n.time)
                            .unwrap_or(m.duration);
                        export::Log::new(&state.dir).line(&format!(
                            "sync: pos={pos:.3} bar={} t0={t0:.3} t1={t1:.3} frame={frame_ms:.1} ms",
                            idx + 1
                        ));
                    }
                }

                // The dialog runs on its own thread; here we only pick up the result.
                let picked = if state.picking.load(Ordering::Relaxed) {
                    None
                } else {
                    state.picker.lock().ok().and_then(|mut slot| slot.take())
                };
                if let Some(p) = picked {
                    state.add_score(p, ctx);
                    setter.set_parameter(&params.active_score, state.ui.active as i32);
                }
                // Same dialog, but for MuseScore or the soundfont.
                if !state.picking.load(Ordering::Relaxed) {
                    let tool = state
                        .tool_picker
                        .lock()
                        .ok()
                        .and_then(|mut slot| slot.take());
                    if let Some((which, path)) = tool {
                        state.set_tool(which, Some(path));
                    }
                }
                // Did the host just load a project with a different score?
                if state.adopt_memory() {
                    state.dirty = false;
                    state.load(ctx);
                    state.export_now(false);
                    setter.set_parameter(&params.active_score, state.ui.active as i32);
                }

                if state.param_init {
                    state.param_init = false;
                    setter.set_parameter(&params.active_score, state.ui.active as i32);
                    state.param_seen = state.ui.active as i32;
                }

                // Automation: the host (or an automation lane) picks the score.
                let want = params.active_score.value();
                if want != state.param_seen {
                    state.param_seen = want;
                    if want >= 0 && (want as usize) < state.ui.scores.len() {
                        state.select(want as usize, ctx);
                    }
                }

                let egui_state = state.egui_state.clone();
                ResizableWindow::new("s2v-window")
                    .min_size(Vec2::new(480.0, 320.0))
                    .show(ctx, egui_state.as_ref(), |ui| {
                        ui.horizontal(|ui| {
                            if ui
                                .add_enabled(
                                    !state.picking.load(Ordering::Relaxed),
                                    egui::Button::new("Score kiezen..."),
                                )
                                .clicked()
                            {
                                let slot = state.picker.clone();
                                let busy = state.picking.clone();
                                let start = Path::new(&state.ui.score)
                                    .parent()
                                    .map(|p| p.display().to_string())
                                    .unwrap_or_default();
                                busy.store(true, Ordering::SeqCst);
                                std::thread::spawn(move || {
                                    let result =
                                        picker::pick(&start, picker::SCORE, "Pick a score");
                                    if let Ok(mut s) = slot.lock() {
                                        *s = result;
                                    }
                                    busy.store(false, Ordering::SeqCst);
                                });
                            }
                            let busy = state.shared.exporting.load(Ordering::Relaxed)
                                || state.shared.rendering.load(Ordering::Relaxed);
                            if ui
                                .add_enabled(!busy, egui::Button::new("Export again"))
                                .clicked()
                            {
                                state.export_now(true);
                            }
                            ui.label(if state.ui.score.is_empty() {
                                "no score picked".to_string()
                            } else {
                                state.ui.score.clone()
                            });
                            // So you can see which build is really running.
                            ui.small(format!(
                                "v{} · onthouden per project",
                                env!("CARGO_PKG_VERSION")
                            ));
                            let mut dark = state.ui.dark;
                            if ui.checkbox(&mut dark, "dark").changed() {
                                state.ui.dark = dark;
                                state.ui.save();
                                state.load(ui.ctx());
                            }
                        });
                        ui.separator();

                        ui.horizontal_top(|ui| {
                            ui.vertical(|ui| {
                                ui.set_max_width(260.0);
                                egui::ScrollArea::vertical()
                                    .max_height(ui.available_height())
                                    .show(ui, |ui| {
                                        draw_scores(ui, state, setter, &params);
                                        draw_parts(ui, state);
                                        draw_tools(ui, state);
                                    });
                            });
                            ui.separator();
                            ui.allocate_ui(ui.available_size(), |ui| draw_page(ui, state));
                        });
                    });

                // Apply a choice from the list only after drawing: switching loads
                // textures and must not happen in the middle of the UI loop.
                if let Some(i) = state.pending_select.take() {
                    state.select(i, ctx);
                }

                if state.shared.playing.load(Ordering::Relaxed)
                    || state.shared.exporting.load(Ordering::Relaxed)
                    || state.shared.rendering.load(Ordering::Relaxed)
                    || state.picking.load(Ordering::Relaxed)
                {
                    ctx.request_repaint_after(Duration::from_millis(80));
                }
            },
        )
    }

    fn initialize(
        &mut self,
        _layout: &AudioIOLayout,
        config: &BufferConfig,
        _context: &mut impl InitContext<Self>,
    ) -> bool {
        self.shared
            .sample_rate
            .store(config.sample_rate as f64, Ordering::Relaxed);
        true
    }

    fn process(
        &mut self,
        buffer: &mut Buffer,
        _aux: &mut AuxiliaryBuffers,
        context: &mut impl ProcessContext<Self>,
    ) -> ProcessStatus {
        let t = context.transport();
        self.shared.playing.store(t.playing, Ordering::Relaxed);
        if let Some(p) = t.pos_seconds() {
            self.shared.pos.store(p, Ordering::Relaxed);
        }
        if let Some(tp) = t.tempo {
            self.shared.tempo.store(tp, Ordering::Relaxed);
        }

        // Start of the bar the playhead is on, so "here" in the window takes
        // exactly the bar line (also after a tempo change earlier in the piece).
        let bar_start_s = match (t.pos_seconds(), t.pos_beats(), t.bar_start_pos_beats(), t.tempo)
        {
            (Some(ps), Some(pb), Some(bs), Some(tp)) if tp > 0.0 => {
                Some(ps - (pb - bs) * 60.0 / tp)
            }
            (Some(ps), ..) => Some(ps),
            // No transport position: keep the previous value, otherwise
            // "here" sets the start point to 0 without the user wanting that.
            _ => None,
        };
        if let Some(b) = bar_start_s {
            self.shared.bar_start_s.store(b, Ordering::Relaxed);
        }

        // If automation picks another score, the previous one's sound must not
        // keep playing while the GUI still has to switch.
        let want = self.params.active_score.value().max(0) as u64;
        if self.shared.clip_score.load(Ordering::Relaxed) != want {
            if let Ok(mut c) = self.shared.clip.try_lock() {
                *c = None;
            }
        }

        // Plugin audio: rendered up front, so position is a simple index.
        if t.playing && self.shared.audio_on.load(Ordering::Relaxed) {
            let pos = self.shared.pos.load(Ordering::Relaxed)
                - self.shared.start_s.load(Ordering::Relaxed);
            let vol = self.shared.volume.load(Ordering::Relaxed) as f32;
            if pos >= 0.0 && vol > 0.0 {
                if let Ok(guard) = self.shared.clip.try_lock() {
                    if let Some(clip) = guard.as_ref() {
                        let start = (pos * clip.rate).round() as i64;
                        let n = buffer.samples();
                        for data in buffer.as_slice().iter_mut() {
                            for (j, sample) in data.iter_mut().enumerate().take(n) {
                                let idx = start + j as i64;
                                if idx >= 0 && (idx as usize) < clip.samples.len() {
                                    *sample += soft_clip(clip.samples[idx as usize] * vol);
                                }
                            }
                        }
                    }
                }
            }
        }

        ProcessStatus::Normal
    }
}

impl Vst3Plugin for Viewer {
    const VST3_CLASS_ID: [u8; 16] = *b"S2VViewerScore12";
    const VST3_SUBCATEGORIES: &'static [Vst3SubCategory] =
        &[Vst3SubCategory::Fx, Vst3SubCategory::Tools];
}

nih_export_vst3!(Viewer);
