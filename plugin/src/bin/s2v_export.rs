//! Exporteert een score zonder host: `s2v_export <score.mscz> [opties]`.
//! Gebruikt exact dezelfde code als de plugin (`export.rs`).

#[path = "../export.rs"]
mod export;

use std::path::PathBuf;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.is_empty() || args[0] == "-h" || args[0] == "--help" {
        println!(
            "gebruik: s2v_export <score.mscz|.mscx> [--hide 1,4] [--mute 4] [--dpi 200] [--out MAP] [--force]"
        );
        std::process::exit(if args.is_empty() { 1 } else { 0 });
    }

    let mut score = String::new();
    let mut hide: Vec<String> = Vec::new();
    let mut mute: Vec<String> = Vec::new();
    let mut dpi = export::DEFAULT_DPI;
    let mut force = false;
    let mut outdir = std::env::var("LOCALAPPDATA")
        .map(|p| PathBuf::from(p).join("ScoreToVideo"))
        .unwrap_or_else(|_| PathBuf::from("."));

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--hide" => {
                i += 1;
                hide = split_ids(args.get(i));
            }
            "--mute" => {
                i += 1;
                mute = split_ids(args.get(i));
            }
            "--dpi" => {
                i += 1;
                dpi = args.get(i).and_then(|v| v.parse().ok()).unwrap_or(dpi);
            }
            "--out" => {
                i += 1;
                if let Some(v) = args.get(i) {
                    outdir = PathBuf::from(v);
                }
            }
            "--force" => force = true,
            other => score = other.to_string(),
        }
        i += 1;
    }

    let log = export::Log::new(&outdir);
    if !force && export::up_to_date(&outdir, &score, &hide, &mute, dpi) {
        println!("Al bijgewerkt: niets veranderd sinds de vorige export");
        return;
    }
    let req = export::Request {
        score: &score,
        outdir: &outdir,
        hide: &hide,
        mute: &mute,
        dpi,
    };
    let mut progress = |line: &str| println!("{line}");
    match export::export(&req, &log, &mut progress) {
        Ok(s) => {
            println!(
                "Klaar: {} pagina's, {} maten, {:.1} s muziek, in {:.1} s",
                s.pages, s.measures, s.duration, s.seconds
            );
        }
        Err(e) => {
            log.line(&format!("EXPORT MISLUKT: {}", e.replace('\n', " | ")));
            eprintln!("Fout: {e}");
            eprintln!("log: {}", log.path().display());
            std::process::exit(1);
        }
    }
}

fn split_ids(v: Option<&String>) -> Vec<String> {
    v.map(|s| {
        s.split(',')
            .map(|x| x.trim().to_string())
            .filter(|x| !x.is_empty())
            .collect()
    })
    .unwrap_or_default()
}
