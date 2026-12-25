//! Neue Versionen finden, prüfen und unter Windows installieren.
//!
//! Gefragt wird bei GitHub nach dem neuesten Release. Ein Installer wird nur
//! genommen, wenn er mit dem Schlüssel von wiz unterschrieben ist: der öffentliche
//! Teil steht unten fest im Programm, der private liegt nur beim Herausgeber.
//! So kann auch jemand, der das GitHub-Konto übernimmt, kein falsches Update
//! unterschieben.
use ed25519_dalek::{Signature, VerifyingKey};
use serde_json::Value;
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};

/// Öffentlicher Teil des Schlüssels, mit dem jeder Installer unterschrieben wird.
pub const KEY: &str = "b571bc4704ce71684b3ff4316dc37c5e52281325f0814e836b9c2d4ed50c8c4b";

const FEED: &str = "https://api.github.com/repos/LennyGodart/wiz/releases/latest";
pub const PAGE: &str = "https://github.com/LennyGodart/wiz/releases/latest";

/// Diese Version.
pub fn current() -> &'static str {
    env!("CARGO_PKG_VERSION")
}

#[derive(Clone, Debug, PartialEq)]
pub struct Release {
    pub version: String,
    /// Was ist neu, schon als schlichter Text
    pub notes: String,
    /// Installer und Unterschrift, nur unter Windows gebraucht
    pub msi: Option<(String, u64)>,
    pub sig: Option<String>,
}

/// `a` ist neuer als `b`. Ein Zusatz wie `-test` zählt weniger als die Version ohne.
pub fn newer(a: &str, b: &str) -> bool {
    let split = |v: &str| {
        let v = v.trim().trim_start_matches('v');
        let (nums, pre) = v.split_once('-').map_or((v, None), |(n, p)| (n, Some(p.to_owned())));
        let nums: Vec<u64> = nums.split('.').map(|x| x.parse().unwrap_or(0)).collect();
        (nums, pre)
    };
    let ((mut na, pa), (mut nb, pb)) = (split(a), split(b));
    let n = na.len().max(nb.len());
    na.resize(n, 0);
    nb.resize(n, 0);
    match na.cmp(&nb) {
        std::cmp::Ordering::Equal => match (pa, pb) {
            (None, Some(_)) => true,
            (Some(x), Some(y)) => x > y,
            _ => false,
        },
        o => o == std::cmp::Ordering::Greater,
    }
}

/// Aus der Antwort von GitHub. Installer und Unterschrift heißen `wiz-<Version>.msi(.sig)`.
pub fn parse(json: &str) -> Option<Release> {
    let v: Value = serde_json::from_str(json).ok()?;
    if v["draft"].as_bool() == Some(true) || v["prerelease"].as_bool() == Some(true) {
        return None;
    }
    let version = v["tag_name"].as_str()?.trim_start_matches('v').to_owned();
    // daraus wird ein Dateiname
    if version.len() > 32 || !version.starts_with(|c: char| c.is_ascii_digit()) || !version.bytes().all(|b| b.is_ascii_alphanumeric() || b".-".contains(&b)) {
        return None;
    }
    let asset = |name: &str| {
        v["assets"].as_array()?.iter().find(|a| a["name"].as_str() == Some(name)).map(|a| (a["browser_download_url"].as_str().unwrap_or_default().to_owned(), a["size"].as_u64().unwrap_or(0)))
    };
    let msi_name = format!("wiz-{version}.msi");
    Some(Release {
        notes: plain(v["body"].as_str().unwrap_or_default()),
        msi: asset(&msi_name),
        sig: asset(&format!("{msi_name}.sig")).map(|a| a.0),
        version,
    })
}

/// Der Release-Text ohne Markdown und ohne die Download-Tabelle. Überschriften, also ganz fette Zeilen, behalten ein `# `.
pub fn plain(md: &str) -> String {
    let mut out = Vec::new();
    for line in md.lines() {
        let l = line.trim_end();
        if ["Herunterladen", "Download"].iter().any(|w| l.trim_matches(['*', '#', ' ']).eq_ignore_ascii_case(w)) {
            break;
        }
        let bold = l.strip_prefix("**").and_then(|l| l.strip_suffix("**")).is_some_and(|l| !l.contains("**"));
        let head = if bold || l.starts_with('#') { "# " } else { "" };
        out.push(head.to_owned() + &l.trim_start_matches('#').trim_start().replace("**", "").replace('`', ""));
    }
    while out.last().is_some_and(|l| l.trim().is_empty()) {
        out.pop();
    }
    while out.first().is_some_and(|l| l.trim().is_empty()) {
        out.remove(0);
    }
    out.join("\n")
}

/// Was unterschrieben wird: die Version gehört dazu, damit kein alter Installer als neuer durchgeht.
pub fn message(version: &str, msi: &[u8]) -> Vec<u8> {
    let mut m = format!("wiz-update 1\n{version}\n").into_bytes();
    m.extend_from_slice(msi);
    m
}

pub fn from_hex(s: &str) -> Option<Vec<u8>> {
    let s = s.trim();
    if !s.len().is_multiple_of(2) {
        return None;
    }
    (0..s.len()).step_by(2).map(|i| u8::from_str_radix(s.get(i..i + 2)?, 16).ok()).collect()
}

pub fn to_hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

/// Stimmt die Unterschrift zu Version und Installer, mit dem Schlüssel `key` (hex)?
pub fn verify_with(key: &str, version: &str, msi: &[u8], sig: &str) -> bool {
    let (Some(k), Some(s)) = (from_hex(key).and_then(|k| <[u8; 32]>::try_from(k).ok()), from_hex(sig).and_then(|s| <[u8; 64]>::try_from(s).ok())) else {
        return false;
    };
    VerifyingKey::from_bytes(&k).is_ok_and(|k| k.verify_strict(&message(version, msi), &Signature::from_bytes(&s)).is_ok())
}

pub fn verify(version: &str, msi: &[u8], sig: &str) -> bool {
    verify_with(KEY, version, msi, sig)
}

// ---------- Einstellungen ----------

/// Das Einzige, was wiz sich über einen Neustart merkt.
#[derive(Clone, Debug, PartialEq)]
pub struct Settings {
    /// beim Start nach Updates suchen
    pub on: bool,
    /// diese Version nicht mehr anbieten
    pub skip: String,
}

impl Default for Settings {
    fn default() -> Self {
        Settings { on: true, skip: String::new() }
    }
}

fn settings_file() -> Option<PathBuf> {
    let base = if cfg!(windows) {
        std::env::var_os("APPDATA").map(PathBuf::from)
    } else {
        std::env::var_os("XDG_CONFIG_HOME").map(PathBuf::from).or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))
    };
    Some(base?.join("wiz").join("update.txt"))
}

impl Settings {
    pub fn parse(text: &str) -> Self {
        let mut s = Settings::default();
        for line in text.lines() {
            match line.split_once('=') {
                Some(("suchen", v)) => s.on = v.trim() != "nein",
                Some(("auslassen", v)) => s.skip = v.trim().to_owned(),
                _ => {}
            }
        }
        s
    }
    pub fn text(&self) -> String {
        format!("suchen={}\nauslassen={}\n", if self.on { "ja" } else { "nein" }, self.skip)
    }
    pub fn load() -> Self {
        settings_file().and_then(|f| std::fs::read_to_string(f).ok()).map_or_else(Settings::default, |t| Settings::parse(&t))
    }
    pub fn save(&self) {
        if let Some(f) = settings_file() {
            let _ = f.parent().map(std::fs::create_dir_all);
            let _ = std::fs::write(f, self.text());
        }
    }
}

// ---------- Netz ----------

/// curl gibt es in Windows 10 und 11 und praktisch jedem Linux. So braucht wiz keine eigene Verschlüsselung fürs Netz.
/// `-q`: Eine `.curlrc` im Benutzerordner gilt hier nicht. Sie kann jedes Programm anlegen, und curl läuft mit unseren Rechten.
fn curl(url: &str) -> std::process::Command {
    #[cfg(windows)]
    let mut c = crate::sys::quiet(crate::sys::system_dir().join("curl.exe"));
    #[cfg(not(windows))]
    let mut c = std::process::Command::new("curl");
    c.args(["-q", "-g", "-sSfL", "--proto-redir", "=https", "--connect-timeout", "15", "-A", "wiz-update", "--url", url]).stdin(Stdio::null());
    c
}

/// Eine andere Quelle zum Ausprobieren. Mit Adminrechten nie: Die Variable kann jedes Programm setzen.
fn trial() -> Option<String> {
    std::env::var("WIZ_UPDATE_FEED").ok().filter(|_| !crate::sys::is_admin())
}

/// Gibt es eine neuere Version? Ohne Netz oder bei Fehlern still `None`.
/// Unter Windows nur, wenn Installer und Unterschrift dabei sind.
pub fn check() -> Option<Release> {
    let trial = trial();
    let out = curl(trial.as_deref().unwrap_or(FEED)).args(["--max-time", "15", "-H", "Accept: application/vnd.github+json"]).output().ok()?;
    if !out.status.success() {
        return None;
    }
    let r = parse(&String::from_utf8_lossy(&out.stdout))?;
    let sure = |url: &str| trial.is_some() || url.starts_with("https://");
    let whole = r.msi.as_ref().is_some_and(|m| sure(&m.0)) && r.sig.as_ref().is_some_and(|s| sure(s));
    (newer(&r.version, current()) && (cfg!(not(windows)) || whole)).then_some(r)
}

/// Datei laden nach `to`, bis fertig ist oder `stop` gilt. Den Fortschritt zeigt die Größe von `to`.
/// Kommt eine halbe Minute lang fast nichts mehr, gibt curl auf.
pub fn download(url: &str, to: &std::path::Path, stop: &AtomicBool) -> Result<(), String> {
    let mut c = curl(url).args(["--max-time", "600", "--speed-limit", "1000", "--speed-time", "30", "-o"]).arg(to).stderr(Stdio::piped()).spawn().map_err(|e| format!("curl ließ sich nicht starten: {e}"))?;
    while c.try_wait().map_err(|e| e.to_string())?.is_none() {
        if stop.load(Relaxed) {
            let _ = c.kill();
            let _ = c.wait();
            return Err("Abgebrochen".into());
        }
        std::thread::sleep(std::time::Duration::from_millis(30));
    }
    let out = c.wait_with_output().map_err(|e| e.to_string())?;
    if out.status.success() {
        Ok(())
    } else {
        Err(format!("Laden ging nicht: {}", String::from_utf8_lossy(&out.stderr).trim()))
    }
}

#[cfg(windows)]
pub use crate::install::{finish_note, install, installed, run_helper, stage};

#[cfg(test)]
mod tests {
    use super::*;
    use ed25519_dalek::{Signer, SigningKey};

    #[test]
    fn versionen_vergleichen() {
        assert!(newer("0.2.5", "0.2.4"));
        assert!(newer("v0.10.0", "0.9.9"));
        assert!(newer("0.3", "0.2.9"));
        assert!(!newer("0.2.4", "0.2.4"));
        assert!(!newer("0.2.3", "0.2.4"));
        assert!(newer("0.2.5", "0.2.5-test"));
        assert!(!newer("0.2.5-test", "0.2.5"));
        assert!(newer("0.2.5-test", "0.2.4"));
    }

    #[test]
    fn github_antwort_lesen() {
        let json = r#"{"tag_name":"v0.2.5","draft":false,"prerelease":false,
            "body":"**Schneller**\n\n- Server `scan`\n\n**Herunterladen**\n\n| a | b |",
            "assets":[{"name":"wiz-0.2.5.msi","size":4000,"browser_download_url":"https://x/wiz-0.2.5.msi"},
                      {"name":"wiz-0.2.5.msi.sig","size":128,"browser_download_url":"https://x/wiz-0.2.5.msi.sig"},
                      {"name":"wiz.exe","size":1,"browser_download_url":"https://x/wiz.exe"}]}"#;
        let r = parse(json).unwrap();
        assert_eq!(r.version, "0.2.5");
        assert_eq!(r.notes, "# Schneller\n\n- Server scan");
        assert_eq!(plain("## Neu\n- **F1** hilft, **F2** nicht\n**A** und **B**\n## Download\nx"), "# Neu\n- F1 hilft, F2 nicht\nA und B");
        assert_eq!(r.msi, Some(("https://x/wiz-0.2.5.msi".into(), 4000)));
        assert_eq!(r.sig.as_deref(), Some("https://x/wiz-0.2.5.msi.sig"));
        assert!(parse(&json.replace(r#""draft":false"#, r#""draft":true"#)).is_none());
        assert!(parse("kein json").is_none());
        // aus der Version wird ein Dateiname
        for bad in ["v../x", "v1/2", "v", "vneu", "v1 2", "v1:x"] {
            assert!(parse(&json.replace("v0.2.5", bad)).is_none(), "{bad}");
        }
        assert!(parse(&json.replace("v0.2.5", "v0.3.0-test.1")).is_some());
        let ohne = parse(&json.replace("wiz-0.2.5.msi.sig", "anders")).unwrap();
        assert!(ohne.sig.is_none());
    }

    #[test]
    fn unterschrift_pruefen() {
        let sk = SigningKey::from_bytes(&[7u8; 32]);
        let key = to_hex(sk.verifying_key().as_bytes());
        let msi = b"installer".to_vec();
        let sig = to_hex(&sk.sign(&message("0.2.5", &msi)).to_bytes());
        assert!(verify_with(&key, "0.2.5", &msi, &sig));
        assert!(!verify_with(&key, "0.2.6", &msi, &sig), "andere Version");
        assert!(!verify_with(&key, "0.2.5", b"installeR", &sig), "anderer Inhalt");
        assert!(!verify_with(&key, "0.2.5", &msi, &sig[2..]), "kaputt");
        let fremd = SigningKey::from_bytes(&[8u8; 32]);
        assert!(!verify_with(&to_hex(fremd.verifying_key().as_bytes()), "0.2.5", &msi, &sig), "fremder Schlüssel");
        // der eingebaute Schlüssel ist gültig
        assert!(from_hex(KEY).is_some_and(|k| k.len() == 32 && VerifyingKey::from_bytes(&k.try_into().unwrap()).is_ok()));
    }

    /// Hängt das Netz, muss „Abbrechen“ sofort helfen.
    #[test]
    fn laden_abbrechen() {
        let quiet = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let (url, to) = (format!("http://{}/wiz.msi", quiet.local_addr().unwrap()), std::env::temp_dir().join(format!("wiz-upd-halt-{}", std::process::id())));
        let (stop, start) = (AtomicBool::new(false), std::time::Instant::now());
        std::thread::scope(|s| {
            let job = s.spawn(|| download(&url, &to, &stop));
            // erst wenn curl wirklich auf die Antwort wartet
            let _held = quiet.accept().unwrap();
            stop.store(true, Relaxed);
            assert_eq!(job.join().unwrap(), Err("Abgebrochen".into()));
        });
        assert!(start.elapsed().as_secs() < 10);
        let _ = std::fs::remove_file(to);
    }

    #[test]
    fn einstellungen_merken() {
        assert_eq!(Settings::parse(""), Settings::default());
        let s = Settings { on: false, skip: "0.2.5".into() };
        assert_eq!(Settings::parse(&s.text()), s);
    }
}
