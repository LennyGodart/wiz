//! ZIP- und RAR-Dateien, deren Inhalt schon ausgepackt daneben liegt. Verglichen wird mit den Prüfsummen, die
//! darin stehen: Wer eine der Dateien seitdem geändert hat, für den ist das Archiv das Original und bleibt außen
//! vor. Ausgepackt wird nichts.
use super::{fill, open, unix, Buf, One, Shown, Twin};
use crate::{sys, Progress, Tree};
use rayon::prelude::*;
use std::hash::{DefaultHasher, Hasher};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

/// Ein ZIP-Verzeichnis, das größer ist, liest wiz nicht: Es käme ganz in den Arbeitsspeicher.
const ROOM: u64 = 32 << 20;
/// Größer darf der Kopf vor einer Datei im RAR nicht sein, und so viele Dateien liest wiz höchstens.
const HEAD: u64 = 2 << 20;
const MANY: usize = 200_000;

/// Ausgepackt und nachgeprüft.
#[derive(Clone, Debug, PartialEq)]
pub struct Archive {
    pub file: Twin,
    pub size: u64,
    /// so viele Dateien stecken darin
    pub files: u64,
    /// der Ordner, in dem sie liegen
    base: PathBuf,
    /// die größte davon
    top: String,
    /// Größe und Änderung aller ausgepackten Dateien zusammen, als Prüfsumme
    seal: u64,
    /// Fällt daran jede Änderung auf? Sonst wird vor dem Löschen noch einmal alles gelesen
    sure: bool,
}

impl Archive {
    /// Steht das Archiv im Baum noch genauso da, und die größte Datei daraus auch?
    pub fn here(&self, t: &Tree) -> bool {
        self.file.here(t, self.size) && t.find_any(&self.top).is_some()
    }

    /// Direkt vor dem Löschen: das Archiv noch dasselbe, und der ganze Inhalt noch so da wie bei der Suche?
    /// Gelesen werden dafür meistens nur die Namen im Archiv.
    pub fn still(&self, path: &str, look: &Progress) -> bool {
        let one = One { id: self.file.id, mtime: self.file.mtime, path: path.into() };
        let Some(all) = open(&one, self.size, false).and_then(|f| list(f, self.size, |_| true)) else { return false };
        let more = |n: u64| _ = look.done.fetch_add(n, Relaxed);
        let equal = |e: &Entry| look.go_on().is_ok() && crc(&self.base.join(&e.path), e.size, &more) == Some(e.crc);
        if seal(&self.base, &all).is_none_or(|s| s.0 != self.seal) {
            return false;
        }
        let _shown = (!self.sure).then(|| Shown::new(look, all.iter().map(|e| e.size).sum()));
        self.sure || all.par_iter().with_max_len(8).all(equal)
    }
}

struct Entry {
    path: String,
    size: u64,
    crc: u32,
}

impl Entry {
    /// `None`, wenn der Name aus dem Ordner hinausführt. Schon nachzusehen, ob es `//server/…` gibt, wäre zu viel:
    /// Windows meldet sich dort an.
    fn new(name: &str, size: u64, crc: u32) -> Option<Entry> {
        let path = name.replace('\\', "/");
        let inside = !path.contains(':') && !path.split('/').any(|p| matches!(p, "" | "." | ".."));
        inside.then_some(Entry { path, size, crc })
    }
}

/// Ein Archiv, bei dem Namen und Größen schon stimmen.
pub(super) struct Likely {
    one: One,
    size: u64,
    all: Vec<Entry>,
    base: PathBuf,
    seal: (u64, bool),
}

impl Likely {
    /// So viel ist zu lesen.
    pub fn bytes(&self) -> u64 {
        self.all.iter().map(|e| e.size).sum()
    }
}

/// Liegt alles, was in diesem Archiv steckt, mit der richtigen Größe daneben? Entweder in einem Ordner, der so
/// heißt wie das Archiv (auch ohne das „ (1)“ vom zweiten Herunterladen), oder gleich im selben.
pub(super) fn likely(one: One, size: u64) -> Option<Likely> {
    let path = Path::new(&one.path);
    let (own, dir) = (path.with_extension(""), path.parent()?);
    let first = own.to_str()?.strip_suffix(')').and_then(|p| p.rsplit_once(" (")).filter(|p| p.1.bytes().all(|b| b.is_ascii_digit())).map(|p| PathBuf::from(p.0));
    let bases: Vec<PathBuf> = [Some(own), first, Some(dir.to_path_buf())].into_iter().flatten().collect();
    let near = |e: &Entry| bases.iter().any(|b| local(&b.join(&e.path)).is_some_and(|m| m.len() == e.size));
    let all = list(open(&one, size, false)?, size, near)?;
    // ein ZIP, das sich selbst enthält, gibt es wirklich
    if all.iter().any(|e| dir.join(&e.path) == path) {
        return None;
    }
    let (base, seal) = bases.into_iter().find_map(|b| seal(&b, &all).map(|s| (b, s)))?;
    Some(Likely { size, all, base, seal, one })
}

/// Jede ausgepackte Datei lesen und mit der Prüfsumme im Archiv vergleichen.
pub(super) fn check(z: Likely, prog: &Progress) -> Option<Archive> {
    let read = AtomicU64::new(0);
    let more = |n: u64| _ = (read.fetch_add(n, Relaxed), prog.done.fetch_add(n, Relaxed));
    let good = z.all.par_iter().with_max_len(8).all(|e| prog.go_on().is_ok() && crc(&z.base.join(&e.path), e.size, &more) == Some(e.crc));
    more(z.bytes() - read.load(Relaxed)); // früh verschieden, der Rest entfällt
    // währenddessen darf sich nichts geändert haben
    if !good || seal(&z.base, &z.all) != Some(z.seal) {
        return None;
    }
    let big = z.all.iter().max_by_key(|e| e.size)?;
    // im Baum stehen die Pfade so, wie Windows sie schreibt
    let top = z.base.join(big.path.replace('/', std::path::MAIN_SEPARATOR_STR)).display().to_string();
    Some(Archive { file: Twin::new(z.one.id, &z.one.path, z.one.mtime), size: z.size, files: z.all.len() as u64, base: z.base, top, seal: z.seal.0, sure: z.seal.1 })
}

/// Nur echte Dateien, die ganz auf dieser Platte liegen: Was in der Cloud liegt, lüde das Lesen herunter.
pub(crate) fn local(p: &Path) -> Option<std::fs::Metadata> {
    let m = std::fs::symlink_metadata(p).ok().filter(|m| m.is_file())?;
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        // OFFLINE, RECALL_ON_OPEN, RECALL_ON_DATA_ACCESS
        if m.file_attributes() & (0x1000 | 0x4_0000 | 0x40_0000) != 0 {
            return None;
        }
    }
    Some(m)
}

/// Die Prüfsumme und ob sie jede Änderung verrät. `None`, sobald eine Datei fehlt oder anders groß ist.
fn seal(base: &Path, all: &[Entry]) -> Option<(u64, bool)> {
    let (mut h, mut sure) = (DefaultHasher::new(), true);
    for e in all {
        let path = base.join(&e.path);
        let m = local(&path).filter(|m| m.len() == e.size)?;
        let at = m.modified().ok()?.duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos());
        h.write_u128(at);
        let touched = sys::touched(path.to_str()?);
        h.write_i64(touched);
        sure &= touched != 0;
    }
    Some((h.finish(), sure))
}

/// `more` zählt mit.
fn crc(path: &Path, size: u64, more: &impl Fn(u64)) -> Option<u32> {
    let one = One { id: 0, mtime: unix(&local(path)?), path: path.to_str()?.into() };
    let mut file = open(&one, size, true)?;
    let mut buf = Buf::new(size.clamp(1, 1 << 20).next_multiple_of(4096) as usize);
    let (mut sum, mut left) = (flate2::Crc::new(), size);
    while left > 0 {
        let n = left.min(buf.len() as u64) as usize;
        if !fill(&mut file, &mut buf, n) {
            return None;
        }
        sum.update(&buf[..n]);
        more(n as u64);
        left -= n as u64;
    }
    Some(sum.sum())
}

/// Was in dem Archiv steckt. `None`: beschädigt, verschlüsselt, auf mehrere Teile verteilt oder leer.
/// `near` sagt bei einem RAR schon nach der ersten Datei, ob sich das Weiterlesen lohnt.
fn list(mut file: impl Read + Seek, size: u64, near: impl Fn(&Entry) -> bool) -> Option<Vec<Entry>> {
    let mut first = [0; 8];
    file.read_exact(&mut first).ok()?;
    let all = if &first == b"Rar!\x1a\x07\x01\0" { rar(file, near) } else { zip(file, size) };
    all.filter(|a| !a.is_empty())
}

fn zip(mut file: impl Read + Seek, size: u64) -> Option<Vec<Entry>> {
    let mut piece = |at: u64, n: u64| {
        let mut b = vec![0; n as usize];
        file.seek(SeekFrom::Start(at)).ok()?;
        file.read_exact(&mut b).ok()?;
        Some(b)
    };
    // Das Verzeichnis steht am Ende, dahinter höchstens noch ein Kommentar
    let from = size.saturating_sub(22 + 0xFFFF);
    let tail = piece(from, size - from)?;
    let end = (0..=tail.len().checked_sub(22)?).rev().find(|&i| tail[i..].starts_with(b"PK\x05\x06") && tail.len() - i - 22 == num(&tail, i + 20, 2) as usize)?;
    let (mut parts, mut count, mut long, mut begin, mut at) = (num(&tail, end + 4, 4), num(&tail, end + 10, 2), num(&tail, end + 12, 4), num(&tail, end + 16, 4), from + end as u64);
    if count == 0xFFFF || long == 0xFFFF_FFFF || begin == 0xFFFF_FFFF {
        // Sehr große haben davor noch ein zweites Ende mit längeren Zahlen
        let hint = piece(at.checked_sub(20)?, 20)?;
        if hint.starts_with(b"PK\x06\x07") {
            at = num(&hint, 8, 8);
            let more = piece(at, 56).filter(|m| m.starts_with(b"PK\x06\x06"))?;
            (parts, count, long, begin) = (num(&more, 16, 8), num(&more, 32, 8), num(&more, 40, 8), num(&more, 48, 8));
        }
    }
    // Steht das Verzeichnis nicht dort, wo es selbst sagt, liegt vor dem ZIP noch etwas anderes in der Datei
    if parts != 0 || long > ROOM || at.checked_sub(long)? != begin {
        return None;
    }
    let dir = piece(begin, long)?;
    let (mut all, mut i) = (Vec::new(), 0);
    for _ in 0..count {
        let head = dir.get(i..i + 46).filter(|h| h.starts_with(b"PK\x01\x02"))?;
        let [name, extra, note] = [28, 30, 32].map(|k| num(head, k, 2) as usize);
        let (flags, crc, mut size) = (num(head, 8, 2), num(head, 16, 4) as u32, num(head, 24, 4));
        let text = dir.get(i + 46..i + 46 + name)?;
        let mut rest = dir.get(i + 46 + name..i + 46 + name + extra)?;
        if size == 0xFFFF_FFFF {
            // die wirkliche Größe steht in einem Zusatz
            size = loop {
                let n = rest.get(..4).map(|r| num(r, 2, 2) as usize)?;
                let body = rest.get(4..4 + n)?;
                if num(rest, 0, 2) == 1 {
                    break num(body.get(..8)?, 0, 8);
                }
                rest = &rest[4 + n..];
            };
        }
        i += 46 + name + extra + note;
        let name = std::str::from_utf8(text).map_or_else(|_| text.iter().map(|&b| old(b)).collect(), str::to_owned);
        // Ordner, und was ein Mac nur für sich dazulegt
        if name.ends_with(['/', '\\']) || name.starts_with("__MACOSX/") {
            continue;
        }
        if flags & 1 != 0 {
            return None;
        }
        all.push(Entry::new(&name, size, crc)?);
    }
    // Bleibt etwas übrig, war die Anzahl falsch. In alten ZIPs läuft sie bei 65.536 über
    (i == dir.len()).then_some(all)
}

/// RAR ab Version 5: Vor jeder Datei steht ein Kopf mit Name, Größe und Prüfsumme, dahinter die gepackten Daten.
/// Die überspringt wiz.
fn rar(mut file: impl Read + Seek, near: impl Fn(&Entry) -> bool) -> Option<Vec<Entry>> {
    let mut piece = |at: u64, n: u64| {
        let mut b = Vec::new();
        file.seek(SeekFrom::Start(at)).ok()?;
        file.by_ref().take(n).read_to_end(&mut b).ok()?;
        Some(b)
    };
    let (mut all, mut at) = (Vec::new(), 8u64);
    while all.len() < MANY {
        let mut b = piece(at, 4096)?;
        let mut rest = b.get(4..)?;
        let long = vary(&mut rest).filter(|&n| n <= HEAD)?;
        let start = b.len() - rest.len();
        let end = start + long as usize;
        if b.len() < end {
            b = piece(at, end as u64)?;
        }
        let mut sum = flate2::Crc::new();
        sum.update(b.get(4..end)?);
        if sum.sum() as u64 != num(&b, 0, 4) {
            return None;
        }
        let r = &mut &b[start..end];
        let (kind, flags) = (vary(r)?, vary(r)?);
        let extra = if flags & 1 != 0 { vary(r)? } else { 0 };
        let data = if flags & 2 != 0 { vary(r)? } else { 0 };
        at = at.checked_add(end as u64)?.checked_add(data)?;
        match kind {
            // einer von mehreren Teilen
            1 if vary(r)? & 1 != 0 => return None,
            2 => {
                let (what, size, _) = (vary(r)?, vary(r)?, vary(r)?);
                if what & 1 != 0 {
                    continue; // Ordner
                }
                if what & 2 != 0 {
                    take(r, 4)?;
                }
                // ohne Prüfsumme, ohne Größe, oder in einem anderen Teil geht es weiter
                if what & 12 != 4 || flags & 0x18 != 0 {
                    return None;
                }
                let crc = num(take(r, 4)?, 0, 4) as u32;
                let (_, _, n) = (vary(r)?, vary(r)?, vary(r)?);
                let e = Entry::new(std::str::from_utf8(take(r, n)?).ok()?, size, crc)?;
                // Erlaubte Zusätze: Prüfsumme, Zeit, Besitzer. Nicht: verschlüsselt, Verknüpfung, alte Fassung
                let more = &mut &b[end.checked_sub(extra as usize).filter(|&i| i >= start)?..end];
                while !more.is_empty() {
                    let n = vary(more)?;
                    if !matches!(vary(&mut take(more, n)?)?, 2 | 3 | 6 | 7) {
                        return None;
                    }
                }
                if all.is_empty() && !near(&e) {
                    return None;
                }
                all.push(e);
            }
            // auch die Namen sind verschlüsselt
            4 => return None,
            // Ende. 1: Es gibt noch einen Teil
            5 => return (vary(r)? & 1 == 0).then_some(all),
            _ => {}
        }
    }
    None
}

/// Eine Zahl im RAR: sieben Bit je Byte, das kleinste zuerst.
fn vary(b: &mut &[u8]) -> Option<u64> {
    let n = b.iter().take(10).position(|&c| c < 128)?;
    let x = b[..=n].iter().rev().fold(0, |x, &c| x << 7 | (c & 127) as u64);
    *b = &b[n + 1..];
    Some(x)
}

/// Die nächsten `n` Bytes.
fn take<'a>(b: &mut &'a [u8], n: u64) -> Option<&'a [u8]> {
    let (a, rest) = b.split_at_checked(usize::try_from(n).ok()?)?;
    *b = rest;
    Some(a)
}

/// Ohne Unicode schreibt auch Windows die Namen noch wie unter DOS (Codepage 850). Passt ein Zeichen nicht,
/// findet wiz die Datei daneben nicht, mehr passiert nicht.
fn old(b: u8) -> char {
    const HIGH: &str = "ÇüéâäàåçêëèïîìÄÅÉæÆôöòûùÿÖÜø£Ø×ƒáíóúñÑªº¿®¬½¼¡«»░▒▓│┤ÁÂÀ©╣║╗╝¢¥┐└┴┬├─┼ãÃ╚╔╩╦╠═╬¤ðÐÊËÈıÍÎÏ┘┌█▄¦Ì▀ÓßÔÒõÕµþÞÚÛÙýÝ¯´\u{AD}±‗¾¶§÷¸°¨·¹³²■\u{A0}";
    if b < 128 { b as char } else { HIGH.chars().nth(b as usize - 128).unwrap() }
}

/// Die `n` Bytes ab `at` als Zahl, das kleinste zuerst.
fn num(b: &[u8], at: usize, n: usize) -> u64 {
    b[at..at + n].iter().rev().fold(0, |x, &b| x << 8 | b as u64)
}

#[cfg(test)]
mod tests {
    use super::super::Search;
    use super::*;
    use std::fs;

    /// Ein ZIP ohne Verkleinerung. `long`: mit den Feldern für sehr große Dateien.
    fn pack(files: &[(&str, &[u8])], flags: u16, long: bool) -> Vec<u8> {
        let (mut out, mut dir) = (Vec::new(), Vec::new());
        for (name, body) in files {
            let mut c = flate2::Crc::new();
            c.update(body);
            let (at, n) = (out.len() as u32, body.len() as u32);
            let small = if long { u32::MAX } else { n };
            let extra: Vec<u8> = if long { [&[9u8, 0, 2, 0, 7, 7, 1, 0, 8, 0][..], &(n as u64).to_le_bytes()].concat() } else { vec![] };
            let both = [&[20, 0][..], &flags.to_le_bytes(), &[0; 6], &c.sum().to_le_bytes(), &n.to_le_bytes()].concat();
            let len = [(name.len() as u16).to_le_bytes(), (extra.len() as u16).to_le_bytes()].concat();
            out.extend([b"PK\x03\x04", &both[..], &n.to_le_bytes(), &len[..2], &[0, 0], name.as_bytes(), body].concat());
            dir.extend([b"PK\x01\x02\x14\0", &both[..], &small.to_le_bytes(), &len[..], &[0; 10], &at.to_le_bytes(), name.as_bytes(), &extra].concat());
        }
        let (at, n, count) = (out.len(), dir.len(), files.len());
        out.extend(&dir);
        if long {
            let end = out.len() as u64;
            out.extend([b"PK\x06\x06", &44u64.to_le_bytes()[..], &[45, 0, 45, 0], &[0; 8], &(count as u64).to_le_bytes(), &(count as u64).to_le_bytes(), &(n as u64).to_le_bytes(), &(at as u64).to_le_bytes()].concat());
            out.extend([b"PK\x06\x07", &[0; 4][..], &end.to_le_bytes(), &[1, 0, 0, 0]].concat());
            out.extend([b"PK\x05\x06", &[0xFF; 16][..], &[0, 0]].concat());
        } else {
            let count = (count as u16).to_le_bytes();
            out.extend([b"PK\x05\x06", &[0; 4][..], &count, &count, &(n as u32).to_le_bytes(), &(at as u32).to_le_bytes(), &[3, 0], b"PK!"].concat());
        }
        out
    }

    /// Eine Zahl, wie `vary` sie liest.
    fn long(mut n: u64) -> Vec<u8> {
        let mut out = vec![];
        while n > 127 {
            out.push(n as u8 | 128);
            n >>= 7;
        }
        out.push(n as u8);
        out
    }

    /// Die Köpfe eines RAR, mit den Daten dahinter: Anfang, ein Ordner, die Dateien, Ende.
    fn heads<'a>(files: &[(&str, &'a [u8])]) -> Vec<(Vec<u8>, &'a [u8])> {
        let mut out = vec![(vec![1, 0, 0], &[][..]), (vec![2, 0, 1, 0, 16, 0, 0, 1, b'x'], &[][..])];
        for (name, body) in files {
            let mut c = flate2::Crc::new();
            c.update(body);
            let n = long(body.len() as u64);
            out.push(([&[2, 3, 3][..], &n, &[4], &n, &[32], &c.sum().to_le_bytes(), &[0, 0], &long(name.len() as u64), name.as_bytes(), &[2, 3, 0]].concat(), body));
        }
        out.push((vec![5, 0, 0], &[]));
        out
    }

    /// Ein RAR ohne Verkleinerung aus solchen Köpfen.
    fn bag(heads: &[(Vec<u8>, &[u8])]) -> Vec<u8> {
        let mut out = b"Rar!\x1a\x07\x01\0".to_vec();
        for (head, body) in heads {
            let head = [long(head.len() as u64), head.clone()].concat();
            let mut c = flate2::Crc::new();
            c.update(&head);
            out.extend([&c.sum().to_le_bytes()[..], &head, body].concat());
        }
        out
    }

    fn names(b: Vec<u8>) -> Option<Vec<String>> {
        let n = b.len() as u64;
        Some(list(std::io::Cursor::new(b), n, |_| true)?.into_iter().map(|e| e.path).collect())
    }

    #[test]
    fn rar_nur_wenn_alles_klar_ist() {
        let tall = "ü".repeat(3000); // der Kopf passt nicht in ein Stück
        let good = heads(&[("a/ü.txt", b"hallo"), ("leer", b""), (&tall, b"x")]);
        assert_eq!(names(bag(&good)), Some(vec!["a/ü.txt".into(), "leer".into(), tall]));
        // Kopf, Stelle darin, Bits: mehrere Teile, geht woanders weiter, ohne Prüfsumme, ohne Größe,
        // verschlüsselt, Verknüpfung, alte Fassung, noch ein Teil
        let n = good[2].0.len();
        for (h, at, new) in [(0, 2, 1), (2, 1, 3 | 8), (2, 1, 3 | 16), (2, 4, 0), (2, 4, 4 | 8), (2, n - 2, 1), (2, n - 2, 5), (2, n - 2, 4), (5, 2, 1)] {
            let mut bad = good.clone();
            bad[h].0[at] = new;
            assert_eq!(names(bag(&bad)), None, "{h} {at} {new}");
        }
        // ganz verschlüsselt, ohne Ende, nur ein Ordner, falsche Prüfsumme im Kopf
        assert_eq!(names(bag(&[vec![(vec![4, 0, 0, 0], &[][..])], good.clone()].concat())), None);
        assert_eq!(names(bag(&good[..5])), None);
        assert_eq!(names(bag(&heads(&[]))), None);
        let mut bad = bag(&good);
        bad[8] ^= 1;
        assert_eq!(names(bad), None);
        // führt aus dem Ordner hinaus: danach wird gar nicht erst gesehen
        for name in ["../x", "a/../../x", "/x", "//server/x", "\\\\server\\x", "C:/x", "C:x", "a//x", ""] {
            assert_eq!(names(bag(&heads(&[(name, b"1")]))), None, "{name}");
            assert_eq!(names(pack(&[(name, b"1")], 0x800, false)), None, "{name}");
        }
    }

    #[test]
    fn nur_ganz_ausgepackte() {
        let top = Path::new(env!("CARGO_MANIFEST_DIR")).join(format!("target/archiv-{}", std::process::id()));
        let _ = fs::remove_dir_all(&top);
        let put = |p: &str, b: &[u8]| {
            fs::create_dir_all(top.join(p).parent().unwrap()).unwrap();
            fs::write(top.join(p), b).unwrap();
        };
        let big = vec![7u8; 1_100_000];
        let small: &[(&str, &[u8])] = &[("Bilder/Übung.txt", b"hallo"), ("leer", b""), ("groß.bin", &big)];
        // gleich ausgepackt: in einem eigenen Ordner, im selben, mit langen Zahlen und mit Beiwerk vom Mac
        for dir in ["eigener/a", "selber", "lang/b", "mac/c", "anders/d", "fehlt/e", "größer/f", "rar/g", "rar/anders"] {
            small.iter().for_each(|(p, b)| put(&format!("{dir}/{p}"), b));
        }
        put("eigener/a.zip", &pack(small, 0x800, false));
        put("selber/x.ZIP", &pack(small, 0x800, false));
        put("eigener/a (12).zip", &pack(small, 0x800, false));
        put("lang/b.zip", &pack(small, 0x800, true));
        put("mac/c.zip", &pack(&[small, &[("__MACOSX/._x", b"1"), ("Ordner/", b"")]].concat(), 0x800, false));
        put("rar/g.rar", &bag(&heads(small)));
        put("rar/anders.rar", &bag(&heads(small)));
        put("rar/anders/leer", b"1");
        // gleich groß, aber anderer Inhalt. Fehlt etwas. Verschlüsselt. Führt hinaus. Kein ZIP. Gar nicht ausgepackt
        put("anders/d.zip", &pack(small, 0x800, false));
        put("anders/d/Bilder/Übung.txt", b"Hallo");
        put("fehlt/e.zip", &pack(small, 0x800, false));
        fs::remove_file(top.join("fehlt/e/leer")).unwrap();
        put("größer/f.zip", &pack(small, 0x800, false));
        put("größer/f/leer", b"1");
        put("geheim/a.zip", &pack(small, 0x801, false));
        small.iter().for_each(|(p, b)| put(&format!("geheim/a/{p}"), b));
        put("raus/tief/a.zip", &pack(&[("../groß.bin", &big)], 0x800, false));
        put("raus/groß.bin", &big);
        put("kein/a.zip", &big);
        put("allein/a.zip", &pack(small, 0x800, false));
        // Zwei Archive hintereinander in einer Datei: Ausgepackt ist nur das hintere
        put("davor/a.zip", &[pack(&[("fehlt", b"wichtig")], 0x800, false), pack(small, 0x800, false)].concat());
        small.iter().for_each(|(p, b)| put(&format!("davor/a/{p}"), b));
        put("davor/b.zip", &[&b"etwas davor"[..], &pack(small, 0x800, true)].concat());
        small.iter().for_each(|(p, b)| put(&format!("davor/b/{p}"), b));
        // Ordner anders geschrieben als das Archiv. Nur unter Windows ist das derselbe
        if cfg!(windows) {
            put("Schreibweise/fotos.zip", &pack(small, 0x800, false));
            small.iter().for_each(|(p, b)| put(&format!("Schreibweise/FOTOS/{}", p.to_ascii_uppercase()), b));
        }

        let find = || {
            let t = crate::scan(top.to_str().unwrap(), &Progress::default()).unwrap();
            let prog = Progress::default();
            let f = Search::new(&t, t.root, 0).run(&prog).unwrap();
            assert_eq!(prog.done.load(Relaxed), prog.total.load(Relaxed));
            (t, f.archives)
        };
        let (t, all) = find();
        let mut got: Vec<&str> = all.iter().map(|z| t.name(z.file.id)).collect();
        got.sort();
        got.retain(|n| cfg!(not(windows)) || *n != "fotos.zip");
        assert_eq!(all.len() - got.len(), cfg!(windows) as usize);
        assert_eq!(got, ["a (12).zip", "a.zip", "b.zip", "c.zip", "g.rar", "x.ZIP"]);
        assert!(all.iter().all(|z| z.here(&t)), "steht gleich wieder nicht mehr in der Liste");
        let go = Progress::default();
        assert!(all.iter().all(|z| z.files == 3 && z.here(&t) && z.still(&t.label(z.file.id), &go)));

        // Wo sich nicht sagen lässt, wann zuletzt geschrieben wurde, zählt der Inhalt
        let mut blind = all.iter().find(|z| t.name(z.file.id) == "g.rar").unwrap().clone();
        let path = t.label(blind.file.id);
        put("rar/g/Bilder/Übung.txt", b"hallO");
        blind.seal = seal(&blind.base, &list(fs::File::open(&path).unwrap(), blind.size, |_| true).unwrap()).unwrap().0;
        assert!(blind.sure && blind.still(&path, &go));
        blind.sure = false;
        assert!(!blind.still(&path, &go));
        put("rar/g/Bilder/Übung.txt", b"hallo");
        let (t, all) = find();

        // nach der Suche geändert, gelöscht, ZIP erneuert
        put("eigener/a/leer", b"");
        fs::File::options().write(true).open(top.join("eigener/a/leer")).unwrap().set_modified(std::time::UNIX_EPOCH).unwrap();
        fs::remove_dir_all(top.join("lang/b/Bilder")).unwrap();
        assert!(all.iter().any(|z| t.name(z.file.id) == "g.rar" && z.still(&t.label(z.file.id), &go)));
        put("rar/g/Bilder/Übung.txt", b"hallO");
        let ok = |name: &str| all.iter().find(|z| t.name(z.file.id) == name).is_some_and(|z| z.still(&t.label(z.file.id), &go));
        assert_eq!(["a.zip", "b.zip", "c.zip", "x.ZIP", "g.rar"].map(ok), [false, false, true, true, false]);
        fs::remove_file(top.join("selber/x.ZIP")).unwrap();
        fs::remove_file(top.join("mac/c/groß.bin")).unwrap();
        assert!(!ok("x.ZIP") && !ok("c.zip"));
        // frisch gesucht gilt der geänderte Zeitpunkt wieder
        let (t, fresh) = find();
        let mut got: Vec<&str> = fresh.iter().map(|z| t.name(z.file.id)).collect();
        got.sort();
        got.retain(|n| *n != "fotos.zip");
        assert_eq!(got, ["a (12).zip", "a.zip"]);
        // in der Liste bleibt nur, was es im neuen Baum noch gibt
        assert!(fresh.iter().all(|z| z.here(&t)) && !all.iter().any(|z| z.top.contains("mac") && z.here(&t)));
        fs::remove_dir_all(&top).unwrap();
    }

    /// Abgebrochene Downloads und kippende Bits: Lesbar oder nicht, aber nie ein Absturz.
    #[test]
    fn kaputte_archive() {
        let files: &[(&str, &[u8])] = &[("a/ü.txt", b"hallo"), ("leer", b""), ("x", &[7; 300])];
        let good = [pack(files, 0x800, false), pack(files, 0x800, true), bag(&heads(files))];
        let rounds = std::env::var("WIZ_KAPUTT").map_or(3000, |n| n.parse().unwrap());
        let mut x = 0x9E37_79B9_7F4A_7C15u64;
        let mut any = |n: usize| {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            (x >> 11) as usize % n
        };
        let mut fine = 0;
        for round in 0..rounds {
            let mut b = good[round % 3].clone();
            for _ in 0..=any(3) {
                let at = any(b.len());
                match any(5) {
                    0 => b.truncate(at.max(8)),
                    1 => b[at] = 0xFF,
                    2 => b[at] ^= 1 << any(8),
                    3 => b[at] = 0,
                    _ => {
                        // eine ganze Zahl riesig
                        let end = b.len().min(at + 8);
                        b[at..end].fill(0xFF);
                    }
                }
            }
            // im RAR sonst nur an der Prüfsumme gescheitert
            if round % 3 == 2 && any(4) > 0 {
                let mut heads = heads(files);
                let (h, n) = (any(heads.len()), any(256) as u8);
                let at = any(heads[h].0.len());
                heads[h].0[at] = n;
                b = bag(&heads);
            }
            fine += names(b).is_some() as usize;
        }
        assert!(fine > rounds / 20, "{fine}");
    }

    /// Bei über 65.535 Dateien läuft die Anzahl in alten ZIPs über und nennt nur noch den Rest.
    #[test]
    fn mehr_darin_als_gezaehlt() {
        let mut b = pack(&[("a", b"1"), ("b", b"2")], 0x800, false);
        assert_eq!(names(b.clone()).map(|n| n.len()), Some(2));
        let end = b.len() - 3 - 22; // dahinter der Kommentar
        (b[end + 8], b[end + 10]) = (1, 1);
        assert_eq!(names(b), None);
    }

    #[test]
    fn alte_namen() {
        assert_eq!([b'a', 0x80, 0x9A, 0xE1, 0xFF].map(old), ['a', 'Ç', 'Ü', 'ß', '\u{A0}']);
        (0..=255).for_each(|b| _ = old(b));
    }

    /// Kaputte Archive dürfen nichts durcheinanderbringen.
    #[test]
    fn verstuemmelt() {
        let files: &[(&str, &[u8])] = &[("a", b"1"), ("b/ü", b"22"), ("c", b"")];
        let whole = [false, true].map(|long| pack(files, 0, long));
        let heads = heads(files);
        let mut x = 0x9E37_79B9_7F4A_7C15u64;
        let mut any = move |n: usize| {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            (x >> 11) as usize % n
        };
        // beim RAR stimmt die Prüfsumme über den Kopf wieder, sonst fiele alles gleich auf
        let mut read = 0;
        for _ in 0..20_000 {
            let mut h = heads.clone();
            for _ in 0..1 + any(3) {
                let k = any(h.len());
                let at = any(h[k].0.len());
                h[k].0[at] = [0, 1, 0xFF, 0x7F, any(256) as u8][any(5)];
            }
            read += names(bag(&h)).is_some() as u32;
        }
        assert!(read > 1000 && read < 20_000, "{read}");
        let mut read = 0;
        for n in 0..20_000 {
            let mut b = whole[n % 2].clone();
            if n > 1 {
                for _ in 0..1 + any(3) {
                    let at = any(b.len());
                    b[at] = [0, 1, 0xFF, 0x7F, any(256) as u8][any(5)];
                }
                if any(4) == 0 {
                    b.truncate(any(b.len()));
                }
            }
            read += names(b).is_some() as u32;
            assert!(n > 1 || read == n as u32 + 1);
        }
        assert!(read > 1000 && read < 20_000, "{read}");
    }
}
