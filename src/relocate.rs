//! Die MFT auf der SSD frisch ablegen. Windows beschreibt sie über Monate in winzigen Stücken; auf
//! den Speicherchips liegt sie dann so ungünstig, dass die SSD sie nur noch mit halber Kraft liest.
//! Ein Umzug in einen freien Bereich schreibt sie am Stück neu.
//!
//! Den Umzug macht NTFS selbst (FSCTL_MOVE_FILE, die Schnittstelle aller Defragmentierer): Inhalt
//! kopieren, dann über das NTFS-Protokoll umschalten. Bricht es irgendwo ab, gilt für jedes Stück
//! entweder der alte oder der neue Platz. Hier wird nie selbst auf die Platte geschrieben.
use crate::disk::{Device, Event};
use crate::ntfs::{u32le, u64le};

const POINTERS: u32 = 0x0009_0073;
const BITMAP: u32 = 0x0009_006F;
const MOVE: u32 = 0x0009_0074;
const MORE: u32 = 234;

/// Der Anfang bleibt liegen: darauf zeigt der Bootsektor. 256 Cluster = 1 MB.
const KEEP: u64 = 256;
/// Cluster je Auftrag. Solange einer läuft, warten andere Programme auf die MFT, deshalb klein.
const STEP: u64 = 1024;
/// Verschiebungen um Vielfache von 16 KB sind für Schattenkopien ohne Zusatzkosten.
const ALIGN: u64 = 4;

/// (erster Cluster in der Datei, erster Cluster auf der Platte, Anzahl)
pub type Extent = (u64, u64, u64);

pub fn extents(f: &Device) -> Result<Vec<Extent>, String> {
    let (ev, mut out, mut vcn) = (Event::new()?, Vec::new(), 0u64);
    let mut buf = vec![0u8; 64 << 10];
    loop {
        // Bei ERROR_MORE_DATA ist der Puffer gültig gefüllt
        let more = match f.ioctl(&ev, POINTERS, &vcn.to_le_bytes(), &mut buf) {
            Ok(_) => false,
            Err(MORE) => true,
            Err(e) => return Err(format!("Lage der MFT nicht lesbar (Fehler {e})")),
        };
        let n = u32le(&buf, 0) as usize;
        let mut at = u64le(&buf, 8);
        for i in 0..n.min((buf.len() - 16) / 16) {
            let (next, lcn) = (u64le(&buf, 16 + i * 16), u64le(&buf, 24 + i * 16));
            if next <= at || lcn > i64::MAX as u64 {
                return Err("unerwartete Lage der MFT".into());
            }
            out.push((at, lcn, next - at));
            at = next;
        }
        if !more {
            return Ok(out);
        }
        if at <= vcn {
            return Err("Lage der MFT unvollständig".into());
        }
        vcn = at;
    }
}

/// Belegungskarte des Volumes, ein Bit je Cluster.
fn bitmap(v: &Device, clusters: u64) -> Result<Vec<u8>, String> {
    let mut b = vec![0u8; 16 + clusters.div_ceil(8) as usize + 4096];
    let n = v.ioctl(&Event::new()?, BITMAP, &0u64.to_le_bytes(), &mut b).map_err(|e| format!("Belegung nicht lesbar (Fehler {e})"))?;
    if u64le(&b, 0) != 0 || n < 16 + clusters.div_ceil(8) as usize {
        return Err("Belegung unvollständig".into());
    }
    b.truncate(n);
    b.drain(..16);
    Ok(b)
}

/// Kleinster freier Bereich mit mindestens `need` Clustern: (Anfang, Länge).
fn gap(map: &[u8], clusters: u64, need: u64) -> Option<(u64, u64)> {
    let (mut best, mut start) = (None::<(u64, u64)>, None::<u64>);
    let mut close = |start: &mut Option<u64>, end: u64| {
        if let Some(s) = start.take() {
            if end - s >= need && best.is_none_or(|b| end - s < b.1) {
                best = Some((s, end - s));
            }
        }
    };
    let mut c = 0;
    while c < clusters {
        let byte = map[(c / 8) as usize];
        if c % 8 == 0 && c + 8 <= clusters && (byte == 0 || byte == 0xFF) {
            if byte == 0 {
                start.get_or_insert(c);
            } else {
                close(&mut start, c);
            }
            c += 8;
            continue;
        }
        if byte >> (c % 8) & 1 == 0 {
            start.get_or_insert(c);
        } else {
            close(&mut start, c);
        }
        c += 1;
    }
    close(&mut start, clusters);
    best
}

/// Aufträge (VCN, Ziel, Anzahl): alles ab VCN `from` hintereinander ab Cluster `to`.
fn plan(ext: &[Extent], from: u64, to: u64) -> Vec<(u64, u64, u64)> {
    let (mut out, mut dst) = (Vec::new(), to);
    for &(vcn, lcn, n) in ext {
        let skip = from.saturating_sub(vcn).min(n);
        let (mut vcn, lcn, mut n) = (vcn + skip, lcn + skip, n - skip);
        if n == 0 {
            continue;
        }
        dst += (lcn % ALIGN + ALIGN - dst % ALIGN) % ALIGN;
        while n > 0 {
            let k = n.min(STEP);
            out.push((vcn, dst, k));
            (vcn, dst, n) = (vcn + k, dst + k, n - k);
        }
    }
    out
}

pub struct Report {
    pub before: Vec<Extent>,
    pub after: Vec<Extent>,
    pub moved: u64,
    pub cluster: u64,
}

/// MFT von Laufwerk `letter` umziehen. `dry` = nur rechnen. Jede Unstimmigkeit bricht ab.
pub fn mft(letter: char, dry: bool, mut say: impl FnMut(String)) -> Result<Report, String> {
    let v = Device::control(&format!(r"\\.\{letter}:"))?;
    let geo = crate::ntfs::geometry(&Device::direct(&format!(r"\\.\{letter}:"), 0)?.read(0, 4096)?)?;
    let info = crate::sys::drive_info(&format!(r"{letter}:\")).ok_or("Laufwerk unbekannt")?;
    let clusters = info.total / geo.cluster;
    let f = Device::attributes(&format!(r"\\.\{letter}:\$MFT::$DATA"))?;
    let before = extents(&f)?;
    let size: u64 = before.iter().map(|e| e.2).sum();
    if before.first().map(|e| (e.0, e.1)) != Some((0, geo.mft_lcn)) {
        return Err("Lage der MFT passt nicht zum Bootsektor".into());
    }
    let total = size.saturating_sub(KEEP);
    // Windows braucht weiter Luft: mindestens 10 GB oder das Doppelte der MFT
    let spare = (total * geo.cluster * 2).max(if info.total > 100 << 30 { 10 << 30 } else { 0 });
    if info.free < total * geo.cluster + spare {
        return Err("zu wenig freier Platz".into());
    }
    let target = |left: u64| -> Result<u64, String> {
        let need = left + before.len() as u64 * ALIGN;
        let (at, len) = gap(&bitmap(&v, clusters)?, clusters, need).ok_or("kein freier Bereich am Stück, der groß genug ist")?;
        // ans Ende der Lücke: vorne legt Windows als Nächstes neue Dateien ab
        Ok(at + len - need)
    };
    let mut to = target(total)?;
    say(format!("MFT: {} MB in {} Stücken, Ziel ab Cluster {to}", (size * geo.cluster) >> 20, before.len()));
    if dry {
        return Ok(Report { after: before.clone(), before, moved: 0, cluster: geo.cluster });
    }
    let ev = Event::new()?;
    let (mut moved, mut shown, mut stuck) = (0u64, 0, 0);
    while moved < total {
        let start = moved;
        for (vcn, lcn, n) in plan(&before, KEEP + moved, to) {
            let mut q = [0u8; 32]; // MOVE_FILE_DATA
            q[..8].copy_from_slice(&f.raw().to_le_bytes());
            q[8..16].copy_from_slice(&vcn.to_le_bytes());
            q[16..24].copy_from_slice(&lcn.to_le_bytes());
            q[24..28].copy_from_slice(&(n as u32).to_le_bytes());
            if let Err(e) = v.ioctl(&ev, MOVE, &q, &mut []) {
                if e != 5 {
                    return Err(format!("Windows lehnt den Umzug bei {} von {} MB ab (Fehler {e}). Nichts ist beschädigt, der Rest liegt am alten Platz", (moved * geo.cluster) >> 20, (total * geo.cluster) >> 20));
                }
                // 5 = dort hat ein anderes Programm gerade etwas abgelegt: neuen Platz suchen
                stuck = if moved > start { 0 } else { stuck + 1 };
                say(format!("Platz war belegt (Fehler {e}) bei {} MB, neuer Platz", (moved * geo.cluster) >> 20));
                if stuck == 8 {
                    return Err(format!("Windows lehnt den Umzug ab {} von {} MB ab (Fehler {e}). Nichts ist beschädigt, der Rest liegt am alten Platz", (moved * geo.cluster) >> 20, (total * geo.cluster) >> 20));
                }
                to = target(total - moved)?;
                break;
            }
            moved += n;
            if moved * 10 / total > shown {
                shown = moved * 10 / total;
                say(format!("{} %", shown * 10));
            }
        }
    }
    let after = extents(&f)?;
    Ok(Report { before, after, moved, cluster: geo.cluster })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn luecke_finden() {
        let mut m = vec![0xFFu8; 16];
        m[1] = 0b0000_1111; // frei ab 12
        m[2] = 0;
        m[3] = 0b1111_1110; // frei bis 24
        m[8] = 0;
        m[15] = 0b0000_1111; // frei 124..128
        assert_eq!(gap(&m, 128, 5), Some((64, 8)));
        assert_eq!(gap(&m, 128, 9), Some((12, 13)));
        assert_eq!(gap(&m, 128, 4), Some((124, 4)));
        assert_eq!(gap(&m, 126, 1), Some((124, 2)));
        assert_eq!(gap(&m, 128, 14), None);
    }

    #[test]
    fn auftraege() {
        let ext = [(0, 1000, 300), (300, 5001, 2000), (2300, 9002, 10)];
        let p = plan(&ext, KEEP, 20_000);
        assert_eq!(p, [(256, 20_000, 44), (300, 20_045, 1024), (1324, 21_069, 976), (2300, 22_046, 10)]);
        // deckt genau alles ab KEEP ab, überlappt nicht, bleibt im Versatz von 16 KB
        assert_eq!(p.iter().map(|j| j.2).sum::<u64>(), 2310 - KEEP);
        for w in p.windows(2) {
            assert!(w[0].1 + w[0].2 <= w[1].1 && w[0].0 + w[0].2 == w[1].0);
        }
        for (vcn, dst, _) in p {
            let e = ext.iter().rev().find(|e| e.0 <= vcn).unwrap();
            assert_eq!((e.1 + vcn - e.0) % ALIGN, dst % ALIGN);
        }
        assert!(plan(&[(0, 50, 100)], KEEP, 7).is_empty());
        // nach einer Absage geht es mitten in einem Stück weiter
        assert_eq!(plan(&ext, 1324, 80_000)[0], (1324, 80_001, 976));
    }
}
