//! wiz: zeigt, was auf der Platte Platz braucht. Schnell.
pub mod clean;
pub mod games;
#[cfg(windows)]
pub mod disk;
#[cfg(windows)]
pub mod install;
pub mod known;
#[cfg(windows)]
pub mod live;
#[cfg(windows)]
pub mod mft;
pub mod names;
pub mod nodes;
#[cfg(windows)]
pub mod ntfs;
pub mod pack;
#[cfg(windows)]
pub mod relocate;
pub mod remote;
pub mod remove;
pub mod search;
#[cfg_attr(windows, path = "windows/sys.rs")]
#[cfg_attr(not(windows), path = "linux/sys.rs")]
pub mod sys;
#[cfg(windows)]
#[path = "windows/trail.rs"]
pub mod trail;
pub mod tree;
pub mod twins;
pub mod update;
pub mod walk;

#[cfg(windows)]
pub use {live::Mark, trail::Trail};
pub use tree::{Metric, Node, Tree, LINK, NONE};

/// Nur NTFS führt ein Änderungsjournal, sonst liest jeder Scan alles neu.
#[cfg(not(windows))]
#[derive(Clone, Debug, Default)]
pub struct Mark;
#[cfg(not(windows))]
#[derive(Clone, Debug, Default)]
pub struct Trail;

use std::fmt::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{LazyLock, OnceLock};
use std::time::{Duration, Instant};

/// Zeiten je Schritt nach stderr, wenn WIZ_PROFILE gesetzt ist.
pub fn prof(label: &str, took: Duration) {
    static LOUD: LazyLock<bool> = LazyLock::new(|| std::env::var_os("WIZ_PROFILE").is_some());
    if *LOUD {
        // in einem Stück: `eprintln!` schreibt jedes Teil einzeln, das verfälscht die Zeiten
        let line = format!("  {:>7.1} ms  {label}\n", took.as_secs_f64() * 1e3);
        let _ = std::io::Write::write_all(&mut std::io::stderr(), line.as_bytes());
    }
}

/// Wie weit ein Scan ist. Der Scan schreibt, die Oberfläche liest mit.
#[derive(Default)]
pub struct Progress {
    /// gelesene Einträge
    pub done: AtomicU64,
    /// erwartete Einträge, 0 = unbekannt
    pub total: AtomicU64,
    /// Platz, den die gelesenen Einträge belegen
    pub room: AtomicU64,
    /// so viel ist auf dem Laufwerk belegt, 0 = unbekannt
    pub used: AtomicU64,
    /// der wievielte Schritt gerade gezählt wird, wenn eine Arbeit mehrere hat
    pub step: AtomicU32,
    /// abbrechen, das Ergebnis will niemand mehr
    pub stop: AtomicBool,
    /// Nicht weiterlesen, sondern zeigen, was schon da ist. Geht nur Ordner für Ordner.
    pub enough: AtomicBool,
    /// Beim Lesen Ordner für Ordner: die obersten Ordner und was sie bisher belegen
    pub tops: OnceLock<Vec<(String, AtomicU64)>>,
}

impl Progress {
    /// Anteil, der schon geschafft ist. Ist die Zahl der Einträge unbekannt, zählt der belegte Platz.
    pub fn share(&self) -> Option<f32> {
        let get = |n: &AtomicU64| n.load(Ordering::Relaxed);
        let part = |a: u64, b: u64| (b > 0).then(|| (a as f32 / b as f32).min(1.0));
        part(get(&self.done), get(&self.total)).or_else(|| part(get(&self.room), get(&self.used)))
    }

    /// Als `?` in jede längere Schleife.
    pub fn go_on(&self) -> Result<(), String> {
        if self.stop.load(Ordering::Relaxed) { Err("Scan gestoppt".into()) } else { Ok(()) }
    }
}

/// Einmal beim Start: tiefe Ordner brauchen beim Ordner-Scan viel Stapelspeicher.
pub fn init_pool() {
    let _ = rayon::ThreadPoolBuilder::new().stack_size(64 << 20).build_global();
}

/// Auf diesen Threads rechnen statt auf dem eigenen. Ein einzelner Unterordner geht sonst dort weiter, wo
/// gerade gerechnet wird, und Tausende ineinander sprengen den Stapel des Aufrufers.
pub(crate) fn pooled<T: Send>(f: impl FnOnce() -> T + Send) -> T {
    rayon::scope(|_| f())
}

/// Halbe Zeichen zeigt der Baum als \u{FFFD}. Heißt daneben etwas wirklich so, ist unklar, was von beiden gemeint ist.
pub(crate) fn twofold(path: &str) -> bool {
    let same = |p: &Path| {
        let (Some(dir), Some(name)) = (p.parent(), p.file_name().map(|n| n.to_string_lossy())) else { return false };
        name.contains('\u{FFFD}') && std::fs::read_dir(dir).into_iter().flatten().flatten().filter(|e| e.file_name().to_string_lossy() == name).count() > 1
    };
    path.contains('\u{FFFD}') && Path::new(path).ancestors().any(same)
}

/// Eingabe -> Pfad. „C:“ allein hieße „aktueller Ordner auf C:“, gemeint ist das ganze Laufwerk.
pub fn fix_drive(input: &str) -> PathBuf {
    let clean = &spelled(input.trim().trim_matches('"'));
    // `\\?\C:\x` ist dasselbe wie `C:\x`, außer Windows käme ohne den Anfang woanders heraus
    let short = clean.strip_prefix(r"\\?\").filter(|r| cfg!(windows) && r.as_bytes().get(1) == Some(&b':') && !sys::odd(r));
    let clean = short.unwrap_or(clean);
    match clean.as_bytes() {
        [letter, b':'] if cfg!(windows) && letter.is_ascii_alphabetic() => format!("{clean}\\").into(),
        _ => clean.into(),
    }
}

/// `%TEMP%\x` und `~/x` ausschreiben. Was es nicht gibt, bleibt stehen, `%` darf auch im Namen vorkommen.
fn spelled(path: &str) -> String {
    let own = std::env::var(if cfg!(windows) { "USERPROFILE" } else { "HOME" });
    if let (Some(rest), Ok(own)) = (path.strip_prefix('~').filter(|r| r.is_empty() || r.starts_with(['/', '\\'])), own) {
        return own + rest;
    }
    let mut out = String::new();
    let mut rest = path;
    while let Some((before, after)) = rest.split_once('%').filter(|_| cfg!(windows)) {
        out += before;
        let known = after.split_once('%').and_then(|(name, more)| Some((std::env::var(name).ok().filter(|_| !name.is_empty())?, more)));
        match known {
            Some((value, more)) => (out, rest) = (out + &value, more),
            None => (out, rest) = (out + "%", after),
        }
    }
    out + rest
}

/// Gespeicherte MFT statt eines Laufwerks, zum Nachstellen von Fehlern.
pub fn is_image(path: &str) -> bool {
    cfg!(windows) && path.to_lowercase().ends_with(".bin") && Path::new(path).is_file()
}

/// Was sich seit einem Ergebnis geändert hat: gelesen, aber noch nicht eingetragen.
pub enum News {
    /// Einträge der MFT
    #[cfg(windows)]
    Records(mft::News),
    /// Ordner, die neu gelesen wurden
    #[cfg(windows)]
    Folders(trail::News),
    /// es ging nur mit einem ganzen Scan
    All(Tree),
}

impl Tree {
    /// `news` muss zu genau diesem Stand gehören.
    pub fn update(&mut self, news: News) {
        match news {
            #[cfg(windows)]
            News::Records(n) => mft::apply(self, n),
            #[cfg(windows)]
            News::Folders(n) => trail::apply(self, n),
            News::All(t) => *self = t,
        }
    }
}

/// Das Neue seit `old` holen. NTFS: nur die Änderungen, Bruchteil einer Sekunde, auch ohne
/// Adminrechte. Geht das nicht, wird alles neu gelesen.
pub fn news(old: &Tree, prog: &Progress) -> Result<News, String> {
    match changes(old, prog)? {
        Some(news) => Ok(news),
        None => scan(&old.root_path.to_string_lossy(), prog).map(News::All),
    }
}

/// Nur die Änderungen. None = da hilft nur alles neu lesen.
#[cfg_attr(not(windows), allow(unused_variables))]
pub fn changes(old: &Tree, prog: &Progress) -> Result<Option<News>, String> {
    #[cfg(windows)]
    if let (Some(_), Some(letter)) = (&old.mark, drive_letter(&old.root_path)) {
        let start = Instant::now();
        match mft::look(letter, old, start) {
            Err(why) => prof(&format!("Vollscan nötig: {why}"), start.elapsed()),
            Ok(n) => return Ok(Some(News::Records(n))),
        }
    }
    #[cfg(windows)]
    if old.trail.is_some() {
        let start = Instant::now();
        match trail::look(old, prog, start) {
            Err(why) if prog.stop.load(Ordering::Relaxed) => return Err(why),
            Err(why) => prof(&format!("Vollscan nötig: {why}"), start.elapsed()),
            Ok(n) => return Ok(Some(News::Folders(n))),
        }
    }
    Ok(None)
}

/// Buchstabe, wenn der Pfad ein ganzes Laufwerk meint (`C:\\`).
#[cfg(windows)]
fn drive_letter(path: &Path) -> Option<char> {
    match path.as_os_str().as_encoded_bytes() {
        [letter, b':', b'\\'] => Some(letter.to_ascii_uppercase() as char),
        _ => None,
    }
}

/// Liest alles neu von der Platte.
/// Ganzes NTFS-Laufwerk + Adminrechte: MFT. Alles andere: Ordner für Ordner, Server über Shellport.
pub fn scan(path: &str, prog: &Progress) -> Result<Tree, String> {
    #[cfg(windows)]
    if is_image(path) {
        return mft::scan_image(path.as_ref(), prog);
    }
    let folder = fix_drive(path);
    if !folder.is_dir() {
        return match remote::find(path)? {
            Some(server) => remote::scan(&server, prog),
            None if folder.has_root() && folder.parent().is_none() => Err(format!("{} ist nicht da oder nicht verbunden", folder.display())),
            None => Err(format!("Diesen Ordner gibt es nicht: {}", folder.display())),
        };
    }
    let folder = std::path::absolute(folder).map_err(|e| e.to_string())?;
    let start = Instant::now();
    #[cfg_attr(not(windows), allow(unused_mut))]
    let mut method = String::from("Ordner für Ordner");
    #[cfg(windows)]
    if let Some(letter) = drive_letter(&folder) {
        // Eine beschädigte MFT darf nicht das Ende sein: Ordner für Ordner geht dann immer noch
        let read = || std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| mft::scan(letter, &folder, prog, start))).unwrap_or(Err("beschädigt".into()));
        let direct = if sys::is_admin() { read().map_err(|e| format!("MFT: {e}")) } else { Err("ohne Adminrechte".into()) };
        match direct {
            Ok(t) => return Ok(t),
            Err(_) if prog.stop.load(Ordering::Relaxed) => return Err("Scan gestoppt".into()),
            Err(why) => method += &format!(" ({why})"),
        }
    }
    // der abgebrochene Versuch hat vielleicht schon gezählt
    prog.done.store(0, Ordering::Relaxed);
    prog.total.store(sys::entries(&folder), Ordering::Relaxed);
    prog.used.store(sys::drive_info(&folder.to_string_lossy()).map_or(0, |d| d.total.saturating_sub(d.free)), Ordering::Relaxed);
    walk::scan(&folder, prog, start, method)
}

/// „in …“: `1 Eintrag` oder `3 Einträgen`.
pub fn entries(n: usize) -> String {
    if n == 1 { "1 Eintrag".into() } else { format!("{n} Einträgen") }
}

/// Größe zum Lesen: `1.5 KB`.
pub fn human(bytes: u64) -> String {
    let step = (bytes.max(1).ilog2() / 10) as usize;
    match ["", "KB", "MB", "GB", "TB", "PB", "EB"][step] {
        "" => format!("{bytes} B"),
        unit => format!("{:.1} {unit}", bytes as f64 / (1u64 << (10 * step)) as f64),
    }
}

/// Inhalt eines Ordners als eingerückte Zeilen mit Balken.
fn print_tree(out: &mut String, t: &Tree, id: u32, level: usize, depth: usize, most: usize) {
    if level == depth {
        return;
    }
    let (all, kids, pad) = (t.weight(id).max(1) as f64, t.kids(id), level * 2);
    let slash = if t.is_remote() { "/" } else { std::path::MAIN_SEPARATOR_STR };
    for &kid in kids.iter().take(most) {
        let share = t.weight(kid) as f64 / all;
        let _ = writeln!(
            out,
            "{:pad$}{:>10} {:5.1}% {:<20} {}{}{}",
            "",
            human(t.weight(kid)),
            share * 100.0,
            "#".repeat((share * 20.0).round() as usize),
            t.name(kid),
            if t.is_dir(kid) { slash } else { "" },
            if t.elsewhere(kid) { "  (eigenes Laufwerk, nicht mitgezählt)" } else { "" }
        );
        print_tree(out, t, kid, level + 1, depth, most);
    }
    if kids.len() > most {
        let _ = writeln!(out, "{:pad$}{:>10} … {} weitere", "", "", kids.len() - most);
    }
}

/// Ergebnis ab dem Ordner `from` als Text, für Kommandozeile und MCP.
pub fn report(t: &Tree, from: u32, depth: usize, k: usize, nfiles: usize) -> String {
    let r = t.dir(from).copied().unwrap_or_default();
    let mut out = format!("{}  {} belegt  {} Dateien  {} Ordner  {:.3} s  {}  ({} nicht lesbar)\n\n", t.label(from), human(r.alloc), r.files, r.folders, t.secs, t.method, t.errors);
    pooled(|| print_tree(&mut out, t, from, 0, depth, k));
    if nfiles > 0 {
        let _ = writeln!(out, "\nGrößte Dateien:");
        // `biggest` gilt für den ganzen Scan, in einem Unterordner liegen davon vielleicht nur ein paar
        let all = search::Wanted::default();
        for i in search::find(t, from, &all, nfiles).ids {
            let _ = writeln!(out, "{:>10}  {}", human(t.weight(i)), t.label(i));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn groessen() {
        let want = [(0, "0 B"), (1023, "1023 B"), (1024, "1.0 KB"), (1536, "1.5 KB"), (5 << 30, "5.0 GB"), (u64::MAX, "16.0 EB")];
        for (n, text) in want {
            assert_eq!(human(n), text);
        }
    }

    /// Der nächste Scan darf nicht in den Namensspeicher des vorigen schreiben.
    #[test]
    fn oft_hintereinander() {
        let once = || {
            let t = scan(concat!(env!("CARGO_MANIFEST_DIR"), "/src"), &Progress::default()).unwrap();
            let mut names: Vec<String> = (0..t.nodes.len() as u32).map(|i| t.name(i).to_owned()).collect();
            names.sort();
            names
        };
        let first = once();
        assert!(first.len() > 15);
        for _ in 0..20 {
            assert_eq!(once(), first);
        }
    }

    #[test]
    fn pfade_ausschreiben() {
        let own = std::env::var(if cfg!(windows) { "USERPROFILE" } else { "HOME" }).unwrap();
        assert_eq!(fix_drive(" ~ "), PathBuf::from(&own));
        assert_eq!(fix_drive("~/x"), PathBuf::from(format!("{own}/x")));
        for same in ["PROGRA~1", "~x", "100 % sicher", "50%", "%", "%%", "a%gibt es nicht%b", "%a%b%c"] {
            assert_eq!(fix_drive(same), PathBuf::from(same));
        }
        if cfg!(windows) {
            let system = std::env::var("SystemRoot").unwrap();
            assert_eq!(fix_drive("\"%systemroot%\\Fonts\""), PathBuf::from(format!("{system}\\Fonts")));
            for (input, want) in [(r"\\?\C:\Users", r"C:\Users"), (r"\\?\C:", r"C:\"), (r"\\?\C:\x.", r"\\?\C:\x."), (r"\\?\UNC\nas\x", r"\\?\UNC\nas\x")] {
                assert_eq!(fix_drive(input), PathBuf::from(want));
            }
            assert_eq!(fix_drive("9% %SystemRoot%"), PathBuf::from(format!("9% {system}")));
            assert_eq!(fix_drive("%SystemDrive%"), PathBuf::from(format!("{}\\", std::env::var("SystemDrive").unwrap())));
        }
    }

    #[test]
    fn ordner_scan_und_bericht() {
        let top = std::env::temp_dir().join(format!("wiz-ordner-{}", std::process::id()));
        for d in ["musik/alt", "nichts"] {
            std::fs::create_dir_all(top.join(d)).unwrap();
        }
        for (file, size) in [("bild.png", 100), ("musik/lied.mp3", 2000), ("musik/alt/Platte.MP3", 30), ("musik/alt/ohne", 0)] {
            std::fs::write(top.join(file), vec![7u8; size]).unwrap();
        }
        let mut t = scan(top.to_str().unwrap(), &Progress::default()).unwrap();
        std::fs::remove_dir_all(&top).unwrap();
        t.metric = Metric::Size;
        t.finish();
        let all = t.dir(t.root).unwrap();
        assert_eq!((all.size, all.files, all.folders, t.errors), (2130, 4, 3, 0));
        let big = t.kids(t.root)[0];
        assert_eq!((t.name(big), t.size(big), t.path_of(big)), ("musik", 2030, top.join("musik")));
        assert_eq!(t.biggest.iter().map(|&i| t.size(i)).collect::<Vec<_>>(), [2000, 100, 30, 0]);
        let most = &t.exts[t.ext_order[0] as usize];
        assert_eq!((most.name.as_str(), most.files, most.size), ("mp3", 2, 2030));
        let text = report(&t, t.root, 2, 1, 1);
        assert!(text.contains("2.0 KB  95.3% ###################  musik") && text.contains("… 2 weitere") && text.contains("lied.mp3"), "{text}");
    }
}
