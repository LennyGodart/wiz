use wiz::{init_pool, report};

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
                        Some(p) => Ok(match report(p, n("depth", 2), n("top", 15), n("files", 20)) {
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

fn main() {
    init_pool();
    let mut path = String::from(".");
    let (mut depth, mut k, mut nfiles) = (2usize, 15usize, 20usize);
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        let mut num = |flag: &str| -> usize {
            args.next().and_then(|v| v.parse().ok()).unwrap_or_else(|| {
                eprintln!("{flag} needs a number");
                std::process::exit(2)
            })
        };
        match a.as_str() {
            "-d" | "--depth" => depth = num("--depth"),
            "-k" | "--top" => k = num("--top"),
            "-f" | "--files" => nfiles = num("--files"),
            "--mcp" => return mcp(),
            "-h" | "--help" => {
                println!("wiz [PATH] [-d DEPTH=2] [-k ENTRIES_PER_DIR=15] [-f BIGGEST_FILES=20]\nwiz --mcp   run as MCP server on stdio\nwizgui      window version");
                return;
            }
            _ => path = a,
        }
    }
    match report(&path, depth, k, nfiles) {
        Ok(t) => print!("{t}"),
        Err(e) => {
            eprintln!("{e}");
            std::process::exit(1);
        }
    }
}
