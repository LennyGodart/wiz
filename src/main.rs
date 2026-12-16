use wiz::{human, init_pool, report, scan, Progress};

fn run(path: &str, depth: usize, k: usize, nfiles: usize, exts: usize) -> Result<String, String> {
    let prog = Progress::default();
    let t = scan(path, &prog)?;
    let mut out = report(&t, t.root, depth, k, nfiles);
    for &e in t.ext_order.iter().take(exts) {
        let e = &t.exts[e as usize];
        out += &format!("{:>10}  {:>9}  .{}\n", human(e.alloc), e.files, e.name);
    }
    Ok(out)
}

/// Jede Server-Abfrage musst du freigeben. Fragt die KI danach nach einem Unterordner, reicht das
/// vorige Ergebnis, solange es jung ist.
type Last = Option<(wiz::remote::Target, wiz::Tree, std::time::Instant)>;

fn ask(last: &mut Last, path: &str, depth: usize, k: usize, nfiles: usize, fresh: bool) -> Result<String, String> {
    let Some(to) = (if wiz::fix_drive(path).is_dir() { None } else { wiz::remote::find(path)? }) else {
        return run(path, depth, k, nfiles, 0);
    };
    let known = |(old, t, at): &(wiz::remote::Target, wiz::Tree, std::time::Instant)| -> Option<String> {
        let mut id = t.root;
        let rest = if old.path == "/" { &to.path[..] } else { to.path.strip_prefix(&old.path)? };
        if old.host != to.host || fresh || at.elapsed().as_secs() > 1800 || !(rest.is_empty() || rest.starts_with('/')) {
            return None;
        }
        for p in rest.split('/').filter(|p| !p.is_empty()) {
            id = t.kids(id).iter().copied().find(|&c| t.is_dir(c) && t.name(c) == p)?;
        }
        Some(format!("{}(gemessen vor {} min, neu messen mit fresh)\n", report(t, id, depth, k, nfiles), at.elapsed().as_secs() / 60))
    };
    if let Some(s) = last.as_ref().and_then(known) {
        return Ok(s);
    }
    let t = wiz::remote::scan(&to)?;
    let s = report(&t, t.root, depth, k, nfiles);
    *last = Some((to, t, std::time::Instant::now()));
    Ok(s)
}

/// Minimal MCP server: JSON-RPC 2.0, one message per line on stdin/stdout.
fn mcp() {
    use serde_json::{json, Value};
    use std::io::{BufRead, Write};
    let stdin = std::io::stdin();
    let mut stdout = std::io::stdout();
    let mut last: Last = None;
    for line in stdin.lock().lines() {
        let Ok(line) = line else { break };
        let line = line.trim_start_matches('\u{feff}'); // Windows pipes may prepend a BOM
        if line.trim().is_empty() {
            continue;
        }
        let msg: Value = match serde_json::from_str(line) {
            Ok(v) => v,
            Err(e) => {
                let r = json!({"jsonrpc":"2.0","id":null,"error":{"code":-32700,"message":e.to_string()}});
                let _ = writeln!(stdout, "{r}");
                let _ = stdout.flush();
                continue;
            }
        };
        let Some(id) = msg.get("id").cloned() else { continue }; // notification: no reply
        let params = msg.get("params").cloned().unwrap_or(Value::Null);
        let result: Result<Value, (i64, String)> = match msg["method"].as_str().unwrap_or("") {
            "initialize" => Ok(json!({
                "protocolVersion": params["protocolVersion"].as_str().unwrap_or("2025-06-18"),
                "capabilities": {"tools": {}},
                "serverInfo": {"name": "wiz", "version": env!("CARGO_PKG_VERSION")}
            })),
            "ping" => Ok(json!({})),
            "tools/list" => Ok(json!({"tools": [{
                "name": "scan_disk",
                "description": "Scan a folder or drive and report what takes up space: total size, folder tree sorted by size, and the biggest files. Read-only. Works on this Windows PC ('C:', 'C:\\Users') and on the Linux servers saved in Shellport, written as 'name:/path' (names as in Shellport's list_hosts, e.g. 'NAS:/volume1'). On servers it reads with sudo, so it sees everything; the person confirms that in a Shellport window, which can take a while. Scan a whole server or volume once, then ask for its subfolders: those answers come from the same scan without asking the person again.",
                "annotations": {"readOnlyHint": true},
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "path": {"type": "string", "description": "Folder or drive to scan, e.g. 'C:', 'C:\\Users' or 'NAS:/volume1'"},
                        "depth": {"type": "integer", "description": "Folder tree depth to show (default 2)"},
                        "top": {"type": "integer", "description": "Entries shown per folder (default 15)"},
                        "files": {"type": "integer", "description": "How many biggest files to list (default 20)"},
                        "fresh": {"type": "boolean", "description": "Servers only: measure again instead of using the last scan (asks the person again)"}
                    },
                    "required": ["path"]
                }
            }]})),
            "tools/call" => {
                let a = &params["arguments"];
                let n = |key: &str, def: u64| a[key].as_u64().unwrap_or(def) as usize;
                if params["name"] != "scan_disk" {
                    Err((-32602, format!("unknown tool: {}", params["name"])))
                } else {
                    match a["path"].as_str() {
                        None => Ok(json!({"content":[{"type":"text","text":"missing 'path'"}],"isError":true})),
                        Some(p) => Ok(match ask(&mut last, p, n("depth", 2), n("top", 15), n("files", 20), a["fresh"] == true) {
                            Ok(t) => json!({"content":[{"type":"text","text":t}],"isError":false}),
                            Err(e) => json!({"content":[{"type":"text","text":e}],"isError":true}),
                        }),
                    }
                }
            }
            m => Err((-32601, format!("method not found: {m}"))),
        };
        let r = match result {
            Ok(v) => json!({"jsonrpc":"2.0","id":id,"result":v}),
            Err((code, m)) => json!({"jsonrpc":"2.0","id":id,"error":{"code":code,"message":m}}),
        };
        let _ = writeln!(stdout, "{r}");
        let _ = stdout.flush();
    }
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
    let dirs: Vec<u32> = (0..t.nodes.len() as u32).filter(|&i| t.dir(i).is_some() && t.nodes[i as usize].attrs & 0x400 == 0).collect(); // ohne Verknüpfungen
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
        if !wiz::sys::list_dir(&p.to_string_lossy(), |n, a, s, al, _, _| found.push((n.to_string(), a, s, al))) {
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
        t = wiz::rescan(&t, &Progress::default())?;
        println!("Rescan {:>6.1} ms  [{}]", t.secs * 1e3, t.method);
        ms.push(t.secs * 1e3);
        if t.mark.is_none() {
            return Err("Rescan ging nicht über das Änderungsjournal".into());
        }
    }
    ms.sort_by(f64::total_cmp);
    println!("Median Rescan {:.1} ms", ms[ms.len() / 2]);
    // gleicher Zeitpunkt auf beiden Wegen: Vollscan, dann sofort noch ein Rescan des alten Stands
    let full = scan(path, &Progress::default())?;
    let t = wiz::rescan(&t, &Progress::default())?;
    let (mut bad, mut seen) = (0, 0);
    let empty = wiz::Node::default();
    for i in 0..full.nodes.len().max(t.nodes.len()) {
        let (a, b) = (t.nodes.get(i).unwrap_or(&empty), full.nodes.get(i).unwrap_or(&empty));
        if a.name == 0 && b.name == 0 {
            continue;
        }
        seen += 1;
        let same = (a.name == 0) == (b.name == 0) && (a.size, a.alloc, a.parent, a.attrs) == (b.size, b.alloc, b.parent, b.attrs) && t.arena.get(a.name) == full.arena.get(b.name);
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
  --pruefen N N zufällige Ordner mit Windows vergleichen
  --rescan N  N Rescans messen und mit einem Vollscan vergleichen (legt kurz Testdateien an)
  --mft-probe C:  nachrechnen, ob sich die Dateiliste des Laufwerks frisch ablegen lässt
  --mft-neu C:    Dateiliste frisch ablegen, damit die SSD sie schneller liest
  --mcp       MCP-Server über stdin/stdout";
#[cfg(not(windows))]
const HELP: &str = "wiz [PFAD] [-d TIEFE=2] [-k EINTRÄGE_JE_ORDNER=15] [-f GRÖSSTE_DATEIEN=20]
  --bench N   N Durchgänge messen
  --endungen N Endungen nach Platzbedarf
  --mcp       MCP-Server über stdin/stdout";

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
    let mut path = String::from(".");
    let (mut depth, mut k, mut nfiles, mut rounds, mut probes, mut exts) = (2usize, 15usize, 20usize, 0usize, 0usize, 0usize);
    let (mut again, mut moving) = (0usize, None);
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
            "--mcp" => return mcp(),
            "-h" | "--help" => {
                println!("{HELP}");
                return;
            }
            _ => path = a,
        }
    }
    let res = if let Some(dry) = moving { relocate(&path, dry) } else if again > 0 { rescans(&path, again) } else if probes > 0 { check(&path, probes) } else if rounds > 0 { bench(&path, rounds) } else { run(&path, depth, k, nfiles, exts).map(|t| print!("{t}")) };
    if let Err(e) = res {
        eprintln!("{e}");
        std::process::exit(1);
    }
}
