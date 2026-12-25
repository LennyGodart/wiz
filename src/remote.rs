//! Linux-Server ansehen, über ein Plugin für Shellport: das kennt die Server, meldet sich an, fragt
//! um Erlaubnis und behält das Passwort für sich. Auf dem Server läuft nur `shellport/scan.sh`, das
//! liest und nichts verändert; installiert wird dort nichts.
use crate::names::{Arena, ExtCache, ExtTable, NameWriter, Seen};
use crate::tree::{Node, Tree, DIR, LINK};
use crate::Progress;
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::io::Read;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::OnceLock;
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
    let exe = program().ok_or("Für Server wird Shellport gebraucht, es ist nicht installiert")?;
    run(crate::sys::quiet(exe).args(args), prog).map_err(|e| format!("Shellport: {e}"))
}

fn program() -> Option<PathBuf> {
    Some(PathBuf::from(std::env::var_os("LOCALAPPDATA")?).join(r"Programs\Shellport\Shellport.exe")).filter(|exe| exe.is_file())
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
    static GOOD: OnceLock<()> = OnceLock::new();
    if GOOD.get().is_some() {
        return Ok(());
    }
    let a = shellport(&["--version"], &Progress::default())?;
    let text = String::from_utf8_lossy(&a.out);
    if version(&text).is_none_or(|v| v < NEEDED) {
        return Err(format!("Für Server braucht wiz Shellport {}.{} oder neuer, installiert ist: {}", NEEDED.0, NEEDED.1, text.trim()));
    }
    refresh_plugin();
    let _ = GOOD.set(());
    Ok(())
}

/// Meint der Text einen Server? Es reicht, ihn zu nennen: `nas`, `NAS:/volume1`, `was liegt auf dem nas in /volume1`.
pub fn find(text: &str) -> Result<Option<Target>, String> {
    let text = text.trim();
    // Windows-Pfade brauchen kein Shellport, und unter Linux gibt es die Server-Ansicht nicht
    if cfg!(not(windows)) || text.contains('\\') || text.is_empty() || text.as_bytes().get(1) == Some(&b':') {
        return Ok(None);
    }
    // Ohne Shellport ist ein einzelnes Wort eher ein vertippter Ordner
    if !likely(text) || !text.contains(":/") && program().is_none() {
        return Ok(None);
    }
    ready()?;
    match plain(text) {
        Some(t) => Ok(Some(t)),
        None => Ok(pick(text, &hosts()?)),
    }
}

/// Kann da überhaupt ein Server gemeint sein? Nachfragen kostet bis zu 10 s.
fn likely(text: &str) -> bool {
    text.len() <= 1000 && text.contains(char::is_alphanumeric) && !text.contains(char::is_control) && !text.starts_with(['<', '>', '*', '!', '|'])
}

/// `NAS` und `NAS:/volume1` sagen schon alles. Ob es den Server gibt, merkt Shellport beim Messen.
fn plain(text: &str) -> Option<Target> {
    let (host, path) = match text.split_once(":/") {
        Some((host, path)) => (host, path.trim_matches('/')),
        None => (text.trim_end_matches(':'), ""),
    };
    (!host.is_empty() && !host.contains('/')).then(|| Target { host: host.into(), path: format!("/{path}") })
}

/// Die Liste dauert rund 10 s, sobald ein Server aus ist: Shellport fragt jeden, ob er antwortet.
fn hosts() -> Result<Vec<String>, String> {
    let a = shellport(&["--hosts-json"], &Progress::default())?;
    if a.code != 0 {
        return Err(format!("Shellport: {}", a.err.trim()));
    }
    let v: Value = serde_json::from_slice(&a.out).map_err(|e| format!("Shellport: {e}"))?;
    Ok(v.as_array().into_iter().flatten().filter_map(|h| Some(h["name"].as_str()?.to_owned())).collect())
}

fn pick(text: &str, hosts: &[String]) -> Option<Target> {
    let low = text.to_lowercase();
    // Der Name muss für sich stehen: „nas.txt“, „mein-nas“ und „backup/nas“ meinen keinen Server
    fn part(mut c: impl Iterator<Item = char>) -> bool {
        c.next().is_some_and(|x| x.is_alphanumeric() || "._-".contains(x) && c.next().is_some_and(char::is_alphanumeric))
    }
    // längster Name zuerst: „NUT Server 2“ vor „NUT Server“
    let (end, host) = hosts
        .iter()
        .filter_map(|h| {
            let n = h.to_lowercase();
            let at = low.match_indices(&n).map(|m| m.0).find(|&a| !low[..a].ends_with('/') && !part(low[..a].chars().rev()) && !part(low[a + n.len()..].chars()))?;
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
        "version": "1.1", // nur erhöhen, wenn sich Skript oder Felder ändern: Shellport hat eine Kopie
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

/// Nummer in der ersten Zeile des Skripts: Sie steigt, wenn sich seine Ausgabe ändert.
fn edition(script: &str) -> u32 {
    script.lines().next().and_then(|l| l.strip_prefix("# wiz-scan ")?.trim().parse().ok()).unwrap_or(1)
}

/// Das Skript in der Kopie des Plugins, mit der Shellport arbeitet.
fn installed() -> Option<PathBuf> {
    Some(PathBuf::from(std::env::var_os("APPDATA")?).join(r"Shellport\plugins\wiz\scan.sh")).filter(|f| f.is_file())
}

/// Ist das Plugin in Shellport eingerichtet?
pub fn plugged() -> bool {
    installed().is_some()
}

/// Shellport arbeitet mit einer Kopie des Plugins. Ist ihr Skript älter, kommt dort das neue hin.
/// Erlaubt ist es damit nicht: Shellport merkt die Änderung, zeigt sie und fragt den Menschen.
fn refresh_plugin() {
    let Some(file) = installed() else { return };
    if std::fs::read_to_string(&file).is_ok_and(|old| edition(&old) < edition(SCRIPT)) {
        let _ = std::fs::write(&file, SCRIPT.replace('\r', ""));
    }
}

/// Auspacken, so weit es reicht. Eine angefangene letzte Zeile zählt nicht.
fn unpack(data: &[u8]) -> String {
    const MOST: u64 = 2 << 30; // zig Millionen Einträge. Mehr ist keine ehrliche Antwort
    let mut out = Vec::new();
    let _ = flate2::read::GzDecoder::new(data).take(MOST).read_to_end(&mut out);
    out.truncate(out.iter().rposition(|&c| c == b'\n').map_or(0, |i| i + 1));
    String::from_utf8_lossy(&out).into_owned()
}

/// Die Stücke der Arbeiter zu einem Baum zusammensetzen. Was die Zeilen bedeuten, steht in `scan.sh`.
fn build(text: &str, root: &str) -> Option<Tree> {
    const GONE: u32 = u32::MAX;
    let (arena, table) = (Arena::new(), ExtTable::default());
    let twins = Seen::default();
    let (mut w, mut ec) = (NameWriter::new(&arena).sharing(&twins), ExtCache::new(&table, &arena));
    let mut nodes: Vec<Node> = Vec::new();
    // je Eintrag: Dateien und Ordner darin, erst nur die eigenen
    let mut counts: Vec<(u32, u32)> = Vec::new();
    // je Ordner, was noch keinem Eintrag zugeordnet ist: Platz, Größe, Anzahl
    let mut left: Vec<[i64; 3]> = Vec::new();
    // Ordner nach Kennung, und ob ihr Inhalt schon da ist: Dieselben Ordner können zweimal eingehängt sein
    let mut dirs: HashMap<&str, (u32, bool)> = HashMap::new();
    let mut links = HashSet::new();
    // Nummer im Stück -> Nummer im Baum
    let mut local: Vec<u32> = Vec::new();
    for line in text.lines() {
        if line == "b" {
            local.clear();
            local.push(GONE);
            continue;
        }
        let (nums, name) = line.split_once(" /")?;
        let f: Vec<&str> = nums.split(' ').collect();
        let n = |i: usize| f.get(i)?.parse::<i64>().ok();
        // Unsinn vom Server soll keine Summe überlaufen lassen: höchstens 8 Petabyte je Eintrag
        let bytes = |i: usize| Some(n(i)?.clamp(0, 1 << 53));
        let blocks = |i: usize| Some(n(i)?.clamp(0, 1 << 44) * 512);
        let time = |i: usize| Some(n(i)?.clamp(0, u32::MAX as i64) as u32);
        let at = |i: usize| local.get(n(i)? as usize).copied();
        let id = nodes.len() as u32;
        match *f.first()? {
            kind @ ("r" | "d") => {
                let key = *f.get(3)?;
                let start = kind == "r";
                let known = dirs.get(key).copied();
                // ein Startordner steht schon in der Liste der oberen Ebenen, nur sein Inhalt fehlt noch
                let mine = match known {
                    Some((i, false)) if start => i,
                    Some(_) => GONE,
                    None if start && id > 0 => GONE,
                    None => {
                        let parent = if start { 0 } else { at(2)? };
                        if parent == GONE {
                            GONE
                        } else {
                            if id > 0 {
                                counts[parent as usize].1 += 1;
                            }
                            let st = w.push_str(if name.is_empty() { "/" } else { name });
                            nodes.push(Node { alloc: blocks(4)? as u64, parent, name: st.at, mtime: time(8)?, tag: DIR, ..Default::default() });
                            counts.push((0, 0));
                            left.push([0; 3]);
                            id
                        }
                    }
                };
                if mine != GONE {
                    let inside = [blocks(5)?, bytes(6)?, n(7)?.clamp(0, i32::MAX as i64)];
                    // die oberen Ebenen hören bei manchen Ordnern auf: leer heißt dort noch nichts
                    let full = start || inside[2] > 0;
                    dirs.insert(key, (mine, full));
                    left[mine as usize] = inside;
                    counts[mine as usize].0 = inside[2] as u32;
                }
                local.push(mine);
            }
            kind @ ("f" | "h" | "m") => {
                let parent = at(1)?;
                if parent == GONE || kind == "h" && !links.insert(*f.get(2)?) {
                    continue;
                }
                let up = parent as usize;
                let st = w.push_str(name);
                let mut node = Node { parent, name: st.at, ..Default::default() };
                if kind == "m" {
                    counts[up].1 += 1;
                    (node.tag, node.mtime) = (DIR | LINK, time(2)?);
                } else {
                    let i = if kind == "f" { 2 } else { 3 };
                    let (alloc, size) = (blocks(i)?, bytes(i + 1)?);
                    if kind == "f" {
                        left[up].iter_mut().zip([alloc, size, 1]).for_each(|(l, x)| *l -= x);
                    } else {
                        counts[up].0 += 1;
                    }
                    (node.alloc, node.size, node.mtime, node.tag) = (alloc as u64, size as u64, time(i + 2)?, ec.id(st));
                }
                nodes.push(node);
                counts.push((0, 0));
                left.push([0; 3]);
            }
            _ => return None,
        }
    }
    if !nodes.first()?.is_dir() {
        return None;
    }
    // der Vater steht immer vor seinen Kindern
    for i in (1..nodes.len()).rev() {
        let (files, folders) = counts[i];
        let up = &mut counts[nodes[i].parent as usize];
        (up.0, up.1) = (up.0.saturating_add(files), up.1.saturating_add(folders));
    }
    for (i, l) in left.iter().enumerate().filter(|(_, l)| l[0] > 0 || l[1] > 0) {
        let st = w.push_str(&format!("({} kleinere Dateien)", l[2]));
        counts.push((l[2] as u32, 0));
        nodes.push(Node { size: l[1].max(0) as u64, alloc: l[0].max(0) as u64, parent: i as u32, name: st.at, ..Default::default() });
    }
    drop(w);
    let mut t = Tree::new(nodes, arena, table, 0, root.into());
    t.counts = Some(counts);
    t.finish();
    Some(t)
}

/// Warum es nicht ging, in einem Satz.
fn refused(host: &str, a: &Answer) -> String {
    let (why, said) = (a.err.trim(), unpack(&a.out));
    let has = |s: &str| why.contains(s);
    if has("there is no plugin") || has("is not set up") {
        return match write_plugin() {
            Ok(dir) => format!("{SETUP}{}", dir.display()),
            Err(e) => e,
        };
    }
    let text = match a.code {
        _ if said.lines().any(|l| l == "x") => "dort wurde die Messung abgebrochen, vielleicht reichte der Arbeitsspeicher nicht",
        // auch wer nichts zu sagen hat, packt das ein
        0 if !said.is_empty() || !a.out.is_empty() && !a.out.starts_with(&[0x1F, 0x8B]) => "das Plugin in Shellport passt nicht zu diesem wiz. Dort entfernen und neu hinzufügen",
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
    let run = |to: &Target| shellport(&["--plugin-run", "wiz", "scan", "--host", &to.host, "--param", &format!("path={}", to.path), "--raw"], prog);
    let (mut to, mut a) = (to.clone(), run(to)?);
    if a.code == 2 && a.err.contains("No allowed host") {
        // kein genauer Name, vielleicht steckt er im Text
        let exact = pick(&to.host, &hosts()?).ok_or_else(|| format!("Kein Ordner und kein Server: {}", to.host))?;
        to.host = exact.host;
        a = run(&to)?;
    }
    let mut t = read(&a.out, &a.err, &to).ok_or_else(|| refused(&to.host, &a))?;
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
    fn unsinn_fragt_nicht_nach() {
        for text in ["\"", "?", ">1 GB", "*.mkv", "a\0b", &"x".repeat(2000)] {
            assert!(!likely(text) && find(text).is_ok_and(|t| t.is_none()), "{text}");
        }
        for text in ["nas", "10.0.0.5", "\"NUT Server\":/var", "was braucht auf dem nas in /volume2 Platz?", "NAS:/daten/Film <alt> *|neu"] {
            assert!(likely(text), "{text}");
        }
    }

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
        assert_eq!(p("was liegt auf dem nas?").as_deref(), Some("NAS:/"));
        assert_eq!(p("nas/volume1").as_deref(), Some("NAS:/volume1"));
        assert_eq!(p("was liegt in /backup/nas auf dem gateway max.").as_deref(), Some("Gateway MAX:/backup/nas"));
        for text in ["Ananas", "nas.txt", "mein-nas", "nas_alt", "backup/nas", "/volume1/nas"] {
            assert_eq!(p(text), None, "{text}");
        }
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
        assert!(SCRIPT.len() < 96 * 1024 && SCRIPT.contains("top=$1\n") && !SCRIPT.contains('\r'));
    }

    #[test]
    fn gruende() {
        let a = |code, err: &str| refused("NAS", &Answer { code, out: vec![], err: err.into() });
        assert_eq!(a(3, "The person declined to run this plugin."), "NAS: nicht freigegeben");
        assert_eq!(a(4, "x"), "NAS: antwortet nicht");
        assert!(a(5, "Time ran out: nobody answered").contains("dein Ja") && a(5, "Time ran out: the plugin").contains("30 Minuten"));
        assert_eq!(a(1, "find: '/x': No such file or directory"), "NAS: dort liegt kein solcher Ordner");
        // auch wenn nichts herauskam, meldet das Skript 0 und schickt ein leeres Paket
        let b = |out: &[u8], err: &str| refused("NAS", &Answer { code: 0, out: out.into(), err: err.into() });
        let zip = |text: &str| {
            let mut z = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
            std::io::Write::write_all(&mut z, text.as_bytes()).unwrap();
            z.finish().unwrap()
        };
        assert_eq!(b(&zip(""), "find: '/x': No such file or directory"), "NAS: dort liegt kein solcher Ordner");
        assert_eq!(b(&zip(""), ""), "NAS: dort liegt kein solcher Ordner");
        assert!(b(&zip(""), "find: unrecognized: -printf").contains("abgespecktes Linux"));
        assert!(b(&zip("etwas anderes\n"), "").contains("passt nicht") && b(b"etwas anderes", "").contains("passt nicht"));
        let half = zip("b\nr 1 0 1:1 8 0 0 0 5 /srv\nx\n");
        assert!(read(&half, "", &Target { host: "NAS".into(), path: "/srv".into() }).is_none() && b(&half, "Killed").contains("abgebrochen"));
    }

    #[test]
    fn stoppen_beendet_das_hilfsprogramm() {
        let prog = Progress::default();
        prog.stop.store(true, std::sync::atomic::Ordering::Relaxed);
        let (t0, mut cmd) = (Instant::now(), crate::sys::quiet(if cfg!(windows) { "ping" } else { "sleep" }));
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
        // ein Weg über eine Verknüpfung zählt, wohin sie führt
        let link = std::env::temp_dir().join(format!("wiz-link-{}", std::process::id()));
        std::os::unix::fs::symlink(&d, &link).unwrap();
        let whole = |p: &str| read(&run(Command::new("sh").args(["-c", SCRIPT, "shellport", p]), &Progress::default()).unwrap().out, "", &Target { host: "x".into(), path: p.into() }).unwrap();
        assert_eq!(whole(link.to_str().unwrap()).alloc(0), whole(d.to_str().unwrap()).alloc(0));
        std::fs::remove_file(link).unwrap();
        for p in [d.to_str().unwrap(), "/usr/share", "/usr"] {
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
    fn genaue_namen_ohne_liste() {
        let p = |t: &str| plain(t).map(|t| t.label());
        assert_eq!(p("NAS").as_deref(), Some("NAS:/"));
        assert_eq!(p("NUT Server 2:/var/log/").as_deref(), Some("NUT Server 2:/var/log"));
        assert_eq!(p("nas:").as_deref(), Some("nas:/"));
        assert_eq!(p("was liegt auf dem nas in /volume1"), None);
        assert_eq!(p("/volume1"), None);
    }

    #[test]
    fn neueres_skript_erkennen() {
        assert!(edition(SCRIPT) >= 2);
        assert_eq!((edition("# Misst, was"), edition("# wiz-scan 7\r\nx"), edition("")), (1, 7, 1));
    }

    #[test]
    fn baum_vom_server() {
        // erst die oberen Ebenen, dann zwei Arbeiter; Ordner 1:9 hängt ein zweites Mal unter /doppelt
        let top = "b\nr 1 0 1:1 8 32 16000 1 1700000000 /srv\nd 2 1 1:2 8 0 0 0 1700000001 /daten\nd 3 1 1:9 0 0 0 0 5 /a b\nm 1 7 /platte\nf 1 32 16000 1700000002 /film mit  Leer.mkv\n";
        let one = "b\nr 1 0 1:2 8 20 9000 3 1700000001 /daten\nd 2 1 1:3 8 8 5000 1 5 /a / b\nd 3 1 1:9 0 8 10 1 5 /doppelt\nh 1 1:77 16 8000 6 /link\nf 1 16 8000 6 /drei\nf 3 8 10 5 /weg\n";
        let two = "b\nr 1 0 1:9 0 8 10 1 5 /a b\nf 1 8 10 5 /da\nh 1 1:77 16 8000 6 /link2\n";
        let t = build(&format!("{top}{one}{two}"), "NAS:/srv").unwrap();
        let names = |i: u32| t.kids(i).iter().map(|&k| t.name(k)).collect::<Vec<_>>();
        let r = t.dir(t.root).unwrap();
        assert_eq!((r.alloc, r.size, r.files, r.folders), ((8 + 32 + 8 + 20 + 8 + 8 + 16 + 8) * 512, 16000 + 9000 + 5000 + 8000 + 10, 7, 4));
        assert_eq!(names(t.root), ["daten", "film mit  Leer.mkv", "a b", "platte"]);
        let daten = t.kids(t.root)[0];
        assert_eq!(names(daten), ["a / b", "link", "drei", "(2 kleinere Dateien)"]);
        let other = t.kids(t.root)[3];
        assert!(t.elsewhere(other) && !t.elsewhere(daten));
        assert_eq!(t.label(other), "NAS:/srv/platte");
        assert_eq!(names(t.kids(t.root)[2]), ["da"]);
        // verstümmelte Antworten: egal was, nur kein Absturz
        let whole = format!("{top}{one}{two}");
        let mut seed = 1u32;
        let mut any = |n: usize| {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (seed >> 8) as usize % n
        };
        for _ in 0..4000 {
            let mut lines: Vec<String> = whole.lines().map(Into::into).collect();
            for _ in 0..1 + any(4) {
                let (i, k) = (any(lines.len()), any(lines.len()));
                match any(4) {
                    0 => lines.swap(i, k),
                    1 => lines[i] = lines[k].clone(),
                    2 => lines[i] = lines[i].chars().take(any(12)).collect(),
                    _ => {
                        let mut words: Vec<&str> = lines[i].split(' ').collect();
                        let w = any(words.len());
                        words[w] = ["", "0", "-1", "99999999999999999999", "1:1", "1:9", "x", "/", "4294967295", "ß"][any(10)];
                        lines[i] = words.join(" ");
                    }
                }
            }
            if let Some(t) = build(&lines.join("\n"), "NAS:/srv") {
                (0..t.nodes.len() as u32).filter(|&i| t.exists(i) && t.is_under(i, t.root)).for_each(|i| _ = (t.label(i).len(), t.kids(i).len()));
            }
        }
        assert!(build("", "x").is_none());
        assert!(build("quatsch", "x").is_none());
        // so antwortete das Skript vor 0.2.3
        assert!(build("100 1 0 d 8 45000 5 2 1700000000 /srv\n", "x").is_none());
    }
}
