//! Linux-Server ansehen, über Shellport: das kennt die Server, meldet sich an, fragt vor jedem
//! sudo-Befehl nach und behält das Passwort für sich. Auf dem Server laufen nur `find` und `awk`,
//! die lesen und nichts verändern; installiert wird dort nichts.
use crate::names::{Arena, ExtCache, ExtTable, NameWriter};
use crate::tree::{Node, Tree, DIR};
use crate::Progress;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::PathBuf;
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::mpsc::{channel, RecvTimeoutError};
use std::time::{Duration, Instant};

/// Ein Ordner auf einem Server aus Shellport.
#[derive(Clone, Debug, PartialEq)]
pub struct Target {
    pub host: String,
    pub path: String,
    /// angemeldet wird sich schon als root, sudo gibt es dort oft gar nicht
    root: bool,
}

impl Target {
    pub fn label(&self) -> String {
        format!("{}:{}", self.host, self.path)
    }
}

/// Shellport als Hilfsprogramm, gesprochen wird über Ein- und Ausgabe (MCP).
struct Shellport {
    child: Child,
    inp: ChildStdin,
    out: BufReader<ChildStdout>,
}

/// Ein Werkzeug aufrufen. Err = Shellport oder du haben abgelehnt, oder der Befehl ging schief.
fn ask(inp: &mut ChildStdin, out: &mut BufReader<ChildStdout>, tool: &str, args: Value) -> Result<String, String> {
    let gone = "Shellport antwortet nicht";
    let ask = json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {"name": tool, "arguments": args}});
    writeln!(inp, "{ask}").map_err(|_| gone)?;
    let mut line = String::new();
    out.read_line(&mut line).map_err(|_| gone)?;
    let r: Value = serde_json::from_str(&line).map_err(|_| gone)?;
    let r = &r["result"];
    let text = r["content"][0]["text"].as_str().ok_or(gone)?.to_owned();
    if r["isError"] == true { Err(text) } else { Ok(text) }
}

impl Drop for Shellport {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Shellport {
    fn start() -> Result<Self, String> {
        let exe = PathBuf::from(std::env::var_os("LOCALAPPDATA").unwrap_or_default()).join(r"Programs\Shellport\Shellport.exe");
        if !exe.is_file() {
            return Err("für Server wird Shellport gebraucht, es ist nicht installiert".into());
        }
        let mut cmd = Command::new(exe);
        #[cfg(windows)]
        std::os::windows::process::CommandExt::creation_flags(&mut cmd, 0x0800_0000); // kein Konsolenfenster
        let mut child = cmd
            .arg("--mcp")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| format!("Shellport lässt sich nicht starten: {e}"))?;
        let (inp, out) = (child.stdin.take().unwrap(), BufReader::new(child.stdout.take().unwrap()));
        Ok(Shellport { child, inp, out })
    }

    fn call(&mut self, tool: &str, args: Value) -> Result<String, String> {
        ask(&mut self.inp, &mut self.out, tool, args)
    }

    /// Wie `call`, aber „Stoppen“ beendet das Hilfsprogramm und damit die Verbindung.
    fn call_until_stopped(&mut self, tool: &str, args: Value, prog: &Progress) -> Result<String, String> {
        let (tx, rx) = channel::<()>();
        let Shellport { child, inp, out } = self;
        std::thread::scope(|s| {
            s.spawn(move || {
                while rx.recv_timeout(Duration::from_millis(50)) == Err(RecvTimeoutError::Timeout) {
                    if prog.go_on().is_err() {
                        let _ = child.kill();
                        return;
                    }
                }
            });
            let r = ask(inp, out, tool, args);
            drop(tx);
            prog.go_on().and(r)
        })
    }

    /// (Name, Anmeldung als root)
    fn hosts(&mut self) -> Result<Vec<(String, bool)>, String> {
        let v: Value = serde_json::from_str(&self.call("list_hosts", json!({"check": false}))?).map_err(|e| e.to_string())?;
        Ok(v.as_array().into_iter().flatten().filter_map(|h| Some((h["name"].as_str()?.to_owned(), h["user"] == "root"))).collect())
    }
}

/// Meint der Text einen Server? Es reicht, ihn zu nennen: `nas`, `NAS:/volume1`, `was liegt auf dem nas in /volume1`.
pub fn find(text: &str) -> Result<Option<Target>, String> {
    // Shellport gibt es nur für Windows, und Windows-Pfade brauchen es nicht
    if cfg!(not(windows)) || text.contains('\\') || text.trim().is_empty() || text.as_bytes().get(1) == Some(&b':') {
        return Ok(None);
    }
    Ok(pick(text, &Shellport::start()?.hosts()?))
}

fn pick(text: &str, hosts: &[(String, bool)]) -> Option<Target> {
    let low = text.to_lowercase();
    let word = |c: Option<char>| c.is_some_and(|c| c.is_alphanumeric());
    // längster Name zuerst: „NUT Server 2“ vor „NUT Server“
    let (end, (host, root)) = hosts
        .iter()
        .filter_map(|h| {
            let n = h.0.to_lowercase();
            let at = low.match_indices(&n).map(|m| m.0).find(|&a| !word(low[..a].chars().next_back()) && !word(low[a + n.len()..].chars().next()))?;
            Some((at + n.len(), h))
        })
        .max_by_key(|(_, h)| h.0.len())?;
    // der Pfad: direkt hinter dem Namen bis zum Schluss, sonst das erste Wort mit / am Anfang
    let rest = if low.len() == text.len() { text.get(end..) } else { None }.unwrap_or("").trim_start_matches(':').trim();
    let path = if rest.starts_with('/') { rest } else { text.split_whitespace().find(|w| w.starts_with('/')).unwrap_or("/") };
    let path = path.trim_end_matches('/');
    Some(Target { host: host.clone(), path: if path.is_empty() { "/".into() } else { path.into() }, root: *root })
}

/// Was nicht auf den Platten dieses Servers liegt: Netzlaufwerke, Kernel, Arbeitsspeicher.
const SKIP: [&str; 24] = [
    "proc", "sysfs", "devtmpfs", "devpts", "tmpfs", "cgroup", "cgroup2", "cifs", "smb3", "nfs", "nfs4", "fuse.sshfs", "fuse.rclone", "efivarfs",
    "debugfs", "tracefs", "securityfs", "pstore", "bpf", "mqueue", "hugetlbfs", "configfs", "autofs", "nsfs",
];

/// Shellport gibt höchstens 200 KB zurück. Deshalb rechnet der Server die Ordnersummen selbst aus
/// und schickt das Größte zuerst, gepackt; abgeschnitten wird dann nur Kleinkram.
const LIMIT: usize = 180_000;

/// Zeilen: Summe Nummer Elternnummer d|f eigener-Platz Größe Dateien Ordner Zeit /Name
/// Eine Datei steht dabei mit eigener Nummer nach allen Ordnern, ein Ordner immer vor seinem Inhalt.
const AWK: &str = r#"BEGIN { skip = -1; n = 0; k = 0; held = 0; min = 0 }
{
  d = $8 + 0; name = substr($0, index($0, "/") + 1)
  if (skip >= 0) { if (d > skip) next; skip = -1 }
  if ($4 == "d" || $3 > 1) { key = $1 " " $2; if (key in seen) { if ($4 == "d") skip = d; next } seen[key] = 1 }
  t = $7; sub(/\..*/, "", t)
  if ($4 == "d") { n++; at[d] = n; up[n] = d ? at[d-1] : 0; nm[n] = name; tm[n] = t; own[n] = $6 + 0; a[n] = $6 + 0; next }
  if (d == 0) next
  p = at[d-1]; a[p] += $6; s[p] += $5; c[p]++
  if ($6 + 0 < min) next
  k++; held++; fa[k] = $6 + 0; fl[k] = p " f " $6 " " $5 " 1 0 " t " /" name
  while (held > 60000) { min = min ? min * 4 : 8; for (i in fa) if (fa[i] < min) { delete fa[i]; delete fl[i]; held-- } }
}
END {
  for (i = n; i > 1; i--) { p = up[i]; a[p] += a[i]; s[p] += s[i]; c[p] += c[i]; g[p] += g[i] + 1 }
  for (i = 1; i <= n; i++) printf "%.0f %.0f %.0f d %.0f %.0f %.0f %.0f %s /%s\n", a[i], i, up[i], own[i], s[i], c[i], g[i], tm[i], nm[i]
  for (i in fa) printf "%.0f %.0f %s\n", fa[i], n + i, fl[i]
}"#;

fn command(path: &str) -> String {
    let quoted = format!("'{}'", path.replace('\'', r"'\''"));
    let kinds = SKIP.map(|k| format!("-fstype {k}")).join(" -o ");
    // Docker blendet jeden Container noch einmal als „merged“ ein
    format!(
        r"export LC_ALL=C; nice -n 19 find {quoted} \( {kinds} -o -path '*/overlay2/*/merged' -o -path '*/rootfs/overlayfs/*' \) -prune -o -printf '%D %i %n %y %s %b %T@ %d/%f\0' | tr '\n\0' '?\n' | nice -n 19 awk '{AWK}' | sort -k1,1nr -k2,2n | gzip -9 | base64 | tr -d '\n' | head -c {LIMIT}"
    )
}

fn base64(text: &str) -> Vec<u8> {
    let (mut out, mut acc, mut bits) = (Vec::new(), 0u32, 0);
    for c in text.bytes() {
        let v = match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            _ => continue,
        };
        acc = acc << 6 | v as u32;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
        }
    }
    out
}

/// Auspacken, so weit es reicht. Eine angefangene letzte Zeile zählt nicht.
fn unpack(text: &str) -> String {
    let (data, mut out) = (base64(text), Vec::new());
    let _ = flate2::read::GzDecoder::new(&data[..]).read_to_end(&mut out);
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

pub fn scan(to: &Target, prog: &Progress) -> Result<Tree, String> {
    let t0 = Instant::now();
    if to.path.contains('\0') {
        return Err("Pfad enthält ein ungültiges Zeichen".into());
    }
    let mut args = json!({"host": to.host, "command": command(&to.path), "timeout_seconds": 900});
    if !to.root {
        args["reason"] = format!("wiz misst, was in {} Platz braucht. Der Befehl liest nur Namen und Größen und ändert nichts.", to.path).into();
    }
    let text = Shellport::start()?.call_until_stopped(if to.root { "run_command" } else { "run_sudo_command" }, args, prog).map_err(|e| {
        if e.contains("declined") { format!("{}: nicht freigegeben, Shellport wartet 2 Minuten auf dein Ja", to.host) } else { format!("{}: {}", to.host, e.trim()) }
    })?;
    let (out, errs) = text.split_once("--- stdout ---\n").map(|x| x.1).and_then(|x| x.split_once("\n--- stderr ---\n")).ok_or("Antwort von Shellport ist unverständlich")?;
    // zwischendurch Gelöschtes ist kein Fehler
    let bad: Vec<&str> = errs.lines().filter(|l| !l.trim().is_empty() && !l.contains("No such file") && !l.contains("Broken pipe")).collect();
    if errs.contains("unrecognized: -") {
        return Err(format!("{}: dieses Gerät hat nur ein abgespecktes Linux, damit geht es nicht", to.host));
    }
    let mut t = build(&unpack(out), &to.label()).ok_or_else(|| format!("{}: {}", to.host, errs.lines().find(|l| !l.trim().is_empty()).unwrap_or("dort liegt kein solcher Ordner")))?;
    if errs.contains("(timed out)") {
        return Err(format!("{}: nach 15 Minuten noch nicht fertig, bitte einen kleineren Ordner nehmen", to.host));
    }
    t.errors = bad.len() as u64;
    t.method = format!("{} über Shellport{}", to.host, if to.root { "" } else { ", mit sudo" });
    if let Some(b) = bad.first() {
        t.method += &format!(", nicht alles lesbar: {b}");
    }
    t.secs = t0.elapsed().as_secs_f64();
    Ok(t)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn server_im_text_finden() {
        let hosts: Vec<_> = [("NAS", false), ("NUT Server", false), ("NUT Server 2", false), ("Gateway MAX", true)].map(|(n, r)| (n.to_string(), r)).to_vec();
        let p = |t: &str| pick(t, &hosts).map(|t| t.label());
        assert_eq!(p("nas").as_deref(), Some("NAS:/"));
        assert_eq!(p("NAS:/volume1/Meine Filme/").as_deref(), Some("NAS:/volume1/Meine Filme"));
        assert_eq!(p("was braucht auf dem nas in /volume2 Platz?").as_deref(), Some("NAS:/volume2"));
        assert_eq!(p("zeig /var vom nut server 2").as_deref(), Some("NUT Server 2:/var"));
        assert_eq!(p("nut server:/").as_deref(), Some("NUT Server:/"));
        assert!(pick("gateway max", &hosts).unwrap().root);
        assert_eq!(p("Ananas"), None);
        assert_eq!(p("unbekannt:/x"), None);
        assert_eq!(find(r"C:\nas").unwrap(), None);
        assert_eq!(find("c:/nas").unwrap(), None);
    }

    #[test]
    fn pfad_wird_nie_zum_befehl() {
        assert!(command("/a'; rm -rf / #").contains(r"find '/a'\''; rm -rf / #' "));
        assert!(!AWK.contains('\''), "stünde sonst in der Shell offen");
    }

    #[test]
    fn auspacken() {
        use flate2::{write::GzEncoder, Compression};
        assert_eq!(base64("SGFs\nbG8="), b"Hallo");
        let mut z = GzEncoder::new(Vec::new(), Compression::best());
        let long: String = (0..20_000u64).map(|i| format!("{} Zeile\n", i * 7919 % 10_007)).collect();
        z.write_all(long.as_bytes()).unwrap();
        const ABC: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
        let text: String = z.finish().unwrap().chunks(3).flat_map(|c| {
            let v = (c[0] as u32) << 16 | (*c.get(1).unwrap_or(&0) as u32) << 8 | *c.get(2).unwrap_or(&0) as u32;
            (0..c.len() + 1).map(move |i| ABC[(v >> (18 - 6 * i) & 63) as usize] as char)
        }).collect();
        assert_eq!(unpack(&text), long);
        let half = unpack(&text[..text.len() / 2]);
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
