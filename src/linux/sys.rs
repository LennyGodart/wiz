//! Alles, was wiz unter Linux vom System braucht.
use crate::walk::Entry;
use rustix::fs::{statvfs, StatVfs};
use std::collections::{HashMap, HashSet};
use std::os::fd::AsRawFd;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Mutex;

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

impl Mount {
    /// Echte Platte oder Netzlaufwerk, kein Kernel-Kram.
    fn is_disk(&self) -> bool {
        const NET: [&str; 9] = ["nfs", "nfs4", "cifs", "smb3", "9p", "virtiofs", "fuse.sshfs", "fuse.mergerfs", "fuse.rclone"];
        self.source.starts_with("/dev/") && self.fs != "squashfs" || self.fs == "zfs" || NET.contains(&&*self.fs)
    }
}

/// Die Laufwerke für die Knöpfe oben: ohne Startpartition und mehrfach Eingehängtes.
fn real(all: Vec<Mount>) -> Vec<Mount> {
    let mut v: Vec<Mount> = all
        .into_iter()
        .filter(|m| m.at == "/" || m.is_disk() && m.at != "/boot" && !m.at.starts_with("/boot/") && m.at != "/efi")
        .collect();
    v.sort_by(|a, b| a.at.cmp(&b.at));
    // „/“ kann zweimal vorkommen, es gilt das zuletzt eingehängte
    v.dedup_by(|b, a| a.at == b.at && { std::mem::swap(a, b); true });
    let mut seen: Vec<(String, String, String)> = Vec::new();
    v.retain(|m| {
        // btrfs zeigt unter demselben Gerät verschiedene Teile. Liegt einer unter dem anderen, zählt der
        // Scan von oben ihn mit (Fedora: / und /home). Alles andere ist derselbe Inhalt nochmal.
        let again = seen.iter().any(|(dev, root, at)| *dev == m.dev && (m.fs != "btrfs" || *root == m.root || Path::new(&m.at).starts_with(at)));
        seen.push((m.dev.clone(), m.root.clone(), m.at.clone()));
        !again
    });
    v
}

/// Was mit einem Ordner geschieht, in dem ein anderes Dateisystem anfängt.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Edge {
    /// gehört zum selben Laufwerk, mitzählen
    Into,
    /// eigenes Laufwerk: zeigen, aber nicht mitzählen
    Show,
    /// Kernel, Schnappschüsse, schon Gezähltes
    Hide,
}

/// Die Grenzen unterhalb eines Ordners.
pub struct Edges {
    top: PathBuf,
    /// derselbe Ordner ohne Verknüpfungen, so wie er in der Liste der Laufwerke steht
    real: PathBuf,
    disks: HashSet<PathBuf>,
    mounts: HashSet<PathBuf>,
    /// Ordner desselben Laufwerks, die hier ein zweites Mal hängen (mount --bind)
    again: HashSet<PathBuf>,
    /// btrfs: jeder Teil hat eine eigene Gerätenummer. Hier steht, unter welchem Pfad er zählt.
    parts: Option<HashMap<u64, PathBuf>>,
    seen: Mutex<HashSet<u64>>,
}

/// Wo ein anderer Teil desselben Laufwerks noch einmal hängt. NixOS hängt `/nix/store` auf sich selbst ein, um es zu
/// schützen: Das ist derselbe Ort und kein zweiter.
fn twice(all: &[Mount]) -> impl Iterator<Item = &Path> {
    all.iter().filter_map(|m| {
        let at = Path::new(&m.at);
        let up = all.iter().filter(|q| at.parent().is_some_and(|p| p.starts_with(&q.at))).max_by_key(|q| q.at.len())?;
        let here = Path::new(&up.root).join(at.strip_prefix(&up.at).ok()?);
        (up.dev == m.dev && here != Path::new(&m.root)).then_some(at)
    })
}

fn dev(p: &Path) -> Option<u64> {
    std::fs::symlink_metadata(p).ok().map(|m| m.dev())
}

impl Edges {
    pub fn new(top: &Path) -> Self {
        let real = top.canonicalize().unwrap_or_else(|_| top.into());
        let all = mounts();
        let home = all.iter().filter(|m| real.starts_with(&m.at)).max_by_key(|m| m.at.len());
        let parts = home.filter(|m| m.fs == "btrfs").map(|home| {
            let mut own: Vec<&Mount> = all.iter().filter(|m| m.dev == home.dev && Path::new(&m.at).starts_with(&real)).collect();
            // derselbe Teil an zwei Orten: es zählt der, wo er ganz zu sehen ist
            own.sort_by_key(|m| (m.root.len(), m.at.len()));
            let mut parts = HashMap::new();
            parts.extend(dev(&real).map(|d| (d, real.clone())));
            for m in own {
                if let Some(d) = dev(Path::new(&m.at)) {
                    parts.entry(d).or_insert_with(|| PathBuf::from(&m.at));
                }
            }
            parts
        });
        let disks = all.iter().filter(|m| m.is_disk()).map(|m| PathBuf::from(&m.at)).collect();
        let same = |p: &&Path| *p != real && dev(p).is_some() && dev(p) == p.parent().and_then(dev);
        let again = twice(&all).filter(same).filter_map(|p| Some(top.join(p.strip_prefix(&real).ok()?))).collect();
        let mounts = all.into_iter().map(|m| m.at.into()).collect();
        Edges { top: top.into(), real, disks, mounts, again, parts, seen: Mutex::default() }
    }

    /// Dieselbe Gerätenummer wie der Ordner darüber und trotzdem ein eigener Einhängepunkt.
    pub fn again(&self, path: &str) -> bool {
        !self.again.is_empty() && self.again.contains(Path::new(path))
    }

    pub fn at(&self, path: &str) -> Edge {
        let path = Path::new(path);
        let path = path.strip_prefix(&self.top).map_or_else(|_| path.into(), |p| self.real.join(p));
        if let (Some(parts), Some(dev)) = (&self.parts, dev(&path)) {
            match parts.get(&dev) {
                Some(owner) => return if *owner == path { Edge::Into } else { Edge::Hide },
                // nicht eingehängt: ein Teil mitten im Baum
                None if !self.mounts.contains(&path) => return if std::fs::File::open(&path).is_ok_and(|f| !is_snapshot(f.as_raw_fd())) && self.seen.lock().unwrap().insert(dev) { Edge::Into } else { Edge::Hide },
                None => {}
            }
        }
        if self.disks.contains(&path) { Edge::Show } else { Edge::Hide }
    }
}

/// Schnappschüsse teilen sich den Platz mit dem Original, mitgezählt käme ein Vielfaches der Platte heraus.
/// Im Zweifel ja.
pub fn is_snapshot(dir: i32) -> bool {
    const GET_SUBVOL_INFO: u64 = 2 << 30 | 504 << 16 | 0x94 << 8 | 60;
    const PARENT: std::ops::Range<usize> = 312..328; // Kennung des Originals, sonst lauter Nullen
    let mut info = [0u64; 63];
    // gelingt es, kommt je nach Kernel 0 oder 1 zurück
    if unsafe { libc::ioctl(dir, GET_SUBVOL_INFO as _, info.as_mut_ptr()) } < 0 {
        return true;
    }
    info.iter().flat_map(|w| w.to_ne_bytes()).skip(PARENT.start).take(PARENT.len()).any(|b| b != 0)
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
    let StatVfs { f_frsize, f_blocks, f_bfree, f_bavail, .. } = statvfs(root).ok()?;
    // Was nur root noch füllen darf (bei ext4 meist 5 %), ist weder frei noch belegt
    let total = f_blocks - f_bfree.saturating_sub(f_bavail).min(f_blocks);
    let name = root.rsplit('/').next().filter(|n| !n.is_empty()).unwrap_or("/");
    Some(DriveInfo { root: root.into(), name: name.into(), label: root.into(), fs: m.fs, total: total * f_frsize, free: f_bavail * f_frsize })
}

/// So viele Einträge hat das Laufwerk, 0 = unbekannt: in einem Unterordner, und btrfs zählt sie nicht.
pub fn entries(root: &Path) -> u64 {
    let whole = mounts().iter().any(|m| Path::new(&m.at) == root);
    statvfs(root).ok().filter(|_| whole).map_or(0, |v| v.f_files.saturating_sub(v.f_ffree))
}

/// Hängt unter diesem Pfad ein eigenes Laufwerk?
pub fn mounted_below(path: &Path) -> Option<String> {
    let real = settled(path);
    mounts().into_iter().map(|m| m.at).find(|m| Path::new(m).starts_with(path) || Path::new(m).starts_with(&real))
}

/// Derselbe Pfad ohne Verknüpfungen in den Ordnern darüber. Ist er selbst eine, bleibt er es: Gelöscht wird dann nur sie.
fn settled(path: &Path) -> PathBuf {
    match (path.parent().and_then(|up| up.canonicalize().ok()), path.file_name()) {
        (Some(up), Some(name)) => up.join(name),
        _ => path.into(),
    }
}

// ---------- Dateien ----------

/// (Laufwerk, Datei): zwei Namen mit derselben Kennung sind ein und dieselbe Datei.
pub fn file_id(path: &str) -> Option<(u64, u64)> {
    std::fs::metadata(path).ok().map(|m| (m.dev(), m.ino()))
}
/// Wann an der Datei zuletzt irgendetwas geschrieben oder umgestellt wurde. Anders als das Änderungsdatum
/// setzt das kein Programm zurück.
pub fn touched(path: &str) -> i64 {
    std::fs::metadata(path).map_or(0, |m| m.ctime() * 1_000_000_000 + m.ctime_nsec())
}
pub fn refresh_bin() {}
/// Den Papierkorb unterscheidet hier schon sein Ort.
pub fn sid() -> &'static str {
    ""
}
/// Liegt der Pfad auf einer Festplatte mit beweglichem Kopf? Dort kostet Springen viel Zeit.
pub fn spins(path: &Path) -> bool {
    let Ok(dev) = std::fs::metadata(path).map(|m| m.dev()) else { return false };
    let at = format!("/sys/dev/block/{}:{}", libc::major(dev), libc::minor(dev));
    // eine Partition erbt das von ihrer Platte
    ["queue/rotational", "../queue/rotational"].iter().any(|p| std::fs::read_to_string(format!("{at}/{p}")).is_ok_and(|s| s.trim() == "1"))
}
/// (Größe, belegt)
pub fn file_size(path: &str) -> Option<(u64, u64)> {
    std::fs::symlink_metadata(path).ok().map(|m| (m.size(), m.blocks() * 512))
}

/// Einen Ordner auflisten. Attribut 0x10 = Ordner, 0x400 = dort fängt ein anderes Dateisystem an.
/// Liefert, ob er sich ganz lesen ließ, und sein eigenes Datum.
pub fn list_dir(path: &str, _: bool, mut f: impl FnMut(Entry)) -> (bool, u32) {
    let date = |m: &std::fs::Metadata| m.mtime().clamp(0, u32::MAX as i64) as u32;
    let (Ok(me), Ok(list)) = (std::fs::metadata(path), std::fs::read_dir(path)) else { return (false, 0) };
    let mut ok = true;
    for e in list {
        let Ok(e) = e else {
            ok = false;
            break;
        };
        let m = match e.metadata() {
            Ok(m) => m,
            // zwischendurch gelöscht: kein Fehler. Sonst fehlt das Recht, in den Ordner hineinzugehen
            Err(why) => {
                ok &= why.kind() == std::io::ErrorKind::NotFound;
                continue;
            }
        };
        let attrs = match (m.is_dir(), m.dev() == me.dev()) {
            (true, true) => 0x10,
            (true, false) => 0x410,
            _ => 0,
        };
        let twin = if !m.is_dir() && m.nlink() > 1 { m.ino() ^ m.dev().wrapping_mul(0x9E37_79B9_7F4A_7C15) } else { 0 };
        f(Entry { name: &e.file_name().to_string_lossy(), attrs, size: m.size(), alloc: m.blocks() * 512, mtime: date(&m), twin, id: 0 });
    }
    (ok, date(&me))
}

/// Gepackt speichern kann nur Windows.
pub fn can_pack(_: &str) -> bool {
    false
}
pub fn odd(_: &str) -> bool {
    false
}
pub fn exact(path: &str) -> String {
    path.to_owned()
}
pub fn is_packed(_: &str) -> bool {
    false
}
pub fn squeeze(b: &[u8]) -> usize {
    b.len()
}
pub enum Packed {
    Done(u64),
    Same,
    Busy,
    Full,
    Never,
}
pub fn pack(_: &str, _: bool) -> Packed {
    Packed::Same
}

/// Was sich nie als Ganzes löschen lässt: die Grundordner des Systems, Benutzerordner, eingehängte Laufwerke.
pub fn protected(path: &str) -> bool {
    const BASE: [&str; 22] = [
        "bin", "boot", "dev", "efi", "etc", "home", "lib", "lib32", "lib64", "media", "mnt", "nix", "opt", "proc", "root", "run", "sbin", "snap", "srv", "sys", "usr", "var",
    ];
    let base = |path: &Path| {
        let parts: Vec<&str> = path.to_str().unwrap_or_default().split('/').filter(|p| !p.is_empty()).collect();
        match parts[..] {
            [] => true,
            [a] => BASE.contains(&a) || a == "tmp",
            ["usr" | "home" | "boot" | "media", _] | ["var", "lib" | "log" | "cache" | "spool" | "tmp"] => true,
            _ => false,
        }
    };
    let (path, real) = (Path::new(path), settled(Path::new(path)));
    let home = std::env::var_os("HOME").filter(|h| !h.is_empty()).map(PathBuf::from);
    let above = |h: &Path| h.starts_with(path) || h.starts_with(&real);
    let home = home.is_some_and(|h| above(&h) || h.canonicalize().is_ok_and(|h| above(&h)));
    base(path) || base(&real) || home || mounted_below(path).is_some()
}

// ---------- Öffnen ----------

fn launch(cmd: &str, args: &[&str]) -> bool {
    Command::new(cmd).args(args).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).status().is_ok_and(|s| s.success())
}

/// Nur unter Windows gebraucht.
pub fn memory() -> u64 {
    0
}

/// Nur unter Windows geht sonst ein Konsolenfenster auf.
pub fn quiet(exe: impl AsRef<std::ffi::OsStr>) -> std::process::Command {
    std::process::Command::new(exe)
}

/// Unter Linux passt der Desktop das Fenster selbst ein.
pub fn work_area() -> Option<[f32; 4]> {
    None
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
        // Fedora: alles ein Laufwerk, also ein Knopf
        let text = "60 1 0:33 /root / rw shared:1 - btrfs /dev/nvme0n1p3 rw
61 60 0:33 /home /home rw - btrfs /dev/nvme0n1p3 rw
62 60 259:2 / /boot rw - ext4 /dev/nvme0n1p2 rw";
        assert_eq!(real(parse_mounts(text)).into_iter().map(|m| m.at).collect::<Vec<_>>(), ["/"]);
    }

    #[test]
    fn zweimal_eingehaengt() {
        let text = "22 1 8:2 / / rw - ext4 /dev/sda2 rw
23 22 8:2 /nix/store /nix/store ro - ext4 /dev/sda2 rw
24 22 8:2 /home/u/a /home/u/b rw - ext4 /dev/sda2 rw
25 22 8:17 / /mnt/x rw - xfs /dev/sdb1 rw
26 25 8:17 /filme /mnt/x/filme rw - xfs /dev/sdb1 rw
27 25 8:17 /filme /mnt/x/nochmal rw - xfs /dev/sdb1 rw";
        assert_eq!(twice(&parse_mounts(text)).collect::<Vec<_>>(), [Path::new("/home/u/b"), Path::new("/mnt/x/nochmal")]);
    }

    /// Wer über eine Verknüpfung scannt, darf trotzdem weder /usr noch etwas Eingehängtes löschen.
    #[test]
    fn verknuepfungen_schuetzen_nicht_weniger() {
        let d = std::env::temp_dir().join(format!("wiz-umweg-{}", std::process::id()));
        std::fs::create_dir_all(d.join("innen")).unwrap();
        std::os::unix::fs::symlink("/", d.join("wurzel")).unwrap();
        let at = |p: &str| d.join(p).display().to_string();
        assert!(protected(&at("wurzel/usr")) && protected(&at("wurzel/proc")) && protected(&at("wurzel/usr/lib")));
        assert!(mounted_below(&d.join("wurzel/proc")).is_some());
        // die Verknüpfung selbst darf weg
        assert!(!protected(&at("wurzel")) && !protected(&at("innen")) && mounted_below(&d.join("wurzel")).is_none());
        std::fs::remove_dir_all(d).unwrap();
    }

    /// Braucht root und btrfs-progs: ein Laufwerk aufgebaut wie bei Fedora, dazu Schnappschuss und fremde Platte.
    #[test]
    #[ignore]
    fn btrfs_wie_bei_fedora() {
        let d = std::env::temp_dir().join(format!("wiz-btrfs-{}", std::process::id()));
        let script = r#"set -e
            mkdir -p "$1/alles" "$1/w"; cd "$1"
            truncate -s 300M platte; mkfs.btrfs -q platte; mount -o loop platte alles
            btrfs -q subvolume create alles/root; btrfs -q subvolume create alles/home
            mkdir -p alles/root/home alles/root/fremd alles/root/kern alles/root/doppelt alles/root/usr
            head -c 3000000 /dev/urandom > alles/root/usr/programm
            head -c 5000000 /dev/urandom > alles/home/film
            btrfs -q subvolume create alles/home/teil; head -c 2000000 /dev/urandom > alles/home/teil/innen
            btrfs -q subvolume snapshot alles/home alles/root/schnappschuss
            dev=$(findmnt -no SOURCE alles)
            mount -o subvol=root "$dev" w; mount -o subvol=home "$dev" w/home; mount -o subvol=home "$dev" w/doppelt
            mount -t tmpfs tmpfs w/kern; echo x > w/kern/x
            truncate -s 20M zweite; mkfs.ext4 -q zweite; mount -o loop zweite w/fremd
            sync"#;
        let ok = Command::new("bash").args(["-c", script, "bash"]).arg(&d).status().unwrap().success();
        let w = d.join("w");
        let t = crate::scan(w.to_str().unwrap(), &Default::default());
        let off = Command::new("bash").args(["-c", "umount -R \"$1/w\"; umount \"$1/alles\"; rm -rf --one-file-system \"$1\"", "bash"]).arg(&d).status().unwrap();
        assert!(ok && off.success());
        let t = t.unwrap();
        let mut top: Vec<(&str, bool)> = t.kids(t.root).iter().map(|&k| (t.name(k), t.elsewhere(k))).collect();
        top.sort();
        assert_eq!(top, [("fremd", true), ("home", false), ("usr", false)]);
        assert_eq!((t.size(t.root), t.dir(t.root).unwrap().files), (10_000_000, 3));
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
