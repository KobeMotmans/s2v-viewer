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

/// Bestandsdialoog op een eigen thread, zonder COM. De COM-dialoog van rfd liet
/// Waveform hard crashen (0xC0000409 fail-fast) op zijn GUI-thread.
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

    // Windows vergelijkt lStructSize met zijn eigen sizeof; klopt die niet, dan
    // doet de dialoog niets. Daarom bij het bouwen al controleren.
    const _: () = assert!(std::mem::size_of::<OpenFileNameW>() == 152);

    #[link(name = "comdlg32")]
    extern "system" {
        fn GetOpenFileNameW(ofn: *mut OpenFileNameW) -> i32;
    }

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    /// Blokkeert tot de gebruiker kiest; bedoeld voor een eigen thread.
    pub fn pick(start: &str) -> Option<PathBuf> {
        blocking_pick(start)
    }

    fn blocking_pick(start: &str) -> Option<PathBuf> {
        let filter: Vec<u16> = "MuseScore\0*.mscz;*.mscx\0Alle bestanden\0*.*\0\0"
            .encode_utf16()
            .collect();
        let mut file = vec![0u16; 1024];
        // Begin in de map van de laatst gekozen score.
        let dir: Vec<u16> = if start.is_empty() { Vec::new() } else { wide(start) };
        let title = wide("Kies een score");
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

    pub fn pick(_start: &str) -> Option<PathBuf> {
        None
    }
}

mod export;

/// Soundfont voor de eigen klank: S2V_SOUNDFONT, dan soundfont.sf3 in de
/// datamap, dan de vaste plek van deze pc, dan wat er bij MuseScore ligt.
fn soundfont() -> Option<PathBuf> {
    let mut candidates: Vec<PathBuf> = Vec::new();
    if let Ok(p) = std::env::var("S2V_SOUNDFONT") {
        candidates.push(PathBuf::from(p));
    }
    candidates.push(data_dir().join("soundfont.sf3"));
    candidates.push(PathBuf::from(
        r"C:\Users\kobem\Apps\MuseScore-3.7-Evolution\sound\MuseScore_General.sf3",
    ));
    for base in ["PROGRAMFILES", "LOCALAPPDATA"] {
        if let Ok(v) = std::env::var(base) {
            let v = PathBuf::from(v);
            for root in [
                v.join("MuseScore 4"),
                v.join("Programs").join("MuseScore 4"),
            ] {
                for name in ["MuseScore_General.sf3", "MS Basic.sf3"] {
                    candidates.push(root.join("share").join("sound").join(name));
                }
            }
        }
    }
    candidates.into_iter().find(|p| p.is_file())
}

/// f64 in een atomaire u64 (std heeft geen AtomicF64).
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
// Manifest dat de export schrijft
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
    /// Maatruimte van MuseScore in mm; bepaalt hoeveel ruimte de clef aan het
    /// begin van een systeem inneemt voordat de eerste noot begint.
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
// Instellingen die bij de gebruiker blijven (los van het project)
// ---------------------------------------------------------------------------

/// Wat de plugin in de pluginstatus van de host bewaart: per project/track welke
/// score en welke partijen erbij hoorden. nih-plug schrijft dit bij het opslaan
/// van het project mee en zet het bij het laden terug.
#[derive(Clone, Default, serde::Serialize, serde::Deserialize)]
struct Memory {
    score: String,
    hidden: Vec<String>,
    muted: Vec<String>,
}

#[derive(Clone, serde::Serialize, serde::Deserialize)]
struct UiSettings {
    score: String,
    hidden: Vec<String>,
    muted: Vec<String>,
    plugin_audio: bool,
    volume: f32,
    /// Noten licht op donker in plaats van zwart op wit.
    #[serde(default)]
    dark: bool,
}

impl Default for UiSettings {
    fn default() -> Self {
        Self {
            score: String::new(),
            hidden: Vec::new(),
            muted: Vec::new(),
            plugin_audio: false,
            volume: 0.7,
            dark: false,
        }
    }
}

fn data_dir() -> PathBuf {
    std::env::var("LOCALAPPDATA")
        .map(|p| PathBuf::from(p).join("ScoreToVideo"))
        .unwrap_or_else(|_| PathBuf::from("."))
}

impl UiSettings {
    fn path() -> PathBuf {
        data_dir().join("ui.json")
    }

    fn load() -> Self {
        std::fs::read_to_string(Self::path())
            .ok()
            .and_then(|t| serde_json::from_str(&t).ok())
            .unwrap_or_default()
    }

    fn save(&self) {
        if let Ok(txt) = serde_json::to_string_pretty(self) {
            let _ = std::fs::create_dir_all(data_dir());
            let _ = std::fs::write(Self::path(), txt);
        }
    }
}

// ---------------------------------------------------------------------------
// Gedeelde staat tussen audio-thread, achtergrondtaken en GUI
// ---------------------------------------------------------------------------

struct Clip {
    rate: f64,
    samples: Vec<f32>,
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

/// Render de MIDI offline naar mono samples, zodat de plugin bij elke
/// transportpositie sample-exact kan meespelen (ook na seek en loop).
fn render_midi_to_clip(path: &Path, rate: f64, duration: f64) -> Result<Clip, String> {
    use rustysynth_ext as rs;

    let sf_path = soundfont().ok_or_else(|| {
        "geen soundfont gevonden (zet S2V_SOUNDFONT of leg soundfont.sf3 in de datamap)".to_string()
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

    Ok(Clip { rate, samples: out })
}

fn start_clip_render(shared: Arc<Shared>, midi: PathBuf, rate: f64, duration: f64) {
    if shared.rendering.swap(true, Ordering::SeqCst) {
        return;
    }
    if let Ok(mut src) = shared.clip_src.lock() {
        *src = midi.display().to_string();
    }
    shared.set_status("Klank renderen...");
    std::thread::spawn(move || {
        match render_midi_to_clip(&midi, rate, duration) {
            Ok(clip) => {
                let secs = clip.samples.len() as f64 / clip.rate;
                if let Ok(mut guard) = shared.clip.lock() {
                    *guard = Some(clip);
                }
                shared.set_status(format!("Klank klaar ({secs:.0} s)"));
            }
            Err(e) => {
                if let Ok(mut src) = shared.clip_src.lock() {
                    src.clear();
                }
                shared.set_status(format!("Klank mislukt: {e}"));
            }
        }
        shared.rendering.store(false, Ordering::SeqCst);
    });
}

/// Exporteert de gekozen score met de huidige part-keuze, in de plugin zelf.
fn start_export(
    shared: Arc<Shared>,
    score: String,
    hidden: Vec<String>,
    muted: Vec<String>,
    force: bool,
) {
    let dir = data_dir();
    let log = export::Log::new(&dir);

    // Niets veranderd sinds de vorige export? Dan is opnieuw renderen zonde.
    if !force && export::up_to_date(&dir, &score, &hidden, &muted, export::DEFAULT_DPI) {
        log.line("export overgeslagen: uitvoer is al up-to-date");
        shared.set_status("Al bijgewerkt (niets veranderd)");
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
                    "export klaar met MuseScore {}: {} pagina's, {} maten, {:.1} s muziek in {:.1} s",
                    s.engine_major, s.pages, s.measures, s.duration, s.seconds
                ));
                shared.set_status(format!(
                    "Export klaar (MuseScore {}): {} pagina's, {:.0} s",
                    s.engine_major, s.pages, s.duration
                ));
            }
            Err(e) => {
                log.line(&format!("EXPORT MISLUKT: {}", e.replace('\n', " | ")));
                let first = e.lines().next().unwrap_or("onbekende fout").to_string();
                shared.set_status(format!("Export mislukt: {first}"));
            }
        }
        shared.exporting.store(false, Ordering::SeqCst);
    });
}

// ---------------------------------------------------------------------------
// Params
// ---------------------------------------------------------------------------

#[derive(Params)]
struct ViewerParams {
    #[persist = "editor-state"]
    editor_state: Arc<EguiState>,
    /// Per project/track onthouden welke score erbij hoort.
    #[persist = "viewer-memory"]
    memory: Arc<Mutex<Memory>>,
}

impl Default for ViewerParams {
    fn default() -> Self {
        Self {
            editor_state: EguiState::from_size(960, 700),
            memory: Arc::new(Mutex::new(Memory::default())),
        }
    }
}

// ---------------------------------------------------------------------------
// GUI-state
// ---------------------------------------------------------------------------

struct ViewerState {
    shared: Arc<Shared>,
    egui_state: Arc<EguiState>,
    dir: PathBuf,
    ui: UiSettings,
    /// Komt uit de pluginstatus van de host (per project/track).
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
        };
        // Wat de host bij dit project bewaarde, gaat voor de laatst gebruikte score.
        st.adopt_memory();
        st.remember();
        export::Log::new(&st.dir).line(&format!(
            "--- S2V Viewer {} gestart ---",
            env!("CARGO_PKG_VERSION")
        ));
        st
    }

    /// Schrijf score en partijschakelaars naar de pluginstatus, zodat de host ze
    /// bij dit project/deze track bewaart.
    fn remember(&self) {
        if let Ok(mut mem) = self.memory.lock() {
            if mem.score != self.ui.score
                || mem.hidden != self.ui.hidden
                || mem.muted != self.ui.muted
            {
                mem.score = self.ui.score.clone();
                mem.hidden = self.ui.hidden.clone();
                mem.muted = self.ui.muted.clone();
            }
        }
    }

    /// Heeft de host net een project geladen, dan wint die opgeslagen stand van
    /// ui.json. Geeft terug of er iets veranderde.
    fn adopt_memory(&mut self) -> bool {
        let Ok(mem) = self.memory.lock() else {
            return false;
        };
        if mem.score.trim().is_empty() || mem.score == self.ui.score {
            return false;
        }
        let (score, hidden, muted) = (mem.score.clone(), mem.hidden.clone(), mem.muted.clone());
        drop(mem);
        self.ui.score = score;
        self.ui.hidden = hidden;
        self.ui.muted = muted;
        self.ui.save();
        true
    }

    fn manifest_path(&self) -> PathBuf {
        self.dir.join("viewer.json")
    }

    fn load(&mut self, ctx: &egui::Context) {
        let path = self.manifest_path();
        let stamp = std::fs::metadata(&path).and_then(|m| m.modified()).ok();
        let txt = match std::fs::read_to_string(&path) {
            Ok(t) => t,
            Err(e) => {
                self.error = Some(format!(
                    "Geen viewer.json in {}\n{}\nKies een score en druk op Toepassen.",
                    self.dir.display(),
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
                self.error = Some(format!("viewer.json leest niet: {e}"));
                return;
            }
        };

        // Partij-id's gelden per score; id's van een vorige song opruimen.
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
            let fp = self.dir.join(&p.file);
            match image::open(&fp) {
                Ok(img) => {
                    let mut rgba = img.to_rgba8();
                    let (w, h) = (rgba.width(), rgba.height());
                    if w > 4 && h > 4 {
                        let corner = rgba.get_pixel(2, 2).0;
                        let lum = 0.299 * corner[0] as f32
                            + 0.587 * corner[1] as f32
                            + 0.114 * corner[2] as f32;
                        // MuseScore neemt bij het exporteren zijn weergavevoorkeuren
                        // over, dus een donker thema levert lichte noten op donker -
                        // soms met een transparante achtergrond. Daarom kijken we of
                        // de *noten* licht zijn: bij een ondoorzichtige pagina is dat
                        // het omgekeerde van de achtergrond, bij een transparante
                        // pagina bepalen de zichtbare pixels het.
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
                        // Dan op een echte achtergrond leggen: papier of donker.
                        // Zo blijft de notatie leesbaar, ook als de export zelf
                        // geen achtergrond meegaf.
                        let papier: [u32; 3] = if self.ui.dark {
                            [24, 24, 24]
                        } else {
                            [255, 255, 255]
                        };
                        for px in rgba.pixels_mut() {
                            let a = px.0[3] as u32;
                            for (c, p) in papier.iter().enumerate() {
                                px.0[c] = ((px.0[c] as u32 * a + *p * (255 - a)) / 255) as u8;
                            }
                            px.0[3] = 255;
                        }
                        if textures.is_empty() {
                            export::Log::new(&self.dir).line(&format!(
                                "pagina {}: {w}x{h}, hoek rgb({},{},{},a{}), noten {}, weergave {}",
                                p.file,
                                corner[0], corner[1], corner[2], corner[3],
                                if strokes_light { "licht" } else { "donker" },
                                if self.ui.dark { "donker" } else { "papier" }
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

        // De MIDI hoort bij deze export; oude klank mag niet blijven staan.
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

    /// Houd de audio-thread-instellingen gelijk aan de schakelaars.
    fn sync_audio(&mut self) {
        self.shared.audio_on.store(self.ui.plugin_audio, Ordering::Relaxed);
        self.shared.volume.store(self.ui.volume as f64, Ordering::Relaxed);

        if !self.ui.plugin_audio {
            return;
        }
        let (midi, dur) = match self.manifest.as_ref() {
            Some(m) => match m.midi.as_ref() {
                Some(f) => (self.dir.join(f), m.duration),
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

    fn export_now(&mut self, force: bool) {
        if self.ui.score.trim().is_empty() {
            self.shared.set_status("Kies eerst een score.");
            return;
        }
        start_export(
            self.shared.clone(),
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

/// Eén pagina zoals hij in de doorlopende strook staat: waar hij begint en welk
/// deel van het pagina-beeld zichtbaar is (de lege paginamarges vallen weg).
struct SheetPage {
    y_mm: f32,
    crop_top_mm: f32,
    crop_h_mm: f32,
}

fn build_sheet(man: &Manifest) -> (Vec<SheetPage>, f32) {
    // Ruimte die boven en onder de systemen van een pagina overblijft wegsnijden,
    // anders zit er bij elke paginawissel een gat van tientallen millimeters.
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
            // De eerste pagina houdt zijn bovenkant: daar staat de titel.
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
            ui.heading("Nog geen score geladen");
            ui.add_space(6.0);
            if let Some(err) = state.error.as_deref() {
                ui.label(err);
            }
        });
        return;
    }

    let pos = state.shared.pos.load(Ordering::Relaxed);
    let playing = state.shared.playing.load(Ordering::Relaxed);

    let manifest = state.manifest.as_ref().unwrap();
    let idx = manifest.measure_at(pos).unwrap_or(0);
    let m = manifest.measures[idx].clone();
    let t0 = m.time;
    let t1 = manifest
        .measures
        .get(idx + 1)
        .map(|n| n.time)
        .unwrap_or_else(|| manifest.duration.max(t0 + 0.001));
    let frac = if t1 > t0 {
        ((pos - t0) / (t1 - t0)).clamp(0.0, 1.0) as f32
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

    // Plaats van deze maat in de doorlopende strook, niet binnen één pagina.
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

    // Alle pagina's als één strook onder elkaar; alleen wat in beeld is tekenen.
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

    // De cursor loopt van de eerste noot van deze maat naar de eerste noot van
    // de volgende maat, of naar de maatlijn als die op een nieuwe regel begint.
    // De afstand van de maatlijn tot de eerste noot is uit de pagina-afbeelding
    // gemeten: bij een systeemstart staat daar de clef (T/A/B, tot ~4,6 mm),
    // binnen een systeem begint de eerste noot op ~2,8 mm.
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
        // Zelfde regel: doorlopen tot de eerste noot van de volgende maat.
        Some(nm) if nm.page == m.page && (nm.y - m.y).abs() <= 2.0 => {
            nm.x + eerste_noot(nm, idx + 1)
        }
        // Nieuwe regel of slotmaat: tot de maatlijn.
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

    let info = format!(
        "maat {}/{}   {:.2} s   {:.0} bpm   v{}",
        idx + 1,
        manifest.measures.len(),
        pos,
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

fn draw_parts(ui: &mut egui::Ui, state: &mut ViewerState) {
    let Some(manifest) = state.manifest.clone() else {
        return;
    };
    ui.heading("Partijen");
    ui.small("toon = in beeld, klank = in export/MIDI");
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
        ui.colored_label(egui::Color32::from_rgb(0xE0, 0xA0, 0x30), "Niet toegepast");
    }
    if ui
        .add_enabled(
            !state.shared.exporting.load(Ordering::Relaxed),
            egui::Button::new("Toepassen"),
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
    ui.heading("Eigen klank");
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
    const VENDOR: &'static str = "ScoreToVideo";
    const URL: &'static str = "https://example.com";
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
        create_egui_editor(
            editor_state.clone(),
            ViewerState::new(shared, editor_state.clone(), memory),
            |_ctx, _state| {},
            move |ctx, _setter, state| {
                state.reload_if_changed(ctx);
                state.sync_audio();

                // Eens per seconde tijdens afspelen: waar staat de transporttijd,
                // welke maat hoort daarbij en hoe lang duurde het frame? Zo is
                // achteraf te zien of de cursor zelf traag is of de weergave.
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
                        let idx = m.measure_at(pos).unwrap_or(0);
                        let t0 = m.measures[idx].time;
                        let t1 = m
                            .measures
                            .get(idx + 1)
                            .map(|n| n.time)
                            .unwrap_or(m.duration);
                        export::Log::new(&state.dir).line(&format!(
                            "sync: pos={pos:.3} maat={} t0={t0:.3} t1={t1:.3} frame={frame_ms:.1} ms",
                            idx + 1
                        ));
                    }
                }

                // De dialoog draait op een eigen thread; hier alleen ophalen.
                let picked = if state.picking.load(Ordering::Relaxed) {
                    None
                } else {
                    state.picker.lock().ok().and_then(|mut slot| slot.take())
                };
                if let Some(p) = picked {
                    state.ui.score = p.display().to_string();
                    state.ui.save();
                    state.remember();
                    state.dirty = false;
                    state.export_now(false);
                }
                // Heeft de host net een project met een andere score geladen?
                if state.adopt_memory() {
                    state.dirty = false;
                    state.export_now(false);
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
                                    let result = picker::pick(&start);
                                    if let Ok(mut s) = slot.lock() {
                                        *s = result;
                                    }
                                    busy.store(false, Ordering::SeqCst);
                                });
                            }
                            let busy = state.shared.exporting.load(Ordering::Relaxed)
                                || state.shared.rendering.load(Ordering::Relaxed);
                            if ui
                                .add_enabled(!busy, egui::Button::new("Opnieuw exporteren"))
                                .clicked()
                            {
                                state.export_now(true);
                            }
                            ui.label(if state.ui.score.is_empty() {
                                "geen score gekozen".to_string()
                            } else {
                                state.ui.score.clone()
                            });
                            // Zodat je kunt zien welke build er echt draait.
                            ui.small(format!(
                                "v{} · onthouden per project",
                                env!("CARGO_PKG_VERSION")
                            ));
                            let mut dark = state.ui.dark;
                            if ui.checkbox(&mut dark, "donker").changed() {
                                state.ui.dark = dark;
                                state.ui.save();
                                state.load(ui.ctx());
                            }
                        });
                        ui.separator();

                        ui.horizontal_top(|ui| {
                            ui.vertical(|ui| {
                                ui.set_max_width(220.0);
                                egui::ScrollArea::vertical()
                                    .max_height(ui.available_height())
                                    .show(ui, |ui| draw_parts(ui, state));
                            });
                            ui.separator();
                            ui.allocate_ui(ui.available_size(), |ui| draw_page(ui, state));
                        });
                    });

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

        // Eigen klank: vooraf gerenderd, dus positie is een simpele index.
        if t.playing && self.shared.audio_on.load(Ordering::Relaxed) {
            let pos = self.shared.pos.load(Ordering::Relaxed);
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
                                    *sample += clip.samples[idx as usize] * vol;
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
