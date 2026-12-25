//! Alles, was wiz unter Windows vom System braucht. Die paar Aufrufe sind von Hand beschrieben,
//! das spart ein großes Zusatzpaket.
mod recycle;
pub use recycle::{bin_room, fits, recycle, recycle_all};

use crate::disk::Overlapped;
use crate::ntfs::{u32le, u64le, unix};
use crate::walk::Entry;
use std::cell::RefCell;
use std::ffi::c_void;
use std::ptr::{null, null_mut};

/// Offene Datei, offener Ordner oder Prozess; wird beim Verlassen geschlossen.
struct Handle(isize);

impl Drop for Handle {
    fn drop(&mut self) {
        unsafe { CloseHandle(self.0) };
    }
}

/// SYSTEMTIME: Jahr, Monat, Wochentag, Tag, Stunde, Minute, Sekunde, Millisekunde
type SystemTime = [u16; 8];

#[link(name = "kernel32")]
extern "system" {
    fn CreateFileW(name: *const u16, access: u32, share: u32, security: *const c_void, how: u32, flags: u32, template: isize) -> isize;
    fn CloseHandle(h: isize) -> i32;
    fn GetFileInformationByHandleEx(h: isize, class: u32, out: *mut c_void, len: u32) -> i32;
    fn GetLastError() -> u32;
    fn GetSystemDirectoryW(out: *mut u16, len: u32) -> u32;
    fn SetLastError(code: u32);
    fn GetCompressedFileSizeW(path: *const u16, high: *mut u32) -> u32;
    fn GetDriveTypeW(root: *const u16) -> u32;
    fn MoveFileExW(from: *const u16, to: *const u16, flags: u32) -> i32;
    fn GlobalAlloc(flags: u32, len: usize) -> isize;
    fn GlobalLock(h: isize) -> *mut c_void;
    fn GlobalUnlock(h: isize) -> i32;
    fn GlobalFree(h: isize) -> isize;
    fn GlobalMemoryStatusEx(state: *mut c_void) -> i32;
    fn GetLogicalDriveStringsW(len: u32, out: *mut u16) -> u32;
    fn GetDiskFreeSpaceExW(root: *const u16, mine: *mut u64, total: *mut u64, free: *mut u64) -> i32;
    fn GetVolumeInformationByHandleW(h: isize, name: *mut u16, nlen: u32, serial: *mut u32, maxc: *mut u32, flags: *mut u32, fs: *mut u16, fslen: u32) -> i32;
    fn GetVolumeInformationW(root: *const u16, name: *mut u16, nlen: u32, serial: *mut u32, maxc: *mut u32, flags: *mut u32, fs: *mut u16, fslen: u32) -> i32;
    fn GetCurrentProcess() -> isize;
    fn OpenProcess(access: u32, inherit: i32, pid: u32) -> isize;
    fn GetProcessTimes(h: isize, start: *mut u64, end: *mut u64, kernel: *mut u64, user: *mut u64) -> i32;
    fn TerminateProcess(h: isize, code: u32) -> i32;
    fn WaitForSingleObject(h: isize, ms: u32) -> u32;
    fn FileTimeToSystemTime(time: *const u64, out: *mut SystemTime) -> i32;
    fn DeviceIoControl(h: isize, code: u32, input: *const c_void, ilen: u32, out: *mut c_void, olen: u32, got: *mut u32, wait: *mut Overlapped) -> i32;
    fn SystemTimeToTzSpecificLocalTime(zone: *const c_void, utc: *const SystemTime, local: *mut SystemTime) -> i32;
}

#[link(name = "advapi32")]
extern "system" {
    fn OpenProcessToken(process: isize, access: u32, out: *mut isize) -> i32;
    fn GetTokenInformation(token: isize, class: u32, out: *mut c_void, len: u32, need: *mut u32) -> i32;
}

#[link(name = "shell32")]
extern "system" {
    fn ShellExecuteW(window: isize, verb: *const u16, file: *const u16, args: *const u16, dir: *const u16, show: i32) -> isize;
}

// steht nicht in der Bibliotheksdatei von Windows, nur in der DLL selbst
#[link(name = "shell32", kind = "raw-dylib")]
extern "system" {
    fn SHUpdateRecycleBinIcon() -> i32;
}

/// Text für Windows: UTF-16 mit einer Null am Ende.
pub fn wide(s: &str) -> Vec<u16> {
    let mut w: Vec<u16> = s.encode_utf16().collect();
    w.push(0);
    w
}

/// Frage an einen Treiber. Liefert die Zahl der Bytes in `out`.
pub fn ioctl(h: isize, code: u32, input: &[u64], out: &mut [u64]) -> std::io::Result<usize> {
    let mut got = 0;
    let ok = unsafe { DeviceIoControl(h, code, input.as_ptr().cast(), size_of_val(input) as u32, out.as_mut_ptr().cast(), size_of_val(out) as u32, &mut got, null_mut()) };
    if ok != 0 { Ok(got as usize) } else { Err(std::io::Error::last_os_error()) }
}

#[link(name = "user32")]
extern "system" {
    fn OpenClipboard(window: isize) -> i32;
    fn EmptyClipboard() -> i32;
    fn SetClipboardData(kind: u32, data: isize) -> isize;
    fn CloseClipboard() -> i32;
    fn RegisterClipboardFormatW(name: *const u16) -> u32;
    fn MessageBoxW(window: isize, text: *const u16, title: *const u16, kind: u32) -> i32;
    fn SystemParametersInfoW(what: u32, number: u32, data: *mut c_void, how: u32) -> i32;
    fn GetDpiForSystem() -> u32;
}

/// Platz auf dem Hauptbildschirm ohne die Taskleiste, umgerechnet auf 100 %: links, oben, Breite, Höhe.
pub fn work_area() -> Option<[f32; 4]> {
    let mut r = [0i32; 4]; // SPI_GETWORKAREA: links, oben, rechts, unten
    let (ok, dpi) = unsafe { (SystemParametersInfoW(0x30, 0, r.as_mut_ptr().cast(), 0), GetDpiForSystem()) };
    let [x, y, right, end] = r.map(|v| v as f32 * 96.0 / dpi.max(96) as f32);
    (ok != 0 && right > x && end > y).then_some([x, y, right - x, end - y])
}

/// Eine Fehlermeldung von Windows selbst, für den Fall, dass wiz kein eigenes Fenster (mehr) hat.
pub fn alarm(text: &str) {
    unsafe { MessageBoxW(0, wide(text).as_ptr(), wide("wiz").as_ptr(), 0x1_0010) }; // rotes Zeichen, nach vorn
}

/// So liegen Dateien in der Zwischenablage (DROPFILES): ein Kopf, dann alle Pfade, am Ende eine Null mehr.
fn drop_list(paths: &[String]) -> Vec<u8> {
    let head = [20u32, 0, 0, 0, 1]; // Pfade ab Byte 20, in UTF-16
    head.iter().flat_map(|x| x.to_le_bytes()).chain(paths.iter().flat_map(|p| wide(p)).chain([0]).flat_map(u16::to_le_bytes)).collect()
}

/// Ausschneiden wie im Explorer: Dort eingefügt, verschiebt Windows die Dateien. Hier passiert ihnen noch nichts.
pub fn cut(paths: &[String]) -> bool {
    const FILES: u32 = 15;
    const MOVE: u32 = 2;
    let put = |kind: u32, bytes: &[u8]| unsafe {
        let h = GlobalAlloc(2, bytes.len());
        let to = if h == 0 { null_mut() } else { GlobalLock(h) };
        if to.is_null() {
            return false;
        }
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), to.cast(), bytes.len());
        GlobalUnlock(h);
        // ab hier gehört der Speicher Windows, außer es klappt nicht
        let ok = SetClipboardData(kind, h) != 0;
        if !ok {
            GlobalFree(h);
        }
        ok
    };
    // ein anderes Programm hält sie manchmal kurz fest
    let open = (0..20).any(|i| {
        std::thread::sleep(std::time::Duration::from_millis(if i > 0 { 10 } else { 0 }));
        unsafe { OpenClipboard(0) != 0 }
    });
    if !open {
        return false;
    }
    unsafe { EmptyClipboard() };
    let how = unsafe { RegisterClipboardFormatW(wide("Preferred DropEffect").as_ptr()) };
    // zuerst, dass verschoben wird: Fehlt das, würde der Explorer nur kopieren
    let ok = put(how, &MOVE.to_le_bytes()) && put(FILES, &drop_list(paths));
    unsafe { CloseClipboard() };
    ok
}

/// Verschieben auf demselben Laufwerk, ohne etwas zu überschreiben. `fs::rename` würde es tun.
pub fn shift(from: &std::path::Path, to: &std::path::Path) -> std::io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    let w = |p: &std::path::Path| p.as_os_str().encode_wide().chain([0]).collect::<Vec<u16>>();
    if unsafe { MoveFileExW(w(from).as_ptr(), w(to).as_ptr(), 0) } != 0 { Ok(()) } else { Err(std::io::Error::last_os_error()) }
}

/// Das Bild des Papierkorbs an seinen Inhalt anpassen.
pub fn refresh_bin() {
    unsafe { SHUpdateRecycleBinIcon() };
}

/// Findet Windows unter diesem Pfad etwas anderes? Punkte und Leerzeichen am Ende lässt es weg und trifft
/// so die Datei daneben, und `*` meint alles. Solche Namen kommen von Linux und vom Mac.
pub fn odd(path: &str) -> bool {
    path.split('\\').any(|n| n.ends_with(['.', ' ']) || n.contains(['*', '?', '<', '>', '|', '"', '/'])) && !path.starts_with(r"\\?\")
}

/// Ein Programm, das eine Datei offen hat.
#[derive(Clone, Debug, PartialEq)]
pub struct User {
    pub pid: u32,
    /// Startzeit: Nummern von Prozessen werden wiederverwendet
    start: u64,
    pub name: String,
    /// darf wiz es auf Wunsch beenden?
    pub closable: bool,
    /// ohne eigenes Fenster (Konsole, Hintergrund): lässt sich nicht höflich bitten
    bare: bool,
}

/// RM_PROCESS_INFO
#[repr(C)]
#[derive(Clone)]
struct RmProcess {
    pid: u32,
    start: [u32; 2],
    app: [u16; 256],
    service: [u16; 64],
    kind: u32,
    status: u32,
    session: u32,
    restartable: i32,
}

#[link(name = "rstrtmgr")]
extern "system" {
    fn RmStartSession(h: *mut u32, flags: u32, key: *mut u16) -> u32;
    fn RmEndSession(h: u32) -> u32;
    fn RmRegisterResources(h: u32, nf: u32, files: *const *const u16, na: u32, apps: *const c_void, ns: u32, services: *const c_void) -> u32;
    fn RmGetList(h: u32, need: *mut u32, n: *mut u32, out: *mut RmProcess, why: *mut u32) -> u32;
    fn RmShutdown(h: u32, flags: u32, progress: *const c_void) -> u32;
}

/// Neustart-Manager von Windows: wer hat diese Datei offen? Danach `then` in derselben Sitzung.
fn with_users<T>(path: &str, then: impl FnOnce(u32, Vec<User>) -> T) -> Option<T> {
    let (mut h, mut key) = (0u32, [0u16; 33]);
    if odd(path) {
        return None; // das wären die Programme der Datei daneben
    }
    if unsafe { RmStartSession(&mut h, 0, key.as_mut_ptr()) } != 0 {
        return None;
    }
    let w = wide(path);
    let mut list: Vec<RmProcess> = Vec::new();
    let mut rc = unsafe { RmRegisterResources(h, 1, &w.as_ptr(), 0, null(), 0, null()) };
    if rc == 0 {
        for _ in 0..4 {
            let (mut need, mut n, mut why) = (0u32, list.len() as u32, 0u32);
            rc = unsafe { RmGetList(h, &mut need, &mut n, list.as_mut_ptr(), &mut why) };
            if rc != 234 {
                list.truncate(n as usize);
                break;
            }
            // ERROR_MORE_DATA: mehr Platz schaffen, es können inzwischen noch welche dazukommen
            let empty = RmProcess { pid: 0, start: [0; 2], app: [0; 256], service: [0; 64], kind: 0, status: 0, session: 0, restartable: 0 };
            list = vec![empty; need as usize + 4];
        }
    }
    let out = (rc == 0).then(|| {
        let users = list.iter().map(|p| {
            let name = String::from_utf16_lossy(&p.app[..p.app.iter().position(|&c| c == 0).unwrap_or(0)]);
            // 3 Dienst, 4 Explorer, 1000 für Windows nötig: nie beenden, uns selbst auch nicht
            let closable = !matches!(p.kind, 3 | 4 | 1000) && p.pid > 4 && p.pid != std::process::id();
            User { pid: p.pid, start: (p.start[1] as u64) << 32 | p.start[0] as u64, name, closable, bare: matches!(p.kind, 0 | 5) }
        });
        then(h, users.collect())
    });
    unsafe { RmEndSession(h) };
    out
}

pub fn users(path: &str) -> Vec<User> {
    with_users(path, |_, u| u).unwrap_or_default()
}

/// Genau diesen einen Prozess beenden.
fn end(u: &User) -> Result<(), String> {
    // PROCESS_TERMINATE, PROCESS_QUERY_LIMITED_INFORMATION, SYNCHRONIZE
    let failed = || format!("{} ließ sich nicht beenden", u.name);
    let h = match unsafe { OpenProcess(0x10_1001, 0, u.pid) } {
        0 => return Err(failed()),
        h => Handle(h),
    };
    let mut t = [0u64; 4];
    let [a, b, c, d] = &mut t;
    // Nummer inzwischen an ein anderes Programm vergeben? Dann ist das gemeinte schon zu
    let same = unsafe { GetProcessTimes(h.0, a, b, c, d) } != 0 && t[0] == u.start;
    let ok = !same || unsafe { TerminateProcess(h.0, 1) != 0 && WaitForSingleObject(h.0, 5000) == 0 };
    ok.then_some(()).ok_or_else(failed)
}

/// Die genannten Programme beenden: Fenster erst bitten, nach 30 s erzwingen. Hat inzwischen ein
/// anderes Programm die Datei offen, passiert nichts.
pub fn close_users(path: &str, agreed: &[User]) -> Result<(), String> {
    let other = |now: &[User]| match now.iter().find(|u| !u.closable || !agreed.contains(u)) {
        Some(u) => Err(format!("{} hat die Datei inzwischen auch geöffnet", u.name)),
        None => Ok(()),
    };
    let now = users(path);
    other(&now)?;
    // RmShutdown schickt Konsolenprogrammen Strg+C, und das trifft alles im selben Fenster
    now.iter().filter(|u| u.bare).try_for_each(end)?;
    with_users(path, |h, now| {
        other(&now)?;
        if let Some(u) = now.iter().find(|u| u.bare) {
            return Err(format!("{} hat die Datei noch offen", u.name));
        }
        if now.is_empty() {
            return Ok(());
        }
        match unsafe { RmShutdown(h, 1, null()) } {
            0 => Ok(()),
            code => Err(format!("Das Programm ließ sich nicht beenden (Fehler {code})")),
        }
    })
    .unwrap_or_else(|| Err("Windows konnte die Programme nicht ermitteln".into()))
}

/// Ein Programm ohne Konsolenfenster starten. Mit Fenster wartet es, bis Windows eins aufgemacht hat, je nach
/// Terminal-App sekundenlang.
pub fn quiet(exe: impl AsRef<std::ffi::OsStr>) -> std::process::Command {
    let mut c = std::process::Command::new(exe);
    std::os::windows::process::CommandExt::creation_flags(&mut c, 0x0800_0000);
    c
}

/// Meist `C:\Windows\System32`. Windows selbst gefragt: `SystemRoot` könnte jedes Programm umbiegen, und was wir
/// von dort starten, läuft mit unseren Adminrechten.
pub fn system_dir() -> std::path::PathBuf {
    let mut path = [0u16; 260];
    let n = unsafe { GetSystemDirectoryW(path.as_mut_ptr(), 260) } as usize;
    String::from_utf16_lossy(&path[..n.min(260)]).into()
}

/// Läuft über den Explorer, damit nichts unsere Adminrechte erbt.
fn explorer(args: &str) {
    use std::os::windows::process::CommandExt;
    let _ = std::process::Command::new("explorer.exe").raw_arg(args).spawn();
}
/// Eingebauter Arbeitsspeicher in Bytes, 0 = unbekannt. (MEMORYSTATUSEX: Länge und Last in % stehen vorn)
pub fn memory() -> u64 {
    let mut state = [0u64; 8];
    state[0] = 64;
    if unsafe { GlobalMemoryStatusEx(state.as_mut_ptr().cast()) } == 0 { 0 } else { state[1] }
}

/// Mit dem Standardprogramm öffnen.
pub fn open(path: &str) {
    explorer(&format!("\"{path}\""));
}
/// Im Explorer zeigen.
pub fn show(path: &str) {
    explorer(&format!("/select,\"{path}\""));
}

/// `\\?\c:\x` und `\\pc\c$\x` ausgeschrieben als `c:\x`.
fn local(p: &str) -> String {
    let p = p.strip_prefix(r"\\?\").or(p.strip_prefix(r"\\.\")).unwrap_or(p);
    let share = p.strip_prefix(r"unc\").or(p.strip_prefix(r"\\")).and_then(|s| s.split_once('\\'));
    match share.and_then(|(_, s)| s.split_once(r"$\")) {
        Some((disk, rest)) if disk.len() == 1 => format!(r"{disk}:\{rest}"),
        _ => p.to_owned(),
    }
}

/// Die Grundordner von Windows und das eigene Benutzerprofil sind als Ganzes tabu, einige samt Inhalt.
pub fn protected(path: &str) -> bool {
    let p = local(&path.to_lowercase());
    let env = |k: &str| std::env::var(k).unwrap_or_default().to_lowercase();
    let disk = env("SystemDrive");
    let base = [
        "windows", "users", "program files", "program files (x86)", "programdata", "recovery", "boot", "efi", r"windows\system32", r"windows\syswow64",
        "pagefile.sys", "swapfile.sys", "hiberfil.sys", "system volume information",
    ];
    let deep = [
        r"windows\winsxs", r"windows\servicing", r"windows\installer", r"windows\system32\driverstore", r"windows\system32\drivers", r"windows\system32\config",
        r"programdata\package cache",
    ];
    let within = |r: &str, d: &str| r.strip_prefix(d).is_some_and(|x| x.is_empty() || x.starts_with('\\'));
    // auch die Profile der anderen: Mit Adminrechten läuft wiz vielleicht unter einem anderen Konto als sonst
    let person = |r: &str| r.strip_prefix(r"users\").is_some_and(|name| !name.contains('\\'));
    let home = env("USERPROFILE");
    !home.is_empty() && within(&home, p.trim_end_matches('\\')) || p.strip_prefix(&disk).and_then(|r| r.strip_prefix('\\')).is_some_and(|r| base.contains(&r) || person(r) || deep.iter().any(|d| within(r, d)))
}

/// Ist das einer der Grundordner, nur unter einem anderen Namen, etwa über ein Laufwerk von `subst`? Das zu fragen
/// kostet einen Zugriff, darum erst direkt vor dem Löschen. Eine Verknüpfung dorthin ist keiner.
pub fn vital(path: &str) -> bool {
    static IDS: std::sync::OnceLock<Vec<(u64, u64)>> = std::sync::OnceLock::new();
    let ids = IDS.get_or_init(|| {
        let env = |k: &str| std::env::var(k).unwrap_or_default();
        let disk = env("SystemDrive");
        let base = ["Windows", "Users", "Program Files", "Program Files (x86)", "ProgramData", r"Windows\System32", r"Windows\SysWOW64", r"Windows\Installer", r"ProgramData\Package Cache"];
        let people = std::fs::read_dir(format!(r"{disk}\Users")).into_iter().flatten().flatten().map(|e| e.path().display().to_string());
        base.iter().map(|b| format!(r"{disk}\{b}")).chain([env("USERPROFILE")]).chain(people).filter_map(|p| file_id(&p)).collect()
    });
    open_existing(path, 0x80, 0x0020_0000).and_then(|h| id_of(&h)).is_some_and(|id| ids.contains(&id))
}

/// Läuft wiz mit vollen Adminrechten? (TokenElevation)
pub fn is_admin() -> bool {
    let (mut token, mut full, mut got) = (0isize, 0u32, 0u32);
    if unsafe { OpenProcessToken(GetCurrentProcess(), 8, &mut token) } == 0 {
        return false;
    }
    let token = Handle(token);
    unsafe { GetTokenInformation(token.0, 20, (&raw mut full).cast(), 4, &mut got) != 0 && full != 0 }
}

/// Kennung des angemeldeten Benutzers, `S-1-5-21-…`. So heißt sein Ordner im Papierkorb.
pub fn sid() -> &'static str {
    static SID: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    SID.get_or_init(|| {
        let (mut token, mut got, mut out) = (0isize, 0u32, [0u64; 16]);
        if unsafe { OpenProcessToken(GetCurrentProcess(), 8, &mut token) } == 0 {
            return String::new();
        }
        let token = Handle(token);
        // TokenUser: Zeiger auf die Kennung, die im selben Puffer steht
        if unsafe { GetTokenInformation(token.0, 1, out.as_mut_ptr().cast(), 128, &mut got) } == 0 {
            return String::new();
        }
        let b = unsafe { std::slice::from_raw_parts(out.as_ptr().cast::<u8>(), 128) };
        let at = (out[0] as usize).wrapping_sub(out.as_ptr() as usize);
        if at > 60 || at + 8 + 4 * b[at + 1] as usize > 128 {
            return String::new();
        }
        let mut s = format!("S-{}-{}", b[at], b[at + 2..at + 8].iter().fold(0u64, |a, &x| a << 8 | x as u64));
        for i in 0..b[at + 1] as usize {
            s += &format!("-{}", u32le(b, at + 8 + 4 * i));
        }
        s
    })
}

/// wiz nochmal starten, diesmal mit der Frage von Windows nach Adminrechten. true = es läuft.
pub fn relaunch_admin(args: &str) -> bool {
    std::env::current_exe().is_ok_and(|me| {
        let (verb, me, args) = (wide("runas"), wide(&me.to_string_lossy()), wide(args));
        // alles bis 32 ist eine Fehlernummer, auch das Nein in der Abfrage
        unsafe { ShellExecuteW(0, verb.as_ptr(), me.as_ptr(), args.as_ptr(), null(), 1) > 32 }
    })
}

/// Den belegten Arbeitsspeicher Windows überlassen. Was doch noch gebraucht wird, kommt beim Zugriff zurück.
pub fn rest() {
    #[link(name = "kernel32")]
    extern "system" {
        fn GetCurrentProcess() -> isize;
        fn SetProcessWorkingSetSize(process: isize, min: usize, max: usize) -> i32;
    }
    unsafe { SetProcessWorkingSetSize(GetCurrentProcess(), usize::MAX, usize::MAX) };
}

/// Alle Laufwerke, wie Windows sie nennt: `C:\\`, `D:\\`, …
pub fn drives() -> Vec<String> {
    let mut all = [0u16; 26 * 4 + 1];
    let n = unsafe { GetLogicalDriveStringsW(all.len() as u32, all.as_mut_ptr()) } as usize;
    all[..n.min(all.len())].split(|&c| c == 0).filter(|d| !d.is_empty()).map(String::from_utf16_lossy).collect()
}

/// (gesamt, frei) in Byte
fn disk_space(root: &[u16]) -> Option<(u64, u64)> {
    let (mut total, mut free) = (0, 0);
    let ok = unsafe { GetDiskFreeSpaceExW(root.as_ptr(), null_mut(), &mut total, &mut free) };
    (ok != 0).then_some((total, free))
}

/// Vorhandenes öffnen, ohne andere zu stören; auch Ordner.
fn open_existing(path: &str, access: u32, flags: u32) -> Option<Handle> {
    open_shared(path, access, 7, flags)
}
/// `share`: was andere dabei dürfen, 1 = lesen, 2 = schreiben, 4 = löschen.
fn open_shared(path: &str, access: u32, share: u32, flags: u32) -> Option<Handle> {
    let h = unsafe { CreateFileW(long(path).as_ptr(), access, share, null(), 3, 0x0200_0000 | flags, 0) };
    (h != -1).then_some(Handle(h))
}
/// So darf der Pfad auch länger als 260 Zeichen sein, und Namen wie „nul“ sind nichts Besonderes. Schräge
/// Striche deutet Windows dann nicht mehr um.
pub fn exact(path: &str) -> String {
    let path = &path.replace('/', "\\");
    if path.starts_with(r"\\?\") || path.starts_with(r"\\.\") {
        path.to_owned()
    } else if let Some(unc) = path.strip_prefix(r"\\") {
        format!(r"\\?\UNC\{unc}")
    } else {
        format!(r"\\?\{path}")
    }
}
fn long(path: &str) -> Vec<u16> {
    wide(&exact(path))
}

/// FILE_STANDARD_INFO: belegt, Größe, Anzahl Hardlinks.
fn standard_info(path: &str) -> Option<(u64, u64, u32)> {
    // ohne Datenzugriff; Verknüpfungen nicht folgen
    let h = open_existing(path, 0x80, 0x0020_0000)?;
    let mut o = [0u64; 3];
    let ok = unsafe { GetFileInformationByHandleEx(h.0, 1, o.as_mut_ptr().cast(), 24) };
    (ok != 0).then_some((o[0], o[1], o[2] as u32))
}
/// Was eine gepackte Datei wirklich belegt.
fn packed_size(path: &str) -> u64 {
    let mut high = 0;
    let low = unsafe {
        SetLastError(0);
        GetCompressedFileSizeW(long(path).as_ptr(), &mut high)
    };
    if low == u32::MAX && unsafe { GetLastError() } != 0 { 0 } else { (high as u64) << 32 | low as u64 }
}
/// (Größe, belegt)
pub fn file_size(path: &str) -> Option<(u64, u64)> {
    standard_info(path).map(|x| (x.1, x.0))
}
pub fn link_count(path: &str) -> Option<u32> {
    standard_info(path).map(|x| x.2)
}
/// (Laufwerk, Datei): zwei Namen mit derselben Kennung sind ein und dieselbe Datei. Folgt Verknüpfungen.
pub fn file_id(path: &str) -> Option<(u64, u64)> {
    id_of(&open_existing(path, 0x80, 0)?)
}
/// Wann an der Datei zuletzt irgendetwas geschrieben oder umgestellt wurde. Anders als das Änderungsdatum
/// setzt das kein Programm zurück. 0: Darauf ist hier kein Verlass. USB-Sticks führen es nicht, und viele
/// Netzlaufwerke nennen einfach das Änderungsdatum.
pub fn touched(path: &str) -> i64 {
    let (mut o, mut flags, nul) = ([0i64; 5], 0, std::ptr::null_mut()); // FILE_BASIC_INFO
    let ok = open_existing(path, 0x80, 0).is_some_and(|h| unsafe {
        GetFileInformationByHandleEx(h.0, 0, o.as_mut_ptr().cast(), 40) != 0 && GetVolumeInformationByHandleW(h.0, nul, 0, nul.cast(), nul.cast(), &mut flags, nul, 0) != 0
    });
    // wer ein Änderungsjournal kann (NTFS, ReFS), führt auch diese Zeit
    if ok && flags & 0x0200_0000 != 0 { o[3] } else { 0 }
}
fn id_of(h: &Handle) -> Option<(u64, u64)> {
    let mut o = [0u64; 3]; // FILE_ID_INFO
    let ok = unsafe { GetFileInformationByHandleEx(h.0, 18, o.as_mut_ptr().cast(), 24) };
    (ok != 0).then_some((o[0], o[1]))
}

#[derive(Clone, Debug, Default)]
pub struct DriveInfo {
    /// `C:\\`
    pub root: String,
    /// `C:`
    pub name: String,
    pub label: String,
    pub fs: String,
    pub total: u64,
    pub free: u64,
}

/// So viele Einträge hat das Laufwerk; das sagt Windows vorher nicht.
pub fn entries(_: &std::path::Path) -> u64 {
    0
}

/// Angaben zu einem ganzen Laufwerk (`C:\\`), sonst None.
pub fn drive_info(root: &str) -> Option<DriveInfo> {
    let letter = root.chars().next().filter(|c| root.len() == 3 && c.is_ascii_alphabetic() && root.ends_with(":\\"))?.to_ascii_uppercase();
    let root = format!("{letter}:\\");
    let w = wide(&root);
    let (mut label, mut fs, mut z) = ([0u16; 261], [0u16; 261], [0u32; 3]);
    let [a, b, c] = &mut z;
    unsafe { GetVolumeInformationW(w.as_ptr(), label.as_mut_ptr(), 261, a, b, c, fs.as_mut_ptr(), 261) };
    let (total, free) = disk_space(&w)?;
    let text = |b: &[u16]| String::from_utf16_lossy(&b[..b.iter().position(|&c| c == 0).unwrap_or(0)]);
    Some(DriveInfo { root, name: format!("{letter}:"), label: text(&label), fs: text(&fs), total, free })
}

#[link(name = "ntdll")]
extern "system" {
    fn RtlGetCompressionWorkSpaceSize(kind: u16, whole: *mut u32, part: *mut u32) -> i32;
    fn RtlCompressBuffer(kind: u16, from: *const u8, len: u32, to: *mut u8, room: u32, chunk: u32, got: *mut u32, work: *mut c_void) -> i32;
}

/// So groß wäre das Stück gepackt (XPRESS wie bei `pack`).
pub fn squeeze(b: &[u8]) -> usize {
    const HUFF: u16 = 4;
    let (mut whole, mut part, mut got) = (0, 0, 0);
    let mut out = vec![0u8; b.len()];
    let ok = unsafe {
        RtlGetCompressionWorkSpaceSize(HUFF, &mut whole, &mut part);
        let mut work = vec![0u64; whole as usize / 8 + 1];
        RtlCompressBuffer(HUFF, b.as_ptr(), b.len() as u32, out.as_mut_ptr(), out.len() as u32, 4096, &mut got, work.as_mut_ptr().cast())
    };
    // passt es nicht in denselben Platz, bringt es nichts
    if ok == 0 { got as usize } else { b.len() }
}

/// Kann Windows Dateien dort gepackt speichern? Nur auf eigenen NTFS-Laufwerken; ein NAS nennt sich oft auch so.
pub fn can_pack(path: &str) -> bool {
    const REMOTE: u32 = 4;
    let Some(root) = path.get(..3).filter(|p| p.ends_with(":\\")).map(wide) else { return false };
    let (mut fs, nul) = ([0u16; 16], null_mut::<u16>());
    let ok = unsafe { GetDriveTypeW(root.as_ptr()) != REMOTE && GetVolumeInformationW(root.as_ptr(), nul, 0, null_mut(), null_mut(), null_mut(), fs.as_mut_ptr(), 16) != 0 };
    ok && fs.starts_with(&[78, 84, 70, 83, 0]) // „NTFS“
}

pub enum Packed {
    /// belegt jetzt so viel
    Done(u64),
    /// bleibt, wie sie war: Es brächte nichts, oder sie ist schon so
    Same,
    /// gerade beschrieben oder gesperrt
    Busy,
    /// kein Platz mehr auf dem Laufwerk
    Full,
    /// das kann Windows auf diesem Laufwerk nicht
    Never,
}

/// Liegt die Datei so da, wie `pack` sie ablegt? Kleiner als ihre Größe sind auch Dateien mit Lücken und solche
/// mit der alten NTFS-Komprimierung.
pub fn is_packed(path: &str) -> bool {
    let Some(h) = open_shared(path, 0, 7, 0) else { return false };
    // FSCTL_GET_EXTERNAL_BACKING, Anbieter 2 = einzelne Dateien
    let mut out = [0u64; 4];
    ioctl(h.0, 0x0009_0310, &[], &mut out).is_ok_and(|n| n >= 8) && out[0] >> 32 == 2
}

/// Eine Datei gepackt ablegen lassen (FSCTL_SET_EXTERNAL_BACKING), mit `back` wieder normal. Kehrt erst
/// zurück, wenn sie fertig ist, anhalten lässt sich Windows dabei nicht.
pub fn pack(path: &str, back: bool) -> Packed {
    // schreibt gerade jemand hinein, geht sie so nicht auf
    let Some(h) = open_shared(path, 0x8000_0000, 1 | 4, 0) else { return Packed::Busy };
    // Fassung 1, Anbieter 2 = einzelne Dateien; Fassung 1, Verfahren 3 = XPRESS in Stücken von 16 KB
    let res = if back { ioctl(h.0, 0x0009_0314, &[], &mut []) } else { ioctl(h.0, 0x0009_030C, &[1 | 2 << 32, 1 | 3 << 32, 0], &mut []) };
    drop(h); // erst danach gibt Windows den Rest der letzten Reservierung frei
    match res.map_err(|e| e.raw_os_error()) {
        Ok(_) => Packed::Done(if back { file_size(path).map_or(0, |x| x.1) } else { packed_size(path) }),
        Err(Some(342 | 344)) => Packed::Same, // OBJECT_NOT_EXTERNALLY_BACKED, COMPRESSION_NOT_BENEFICIAL
        Err(Some(112)) => Packed::Full,
        Err(Some(1 | 50)) => Packed::Never, // INVALID_FUNCTION, NOT_SUPPORTED: hier kennt niemand den Auftrag
        Err(_) => Packed::Busy,
    }
}

/// Liegt der Pfad auf einer Festplatte mit beweglichem Kopf? Dort kostet Springen viel Zeit.
pub fn spins(path: &std::path::Path) -> bool {
    let Some(letter) = path.to_str().filter(|p| p.get(1..2) == Some(":")).map(|p| &p[..1]) else { return true };
    let Some(h) = open_existing(&format!(r"\\.\{letter}:"), 0, 0) else { return false };
    // IOCTL_STORAGE_QUERY_PROPERTY, StorageDeviceSeekPenaltyProperty
    let mut out = [0u64; 2];
    ioctl(h.0, 0x002D_1400, &[7, 0], &mut out).is_ok_and(|n| n >= 9) && out[1] & 0xFF != 0
}

/// Seriennummer des Volumes (untere 32 Bit), um ein physisches Laufwerk sicher zuzuordnen.
pub fn volume_serial(letter: char) -> Option<u32> {
    let w = wide(&format!("{letter}:\\"));
    let mut s = 0u32;
    let nul = std::ptr::null_mut();
    (unsafe { GetVolumeInformationW(w.as_ptr(), nul, 0, &mut s, std::ptr::null_mut(), std::ptr::null_mut(), nul, 0) } != 0).then_some(s)
}

/// Unix-Sekunden -> Ortszeit „TT.MM.JJJJ HH:MM“, mit der Sommerzeit des jeweiligen Tages.
pub fn fmt_time(unix: u32) -> String {
    if unix == 0 {
        return String::new();
    }
    let time = (unix as u64 + 11_644_473_600) * 10_000_000;
    let (mut utc, mut here) = (SystemTime::default(), SystemTime::default());
    if unsafe { FileTimeToSystemTime(&time, &mut utc) == 0 || SystemTimeToTzSpecificLocalTime(null(), &utc, &mut here) == 0 } {
        return String::new();
    }
    let [year, month, _, day, hour, minute, ..] = here;
    format!("{day:02}.{month:02}.{year:04} {hour:02}:{minute:02}")
}

/// Platz für einen Schwung Einträge, je Thread einmal. `u64`, weil Windows auf 8 Byte ausrichtet.
#[derive(Default)]
struct Batch {
    raw: Vec<u64>,
    name: String,
}
thread_local! {
    static BATCH: RefCell<Batch> = RefCell::default();
}

/// Diesen Platz wieder hergeben.
pub fn clear() {
    BATCH.take();
}

/// Was mit einem Ordner geschieht, der woanders hinführt.
#[allow(dead_code)]
pub enum Edge {
    Into,
    Show,
    Hide,
}
/// Unter Windows sind das immer Verknüpfungen, sie zählen dort, wo sie hinzeigen.
pub struct Edges;
impl Edges {
    pub fn new(_: &std::path::Path) -> Self {
        Edges
    }
    pub fn at(&self, _: &str) -> Edge {
        Edge::Hide
    }
}

/// Einen Ordner auflisten. Attribut 0x400 steht nur bei echten Verknüpfungen, nicht bei Ordnern aus
/// der Cloud. `ids`: auch die Kennungen, das kann nicht jedes Dateisystem. Liefert, ob er sich ganz
/// lesen ließ, und sein eigenes Datum (0 = unbekannt): Im Ordner darüber steht es erst verspätet.
pub fn list_dir(path: &str, ids: bool, mut f: impl FnMut(Entry)) -> (bool, u32) {
    // FILE_ID_EXTD_DIR_INFO oder FILE_FULL_DIR_INFO: (weiter, von vorn), Name, Art der Verknüpfung
    let ((go_on, from_start), text, tag) = if ids { ((19, 20), 88, 68) } else { ((14, 15), 68, 64) };
    const NO_MORE_FILES: u32 = 18;
    const NOTHING_THERE: u32 = 2; // ganz leeres Laufwerk
    let Some(dir) = open_existing(path, 1, 0) else { return (false, 0) };
    let mut own = 0;
    BATCH.with_borrow_mut(|Batch { raw, name }| {
        raw.resize(32 << 10, 0);
        let len = raw.len() * 8;
        let mut class = from_start;
        loop {
            if unsafe { GetFileInformationByHandleEx(dir.0, class, raw.as_mut_ptr().cast(), len as u32) } == 0 {
                return (matches!(unsafe { GetLastError() }, NO_MORE_FILES | NOTHING_THERE), own);
            }
            class = go_on;
            let mut rest = unsafe { std::slice::from_raw_parts(raw.as_ptr().cast::<u8>(), len) };
            loop {
                let next = u32le(rest, 0) as usize;
                let mut attrs = u32le(rest, 56);
                let chars = rest[text..text + u32le(rest, 60) as usize].chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]]));
                name.clear();
                name.extend(char::decode_utf16(chars).map(|c| c.unwrap_or('\u{FFFD}')));
                // dieses Bit heißt „zeigt woanders hin“
                if attrs & 0x400 != 0 && u32le(rest, tag) & 0x2000_0000 == 0 {
                    attrs &= !0x400;
                }
                let mtime = unix(u64le(rest, 24));
                if name == "." {
                    own = mtime;
                } else if name != ".." {
                    let (size, mut alloc) = (u64le(rest, 40), if attrs & 0x10 != 0 { 0 } else { u64le(rest, 48) });
                    // von Windows gepackt: In der Liste steht 0. Lücken und Dateien in der Cloud belegen wirklich nichts
                    if alloc == 0 && size > 4096 && attrs & (0x10 | 0x200 | 0x400 | 0x1000 | 0x4_0000 | 0x40_0000) == 0 {
                        alloc = packed_size(&format!("{}\\{name}", path.trim_end_matches('\\')));
                    }
                    f(Entry { name, attrs, size, alloc, mtime, twin: 0, id: if ids { u64le(rest, 72) } else { 0 } });
                }
                if next == 0 {
                    break;
                }
                rest = &rest[next..];
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn arbeitsspeicher() {
        let gb = memory() >> 30;
        assert!((1..4096).contains(&gb), "{gb}");
    }

    #[test]
    fn grundordner_sind_geschuetzt() {
        let disk = std::env::var("SystemDrive").unwrap();
        for p in ["Windows", "windows\\System32", "Windows\\WinSxS\\amd64_x\\a.dll", "pagefile.sys", "Users", "Users\\jemand", "Windows\\System32\\DriverStore\\FileRepository", "Windows\\Installer\\1a.msi", "ProgramData\\Package Cache", "Windows\\System32\\config\\SAM"] {
            assert!(protected(&format!("{disk}\\{p}")), "{p}");
            for same in [format!(r"\\?\{disk}\{p}"), format!(r"\\.\{disk}\{p}"), format!(r"\\pc\{}$\{p}", &disk[..1]), format!(r"\\?\UNC\pc\{}$\{p}", &disk[..1])] {
                assert!(protected(&same), "{same}");
            }
        }
        assert!(!protected(r"\\pc\daten$\Windows") && !protected(r"\\pc\daten\Windows"));
        // derselbe Ordner unter einem Namen, den kein Textvergleich kennt
        assert!(vital(&format!(r"\\?\GLOBALROOT\DosDevices\{disk}\Windows")) && vital(&std::env::var("USERPROFILE").unwrap()));
        assert!(!vital(&format!(r"{disk}\Windows\Temp")) && !vital("gibt es nicht"));
        for p in ["Windows\\Temp", "Windows\\WinSxS2", "Windows\\System32\\LogFiles\\x.etl", "Daten\\pagefile.sys", "Users\\jemand\\Videos", "Windows\\System32\\drivers2"] {
            assert!(!protected(&format!("{disk}\\{p}")), "{p}");
        }
    }

    #[test]
    fn lange_pfade_auch_im_netz() {
        let is = |p: &str| String::from_utf16(&long(p)).unwrap();
        for (p, want) in [(r"C:\a", "\\\\?\\C:\\a\0"), (r"\\server\frei\a", "\\\\?\\UNC\\server\\frei\\a\0"), (r"\\?\C:\a", "\\\\?\\C:\\a\0"), (r"\\.\C:", "\\\\.\\C:\0"), (r"C:\a/b", "\\\\?\\C:\\a\\b\0")] {
            assert_eq!(is(p), want);
        }
    }

    #[test]
    fn ordner_wie_die_standardbibliothek() {
        let dir = std::env::var("SystemRoot").unwrap() + r"\System32";
        let look = |ids| {
            let mut all = Vec::new();
            let mut same = true;
            assert!(list_dir(&dir, ids, |e| {
                let sub = e.attrs & 0x10 != 0;
                if ids && sub && all.len() % 50 == 0 {
                    same &= file_id(&format!(r"{dir}\{}", e.name)).is_none_or(|x| x.1 == e.id);
                }
                all.push((e.name.to_owned(), sub, if sub { 0 } else { e.size }));
            }).0);
            assert!(same, "falsche Kennung");
            all.sort();
            all
        };
        let ours = look(false);
        assert!(ours == look(true));
        let mut want: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .flatten()
            .map(|e| {
                let m = e.metadata().unwrap();
                (e.file_name().to_string_lossy().into_owned(), m.is_dir(), if m.is_dir() { 0 } else { m.len() })
            })
            .collect();
        want.sort();
        assert!(ours.len() > 1000 && ours == want);
        assert_eq!(list_dir(r"C:\gibt es nicht", false, |_| ()), (false, 0));
        // Gerade ist etwas verschwunden: Das Datum des Ordners muss sofort stimmen
        let d = std::env::temp_dir().join(format!("wiz-datum-{}", std::process::id()));
        std::fs::create_dir_all(d.join("weg")).unwrap();
        std::fs::remove_dir(d.join("weg")).unwrap();
        let when = unix(std::os::windows::fs::MetadataExt::last_write_time(&std::fs::metadata(&d).unwrap()));
        assert_eq!(list_dir(&d.to_string_lossy(), true, |_| ()), (true, when));
        std::fs::remove_dir(&d).unwrap();
    }

    #[test]
    fn gepackt_ist_nicht_leer() {
        let d = std::env::temp_dir().join(format!("wiz-gepackt-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        let text: Vec<u8> = (0..60_000u32).flat_map(|i| format!("Zeile {}\r\n", i % 977).into_bytes()).collect();
        std::fs::write(d.join("text.txt"), &text).unwrap();
        let done = quiet("compact").args(["/C", "/EXE:XPRESS4K"]).arg(d.join("text.txt")).output();
        let look = || {
            let mut all = Vec::new();
            list_dir(&d.to_string_lossy(), false, |e| all.push((e.name.to_owned(), e.size, e.alloc)));
            all
        };
        let all = look();
        let size = text.len() as u64;
        assert!(done.is_ok_and(|o| o.status.success()) && all.len() == 1 && all[0].1 == size, "{all:?}");
        assert!(all[0].2 > 4096 && all[0].2 < size / 2, "{all:?}");
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn ausgeschnitten() {
        let b = drop_list(&["C:\\Käse".into(), "D:\\b".into()]);
        assert_eq!(b[..20], [20, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1, 0, 0, 0]);
        let text: Vec<u16> = b[20..].chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
        assert_eq!(String::from_utf16(&text).unwrap(), "C:\\Käse\0D:\\b\0\0");
    }

    #[test]
    fn laufwerke_und_zeit() {
        let c = std::env::var("SystemDrive").unwrap() + r"\";
        assert!(drives().contains(&c));
        let i = drive_info(&c).unwrap();
        assert!(i.total > i.free && i.free > 0 && i.fs == "NTFS" && i.root == c);
        assert_eq!(drive_info(r"C:\Windows").map(|d| d.root), None);
        // gleiche Uhrzeit in UTC, einmal Winter, einmal Sommer: höchstens die Sommerzeit liegt dazwischen
        let hour = |t| fmt_time(t)[11..13].parse::<i32>().unwrap();
        assert!([0, 1, -23].contains(&(hour(1_783_339_200) - hour(1_767_700_800))));
        assert_eq!(fmt_time(0), "");
    }
}
