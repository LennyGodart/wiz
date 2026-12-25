//! Speicher für Millionen Dateinamen und die Tabelle der Endungen.
use std::collections::HashMap;
use std::sync::atomic::{AtomicU32, AtomicU64, AtomicUsize, Ordering::*};
use std::sync::Mutex;

/// Adressraum reservieren und erst bei Bedarf mit Speicher füllen.
#[cfg(windows)]
pub(crate) mod space {
    #[link(name = "kernel32")]
    extern "system" {
        fn VirtualAlloc(addr: *mut u8, size: usize, kind: u32, protect: u32) -> *mut u8;
        fn VirtualFree(addr: *mut u8, size: usize, kind: u32) -> i32;
    }
    pub fn reserve(size: usize) -> *mut u8 {
        unsafe { VirtualAlloc(std::ptr::null_mut(), size, 0x2000, 1) } // MEM_RESERVE, PAGE_NOACCESS
    }
    pub unsafe fn commit(at: *mut u8, len: usize) -> bool {
        !VirtualAlloc(at, len, 0x1000, 4).is_null() // MEM_COMMIT, PAGE_READWRITE
    }
    pub unsafe fn release(at: *mut u8, _: usize) {
        VirtualFree(at, 0, 0x8000);
    }
}
#[cfg(not(windows))]
pub(crate) mod space {
    use rustix::mm::{mmap_anonymous, munmap, MapFlags, ProtFlags};
    pub fn reserve(size: usize) -> *mut u8 {
        // Linux belegt jede Seite ohnehin erst beim ersten Schreiben
        unsafe { mmap_anonymous(std::ptr::null_mut(), size, ProtFlags::READ | ProtFlags::WRITE, MapFlags::PRIVATE | MapFlags::NORESERVE) }.map_or(std::ptr::null_mut(), |p| p.cast())
    }
    pub unsafe fn commit(_: *mut u8, _: usize) -> bool {
        true
    }
    pub unsafe fn release(at: *mut u8, size: usize) {
        let _ = munmap(at.cast(), size);
    }
}

/// 4 GB reservierter Adressraum, Speicher wird erst blockweise belegt. Viele Threads schreiben
/// gleichzeitig, jeder in seinen eigenen Block. Eintrag = u16 Länge + UTF-8.
pub struct Arena {
    base: *mut u8,
    next: AtomicUsize,
    /// angefangene Blöcke (Anfang, Ende) von Schreibern, die fertig sind: Dort geht es weiter, sonst kostet
    /// jedes F5 einen ganzen Block für vielleicht einen neuen Namen
    spare: Mutex<Vec<(usize, usize)>>,
    /// für jede Arena eine andere; die Adresse taugt dafür nicht, die nächste kann dieselbe haben
    pub id: u64,
}
unsafe impl Send for Arena {}
unsafe impl Sync for Arena {}

const CAP: usize = 0xFFF0_0000;
/// Klein, denn am Ende bleibt von jedem Thread ein angefangener Block übrig.
const BLOCK: usize = 128 << 10;

impl Default for Arena {
    fn default() -> Self {
        Self::new()
    }
}

impl Arena {
    pub fn new() -> Self {
        let base = space::reserve(CAP);
        assert!(!base.is_null(), "kein Adressraum für Namen");
        static COUNT: AtomicU64 = AtomicU64::new(1);
        Arena { base, next: AtomicUsize::new(0), spare: Mutex::default(), id: COUNT.fetch_add(1, Relaxed) }
    }

    /// `len` Bytes (auf volle Blöcke gerundet) belegen; liefert die Position.
    pub fn grab(&self, len: usize) -> usize {
        let len = len.next_multiple_of(BLOCK);
        let at = self.next.fetch_add(len, Relaxed);
        assert!(at + len <= CAP, "zu viele Namen");
        assert!(unsafe { space::commit(self.base.add(at), len) }, "Speicher voll");
        at
    }

    /// Wird der Platz knapp? Jeder Rescan hängt neue Namen hinten an.
    pub fn crowded(&self) -> bool {
        self.next.load(Relaxed) > CAP / 4 * 3
    }

    /// # Safety
    /// Nur für einen Bereich, den der Aufrufer selbst per `grab` geholt hat.
    #[allow(clippy::mut_from_ref)]
    pub unsafe fn slice_mut(&self, at: usize, len: usize) -> &mut [u8] {
        std::slice::from_raw_parts_mut(self.base.add(at), len)
    }

    /// Name an einer Position; unsinnige Positionen liefern einen Platzhalter statt eines Absturzes.
    pub fn get(&self, at: u32) -> &str {
        self.raw(at).and_then(|b| std::str::from_utf8(b).ok()).unwrap_or("?")
    }

    #[inline]
    fn raw(&self, at: u32) -> Option<&[u8]> {
        // nur genau diesen Namen anfassen: nebenan darf ein anderer Thread gerade schreiben
        let (at, end) = (at as usize, self.next.load(Relaxed));
        if at + 2 > end {
            return None;
        }
        let h = unsafe { std::slice::from_raw_parts(self.base.add(at), 2) };
        let len = u16::from_le_bytes([h[0], h[1]]) as usize;
        if at + 2 + len > end {
            return None;
        }
        Some(unsafe { std::slice::from_raw_parts(self.base.add(at + 2), len) })
    }
}

impl Drop for Arena {
    fn drop(&mut self) {
        unsafe { space::release(self.base, CAP) };
    }
}

/// Ein abgelegter Name: Position, Hash der Endung (0 = keine), Länge der Endung.
#[derive(Clone, Copy)]
pub struct Stored {
    pub at: u32,
    pub ext: u64,
    pub ext_len: usize,
}

/// Wo ein Name schon steht. Zwei von drei Dateien heißen wie eine andere (`index.js`, `package.json`),
/// die brauchen keinen eigenen Platz. Was nicht in die Tabelle passt, steht eben doppelt da.
/// Eine Tabelle gilt für genau eine Arena.
pub struct Seen(Box<[AtomicU32]>);

impl Default for Seen {
    fn default() -> Self {
        Seen((0..1 << 18).map(|_| AtomicU32::new(0)).collect())
    }
}

impl Seen {
    #[inline]
    fn slot(&self, name: &[u8]) -> &AtomicU32 {
        const K: u64 = 0x9E37_79B9_7F4A_7C15;
        let mut h = name.len() as u64;
        let mut add = |w: u64| {
            h = (h ^ w).wrapping_mul(K);
            h ^= h >> 32;
        };
        let mut words = name.chunks_exact(8);
        words.by_ref().for_each(|w| add(u64::from_le_bytes(w.try_into().unwrap())));
        add(words.remainder().iter().fold(0, |x, &b| x << 8 | b as u64));
        &self.0[h as usize & (self.0.len() - 1)]
    }
}

impl Drop for NameWriter<'_> {
    fn drop(&mut self) {
        if self.pos + Self::ROOM <= self.end {
            // nach einem Absturz im Scan nicht noch einmal abstürzen
            if let Ok(mut spare) = self.arena.spare.lock() {
                spare.push((self.pos, self.end));
            }
        }
    }
}

/// Schreibkopf eines Threads in der Arena.
pub struct NameWriter<'a> {
    arena: &'a Arena,
    seen: Option<&'a Seen>,
    pos: usize,
    end: usize,
}

impl<'a> NameWriter<'a> {
    const ROOM: usize = 800; // 255 UTF-16-Zeichen sind höchstens 765 Byte

    pub fn new(arena: &'a Arena) -> Self {
        NameWriter { arena, seen: None, pos: 0, end: 0 }
    }

    /// Gleiche Namen nur einmal ablegen.
    pub fn sharing(mut self, seen: &'a Seen) -> Self {
        self.seen = Some(seen);
        self
    }

    /// An einer Stelle weiterschreiben, die vorher `pause` geliefert hat.
    pub fn resume(arena: &'a Arena, pos: usize, end: usize) -> Self {
        NameWriter { arena, seen: None, pos, end }
    }
    pub fn pause(self) -> (usize, usize) {
        let at = (self.pos, self.end);
        std::mem::forget(self); // sonst schriebe dort bald noch jemand
        at
    }

    /// Steht an `old` schon derselbe Name? Dann braucht `new`, eben erst abgelegt, keinen eigenen Platz.
    pub fn keep(&mut self, new: Stored, old: u32) -> Stored {
        let Some(name) = self.arena.raw(new.at).filter(|_| old != 0 && old != new.at) else { return new };
        if self.arena.raw(old) != Some(name) {
            return new;
        }
        if new.at as usize + 2 + name.len() == self.pos {
            self.pos = new.at as usize;
        }
        Stored { at: old, ..new }
    }

    #[inline]
    fn room(&mut self) -> &'a mut [u8] {
        if self.pos + Self::ROOM > self.end {
            let begun = self.arena.spare.lock().unwrap().pop();
            (self.pos, self.end) = begun.unwrap_or_else(|| {
                let at = self.arena.grab(BLOCK);
                (at.max(2), at + BLOCK) // Position 0 heißt „kein Name“
            });
        }
        unsafe { self.arena.slice_mut(self.pos, Self::ROOM) }
    }

    #[inline]
    fn done(&mut self, room: &mut [u8], len: usize) -> Stored {
        room[..2].copy_from_slice(&(len as u16).to_le_bytes());
        let (ext, ext_len) = ext_hash(&room[2..2 + len]);
        let at = self.pos as u32;
        if let Some(slot) = self.seen.map(|s| s.slot(&room[2..2 + len])) {
            // Acquire und Release: Was hier steht, hat der andere Thread vorher fertig geschrieben
            let old = slot.load(Acquire);
            if old != 0 && self.arena.raw(old) == Some(&room[2..2 + len]) {
                return Stored { at: old, ext, ext_len };
            }
            slot.store(at, Release);
        }
        self.pos += 2 + len;
        Stored { at, ext, ext_len }
    }

    /// Name aus UTF-16LE-Rohbytes (höchstens 255 Zeichen).
    #[inline]
    pub fn push_utf16(&mut self, raw: &[u8]) -> Stored {
        let raw = &raw[..raw.len().min(510)];
        let n = raw.len() / 2;
        let room = self.room();
        let out = &mut room[2..];
        let mut i = 0;
        // Normalfall ASCII: 8 Zeichen auf einmal
        #[cfg(target_arch = "x86_64")]
        unsafe {
            use std::arch::x86_64::*;
            let high = _mm_set1_epi16(0xFF80u16 as i16);
            while i + 8 <= n {
                let v = _mm_loadu_si128(raw.as_ptr().add(i * 2).cast());
                if _mm_movemask_epi8(_mm_cmpeq_epi16(_mm_and_si128(v, high), _mm_setzero_si128())) != 0xFFFF {
                    break;
                }
                _mm_storel_epi64(out.as_mut_ptr().add(i).cast(), _mm_packus_epi16(v, v));
                i += 8;
            }
        }
        while i < n && raw[2 * i + 1] == 0 && raw[2 * i] < 0x80 {
            out[i] = raw[2 * i];
            i += 1;
        }
        let mut len = i;
        if i < n {
            let units = raw[2 * i..2 * n].chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]]));
            for c in char::decode_utf16(units) {
                len += c.unwrap_or('\u{FFFD}').encode_utf8(&mut out[len..]).len();
            }
        }
        self.done(room, len)
    }

    pub fn push_str(&mut self, s: &str) -> Stored {
        let mut l = s.len().min(Self::ROOM - 2);
        while !s.is_char_boundary(l) {
            l -= 1;
        }
        let room = self.room();
        room[2..2 + l].copy_from_slice(&s.as_bytes()[..l]);
        self.done(room, l)
    }
}

/// Endung = alles nach dem letzten Punkt, höchstens 16 Byte, ohne Leerzeichen, davor nicht leer.
#[inline]
fn ext_hash(name: &[u8]) -> (u64, usize) {
    let lo = name.len().saturating_sub(17);
    let mut h = 0xcbf2_9ce4_8422_2325u64;
    let mut i = name.len();
    while i > lo {
        i -= 1;
        match name[i] {
            b'.' => {
                let l = name.len() - i - 1;
                return if l == 0 || i == 0 { (0, 0) } else { (h | 1, l) };
            }
            b' ' => break,
            c => h = (h ^ c.to_ascii_lowercase() as u64).wrapping_mul(0x100_0000_01b3),
        }
    }
    (0, 0)
}

/// Endung -> feste Nummer. Nummer 0 = ohne Endung.
pub struct ExtTable {
    inner: Mutex<(HashMap<u64, u32>, Vec<String>)>,
}

impl Default for ExtTable {
    fn default() -> Self {
        Self::from_names(Vec::new())
    }
}

impl ExtTable {
    pub fn from_names(mut names: Vec<String>) -> Self {
        if names.is_empty() {
            names.push(String::new());
        }
        let map = names.iter().enumerate().skip(1).map(|(i, n)| (ext_hash(format!("x.{n}").as_bytes()).0, i as u32)).collect();
        ExtTable { inner: Mutex::new((map, names)) }
    }

    pub fn names(&self) -> Vec<String> {
        self.inner.lock().unwrap().1.clone()
    }
}

/// Zwischenspeicher je Thread, damit die gemeinsame Tabelle fast nie gesperrt wird.
pub struct ExtCache<'a> {
    table: &'a ExtTable,
    arena: &'a Arena,
    slots: Vec<(u64, u32)>,
}

impl<'a> ExtCache<'a> {
    pub fn new(table: &'a ExtTable, arena: &'a Arena) -> Self {
        ExtCache { table, arena, slots: vec![(0, 0); 4096] }
    }
    /// Für wenige Namen auf einmal.
    pub fn small(table: &'a ExtTable, arena: &'a Arena) -> Self {
        ExtCache { table, arena, slots: vec![(0, 0); 16] }
    }

    #[inline]
    pub fn id(&mut self, s: Stored) -> u32 {
        if s.ext == 0 {
            return 0;
        }
        let slot = (s.ext >> 20) as usize & (self.slots.len() - 1);
        if self.slots[slot].0 != s.ext {
            self.slots[slot] = (s.ext, self.lookup(s));
        }
        self.slots[slot].1
    }

    #[cold]
    fn lookup(&self, s: Stored) -> u32 {
        let mut g = self.table.inner.lock().unwrap();
        let (map, names) = &mut *g;
        if names.len() > crate::tree::EXT as usize {
            return 0; // mehr Nummern haben im Eintrag keinen Platz
        }
        *map.entry(s.ext).or_insert_with(|| {
            let name = self.arena.raw(s.at).unwrap_or_default();
            names.push(String::from_utf8_lossy(&name[name.len() - s.ext_len.min(name.len())..]).to_ascii_lowercase());
            names.len() as u32 - 1
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// wiz bleibt tagelang offen: Ein neuer Name darf nicht jedes Mal einen ganzen Block kosten.
    #[test]
    fn angefangene_bloecke_weiterschreiben() {
        let a = Arena::new();
        let all: Vec<u32> = (0..3000).map(|i| NameWriter::new(&a).push_str(&format!("datei {i}.txt")).at).collect();
        assert!(all.iter().enumerate().all(|(i, &at)| a.get(at) == format!("datei {i}.txt")));
        assert!(a.next.load(Relaxed) <= 2 * BLOCK, "{} Blöcke", a.next.load(Relaxed) / BLOCK);
    }

    #[test]
    fn namen_und_endungen() {
        let (a, t) = (Arena::new(), ExtTable::default());
        let (mut w, mut c) = (NameWriter::new(&a), ExtCache::new(&t, &a));
        let mut ids = vec![];
        for n in ["Film.MKV", "film2.mkv", "Überraschung für Zoë 🎁.Pdf", ".gitignore", "ohne", "a.b c", "x.", "lang.abcdefghijklmnopq", "1234567890123456.txt"] {
            let u: Vec<u8> = n.encode_utf16().flat_map(u16::to_le_bytes).collect();
            let s = w.push_utf16(&u);
            assert_eq!(a.get(s.at), n);
            assert_eq!(a.get(w.push_str(n).at), n);
            ids.push(c.id(s));
        }
        assert_eq!(ids, vec![1, 1, 2, 0, 0, 0, 0, 0, 3]);
        assert_eq!(t.names(), vec!["", "mkv", "pdf", "txt"]);
        // aus gespeicherten Namen wieder aufgebaut: gleiche Nummern
        let t2 = ExtTable::from_names(t.names());
        assert_eq!(ExtCache::new(&t2, &a).id(w.push_str("neu.PDF")), 2);
    }

    /// Viele Threads legen dieselben Namen ab: Jeder liest danach seinen, und das meiste steht nur einmal da.
    #[test]
    fn gleiche_namen_teilen_sich_den_platz() {
        let (a, seen) = (Arena::new(), Seen::default());
        let name = |i: usize| match i % 4 {
            0 => "index.js".to_string(),
            1 => format!("Datei {}.txt", i % 300),
            2 => format!("größer {} 🎁.Pdf", i % 7),
            _ => format!("{:08x}", i.wrapping_mul(0x9E37_79B9)),
        };
        let stored: Vec<Vec<(usize, u32)>> = std::thread::scope(|s| {
            let work = |t: usize| {
                let (a, seen) = (&a, &seen);
                move || {
                    let mut w = NameWriter::new(a).sharing(seen);
                    (0..20_000).map(|i| (i + t * 7, w.push_str(&name(i + t * 7)).at)).collect()
                }
            };
            let all: Vec<_> = (0..8).map(|t| s.spawn(work(t))).collect();
            all.into_iter().map(|t| t.join().unwrap()).collect()
        });
        assert!(stored.iter().flatten().all(|&(i, at)| a.get(at) == name(i)));
        let mut places: Vec<u32> = stored.iter().flatten().filter(|x| x.0 % 4 != 3).map(|x| x.1).collect();
        places.sort();
        places.dedup();
        assert!(places.len() < 3000, "{} Plätze für 232 Namen", places.len());
    }

    /// Bei jedem F5 mit Adminrechten kommen viele Namen noch einmal, die sich nicht geändert haben.
    #[test]
    fn unveraenderte_namen_kosten_nichts() {
        let a = Arena::new();
        let utf = |s: &str| s.encode_utf16().flat_map(u16::to_le_bytes).collect::<Vec<u8>>();
        let mut w = NameWriter::new(&a);
        let old: Vec<u32> = ["a.txt", "Übung.mp4", "ordner"].map(|n| w.push_utf16(&utf(n)).at).into();
        let pos = w.pos;
        for _ in 0..1000 {
            for (n, &at) in ["a.txt", "Übung.mp4", "ordner"].iter().zip(&old) {
                let s = w.push_utf16(&utf(n));
                assert_eq!(w.keep(s, at).at, at);
            }
        }
        assert_eq!(w.pos, pos);
        // umbenannt oder ganz neu: eigener Platz, der alte Name bleibt
        for before in [old[0], 0] {
            let s = w.push_utf16(&utf("b.txt"));
            let s = w.keep(s, before);
            assert!(a.get(s.at) == "b.txt" && a.get(old[0]) == "a.txt" && w.pos > s.at as usize);
        }
    }

    #[test]
    fn unsinnige_position() {
        assert_eq!(Arena::new().get(12345), "?");
    }
}
