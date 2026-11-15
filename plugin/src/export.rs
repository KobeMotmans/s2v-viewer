//! Exporteert een MuseScore-score naar viewer.json + pagina-PNG's (+ MIDI).
//!
//! De plugin heeft geen Python nodig: alleen MuseScore wordt nog gestart om
//! notenbeeld, mpos en MIDI te maken. Al het andere (mscz uitpakken en inpakken,
//! partijen, tijden, MIDI-kanalen, opruimen) gebeurt hier in Rust.

use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// mpos-eenheden per mm (12 * 1000 dpi / 25.4).
pub const UNITS_PER_MM: f64 = 12.0 * 1000.0 / 25.4;
pub const DEFAULT_DPI: u32 = 200;

const TEMP_PREFIXES: [&str; 2] = ["s2v_view_", "s2v_parts_"];
const MAX_STDERR: usize = 4000;

// ---------------------------------------------------------------------------
// Logboek
// ---------------------------------------------------------------------------

/// Eén regel per gebeurtenis, in %LOCALAPPDATA%\ScoreToVideo\log.txt.
/// Draait om bij 512 kB naar log.1.txt, zodat hij niet eindeloos groeit.
pub struct Log {
    path: PathBuf,
}

impl Log {
    pub fn new(dir: &Path) -> Log {
        let _ = fs::create_dir_all(dir);
        let path = dir.join("log.txt");
        if let Ok(m) = fs::metadata(&path) {
            if m.len() > 512 * 1024 {
                let _ = fs::remove_file(dir.join("log.1.txt"));
                let _ = fs::rename(&path, dir.join("log.1.txt"));
            }
        }
        Log { path }
    }

    pub fn line(&self, msg: &str) {
        let text = format!("{} {}\r\n", stamp(), msg);
        if let Ok(mut f) = fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.path)
        {
            let _ = f.write_all(text.as_bytes());
        }
    }

    #[allow(dead_code)] // de losse tool gebruikt dit, de plugin niet
    pub fn path(&self) -> &Path {
        &self.path
    }
}

fn stamp() -> String {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400);
    let (y, m, d) = civil_from_days(days);
    format!(
        "{:04}-{:02}-{:02} {:02}:{:02}:{:02}",
        y,
        m,
        d,
        rem / 3600,
        (rem % 3600) / 60,
        rem % 60
    )
}

fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as i64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if m <= 2 { y + 1 } else { y }, m, d)
}

// ---------------------------------------------------------------------------
// MuseScore vinden
// ---------------------------------------------------------------------------

/// Een gevonden MuseScore: waar hij staat en welke hoofdversie het is.
#[derive(Clone, Debug)]
pub struct Engine {
    pub exe: PathBuf,
    pub major: u32,
}

fn major_of(path: &Path) -> u32 {
    let text = path.to_string_lossy().to_lowercase();
    if text.contains("musescore4") || text.contains("musescore 4") || text.contains("musescore-4") {
        return 4;
    }
    if text.contains("musescore3") || text.contains("musescore 3") || text.contains("musescore-3") {
        return 3;
    }
    0
}

/// Alle MuseScore-programma's die we kunnen vinden, 4 vooraan.
/// S2V_MUSESCORE doet mee als dwingende keuze: staat die gezet, dan gebruiken we
/// alleen dat programma (handig als er twee versies naast elkaar staan).
pub fn engines() -> Vec<Engine> {
    let mut candidates: Vec<PathBuf> = Vec::new();
    let mut forced: Option<PathBuf> = None;
    if let Ok(p) = std::env::var("S2V_MUSESCORE") {
        let p = PathBuf::from(p);
        if p.is_file() {
            forced = Some(p.clone());
        }
        candidates.push(p);
    }
    for base in ["PROGRAMFILES", "PROGRAMFILES(X86)", "LOCALAPPDATA"] {
        if let Ok(v) = std::env::var(base) {
            let v = PathBuf::from(v);
            for (dir, exe) in [
                ("MuseScore 4", "MuseScore4.exe"),
                ("MuseScore 3", "MuseScore3.exe"),
                ("MuseScore4", "MuseScore4.exe"),
                ("MuseScore3", "MuseScore3.exe"),
            ] {
                candidates.push(v.join(dir).join("bin").join(exe));
                candidates.push(v.join("Programs").join(dir).join("bin").join(exe));
            }
            candidates.push(v.join("MuseScore").join("bin").join("MuseScore4.exe"));
        }
    }
    // Draagbare installaties (zoals op deze pc), als laatste redmiddel.
    candidates.push(PathBuf::from(
        r"C:\Users\kobem\Apps\MuseScore-4.7-Render\MuseScore 4\bin\MuseScore4.exe",
    ));
    candidates.push(PathBuf::from(
        r"C:\Users\kobem\Apps\MuseScore-3.7-Evolution\bin\MuseScore3Evo.exe",
    ));
    if let Ok(path) = std::env::var("PATH") {
        for dir in std::env::split_paths(&path) {
            for exe in ["MuseScore4.exe", "MuseScore3.exe", "MuseScore3Evo.exe"] {
                candidates.push(dir.join(exe));
            }
        }
    }

    let mut found: Vec<Engine> = Vec::new();
    for c in candidates {
        if !c.is_file() {
            continue;
        }
        if forced.is_some() && forced.as_ref() != Some(&c) {
            continue;
        }
        if found.iter().any(|e| e.exe == c) {
            continue;
        }
        found.push(Engine {
            major: major_of(&c),
            exe: c,
        });
    }
    found.sort_by_key(|e| match e.major {
        4 => 0,
        3 => 1,
        _ => 2,
    });
    found
}

pub fn musescore() -> Option<PathBuf> {
    engines().into_iter().next().map(|e| e.exe)
}

/// Kies de MuseScore waarmee geëxporteerd wordt, of leg uit waarom het niet kan.
///
/// Een 3.x-bestand gaat bij voorkeur naar MuseScore 3: dat leest het zelf, dus
/// geen omzetting, en verbergen werkt daar door de partij uit de werkversie te
/// halen. Alleen als versie 3 ontbreekt, zet MuseScore 4 het bestand om. Een
/// 4.x-bestand kan alleen MuseScore 4 aan.
pub fn pick_engine(file_version: f64) -> Result<Engine, String> {
    let all = engines();
    let ms4 = all.iter().find(|e| e.major == 4).cloned();
    let ms3 = all.iter().find(|e| e.major == 3).cloned();

    if file_version < 4.0 {
        if let Some(e) = ms3 {
            return Ok(e);
        }
    }
    if let Some(e) = ms4 {
        return Ok(e);
    }
    let formaat = format!("Het bestand is een MuseScore {file_version:.2}-bestand.");
    match ms3 {
        Some(e) => Err(format!(
            "MuseScore 4 nodig, maar er is alleen MuseScore 3 gevonden:\n  {}\n\n{formaat}\n\n\
             MuseScore 3 kan geen MuseScore 4-bestanden openen.\n\n\
             Installeer MuseScore 4 (mag naast versie 3 staan), of sla het bestand in \
             MuseScore op als MuseScore 3-bestand.",
            e.exe.display()
        )),
        None => Err(format!(
            "Er is geen MuseScore gevonden; die is nodig om de partituur te renderen.\n\n\
             {formaat}\n\nInstalleer MuseScore 3 of 4, of zet S2V_MUSESCORE op het volledige \
             pad van MuseScore3.exe of MuseScore4.exe."
        )),
    }
}

// ---------------------------------------------------------------------------
// Externe processen
// ---------------------------------------------------------------------------

#[allow(dead_code)] // ms staat alleen in het log
pub struct CmdResult {
    pub code: i32,
    pub stderr: String,
    pub stdout: String,
    pub ms: u128,
}

static CMD_NR: AtomicU32 = AtomicU32::new(0);

/// Start een proces zonder consolevenster, met uitvoer naar bestanden in de
/// werkmap (zo kan een volle pijp het proces nooit laten hangen).
fn run(
    log: &Log,
    exe: &Path,
    args: &[String],
    work: &Path,
    timeout: Duration,
) -> Result<CmdResult, String> {
    let nr = CMD_NR.fetch_add(1, Ordering::SeqCst);
    let out_path = work.join(format!("cmd-{nr}.out"));
    let err_path = work.join(format!("cmd-{nr}.err"));
    let out = File::create(&out_path).map_err(|e| format!("{}: {e}", out_path.display()))?;
    let err = File::create(&err_path).map_err(|e| format!("{}: {e}", err_path.display()))?;

    let mut cmd = Command::new(exe);
    cmd.args(args)
        .stdout(Stdio::from(out))
        .stderr(Stdio::from(err))
        .stdin(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }

    let show = format!("{} {}", exe.display(), args.join(" "));
    log.line(&format!("CMD  {show}"));
    let start = Instant::now();
    let mut child: Child = cmd.spawn().map_err(|e| {
        log.line(&format!("FOUT kan {show} niet starten: {e}"));
        format!("Kan MuseScore niet starten:\n  {}\n{e}", exe.display())
    })?;

    let mut killed = false;
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) => {
                if start.elapsed() > timeout {
                    let _ = child.kill();
                    let _ = child.wait();
                    killed = true;
                    break;
                }
                std::thread::sleep(Duration::from_millis(40));
            }
            Err(e) => return Err(format!("Wachten op MuseScore mislukt: {e}")),
        }
    }
    let code = child
        .try_wait()
        .ok()
        .flatten()
        .and_then(|s| s.code())
        .unwrap_or(-1);
    let ms = start.elapsed().as_millis();

    let tail = |p: &Path| -> String {
        let mut s = String::new();
        if let Ok(mut f) = File::open(p) {
            let _ = f.read_to_string(&mut s);
        }
        let s = s.trim().to_string();
        if s.chars().count() > MAX_STDERR {
            s.chars().skip(s.chars().count() - MAX_STDERR).collect()
        } else {
            s
        }
    };
    let stderr = tail(&err_path);
    let stdout = tail(&out_path);
    let _ = fs::remove_file(&out_path);
    let _ = fs::remove_file(&err_path);

    if killed {
        log.line(&format!("FOUT time-out na {ms} ms: {show}"));
        return Err(format!(
            "MuseScore deed er te lang over (meer dan {} s).\n{show}",
            timeout.as_secs()
        ));
    }
    log.line(&format!("     rc={code} in {ms} ms"));
    if !stderr.is_empty() {
        log.line(&format!("     stderr: {}", one_line(&stderr)));
    }
    if !stdout.is_empty() {
        log.line(&format!("     stdout: {}", one_line(&stdout)));
    }
    Ok(CmdResult {
        code,
        stderr,
        stdout,
        ms,
    })
}

/// Melding van MuseScore: stderr, anders stdout. MuseScore 3 meldt een
/// onleesbaar bestand namelijk op stdout, waardoor je anders een lege melding zag.
fn first_text(res: &CmdResult) -> String {
    let text = if !res.stderr.trim().is_empty() {
        &res.stderr
    } else {
        &res.stdout
    };
    let text = one_line(text);
    if text.is_empty() {
        "(MuseScore gaf geen melding)".to_string()
    } else {
        text
    }
}

fn one_line(s: &str) -> String {
    s.lines()
        .map(|l| l.trim())
        .filter(|l| !l.is_empty())
        .collect::<Vec<_>>()
        .join(" | ")
}

// ---------------------------------------------------------------------------
// ZIP (mscz) lezen en schrijven
// ---------------------------------------------------------------------------

fn rd_u16(b: &[u8], at: usize) -> Option<u16> {
    b.get(at..at + 2)
        .map(|s| u16::from_le_bytes([s[0], s[1]]))
}

fn rd_u32(b: &[u8], at: usize) -> Option<u32> {
    b.get(at..at + 4)
        .map(|s| u32::from_le_bytes([s[0], s[1], s[2], s[3]]))
}

// MIDI is big-endian (anders dan de zip-headers hierboven).
fn be_u16(b: &[u8], at: usize) -> Option<u16> {
    b.get(at..at + 2)
        .map(|s| u16::from_be_bytes([s[0], s[1]]))
}

fn be_u32(b: &[u8], at: usize) -> Option<u32> {
    b.get(at..at + 4)
        .map(|s| u32::from_be_bytes([s[0], s[1], s[2], s[3]]))
}

fn find_eocd(b: &[u8]) -> Option<usize> {
    if b.len() < 22 {
        return None;
    }
    let start = b.len().saturating_sub(66_000);
    let mut i = b.len() - 22;
    loop {
        if b[i] == 0x50 && b[i + 1] == 0x4b && b[i + 2] == 0x05 && b[i + 3] == 0x06 {
            return Some(i);
        }
        if i == start {
            return None;
        }
        i -= 1;
    }
}

fn inflate(data: &[u8]) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    let mut d = flate2::read::DeflateDecoder::new(data);
    d.read_to_end(&mut out)
        .map_err(|e| format!("uitpakken mislukt: {e}"))?;
    Ok(out)
}

fn deflate(data: &[u8]) -> Result<Vec<u8>, String> {
    let mut enc = flate2::write::DeflateEncoder::new(
        Vec::new(),
        flate2::Compression::new(6),
    );
    enc.write_all(data)
        .map_err(|e| format!("inpakken mislukt: {e}"))?;
    enc.finish().map_err(|e| format!("inpakken mislukt: {e}"))
}

/// Alle bestanden uit een zip, in de volgorde van de centrale map.
fn zip_read(path: &Path) -> Result<Vec<(String, Vec<u8>)>, String> {
    let bytes = fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let eocd = find_eocd(&bytes).ok_or("geen zip-einde gevonden (is dit een .mscz?)")?;
    let count = rd_u16(&bytes, eocd + 10).unwrap_or(0) as usize;
    let cd_off = rd_u32(&bytes, eocd + 16).unwrap_or(0) as usize;

    let mut pos = cd_off;
    let mut out = Vec::with_capacity(count);
    for _ in 0..count {
        if rd_u32(&bytes, pos) != Some(0x0201_4b50) {
            return Err("zip-map is beschadigd".into());
        }
        let method = rd_u16(&bytes, pos + 10).unwrap_or(0);
        let csize = rd_u32(&bytes, pos + 20).unwrap_or(0) as usize;
        let name_len = rd_u16(&bytes, pos + 28).unwrap_or(0) as usize;
        let extra_len = rd_u16(&bytes, pos + 30).unwrap_or(0) as usize;
        let comment_len = rd_u16(&bytes, pos + 32).unwrap_or(0) as usize;
        let local = rd_u32(&bytes, pos + 42).unwrap_or(0) as usize;
        let name = String::from_utf8_lossy(&bytes[pos + 46..pos + 46 + name_len]).to_string();
        pos += 46 + name_len + extra_len + comment_len;

        if rd_u32(&bytes, local) != Some(0x0403_4b50) {
            return Err(format!("kop van {name} is beschadigd"));
        }
        let l_name = rd_u16(&bytes, local + 26).unwrap_or(0) as usize;
        let l_extra = rd_u16(&bytes, local + 28).unwrap_or(0) as usize;
        let start = local + 30 + l_name + l_extra;
        let raw = bytes
            .get(start..start + csize)
            .ok_or_else(|| format!("{name} valt buiten het bestand"))?;
        let data = match method {
            0 => raw.to_vec(),
            8 => inflate(raw)?,
            m => return Err(format!("{name}: compressiemethode {m} wordt niet ondersteund")),
        };
        out.push((name, data));
    }
    Ok(out)
}

/// Zip schrijven met deflate; genoeg voor MuseScore.
fn zip_write(path: &Path, files: &[(String, Vec<u8>)]) -> Result<(), String> {
    let mut body: Vec<u8> = Vec::new();
    let mut central: Vec<u8> = Vec::new();

    for (name, data) in files {
        let comp = deflate(data)?;
        let crc = crc32fast::hash(data);
        let offset = body.len() as u32;
        let name_bytes = name.as_bytes();

        body.extend_from_slice(&0x0403_4b50u32.to_le_bytes());
        body.extend_from_slice(&20u16.to_le_bytes()); // versie nodig
        body.extend_from_slice(&0u16.to_le_bytes()); // flags
        body.extend_from_slice(&8u16.to_le_bytes()); // deflate
        body.extend_from_slice(&0u16.to_le_bytes()); // tijd
        body.extend_from_slice(&0x21u16.to_le_bytes()); // datum 1980-01-01
        body.extend_from_slice(&crc.to_le_bytes());
        body.extend_from_slice(&(comp.len() as u32).to_le_bytes());
        body.extend_from_slice(&(data.len() as u32).to_le_bytes());
        body.extend_from_slice(&(name_bytes.len() as u16).to_le_bytes());
        body.extend_from_slice(&0u16.to_le_bytes()); // extra
        body.extend_from_slice(name_bytes);
        body.extend_from_slice(&comp);

        central.extend_from_slice(&0x0201_4b50u32.to_le_bytes());
        central.extend_from_slice(&20u16.to_le_bytes()); // versie gemaakt
        central.extend_from_slice(&20u16.to_le_bytes()); // versie nodig
        central.extend_from_slice(&0u16.to_le_bytes()); // flags
        central.extend_from_slice(&8u16.to_le_bytes()); // deflate
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&0x21u16.to_le_bytes());
        central.extend_from_slice(&crc.to_le_bytes());
        central.extend_from_slice(&(comp.len() as u32).to_le_bytes());
        central.extend_from_slice(&(data.len() as u32).to_le_bytes());
        central.extend_from_slice(&(name_bytes.len() as u16).to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes()); // extra
        central.extend_from_slice(&0u16.to_le_bytes()); // commentaar
        central.extend_from_slice(&0u16.to_le_bytes()); // schijf
        central.extend_from_slice(&0u16.to_le_bytes()); // interne attr
        central.extend_from_slice(&0u32.to_le_bytes()); // externe attr
        central.extend_from_slice(&offset.to_le_bytes());
        central.extend_from_slice(name_bytes);
    }

    let cd_off = body.len() as u32;
    let n = files.len() as u16;
    body.extend_from_slice(&central);
    body.extend_from_slice(&0x0605_4b50u32.to_le_bytes());
    body.extend_from_slice(&0u16.to_le_bytes()); // deze schijf
    body.extend_from_slice(&0u16.to_le_bytes()); // schijf met cd
    body.extend_from_slice(&n.to_le_bytes());
    body.extend_from_slice(&n.to_le_bytes());
    body.extend_from_slice(&(central.len() as u32).to_le_bytes());
    body.extend_from_slice(&cd_off.to_le_bytes());
    body.extend_from_slice(&0u16.to_le_bytes()); // commentaar

    fs::write(path, body).map_err(|e| format!("{}: {e}", path.display()))
}

/// (bestanden, naam van de hoofdpartituur)
fn read_score(path: &Path) -> Result<(Vec<(String, Vec<u8>)>, String), String> {
    let is_mscx = path
        .extension()
        .map(|e| e.to_string_lossy().eq_ignore_ascii_case("mscx"))
        .unwrap_or(false);
    if is_mscx {
        let data = fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
        let name = path
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_else(|| "score.mscx".into());
        return Ok((vec![(name.clone(), data)], name));
    }
    let files = zip_read(path)?;
    let main = files
        .iter()
        .find(|(n, _)| {
            n.to_ascii_lowercase().ends_with(".mscx") && !n.replace('\\', "/").contains('/')
        })
        .map(|(n, _)| n.clone())
        .ok_or("Geen .mscx in het bestand gevonden.")?;
    Ok((files, main))
}

fn get(files: &[(String, Vec<u8>)], name: &str) -> Option<String> {
    files
        .iter()
        .find(|(n, _)| n == name)
        .map(|(_, d)| String::from_utf8_lossy(d).to_string())
}

// ---------------------------------------------------------------------------
// Partituur uitlezen
// ---------------------------------------------------------------------------

#[derive(Clone, Debug)]
pub struct Part {
    pub id: String,
    pub name: String,
    pub instruments: Vec<String>,
    /// De <Staff id="n">-nummers van deze partij (tabulatuur geeft er soms twee).
    pub staves: Vec<String>,
}

pub struct Info {
    pub parts: Vec<Part>,
    pub mscx: String,
    #[allow(dead_code)]
    pub style: String,
    pub page_w_mm: f64,
    pub page_h_mm: f64,
}

fn part_blocks(mscx: &str) -> Vec<(Option<String>, String)> {
    let re = regex::Regex::new(r#"(?s)<Part(?:\s+id="(\d+)")?>(.*?)</Part>"#).unwrap();
    re.captures_iter(mscx)
        .map(|c| {
            (
                c.get(1).map(|m| m.as_str().to_string()),
                c.get(2).unwrap().as_str().to_string(),
            )
        })
        .collect()
}

fn inner(block: &str, tag: &str) -> Option<String> {
    let re = regex::Regex::new(&format!(r"(?s)<{tag}>(.*?)</{tag}>")).unwrap();
    re.captures(block)
        .map(|c| c.get(1).unwrap().as_str().to_string())
}

fn staff_ids(block: &str) -> Vec<String> {
    let re = regex::Regex::new(r#"<Staff id="(\d+)""#).unwrap();
    re.captures_iter(block)
        .map(|c| c.get(1).unwrap().as_str().to_string())
        .collect()
}

fn get_parts(mscx: &str) -> Vec<Part> {
    let instr_re = regex::Regex::new(r#"<Instrument id="([^"]*)""#).unwrap();
    let mut out: Vec<Part> = Vec::new();
    for (seq, (pid, block)) in part_blocks(mscx).into_iter().enumerate() {
        let id = pid.unwrap_or_else(|| (seq + 1).to_string());
        // Een 3.x-bestand bevat elke partij twee keer (partituur en uittreksel):
        // 10 <Part>-blokken voor 5 partijen, zonder id-attribuut. Herkennen aan de
        // stafnummers, want twee gitaren hebben dezelfde naam en hetzelfde
        // instrument. Zonder deze stap staan partijen dubbel in het venster en
        // klopt de koppeling met de MIDI niet.
        let staves = staff_ids(&block);
        if out
            .iter()
            .any(|p| p.id == id || (!staves.is_empty() && p.staves == staves))
        {
            continue;
        }
        let name = inner(&block, "trackName").unwrap_or_else(|| format!("Partij {id}"));
        let mut instruments: Vec<String> = instr_re
            .captures_iter(&block)
            .map(|c| c.get(1).unwrap().as_str().to_string())
            .collect();
        if instruments.is_empty() {
            instruments.push(String::new());
        }
        out.push(Part {
            id,
            name,
            instruments,
            staves,
        });
    }
    out
}

fn style_val(style: &str, key: &str, default: f64) -> f64 {
    let re = regex::Regex::new(&format!(r"<{key}>([^<]*)</{key}>")).unwrap();
    re.captures(style)
        .and_then(|c| c.get(1).unwrap().as_str().trim().parse::<f64>().ok())
        .unwrap_or(default)
}

/// Een MuseScore-bestand bevat naast de hoofdscoя ook de losse partijen
/// ("Parts" in MuseScore): dat zijn extra `<Score>`-blokken achteraan, elk met
/// hun eigen `<Part>` en `<Staff id="1">`. Die horen niet in de werkversie - we
/// renderen de volledige partituur - maar ze mogen ook niet half blijven staan:
/// een `<Staff>` die uit zo'n partituur verdween liet MuseScore 3 segfaulten
/// (0xC0000005). Daarom blijft alleen het eerste `<Score>` over.
fn strip_part_scores(txt: &str) -> String {
    let Some(first) = txt.find("<Score>") else {
        return txt.to_string();
    };
    let Some(rel) = txt[first + 7..].find("<Score>") else {
        return txt.to_string();
    };
    let second = first + 7 + rel;
    let Some(last_close) = txt.rfind("</Score>") else {
        return txt.to_string();
    };
    if last_close <= second {
        return txt.to_string();
    }
    let mut out = String::with_capacity(second + (txt.len() - last_close));
    out.push_str(&txt[..second]);
    out.push_str(&txt[last_close..]);
    out
}

fn read_info(base: &Path) -> Result<Info, String> {
    let (files, name) = read_score(base)?;
    let mscx = strip_part_scores(&get(&files, &name).ok_or("hoofdpartituur niet leesbaar")?);
    let parts = get_parts(&mscx);
    let style = files
        .iter()
        .find(|(n, _)| n.to_ascii_lowercase().ends_with(".mss"))
        .map(|(_, d)| String::from_utf8_lossy(d).to_string())
        .unwrap_or_else(|| mscx.clone());
    Ok(Info {
        parts,
        mscx,
        page_w_mm: style_val(&style, "pageWidth", 8.27) * 25.4,
        page_h_mm: style_val(&style, "pageHeight", 11.69) * 25.4,
        style,
    })
}

fn score_version(mscx: &str) -> f64 {
    let re = regex::Regex::new(r#"<museScore version="([^"]+)"#).unwrap();
    match re.captures(mscx) {
        Some(c) => c.get(1).unwrap().as_str().parse::<f64>().unwrap_or(0.0),
        None => 0.0,
    }
}

// ---------------------------------------------------------------------------
// Werkversie: staves verbergen, partijen stil zetten
// ---------------------------------------------------------------------------

fn build_work(
    base: &Path,
    out: &Path,
    info: &Info,
    hide: &[String],
    mute: &[String],
    remove_hidden: bool,
    log: &Log,
) -> Result<(), String> {
    let (mut files, name) = read_score(base)?;
    let ruw = get(&files, &name).ok_or("hoofdpartituur niet leesbaar")?;
    let mut txt = strip_part_scores(&ruw);
    if txt.len() != ruw.len() {
        log.line(&format!(
            "     {} tekens aan losse partijen (extra <Score>) weggelaten",
            ruw.len() - txt.len()
        ));
    }
    let hide_set: BTreeSet<&str> = hide.iter().map(|s| s.as_str()).collect();
    let mute_set: BTreeSet<&str> = mute.iter().map(|s| s.as_str()).collect();

    if !hide_set.is_empty() && remove_hidden {
        // MuseScore 3 negeert <isStaffVisible>0, dus de partij moet echt uit de
        // werkversie. Een <Part> zonder zijn <Staff> laat MuseScore 3 echter
        // segfaulten (0xC0000005), en dat gebeurt ook zodra de stafnummers niet
        // meer aansluitend zijn: de laatste partij weglaten gaat goed, de eerste
        // niet. Daarom: blokken weghalen en de overgebleven staven opnieuw
        // nummeren vanaf 1.
        let mut weg_staffs: BTreeSet<String> = BTreeSet::new();
        for p in &info.parts {
            if hide_set.contains(p.id.as_str()) {
                weg_staffs.extend(p.staves.iter().cloned());
            }
        }
        // 1. De <Part>-blokken weg (3.x heeft geen id; daar telt de volgorde).
        let re = regex::Regex::new(r#"(?s)<Part(?:\s+id="(\d+)")?>(.*?)</Part>"#).unwrap();
        let mut result = String::with_capacity(txt.len());
        let mut last = 0usize;
        for (seq, c) in re.captures_iter(&txt).enumerate() {
            let whole = c.get(0).unwrap();
            let pid = c
                .get(1)
                .map(|m| m.as_str().to_string())
                .unwrap_or_else(|| (seq + 1).to_string());
            if !hide_set.contains(pid.as_str()) {
                continue;
            }
            result.push_str(&txt[last..whole.start()]);
            last = whole.end();
        }
        result.push_str(&txt[last..]);
        txt = result;
        // 2. De bijbehorende <Staff>-blokken weg.
        for sid in &weg_staffs {
            let re_staff =
                regex::Regex::new(&format!("(?s)<Staff id=\"{sid}\">.*?</Staff>")).unwrap();
            txt = re_staff.replace_all(&txt, "").to_string();
        }
        // 3. Wat overblijft aansluitend nummeren: 1, 2, 3, ...
        let re_ids = regex::Regex::new(r#"<Staff id="(\d+)">"#).unwrap();
        let mut map: BTreeMap<u32, u32> = BTreeMap::new();
        let mut next = 1u32;
        for c in re_ids.captures_iter(&txt) {
            let old: u32 = c.get(1).unwrap().as_str().parse().unwrap_or(0);
            map.entry(old).or_insert_with(|| {
                let v = next;
                next += 1;
                v
            });
        }
        if map.iter().any(|(old, new)| old != new) {
            txt = re_ids
                .replace_all(&txt, |c: &regex::Captures<'_>| {
                    let old: u32 = c.get(1).unwrap().as_str().parse().unwrap_or(0);
                    format!(
                        "<Staff id=\"{}\">",
                        map.get(&old).copied().unwrap_or(old)
                    )
                })
                .to_string();
            let re_link = regex::Regex::new(r"<linkedTo>(\d+)</linkedTo>").unwrap();
            txt = re_link
                .replace_all(&txt, |c: &regex::Captures<'_>| {
                    let old: u32 = c.get(1).unwrap().as_str().parse().unwrap_or(0);
                    format!(
                        "<linkedTo>{}</linkedTo>",
                        map.get(&old).copied().unwrap_or(old)
                    )
                })
                .to_string();
        }
        log.line(&format!(
            "     {} partij(en) uit de werkversie verwijderd, staven hernummerd (MuseScore 3)",
            hide_set.len()
        ));
    } else if !hide_set.is_empty() {
        let re = regex::Regex::new(r#"(?s)<Part(?:\s+id="(\d+)")?>(.*?)</Part>"#).unwrap();
        let mut result = String::with_capacity(txt.len());
        let mut last = 0usize;
        for (seq, c) in re.captures_iter(&txt).enumerate() {
            let whole = c.get(0).unwrap();
            let pid = c
                .get(1)
                .map(|m| m.as_str().to_string())
                .unwrap_or_else(|| (seq + 1).to_string());
            if !hide_set.contains(pid.as_str()) {
                continue;
            }
            let block = c.get(2).unwrap().as_str();
            let staff_re = regex::Regex::new(r"<Staff(\s[^>]*)?>").unwrap();
            let new_block = staff_re
                .replace_all(block, |caps: &regex::Captures| {
                    format!("{}\n        <isStaffVisible>0</isStaffVisible>", &caps[0])
                })
                .to_string();
            if new_block != block {
                result.push_str(&txt[last..whole.start()]);
                // het hele blok opnieuw, met de staff-tag aangepast
                let head = &txt[whole.start()..c.get(2).unwrap().start()];
                result.push_str(head);
                result.push_str(&new_block);
                result.push_str("</Part>");
                last = whole.end();
            }
        }
        result.push_str(&txt[last..]);
        txt = result;
    }

    if let Some(pos) = files.iter().position(|(n, _)| n == &name) {
        files[pos].1 = txt.clone().into_bytes();
    }

    // Mute gaat via audiosettings.json; MuseScore 4 negeert <mute> in de XML.
    let mut audio: serde_json::Value = files
        .iter()
        .find(|(n, _)| n == "audiosettings.json")
        .and_then(|(_, d)| serde_json::from_slice(d).ok())
        .unwrap_or_else(|| serde_json::json!({}));
    if !audio.is_object() {
        audio = serde_json::json!({});
    }
    let obj = audio.as_object_mut().unwrap();
    obj.entry("activeSoundProfile")
        .or_insert(serde_json::json!("MuseScore Basic"));
    obj.entry("aux").or_insert(serde_json::json!([]));
    obj.entry("master").or_insert(serde_json::json!({
        "balance": 0, "fxChain": {}, "volumeDb": 0
    }));
    let mut tracks = Vec::new();
    for p in &info.parts {
        for instr in &p.instruments {
            tracks.push(serde_json::json!({
                "partId": p.id,
                "instrumentId": instr,
                "out": {"balance": 0, "fxChain": {}, "volumeDb": 0},
                "soloMuteState": {
                    "mute": mute_set.contains(p.id.as_str()),
                    "solo": false
                }
            }));
        }
    }
    obj.insert("tracks".into(), serde_json::Value::Array(tracks));
    let audio_bytes = serde_json::to_vec_pretty(&audio).map_err(|e| e.to_string())?;
    if let Some(pos) = files.iter().position(|(n, _)| n == "audiosettings.json") {
        files[pos].1 = audio_bytes;
    } else {
        files.push(("audiosettings.json".into(), audio_bytes));
    }

    zip_write(out, &files)?;
    log.line(&format!(
        "     werkversie: {} verborgen, {} stil",
        hide.len(),
        mute.len()
    ));
    Ok(())
}

// ---------------------------------------------------------------------------
// Pagina's en maatposities
// ---------------------------------------------------------------------------

fn png_key(p: &Path) -> i64 {
    let name = p.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
    let lower = name.to_ascii_lowercase();
    if let Some(stem) = lower.strip_suffix(".png") {
        if let Some((_, num)) = stem.rsplit_once('-') {
            if let Ok(n) = num.parse::<i64>() {
                return n;
            }
        }
    }
    0
}

fn render_pages(ms: &Path, score: &Path, dir: &Path, dpi: u32, log: &Log, work: &Path) -> Result<Vec<PathBuf>, String> {
    fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    if let Ok(entries) = fs::read_dir(dir) {
        for e in entries.flatten() {
            let p = e.path();
            if p.extension()
                .map(|x| {
                    let x = x.to_string_lossy().to_lowercase();
                    x == "png" || x == "jpg" || x == "jpeg"
                })
                .unwrap_or(false)
            {
                let _ = fs::remove_file(p);
            }
        }
    }
    let target = dir.join("page.png");
    let args = vec![
        "-o".to_string(),
        target.display().to_string(),
        "-r".to_string(),
        dpi.to_string(),
        score.display().to_string(),
    ];
    let res = run(log, ms, &args, work, Duration::from_secs(3600))?;

    let mut pages: Vec<PathBuf> = fs::read_dir(dir)
        .map_err(|e| format!("{}: {e}", dir.display()))?
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            p.extension()
                .map(|x| x.to_string_lossy().eq_ignore_ascii_case("png"))
                .unwrap_or(false)
        })
        .collect();
    pages.sort_by_key(|p| (png_key(p), p.file_name().map(|n| n.to_owned())));
    if pages.is_empty() {
        return Err(format!(
            "MuseScore heeft geen pagina's gerenderd (code {}).\n{}",
            res.code,
            first_text(&res)
        ));
    }
    if res.code != 0 {
        log.line(&format!(
            "LET OP MuseScore gaf code {} bij het renderen, maar er zijn {} pagina's - doorgegaan",
            res.code,
            pages.len()
        ));
    }
    Ok(pages)
}

#[derive(Clone, Debug)]
pub struct Mpos {
    pub id: i64,
    pub x: f64,
    pub y: f64,
    pub sx: f64,
    pub sy: f64,
    pub page: i64,
}

fn attrs(tag: &str) -> BTreeMap<String, String> {
    let re = regex::Regex::new(r#"([A-Za-z_][\w:-]*)="([^"]*)""#).unwrap();
    re.captures_iter(tag)
        .map(|c| {
            (
                c.get(1).unwrap().as_str().to_string(),
                c.get(2).unwrap().as_str().to_string(),
            )
        })
        .collect()
}

fn export_mpos(
    ms: &Path,
    score: &Path,
    path: &Path,
    log: &Log,
    work: &Path,
) -> Result<(Vec<Mpos>, BTreeMap<i64, f64>), String> {
    let _ = fs::remove_file(path);
    let args = vec![
        "-r".to_string(),
        "1000".to_string(),
        "-o".to_string(),
        path.display().to_string(),
        score.display().to_string(),
    ];
    let res = run(log, ms, &args, work, Duration::from_secs(1800))?;
    if !path.exists() {
        return Err(format!(
            "mpos-export mislukt (code {}).\n{}",
            res.code,
            first_text(&res)
        ));
    }
    if res.code != 0 {
        log.line(&format!(
            "LET OP MuseScore gaf code {} bij de mpos-export, maar het bestand bestaat - doorgegaan",
            res.code
        ));
    }
    let xml = fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;

    let el_re = regex::Regex::new(r"<element\b([^>]*)>").unwrap();
    let mut items = Vec::new();
    for c in el_re.captures_iter(&xml) {
        let a = attrs(c.get(1).unwrap().as_str());
        let num = |k: &str| a.get(k).and_then(|v| v.trim().parse::<f64>().ok());
        if let (Some(id), Some(page), Some(x), Some(y), Some(sx), Some(sy)) = (
            num("id"),
            num("page"),
            num("x"),
            num("y"),
            num("sx"),
            num("sy"),
        ) {
            items.push(Mpos {
                id: id as i64,
                x,
                y,
                sx,
                sy,
                page: page as i64,
            });
        }
    }
    items.sort_by_key(|m| m.id);

    let ev_re = regex::Regex::new(r"<event\b([^>]*)>").unwrap();
    let mut events: BTreeMap<i64, f64> = BTreeMap::new();
    for c in ev_re.captures_iter(&xml) {
        let a = attrs(c.get(1).unwrap().as_str());
        let elid = a.get("elid").and_then(|v| v.trim().parse::<i64>().ok());
        let pos = a.get("position").and_then(|v| v.trim().parse::<f64>().ok());
        if let (Some(id), Some(p)) = (elid, pos) {
            let t = p / 1000.0;
            match events.get(&id) {
                Some(&best) if best <= t => {}
                _ => {
                    events.insert(id, t);
                }
            }
        }
    }
    Ok((items, events))
}

// ---------------------------------------------------------------------------
// Timing uit de mscx (terugval als mpos geen tijden heeft)
// ---------------------------------------------------------------------------

fn dur_base(kind: &str) -> Option<f64> {
    Some(match kind {
        "long" => 16.0,
        "breve" => 8.0,
        "whole" => 4.0,
        "half" => 2.0,
        "quarter" => 1.0,
        "eighth" => 0.5,
        "16th" => 0.25,
        "32nd" => 0.125,
        "64th" => 0.0625,
        "128th" => 0.03125,
        "256th" => 0.015625,
        "512th" => 0.0078125,
        "1024th" => 0.00390625,
        _ => return None,
    })
}

fn dur_quarters(block: &str, measure_len: f64) -> f64 {
    let dt = inner(block, "durationType");
    let Some(dt) = dt else {
        if let Some(d) = inner(block, "duration") {
            if let Some((a, b)) = d.split_once('/') {
                if let (Ok(a), Ok(b)) = (a.trim().parse::<f64>(), b.trim().parse::<f64>()) {
                    if b != 0.0 {
                        return 4.0 * a / b;
                    }
                }
            }
        }
        return 0.0;
    };
    if dt == "measure" {
        return measure_len;
    }
    let Some(base) = dur_base(dt.trim()) else {
        return 0.0;
    };
    let dots: u32 = inner(block, "dots")
        .and_then(|d| d.trim().parse::<u32>().ok())
        .unwrap_or(0);
    let mut val = base;
    let mut add = base;
    for _ in 0..dots {
        add /= 2.0;
        val += add;
    }
    val
}

fn fraction(s: &str) -> Option<f64> {
    let (a, b) = s.split_once('/')?;
    let a: f64 = a.trim().parse().ok()?;
    let b: f64 = b.trim().parse().ok()?;
    if b == 0.0 {
        None
    } else {
        Some(4.0 * a / b)
    }
}

/// Starttijd per maat en totale duur, lineair gerekend (geen repeats/volta's).
fn score_timing(mscx: &str) -> Result<(Vec<f64>, f64), String> {
    let staff_re = regex::Regex::new(r#"(?s)<Staff id="1">(.*?)</Staff>"#).unwrap();
    let staff = staff_re
        .captures(mscx)
        .map(|c| c.get(1).unwrap().as_str().to_string())
        .ok_or("Staf 1 niet gevonden.")?;

    let measure_re = regex::Regex::new(r"(?s)<Measure\b([^>]*)>(.*?)</Measure>").unwrap();
    let ts_re = regex::Regex::new(r"(?s)<TimeSig>(.*?)</TimeSig>").unwrap();
    let voice_re = regex::Regex::new(r"(?s)<voice>(.*?)</voice>").unwrap();
    let tempo_re = regex::Regex::new(r"(?s)<Tempo[^>]*>(.*?)</Tempo>").unwrap();
    let chord_re = regex::Regex::new(r"(?s)<Chord\b[^>]*>(.*?)</Chord>").unwrap();
    let rest_re = regex::Regex::new(r"(?s)<Rest\b[^>]*>(.*?)</Rest>").unwrap();

    let mut sig = 4.0f64;
    let mut qps = 2.0f64;
    let mut t = 0.0f64;
    let mut starts = Vec::new();

    for m in measure_re.captures_iter(&staff) {
        let a = attrs(m.get(1).unwrap().as_str());
        let body = m.get(2).unwrap().as_str();
        starts.push(t);

        for ts in ts_re.captures_iter(body) {
            let block = ts.get(1).unwrap().as_str();
            if let (Some(n), Some(d)) = (inner(block, "sigN"), inner(block, "sigD")) {
                if let (Ok(n), Ok(d)) = (n.trim().parse::<f64>(), d.trim().parse::<f64>()) {
                    if d != 0.0 {
                        sig = 4.0 * n / d;
                    }
                }
            }
        }

        let mut mlen = sig;
        if let Some(len) = a.get("len") {
            if let Some(v) = fraction(len) {
                mlen = v;
            }
        }

        let mut events: Vec<(f64, f64)> = Vec::new();
        for v in voice_re.captures_iter(body) {
            let voice = v.get(1).unwrap().as_str();
            // Tempo's en noten/rusten op positie in de stem, in volgorde.
            enum Item<'a> {
                Tempo(&'a str),
                Note(&'a str),
            }
            let mut items: Vec<(usize, Item)> = Vec::new();
            for c in tempo_re.captures_iter(voice) {
                items.push((c.get(0).unwrap().start(), Item::Tempo(c.get(1).unwrap().as_str())));
            }
            for c in chord_re.captures_iter(voice) {
                items.push((c.get(0).unwrap().start(), Item::Note(c.get(1).unwrap().as_str())));
            }
            for c in rest_re.captures_iter(voice) {
                items.push((c.get(0).unwrap().start(), Item::Note(c.get(1).unwrap().as_str())));
            }
            items.sort_by_key(|(pos, _)| *pos);

            let mut acc = 0.0f64;
            for (_, item) in items {
                match item {
                    Item::Tempo(block) => {
                        if let Some(tp) = inner(block, "tempo") {
                            if let Ok(v) = tp.trim().parse::<f64>() {
                                events.push((acc, v));
                            }
                        }
                    }
                    Item::Note(block) => acc += dur_quarters(block, mlen),
                }
            }
        }
        events.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap_or(std::cmp::Ordering::Equal));

        let mut cur = 0.0f64;
        for (off, nq) in events {
            if off > cur {
                t += (off - cur) / qps;
                cur = off;
            }
            qps = nq;
        }
        if mlen > cur {
            t += (mlen - cur) / qps;
        }
    }
    Ok((starts, t))
}

// ---------------------------------------------------------------------------
// MIDI-kanalen rechtzetten
// ---------------------------------------------------------------------------

#[derive(Debug)]
enum Ev {
    Meta(u32, u8, Vec<u8>),
    SysEx(u32, u8, Vec<u8>),
    Chan(u32, u8, u8, Vec<u8>),
}

fn vlq(mut n: u32) -> Vec<u8> {
    let mut out = vec![(n & 0x7F) as u8];
    n >>= 7;
    while n > 0 {
        out.insert(0, ((n & 0x7F) as u8) | 0x80);
        n >>= 7;
    }
    out
}

fn parse_track(body: &[u8]) -> Result<Vec<Ev>, String> {
    let mut events = Vec::new();
    let mut i = 0usize;
    let mut running = 0u8;
    while i < body.len() {
        let mut delta: u32 = 0;
        loop {
            let b = *body.get(i).ok_or("MIDI-track eindigt midden in een delta")?;
            i += 1;
            delta = (delta << 7) | (b & 0x7F) as u32;
            if b & 0x80 == 0 {
                break;
            }
        }
        // Let op: bij running status wijst i naar het eerste databyte, dus hier
        // nog niet ophogen.
        let byte = *body.get(i).ok_or("MIDI-track eindigt midden in een event")?;
        if byte == 0xFF {
            i += 1;
            let mtype = *body.get(i).ok_or("meta zonder type")?;
            i += 1;
            let (len, used) = read_vlq(body, i)?;
            i = used;
            let data = body
                .get(i..i + len as usize)
                .ok_or("meta valt buiten de track")?
                .to_vec();
            i += len as usize;
            events.push(Ev::Meta(delta, mtype, data));
        } else if byte == 0xF0 || byte == 0xF7 {
            i += 1;
            let (len, used) = read_vlq(body, i)?;
            i = used;
            let data = body
                .get(i..i + len as usize)
                .ok_or("sysex valt buiten de track")?
                .to_vec();
            i += len as usize;
            events.push(Ev::SysEx(delta, byte, data));
        } else {
            let status = if byte & 0x80 != 0 {
                running = byte;
                i += 1;
                byte
            } else {
                running
            };
            let hi = status & 0xF0;
            let ch = status & 0x0F;
            let size = if hi == 0xC0 || hi == 0xD0 { 1 } else { 2 };
            let data = body
                .get(i..i + size)
                .ok_or("kanaalevent valt buiten de track")?
                .to_vec();
            i += size;
            events.push(Ev::Chan(delta, hi, ch, data));
        }
    }
    Ok(events)
}

/// Leest een variabele lengte; geeft (waarde, index na de bytes).
fn read_vlq(body: &[u8], mut i: usize) -> Result<(u32, usize), String> {
    let mut len: u32 = 0;
    loop {
        let c = *body.get(i).ok_or("lengte ontbreekt")?;
        i += 1;
        len = (len << 7) | (c & 0x7F) as u32;
        if c & 0x80 == 0 {
            return Ok((len, i));
        }
    }
}

/// Elke partij een eigen kanaal; stille partijen gaan uit de MIDI.
///
/// MuseScore zet soms twee partijen op hetzelfde kanaal (blokfluit en leadgitaar
/// in de testscore); in een format-1 MIDI wint dan de laatste programmawijziging
/// en klinkt de ene partij als de andere. Kanaalevents van kanalen zonder noten
/// (de extra klankvarianten per instrument) vervallen daarom.
pub fn normalize_midi_channels(
    path: &Path,
    silent_parts: &[usize],
    parts_count: Option<usize>,
) -> Result<Option<String>, String> {
    let data = fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
    if data.len() < 14 || &data[0..4] != b"MThd" {
        return Ok(None);
    }
    let hlen = be_u32(&data, 4).unwrap_or(6) as usize;
    let fmt = be_u16(&data, 8).unwrap_or(0);
    let ntrks = be_u16(&data, 10).unwrap_or(0) as usize;
    let division = be_u16(&data, 12).unwrap_or(96);
    if fmt != 1 {
        return Ok(None);
    }


    let mut pos = 8 + hlen;
    let mut parsed: Vec<Vec<Ev>> = Vec::with_capacity(ntrks);
    for _ in 0..ntrks {
        if data.get(pos..pos + 4) != Some(b"MTrk") {
            return Ok(None);
        }
        let len = be_u32(&data, pos + 4).unwrap_or(0) as usize;
        let body = data
            .get(pos + 8..pos + 8 + len)
            .ok_or("MIDI-track valt buiten het bestand")?;
        parsed.push(parse_track(body)?);
        pos += 8 + len;
    }

    let mut note_channels: Vec<Vec<u8>> = Vec::with_capacity(ntrks);
    for events in &parsed {
        let mut seen: Vec<u8> = Vec::new();
        for e in events {
            if let Ev::Chan(_, hi, ch, d) = e {
                if *hi == 0x90 && d.len() > 1 && d[1] > 0 && !seen.contains(ch) {
                    seen.push(*ch);
                }
            }
        }
        note_channels.push(seen);
    }

    // MuseScore zet er soms een track zonder noten bij (tempo/meta), en MuseScore 3
    // en 4 doen dat niet hetzelfde. Koppel daarom de tracks met noten, in volgorde,
    // aan de partijen; alleen dan weten we zeker welke track bij een stille partij
    // hoort. Klopt het aantal niet, dan blijft de MIDI ongemoeid.
    let note_tracks: Vec<usize> = note_channels
        .iter()
        .enumerate()
        .filter(|(_, ch)| !ch.is_empty())
        .map(|(i, _)| i)
        .collect();
    let mut warn = String::new();
    let silent: BTreeSet<usize> = match parts_count {
        Some(n) if note_tracks.len() == n => silent_parts
            .iter()
            .filter_map(|&p| note_tracks.get(p).copied())
            .collect(),
        _ => {
            if !silent_parts.is_empty() {
                warn = format!(
                    "{} track(s) met noten voor {} partij(en): stille partijen zijn niet uit de MIDI gehaald",
                    note_tracks.len(),
                    parts_count.unwrap_or(0)
                );
            }
            BTreeSet::new()
        }
    };

    let mut used: BTreeSet<u8> = BTreeSet::new();
    let mut mapping: Vec<BTreeMap<u8, u8>> = Vec::with_capacity(ntrks);
    for seen in &note_channels {
        let mut m = BTreeMap::new();
        for old in seen {
            if *old == 9 {
                m.insert(9u8, 9u8);
                used.insert(9);
                continue;
            }
            for cand in 0u8..16 {
                if cand != 9 && !used.contains(&cand) {
                    used.insert(cand);
                    m.insert(*old, cand);
                    break;
                }
            }
        }
        mapping.push(m);
    }

    let mut changed = 0usize;
    let mut dropped = 0usize;
    let mut out: Vec<Vec<u8>> = Vec::with_capacity(ntrks);
    for (ti, (events, map)) in parsed.iter().zip(mapping.iter()).enumerate() {
        let mut buf: Vec<u8> = Vec::new();
        let mut has_end = false;
        let silent_track = silent.contains(&ti);
        for e in events {
            match e {
                Ev::Meta(d, t, data) => {
                    buf.extend(vlq(*d));
                    buf.push(0xFF);
                    buf.push(*t);
                    buf.extend(vlq(data.len() as u32));
                    buf.extend(data);
                    if *t == 0x2F {
                        has_end = true;
                    }
                }
                Ev::SysEx(d, status, data) => {
                    buf.extend(vlq(*d));
                    buf.push(*status);
                    buf.extend(vlq(data.len() as u32));
                    buf.extend(data);
                }
                Ev::Chan(d, hi, ch, data) => {
                    if silent_track {
                        dropped += 1;
                        continue;
                    }
                    let Some(new) = map.get(ch) else {
                        dropped += 1;
                        continue;
                    };
                    if new != ch {
                        changed += 1;
                    }
                    buf.extend(vlq(*d));
                    buf.push(hi | new);
                    buf.extend(data);
                }
            }
        }
        if !has_end {
            buf.extend_from_slice(&[0x00, 0xFF, 0x2F, 0x00]);
        }
        out.push(buf);
    }

    if changed == 0 && dropped == 0 {
        return Ok(None);
    }

    let mut result: Vec<u8> = Vec::new();
    result.extend_from_slice(b"MThd");
    result.extend_from_slice(&6u32.to_be_bytes());
    result.extend_from_slice(&1u16.to_be_bytes());
    result.extend_from_slice(&(out.len() as u16).to_be_bytes());
    result.extend_from_slice(&division.to_be_bytes());
    for track in &out {
        result.extend_from_slice(b"MTrk");
        result.extend_from_slice(&(track.len() as u32).to_be_bytes());
        result.extend_from_slice(track);
    }
    fs::write(path, result).map_err(|e| format!("{}: {e}", path.display()))?;
    let mut msg = format!(
        "kanalen rechtgezet: {changed} events verplaatst, {dropped} verwijderd, {} partij(en) stil in de MIDI",
        silent.len()
    );
    if !warn.is_empty() {
        msg.push_str("; ");
        msg.push_str(&warn);
    }
    Ok(Some(msg))
}

// ---------------------------------------------------------------------------
// Opruimen
// ---------------------------------------------------------------------------

/// Werkmappen van een afgebroken export (ouder dan een dag) verwijderen.
pub fn sweep_old_temp(log: &Log) -> usize {
    let temp = std::env::temp_dir();
    let now = SystemTime::now();
    let mut removed = 0;
    let Ok(entries) = fs::read_dir(&temp) else {
        return 0;
    };
    for e in entries.flatten() {
        let path = e.path();
        let name = e.file_name().to_string_lossy().to_string();
        if !TEMP_PREFIXES.iter().any(|p| name.starts_with(p)) {
            continue;
        }
        if !path.is_dir() {
            continue;
        }
        let old = fs::metadata(&path)
            .and_then(|m| m.modified())
            .ok()
            .and_then(|m| now.duration_since(m).ok())
            .map(|d| d > Duration::from_secs(24 * 3600))
            .unwrap_or(false);
        if old && fs::remove_dir_all(&path).is_ok() {
            removed += 1;
        }
    }
    if removed > 0 {
        log.line(&format!("opgeruimd: {removed} oude werkmap(pen) in TEMP"));
    }
    removed
}

/// Uitvoer van een vorige export die niet meer bij deze hoort, verwijderen.
fn prune_output(outdir: &Path, keep_pages: usize, keep_midi: bool) -> usize {
    let mut removed = 0;
    let Ok(entries) = fs::read_dir(outdir) else {
        return 0;
    };
    for e in entries.flatten() {
        let name = e.file_name().to_string_lossy().to_string();
        let path = e.path();
        let mut del = false;
        if let Some(rest) = name.strip_prefix("page-") {
            if let Some(num) = rest.strip_suffix(".png") {
                if let Ok(n) = num.parse::<usize>() {
                    del = n > keep_pages;
                }
            }
        } else if name == "score.mid" && !keep_midi {
            del = true;
        }
        if del && fs::remove_file(&path).is_ok() {
            removed += 1;
        }
    }
    removed
}

// ---------------------------------------------------------------------------
// Manifest
// ---------------------------------------------------------------------------

fn png_size(path: &Path) -> Result<(u32, u32), String> {
    let mut f = File::open(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let mut head = [0u8; 33];
    f.read_exact(&mut head)
        .map_err(|e| format!("{}: {e}", path.display()))?;
    if &head[0..8] != b"\x89PNG\r\n\x1a\n" {
        return Err(format!("{} is geen PNG", path.display()));
    }
    let w = u32::from_be_bytes([head[16], head[17], head[18], head[19]]);
    let h = u32::from_be_bytes([head[20], head[21], head[22], head[23]]);
    Ok((w, h))
}

fn rounded(v: f64, digits: i32) -> f64 {
    let f = 10f64.powi(digits);
    (v * f).round() / f
}

fn source_stamp(score: &Path) -> (u64, u64) {
    match fs::metadata(score) {
        Ok(m) => {
            let ms = m
                .modified()
                .ok()
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map(|d| d.as_millis() as u64)
                .unwrap_or(0);
            (ms, m.len())
        }
        Err(_) => (0, 0),
    }
}

/// Is de bestaande uitvoer al precies wat deze aanvraag zou maken?
#[allow(dead_code)] // alleen de plugin gebruikt dit, de losse tool niet
pub fn up_to_date(
    outdir: &Path,
    score: &str,
    hide: &[String],
    mute: &[String],
    dpi: u32,
) -> bool {
    let Ok(txt) = fs::read_to_string(outdir.join("viewer.json")) else {
        return false;
    };
    let Ok(v) = serde_json::from_str::<serde_json::Value>(&txt) else {
        return false;
    };
    let stamp = source_stamp(Path::new(score));
    let same_set = |key: &str, want: &[String]| {
        let mut a: Vec<String> = v
            .get(key)
            .and_then(|x| x.as_array())
            .map(|arr| {
                arr.iter()
                    .filter_map(|s| s.as_str().map(|s| s.to_string()))
                    .collect()
            })
            .unwrap_or_default();
        let mut b: Vec<String> = want.to_vec();
        a.sort();
        b.sort();
        a == b
    };
    let num = |key: &str| v.get(key).and_then(|x| x.as_u64()).unwrap_or(u64::MAX);
    if v.get("score").and_then(|s| s.as_str()) != Some(score)
        || num("source_mtime") != stamp.0
        || num("source_size") != stamp.1
        || num("dpi") != dpi as u64
        || !same_set("hidden", hide)
        || !same_set("muted", mute)
    {
        return false;
    }
    let pages_ok = v
        .get("pages")
        .and_then(|p| p.as_array())
        .map(|arr| {
            !arr.is_empty()
                && arr.iter().all(|p| {
                    p.get("file")
                        .and_then(|f| f.as_str())
                        .map(|f| outdir.join(f).exists())
                        .unwrap_or(false)
                })
        })
        .unwrap_or(false);
    let midi_ok = match v.get("midi").and_then(|m| m.as_str()) {
        Some(f) => outdir.join(f).exists(),
        None => true,
    };
    pages_ok && midi_ok
}

// ---------------------------------------------------------------------------
// De export zelf
// ---------------------------------------------------------------------------

pub struct Request<'a> {
    pub score: &'a str,
    pub outdir: &'a Path,
    pub hide: &'a [String],
    pub mute: &'a [String],
    pub dpi: u32,
}

/// Werkmap die zichzelf opruimt, ook als de export met een fout stopt.
struct TempDir(PathBuf);

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

pub struct Summary {
    pub pages: usize,
    pub measures: usize,
    pub duration: f64,
    pub seconds: f64,
    /// 3 of 4: welke MuseScore deze export deed.
    pub engine_major: u32,
}

fn temp_dir(prefix: &str) -> Result<TempDir, String> {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let dir = std::env::temp_dir().join(format!(
        "{prefix}{}_{}",
        std::process::id(),
        nanos % 1_000_000
    ));
    fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    Ok(TempDir(dir))
}

pub fn export(
    req: &Request,
    log: &Log,
    progress: &mut dyn FnMut(&str),
) -> Result<Summary, String> {
    let start = Instant::now();
    let score = Path::new(req.score);
    progress("1/5  Score voorbereiden...");

    if !score.is_file() {
        return Err(format!("Score niet gevonden:\n  {}", score.display()));
    }
    fs::create_dir_all(req.outdir).map_err(|e| format!("{}: {e}", req.outdir.display()))?;
    sweep_old_temp(log);

    // Eerst kijken welk formaat het bestand is, dan pas kiezen welke MuseScore
    // erbij past - zo kan de melding zeggen wat er precies niet klopt.
    let (files, name) = read_score(score).map_err(|e| {
        format!(
            "Kan de partituur niet lezen:\n  {}\n{e}\n\nIs dit een MuseScore-bestand (.mscz of .mscx)?",
            score.display()
        )
    })?;
    let mscx_text = get(&files, &name)
        .ok_or_else(|| format!("Het bestand bevat geen leesbare partituur ({name})."))?;
    let ver = score_version(&mscx_text);
    if ver <= 0.0 {
        return Err(format!(
            "Onbekend MuseScore-formaat in {}:\nDe partituur vermeldt geen versie.\n\
             Open hem in MuseScore en sla hem opnieuw op.",
            score.display()
        ));
    }

    log.line(&format!(
        "export gevraagd: {} (hide {:?}, mute {:?}, {} dpi)",
        req.score, req.hide, req.mute, req.dpi
    ));
    log.line(&format!("bestand: MuseScore-formaat {ver:.2}"));

    let engine = pick_engine(ver).map_err(|e| {
        format!(
            "{e}\n\nBestand: {}\nFormaat: MuseScore {ver:.2}",
            score.display()
        )
    })?;
    let ms = engine.exe.clone();
    log.line(&format!(
        "musescore: {} (hoofdversie {})",
        ms.display(),
        engine.major
    ));

    let work = temp_dir("s2v_view_")?;
    let wd = &work.0;
    let base = wd.join("basis.mscz");

    if ver >= 4.0 {
        fs::copy(score, &base).map_err(|e| format!("{}: {e}", base.display()))?;
        log.line("formaat 4.x - geen omzetting nodig");
    } else if engine.major == 3 {
        // MuseScore 3 leest het bestand zelf; omzetten zou hier alleen maar de
        // layout veranderen.
        fs::copy(score, &base).map_err(|e| format!("{}: {e}", base.display()))?;
        log.line(&format!(
            "formaat {ver:.2} - MuseScore 3 leest dit bestand zelf, geen omzetting"
        ));
    } else {
        log.line(&format!("formaat {ver:.2} - omzetten naar MuseScore 4"));
        progress("     omzetten naar MuseScore 4-formaat...");
        let args = vec![
            "-o".to_string(),
            base.display().to_string(),
            score.display().to_string(),
        ];
        let res = run(log, &ms, &args, wd, Duration::from_secs(1800))?;
        if !base.exists() {
            return Err(format!(
                "Omzetten naar MuseScore 4-formaat mislukt (code {}).\n{}\n\nBestand: {}",
                res.code,
                first_text(&res),
                score.display()
            ));
        }
    }

    let info = read_info(&base)?;
    if info.parts.is_empty() {
        return Err("Geen partijen gevonden in deze score.".to_string());
    }
    // Partij-id's gelden per score. Wissel je van song, dan blijven de id's van
    // de vorige in ui.json staan; die negeren we in plaats van de export te laten
    // mislukken (dat gaf eerder "code 1" bij het opnieuw importeren).
    let known: BTreeSet<&str> = info.parts.iter().map(|p| p.id.as_str()).collect();
    let keep = |ids: &[String]| -> Vec<String> {
        ids.iter()
            .filter(|id| known.contains(id.as_str()))
            .cloned()
            .collect()
    };
    let hide_eff = keep(req.hide);
    let mute_eff = keep(req.mute);
    let unknown: Vec<&str> = req
        .hide
        .iter()
        .chain(req.mute.iter())
        .map(|s| s.as_str())
        .filter(|id| !known.contains(id))
        .collect();
    if !unknown.is_empty() {
        log.line(&format!(
            "LET OP partij-id('s) {:?} bestaan niet in deze score - genegeerd",
            unknown
        ));
    }

    let werk = wd.join("werk.mscz");
    let ms3 = engine.major == 3;
    build_work(&base, &werk, &info, &hide_eff, &mute_eff, ms3, log)?;

    // 2. Pagina's.
    progress("2/5  Pagina's renderen...");
    let pages = render_pages(&ms, &werk, &wd.join("paginas"), req.dpi, log, wd)?;
    log.line(&format!("{} pagina's gerenderd", pages.len()));

    // 3. Maatposities en tijden.
    progress("3/5  Maatposities en tijden...");
    let (mpos, events) = export_mpos(&ms, &werk, &wd.join("werk.mpos"), log, wd)?;
    if mpos.is_empty() {
        return Err("Geen maatposities in de mpos-export.".to_string());
    }
    // De klank komt bij MuseScore 3 uit de volledige score (score.mid), en een
    // tempo- of maatsoortteken kan op een verborgen staf staan. De tijden komen
    // daarom ook uit de volledige score; anders loopt de cursor naast de klank.
    // (Gemeten: 120 in plaats van 210 bpm nadat de partij met het tempoteken was
    // verborgen - de cursor ging daardoor bijna twee keer zo traag.)
    let events = if ms3 && !hide_eff.is_empty() {
        let (basis_mpos, basis_events) =
            export_mpos(&ms, &base, &wd.join("basis.mpos"), log, wd)?;
        if basis_mpos.len() == mpos.len() {
            log.line("     tijden uit de volledige score (tempo en maatsoort bij de klank)");
            basis_events
        } else {
            log.line("     LET OP tijden uit de werkversie: aantal maten verschilt");
            events
        }
    } else {
        events
    };
    let n = mpos.len();
    let (times, duration, bron) = if events.len() * 10 >= n * 9 {
        let times: Vec<f64> = mpos.iter().map(|m| *events.get(&m.id).unwrap_or(&0.0)).collect();
        let dur = events.values().cloned().fold(0.0f64, f64::max);
        (times, dur, "afspeeltijden van MuseScore")
    } else {
        let (starts, dur) = score_timing(&info.mscx)?;
        let times: Vec<f64> = mpos
            .iter()
            .map(|m| starts.get(m.id as usize).copied().unwrap_or(dur))
            .collect();
        (times, dur, "berekend uit tempo en maatsoort")
    };
    // De events geven de *start* van elke maat; de duur van de slotmaat valt
    // daar buiten. Zonder dit eindigt de tijdlijn op de start van de laatste
    // maat en wordt die maat overgeslagen. De lengte van de voorlaatste maat is
    // de beste schatting voor de slotmaat: het tempo staat in de partituur.
    let einde = score_timing(&info.mscx).ok().map(|(_, d)| d).unwrap_or(0.0);
    let stap = match times.len() {
        n if n >= 2 => (times[n - 1] - times[n - 2]).clamp(0.05, 30.0),
        _ => 0.0,
    };
    let laatste = times.last().copied().unwrap_or(0.0);
    let duration = duration.max(einde).max(laatste + stap);
    log.line(&format!(
        "tijdlijn: slotmaat start {laatste:.3} s, lengte {stap:.3} s, einde {duration:.3} s"
    ));
    log.line(&format!(
        "{n} maten, {duration:.1} s ({bron}), events {}",
        events.len()
    ));

    let pmax = mpos.iter().map(|m| m.page).max().unwrap_or(0);
    let shift = if pmax >= pages.len() as i64 { 1 } else { 0 };
    if pmax - shift >= pages.len() as i64 {
        return Err(format!(
            "mpos verwijst naar pagina {pmax}, maar er zijn {} pagina's.",
            pages.len()
        ));
    }

    // 4. MIDI voor de eigen klank.
    progress("4/5  MIDI exporteren...");
    let midi_path = req.outdir.join("score.mid");
    let _ = fs::remove_file(&midi_path);
    // Voor MuseScore 3 komt de MIDI uit de volledige score: verborgen partijen
    // zijn daar uit de werkversie verdwenen, maar moeten wel kunnen klinken.
    // Welke partijen stil moeten zijn, halen we er zelf uit (zie hierboven).
    let midi_src = if ms3 { &base } else { &werk };
    let args = vec![
        "-o".to_string(),
        midi_path.display().to_string(),
        midi_src.display().to_string(),
    ];
    let midi_res = run(log, &ms, &args, wd, Duration::from_secs(1800));
    let mut midi_name: Option<String> = None;
    match midi_res {
        Ok(res) => {
            let ok = midi_path.metadata().map(|m| m.len() > 0).unwrap_or(false);
            if ok {
                if res.code != 0 {
                    log.line(&format!(
                        "LET OP MuseScore gaf code {} bij de MIDI-export, maar score.mid bestaat - doorgegaan",
                        res.code
                    ));
                }
                let silent: Vec<usize> = info
                    .parts
                    .iter()
                    .enumerate()
                    .filter(|(_, p)| mute_eff.iter().any(|m| m == &p.id))
                    .map(|(i, _)| i)
                    .collect();
                if let Ok(hdr) = fs::read(&midi_path) {
                    log.line(&format!(
                        "     MIDI: fmt={:?} tracks={:?} partijen={} stil={:?}",
                        be_u16(&hdr, 8),
                        be_u16(&hdr, 10),
                        info.parts.len(),
                        silent
                    ));
                }
                match normalize_midi_channels(&midi_path, &silent, Some(info.parts.len())) {
                    Ok(Some(msg)) => log.line(&format!("     {msg}")),
                    Ok(None) => log.line("     MIDI ongewijzigd"),
                    Err(e) => log.line(&format!("     MIDI niet genormaliseerd: {e}")),
                }
                midi_name = Some("score.mid".to_string());
            } else {
                log.line(&format!(
                    "MIDI-export mislukt (code {}): {}",
                    res.code,
                    first_text(&res)
                ));
                progress("     MIDI-export mislukt; de plugin kan geen eigen klank maken.");
            }
        }
        Err(e) => log.line(&format!("MIDI-export mislukt: {e}")),
    }

    // 5. Wegschrijven.
    progress("5/5  Wegschrijven...");
    let mut page_meta = Vec::with_capacity(pages.len());
    for (k, src) in pages.iter().enumerate() {
        let dst_name = format!("page-{}.png", k + 1);
        let dst = req.outdir.join(&dst_name);
        fs::copy(src, &dst).map_err(|e| {
            format!("{} -> {}: {e}", src.display(), dst.display())
        })?;
        let (w, h) = png_size(&dst)?;
        page_meta.push(serde_json::json!({"file": dst_name, "w": w, "h": h}));
    }

    let pruned = prune_output(req.outdir, page_meta.len(), midi_name.is_some());
    if pruned > 0 {
        log.line(&format!("{pruned} bestand(en) van de vorige export opgeruimd"));
    }

    let measures: Vec<serde_json::Value> = mpos
        .iter()
        .zip(times.iter())
        .map(|(it, t)| {
            serde_json::json!({
                "page": it.page - shift,
                "x": rounded(it.x / UNITS_PER_MM, 3),
                "y": rounded(it.y / UNITS_PER_MM, 3),
                "w": rounded(it.sx / UNITS_PER_MM, 3),
                "h": rounded(it.sy / UNITS_PER_MM, 3),
                "time": rounded(*t, 4),
            })
        })
        .collect();

    let (mtime, size) = source_stamp(score);
    let manifest = serde_json::json!({
        "score": req.score,
        "page_w_mm": rounded(info.page_w_mm, 3),
        "page_h_mm": rounded(info.page_h_mm, 3),
        "spatium_mm": rounded(style_val(&info.style, "Spatium", 1.764), 4),
        "duration": rounded(duration, 4),
        "pages": page_meta,
        "measures": measures,
        "parts": info.parts.iter().map(|p| serde_json::json!({"id": p.id, "name": p.name})).collect::<Vec<_>>(),
        "hidden": req.hide,
        "muted": req.mute,
        "midi": midi_name,
        "dpi": req.dpi,
        "source_mtime": mtime,
        "source_size": size,
    });
    let path = req.outdir.join("viewer.json");
    let tmp = req.outdir.join("viewer.json.tmp");
    let text = serde_json::to_string_pretty(&manifest).map_err(|e| e.to_string())?;
    fs::write(&tmp, text).map_err(|e| format!("{}: {e}", tmp.display()))?;
    // Atomaire omzetting: de plugin leest nooit een half bestand.
    fs::rename(&tmp, &path).map_err(|e| format!("{}: {e}", path.display()))?;

    let seconds = start.elapsed().as_secs_f64();
    let summary = Summary {
        pages: pages.len(),
        measures: mpos.len(),
        duration,
        seconds,
        engine_major: engine.major,
    };
    log.line(&format!(
        "KLAAR {} pagina's, {} maten, {duration:.1} s, {seconds:.1} s werk",
        summary.pages, summary.measures
    ));
    progress(&format!(
        "Export klaar (MuseScore {}): {} pagina's, {} maten, {:.1} s",
        summary.engine_major, summary.pages, summary.measures, duration
    ));
    Ok(summary)
}
