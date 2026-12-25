mod mcp;

use std::fmt::Write;
use std::sync::atomic::Ordering::Relaxed;
use std::time::{Duration, Instant};
use wiz::{human, init_pool, report, scan, Progress, Tree};

fn run(path: &str, depth: usize, k: usize, nfiles: usize, exts: usize) -> Result<String, String> {
    let t = read(path)?;
    let mut out = report(&t, t.root, depth, k, nfiles);
    for &e in t.ext_order.iter().take(exts) {
        let e = &t.exts[e as usize];
        out += &format!("{:>10}  {:>9}  .{}\n", human(e.alloc), e.files, e.name);
    }
    Ok(out)
}

/// Ausgeben. Hört am anderen Ende niemand mehr zu (`wiz … | head`), ist das kein Fehler.
fn show(text: &str) {
    use std::io::Write;
    let _ = std::io::stdout().write_all(text.as_bytes());
}

/// Das eingebaute `println!` bricht dann ab, womöglich mitten in einer Messung oder beim Umziehen der MFT.
macro_rules! println {
    ($($x:tt)*) => { show(&(format!($($x)*) + "\n")) };
}

fn now() -> u32 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs() as u32)
}

/// Eine längere Arbeit. Im Terminal zählt nach einer Sekunde eine Zeile mit, die danach wieder verschwindet.
fn watched<T>(what: &'static str, work: impl FnOnce(&Progress) -> T) -> T {
    use std::io::{stderr, IsTerminal, Write};
    let prog = Progress::default();
    if !stderr().is_terminal() {
        return work(&prog);
    }
    let (end, over) = std::sync::mpsc::channel::<()>();
    std::thread::scope(|s| {
        s.spawn(|| {
            let (over, start, mut wait, mut wide) = (over, Instant::now(), Duration::from_secs(1), 0);
            while over.recv_timeout(wait) == Err(std::sync::mpsc::RecvTimeoutError::Timeout) {
                let text = so_far(what, start.elapsed().as_secs(), &prog);
                let _ = write!(stderr(), "\r{text:<wide$}");
                (wait, wide) = (Duration::from_millis(250), text.chars().count());
            }
            let _ = write!(stderr(), "\r{:wide$}\r", "");
        });
        let _end = end; // auch wenn `work` abstürzt
        work(&prog)
    })
}

fn so_far(what: &str, secs: u64, prog: &Progress) -> String {
    let (done, room) = (prog.done.load(Relaxed), prog.room.load(Relaxed));
    let mut text = format!("{what} … {secs} s");
    if room > 0 {
        let _ = write!(text, ", {done} Einträge, {}", human(room));
    }
    if let Some(part) = prog.share() {
        let _ = write!(text, ", {:.0} %", part * 100.0);
    }
    text
}

fn read(path: &str) -> Result<Tree, String> {
    watched("Lese", |prog| scan(path, prog))
}

/// Bekannte Platzfresser, gelöscht wird nichts.
fn tidy(path: &str, most: usize) -> Result<String, String> {
    let (t, mut out) = (read(path)?, String::new());
    let start = std::time::Instant::now();
    let groups = wiz::clean::find(&t, now());
    wiz::prof("Aufräumen gesucht", start.elapsed());
    if groups.is_empty() {
        out += "Nichts gefunden, was meistens weg kann\n";
    }
    for g in &groups {
        let _ = writeln!(out, "{:>10}  {}\n            {}", human(g.sum), g.name, g.text(human));
        for &i in g.ids.iter().take(most) {
            let _ = writeln!(out, "{:>22}  {}", human(t.alloc(i)), wiz::clean::origin(&t, i).map_or_else(|| t.label(i), |o| o.0));
        }
        if g.ids.len() > most {
            let _ = writeln!(out, "{:>22}  … {} weitere", "", g.ids.len() - most);
        }
    }
    if groups.len() > 1 {
        let _ = writeln!(out, "{:>10}  davon kann meistens weg", human(wiz::clean::total(&groups)));
    }
    let games = wiz::games::list(&t, t.root, wiz::games::LEAST, most);
    if !games.is_empty() {
        let _ = write!(out, "\n{games}");
    }
    Ok(out)
}

/// Dasselbe wie das Suchfeld im Fenster.
fn seek(path: &str, text: &str, most: usize) -> Result<String, String> {
    let (t, mut out) = (read(path)?, String::new());
    let mut want = wiz::search::Wanted::read(text, now());
    // mit Namen geht es auch um Ordner, die zuerst
    for dirs in [true, false] {
        if dirs && !want.dirs {
            continue;
        }
        want.dirs = dirs;
        let start = std::time::Instant::now();
        let found = wiz::search::find(&t, t.root, &want, most);
        wiz::prof("Gesucht", start.elapsed());
        // eine Null nur, wenn es gar nichts gibt
        if found.count == 0 && (dirs || !out.is_empty()) {
            continue;
        }
        let what = match (dirs, found.count) {
            (true, 1) => "Ordner",
            (true, _) => "Ordnern",
            (false, 1) => "Datei",
            (false, _) => "Dateien",
        };
        let _ = writeln!(out, "{:>10}  in {} {what}", human(found.sum), found.count);
        for &i in &found.ids {
            let _ = writeln!(out, "{:>22}  {}", human(t.weight(i)), wiz::clean::origin(&t, i).map_or_else(|| t.label(i), |o| o.0 + " (im Papierkorb)"));
        }
        if found.count > found.ids.len() {
            let _ = writeln!(out, "{:>22}  … {} weitere, mehr mit -k", "", found.count - found.ids.len());
        }
    }
    Ok(out)
}

/// Dateien mit gleichem Inhalt, gelöscht wird nichts.
fn twins(path: &str, most: usize) -> Result<String, String> {
    let (t, mut out) = (read(path)?, String::new());
    let start = std::time::Instant::now();
    let search = wiz::twins::Search::new(&t, t.root, now());
    wiz::prof("Doppelte: Vorauswahl", start.elapsed());
    let found = watched("Vergleiche", |prog| {
        let found = search.run(prog);
        wiz::prof(&format!("Doppelte: {} verglichen", human(prog.total.load(Relaxed))), start.elapsed());
        found
    })?;
    if found.sets.is_empty() && found.archives.is_empty() {
        out += "Keine doppelten Dateien ab 1 MB\n";
        if found.skipped > 0 {
            let _ = writeln!(out, "{} Dateien waren nicht lesbar", found.skipped);
        }
        return Ok(out);
    }
    out += &wiz::twins::list(&t, &found, most);
    let _ = writeln!(out, "{:>10}  doppelt in {} Gruppen, {} Dateien nicht lesbar", human(found.sets.iter().map(|s| s.spare()).sum()), found.sets.len(), found.skipped);
    Ok(out)
}

/// Mehrere Durchgänge messen, jeder liest alles neu.
fn bench(path: &str, rounds: usize) -> Result<(), String> {
    let mut t = Vec::new();
    for i in 1..=rounds {
        let s = scan(path, &Progress::default())?;
        let r = s.dir(s.root).copied().unwrap_or_default();
        println!("Runde {i}: {:>7.1} ms  {} Dateien, {} Ordner, {} Byte  [{}]", s.secs * 1e3, r.files, r.folders, r.size, s.method);
        t.push(s.secs * 1e3);
    }
    t.sort_by(f64::total_cmp);
    println!("Median {:.1} ms, bester {:.1} ms", t[t.len() / 2], t[0]);
    Ok(())
}

#[cfg(windows)]
/// Gegenprobe: zufällige Ordner über die normale Windows-Schnittstelle auflisten und vergleichen.
fn check(path: &str, count: usize) -> Result<(), String> {
    use std::collections::HashMap;
    let t = scan(path, &Progress::default())?;
    println!("{} in {:.1} ms", t.method, t.secs * 1e3);
    let dirs: Vec<u32> = (0..t.nodes.len() as u32).filter(|&i| t.dir(i).is_some() && t.nodes[i as usize].tag & wiz::LINK == 0).collect(); // ohne Verknüpfungen
    let mut seed = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(1, |d| d.as_nanos() as u64) | 1;
    let (mut same, mut size_bad, mut alloc_bad, mut missing, mut links, mut extra, mut locked, mut seen) = (0u64, 0u64, 0u64, 0u64, 0u64, 0u64, 0u64, 0u64);
    for _ in 0..count {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        let d = dirs[(seed % dirs.len() as u64) as usize];
        let p = t.path_of(d);
        let mut ours: HashMap<String, u32> = t.kids(d).iter().map(|&k| (t.name(k).to_string(), k)).collect();
        let mut found = Vec::new();
        if !wiz::sys::list_dir(&p.to_string_lossy(), false, |e| found.push((e.name.to_string(), e.attrs, e.size, e.alloc))).0 {
            locked += 1;
            continue;
        }
        seen += 1;
        for (n, a, mut s, mut al) in found {
            let full = p.join(&n);
            let Some(k) = ours.remove(&n) else {
                // zweiter Name derselben Datei (Hardlink): zählen wir absichtlich nur einmal
                if wiz::sys::link_count(&full.to_string_lossy()).is_some_and(|c| c > 1) { links += 1 } else {
                    missing += 1;
                    if missing <= 10 { println!("  fehlt: {}", full.display()) }
                }
                continue;
            };
            if a & 0x10 != 0 {
                same += 1;
                continue;
            }
            if s != t.size(k) || al != t.nodes[k as usize].alloc {
                // Ordnerlisten sind bei offenen Dateien veraltet: direkt an der Datei nachfragen
                if let Some((s2, a2)) = wiz::sys::file_size(&full.to_string_lossy()) {
                    (s, al) = (s2, a2);
                }
            }
            if s != t.size(k) {
                size_bad += 1;
                if size_bad <= 10 { println!("  Größe: {} wir {} / Windows {}", full.display(), t.size(k), s) }
            } else {
                same += 1;
                // Winzige Dateien liegen in der MFT selbst: belegen keinen eigenen Platz, Windows nennt trotzdem ein paar Byte
                if al != t.nodes[k as usize].alloc && !(t.nodes[k as usize].alloc == 0 && al < 1024) {
                    alloc_bad += 1;
                    if alloc_bad <= 10 { println!("  belegt: {} wir {} / Windows {}", full.display(), t.nodes[k as usize].alloc, al) }
                }
            }
        }
        for (n, _) in ours {
            extra += 1;
            if extra <= 10 { println!("  zu viel: {}", p.join(n).display()) }
        }
    }
    println!("{seen} Ordner geprüft ({locked} gesperrt): {same} gleich, {size_bad} falsche Größe, {alloc_bad} anderer belegter Platz, {missing} fehlen, {extra} zu viel, {links} weitere Hardlink-Namen");
    if let Some(i) = wiz::sys::drive_info(&t.root_path.to_string_lossy()) {
        println!("Belegt: wir {} / Windows {}", t.alloc(t.root), i.total - i.free);
    }
    Ok(())
}

#[cfg(windows)]
/// Rescan messen und danach gegen einen Vollscan prüfen. `churn` ändert dazwischen Dateien.
fn rescans(path: &str, rounds: usize) -> Result<(), String> {
    let mut t = scan(path, &Progress::default())?;
    println!("Vollscan {:.1} ms  [{}]", t.secs * 1e3, t.method);
    let dir = wiz::fix_drive(path).join(format!("wiz-probe-{}", std::process::id()));
    let mut held = Vec::new();
    let mut ms = Vec::new();
    for i in 0..rounds {
        // anlegen, vergrößern, umbenennen, löschen, offen halten
        let d = dir.join(format!("r{i}"));
        std::fs::create_dir_all(&d).map_err(|e| e.to_string())?;
        for j in 0..40 {
            let _ = std::fs::write(d.join(format!("datei{j}.bin")), vec![7u8; 1 + j * 3000]);
        }
        let _ = std::fs::rename(d.join("datei1.bin"), d.join("umbenannt mit längerem Namen.txt"));
        let _ = std::fs::remove_file(d.join("datei2.bin"));
        if i > 0 {
            let _ = std::fs::rename(dir.join(format!("r{}", i - 1)).join("datei3.bin"), d.join("verschoben.bin"));
        }
        if let Ok(f) = std::fs::File::create(d.join("offen.log")) {
            held.push(f);
        }
        for f in &mut held {
            let _ = std::io::Write::write_all(f, &[1u8; 50_000]);
        }
        t.update(wiz::news(&t, &Progress::default())?);
        println!("Rescan {:>6.1} ms  [{}]", t.secs * 1e3, t.method);
        ms.push(t.secs * 1e3);
        if !t.follows {
            return Err("Rescan ging nicht über das Änderungsjournal".into());
        }
    }
    ms.sort_by(f64::total_cmp);
    println!("Median Rescan {:.1} ms", ms[ms.len() / 2]);
    // gleicher Zeitpunkt auf beiden Wegen: Vollscan, dann sofort noch ein Rescan des alten Stands
    let full = scan(path, &Progress::default())?;
    t.update(wiz::news(&t, &Progress::default())?);
    if t.trail.is_some() {
        // ohne Adminrechte sind die Nummern jedes Mal andere: nach Pfaden vergleichen
        let list = |t: &wiz::Tree| -> std::collections::HashMap<String, (u64, u64)> {
            (0..t.nodes.len() as u32).filter(|&i| t.exists(i)).map(|i| (t.label(i), (t.nodes[i as usize].size, t.nodes[i as usize].alloc))).collect()
        };
        let (a, b) = (list(&t), list(&full));
        let bad: Vec<_> = a.iter().filter(|(p, x)| b.get(*p) != Some(x)).chain(b.iter().filter(|(p, _)| !a.contains_key(*p))).collect();
        for (p, _) in bad.iter().take(12) {
            println!("  anders: {p} | Rescan {:?} / Vollscan {:?}", a.get(*p), b.get(*p));
        }
        println!("Vergleich Rescan gegen Vollscan: {} Einträge, {} verschieden", b.len(), bad.len());
        drop(held);
        return std::fs::remove_dir_all(&dir).map_err(|e| e.to_string());
    }
    let (mut bad, mut seen) = (0, 0);
    let empty = wiz::Node::default();
    for i in 0..full.nodes.len().max(t.nodes.len()) {
        let (a, b) = (t.nodes.get(i).unwrap_or(&empty), full.nodes.get(i).unwrap_or(&empty));
        if a.name == 0 && b.name == 0 {
            continue;
        }
        seen += 1;
        let same = (a.name == 0) == (b.name == 0) && (a.size, a.alloc, a.parent, a.flags()) == (b.size, b.alloc, b.parent, b.flags()) && t.arena.get(a.name) == full.arena.get(b.name);
        if !same {
            bad += 1;
            if bad <= 12 {
                println!("  anders: {} | Rescan {} / Vollscan {} Byte", if a.name != 0 { t.path_of(i as u32) } else { full.path_of(i as u32) }.display(), a.size, b.size);
            }
        }
    }
    println!("Vergleich Rescan gegen Vollscan: {seen} Einträge, {bad} verschieden");
    drop(held);
    std::fs::remove_dir_all(&dir).map_err(|e| e.to_string())
}

#[cfg(windows)]
/// MFT frisch ablegen (oder mit `dry` nur nachrechnen).
fn relocate(path: &str, dry: bool) -> Result<(), String> {
    let letter = path.chars().next().filter(|c| c.is_ascii_alphabetic() && path[1..].trim_end_matches('\\') == ":").ok_or("bitte ein Laufwerk angeben, z. B. C:")?;
    let t = std::time::Instant::now();
    let r = wiz::relocate::mft(letter.to_ascii_uppercase(), dry, |s| println!("{s}"))?;
    println!("{} MB umgezogen in {:.1} s, Stücke vorher {}, nachher {}", (r.moved * r.cluster) >> 20, t.elapsed().as_secs_f64(), r.before.len(), r.after.len());
    Ok(())
}

#[cfg(windows)]
const HELP: &str = "wiz [PFAD | SERVER:/PFAD] [-d TIEFE=2] [-k EINTRÄGE_JE_ORDNER=15] [-f GRÖSSTE_DATEIEN=20]
  --bench N   N Durchgänge messen
  --endungen N Endungen nach Platzbedarf
  --aufraeumen  zeigen, was sich meistens löschen lässt
  --doppelte   Dateien mit gleichem Inhalt suchen (ab 1 MB)
  --suche \"TEXT\"  wie im Suchfeld: Name, Größe, Alter, zum Beispiel \"*.mp4 >1 GB\" oder \"node_modules\"
  --pruefen N N zufällige Ordner mit Windows vergleichen
  --rescan N  N Rescans messen und mit einem Vollscan vergleichen (legt kurz Testdateien an)
  --mft-probe C:  nachrechnen, ob sich die Dateiliste des Laufwerks frisch ablegen lässt
  --mft-neu C:    Dateiliste frisch ablegen, damit die SSD sie schneller liest
  --mcp       MCP-Server über stdin/stdout
  --shellport-plugin  den Plugin-Ordner für Shellport schreiben und seinen Pfad zeigen
  --version   welche Version das ist";
#[cfg(not(windows))]
const HELP: &str = "wiz [PFAD] [-d TIEFE=2] [-k EINTRÄGE_JE_ORDNER=15] [-f GRÖSSTE_DATEIEN=20]
  --bench N   N Durchgänge messen
  --endungen N Endungen nach Platzbedarf
  --aufraeumen  zeigen, was sich meistens löschen lässt
  --doppelte   Dateien mit gleichem Inhalt suchen (ab 1 MB)
  --suche \"TEXT\"  wie im Suchfeld: Name, Größe, Alter, zum Beispiel \"*.mp4 >1 GB\" oder \"node_modules\"
  --mcp       MCP-Server über stdin/stdout
  --version   welche Version das ist";

// Dateiliste und Änderungsjournal gibt es nur bei NTFS unter Windows
#[cfg(not(windows))]
fn check(_: &str, _: usize) -> Result<(), String> {
    Err("--pruefen geht nur unter Windows".into())
}
#[cfg(not(windows))]
fn rescans(_: &str, _: usize) -> Result<(), String> {
    Err("--rescan geht nur unter Windows".into())
}
#[cfg(not(windows))]
fn relocate(_: &str, _: bool) -> Result<(), String> {
    Err("das geht nur unter Windows".into())
}

fn main() {
    init_pool();
    let mut place: Option<String> = None;
    let (mut depth, mut k, mut nfiles, mut rounds, mut probes, mut exts) = (2usize, 15usize, 20usize, 0usize, 0usize, 0usize);
    let (mut again, mut moving) = (0usize, None);
    let mut special: Option<fn(&str, usize) -> Result<String, String>> = None;
    let mut wanted = None;
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        let mut num = |flag: &str| -> usize {
            args.next().and_then(|v| v.parse().ok()).unwrap_or_else(|| {
                eprintln!("{flag} braucht eine Zahl");
                std::process::exit(2)
            })
        };
        match a.as_str() {
            "-d" | "--depth" => depth = num("--depth"),
            "-k" | "--top" => k = num("--top"),
            "-f" | "--files" => nfiles = num("--files"),
            "--endungen" => exts = num("--endungen"),
            "--pruefen" => probes = num("--pruefen"),
            "--bench" => rounds = num("--bench"),
            "--rescan" => again = num("--rescan"),
            "--mft-neu" => moving = Some(false),
            "--mft-probe" => moving = Some(true),
            "--aufraeumen" => special = Some(tidy),
            "--doppelte" => special = Some(twins),
            "--suche" => {
                wanted = args.next().filter(|w| !w.trim().is_empty());
                if wanted.is_none() {
                    eprintln!("--suche braucht einen Text, zum Beispiel --suche \"*.mp4 >1 GB\"");
                    std::process::exit(2);
                }
            }
            "--mcp" => return mcp::serve(),
            // nur für das Auto-Update, siehe src/install.rs
            #[cfg(windows)]
            "--update-install" => {
                let (msi, version, pid) = (args.next().unwrap_or_default(), args.next().unwrap_or_default(), args.next().and_then(|p| p.parse().ok()).unwrap_or(0));
                if let Err(why) = wiz::update::stage(std::path::Path::new(&msi), &version, pid) {
                    eprintln!("{why}");
                    std::process::exit(1);
                }
                return;
            }
            #[cfg(windows)]
            "--update-run" => {
                let (version, pid) = (args.next().unwrap_or_default(), args.next().and_then(|p| p.parse().ok()).unwrap_or(0));
                return wiz::update::run_helper(&version, pid);
            }
            // so ruft Shellport wiz als Plugin auf
            "--shellport" => {
                match wiz::remote::handle() {
                    Ok(text) => show(&text),
                    Err(why) => {
                        eprintln!("{why}");
                        std::process::exit(1);
                    }
                }
                return;
            }
            "--shellport-plugin" => {
                match wiz::remote::write_plugin() {
                    Ok(dir) => println!("{}", dir.display()),
                    Err(why) => {
                        eprintln!("{why}");
                        std::process::exit(1);
                    }
                }
                return;
            }
            "-h" | "--help" | "--hilfe" | "/?" => return show(&format!("{HELP}\n")),
            "-V" | "--version" => return show(concat!("wiz ", env!("CARGO_PKG_VERSION"), "\n")),
            _ if a.starts_with('-') && !std::path::Path::new(&a).exists() => {
                eprintln!("{a} kennt wiz nicht. Alles, was geht, zeigt wiz --help");
                std::process::exit(2);
            }
            _ if place.is_some() => {
                eprintln!("Nur ein Ordner auf einmal. Steht im Pfad ein Leerzeichen, gehört er in Anführungszeichen");
                std::process::exit(2);
            }
            _ => place = Some(a),
        }
    }
    let path = place.unwrap_or(".".into());
    let res = if let Some(w) = wanted { seek(&path, &w, k).map(|t| show(&t)) } else if let Some(f) = special { f(&path, k).map(|t| show(&t)) } else if let Some(dry) = moving { relocate(&path, dry) } else if again > 0 { rescans(&path, again) } else if probes > 0 { check(&path, probes) } else if rounds > 0 { bench(&path, rounds) } else { run(&path, depth, k, nfiles, exts).map(|t| show(&t)) };
    if let Err(e) = res {
        eprintln!("{e}");
        std::process::exit(1);
    }
}
