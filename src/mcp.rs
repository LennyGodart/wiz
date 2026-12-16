//! wiz als Werkzeug für KI-Agenten (MCP): eine JSON-Nachricht je Zeile, hinein über die Eingabe,
//! Antworten über die Ausgabe.
use serde_json::{json, Value};
use std::io::{BufRead, Write};
use std::time::Instant;
use wiz::remote::{self, Target};
use wiz::{report, scan, Progress, Tree};

#[cfg(windows)]
const ABOUT: &str = "Scan a folder or drive and report what takes up space: total size, folder tree sorted by size, and the biggest files. Read-only. Works on this Windows PC ('C:', 'C:\\Users') and on the Linux servers saved in Shellport, written as 'name:/path' (names as in Shellport's list_hosts, e.g. 'NAS:/volume1'). Servers are measured through the wiz plugin in Shellport, with sudo, so it sees everything; unless the person allowed it for good, Shellport asks them first, which can take a while. Scan a whole server or volume once, then ask for its subfolders: those answers come from the same scan without measuring again.";
#[cfg(not(windows))]
const ABOUT: &str = "Scan a folder or drive of this computer and report what takes up space: total size, folder tree sorted by size, and the biggest files. Read-only. Stays on the file system of the given folder; folders the current user may not read are counted as unreadable.";
const PATH: &str = if cfg!(windows) { "Folder or drive to scan, e.g. 'C:', 'C:\\Users' or 'NAS:/volume1'" } else { "Folder to scan, e.g. '/' or '/home'" };

/// So lange gilt die Messung eines Servers für Fragen nach seinen Unterordnern.
const FRESH: u64 = 30 * 60;

/// Wie ausführlich der Bericht wird.
struct Detail {
    depth: usize,
    top: usize,
    files: usize,
}

impl Detail {
    fn of(args: &Value) -> Self {
        let n = |key: &str, usual: usize| args[key].as_u64().map_or(usual, |n| n as usize);
        Detail { depth: n("depth", 2), top: n("top", 15), files: n("files", 20) }
    }
    fn print(&self, t: &Tree, from: u32) -> String {
        report(t, from, self.depth, self.top, self.files)
    }
}

/// Die letzte Messung eines Servers. Eine neue dauert und braucht vielleicht eine Freigabe.
struct Seen {
    server: Target,
    tree: Tree,
    at: Instant,
}

impl Seen {
    /// Liegt der gefragte Ordner in dieser Messung?
    fn folder(&self, want: &Target) -> Option<u32> {
        if !self.server.host.eq_ignore_ascii_case(&want.host) || self.at.elapsed().as_secs() > FRESH {
            return None;
        }
        let below = want.path.strip_prefix(self.server.path.trim_end_matches('/'))?;
        if !below.is_empty() && !below.starts_with('/') {
            return None; // /var und /variante haben nur den Anfang gemeinsam
        }
        below.split('/').filter(|name| !name.is_empty()).try_fold(self.tree.root, |dir, name| {
            self.tree.kids(dir).iter().copied().find(|&k| self.tree.is_dir(k) && self.tree.name(k) == name)
        })
    }
}

#[derive(Default)]
struct Server {
    seen: Option<Seen>,
}

/// Fehler der Schnittstelle selbst, im Gegensatz zu einem Scan, der nicht ging.
struct Refused(i32, String);

impl Server {
    fn measure(&mut self, args: &Value) -> Result<String, String> {
        let path = args["path"].as_str().ok_or("'path' is missing")?;
        let detail = Detail::of(args);
        let server = if wiz::fix_drive(path).is_dir() { None } else { remote::find(path)? };
        let Some(server) = server else {
            let t = scan(path, &Progress::default())?;
            return Ok(detail.print(&t, t.root));
        };
        if args["fresh"] != true {
            if let Some((seen, id)) = self.seen.as_ref().and_then(|s| Some((s, s.folder(&server)?))) {
                return Ok(format!("{}(gemessen vor {} min, neu messen mit fresh)\n", detail.print(&seen.tree, id), seen.at.elapsed().as_secs() / 60));
            }
        }
        let tree = remote::scan(&server, &Progress::default())?;
        let text = detail.print(&tree, tree.root);
        self.seen = Some(Seen { server, tree, at: Instant::now() });
        Ok(text)
    }

    fn answer(&mut self, method: &str, params: &Value) -> Result<Value, Refused> {
        match method {
            "initialize" => Ok(json!({
                "protocolVersion": params["protocolVersion"].as_str().unwrap_or("2025-06-18"),
                "serverInfo": {"name": "wiz", "version": env!("CARGO_PKG_VERSION")},
                "capabilities": {"tools": {}},
            })),
            "ping" => Ok(json!({})),
            "tools/list" => Ok(json!({"tools": [tool()]})),
            "tools/call" if params["name"] == "scan_disk" => {
                let (text, failed) = match self.measure(&params["arguments"]) {
                    Ok(text) => (text, false),
                    Err(why) => (why, true),
                };
                Ok(json!({"content": [{"type": "text", "text": text}], "isError": failed}))
            }
            "tools/call" => Err(Refused(-32602, format!("unknown tool {}", params["name"]))),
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
            Ok(ask) => (ask.get("id")?.clone(), self.answer(ask["method"].as_str().unwrap_or_default(), &ask["params"])),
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

fn tool() -> Value {
    let number = |about: &str| json!({"type": "integer", "description": about});
    let mut t = json!({
        "name": "scan_disk",
        "description": ABOUT,
        "annotations": {"readOnlyHint": true},
        "inputSchema": {"type": "object", "required": ["path"], "properties": {
            "path": {"type": "string", "description": PATH},
            "depth": number("Folder tree depth to show (default 2)"),
            "top": number("Entries shown per folder (default 15)"),
            "files": number("How many biggest files to list (default 20)"),
        }},
    });
    if cfg!(windows) {
        t["inputSchema"]["properties"]["fresh"] = json!({"type": "boolean", "description": "Servers only: measure again instead of using the last scan"});
    }
    t
}

/// Läuft, bis die Eingabe endet.
pub fn serve() {
    let (mut server, mut out) = (Server::default(), std::io::stdout().lock());
    for line in std::io::stdin().lock().lines().map_while(Result::ok) {
        if let Some(reply) = server.line(&line) {
            if writeln!(out, "{reply}").and_then(|()| out.flush()).is_err() {
                return; // niemand hört mehr zu
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
}
