//! Alles, was wiz unter Linux vom System braucht.
use rustix::fs::{statvfs, StatVfs};
use std::collections::HashSet;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// Ein Programm, das eine Datei offen hat. Unter Linux hält das niemanden vom Löschen ab,
/// die Liste bleibt deshalb immer leer.
#[derive(Clone, Debug, PartialEq)]
pub struct User {
    pub name: String,
    pub closable: bool,
}
pub fn users(_: &str) -> Vec<User> {
    Vec::new()
}
pub fn close_users(_: &str, _: &[User]) -> Result<(), String> {
    Ok(())
}

pub fn is_admin() -> bool {
    rustix::process::geteuid().is_root()
}

// ---------- Laufwerke ----------

/// Eine Zeile aus /proc/self/mountinfo.
#[derive(Debug, PartialEq)]
pub struct Mount {
    /// Gerät, z. B. `8:1`
    dev: String,
    /// welcher Ordner des Geräts dort hängt
    root: String,
    pub at: String,
    pub fs: String,
    source: String,
}

/// Leerzeichen und Ähnliches stehen dort als `\040`.
fn unescape(s: &str) -> String {
    let b = s.as_bytes();
    let (mut out, mut i) = (Vec::with_capacity(b.len()), 0);
    while i < b.len() {
        match b.get(i + 1..i + 4).filter(|d| b[i] == b'\\' && d.iter().all(|c| (b'0'..=b'7').contains(c))) {
            Some(d) => {
                out.push(d.iter().fold(0u8, |n, c| n.wrapping_mul(8).wrapping_add(c - b'0')));
                i += 4;
            }
            None => {
                out.push(b[i]);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn parse_mounts(text: &str) -> Vec<Mount> {
    let line = |l: &str| {
        let (a, b) = l.split_once(" - ")?;
        let (a, b): (Vec<&str>, Vec<&str>) = (a.split(' ').collect(), b.split(' ').collect());
        Some(Mount { dev: (*a.get(2)?).into(), root: unescape(a.get(3)?), at: unescape(a.get(4)?), fs: (*b.first()?).into(), source: unescape(b.get(1)?) })
    };
    text.lines().filter_map(line).collect()
}

pub fn mounts() -> Vec<Mount> {
    parse_mounts(&std::fs::read_to_string("/proc/self/mountinfo").unwrap_or_default())
}

/// Echte Platten und Netzlaufwerke, ohne Kernel-Kram, Startpartition und mehrfach Eingehängtes.
fn real(all: Vec<Mount>) -> Vec<Mount> {
    const NET: [&str; 9] = ["nfs", "nfs4", "cifs", "smb3", "9p", "virtiofs", "fuse.sshfs", "fuse.mergerfs", "fuse.rclone"];
    let mut v: Vec<Mount> = all
        .into_iter()
        .filter(|m| m.at == "/" || (m.source.starts_with("/dev/") && m.fs != "squashfs" || m.fs == "zfs" || NET.contains(&&*m.fs)) && m.at != "/boot" && !m.at.starts_with("/boot/") && m.at != "/efi")
        .collect();
    v.sort_by(|a, b| a.at.cmp(&b.at));
    // „/“ kann zweimal vorkommen, es gilt das zuletzt eingehängte
    v.dedup_by(|b, a| a.at == b.at && { std::mem::swap(a, b); true });
    let mut seen = HashSet::new();
    // btrfs zeigt unter demselben Gerät verschiedene Teile, alles andere ist derselbe Inhalt nochmal
    v.retain(|m| seen.insert((m.dev.clone(), if m.fs == "btrfs" { m.root.clone() } else { String::new() })));
    v
}

#[derive(Clone, Debug, Default)]
pub struct DriveInfo {
    /// Pfad, unter dem es hängt
    pub root: String,
    /// kurz, für den Knopf
    pub name: String,
    pub label: String,
    pub fs: String,
    pub total: u64,
    pub free: u64,
}

pub fn drives() -> Vec<String> {
    real(mounts()).into_iter().map(|m| m.at).collect()
}

pub fn drive_info(root: &str) -> Option<DriveInfo> {
    let m = mounts().into_iter().rfind(|m| m.at == root)?;
    let StatVfs { f_frsize, f_blocks, f_bavail, .. } = statvfs(root).ok()?;
    let name = root.rsplit('/').next().filter(|n| !n.is_empty()).unwrap_or("/");
    Some(DriveInfo { root: root.into(), name: name.into(), label: root.into(), fs: m.fs, total: f_blocks * f_frsize, free: f_bavail * f_frsize })
}

/// Hängt unter diesem Pfad ein eigenes Laufwerk?
pub fn mounted_below(path: &Path) -> Option<String> {
    mounts().into_iter().map(|m| m.at).find(|m| Path::new(m).starts_with(path))
}

// ---------- Dateien ----------

/// (Größe, belegt)
pub fn file_size(path: &str) -> Option<(u64, u64)> {
    std::fs::symlink_metadata(path).ok().map(|m| (m.size(), m.blocks() * 512))
}

/// Einen Ordner auflisten: f(Name, Art, Größe, belegt, Änderung in Unix-Sekunden, Kennung bei mehreren Namen).
/// Art 0x10 = Ordner, 0x400 = dort hängt ein anderes Laufwerk. Liefert false, wenn er sich nicht lesen lässt.
pub fn list_dir(path: &str, mut f: impl FnMut(&str, u32, u64, u64, u32, u64)) -> bool {
    let (Ok(me), Ok(list)) = (std::fs::metadata(path), std::fs::read_dir(path)) else { return false };
    let mut ok = true;
    for e in list {
        let Ok(e) = e else {
            ok = false;
            break;
        };
        // zwischendurch gelöscht: kein Fehler
        let Ok(m) = e.metadata() else { continue };
        let kind = match (m.is_dir(), m.dev() == me.dev()) {
            (true, true) => 0x10,
            (true, false) => 0x410,
            _ => 0,
        };
        let twin = if !m.is_dir() && m.nlink() > 1 { m.ino() } else { 0 };
        f(&e.file_name().to_string_lossy(), kind, m.size(), m.blocks() * 512, m.mtime().clamp(0, u32::MAX as i64) as u32, twin);
    }
    ok
}

/// Was sich nie als Ganzes löschen lässt: die Grundordner des Systems, Benutzerordner, eingehängte Laufwerke.
pub fn protected(path: &str) -> bool {
    const BASE: [&str; 22] = [
        "bin", "boot", "dev", "efi", "etc", "home", "lib", "lib32", "lib64", "media", "mnt", "nix", "opt", "proc", "root", "run", "sbin", "snap", "srv", "sys", "usr", "var",
    ];
    let parts: Vec<&str> = path.split('/').filter(|p| !p.is_empty()).collect();
    let base = match parts[..] {
        [] => true,
        [a] => BASE.contains(&a) || a == "tmp",
        ["usr" | "home" | "boot" | "media", _] | ["var", "lib" | "log" | "cache" | "spool" | "tmp"] => true,
        _ => false,
    };
    let home = std::env::var("HOME").is_ok_and(|h| !h.is_empty() && Path::new(&h).starts_with(path));
    base || home || mounted_below(Path::new(path)).is_some()
}

// ---------- Öffnen ----------

fn launch(cmd: &str, args: &[&str]) -> bool {
    Command::new(cmd).args(args).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).status().is_ok_and(|s| s.success())
}

/// Mit dem Standardprogramm öffnen.
pub fn open(path: &str) {
    let p = path.to_owned();
    std::thread::spawn(move || launch("xdg-open", &[&p]));
}

/// Pfad oder URI: alles außer einfachen Zeichen als %XX.
pub fn percent(path: &str) -> String {
    let plain = |b: u8| b.is_ascii_alphanumeric() || b"/-_.~".contains(&b);
    path.bytes().map(|b| if plain(b) { (b as char).to_string() } else { format!("%{b:02X}") }).collect()
}

/// Im Dateimanager zeigen, möglichst mit Auswahl; sonst nur den Ordner öffnen.
pub fn show(path: &str) {
    let p = PathBuf::from(path);
    std::thread::spawn(move || {
        let list = format!("array:string:file://{}", percent(&p.to_string_lossy()));
        let bus = ["--session", "--print-reply", "--dest=org.freedesktop.FileManager1", "/org/freedesktop/FileManager1", "org.freedesktop.FileManager1.ShowItems", &list, "string:"];
        if !launch("dbus-send", &bus) {
            let dir = p.parent().unwrap_or(&p);
            launch("xdg-open", &[&dir.to_string_lossy()]);
        }
    });
}

/// Ortszeit: Jahr, Monat, Tag, Stunde, Minute, Sekunde.
pub fn local(unix: i64) -> [i32; 6] {
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    unsafe { libc::localtime_r(&(unix as _), &mut tm) };
    [tm.tm_year + 1900, tm.tm_mon + 1, tm.tm_mday, tm.tm_hour, tm.tm_min, tm.tm_sec]
}

/// Unix-Sekunden -> Ortszeit „TT.MM.JJJJ HH:MM“.
pub fn fmt_time(unix: u32) -> String {
    if unix == 0 {
        return String::new();
    }
    let [y, mo, d, h, mi, _] = local(unix as i64);
    format!("{d:02}.{mo:02}.{y:04} {h:02}:{mi:02}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn laufwerke_aus_mountinfo() {
        let text = "22 1 8:2 / / rw,relatime shared:1 - ext4 /dev/sda2 rw
23 22 0:5 / /proc rw - proc proc rw
24 22 8:1 / /boot/efi rw shared:2 - vfat /dev/sda1 rw
25 22 8:17 / /mnt/Meine\\040Filme rw - xfs /dev/sdb1 rw
26 22 8:2 /var/lib/docker/x /etc/hosts rw - ext4 /dev/sda2 rw
27 22 7:3 / /snap/core/1 ro - squashfs /dev/loop3 ro
28 22 0:50 / /mnt/nas rw - cifs //nas/daten rw
29 22 0:31 /@home /home rw - btrfs /dev/sdc1 rw
30 22 0:31 /@data /data rw - btrfs /dev/sdc1 rw
kaputte zeile";
        let m: Vec<String> = real(parse_mounts(text)).into_iter().map(|m| m.at).collect();
        assert_eq!(m, ["/", "/data", "/home", "/mnt/Meine Filme", "/mnt/nas"]);
    }

    #[test]
    fn grundordner_sind_geschuetzt() {
        for p in ["/", "/usr", "/usr/lib", "/home", "/home/jemand", "/var/lib", "/proc"] {
            assert!(protected(p), "{p}");
        }
        let home = std::env::var("HOME").unwrap();
        assert!(protected(&home));
        assert!(!protected("/home/jemand/Filme") && !protected("/var/lib/docker/x") && !protected("/daten"));
        assert_eq!(percent("/a b/ü,c.txt"), "/a%20b/%C3%BC%2Cc.txt");
    }
}
