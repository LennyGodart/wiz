//! Ein geprüftes Update unter Windows einspielen.
//!
//! 1. wizgui lädt Installer und Unterschrift, prüft sie und startet
//!    `wiz.exe --update-install` mit Adminrechten. Danach geht wizgui zu.
//! 2. wiz.exe legt beides mit einer Kopie von sich selbst in `<Programmordner>\.update`
//!    ab, startet die Kopie und ist fertig. Unter `Programme` dürfen dort nur Admins schreiben.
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
    fn LoadLibraryExW(name: *const u16, file: isize, flags: u32) -> isize;
    fn GetProcAddress(lib: isize, name: *const std::ffi::c_char) -> Option<unsafe extern "system" fn()>;
    fn FreeLibrary(lib: isize) -> i32;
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

/// Der Ordner, in den Windows wiz installiert hat, wo immer das war. `msi.dll` wird nur dafür geladen.
fn located() -> Option<PathBuf> {
    // steht so auch in installer/wiz.wxs
    const PART: &str = "{CA2A7F9D-D863-5141-B0A2-61C73919146C}";
    type Locate = unsafe extern "system" fn(*const u16, *mut u16, *mut u32) -> i32;
    let (dll, part) = (wide("msi.dll".as_ref()), wide(PART.as_ref()));
    let (mut path, mut n) = ([0u16; 1024], 1024);
    let found = unsafe {
        // nur aus dem Systemordner
        let lib = LoadLibraryExW(dll.as_ptr(), 0, 0x800);
        if lib == 0 {
            return None;
        }
        let ask = GetProcAddress(lib, c"MsiLocateComponentW".as_ptr()).map(|f| std::mem::transmute::<unsafe extern "system" fn(), Locate>(f));
        let state = ask.map(|f| f(part.as_ptr(), path.as_mut_ptr(), &mut n));
        FreeLibrary(lib);
        // 3: liegt auf diesem Rechner
        state == Some(3)
    };
    let exe = PathBuf::from(String::from_utf16_lossy(path.get(..n as usize).filter(|_| found)?));
    exe.parent().filter(|_| exe.is_file()).map(Path::to_path_buf)
}

/// Lässt sich hier aktualisieren? Nur bei einem installierten wiz. Wer die beiden Programme nur irgendwohin kopiert
/// hat, bekäme sonst eine zweite, neue Fassung daneben, und die alte böte das Update immer wieder an.
pub fn installed() -> bool {
    static HERE: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *HERE.get_or_init(|| home().zip(located()).is_some_and(|(a, b)| a.join("wiz.exe").is_file() && a.as_os_str().eq_ignore_ascii_case(&b)))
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
    let base = located().unwrap_or(base);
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
    let code = Command::new(crate::sys::system_dir().join("msiexec.exe"))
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
        // das alte Programm lief noch irgendwo
        3010 => text = format!("Version {version} ist installiert. Ganz fertig ist es erst nach dem nächsten Neustart von Windows."),
        1618 => return Err("Windows installiert gerade etwas anderes. Später noch einmal versuchen".into()),
        c => return Err(format!("Windows Installer meldet Fehler {c}. Die alte Version ist geblieben")),
    }
    if let Err(why) = refresh_agent_copy(&located().unwrap_or(base.into()).join("wiz.exe")) {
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

#[cfg(test)]
#[test]
fn installiert_ist_nur_wer_dort_liegt() {
    // Das Testprogramm liegt nie dort, wo der Installer wiz hingelegt hat
    let place = located();
    println!("wiz ist installiert in {place:?}");
    assert!(!installed() && place.is_none_or(|p| p.join("wizgui.exe").is_file()));
}

/// Beim Start von wizgui: wie ist das letzte Update ausgegangen? Räumt danach auf.
pub fn finish_note() -> Option<(String, bool)> {
    let dir = home()?.join(DIR);
    let text = std::fs::read_to_string(dir.join("status.txt")).ok();
    // Ohne Ergebnis arbeitet der Helfer vielleicht noch, dann bliebe ihm nichts zum Installieren
    let over = || dir.metadata().and_then(|m| m.modified()).is_ok_and(|t| t.elapsed().is_ok_and(|t| t.as_secs() > 3600));
    if text.is_some() || over() {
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
