//! Thin Win32/NT FFI. Only what wiz needs, declared by hand to avoid a big bindings crate.
#![allow(non_snake_case)]

use std::cell::RefCell;
use std::ffi::c_void;
use std::ptr::null;

type Handle = isize;
const INVALID: Handle = -1;
const STATUS_NO_MORE_FILES: i32 = 0x8000_0006u32 as i32;
const STATUS_NO_SUCH_FILE: i32 = 0xC000_000Fu32 as i32;

#[link(name = "kernel32")]
extern "system" {
    fn CreateFileW(name: *const u16, access: u32, share: u32, sa: *const c_void, disp: u32, flags: u32, tmpl: Handle) -> Handle;
    fn CloseHandle(h: Handle) -> i32;
    fn GetDiskFreeSpaceExW(root: *const u16, avail: *mut u64, total: *mut u64, free: *mut u64) -> i32;
    fn GetLogicalDrives() -> u32;
    fn GetFileInformationByHandleEx(h: Handle, class: u32, out: *mut c_void, len: u32) -> i32;
    fn GetVolumeInformationW(root: *const u16, name: *mut u16, nlen: u32, serial: *mut u32, maxc: *mut u32, flags: *mut u32, fs: *mut u16, fslen: u32) -> i32;
    fn OpenProcess(access: u32, inherit: i32, pid: u32) -> Handle;
    fn GetProcessTimes(h: Handle, start: *mut u64, end: *mut u64, kernel: *mut u64, user: *mut u64) -> i32;
    fn TerminateProcess(h: Handle, code: u32) -> i32;
    fn WaitForSingleObject(h: Handle, ms: u32) -> u32;
    fn FileTimeToLocalFileTime(ft: *const u64, out: *mut u64) -> i32;
    fn FileTimeToSystemTime(ft: *const u64, st: *mut u16) -> i32;
}

#[link(name = "ntdll")]
extern "system" {
    fn NtQueryDirectoryFile(
        h: Handle, event: Handle, apc: *const c_void, apc_ctx: *const c_void, iosb: *mut usize,
        buf: *mut c_void, len: u32, class: u32, single: u8, name: *const c_void, restart: u8,
    ) -> i32;
}

#[repr(C)]
struct ShFileOp {
    hwnd: Handle,
    func: u32,
    from: *const u16,
    to: *const u16,
    flags: u16,
    aborted: i32,
    mappings: *mut c_void,
    title: *const u16,
}

#[link(name = "shell32")]
extern "system" {
    fn IsUserAnAdmin() -> i32;
    fn ShellExecuteW(hwnd: Handle, op: *const u16, file: *const u16, params: *const u16, dir: *const u16, show: i32) -> isize;
    fn SHFileOperationW(op: *mut ShFileOp) -> i32;
}

/// Move a file/folder to the Recycle Bin. Windows warns first if it would be deleted permanently.
pub fn recycle(path: &str) -> Result<(), String> {
    let mut from = wide(path);
    from.push(0); // list is double-NUL terminated
    // FO_DELETE; FOF_ALLOWUNDO | FOF_NOCONFIRMATION (we confirm in-app) | FOF_WANTNUKEWARNING
    let mut op = ShFileOp { hwnd: 0, func: 3, from: from.as_ptr(), to: null(), flags: 0x40 | 0x10 | 0x4000, aborted: 0, mappings: std::ptr::null_mut(), title: null() };
    match unsafe { SHFileOperationW(&mut op) } {
        0 if op.aborted == 0 => Ok(()),
        // im Fenster von Windows abgebrochen: kein Fehler, also kein Text
        0 | 0x4C7 | 0x75 => Err(String::new()),
        0x20 | 0x21 => Err("wird gerade benutzt".into()),
        5 | 0x78 => Err("Windows erlaubt das Löschen nicht".into()),
        code => Err(format!("Windows meldet Fehler {code:#x}")),
    }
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
    let h = unsafe { OpenProcess(0x10_1001, 0, u.pid) };
    if h == 0 {
        return Err(format!("{} ließ sich nicht beenden", u.name));
    }
    let mut t = [0u64; 4];
    let [a, b, c, d] = &mut t;
    // Nummer inzwischen an ein anderes Programm vergeben? Dann ist das gemeinte schon zu
    let same = unsafe { GetProcessTimes(h, a, b, c, d) } != 0 && t[0] == u.start;
    let ok = !same || unsafe { TerminateProcess(h, 1) != 0 && WaitForSingleObject(h, 5000) == 0 };
    unsafe { CloseHandle(h) };
    if ok { Ok(()) } else { Err(format!("{} ließ sich nicht beenden", u.name)) }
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

/// Läuft über den Explorer, damit nichts unsere Adminrechte erbt.
fn explorer(args: &str) {
    use std::os::windows::process::CommandExt;
    let _ = std::process::Command::new("explorer.exe").raw_arg(args).spawn();
}
/// Mit dem Standardprogramm öffnen.
pub fn open(path: &str) {
    explorer(&format!("\"{path}\""));
}
/// Im Explorer zeigen.
pub fn show(path: &str) {
    explorer(&format!("/select,\"{path}\""));
}

/// Die Grundordner von Windows und das eigene Benutzerprofil sind als Ganzes tabu.
pub fn protected(path: &str) -> bool {
    let p = path.to_lowercase();
    let env = |k: &str| std::env::var(k).unwrap_or_default().to_lowercase();
    let disk = env("SystemDrive");
    let base = ["windows", "users", "program files", "program files (x86)", "programdata", "recovery", "boot", "efi"];
    p == env("USERPROFILE") || p.strip_prefix(&disk).and_then(|r| r.strip_prefix('\\')).is_some_and(|r| base.contains(&r))
}

pub fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}

pub fn is_admin() -> bool {
    unsafe { IsUserAnAdmin() != 0 }
}

/// Relaunch this exe elevated (UAC prompt). True if it started.
pub fn relaunch_admin(args: &str) -> bool {
    let Ok(exe) = std::env::current_exe() else { return false };
    let (op, exe, args) = (wide("runas"), wide(&exe.to_string_lossy()), wide(args));
    unsafe { ShellExecuteW(0, op.as_ptr(), exe.as_ptr(), args.as_ptr(), null(), 1) > 32 }
}

/// (total, free) bytes of the volume holding `root` (e.g. "C:\").
pub fn disk_space(root: &str) -> Option<(u64, u64)> {
    let w = wide(root);
    let (mut avail, mut total, mut free) = (0u64, 0u64, 0u64);
    (unsafe { GetDiskFreeSpaceExW(w.as_ptr(), &mut avail, &mut total, &mut free) } != 0).then_some((total, free))
}

pub fn drives() -> Vec<String> {
    let m = unsafe { GetLogicalDrives() };
    (0..26u8).filter(|i| m & (1 << i) != 0).map(|i| format!("{}:\\", (b'A' + i) as char)).collect()
}

/// FILE_STANDARD_INFO: belegt, Größe, Anzahl Hardlinks.
fn standard_info(path: &str) -> Option<(u64, u64, u32)> {
    let w = wide(&format!(r"\\?\{path}"));
    // ohne Datenzugriff; Verknüpfungen nicht folgen
    let h = unsafe { CreateFileW(w.as_ptr(), 0x80, 7, null(), 3, 0x0220_0000, 0) };
    if h == INVALID {
        return None;
    }
    let mut o = [0u64; 3];
    let ok = unsafe { GetFileInformationByHandleEx(h, 1, o.as_mut_ptr().cast(), 24) };
    unsafe { CloseHandle(h) };
    (ok != 0).then_some((o[0], o[1], o[2] as u32))
}
/// (Größe, belegt)
pub fn file_size(path: &str) -> Option<(u64, u64)> {
    standard_info(path).map(|x| (x.1, x.0))
}
pub fn link_count(path: &str) -> Option<u32> {
    standard_info(path).map(|x| x.2)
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

/// Angaben zu einem ganzen Laufwerk (`C:\\`), sonst None.
pub fn drive_info(root: &str) -> Option<DriveInfo> {
    let letter = root.chars().next().filter(|c| root.len() == 3 && c.is_ascii_alphabetic() && root.ends_with(":\\"))?.to_ascii_uppercase();
    let root = format!("{letter}:\\");
    let w = wide(&root);
    let (mut label, mut fs, mut z) = ([0u16; 261], [0u16; 261], [0u32; 3]);
    let [a, b, c] = &mut z;
    unsafe { GetVolumeInformationW(w.as_ptr(), label.as_mut_ptr(), 261, a, b, c, fs.as_mut_ptr(), 261) };
    let (total, free) = disk_space(&root)?;
    let text = |b: &[u16]| String::from_utf16_lossy(&b[..b.iter().position(|&c| c == 0).unwrap_or(0)]);
    Some(DriveInfo { root, name: format!("{letter}:"), label: text(&label), fs: text(&fs), total, free })
}

/// Seriennummer des Volumes (untere 32 Bit), um ein physisches Laufwerk sicher zuzuordnen.
pub fn volume_serial(letter: char) -> Option<u32> {
    let w = wide(&format!("{letter}:\\"));
    let mut s = 0u32;
    let nul = std::ptr::null_mut();
    (unsafe { GetVolumeInformationW(w.as_ptr(), nul, 0, &mut s, std::ptr::null_mut(), std::ptr::null_mut(), nul, 0) } != 0).then_some(s)
}

/// Unix-Sekunden -> Ortszeit „TT.MM.JJJJ HH:MM“.
pub fn fmt_time(unix: u32) -> String {
    if unix == 0 {
        return String::new();
    }
    let ft = (unix as u64 + 11_644_473_600) * 10_000_000;
    let (mut local, mut st) = (0u64, [0u16; 8]);
    unsafe {
        if FileTimeToLocalFileTime(&ft, &mut local) == 0 || FileTimeToSystemTime(&local, st.as_mut_ptr()) == 0 {
            return String::new();
        }
    }
    format!("{:02}.{:02}.{:04} {:02}:{:02}", st[3], st[1], st[0], st[4], st[5])
}

thread_local! {
    // u64 storage keeps entries 8-byte aligned as NT requires
    static BUF: RefCell<Vec<u64>> = RefCell::new(vec![0u64; 256 * 1024 / 8]);
}

fn rd32(b: &[u8], o: usize) -> u32 {
    u32::from_le_bytes(b[o..o + 4].try_into().unwrap())
}
fn rd64(b: &[u8], o: usize) -> u64 {
    u64::from_le_bytes(b[o..o + 8].try_into().unwrap())
}

/// List one directory with NtQueryDirectoryFile (FileDirectoryInformation, 256 KB batches).
/// Calls f(name, attributes, size, allocated, last write in unix seconds, 0). Returns false if it couldn't be read.
pub fn list_dir(path: &str, mut f: impl FnMut(&str, u32, u64, u64, u32, u64)) -> bool {
    let full = if path.starts_with(r"\\") { path.to_string() } else { format!(r"\\?\{path}") };
    let w = wide(&full);
    // FILE_LIST_DIRECTORY, share all, OPEN_EXISTING, FILE_FLAG_BACKUP_SEMANTICS (needed for dirs)
    let h = unsafe { CreateFileW(w.as_ptr(), 1, 7, null(), 3, 0x0200_0000, 0) };
    if h == INVALID {
        return false;
    }
    let ok = BUF.with(|b| {
        let mut b = b.borrow_mut();
        let len = b.len() * 8;
        let mut restart = 1u8;
        let mut name16: Vec<u16> = Vec::new();
        loop {
            let mut iosb = [0usize; 2];
            let st = unsafe {
                NtQueryDirectoryFile(h, 0, null(), null(), iosb.as_mut_ptr(), b.as_mut_ptr().cast(), len as u32, 1, 0, null(), restart)
            };
            restart = 0;
            if st == STATUS_NO_MORE_FILES || st == STATUS_NO_SUCH_FILE {
                return true;
            }
            if st < 0 {
                return false;
            }
            let bytes = unsafe { std::slice::from_raw_parts(b.as_ptr().cast::<u8>(), len) };
            let mut off = 0usize;
            loop {
                let e = &bytes[off..];
                let next = rd32(e, 0) as usize;
                let nlen = rd32(e, 60) as usize / 2;
                name16.clear();
                name16.extend((0..nlen).map(|i| u16::from_le_bytes([e[64 + 2 * i], e[65 + 2 * i]])));
                if name16 != [46] && name16 != [46, 46] {
                    let name = String::from_utf16_lossy(&name16);
                    let attrs = rd32(e, 56);
                    let alloc = if attrs & 0x10 != 0 { 0 } else { rd64(e, 48) };
                    f(&name, attrs, rd64(e, 40), alloc, crate::ntfs::unix(rd64(e, 24)), 0);
                }
                if next == 0 {
                    break;
                }
                off += next;
            }
        }
    });
    unsafe { CloseHandle(h) };
    ok
}
