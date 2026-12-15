//! NTFS-Strukturen zerlegen. Reine Funktionen auf Bytes, ohne Ein-/Ausgabe.

#[inline]
pub fn u16le(b: &[u8], o: usize) -> u16 {
    u16::from_le_bytes([b[o], b[o + 1]])
}
#[inline]
pub fn u32le(b: &[u8], o: usize) -> u32 {
    u32::from_le_bytes(b[o..o + 4].try_into().unwrap())
}
#[inline]
pub fn u64le(b: &[u8], o: usize) -> u64 {
    u64::from_le_bytes(b[o..o + 8].try_into().unwrap())
}
/// Untere 48 Bit eines Verweises = Nummer des MFT-Eintrags.
pub const REF: u64 = 0xFFFF_FFFF_FFFF;

/// FILETIME (100 ns seit 1601) -> Unix-Sekunden.
#[inline]
pub fn unix(ft: u64) -> u32 {
    (ft / 10_000_000).saturating_sub(11_644_473_600).min(u32::MAX as u64) as u32
}

#[derive(Clone, Copy, Debug)]
pub struct Geometry {
    pub cluster: u64,
    pub record: usize,
    pub mft_lcn: u64,
    pub serial: u64,
    pub sector: u64,
}

pub fn geometry(boot: &[u8]) -> Result<Geometry, String> {
    if boot.len() < 512 || &boot[3..11] != b"NTFS    " {
        return Err("kein NTFS".into());
    }
    let sector = u16le(boot, 0x0B) as u64;
    let spc = match boot[0x0D] {
        x if x > 0x80 => 1u64 << (256 - x as u32).min(16),
        x => x as u64,
    };
    let cluster = sector * spc;
    let cpr = boot[0x40] as i8;
    let record = if cpr < 0 { 1usize << (-(cpr as i32)).min(20) } else { (cpr as u64 * cluster) as usize };
    if !(512..=4096).contains(&sector) || cluster == 0 || !(512..=65536).contains(&record) || !record.is_power_of_two() {
        return Err(format!("unbekannter Aufbau (Cluster {cluster}, Eintrag {record})"));
    }
    Ok(Geometry { cluster, record, mft_lcn: u64le(boot, 0x30), serial: u64le(boot, 0x48), sector })
}

/// NTFS tauscht die letzten 2 Bytes jedes 512er-Blocks gegen eine Prüfzahl: zurücktauschen.
#[inline]
pub fn fixup(rec: &mut [u8]) -> bool {
    let (off, cnt) = (u16le(rec, 4) as usize, u16le(rec, 6) as usize);
    if cnt < 2 || off + cnt * 2 > rec.len() || (cnt - 1) * 512 > rec.len() {
        return false;
    }
    let usn = [rec[off], rec[off + 1]];
    for i in 1..cnt {
        let end = i * 512 - 2;
        if rec[end..end + 2] != usn {
            return false; // halb geschriebener Eintrag
        }
        rec[end] = rec[off + i * 2];
        rec[end + 1] = rec[off + i * 2 + 1];
    }
    true
}

/// (Typ, Anfang, Länge) aller Attribute.
#[inline]
pub fn attrs(rec: &[u8]) -> impl Iterator<Item = (u32, usize, usize)> + '_ {
    let mut off = u16le(rec, 0x14) as usize;
    std::iter::from_fn(move || {
        if off + 24 > rec.len() {
            return None;
        }
        let (ty, len) = (u32le(rec, off), u32le(rec, off + 4) as usize);
        if ty == 0xFFFF_FFFF || len < 24 || off + len > rec.len() {
            return None;
        }
        off += len;
        Some((ty, off - len, len))
    })
}

/// Inhalt eines Attributs, das direkt im Eintrag steht.
#[inline]
pub fn resident(rec: &[u8], off: usize, len: usize) -> Option<&[u8]> {
    let vl = u32le(rec, off + 0x10) as usize;
    let v = u16le(rec, off + 0x14) as usize;
    (v + vl <= len).then(|| &rec[off + v..off + v + vl])
}

/// Datenläufe: (erster Cluster, Anzahl). Löcher (sparse) haben Cluster u64::MAX.
pub fn runs(mut a: &[u8]) -> Option<Vec<(u64, u64)>> {
    let (mut out, mut lcn) = (Vec::new(), 0i64);
    while let Some(&h) = a.first().filter(|&&h| h != 0) {
        let (ls, os) = ((h & 15) as usize, (h >> 4) as usize);
        if ls == 0 || ls > 8 || os > 8 || 1 + ls + os > a.len() {
            return None;
        }
        let mut n = [0u8; 8];
        n[..ls].copy_from_slice(&a[1..1 + ls]);
        let d = &a[1 + ls..1 + ls + os];
        if os == 0 {
            out.push((u64::MAX, u64::from_le_bytes(n)));
        } else {
            let mut x = [if d[os - 1] & 0x80 != 0 { 0xFF } else { 0 }; 8];
            x[..os].copy_from_slice(d);
            lcn = lcn.checked_add(i64::from_le_bytes(x))?;
            out.push((u64::try_from(lcn).ok()?, u64::from_le_bytes(n)));
        }
        a = &a[1 + ls + os..];
    }
    Some(out)
}

/// Datenläufe eines Attributs, das außerhalb des Eintrags liegt.
pub fn attr_runs(rec: &[u8], off: usize, len: usize) -> Option<Vec<(u64, u64)>> {
    if len < 0x40 {
        return None;
    }
    let r = u16le(rec, off + 0x20) as usize;
    if r > len {
        return None;
    }
    runs(&rec[off + r..off + len])
}

/// Was ein Eintrag über eine Datei verrät.
#[derive(Clone, Copy, Default, Debug)]
pub struct Parsed {
    /// 0 = Haupteintrag, sonst der Haupteintrag, zu dem diese Fortsetzung gehört
    pub base: u64,
    pub is_dir: bool,
    /// (Elternordner, Anfang, Bytes) des Namens im Eintrag
    pub name: Option<(u64, usize, usize)>,
    /// Name ist nur der DOS-Kurzname (PROGRA~1); der richtige steht in einer Fortsetzung
    pub short: bool,
    pub size: Option<u64>,
    pub alloc: u64,
    pub mtime: u32,
    pub attrs: u32,
}

/// Eintrag muss schon durch `fixup` sein. None = unbenutzt.
#[inline]
pub fn parse(rec: &[u8]) -> Option<Parsed> {
    if u16le(rec, 0x16) & 1 == 0 {
        return None;
    }
    let mut p = Parsed { base: u64le(rec, 0x20) & REF, is_dir: rec[0x16] & 2 != 0, ..Default::default() };
    let mut dos = None;
    for (ty, off, len) in attrs(rec) {
        let nonres = rec[off + 8] != 0;
        match ty {
            0x10 if !nonres => {
                if let Some(v) = resident(rec, off, len).filter(|v| v.len() >= 0x24) {
                    p.mtime = unix(u64le(v, 8));
                    p.attrs = u32le(v, 0x20) & 0x7FFF_FFFF;
                }
            }
            0x30 if !nonres && p.name.is_none() => {
                if let Some(v) = resident(rec, off, len).filter(|v| v.len() >= 0x42) {
                    let nl = v[0x40] as usize * 2;
                    if v.len() >= 0x42 + nl && nl > 0 {
                        let start = off + u16le(rec, off + 0x14) as usize + 0x42;
                        let x = Some((u64le(v, 0) & REF, start, nl));
                        // 2 = DOS-Kurzname (PROGRA~1); der richtige Name ist ein eigenes Attribut
                        if v[0x41] == 2 {
                            dos = x
                        } else {
                            p.name = x
                        }
                    }
                }
            }
            0x80 => {
                // Ohne Namen = Dateiinhalt. Mit Namen = Nebenstrom: belegt Platz (auch der gepackte
                // Inhalt von CompactOS-Dateien liegt dort), zählt aber nicht zur Dateigröße.
                let main = rec[off + 9] == 0;
                if !nonres {
                    if main {
                        p.size = Some(u32le(rec, off + 0x10) as u64);
                    }
                } else if len >= 0x40 && u64le(rec, off + 0x10) == 0 {
                    // komprimiert/sparse: der wirklich belegte Platz steht extra
                    let packed = u16le(rec, off + 0x0C) & 0x80FF != 0 && len >= 0x48;
                    p.alloc += u64le(rec, off + if packed { 0x40 } else { 0x28 });
                    if main {
                        p.size = Some(u64le(rec, off + 0x30));
                    }
                }
            }
            0xA0 if nonres && len >= 0x40 && u64le(rec, off + 0x10) == 0 => p.alloc += u64le(rec, off + 0x28),
            t if t > 0xA0 => break, // Attribute sind nach Typ sortiert
            _ => {}
        }
    }
    if p.name.is_none() {
        (p.name, p.short) = (dos, dos.is_some());
    }
    Some(p)
}

/// Verweise einer $ATTRIBUTE_LIST: (Typ, hat Namen, Eintrag).
pub fn attr_list(v: &[u8]) -> Vec<(u32, bool, u64)> {
    let (mut out, mut o) = (Vec::new(), 0);
    while o + 0x1A <= v.len() {
        let l = u16le(v, o + 4) as usize;
        if l < 0x1A {
            break;
        }
        out.push((u32le(v, o), v[o + 6] != 0, u64le(v, o + 0x10) & REF));
        o += l;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn datenlaeufe() {
        // 0x18 Cluster ab 0x5634, 0x10 Cluster 0x100 davor, dann ein Loch von 8
        let r = runs(&[0x21, 0x18, 0x34, 0x56, 0x21, 0x10, 0x00, 0xFF, 0x01, 0x08, 0x00]).unwrap();
        assert_eq!(r, vec![(0x5634, 0x18), (0x5534, 0x10), (u64::MAX, 8)]);
        assert!(runs(&[0x21, 0x18]).is_none());
        assert!(runs(&[0x11, 0x01, 0x80, 0x00]).is_none(), "negativer Cluster");
    }

    /// Zufallsmüll mit gültig aussehenden Attribut-Köpfen darf nie abstürzen.
    #[test]
    fn muell_stuerzt_nicht_ab() {
        let mut x = 1u32;
        let mut rnd = || {
            x ^= x << 13;
            x ^= x >> 17;
            x ^= x << 5;
            x
        };
        for _ in 0..20_000 {
            let mut r: Vec<u8> = (0..1024).map(|_| rnd() as u8).collect();
            r[0x14..0x16].copy_from_slice(&0x38u16.to_le_bytes());
            r[0x16] |= 1;
            for k in 0..8usize {
                let o = 0x38 + k * 0x60;
                let ty = [0x10u32, 0x20, 0x30, 0x80, 0xA0][rnd() as usize % 5];
                r[o..o + 4].copy_from_slice(&ty.to_le_bytes());
                r[o + 4..o + 8].copy_from_slice(&0x60u32.to_le_bytes());
                r[o + 8] &= 1;
                r[o + 0x10..o + 0x14].copy_from_slice(&(rnd() % 0x80).to_le_bytes());
                r[o + 0x14..o + 0x16].copy_from_slice(&((rnd() % 0x60) as u16).to_le_bytes());
            }
            fixup(&mut r.clone());
            parse(&r);
            attr_list(&r);
            for (_, o, l) in attrs(&r) {
                attr_runs(&r, o, l);
            }
        }
    }

    /// Eintrag nur mit Kurznamen: als solcher markiert; mit beiden Namen gewinnt der lange.
    #[test]
    fn kurzname() {
        let name = |kind: u8, text: &str| {
            let mut v = vec![0u8; 0x42];
            v[0] = 5;
            v[0x40] = text.len() as u8;
            v[0x41] = kind;
            v.extend(text.encode_utf16().flat_map(u16::to_le_bytes));
            let len = (0x18 + v.len()).next_multiple_of(8);
            let mut a = vec![0u8; len];
            a[0] = 0x30;
            a[4..8].copy_from_slice(&(len as u32).to_le_bytes());
            a[0x10..0x14].copy_from_slice(&(v.len() as u32).to_le_bytes());
            a[0x14] = 0x18;
            a[0x18..0x18 + v.len()].copy_from_slice(&v);
            a
        };
        let rec = |names: &[Vec<u8>]| {
            let mut r = vec![0u8; 0x38];
            r[0x14] = 0x38;
            r[0x16] = 1;
            names.iter().for_each(|n| r.extend(n));
            r.extend([0xFF; 4]);
            r.resize(1024, 0);
            r
        };
        let (dos, lang) = (name(2, "ACMIGR~1.DLL"), name(1, "acmigration.dll"));
        let p = parse(&rec(&[dos.clone()])).unwrap();
        assert!(p.short && p.name.is_some());
        let r = rec(&[dos, lang]);
        let p = parse(&r).unwrap();
        let (parent, s, l) = p.name.unwrap();
        assert!(!p.short && parent == 5 && r[s] == b'a' && l == 30);
    }

    #[test]
    fn zeit() {
        assert_eq!(unix(133_485_408_000_000_000), 1_704_067_200); // 01.01.2024
        assert_eq!(unix(0), 0);
    }
}
