//! Ein geprüftes Update unter Windows einspielen.
//!
//! 1. wizgui lädt Installer und Unterschrift, prüft sie und startet
//!    `wiz.exe --update-install` mit Adminrechten. Danach geht wizgui zu.
//! 2. wiz.exe legt beides mit einer Kopie von sich selbst in `<Programmordner>\.update`
//!    ab, wo nur Admins schreiben dürfen, startet die Kopie und ist fertig.
//! 3. Die Kopie wartet, bis wizgui zu ist, öffnet den Installer so, dass niemand ihn
//!    mehr ändern kann, prüft die Unterschrift noch einmal und lässt Windows installieren.
//!    Dann erneuert sie die Kopie für KI-Agenten und startet wiz neu.
//!
//! Geht etwas schief, bleibt die alte Version: Windows nimmt einen gescheiterten
//! Installer selbst zurück. Was passiert ist, steht in `status.txt` und zeigt
//! wizgui beim nächsten Start.
use std::os::windows::ffi::OsStrExt;
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;

const DIR: &str = ".update";
const MSI: &str = "wiz.msi";

#[link(name = "kernel32")]
extern "system" {
    fn OpenProcess(access: u32, inherit: i32, pid: u32) -> isize;
    fn WaitForSingleObject(h: isize, ms: u32) -> u32;
    fn CloseHandle(h: isize) -> i32;
}
#[link(name = "shell32")]
extern "system" {
    fn ShellExecuteW(hwnd: isize, op: *const u16, file: *const u16, params: *const u16, dir: *const u16, show: i32) -> isize;
}

fn wide(s: &std::ffi::OsStr) -> Vec<u16> {
    s.encode_wide().chain([0]).collect()
}

/// Ordner, in dem wizgui.exe und wiz.exe liegen.
fn home() -> Option<PathBuf> {
    std::env::current_exe().ok()?.parent().map(Path::to_path_buf)
}

/// Lässt sich hier aktualisieren? Nur bei einem installierten wiz, das portable wizgui.exe bleibt außen vor.
pub fn installed() -> bool {
    home().is_some_and(|h| h.join("wiz.exe").is_file() && h.join("wizgui.exe").is_file())
}

/// Schritt 1, aus wizgui: das Einspielen anstoßen. Ok heißt, wizgui soll jetzt zugehen.
pub fn install(msi: &Path, version: &str, admin: bool) -> Result<(), String> {
    let exe = home().map(|h| h.join("wiz.exe")).filter(|e| e.is_file()).ok_or("wiz.exe fehlt neben wizgui.exe")?;
    let args = format!("--update-install \"{}\" {version} {}", msi.display(), std::process::id());
    if admin {
        crate::sys::quiet(&exe).raw_arg(&args).spawn().map_err(|e| format!("wiz.exe ließ sich nicht starten: {e}"))?;
        return Ok(());
    }
    let (verb, exe, args) = (wide("runas".as_ref()), wide(exe.as_os_str()), wide(args.as_ref()));
    // alles bis 32 ist eine Fehlernummer, auch das Nein in der Abfrage von Windows
    if unsafe { ShellExecuteW(0, verb.as_ptr(), exe.as_ptr(), args.as_ptr(), std::ptr::null(), 0) } > 32 {
        Ok(())
    } else {
        Err("Ohne Adminrechte lässt sich nicht installieren. Die Abfrage von Windows bitte mit Ja beantworten".into())
    }
}

/// Schritt 2, in wiz.exe mit Adminrechten. Geht das schief, ist wizgui schon zu: dann kommt es mit dem Grund wieder.
pub fn stage(msi: &Path, version: &str, pid: u32) -> Result<(), String> {
    let base = home().ok_or("Programmordner unbekannt")?;
    let dir = base.join(DIR);
    prepare(&dir, msi, version, pid).inspect_err(|why| {
        closed(pid);
        let _ = std::fs::create_dir_all(&dir);
        status(&dir, false, why);
        let _ = Command::new(base.join("wizgui.exe")).current_dir(&base).spawn();
    })
}

fn prepare(dir: &Path, msi: &Path, version: &str, pid: u32) -> Result<(), String> {
    let _ = std::fs::remove_dir_all(dir);
    std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let copy = |from: &Path, to: &str| std::fs::copy(from, dir.join(to)).map(drop).map_err(|e| format!("{}: {e}", from.display()));
    copy(msi, MSI)?;
    copy(&PathBuf::from(format!("{}.sig", msi.display())), &format!("{MSI}.sig"))?;
    copy(&std::env::current_exe().map_err(|e| e.to_string())?, "helfer.exe")?;
    Command::new(dir.join("helfer.exe")).args(["--update-run", version, &pid.to_string()]).current_dir(dir).creation_flags(0x0800_0000 | 0x0000_0008).spawn().map_err(|e| format!("Helfer: {e}"))?;
    // Die Kopie reicht. Weg darf nur, was wizgui geladen hat, nicht eine Datei von anderswo
    if let Some(from) = msi.parent().filter(|d| d.file_name().is_some_and(|n| n.to_string_lossy().starts_with("wiz-update-"))) {
        let _ = std::fs::remove_file(msi);
        let _ = std::fs::remove_file(format!("{}.sig", msi.display()));
        let _ = std::fs::remove_dir(from);
    }
    Ok(())
}

fn status(dir: &Path, ok: bool, text: &str) {
    let _ = std::fs::write(dir.join("status.txt"), format!("{}\n{text}", if ok { "ok" } else { "fehler" }));
}

/// Auf wizgui warten, sonst wären seine Dateien noch in Gebrauch.
fn closed(pid: u32) {
    unsafe {
        let h = OpenProcess(0x0010_0000, 0, pid);
        if h != 0 {
            WaitForSingleObject(h, 60_000);
            CloseHandle(h);
        }
    }
}

/// Schritt 3, in der Kopie unter `.update`.
pub fn run_helper(version: &str, pid: u32) {
    let Some(dir) = home() else { return };
    let Some(base) = dir.parent().map(Path::to_path_buf) else { return };
    closed(pid);
    let (ok, text) = match apply(&dir, &base, version) {
        Ok(text) => (true, text),
        Err(why) => (false, why),
    };
    status(&dir, ok, &text);
    let _ = Command::new(base.join("wizgui.exe")).current_dir(&base).spawn();
}

fn apply(dir: &Path, base: &Path, version: &str) -> Result<String, String> {
    use std::io::Read;
    let msi = dir.join(MSI);
    // nur noch lesen erlaubt, solange Windows installiert: so lässt sich nichts unterschieben
    let mut hold = std::fs::OpenOptions::new().read(true).share_mode(1).open(&msi).map_err(|e| format!("Installer: {e}"))?;
    let mut data = Vec::new();
    hold.read_to_end(&mut data).map_err(|e| format!("Installer: {e}"))?;
    let sig = std::fs::read_to_string(dir.join(format!("{MSI}.sig"))).unwrap_or_default();
    if !crate::update::verify(version, &data, &sig) {
        return Err("Die Unterschrift des Updates stimmt nicht. Es wurde nichts installiert".into());
    }
    let sys = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into());
    let code = Command::new(format!(r"{sys}\System32\msiexec.exe"))
        .arg("/i")
        .arg(&msi)
        .args(["/qn", "/norestart", "/l*v"])
        .arg(dir.join("installer.log"))
        .status()
        .map_err(|e| format!("Windows Installer ließ sich nicht starten: {e}"))?
        .code()
        .unwrap_or(-1);
    drop(hold);
    let mut text = format!("wiz ist jetzt auf Version {version}.");
    match code {
        0 => {}
        3010 => text += " Ganz fertig ist es nach dem nächsten Neustart von Windows.",
        1618 => return Err("Windows installiert gerade etwas anderes. Später noch einmal versuchen".into()),
        c => return Err(format!("Windows Installer meldet Fehler {c}. Die alte Version ist geblieben")),
    }
    if let Err(why) = refresh_agent_copy(&base.join("wiz.exe")) {
        text += &format!(" Die Kopie für KI-Agenten ließ sich nicht erneuern: {why}");
    }
    Ok(text)
}

/// Die Kopie, die KI-Agenten als MCP-Server starten, läuft oft gerade.
/// Eine laufende Datei lässt sich umbenennen: dann kommt die neue an ihren Platz.
fn refresh_agent_copy(new: &Path) -> Result<(), String> {
    let Some(dir) = std::env::var_os("LOCALAPPDATA").map(|d| PathBuf::from(d).join("Programs").join("wiz")) else { return Ok(()) };
    let exe = dir.join("wiz.exe");
    if !exe.is_file() {
        return Ok(());
    }
    for old in std::fs::read_dir(&dir).into_iter().flatten().flatten() {
        if old.file_name().to_string_lossy().starts_with("wiz-alt-") {
            let _ = std::fs::remove_file(old.path());
        }
    }
    let secs = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
    let aside = dir.join(format!("wiz-alt-{secs}.exe"));
    std::fs::rename(&exe, &aside).map_err(|e| e.to_string())?;
    std::fs::copy(new, &exe).map(drop).map_err(|e| {
        let _ = std::fs::rename(&aside, &exe);
        e.to_string()
    })
}

/// Beim Start von wizgui: wie ist das letzte Update ausgegangen? Räumt danach auf.
pub fn finish_note() -> Option<(String, bool)> {
    let dir = home()?.join(DIR);
    let text = std::fs::read_to_string(dir.join("status.txt")).ok();
    if dir.exists() {
        // der Helfer ist vielleicht noch nicht ganz beendet
        std::thread::spawn(move || {
            for _ in 0..10 {
                if std::fs::remove_dir_all(&dir).is_ok() || !dir.exists() {
                    return;
                }
                std::thread::sleep(std::time::Duration::from_secs(2));
            }
        });
    }
    let (head, rest) = text?.split_once('\n').map(|(a, b)| (a.to_owned(), b.to_owned()))?;
    Some((rest, head != "ok"))
}
