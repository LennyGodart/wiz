use wiz::{human, init_pool, report, scan, Progress};

fn run(path: &str, depth: usize, k: usize, nfiles: usize, exts: usize) -> Result<String, String> {
    let prog = Progress::default();
    let t = if path.ends_with(".bin") { wiz::mft::scan_image(path.as_ref(), &prog)? } else { scan(path, &prog)? };
    let mut out = report(&t, depth, k, nfiles);
    for &e in t.ext_order.iter().take(exts) {
        let e = &t.exts[e as usize];
        out += &format!("{:>10}  {:>9}  .{}\n", human(e.alloc), e.files, e.name);
    }
    Ok(out)
}

/// Minimal MCP server: JSON-RPC 2.0, one message per line on stdin/stdout.
fn mcp() {
    use serde_json::{json, Value};
    use std::io::{BufRead, Write};
    let stdin = std::io::stdin();
    let mut stdout = std::io::stdout();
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
                "description": "Scan a folder or drive (e.g. 'C:') and report what takes up space: total size, folder tree sorted by size, and the biggest files. Read-only.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "path": {"type": "string", "description": "Folder or drive to scan, e.g. 'C:' or 'C:\\Users'"},
                        "depth": {"type": "integer", "description": "Folder tree depth to show (default 2)"},
                        "top": {"type": "integer", "description": "Entries shown per folder (default 15)"},
                        "files": {"type": "integer", "description": "How many biggest files to list (default 20)"}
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
                        Some(p) => Ok(match run(p, n("depth", 2), n("top", 15), n("files", 20), 0) {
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

/// Gegenprobe: zufällige Ordner über die normale Windows-Schnittstelle auflisten und vergleichen.
fn check(path: &str, count: usize) -> Result<(), String> {
    use std::collections::HashMap;
    let t = scan(path, &Progress::default())?;
    println!("{} in {:.1} ms", t.method, t.secs * 1e3);
    let dirs: Vec<u32> = (0..t.nodes.len() as u32).filter(|&i| t.dir(i).is_some()).collect();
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
        if !wiz::sys::list_dir(&p.to_string_lossy(), |n, a, s, al, _| found.push((n.to_string(), a, s, al))) {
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
    if let Some(i) = wiz::sys::drive_info(path.chars().next().unwrap_or('C')) {
        println!("Belegt: wir {} / Windows {}", t.alloc(t.root), i.total - i.free);
    }
    Ok(())
}

fn main() {
    init_pool();
    let mut path = String::from(".");
    let (mut depth, mut k, mut nfiles, mut rounds, mut probes, mut exts) = (2usize, 15usize, 20usize, 0usize, 0usize, 0usize);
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
            "--mcp" => return mcp(),
            "-h" | "--help" => {
                println!("wiz [PFAD] [-d TIEFE=2] [-k EINTRÄGE_JE_ORDNER=15] [-f GRÖSSTE_DATEIEN=20]\n  --bench N   N Durchgänge messen\n  --endungen N Endungen nach Platzbedarf\n  --pruefen N N zufällige Ordner mit Windows vergleichen\n  --mcp       MCP-Server über stdin/stdout");
                return;
            }
            _ => path = a,
        }
    }
    let res = if probes > 0 { check(&path, probes) } else if rounds > 0 { bench(&path, rounds) } else { run(&path, depth, k, nfiles, exts).map(|t| print!("{t}")) };
    if let Err(e) = res {
        eprintln!("{e}");
        std::process::exit(1);
    }
}
