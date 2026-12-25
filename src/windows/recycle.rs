//! Der Papierkorb von Windows, über `IFileOperation`. Nur dort erfährt wiz vor dem Löschen, ob etwas
//! wirklich im Papierkorb landet: Auf Netzlaufwerken, mit abgeschaltetem Papierkorb oder wenn etwas zu groß
//! für ihn ist, würde Windows es sonst sofort und endgültig löschen, teils ohne zu fragen.
//! Reihenfolge der Funktionen und alle Zahlen stehen in `shobjidl_core.h` und `sherrors.h`.
use super::{odd, wide};
use crate::remove::{LOST, NO_BIN};
use std::cell::Cell;
use std::ffi::c_void;
use std::path::Path;
use std::ptr::{null, null_mut};

type Any = *mut c_void;

#[repr(C)]
#[derive(PartialEq)]
struct Guid(u32, u16, u16, [u8; 8]);
const FILE_OPERATION: Guid = Guid(0x3ad0_5575, 0x8857, 0x4850, [0x92, 0x77, 0x11, 0xb8, 0x5b, 0xdb, 0x8e, 0x09]);
const I_FILE_OPERATION: Guid = Guid(0x947a_ab5f, 0x0a5c, 0x4c13, [0xb4, 0xd6, 0x4b, 0xf7, 0x83, 0x6f, 0xc9, 0xf8]);
const I_SHELL_ITEM: Guid = Guid(0x4382_6d1e, 0xe718, 0x42ee, [0xbc, 0x55, 0xa1, 0xe2, 0x61, 0xc3, 0x7b, 0xfe]);
const I_PROGRESS_SINK: Guid = Guid(0x04b0_f1a7, 0x9490, 0x44bc, [0x96, 0xe1, 0x42, 0x96, 0xa3, 0x12, 0x52, 0xe2]);
const I_UNKNOWN: Guid = Guid(0, 0, 0, [0xc0, 0, 0, 0, 0, 0, 0, 0x46]);

#[link(name = "ole32")]
extern "system" {
    fn CoInitializeEx(reserved: *const c_void, how: u32) -> i32;
    fn CoUninitialize();
    fn CoCreateInstance(class: *const Guid, outer: Any, place: u32, kind: *const Guid, out: *mut Any) -> i32;
}
#[link(name = "shell32")]
extern "system" {
    fn SHCreateItemFromParsingName(path: *const u16, bind: Any, kind: *const Guid, out: *mut Any) -> i32;
    fn SHQueryRecycleBinW(root: *const u16, out: *mut Fill) -> i32;
}
#[link(name = "kernel32")]
extern "system" {
    fn GetDriveTypeW(root: *const u16) -> u32;
    fn GetVolumePathNameW(path: *const u16, out: *mut u16, len: u32) -> i32;
    fn GetVolumeNameForVolumeMountPointW(root: *const u16, out: *mut u16, len: u32) -> i32;
}
#[link(name = "advapi32")]
extern "system" {
    fn RegGetValueW(root: isize, key: *const u16, name: *const u16, kind: u32, found: *mut u32, out: *mut c_void, len: *mut u32) -> i32;
}

/// Ein Objekt von Windows: Es beginnt mit dem Zeiger auf die Liste seiner Funktionen.
struct Object(Any);

impl Object {
    /// Funktion Nummer `n`, umzuwandeln in ihren richtigen Typ.
    unsafe fn at(&self, n: usize) -> *const c_void {
        unsafe { *(*self.0.cast::<*const *const c_void>()).add(n) }
    }
}
impl Drop for Object {
    fn drop(&mut self) {
        unsafe { std::mem::transmute::<*const c_void, unsafe extern "system" fn(Any) -> u32>(self.at(2))(self.0) };
    }
}

/// Solange es das gibt, darf dieser Thread solche Objekte benutzen.
struct Room;
impl Drop for Room {
    fn drop(&mut self) {
        unsafe { CoUninitialize() };
    }
}

/// Hört bei der Arbeit von Windows zu. Liegt auf dem Stapel und lebt länger als der Auftrag.
#[repr(C)]
struct Ear {
    list: *const [*const c_void; 19],
    /// wäre endgültig weg gewesen und wurde deshalb aufgehalten
    refused: Cell<bool>,
    /// so viel liegt jetzt im Papierkorb
    landed: Cell<usize>,
    /// so viel ist gelöscht, liegt aber nicht im Papierkorb
    lost: Cell<usize>,
    /// womit das Löschen endete
    code: Cell<i32>,
}

/// TSF_DELETE_RECYCLE_IF_POSSIBLE
const TO_BIN: u32 = 0x80;
const ABORT: i32 = 0x8000_4004_u32 as i32;

unsafe extern "system" fn ask(this: Any, kind: *const Guid, out: *mut Any) -> i32 {
    let known = unsafe { *kind == I_UNKNOWN || *kind == I_PROGRESS_SINK };
    unsafe { *out = if known { this } else { null_mut() } };
    if known { 0 } else { 0x8000_4002_u32 as i32 }
}
/// Gezählt wird nicht, `Ear` gehört wiz.
unsafe extern "system" fn count(_: Any) -> u32 {
    1
}
unsafe extern "system" fn done(_: Any, _: i32) -> i32 {
    0
}
unsafe extern "system" fn quiet(_: Any) -> i32 {
    0
}
unsafe extern "system" fn work(_: Any, _: u32, _: u32) -> i32 {
    0
}
/// Umbenennen, Verschieben, Kopieren und Anlegen kommen hier nicht vor.
unsafe extern "system" fn other() -> i32 {
    ABORT
}
unsafe extern "system" fn before(this: Any, flags: u32, _: Any) -> i32 {
    let ear = unsafe { &*this.cast::<Ear>() };
    let gone = flags & TO_BIN == 0;
    ear.refused.set(ear.refused.get() || gone);
    if gone { ABORT } else { 0 }
}
unsafe extern "system" fn after(this: Any, _: u32, _: Any, code: i32, new: Any) -> i32 {
    let ear = unsafe { &*this.cast::<Ear>() };
    ear.code.set(code);
    ear.lost.set(ear.lost.get() + (code >= 0 && new.is_null()) as usize);
    ear.landed.set(ear.landed.get() + (code >= 0 && !new.is_null()) as usize);
    0
}

/// SHQUERYRBINFO
#[repr(C)]
struct Fill {
    len: u32,
    size: i64,
    count: i64,
}

/// Das Laufwerk, zu dem dieser Pfad gehört, oder die Freigabe.
fn root(path: &str) -> Option<[u16; 300]> {
    let mut root = [0u16; 300];
    (unsafe { GetVolumePathNameW(wide(path).as_ptr(), root.as_mut_ptr(), 300) } != 0).then_some(root)
}

/// Was der Papierkorb für diesen Ort höchstens fasst und was schon darin liegt, in Bytes. Im Netz gibt es
/// keinen, dort fasst er 0. Braucht bei vollem Papierkorb spürbar Zeit.
pub fn bin_room(path: &str) -> Option<(u64, u64)> {
    const REMOTE: u32 = 4;
    let at = root(path)?;
    if unsafe { GetDriveTypeW(at.as_ptr()) } == REMOTE {
        return Some((0, 0));
    }
    let most = limit(path)? << 20;
    let mut fill = Fill { len: size_of::<Fill>() as u32, size: 0, count: 0 };
    (unsafe { SHQueryRecycleBinW(at.as_ptr(), &mut fill) } >= 0).then_some((most, fill.size.max(0) as u64))
}

/// So viele MB fasst der Papierkorb für diesen Ort höchstens, wie in seinen Eigenschaften eingestellt.
/// 0, wenn er dort abgeschaltet ist.
fn limit(path: &str) -> Option<u64> {
    const USER: isize = 0x8000_0001_u32 as i32 as isize;
    const NUMBER: u32 = 0x10;
    let mut volume = [0u16; 64];
    let root = root(path)?;
    unsafe {
        if GetVolumeNameForVolumeMountPointW(root.as_ptr(), volume.as_mut_ptr(), 64) == 0 {
            return None;
        }
        let volume = String::from_utf16_lossy(&volume);
        let number = |key: &[u16], name: &str| {
            let (mut n, mut len) = (0u32, 4u32);
            (RegGetValueW(USER, key.as_ptr(), wide(name).as_ptr(), NUMBER, null_mut(), (&raw mut n).cast(), &mut len) == 0).then_some(n as u64)
        };
        let key = format!(r"Software\Microsoft\Windows\CurrentVersion\Explorer\BitBucket\Volume\{}", &volume[volume.find('{')?..=volume.find('}')?]);
        let key = wide(&key);
        if number(&key, "NukeOnDelete") == Some(1) { Some(0) } else { number(&key, "MaxCapacity") }
    }
}

/// Liegt hier inzwischen so viel? Hört auf zu zählen, sobald es feststeht.
fn reaches(path: &Path, most: u64) -> bool {
    let Ok(m) = std::fs::symlink_metadata(path) else { return false };
    let mut sum = m.len();
    let mut open = if m.is_dir() { vec![path.to_owned()] } else { vec![] };
    while let Some(dir) = open.pop().filter(|_| sum < most) {
        for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
            match e.file_type() {
                Ok(t) if t.is_dir() => open.push(e.path()),
                Ok(t) if t.is_file() => sum += e.metadata().map_or(0, |m| m.len()),
                _ => {}
            }
        }
    }
    sum >= most
}

/// Passt es in den Papierkorb? Wenn nicht, beginnt die Erklärung mit `NO_BIN`.
pub fn fits(path: &str, size: u64) -> Result<(), String> {
    if odd(path) {
        return Err(format!("{NO_BIN}, Windows kommt mit dem Namen nicht zurecht"));
    }
    // Das merkt Windows erst beim Löschen. Seit dem Scan kann es gewachsen sein, darum wird jede Datei und
    // jeder große Ordner nachgemessen.
    let here = Path::new(path);
    if let Some(mb) = limit(path).filter(|mb| size >> 20 >= *mb || (size >> 18 >= *mb || here.is_file()) && reaches(here, mb << 20)) {
        return Err(if mb == 0 { format!("{NO_BIN}, der ist hier abgeschaltet") } else { format!("{NO_BIN}, der fasst hier höchstens {}", if mb < 1024 { format!("{mb} MB") } else { format!("{} GB", mb / 1024) }) });
    }
    Ok(())
}

/// In den Papierkorb legen, `size` Bytes groß. Geht das nicht, bleibt es liegen, und die Erklärung beginnt
/// mit `NO_BIN`. Ein leerer Text heißt: im Fenster von Windows abgebrochen.
pub fn recycle(path: &str, size: u64) -> Result<(), String> {
    fits(path, size)?;
    let (ear, end, halt) = send(&[path])?;
    if ear.refused.get() {
        return Err(format!("{NO_BIN}, an diesem Ort gibt es keinen"));
    }
    // Übersprungen liegt es noch da, das meldet Windows auch ohne neuen Ort als Erfolg
    let lost = ear.lost.get() > 0;
    if lost && std::fs::symlink_metadata(path).is_err() {
        return Err(LOST.into());
    }
    let step = |code: i32| if code < 0 { Err(words(code)) } else { Ok(()) };
    step(ear.code.get())?;
    step(end)?;
    if halt || lost { Err(String::new()) } else { Ok(()) }
}

/// Viele auf einmal, schon bei 30 Dateien rund 7-mal so schnell wie einzeln (0,23 statt 1,7 s). Jede muss vorher mit `fits` geprüft
/// sein. Liefert, wie viele im Papierkorb ankamen, wie viele nicht (auch Übersprungenes) und ob jemand im
/// Fenster von Windows abgebrochen hat. Was noch daliegt, zeigt erst ein Blick auf die Platte.
pub fn recycle_all(paths: &[&str]) -> (usize, usize, bool) {
    let Ok((ear, end, halt)) = send(paths) else { return (0, 0, false) };
    // wiz selbst bricht auch ab, wenn etwas endgültig weg wäre
    let halt = !ear.refused.get() && (halt || end < 0 && words(end).is_empty());
    (ear.landed.get(), ear.lost.get(), halt)
}

/// Der Auftrag an Windows: was es dabei gemeldet hat, womit es endete, ob abgebrochen wurde.
fn send(paths: &[&str]) -> Result<(Ear, i32, bool), String> {
    const FLAGS: u32 = 0x40 // rückgängig machen können
        | 0x10 // nicht fragen, das hat wiz schon
        | 0x4000 // außer, etwas wäre endgültig weg
        | 0x8_0000; // in den Papierkorb
    let list: [*const c_void; 19] = [
        ask as _, count as _, count as _, quiet as _, done as _, // Anfang und Ende
        other as _, other as _, other as _, other as _, other as _, other as _, // umbenennen, verschieben, kopieren
        before as _, after as _, other as _, other as _, // löschen, anlegen
        work as _, quiet as _, quiet as _, quiet as _,
    ];
    let mut ear = Ear { list: &list, refused: Cell::new(false), landed: Cell::new(0), lost: Cell::new(0), code: Cell::new(0) };
    let step = |code: i32| if code < 0 { Err(words(code)) } else { Ok(()) };
    unsafe {
        step(CoInitializeEx(null(), 2 | 4))?;
        let _room = Room;
        let mut p: Any = null_mut();
        step(CoCreateInstance(&FILE_OPERATION, null_mut(), 0x17, &I_FILE_OPERATION, &mut p))?;
        let op = Object(p);
        let set: unsafe extern "system" fn(Any, u32) -> i32 = std::mem::transmute(op.at(5));
        let delete: unsafe extern "system" fn(Any, Any, *const Ear) -> i32 = std::mem::transmute(op.at(18));
        let go: unsafe extern "system" fn(Any) -> i32 = std::mem::transmute(op.at(21));
        let stopped: unsafe extern "system" fn(Any, *mut i32) -> i32 = std::mem::transmute(op.at(22));
        step(set(op.0, FLAGS))?;
        for path in paths {
            let res = step(SHCreateItemFromParsingName(wide(path).as_ptr(), null_mut(), &I_SHELL_ITEM, &mut p)).and_then(|()| {
                let item = Object(p);
                step(delete(op.0, item.0, &ear))
            });
            // eins von vielen bleibt einfach liegen
            if paths.len() == 1 {
                res?;
            }
        }
        let end = go(op.0);
        let mut halt = 0;
        stopped(op.0, &mut halt);
        drop(op); // ab hier hört niemand mehr zu
        ear.list = null();
        Ok((ear, end, halt != 0))
    }
}

fn words(code: i32) -> String {
    match code as u32 {
        // abgebrochen, zuletzt „Nein“ auf eine Frage von Windows
        0x8027_0000 | 0x8007_04C7 | 0x8000_4004 => String::new(),
        0x8027_0027 | 0x8027_0028 | 0x8007_0020 | 0x8007_0021 => "wird gerade benutzt".into(),
        0x8027_0002 | 0x8027_0021 | 0x8027_0022 | 0x8027_003F | 0x8007_0005 => "Windows erlaubt das Löschen nicht".into(),
        0x8027_0035..=0x8027_003A => NO_BIN.into(),
        0x8027_001D | 0x8027_001E | 0x8007_00CE => format!("{NO_BIN}, der Pfad ist zu lang"),
        0x8007_0002 | 0x8007_0003 | 0x8027_0023 => "gibt es nicht mehr, oder der Pfad ist zu lang".into(),
        x => format!("Windows meldet Fehler {x:#x}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nachmessen() {
        let d = std::env::temp_dir().join(format!("wiz-messen-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(d.join("a/b")).unwrap();
        std::fs::write(d.join("a/eins"), vec![1; 700]).unwrap();
        std::fs::write(d.join("a/b/zwei"), vec![1; 400]).unwrap();
        let m = std::fs::symlink_metadata(&d).unwrap().len();
        assert!(reaches(&d, 1100) && !reaches(&d, 1101 + 3 * m));
        assert!(reaches(&d.join("a/eins"), 700) && !reaches(&d.join("a/eins"), 701) && !reaches(&d.join("fehlt"), 0));
        std::fs::remove_dir_all(&d).unwrap();
    }
}
