//! ZIP-Dateien, deren Inhalt schon ausgepackt daneben liegt. Verglichen wird mit den Prüfsummen, die im ZIP
//! stehen: Wer eine der Dateien seitdem geändert hat, für den ist das ZIP das Original und bleibt außen vor.
use super::{fill, open, place, unix, Buf, One, Twin};
use crate::{Progress, Tree};
use rayon::prelude::*;
use std::hash::{DefaultHasher, Hasher};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

/// Ein Verzeichnis, das größer ist, liest wiz nicht: Es käme ganz in den Arbeitsspeicher.
const ROOM: u64 = 32 << 20;

/// Ausgepackt und nachgeprüft.
#[derive(Clone, Debug, PartialEq)]
pub struct Zip {
    pub zip: Twin,
    pub size: u64,
    /// so viele Dateien stecken darin
    pub files: u64,
    /// der Ordner, in dem sie liegen
    base: PathBuf,
    /// die größte davon
    top: String,
    /// Größe und Änderung aller ausgepackten Dateien zusammen, als Prüfsumme
    seal: u64,
}

impl Zip {
    /// Steht das ZIP im Baum noch genauso da, und die größte Datei daraus auch?
    pub fn here(&self, t: &Tree) -> bool {
        self.zip.here(t, self.size) && t.find(&self.top).is_some()
    }

    /// Direkt vor dem Löschen: das ZIP noch dasselbe, und der ganze Inhalt noch so da wie bei der Suche?
    /// Gelesen wird dafür nur das Verzeichnis im ZIP.
    pub fn still(&self, path: &str) -> bool {
        let one = One { id: self.zip.id, mtime: self.zip.mtime, path: path.into() };
        open(&one, self.size, false).and_then(|f| seal(&self.base, &list(f, self.size)?)) == Some(self.seal)
    }
}

struct Entry {
    path: String,
    size: u64,
    crc: u32,
}

/// Ein ZIP, bei dem Namen und Größen schon stimmen.
pub(super) struct Likely {
    one: One,
    size: u64,
    all: Vec<Entry>,
    base: PathBuf,
    seal: u64,
}

impl Likely {
    /// So viel ist zu lesen.
    pub fn bytes(&self) -> u64 {
        self.all.iter().map(|e| e.size).sum()
    }
}

/// Liegt alles, was in diesem ZIP steckt, mit der richtigen Größe daneben? Entweder in einem Ordner, der so
/// heißt wie das ZIP (auch ohne das „ (1)“ vom zweiten Herunterladen), oder gleich im selben.
pub(super) fn likely(one: One, size: u64) -> Option<Likely> {
    let all = list(open(&one, size, false)?, size)?;
    let path = Path::new(&one.path);
    // ein ZIP, das sich selbst enthält, gibt es wirklich
    if all.iter().any(|e| path.parent().is_some_and(|p| p.join(&e.path) == path)) {
        return None;
    }
    let (own, dir) = (path.with_extension(""), path.parent()?);
    let first = own.to_str()?.strip_suffix(')').and_then(|p| p.rsplit_once(" (")).filter(|p| p.1.bytes().all(|b| b.is_ascii_digit())).map(|p| PathBuf::from(p.0));
    let (base, seal) = [Some(own), first, Some(dir.to_path_buf())].into_iter().flatten().find_map(|b| seal(&b, &all).map(|s| (b, s)))?;
    Some(Likely { size, all, base, seal, one })
}

/// Jede ausgepackte Datei lesen und mit der Prüfsumme im ZIP vergleichen.
pub(super) fn check(z: Likely, prog: &Progress) -> Option<Zip> {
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
    Some(Zip { zip: Twin { id: z.one.id, mtime: z.one.mtime, place: place(&z.one.path) }, size: z.size, files: z.all.len() as u64, base: z.base, top, seal: z.seal })
}

/// Nur echte Dateien, die ganz auf dieser Platte liegen: Was in der Cloud liegt, lüde das Lesen herunter.
fn local(p: &Path) -> Option<std::fs::Metadata> {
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

/// `None`, sobald eine Datei fehlt oder anders groß ist.
fn seal(base: &Path, all: &[Entry]) -> Option<u64> {
    let mut h = DefaultHasher::new();
    for e in all {
        let m = local(&base.join(&e.path)).filter(|m| m.len() == e.size)?;
        let at = m.modified().ok()?.duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos());
        h.write_u128(at);
    }
    Some(h.finish())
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

/// Was in dem ZIP steckt. `None`: beschädigt, verschlüsselt, auf mehrere Teile verteilt oder leer.
fn list(mut file: impl Read + Seek, size: u64) -> Option<Vec<Entry>> {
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
    let (mut parts, mut count, mut long, mut at) = (num(&tail, end + 4, 4), num(&tail, end + 10, 2), num(&tail, end + 12, 4), from + end as u64);
    if count == 0xFFFF || long == 0xFFFF_FFFF || num(&tail, end + 16, 4) == 0xFFFF_FFFF {
        // Sehr große haben davor noch ein zweites Ende mit längeren Zahlen
        let hint = piece(at.checked_sub(20)?, 20)?;
        if hint.starts_with(b"PK\x06\x07") {
            at = num(&hint, 8, 8);
            let more = piece(at, 56).filter(|m| m.starts_with(b"PK\x06\x06"))?;
            (parts, count, long) = (num(&more, 16, 8), num(&more, 32, 8), num(&more, 40, 8));
        }
    }
    if parts != 0 || long > ROOM {
        return None;
    }
    let dir = piece(at.checked_sub(long)?, long)?;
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
        let path = std::str::from_utf8(text).map_or_else(|_| text.iter().map(|&b| old(b)).collect(), str::to_owned).replace('\\', "/");
        // Ordner, und was ein Mac nur für sich dazulegt
        if path.ends_with('/') || path.starts_with("__MACOSX/") {
            continue;
        }
        // nichts, was aus dem Ordner hinausführt
        if flags & 1 != 0 || path.contains(':') || path.split('/').any(|p| matches!(p, "" | "." | "..")) {
            return None;
        }
        all.push(Entry { path, size, crc });
    }
    (!all.is_empty()).then_some(all)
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

    #[test]
    fn nur_ganz_ausgepackte() {
        let top = Path::new(env!("CARGO_MANIFEST_DIR")).join(format!("target/zip-{}", std::process::id()));
        let _ = fs::remove_dir_all(&top);
        let put = |p: &str, b: &[u8]| {
            fs::create_dir_all(top.join(p).parent().unwrap()).unwrap();
            fs::write(top.join(p), b).unwrap();
        };
        let big = vec![7u8; 1_100_000];
        let small: &[(&str, &[u8])] = &[("Bilder/Übung.txt", b"hallo"), ("leer", b""), ("groß.bin", &big)];
        // gleich ausgepackt: in einem eigenen Ordner, im selben, mit langen Zahlen und mit Beiwerk vom Mac
        for dir in ["eigener/a", "selber", "lang/b", "mac/c", "anders/d", "fehlt/e", "größer/f"] {
            small.iter().for_each(|(p, b)| put(&format!("{dir}/{p}"), b));
        }
        put("eigener/a.zip", &pack(small, 0x800, false));
        put("selber/x.ZIP", &pack(small, 0x800, false));
        put("eigener/a (12).zip", &pack(small, 0x800, false));
        put("lang/b.zip", &pack(small, 0x800, true));
        put("mac/c.zip", &pack(&[small, &[("__MACOSX/._x", b"1"), ("Ordner/", b"")]].concat(), 0x800, false));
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

        let find = || {
            let t = crate::scan(top.to_str().unwrap(), &Progress::default()).unwrap();
            let prog = Progress::default();
            let f = Search::new(&t, t.root, 0).run(&prog).unwrap();
            assert_eq!(prog.done.load(Relaxed), prog.total.load(Relaxed));
            (t, f.zips)
        };
        let (t, zips) = find();
        let mut got: Vec<&str> = zips.iter().map(|z| t.name(z.zip.id)).collect();
        got.sort();
        assert_eq!(got, ["a (12).zip", "a.zip", "b.zip", "c.zip", "x.ZIP"]);
        assert!(zips.iter().all(|z| z.files == 3 && z.here(&t) && z.still(&t.label(z.zip.id))));

        // nach der Suche geändert, gelöscht, ZIP erneuert
        put("eigener/a/leer", b"");
        fs::File::options().write(true).open(top.join("eigener/a/leer")).unwrap().set_modified(std::time::UNIX_EPOCH).unwrap();
        fs::remove_dir_all(top.join("lang/b/Bilder")).unwrap();
        let ok = |name: &str| zips.iter().find(|z| t.name(z.zip.id) == name).is_some_and(|z| z.still(&t.label(z.zip.id)));
        assert_eq!(["a.zip", "b.zip", "c.zip", "x.ZIP"].map(ok), [false, false, true, true]);
        fs::remove_file(top.join("selber/x.ZIP")).unwrap();
        fs::remove_file(top.join("mac/c/groß.bin")).unwrap();
        assert!(!ok("x.ZIP") && !ok("c.zip"));
        // frisch gesucht gilt der geänderte Zeitpunkt wieder
        let (t, fresh) = find();
        let mut got: Vec<&str> = fresh.iter().map(|z| t.name(z.zip.id)).collect();
        got.sort();
        assert_eq!(got, ["a (12).zip", "a.zip"]);
        // in der Liste bleibt nur, was es im neuen Baum noch gibt
        assert!(fresh.iter().all(|z| z.here(&t)) && !zips.iter().any(|z| z.top.contains("mac") && z.here(&t)));
        fs::remove_dir_all(&top).unwrap();
    }

    #[test]
    fn alte_namen() {
        assert_eq!([b'a', 0x80, 0x9A, 0xE1, 0xFF].map(old), ['a', 'Ç', 'Ü', 'ß', '\u{A0}']);
        (0..=255).for_each(|b| _ = old(b));
    }

    /// Kaputte ZIPs dürfen nichts durcheinanderbringen.
    #[test]
    fn verstuemmelt() {
        let whole = [false, true].map(|long| pack(&[("a", b"1"), ("b/ü", b"22"), ("c", b"")], 0, long));
        let mut x = 0x9E37_79B9_7F4A_7C15u64;
        let mut any = move |n: usize| {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            (x >> 11) as usize % n
        };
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
            let size = b.len() as u64;
            read += list(std::io::Cursor::new(b), size).is_some() as u32;
            assert!(n > 1 || read == n as u32 + 1);
        }
        assert!(read > 1000 && read < 20_000, "{read}");
    }
}
