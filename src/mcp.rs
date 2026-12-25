//! wiz als Werkzeug für KI-Agenten (MCP): eine JSON-Nachricht je Zeile, hinein über die Eingabe,
//! Antworten über die Ausgabe.
use serde_json::{json, Value};
use std::fmt::Write as _;
use std::io::{BufRead, Write};
use std::path::Path;
use std::sync::atomic::Ordering::Relaxed;
use std::sync::mpsc::{channel, RecvTimeoutError};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use wiz::clean;
use wiz::remote::{self, Target};
use wiz::search::{self, Wanted};
use wiz::twins::Search;
use wiz::{entries, human, report, scan, Progress, Tree};

#[cfg(windows)]
const PATH: &str = "Folder or drive, e.g. 'C:' or 'C:\\Users'. Also works on the Linux servers saved in Shellport, written as 'name:/path' (names as in Shellport's list_hosts, e.g. 'NAS:/volume1')";
#[cfg(not(windows))]
const PATH: &str = "Folder, e.g. '/' or '/home'";
const SCAN: &str = "Scan a folder, a whole drive or a server and report what takes up space: total size, folder tree sorted by size, the biggest files and the space per file type. Read-only. The scan is kept for a while: ask for its subfolders afterwards or search in it with find_files, that answers at once. So scan the whole drive or volume first when you expect more questions.";
const SERVERS: &str = " Servers are measured through the wiz plugin in Shellport, with sudo, so it sees everything; unless the person allowed it for good, Shellport asks them first, which can take a while. Other drives mounted below the path are listed but not counted; scan them on their own. File types are not listed for servers.";
const LOCAL: &str = " Stays on the file system of the given folder; folders the current user may not read are counted as unreadable.";
const FIND: &str = "Find files or folders below a path by name, size and age, biggest first, with the number and total size of all matches. Read-only. Good for questions like 'which videos over 1 GB', 'what has not been touched for a year' or 'how much do all node_modules folders take' (kind 'folder'; a match inside another match is not counted twice). Uses the kept scan if the path lies in it, otherwise scans first. On servers only the biggest files are known by name, small ones are missing here.";
const TIDY: &str = "List what usually can go on this computer, grouped and biggest first: recycle bin, old temporary files, caches of browsers, programs and package managers, build output and node_modules of projects, crash dumps, old installers. Says for each group what happens afterwards. The last group, everything in the downloads folder that has not changed for a month, may hold personal files: go through it one by one with the person. Also lists installed games of 1 GB and more, for Steam with the day they were last played; those are uninstalled in their launcher, never by deleting the folder. Read-only: deletes nothing. Show the person the list and let them decide before you delete anything.";
const TWINS: &str = "Find files of 1 MB and more with exactly the same content, compared byte by byte, sorted by wasted space. Folders of installed programs, games and Windows are left out, files that are only in the cloud are not touched. Three or more such files at the same places in different folders come as one entry that names the folders; these folders can hold other files too, so never delete a whole folder because of it. Also lists zip and rar files whose complete contents lie unpacked next to them, checked against the checksums inside the archive. Read-only. Has to read the candidates from the disk, so a whole drive can take minutes. Copies inside projects or game folders are often there on purpose: ask before you delete one, and always keep one copy.";
const DRIVES: &str = "List the drives of this computer with file system, free and total space. Reads no files, answers at once. Servers are not included.";

/// So lange gilt eine Messung für weitere Fragen. Danach gibt wiz ihren Arbeitsspeicher frei.
const FRESH: Duration = Duration::from_secs(if cfg!(test) { 2 } else { 15 * 60 });
/// So viele Messungen bleiben höchstens liegen.
const KEPT: usize = 2;

/// Jünger als das gilt eine Messung ohne Nachsehen, bei mehreren Fragen direkt hintereinander.
const JUST: Duration = Duration::from_secs(if cfg!(test) { 0 } else { 5 });

/// Eine Messung, die noch für weitere Fragen gilt.
struct Seen {
    /// leerer Name = dieser Rechner
    place: Target,
    tree: Tree,
    at: Instant,
}

impl Seen {
    /// Liegt der gefragte Ordner in dieser Messung?
    fn folder(&self, want: &Target) -> Option<u32> {
        if !self.place.host.eq_ignore_ascii_case(&want.host) || self.at.elapsed() > FRESH {
            return None;
        }
        let t = &self.tree;
        let here = want.host.is_empty();
        let steps: Vec<&str> = if here {
            Path::new(&want.path).strip_prefix(&self.place.path).ok()?.iter().map(|s| s.to_str()).collect::<Option<_>>()?
        } else {
            let below = want.path.strip_prefix(self.place.path.trim_end_matches('/'))?;
            if !below.is_empty() && !below.starts_with('/') {
                return None; // /var und /variante haben nur den Anfang gemeinsam
            }
            below.split('/').filter(|name| !name.is_empty()).collect()
        };
        let same = |a: &str, b: &str| a == b || cfg!(windows) && here && a.to_lowercase() == b.to_lowercase();
        let id = steps.iter().try_fold(t.root, |dir, name| t.kids(dir).iter().copied().find(|&k| t.is_dir(k) && same(t.name(k), name)))?;
        // anderes Laufwerk oder Verknüpfung: steht nur als Name im Baum und braucht eine eigene Messung
        (id == t.root || t.nodes[id as usize].tag & wiz::LINK == 0 || !t.kids(id).is_empty()).then_some(id)
    }

    fn age(&self) -> String {
        match self.at.elapsed().as_secs() {
            0..5 => String::new(),
            s => format!("(gemessen vor {} min, neu messen mit fresh)\n", s / 60),
        }
    }
}

#[derive(Default)]
struct Work {
    /// die Anfrage, an der gerade gearbeitet wird, und wie man sie anhält
    now: Option<(Value, Arc<Progress>)>,
    /// abgebrochen, bevor sie an der Reihe waren
    dropped: Vec<Value>,
}
type Current = Arc<Mutex<Work>>;

#[derive(Default)]
struct Server {
    seen: Vec<Seen>,
    current: Current,
}

/// Zahl aus den Angaben. Was keine ist, darf nicht still „egal“ heißen: Sonst gälte bei der Suche nach alten Dateien
/// jede als alt.
fn amount(args: &Value, key: &str) -> Result<Option<f64>, String> {
    let n = match &args[key] {
        Value::Null => return Ok(None),
        Value::String(s) => s.trim().parse().ok(),
        v => v.as_f64(),
    };
    n.filter(|n| n.is_finite() && *n >= 0.0).map(Some).ok_or_else(|| format!("'{key}' must be a number of 0 or more, not {}", args[key]))
}

fn number(args: &Value, key: &str, usual: usize, most: usize) -> Result<usize, String> {
    Ok(amount(args, key)?.map_or(usual, |n| n as usize).min(most))
}

/// Eine Angabe, die es nicht gibt, ändert nichts am Ergebnis. Das sollte dabeistehen.
fn unknown(params: &Value) -> String {
    let tools = tools();
    let known = tools.as_array().and_then(|all| all.iter().find(|t| t["name"] == params["name"])).map(|t| &t["inputSchema"]["properties"]);
    let strange: Vec<&str> = params["arguments"].as_object().into_iter().flatten().map(|a| a.0.as_str()).filter(|a| known.is_some_and(|k| k.get(a).is_none())).collect();
    if strange.is_empty() { String::new() } else { format!("(ignored, no such argument: {})\n", strange.join(", ")) }
}

/// Mehr Text nimmt kein Programm auf einmal an.
const LONG: usize = 100_000;

fn cut(mut text: String) -> String {
    if text.len() > LONG {
        let end = text[..text.floor_char_boundary(LONG)].rfind('\n').map_or(0, |i| i + 1);
        let left = text[end..].lines().count();
        text.truncate(end);
        let _ = writeln!(text, "… {left} more lines left out. Ask for a subfolder or for fewer entries");
    }
    text
}

/// Laufwerke mit freiem Platz. Ein Netzlaufwerk, das nicht antwortet, hält die anderen nicht auf.
fn drives() -> String {
    let (tx, rx) = channel();
    let roots = wiz::sys::drives();
    for root in roots.clone() {
        let tx = tx.clone();
        std::thread::spawn(move || tx.send(wiz::sys::drive_info(&root)));
    }
    drop(tx);
    let until = Instant::now() + Duration::from_secs(3);
    let mut got: Vec<_> = std::iter::from_fn(|| rx.recv_timeout(until.saturating_duration_since(Instant::now())).ok()).flatten().collect();
    got.sort_by(|a, b| a.root.cmp(&b.root));
    let mut out = String::new();
    for d in &got {
        let full = (d.total - d.free.min(d.total)) as f64 * 100.0 / d.total.max(1) as f64;
        let _ = writeln!(out, "{}  {} frei von {}  ({full:.0} % voll)  {}  {}", d.root, human(d.free), human(d.total), d.fs, d.label);
    }
    for root in roots.iter().filter(|r| !got.iter().any(|d| d.root == **r)) {
        let _ = writeln!(out, "{root}  keine Angaben (leer oder nicht erreichbar)");
    }
    out
}

/// Fehler der Schnittstelle selbst, im Gegensatz zu einem Scan, der nicht ging.
struct Refused(i32, String);

impl Server {
    /// Alte Messungen wegwerfen, sie belegen bei Millionen Dateien Hunderte MB.
    fn forget(&mut self) {
        self.seen.retain(|s| s.at.elapsed() <= FRESH);
    }

    /// Messung und Ordner zu diesem Pfad, aus einer vorhandenen oder neu.
    fn look(&mut self, args: &Value, prog: &Progress) -> Result<(&Seen, u32), String> {
        let path = args["path"].as_str().ok_or("'path' is missing")?;
        let folder = wiz::fix_drive(path);
        let here = folder.is_dir();
        let place = if here {
            let full = std::path::absolute(&folder).map_err(|e| e.to_string())?;
            Target { host: String::new(), path: full.to_string_lossy().into_owned() }
        } else {
            remote::find(path)?.unwrap_or_else(|| Target { host: String::new(), path: path.into() })
        };
        self.forget();
        if let Some(i) = self.seen.iter().position(|s| s.folder(&place).is_some()) {
            // Nur das Geänderte nachzulesen dauert einen Augenblick, also gleich immer
            let s = &mut self.seen[i];
            let quick = s.tree.trail.is_some() || s.tree.mark.is_some();
            if quick && (args["fresh"] == true || s.at.elapsed() >= JUST) {
                s.tree.update(wiz::news(&s.tree, prog)?);
                s.at = Instant::now();
            }
            if let Some(id) = self.seen[i].folder(&place).filter(|_| quick || args["fresh"] != true) {
                return Ok((&self.seen[i], id));
            }
        }
        if !here && place.host.is_empty() && !wiz::is_image(path) {
            // Vertippt? Dafür nicht die vorige Messung wegwerfen
            return Err(scan(&place.path, prog).err().unwrap_or_else(|| format!("no such folder: {path}")));
        }
        // erst freigeben, dann messen: nicht zwei Bäume desselben Rechners im Speicher
        self.seen.retain(|s| !s.place.host.eq_ignore_ascii_case(&place.host));
        self.seen.truncate(KEPT - 1);
        let tree = if place.host.is_empty() { scan(&place.path, prog)? } else { remote::scan(&place, prog)? };
        let root = tree.root;
        self.seen.insert(0, Seen { place, tree, at: Instant::now() });
        Ok((&self.seen[0], root))
    }

    fn measure(&mut self, args: &Value, prog: &Progress) -> Result<String, String> {
        let n = |key, usual| number(args, key, usual, 500);
        let (depth, top, files, types) = (n("depth", 2)?.min(20), n("top", 15)?, n("files", 20)?, n("types", 10)?);
        let (seen, id) = self.look(args, prog)?;
        let t = &seen.tree;
        let mut out = report(t, id, depth, top, files);
        let kinds = if t.is_remote() { vec![] } else { search::types(t, id) };
        if !kinds.is_empty() && types > 0 {
            out += "\nDateitypen:\n";
            for (name, size, files) in kinds.into_iter().take(types) {
                let _ = writeln!(out, "{:>10}  {}  {files} Dateien", human(size), if name.is_empty() { "(ohne Endung)" } else { name });
            }
        }
        Ok(out + &seen.age())
    }

    fn find(&mut self, args: &Value, prog: &Progress) -> Result<String, String> {
        let dirs = match args["kind"].as_str().unwrap_or("file") {
            "file" => false,
            "folder" => true,
            other => return Err(format!("'kind' must be 'file' or 'folder', not '{other}'")),
        };
        let now = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs());
        let ago = |key: &str| Ok::<_, String>(amount(args, key)?.map(|days| now.saturating_sub((days * 86_400.0) as u64) as u32));
        let mb = |key: &str| Ok::<_, String>(amount(args, key)?.map(|n| (n * 1048576.0) as u64));
        let most = number(args, "limit", 30, 500)?;
        let mut want = Wanted::default();
        want.min = mb("min_mb")?.unwrap_or(0);
        want.max = mb("max_mb")?.unwrap_or(u64::MAX);
        want.since = ago("newer_than_days")?.unwrap_or(0);
        want.until = ago("older_than_days")?.unwrap_or(u32::MAX);
        want.name(args["name"].as_str().unwrap_or_default());
        want.dirs = dirs;
        let (seen, id) = self.look(args, prog)?;
        let t = &seen.tree;
        let hits = search::find(t, id, &want, most);
        let mut out = format!("{} Treffer in {}, zusammen {} belegt\n\n", hits.count, t.label(id), human(hits.sum));
        for &i in &hits.ids {
            let when = match t.mtime(i) {
                0 => "?".into(),
                at => wiz::sys::fmt_time(at),
            };
            let _ = writeln!(out, "{:>10}  {when:>16}  {}", human(t.weight(i)), t.label(i));
        }
        if hits.count > hits.ids.len() {
            let _ = writeln!(out, "… {} weitere", hits.count - hits.ids.len());
        }
        if t.is_remote() && !dirs {
            out += "(Auf Servern sind nur die größten Dateien einzeln bekannt, kleine fehlen hier.)\n";
        }
        Ok(out + &seen.age())
    }

    fn tidy(&mut self, args: &Value, prog: &Progress) -> Result<String, String> {
        let now = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs() as u32);
        let (seen, id) = self.look(args, prog)?;
        let t = &seen.tree;
        if t.is_remote() {
            return Err("only for this computer, not for servers".into());
        }
        let most = number(args, "limit", 10, 500)?;
        let mut out = String::new();
        for g in clean::find(t, now) {
            let ids: Vec<u32> = g.ids.into_iter().filter(|&i| t.is_under(i, id)).collect();
            if ids.is_empty() {
                continue;
            }
            let _ = writeln!(out, "{}, {} in {}\n  {}", g.name, human(ids.iter().map(|&i| t.alloc(i)).sum()), entries(ids.len()), g.hint);
            for &i in ids.iter().take(most) {
                let was = clean::origin(t, i).map_or(String::new(), |o| format!("  (vorher {})", o.0));
                let _ = writeln!(out, "{:>12}  {}{was}", human(t.alloc(i)), t.label(i));
            }
            if ids.len() > most {
                let _ = writeln!(out, "              … {} weitere", ids.len() - most);
            }
        }
        out += &wiz::games::list(t, id, wiz::games::LEAST, most);
        Ok(if out.is_empty() { "Nichts gefunden, was sich üblicherweise löschen lässt\n".into() } else { out } + &seen.age())
    }

    fn twins(&mut self, args: &Value, prog: &Progress) -> Result<String, String> {
        let now = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs() as u32);
        let (seen, id) = self.look(args, prog)?;
        let t = &seen.tree;
        if t.is_remote() {
            return Err("only for this computer, not for servers".into());
        }
        let search = Search::new(t, id, now);
        let found = search.run(prog)?;
        let most = number(args, "limit", 20, 500)?;
        let mut out = format!("{} Dateien gibt es mehrfach, {} zu viel\n\n", found.sets.len(), human(found.sets.iter().map(|s| s.spare()).sum()));
        out += &wiz::twins::list(t, &found, most);
        if found.skipped > 0 {
            let _ = writeln!(out, "({} Dateien ließen sich nicht lesen)", found.skipped);
        }
        Ok(out)
    }

    fn answer(&mut self, method: &str, params: &Value) -> Result<Value, Refused> {
        match method {
            "initialize" => Ok(json!({
                "protocolVersion": params["protocolVersion"].as_str().unwrap_or("2025-06-18"),
                "serverInfo": {"name": "wiz", "version": env!("CARGO_PKG_VERSION")},
                "capabilities": {"tools": {}},
            })),
            "ping" => Ok(json!({})),
            "tools/list" => Ok(json!({"tools": tools()})),
            "tools/call" => {
                let (args, prog) = (&params["arguments"], self.current.lock().unwrap().now.as_ref().map(|c| c.1.clone()).unwrap_or_default());
                let done = match params["name"].as_str().unwrap_or_default() {
                    "scan_disk" => self.measure(args, &prog),
                    "find_files" => self.find(args, &prog),
                    "cleanup_ideas" => self.tidy(args, &prog),
                    "find_duplicates" => self.twins(args, &prog),
                    "list_drives" => Ok(drives()),
                    other => return Err(Refused(-32602, format!("unknown tool {other}"))),
                };
                let failed = done.is_err();
                let done = done.map(|text| unknown(params) + &text);
                Ok(json!({"content": [{"type": "text", "text": cut(done.unwrap_or_else(|why| why))}], "isError": failed}))
            }
            _ => Err(Refused(-32601, format!("unknown method {method}"))),
        }
    }

    /// Eine Zeile hinein, höchstens eine heraus: Auf Mitteilungen ohne Nummer kommt keine Antwort.
    fn line(&mut self, text: &str) -> Option<Value> {
        // PowerShell schreibt beim Weiterreichen gern eine Byte-Reihenfolge-Marke davor
        let text = text.trim_start_matches('\u{feff}').trim();
        if text.is_empty() {
            return None;
        }
        let (id, done) = match serde_json::from_str::<Value>(text) {
            Ok(ask) => {
                let (id, prog) = (ask.get("id")?.clone(), Arc::new(Progress::default()));
                {
                    let mut work = self.current.lock().unwrap();
                    if let Some(i) = work.dropped.iter().position(|x| *x == id) {
                        work.dropped.remove(i);
                        return None;
                    }
                    work.now = Some((id.clone(), prog.clone()));
                }
                let done = self.answer(ask["method"].as_str().unwrap_or_default(), &ask["params"]);
                self.current.lock().unwrap().now = None;
                if prog.stop.load(Relaxed) {
                    return None; // abgebrochen, darauf wartet niemand mehr
                }
                (id, done)
            }
            Err(e) => (Value::Null, Err(Refused(-32700, e.to_string()))),
        };
        let mut reply = json!({"jsonrpc": "2.0", "id": id});
        match done {
            Ok(v) => reply["result"] = v,
            Err(Refused(code, message)) => reply["error"] = json!({"code": code, "message": message}),
        }
        Some(reply)
    }
}

fn tools() -> Value {
    let number = |about: &str| json!({"type": "integer", "minimum": 0, "description": about});
    let path = json!({"type": "string", "description": PATH});
    let here = json!({"type": "string", "description": if cfg!(windows) { "Folder or drive of this computer, e.g. 'C:' or 'D:\\Data'" } else { "Folder, e.g. '/' or '/home'" }});
    let fresh = json!({"type": "boolean", "description": if cfg!(windows) { "Measure again instead of using the kept scan. Only needed for servers and drives without NTFS, elsewhere every answer already includes the latest changes" } else { "Measure again instead of using the kept scan, e.g. after something was deleted" }});
    let tool = |name: &str, about: String, needs: Value, fields: Value| {
        json!({"name": name, "description": about, "annotations": {"readOnlyHint": true}, "inputSchema": {"type": "object", "required": needs, "properties": fields}})
    };
    json!([
        tool("scan_disk", format!("{SCAN}{}", if cfg!(windows) { SERVERS } else { LOCAL }), json!(["path"]), json!({
            "path": path,
            "depth": number("Folder tree depth to show (default 2)"),
            "top": number("Entries shown per folder (default 15)"),
            "files": number("How many biggest files to list (default 20)"),
            "types": number("How many file types to list (default 10)"),
            "fresh": fresh,
        })),
        tool("find_files", FIND.into(), json!(["path"]), json!({
            "path": path,
            "name": {"type": "string", "description": "Part of the name, or a pattern for the whole name with * and ?, e.g. '*.mkv'. '|' separates alternatives: '*.mkv | *.mp4'. '!steamapps' leaves out that name and everything in folders called so. 'Downloads\\*.mkv' only looks in folders called so, at any depth. Case does not matter. Leave out for all"},
            "kind": {"type": "string", "enum": ["file", "folder"], "description": "Default file"},
            "min_mb": number("Only matches that take up at least this many MB"),
            "max_mb": number("Only matches that take up at most this many MB"),
            "older_than_days": number("Last changed at least this many days ago. For a folder the newest file in it counts"),
            "newer_than_days": number("Last changed within this many days"),
            "limit": number("How many matches to list (default 30)"),
            "fresh": fresh,
        })),
        tool("cleanup_ideas", TIDY.into(), json!(["path"]), json!({
            "path": here,
            "limit": number("Entries listed per group (default 10)"),
            "fresh": fresh,
        })),
        tool("find_duplicates", TWINS.into(), json!(["path"]), json!({
            "path": here,
            "limit": number("How many groups of equal files to list (default 20)"),
            "fresh": fresh,
        })),
        tool("list_drives", DRIVES.into(), json!([]), json!({})),
    ])
}

/// Was nicht warten darf, bis der laufende Scan fertig ist, wird schon beim Lesen erledigt: Abbrechen und die
/// Frage, ob wiz noch lebt. Heraus kommt die Antwort darauf.
fn at_once(line: &str, current: &Current) -> Option<Value> {
    if !line.contains("notifications/cancelled") && !line.contains("\"ping\"") {
        return None;
    }
    let ask = serde_json::from_str::<Value>(line).ok()?;
    if ask["method"] == "ping" {
        return Some(json!({"jsonrpc": "2.0", "id": ask.get("id")?, "result": {}}));
    }
    let id = &ask["params"]["requestId"];
    if ask["method"] == "notifications/cancelled" && !id.is_null() {
        let mut work = current.lock().unwrap();
        match &work.now {
            Some((now, prog)) if now == id => prog.stop.store(true, Relaxed),
            _ => {
                // manche kommen zu spät, die Antwort ist schon draußen: Davon darf sich nicht beliebig viel ansammeln
                if work.dropped.len() >= 100 {
                    work.dropped.remove(0);
                }
                work.dropped.push(id.clone());
            }
        }
    }
    None
}

fn send(reply: &Value) -> bool {
    let mut out = std::io::stdout().lock();
    writeln!(out, "{reply}").and_then(|()| out.flush()).is_ok()
}

/// Zeile für Zeile. Was kein gültiger Text ist, beendet nichts, sondern wird als kaputte Anfrage beantwortet.
fn lines(from: impl BufRead) -> impl Iterator<Item = String> {
    from.split(b'\n').map_while(Result::ok).map(|l| String::from_utf8_lossy(&l).trim_end().to_owned())
}

/// Läuft, bis die Eingabe endet.
pub fn serve() {
    let (mut server, (tx, rx)) = (Server::default(), channel());
    let current = server.current.clone();
    std::thread::spawn(move || {
        for line in lines(std::io::stdin().lock()) {
            let go = match at_once(&line, &current) {
                Some(reply) => send(&reply),
                None => tx.send(line).is_ok(),
            };
            if !go {
                return;
            }
        }
    });
    loop {
        // solange eine Messung liegt, ab und zu nachsehen, ob sie zu alt ist
        let line = if server.seen.is_empty() { rx.recv().map_err(|_| RecvTimeoutError::Disconnected) } else { rx.recv_timeout(Duration::from_secs(30)) };
        match line {
            Ok(line) => {
                if server.line(&line).is_some_and(|reply| !send(&reply)) {
                    return; // niemand hört mehr zu
                }
            }
            Err(RecvTimeoutError::Timeout) => server.forget(),
            Err(RecvTimeoutError::Disconnected) => return,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kaputte_zeilen_beenden_nichts() {
        let got: Vec<String> = lines(&b"{\"a\":1}\r\n\xff\xfe\n\r\nletzte"[..]).collect();
        assert_eq!(got, ["{\"a\":1}", "\u{FFFD}\u{FFFD}", "", "letzte"]);
    }

    #[test]
    fn gespraech() {
        let mut s = Server::default();
        let mut ask = |text: &str| s.line(text);
        assert_eq!(ask(""), None);
        assert_eq!(ask(r#"{"method":"notifications/initialized"}"#), None);
        assert_eq!(ask("{kaputt").unwrap()["error"]["code"], -32700);
        assert_eq!(ask(r#"{"id":1,"method":"gibtsnicht"}"#).unwrap()["error"]["code"], -32601);
        assert_eq!(ask(r#"{"id":1,"method":"tools/call","params":{"name":"x"}}"#).unwrap()["error"]["code"], -32602);
        let hello = ask("\u{feff}{\"id\":\"a\",\"method\":\"initialize\",\"params\":{\"protocolVersion\":\"2024-11-05\"}}").unwrap();
        assert_eq!((&hello["id"], &hello["result"]["protocolVersion"]), (&json!("a"), &json!("2024-11-05")));
        assert_eq!(ask(r#"{"id":2,"method":"tools/list"}"#).unwrap()["result"]["tools"][0]["name"], "scan_disk");
        let call = |args: Value| json!({"id": 3, "method": "tools/call", "params": {"name": "scan_disk", "arguments": args}}).to_string();
        assert_eq!(ask(&call(json!({}))).unwrap()["result"]["isError"], true);
        let good = ask(&call(json!({"path": env!("CARGO_MANIFEST_DIR").to_owned() + "/assets", "files": 1}))).unwrap();
        assert_eq!(good["result"]["isError"], false);
        assert!(good["result"]["content"][0]["text"].as_str().unwrap().contains("wiz.png"));
    }

    fn call(s: &mut Server, tool: &str, args: Value) -> (String, bool) {
        let r = s.line(&json!({"id": 3, "method": "tools/call", "params": {"name": tool, "arguments": args}}).to_string()).unwrap();
        (r["result"]["content"][0]["text"].as_str().unwrap().to_owned(), r["result"]["isError"] == true)
    }

    #[test]
    fn eine_messung_viele_fragen() {
        let top = std::env::temp_dir().join(format!("wiz-mcp-{}", std::process::id()));
        std::fs::create_dir_all(top.join("filme/alt")).unwrap();
        std::fs::write(top.join("filme/alt/eins.mkv"), vec![1u8; 2 << 20]).unwrap();
        std::fs::write(top.join("notiz.txt"), vec![1u8; 9000]).unwrap();
        let (mut s, root) = (Server::default(), top.to_str().unwrap());
        let below = top.join("filme").to_str().unwrap().to_owned();
        let (text, bad) = call(&mut s, "scan_disk", json!({"path": root}));
        assert!(!bad && text.contains("Dateitypen:") && text.contains("mkv  1 Dateien"), "{text}");
        // der Unterordner kommt aus derselben Messung; unter Windows holt sie das Neue gleich nach
        std::fs::write(top.join("filme/neu.mkv"), vec![1u8; 3 << 20]).unwrap();
        let (text, _) = call(&mut s, "find_files", json!({"path": below, "name": "*.mkv", "min_mb": 1}));
        assert!(text.starts_with(if cfg!(windows) { "2 Treffer" } else { "1 Treffer" }) && text.contains("eins.mkv"), "{text}");
        assert_eq!(s.seen.len(), 1);
        let (text, _) = call(&mut s, "find_files", json!({"path": below, "name": "*.mkv", "fresh": true}));
        assert!(text.starts_with("2 Treffer"), "{text}");
        assert!(call(&mut s, "find_files", json!({"path": root, "kind": "folder", "name": "alt"})).0.starts_with("1 Treffer"));
        assert!(call(&mut s, "find_files", json!({"path": root, "older_than_days": 5})).0.starts_with("0 Treffer"));
        assert!(call(&mut s, "find_files", json!({"path": below, "name": "*.mkv", "max_mb": 0})).0.starts_with("0 Treffer"));
        assert!(call(&mut s, "find_files", json!({"path": root, "name": "*.mkv !alt"})).0.starts_with("1 Treffer"));
        assert!(call(&mut s, "find_files", json!({"path": root, "kind": "x"})).1);
        // Zahlen auch als Text oder mit Komma, aber nie still verworfen
        for (args, hits) in [(json!({"older_than_days": "5"}), "0 T"), (json!({"min_mb": 2.5}), "1 T"), (json!({"max_mb": "0.5"}), "1 T"), (json!({"min_mb": null}), "3 T")] {
            let mut args = args;
            args["path"] = root.into();
            let (text, bad) = call(&mut s, "find_files", args);
            assert!(!bad && text.starts_with(hits), "{text}");
        }
        for wrong in [json!("alt"), json!(-1), json!([1]), json!(true)] {
            let (text, bad) = call(&mut s, "find_files", json!({"path": root, "older_than_days": wrong}));
            assert!(bad && text.contains("older_than_days"), "{text}");
        }
        let (text, bad) = call(&mut s, "find_files", json!({"path": root, "min_size": 5}));
        assert!(!bad && text.starts_with("(ignored, no such argument: min_size)\n3 Treffer"), "{text}");
        // ein vertippter Ordner kostet nicht die Messung
        let (text, bad) = call(&mut s, "scan_disk", json!({"path": top.join("gibt es nicht").to_str().unwrap()}));
        assert!(bad && text.contains("gibt es nicht") && s.seen.len() == 1, "{text}");
        let long = cut("ü".repeat(99) + "\n" + &"zeile\n".repeat(50_000));
        assert!(long.len() < LONG + 200 && long.contains("more lines left out"), "{}", long.len());
        assert_eq!(cut("kurz".into()), "kurz");
        assert!(call(&mut s, "cleanup_ideas", json!({"path": below})).0.starts_with("Nichts gefunden"));
        assert!(call(&mut s, "find_duplicates", json!({"path": root})).0.starts_with("0 Dateien gibt es mehrfach"));
        // nach der Frist ist der Speicher wieder frei
        std::thread::sleep(FRESH + Duration::from_millis(100));
        s.forget();
        assert!(s.seen.is_empty());
        std::fs::remove_dir_all(&top).unwrap();
    }

    #[test]
    fn laufwerke_und_abbrechen() {
        let (text, bad) = call(&mut Server::default(), "list_drives", json!({}));
        assert!(!bad && text.contains("frei von"), "{text}");
        let mut s = Server::default();
        let current = s.current.clone();
        current.lock().unwrap().now = Some((json!(7), Arc::default()));
        let stopped = || current.lock().unwrap().now.as_ref().unwrap().1.stop.load(Relaxed);
        let cancel = |id: Value| at_once(&json!({"method": "notifications/cancelled", "params": {"requestId": id}}).to_string(), &current);
        // 6 wartet noch: läuft gar nicht erst an, 8 schon
        assert!(cancel(json!(6)).is_none() && cancel(Value::Null).is_none() && !stopped());
        assert!(cancel(json!(7)).is_none() && stopped());
        let list = |id: u32| json!({"id": id, "method": "tools/list"}).to_string();
        assert!(s.line(&list(6)).is_none() && s.line(&list(8)).is_some());
        assert!(current.lock().unwrap().dropped.is_empty());
        (0..500).for_each(|i| _ = cancel(json!(i)));
        assert_eq!(current.lock().unwrap().dropped.len(), 100);
        // die Frage, ob wiz noch lebt, wartet auf keinen Scan
        assert_eq!(at_once(r#"{"id":"p","method":"ping"}"#, &current).unwrap()["id"], "p");
        assert!(at_once(&list(9), &current).is_none() && at_once(r#"{"method":"ping"}"#, &current).is_none());
    }
}
