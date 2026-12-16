//! Linux-Server ansehen, über ein Plugin für Shellport: das kennt die Server, meldet sich an, fragt
//! um Erlaubnis und behält das Passwort für sich. Auf dem Server läuft nur `shellport/scan.sh`, das
//! liest und nichts verändert; installiert wird dort nichts.
use crate::names::{Arena, ExtCache, ExtTable, NameWriter};
use crate::tree::{Node, Tree, DIR};
use crate::Progress;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::io::Read;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

const SCRIPT: &str = include_str!("shellport/scan.sh");
/// Ab dieser Version kennt Shellport Plugins.
const NEEDED: (u32, u32) = (2, 3);
/// So beginnt der Fehler, wenn das Plugin noch nicht eingerichtet ist. Dahinter steht sein Ordner.
pub const SETUP: &str = "In Shellport fehlt noch das wiz-Plugin. Dort unter Einstellungen, Plugins diesen Ordner hinzufügen: ";

/// Ein Ordner auf einem Server aus Shellport.
#[derive(Clone, Debug, PartialEq)]
pub struct Target {
    pub host: String,
    pub path: String,
}

impl Target {
    pub fn label(&self) -> String {
        format!("{}:{}", self.host, self.path)
    }
}

struct Answer {
    code: i32,
    out: Vec<u8>,
    err: String,
}

/// Shellport als Hilfsprogramm starten. „Stoppen“ beendet es und damit die Verbindung.
fn shellport(args: &[&str], prog: &Progress) -> Result<Answer, String> {
    let exe = PathBuf::from(std::env::var_os("LOCALAPPDATA").unwrap_or_default()).join(r"Programs\Shellport\Shellport.exe");
    if !exe.is_file() {
        return Err("Für Server wird Shellport gebraucht, es ist nicht installiert".into());
    }
    let mut cmd = Command::new(exe);
    #[cfg(windows)]
    std::os::windows::process::CommandExt::creation_flags(&mut cmd, 0x0800_0000); // kein Konsolenfenster
    run(cmd.args(args), prog).map_err(|e| format!("Shellport: {e}"))
}

fn run(cmd: &mut Command, prog: &Progress) -> Result<Answer, String> {
    let mut child = cmd.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().map_err(|e| e.to_string())?;
    fn all(mut from: impl Read) -> Vec<u8> {
        let mut v = Vec::new();
        let _ = from.read_to_end(&mut v);
        v
    }
    let (out, err) = (child.stdout.take().unwrap(), child.stderr.take().unwrap());
    std::thread::scope(|s| {
        let (out, err) = (s.spawn(|| all(out)), s.spawn(|| all(err)));
        let code = loop {
            match child.try_wait() {
                Ok(Some(code)) => break code.code().unwrap_or(-1),
                Ok(None) if prog.go_on().is_ok() => std::thread::sleep(Duration::from_millis(10)),
                _ => {
                    let _ = child.kill();
                    let _ = child.wait();
                    break -1;
                }
            }
        };
        prog.go_on()?;
        let text = |v: Vec<u8>| String::from_utf8_lossy(&v).into_owned();
        Ok(Answer { code, out: out.join().unwrap_or_default(), err: text(err.join().unwrap_or_default()) })
    })
}

/// „Shellport 2.3.0“ -> (2, 3)
fn version(text: &str) -> Option<(u32, u32)> {
    let mut n = text.split_whitespace().nth(1)?.split('.').map(|n| n.parse().ok());
    Some((n.next()??, n.next()??))
}

/// Eine ältere Fassung versteht die Aufrufe unten nicht und würde stattdessen ihr Fenster öffnen.
fn ready() -> Result<(), String> {
    let a = shellport(&["--version"], &Progress::default())?;
    let text = String::from_utf8_lossy(&a.out);
    match version(&text) {
        Some(v) if v >= NEEDED => Ok(()),
        _ => Err(format!("Für Server braucht wiz Shellport {}.{} oder neuer, installiert ist: {}", NEEDED.0, NEEDED.1, text.trim())),
    }
}

/// Meint der Text einen Server? Es reicht, ihn zu nennen: `nas`, `NAS:/volume1`, `was liegt auf dem nas in /volume1`.
pub fn find(text: &str) -> Result<Option<Target>, String> {
    // Windows-Pfade brauchen kein Shellport, und unter Linux gibt es die Server-Ansicht nicht
    if cfg!(not(windows)) || text.contains('\\') || text.trim().is_empty() || text.as_bytes().get(1) == Some(&b':') {
        return Ok(None);
    }
    ready()?;
    let a = shellport(&["--hosts-json"], &Progress::default())?;
    if a.code != 0 {
        return Err(format!("Shellport: {}", a.err.trim()));
    }
    let v: Value = serde_json::from_slice(&a.out).map_err(|e| format!("Shellport: {e}"))?;
    let hosts: Vec<String> = v.as_array().into_iter().flatten().filter_map(|h| Some(h["name"].as_str()?.to_owned())).collect();
    Ok(pick(text, &hosts))
}

fn pick(text: &str, hosts: &[String]) -> Option<Target> {
    let low = text.to_lowercase();
    let word = |c: Option<char>| c.is_some_and(|c| c.is_alphanumeric());
    // längster Name zuerst: „NUT Server 2“ vor „NUT Server“
    let (end, host) = hosts
        .iter()
        .filter_map(|h| {
            let n = h.to_lowercase();
            let at = low.match_indices(&n).map(|m| m.0).find(|&a| !word(low[..a].chars().next_back()) && !word(low[a + n.len()..].chars().next()))?;
            Some((at + n.len(), h))
        })
        .max_by_key(|(_, h)| h.len())?;
    // der Pfad: direkt hinter dem Namen bis zum Schluss, sonst das erste Wort mit / am Anfang
    let rest = if low.len() == text.len() { text.get(end..) } else { None }.unwrap_or("").trim_start_matches(':').trim();
    let path = if rest.starts_with('/') { rest } else { text.split_whitespace().find(|w| w.starts_with('/')).unwrap_or("/") };
    let path = path.trim_end_matches('/');
    Some(Target { host: host.clone(), path: if path.is_empty() { "/".into() } else { path.into() } })
}

/// Was Shellport über das Plugin wissen muss. Die Pfade gelten für dieses wiz.
fn manifest(wiz: Option<&str>, gui: Option<&str>) -> Value {
    let number = |name: &str, usual: u32, max: u32, about: &str| json!({"name": name, "type": "integer", "default": usual, "min": 0, "max": max, "local": true, "description": about});
    let mut scan = json!({
        "id": "scan",
        "title": "Speicherplatz anzeigen",
        "description": "Report what takes up space in a folder on a host: total size, folder tree sorted by size, and the biggest files. Read-only.",
        "script": "scan.sh",
        "sudo": true,
        "read_only": true,
        "timeout_seconds": 1800,
        "max_output_mb": 64,
        "params": [
            {"name": "path", "type": "path", "default": "/", "description": "Folder to measure"},
            number("depth", 2, 8, "Folder tree depth to show"),
            number("top", 15, 200, "Entries shown per folder"),
            number("files", 20, 500, "How many biggest files to list"),
        ],
    });
    if let Some(exe) = wiz {
        scan["handler"] = json!([exe, "--shellport"]);
    }
    if let Some(exe) = gui {
        scan["open"] = json!([exe, "{host}:{path}"]);
    }
    json!({
        "id": "wiz",
        "name": "wiz (Speicherplatz)",
        "version": "1.0", // nur erhöhen, wenn sich Skript oder Felder ändern: Shellport hat eine Kopie
        "description": "Zeigt, was auf dem Server Platz braucht. Liest nur Namen und Größen.",
        "actions": [scan],
    })
}

/// Den Ordner schreiben, den man in Shellport auswählt.
pub fn write_plugin() -> Result<PathBuf, String> {
    let dir = PathBuf::from(std::env::var_os("LOCALAPPDATA").ok_or("LOCALAPPDATA fehlt")?).join(r"wiz\Shellport-Plugin");
    let here = std::env::current_exe().map_err(|e| e.to_string())?;
    let beside = |name: &str| Some(here.with_file_name(name)).filter(|p| p.is_file()).map(|p| p.to_string_lossy().into_owned());
    let json = serde_json::to_string_pretty(&manifest(beside("wiz.exe").as_deref(), beside("wizgui.exe").as_deref())).unwrap_or_default();
    std::fs::create_dir_all(&dir)
        .and_then(|()| std::fs::write(dir.join("plugin.json"), json))
        .and_then(|()| std::fs::write(dir.join("scan.sh"), SCRIPT.replace('\r', "")))
        .map_err(|e| format!("{}: {e}", dir.display()))?;
    Ok(dir)
}

/// Auspacken, so weit es reicht. Eine angefangene letzte Zeile zählt nicht.
fn unpack(data: &[u8]) -> String {
    let mut out = Vec::new();
    let _ = flate2::read::GzDecoder::new(data).read_to_end(&mut out);
    out.truncate(out.iter().rposition(|&c| c == b'\n').map_or(0, |i| i + 1));
    String::from_utf8_lossy(&out).into_owned()
}

/// Baum aus den Zeilen des Servers. Was abgeschnitten wurde, steht je Ordner als ein Posten da.
fn build(text: &str, root: &str) -> Option<Tree> {
    let (arena, table) = (Arena::new(), ExtTable::default());
    let (mut w, mut ec) = (NameWriter::new(&arena), ExtCache::new(&table, &arena));
    let mut nodes: Vec<Node> = Vec::new();
    // je Ordner: was laut Server drin ist und noch keinem Eintrag zugeordnet wurde
    let mut left: Vec<[i64; 4]> = Vec::new();
    let mut counts = Vec::new();
    let mut ids = HashMap::new();
    for line in text.lines() {
        let (nums, name) = line.split_once(" /")?;
        let f: Vec<&str> = nums.split(' ').collect();
        let n = |i: usize| f.get(i)?.parse::<i64>().ok();
        let (sum, own, size, files, folders) = (n(0)? * 512, n(4)? * 512, n(5)?, n(6)?, n(7)?);
        let dir = *f.get(3)? == "d";
        let id = nodes.len() as u32;
        let parent = if id == 0 { 0 } else { *ids.get(&n(2)?)? };
        if id > 0 {
            for (l, x) in left[parent as usize].iter_mut().zip([sum, size, files, folders + dir as i64]) {
                *l -= x;
            }
        }
        if dir {
            ids.insert(n(1)?, id);
        }
        left.push(if dir { [sum - own, size, files, folders] } else { [0; 4] });
        counts.push((files as u32, folders as u32));
        let st = w.push_str(if name.is_empty() { "/" } else { name });
        nodes.push(Node {
            size: if dir { 0 } else { size as u64 },
            alloc: own as u64,
            parent,
            name: st.at,
            mtime: n(8)?.clamp(0, u32::MAX as i64) as u32,
            attrs: if dir { DIR } else { 0 },
            ext: if dir { 0 } else { ec.id(st) },
            short: 0,
        });
    }
    if !nodes.first()?.is_dir() {
        return None;
    }
    for (i, l) in left.iter().enumerate().filter(|(_, l)| l[0] > 0 || l[1] > 0) {
        let st = w.push_str(&format!("({} kleinere Dateien)", l[2]));
        counts.push((l[2] as u32, 0));
        nodes.push(Node { size: l[1].max(0) as u64, alloc: l[0].max(0) as u64, parent: i as u32, name: st.at, ..Default::default() });
    }
    let mut t = Tree::new(nodes, arena, table, 0, root.into());
    t.counts = Some(counts);
    t.finish();
    Some(t)
}

/// Warum es nicht ging, in einem Satz.
fn refused(host: &str, a: &Answer) -> String {
    let why = a.err.trim();
    let has = |s: &str| why.contains(s);
    if has("there is no plugin") || has("is not set up") {
        return match write_plugin() {
            Ok(dir) => format!("{SETUP}{}", dir.display()),
            Err(e) => e,
        };
    }
    let text = match a.code {
        3 if has("declined") => "nicht freigegeben",
        4 => "antwortet nicht",
        5 if has("nobody answered") => "keine Freigabe, Shellport wartet 2 Minuten auf dein Ja",
        5 => "nach 30 Minuten noch nicht fertig, bitte einen kleineren Ordner nehmen",
        _ if has("unrecognized: -") => "dieses Gerät hat nur ein abgespecktes Linux, damit geht es nicht",
        _ if why.is_empty() || has("No such file") => "dort liegt kein solcher Ordner",
        _ => why.lines().last().unwrap_or_default(),
    };
    format!("{host}: {text}")
}

pub fn scan(to: &Target, prog: &Progress) -> Result<Tree, String> {
    let t0 = Instant::now();
    let a = shellport(&["--plugin-run", "wiz", "scan", "--host", &to.host, "--param", &format!("path={}", to.path), "--raw"], prog)?;
    let mut t = read(&a.out, &a.err, to).ok_or_else(|| refused(&to.host, &a))?;
    t.secs = t0.elapsed().as_secs_f64();
    Ok(t)
}

/// Antwort des Skripts -> Baum.
fn read(out: &[u8], errs: &str, to: &Target) -> Option<Tree> {
    let mut t = build(&unpack(out), &to.label())?;
    // zwischendurch Gelöschtes ist kein Fehler
    let bad: Vec<&str> = errs.lines().filter(|l| !l.trim().is_empty() && !l.contains("No such file")).collect();
    t.errors = bad.len() as u64;
    t.method = format!("{} über Shellport", to.host);
    if let Some(b) = bad.first() {
        t.method += &format!(", nicht alles lesbar: {b}");
    }
    Some(t)
}

/// Als Programm des Plugins: Shellport reicht die Antwort des Servers durch, heraus kommt der Bericht.
pub fn handle() -> Result<String, String> {
    let var = |name: &str| std::env::var(format!("SHELLPORT_{name}")).unwrap_or_default();
    let number = |name: &str, usual: usize| var(name).parse().unwrap_or(usual);
    let mut out = Vec::new();
    std::io::stdin().lock().read_to_end(&mut out).map_err(|e| e.to_string())?;
    let err = std::fs::read(var("STDERR")).map(|b| String::from_utf8_lossy(&b).into_owned()).unwrap_or_default();
    let to = Target { host: var("HOST"), path: var("PARAM_PATH") };
    let a = Answer { code: number("EXIT", 1) as i32, out, err };
    let t = read(&a.out, &a.err, &to).ok_or_else(|| refused(&to.host, &a))?;
    Ok(crate::report(&t, t.root, number("PARAM_DEPTH", 2), number("PARAM_TOP", 15), number("PARAM_FILES", 20)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn server_im_text_finden() {
        let hosts = ["NAS", "NUT Server", "NUT Server 2", "Gateway MAX"].map(String::from);
        let p = |t: &str| pick(t, &hosts).map(|t| t.label());
        assert_eq!(p("nas").as_deref(), Some("NAS:/"));
        assert_eq!(p("NAS:/volume1/Meine Filme/").as_deref(), Some("NAS:/volume1/Meine Filme"));
        assert_eq!(p("was braucht auf dem nas in /volume2 Platz?").as_deref(), Some("NAS:/volume2"));
        assert_eq!(p("zeig /var vom nut server 2").as_deref(), Some("NUT Server 2:/var"));
        assert_eq!(p("nut server:/").as_deref(), Some("NUT Server:/"));
        assert_eq!(p("gateway max").as_deref(), Some("Gateway MAX:/"));
        assert_eq!(p("Ananas"), None);
        assert_eq!(p("unbekannt:/x"), None);
        assert_eq!(find(r"C:\nas").unwrap(), None);
        assert_eq!(find("c:/nas").unwrap(), None);
    }

    #[test]
    fn plugin_passt_zu_shellport() {
        assert_eq!(version("Shellport 2.3.0\r\n"), Some((2, 3)));
        assert!(version("Shellport 2.10.1").unwrap() > NEEDED && version("Shellport 2.2.1").unwrap() < NEEDED && version("").is_none());
        let m = manifest(Some(r"C:\wiz\wiz.exe"), None);
        let scan = &m["actions"][0];
        assert_eq!((&m["id"], &scan["id"], &scan["handler"][1]), (&json!("wiz"), &json!("scan"), &json!("--shellport")));
        assert!(scan["open"].is_null());
        // nur der Ordner geht an den Server, als einziges Argument
        let sent: Vec<_> = scan["params"].as_array().unwrap().iter().filter(|p| p["local"] != true).collect();
        assert!(sent.len() == 1 && sent[0]["name"] == "path");
        assert!(SCRIPT.len() < 96 * 1024 && SCRIPT.contains("find \"$1\"") && !SCRIPT.contains('\r'));
    }

    #[test]
    fn gruende() {
        let a = |code, err: &str| refused("NAS", &Answer { code, out: vec![], err: err.into() });
        assert_eq!(a(3, "The person declined to run this plugin."), "NAS: nicht freigegeben");
        assert_eq!(a(4, "x"), "NAS: antwortet nicht");
        assert!(a(5, "Time ran out: nobody answered").contains("dein Ja") && a(5, "Time ran out: the plugin").contains("30 Minuten"));
        assert_eq!(a(1, "find: '/x': No such file or directory"), "NAS: dort liegt kein solcher Ordner");
    }

    #[test]
    fn stoppen_beendet_das_hilfsprogramm() {
        let prog = Progress::default();
        prog.stop.store(true, std::sync::atomic::Ordering::Relaxed);
        let (t0, mut cmd) = (Instant::now(), if cfg!(windows) { Command::new("ping") } else { Command::new("sleep") });
        assert!(run(cmd.args(if cfg!(windows) { &["-n", "20", "127.0.0.1"][..] } else { &["20"] }), &prog).is_err());
        assert!(t0.elapsed().as_secs() < 10);
    }

    /// Das echte Skript gegen `du`: Hardlinks, seltsame Namen, ein Pfad, der wie ein Befehl aussieht.
    #[cfg(not(windows))]
    #[test]
    fn skript_zaehlt_wie_du() {
        let d = std::env::temp_dir().join(format!("wiz-skript-{}'; touch kaputt #", std::process::id()));
        std::fs::create_dir_all(d.join("a/b c")).unwrap();
        std::fs::write(d.join("a/eins"), vec![1u8; 100_000]).unwrap();
        std::fs::write(d.join("a/b c/zwei\nZeilen $(id) ü"), vec![1u8; 50_000]).unwrap();
        std::fs::hard_link(d.join("a/eins"), d.join("a/b c/nochmal")).unwrap();
        for p in [d.to_str().unwrap(), "/usr/share"] {
            let a = run(Command::new("sh").args(["-c", SCRIPT, "shellport", p]), &Progress::default()).unwrap();
            let t = read(&a.out, &a.err, &Target { host: "Test".into(), path: p.into() }).unwrap();
            let du = Command::new("du").args(["-sB1", p]).output().unwrap();
            let want: u64 = String::from_utf8_lossy(&du.stdout).split_whitespace().next().unwrap().parse().unwrap();
            assert_eq!((t.alloc(t.root), t.errors), (want, 0), "{p}");
        }
        assert!(!std::path::Path::new("kaputt").exists());
        std::fs::remove_dir_all(d).unwrap();
        let a = run(Command::new("sh").args(["-c", SCRIPT, "shellport", "/gibt/es/nicht"]), &Progress::default()).unwrap();
        assert!(read(&a.out, &a.err, &Target { host: "x".into(), path: "/".into() }).is_none());
    }

    #[test]
    fn auspacken() {
        use flate2::{write::GzEncoder, Compression};
        let mut z = GzEncoder::new(Vec::new(), Compression::best());
        let long: String = (0..20_000u64).map(|i| format!("{} Zeile\n", i * 7919 % 10_007)).collect();
        std::io::Write::write_all(&mut z, long.as_bytes()).unwrap();
        let data = z.finish().unwrap();
        assert_eq!(unpack(&data), long);
        let half = unpack(&data[..data.len() / 2]);
        assert!(half.len() > 1000 && long.starts_with(&half) && half.ends_with('\n'));
    }

    #[test]
    fn baum_vom_server() {
        let l = "100 1 0 d 8 45000 5 2 1700000000 /srv\n60 2 1 d 8 25000 3 1 1700000001 /daten\n32 4 1 f 32 16000 1 0 1700000002 /film mit  Leer.mkv\n20 3 2 d 8 5000 1 0 5 /a / b\n";
        let t = build(l, "NAS:/srv").unwrap();
        let r = t.dir(t.root).unwrap();
        assert_eq!((r.alloc, r.size, r.files, r.folders), (100 * 512, 45000, 5, 2));
        let k = t.kids(t.root);
        assert_eq!(k.iter().map(|&k| t.name(k)).collect::<Vec<_>>(), ["daten", "film mit  Leer.mkv", "(1 kleinere Dateien)"]);
        let d = t.dir(k[0]).unwrap();
        assert_eq!((d.alloc, d.files, d.folders), (60 * 512, 3, 1));
        assert_eq!(t.label(k[1]), "NAS:/srv/film mit  Leer.mkv");
        assert!(build("", "x").is_none());
        assert!(build("quatsch", "x").is_none());
    }
}
