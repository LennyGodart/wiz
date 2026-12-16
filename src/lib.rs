//! wiz: zeigt, was auf der Platte Platz braucht. Schnell.
#[cfg(windows)]
pub mod disk;
#[cfg(windows)]
pub mod live;
#[cfg(windows)]
pub mod mft;
pub mod names;
#[cfg(windows)]
pub mod ntfs;
#[cfg(windows)]
pub mod relocate;
pub mod remote;
pub mod remove;
#[cfg_attr(windows, path = "windows/sys.rs")]
#[cfg_attr(not(windows), path = "linux/sys.rs")]
pub mod sys;
pub mod tree;
pub mod walk;

#[cfg(windows)]
pub use live::Mark;
pub use tree::{Metric, Node, Tree, NONE};

/// Nur NTFS führt ein Änderungsjournal, sonst liest jeder Scan alles neu.
#[cfg(not(windows))]
#[derive(Clone, Debug, Default)]
pub struct Mark;

use std::fmt::Write;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::time::Instant;

/// Zeiten je Schritt nach stderr, wenn WIZ_PROFILE gesetzt ist.
pub fn prof(label: &str, elapsed: std::time::Duration) {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    if *ON.get_or_init(|| std::env::var_os("WIZ_PROFILE").is_some()) {
        eprintln!("  {:>7.1} ms  {label}", elapsed.as_secs_f64() * 1e3);
    }
}

#[derive(Default)]
pub struct Progress {
    pub done: AtomicU64,
    /// 0 = unbekannt
    pub total: AtomicU64,
}

/// Case-insensitive match: `*` and `?` wildcards if present, else substring.
pub fn name_matches(pat: &str, name: &str) -> bool {
    let (p, s) = (pat.as_bytes(), name.as_bytes());
    if !p.iter().any(|&c| c == b'*' || c == b'?') {
        return p.is_empty() || s.windows(p.len()).any(|w| w.eq_ignore_ascii_case(p));
    }
    // classic greedy glob with backtracking on the last '*'
    // ganze Zeichen überspringen, „ë“ hat zwei Byte
    let after = |i: usize| (i + 1..s.len()).find(|&i| name.is_char_boundary(i)).unwrap_or(s.len());
    let (mut pi, mut si, mut star, mut mark) = (0, 0, None, 0);
    while si < s.len() {
        if pi < p.len() && p[pi] == b'?' {
            pi += 1;
            si = after(si);
        } else if pi < p.len() && (p[pi] != b'*' && p[pi].eq_ignore_ascii_case(&s[si])) {
            pi += 1;
            si += 1;
        } else if pi < p.len() && p[pi] == b'*' {
            star = Some(pi);
            mark = si;
            pi += 1;
        } else if let Some(st) = star {
            pi = st + 1;
            mark = after(mark);
            si = mark;
        } else {
            return false;
        }
    }
    while pi < p.len() && p[pi] == b'*' {
        pi += 1;
    }
    pi == p.len()
}

/// Einmal beim Start: tiefe Ordner brauchen beim Ordner-Scan viel Stapelspeicher.
pub fn init_pool() {
    let _ = rayon::ThreadPoolBuilder::new().stack_size(64 << 20).build_global();
}

/// „C:“ allein hieße „aktueller Ordner auf C:“, gemeint ist praktisch immer das ganze Laufwerk.
pub fn fix_drive(path: &str) -> PathBuf {
    let mut p = PathBuf::from(path.trim().trim_matches('"'));
    if cfg!(windows) && p.as_os_str().len() == 2 && p.to_string_lossy().ends_with(':') {
        p.push("\\");
    }
    p
}

/// Gespeicherte MFT statt eines Laufwerks, zum Nachstellen von Fehlern.
pub fn is_image(path: &str) -> bool {
    cfg!(windows) && path.to_lowercase().ends_with(".bin") && std::path::Path::new(path).is_file()
}

/// Auf den neuesten Stand bringen. NTFS mit Adminrechten: nur die Änderungen holen, Bruchteil einer
/// Sekunde. Geht das nicht, wird alles neu gelesen.
pub fn rescan(old: &Tree, prog: &Progress) -> Result<Tree, String> {
    #[cfg(windows)]
    let t0 = Instant::now();
    let s = old.root_path.to_string_lossy().into_owned();
    #[cfg(windows)]
    if let (Some(_), Some(letter)) = (&old.mark, s.chars().next()) {
        match mft::rescan(letter.to_ascii_uppercase(), old, t0) {
            Ok(t) => return Ok(t),
            Err(e) => prof(&format!("Vollscan nötig: {e}"), t0.elapsed()),
        }
    }
    scan(&s, prog)
}

/// Liest alles neu von der Platte.
/// Ganzes NTFS-Laufwerk + Adminrechte: MFT. Alles andere: Ordner für Ordner, Server über Shellport.
pub fn scan(path: &str, prog: &Progress) -> Result<Tree, String> {
    #[cfg(windows)]
    if is_image(path) {
        return mft::scan_image(path.as_ref(), prog);
    }
    let p = fix_drive(path);
    if !p.is_dir() {
        if let Some(to) = remote::find(path)? {
            return remote::scan(&to);
        }
        return Err(format!("Kein Ordner: {}", p.display()));
    }
    let p = std::path::absolute(&p).map_err(|e| e.to_string())?;
    let t0 = Instant::now();
    #[cfg(not(windows))]
    let note = "Ordner für Ordner".to_owned();
    #[cfg(windows)]
    let s = p.to_string_lossy().into_owned();
    #[cfg(windows)]
    let b = s.as_bytes();
    #[cfg(windows)]
    let note = if b.len() == 3 && &b[1..] == b":\\" {
        let letter = b[0].to_ascii_uppercase() as char;
        if sys::is_admin() {
            match mft::scan(letter, &p, prog, t0) {
                Ok(t) => return Ok(t),
                Err(e) => format!("Ordner für Ordner (MFT: {e})"),
            }
        } else {
            "Ordner für Ordner (ohne Adminrechte)".into()
        }
    } else {
        "Ordner für Ordner".into()
    };
    prog.done.store(0, Relaxed);
    prog.total.store(0, Relaxed);
    Ok(walk::scan(&p, prog, t0, note))
}

pub fn human(b: u64) -> String {
    const U: [&str; 6] = ["B", "KB", "MB", "GB", "TB", "PB"];
    let mut v = b as f64;
    let mut i = 0;
    while v >= 1024.0 && i < U.len() - 1 {
        v /= 1024.0;
        i += 1;
    }
    if i == 0 { format!("{b} B") } else { format!("{v:.1} {}", U[i]) }
}

fn print_tree(out: &mut String, t: &Tree, id: u32, indent: &str, depth: usize, k: usize) {
    let sep = if t.is_remote() { "/" } else { std::path::MAIN_SEPARATOR_STR };
    if depth == 0 {
        return;
    }
    let (total, kids) = (t.weight(id), t.kids(id));
    for &c in kids.iter().take(k) {
        let pct = if total == 0 { 0.0 } else { t.weight(c) as f64 * 100.0 / total as f64 };
        let bar = "#".repeat((pct / 5.0).round() as usize);
        let slash = if t.is_dir(c) { sep } else { "" };
        let _ = writeln!(out, "{indent}{:>10} {pct:5.1}% {bar:<20} {}{slash}", human(t.weight(c)), t.name(c));
        print_tree(out, t, c, &format!("{indent}  "), depth - 1, k);
    }
    if kids.len() > k {
        let _ = writeln!(out, "{indent}{:>10} … {} weitere", "", kids.len() - k);
    }
}

/// Ergebnis ab dem Ordner `from` als Text, für Kommandozeile und MCP.
pub fn report(t: &Tree, from: u32, depth: usize, k: usize, nfiles: usize) -> String {
    let mut out = String::new();
    let r = t.dir(from).copied().unwrap_or_default();
    let _ = writeln!(out, "{}  {} belegt  {} Dateien  {} Ordner  {:.3} s  {}  ({} nicht lesbar)\n", t.label(from), human(r.alloc), r.files, r.folders, t.secs, t.method, t.errors);
    print_tree(&mut out, t, from, "", depth, k);
    if nfiles > 0 {
        let _ = writeln!(out, "\nGrößte Dateien:");
        for &i in t.biggest.iter().filter(|&&i| t.is_under(i, from) && !(t.is_remote() && t.mtime(i) == 0)).take(nfiles) {
            let _ = writeln!(out, "{:>10}  {}", human(t.weight(i)), t.label(i));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn ordner_scan() {
        let dir = std::env::temp_dir().join(format!("wiz-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("a/b")).unwrap();
        fs::create_dir_all(dir.join("leer")).unwrap();
        fs::write(dir.join("root.bin"), vec![0u8; 100]).unwrap();
        fs::write(dir.join("a/x.bin"), vec![0u8; 2000]).unwrap();
        fs::write(dir.join("a/b/y.TXT"), vec![0u8; 30]).unwrap();
        fs::write(dir.join("a/b/ohne"), b"").unwrap();
        let t = scan(dir.to_str().unwrap(), &Progress::default()).unwrap();
        fs::remove_dir_all(&dir).unwrap();
        let r = t.dir(t.root).unwrap();
        assert_eq!((r.size, r.files, r.folders, t.errors), (2130, 4, 3, 0));
        let a = t.kids(t.root)[0];
        assert_eq!((t.name(a), t.size(a)), ("a", 2030));
        assert!(t.path_of(a).ends_with("a"));
        let mut t = t;
        t.metric = Metric::Size;
        t.finish();
        assert_eq!(t.biggest.iter().map(|&i| t.size(i)).collect::<Vec<_>>(), vec![2000, 100, 30, 0]);
        assert_eq!(t.exts[t.ext_order[0] as usize].name, "bin");
        assert_eq!(human(1536), "1.5 KB");
    }

    #[test]
    fn muster() {
        assert!(name_matches("*.MP4", "clip.mp4"));
        assert!(name_matches("cl?p*", "clip.mp4"));
        assert!(!name_matches("*.mp4", "clip.mp3"));
        assert!(name_matches("lip", "Clip.mp4"));
        assert!(name_matches("", "x"));
        assert!(name_matches("zo?", "Zoë") && name_matches("*?.txt", "ë.txt") && !name_matches("zo??", "Zoë"));
        assert!(name_matches("a*b*c", "aXXbYYc"));
        assert!(!name_matches("a*b*c", "aXXbYY"));
    }
}
