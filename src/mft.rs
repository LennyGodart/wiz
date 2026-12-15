//! Read the NTFS Master File Table straight off the volume (needs admin), like WizTree.
//! One sequential read of $MFT, records parsed in parallel, tree built from parent references.
use crate::{finish, Node, Progress, Tree, NONE};
use rayon::prelude::*;
use std::fs::File;
use std::os::windows::fs::FileExt;
use std::path::Path;
use std::sync::atomic::Ordering::Relaxed;
use std::sync::mpsc::sync_channel;
use std::time::Instant;

const ROOT: u32 = 5; // NTFS root directory record number

fn u16le(b: &[u8], o: usize) -> u16 {
    u16::from_le_bytes([b[o], b[o + 1]])
}
fn u32le(b: &[u8], o: usize) -> u32 {
    u32::from_le_bytes(b[o..o + 4].try_into().unwrap())
}
fn u64le(b: &[u8], o: usize) -> u64 {
    u64::from_le_bytes(b[o..o + 8].try_into().unwrap())
}

fn read_at(f: &File, buf: &mut [u8], mut off: u64) -> Result<(), String> {
    let mut done = 0;
    while done < buf.len() {
        let n = f.seek_read(&mut buf[done..], off).map_err(|e| e.to_string())?;
        if n == 0 {
            return Err("unexpected end of volume".into());
        }
        done += n;
        off += n as u64;
    }
    Ok(())
}

/// Heap buffer aligned to 4096 (uncached I/O needs sector alignment; 4096 covers 512e and 4Kn disks).
struct AlignedBuf {
    ptr: *mut u8,
    cap: usize,
    len: usize,
}
unsafe impl Send for AlignedBuf {}
impl AlignedBuf {
    const ALIGN: usize = 4096;
    fn new(cap: usize) -> Self {
        let cap = cap.max(1);
        let layout = std::alloc::Layout::from_size_align(cap, Self::ALIGN).unwrap();
        let ptr = unsafe { std::alloc::alloc(layout) };
        if ptr.is_null() {
            std::alloc::handle_alloc_error(layout);
        }
        AlignedBuf { ptr, cap, len: cap }
    }
}
impl Drop for AlignedBuf {
    fn drop(&mut self) {
        unsafe { std::alloc::dealloc(self.ptr, std::alloc::Layout::from_size_align(self.cap, Self::ALIGN).unwrap()) }
    }
}
impl std::ops::Deref for AlignedBuf {
    type Target = [u8];
    fn deref(&self) -> &[u8] {
        unsafe { std::slice::from_raw_parts(self.ptr, self.len) }
    }
}
impl std::ops::DerefMut for AlignedBuf {
    fn deref_mut(&mut self) -> &mut [u8] {
        unsafe { std::slice::from_raw_parts_mut(self.ptr, self.len) }
    }
}

/// Undo NTFS "update sequence" protection: the last 2 bytes of every stride were swapped out.
fn fixup(rec: &mut [u8]) -> bool {
    let (usa_off, usa_cnt) = (u16le(rec, 4) as usize, u16le(rec, 6) as usize);
    if usa_cnt < 2 || usa_off + usa_cnt * 2 > rec.len() {
        return false;
    }
    let stride = rec.len() / (usa_cnt - 1);
    let usn = [rec[usa_off], rec[usa_off + 1]];
    for i in 1..usa_cnt {
        let end = i * stride - 2;
        if rec[end..end + 2] != usn {
            return false; // torn record
        }
        rec[end] = rec[usa_off + i * 2];
        rec[end + 1] = rec[usa_off + i * 2 + 1];
    }
    true
}

/// Iterate attributes: (type, offset, length).
fn attrs(rec: &[u8]) -> impl Iterator<Item = (u32, usize, usize)> + '_ {
    let mut off = u16le(rec, 0x14) as usize;
    std::iter::from_fn(move || {
        if off + 16 > rec.len() {
            return None;
        }
        let ty = u32le(rec, off);
        let len = u32le(rec, off + 4) as usize;
        if ty == 0xFFFF_FFFF || len < 16 || off + len > rec.len() {
            return None;
        }
        let r = (ty, off, len);
        off += len;
        Some(r)
    })
}

/// Resident attribute value range.
fn value(rec: &[u8], off: usize, len: usize) -> Option<(usize, usize)> {
    let vlen = u32le(rec, off + 0x10) as usize;
    let v = off + u16le(rec, off + 0x14) as usize;
    (v + vlen <= off + len).then_some((v, vlen))
}

struct Parsed {
    base: u32, // NONE for a base record, else the base record it extends
    is_dir: bool,
    name: Option<(u32, Box<str>)>,
    data: Option<(u64, u64)>, // (size, allocated)
    mtime: u64,
    attrs: u32,
}

fn parse(rec: &mut [u8]) -> Option<Parsed> {
    if &rec[0..4] != b"FILE" || !fixup(rec) {
        return None;
    }
    let flags = u16le(rec, 0x16);
    if flags & 1 == 0 {
        return None; // record not in use
    }
    let base = u64le(rec, 0x20) & 0xFFFF_FFFF_FFFF;
    let mut p = Parsed {
        base: if base == 0 { NONE } else { base as u32 },
        is_dir: flags & 2 != 0,
        name: None,
        data: None,
        mtime: 0,
        attrs: 0,
    };
    for (ty, off, len) in attrs(rec) {
        let nonres = rec[off + 8] != 0;
        let name_len = rec[off + 9];
        match ty {
            0x10 if !nonres => {
                if let Some((v, vlen)) = value(rec, off, len) {
                    if vlen >= 0x24 {
                        p.mtime = u64le(rec, v + 8);
                        p.attrs = u32le(rec, v + 0x20);
                    }
                }
            }
            0x30 if !nonres && p.name.is_none() => {
                if let Some((v, vlen)) = value(rec, off, len) {
                    if vlen >= 0x42 {
                        let nl = rec[v + 0x40] as usize;
                        let ns = rec[v + 0x41];
                        if ns != 2 && vlen >= 0x42 + nl * 2 {
                            // 2 = DOS 8.3 alias, skip it; the long name is another $FILE_NAME
                            let parent = (u64le(rec, v) & 0xFFFF_FFFF_FFFF) as u32;
                            let units: Vec<u16> = (0..nl).map(|i| u16le(rec, v + 0x42 + 2 * i)).collect();
                            p.name = Some((parent, String::from_utf16_lossy(&units).into()));
                        }
                    }
                }
            }
            0x80 if name_len == 0 => {
                // unnamed $DATA = file contents (named ones are alternate streams)
                if nonres {
                    if len >= 0x40 && u64le(rec, off + 0x10) == 0 {
                        // only the first extent (lowest VCN 0) carries the sizes
                        let aflags = u16le(rec, off + 0x0C);
                        let alloc = if aflags & 0x8001 != 0 && len >= 0x48 {
                            u64le(rec, off + 0x40) // compressed/sparse: real on-disk size
                        } else {
                            u64le(rec, off + 0x28)
                        };
                        p.data = Some((u64le(rec, off + 0x30), alloc));
                    }
                } else {
                    p.data = Some((u32le(rec, off + 0x10) as u64, 0));
                }
            }
            _ => {}
        }
    }
    Some(p)
}

/// $MFT's own data runs from record 0: [(lcn, clusters)], and $MFT size in bytes.
fn mft_runs(r0: &[u8], cluster: u64) -> Result<(Vec<(u64, u64)>, u64), String> {
    for (ty, off, len) in attrs(r0) {
        if ty != 0x80 || r0[off + 8] == 0 || r0[off + 9] != 0 || len < 0x40 || u64le(r0, off + 0x10) != 0 {
            continue;
        }
        let size = u64le(r0, off + 0x30);
        let (mut p, end) = (off + u16le(r0, off + 0x20) as usize, off + len);
        let (mut lcn, mut runs, mut total) = (0i64, Vec::new(), 0u64);
        while p < end && r0[p] != 0 {
            let (ls, os) = ((r0[p] & 0xF) as usize, (r0[p] >> 4) as usize);
            p += 1;
            if ls == 0 || ls > 8 || os == 0 || os > 8 || p + ls + os > end {
                return Err("bad $MFT run list".into());
            }
            let mut n = [0u8; 8];
            n[..ls].copy_from_slice(&r0[p..p + ls]);
            let count = u64::from_le_bytes(n);
            p += ls;
            let mut d = [if r0[p + os - 1] & 0x80 != 0 { 0xFF } else { 0 }; 8]; // sign-extend
            d[..os].copy_from_slice(&r0[p..p + os]);
            lcn += i64::from_le_bytes(d);
            p += os;
            runs.push((lcn as u64, count));
            total += count * cluster;
        }
        if total < size {
            // ponytail: $MFT so fragmented its run list spills into an extension record; fall back to walk
            return Err("$MFT run list incomplete".into());
        }
        return Ok((runs, size));
    }
    Err("$MFT $DATA not found".into())
}

pub fn scan(letter: char, root_path: &Path, prog: &Progress, t0: Instant) -> Result<Tree, String> {
    let vol = File::open(format!(r"\\.\{letter}:")).map_err(|e| format!("open volume: {e}"))?;
    let mut boot = [0u8; 512];
    read_at(&vol, &mut boot, 0)?;
    if &boot[3..11] != b"NTFS    " {
        return Err("not NTFS".into());
    }
    let bps = u16le(&boot, 0x0B) as u64;
    let spc = match boot[0x0D] {
        x if x > 0x80 => 1u64 << (256 - x as u32),
        x => x as u64,
    };
    let cluster = bps * spc;
    let cpr = boot[0x40] as i8;
    let rec_size = if cpr < 0 { 1u64 << (-(cpr as i32)) } else { cpr as u64 * cluster } as usize;
    if cluster == 0 || rec_size < 512 || cluster as usize % rec_size != 0 {
        return Err(format!("unsupported geometry (cluster {cluster}, record {rec_size})"));
    }

    let mut r0 = vec![0u8; rec_size];
    read_at(&vol, &mut r0, u64le(&boot, 0x30) * cluster)?;
    if &r0[0..4] != b"FILE" || !fixup(&mut r0) {
        return Err("bad $MFT record 0".into());
    }
    let (runs, mft_size) = mft_runs(&r0, cluster)?;
    let n = (mft_size / rec_size as u64) as usize;
    prog.total.store(n as u64, Relaxed);
    prog.done.store(0, Relaxed);

    let ext = std::sync::Mutex::new(Vec::<Parsed>::new());
    let mut err = None;

    // split $MFT into chunks: (volume offset, first record, bytes). Chunks are consecutive
    // record ranges, so each one owns a disjoint slice of `nodes`.
    // benchmarking knobs (env); defaults = measured best
    let knob = |k: &str, d: u64| std::env::var(k).ok().and_then(|v| v.parse::<u64>().ok()).unwrap_or(d);
    let chunk: u64 = knob("WIZ_CHUNK_KB", 4096) << 10;
    let readers = knob("WIZ_READERS", 8) as usize;
    let no_parse = knob("WIZ_NOPARSE", 0) != 0;
    let mut chunks = Vec::new();
    let mut consumed = 0u64;
    for &(lcn, count) in &runs {
        let (mut off, mut left) = (lcn * cluster, count * cluster);
        while left > 0 && consumed < mft_size {
            let take = left.min(chunk).min(mft_size - consumed);
            chunks.push((off, (consumed / rec_size as u64) as usize, take));
            off += take;
            left -= take;
            consumed += take;
        }
    }
    let next = std::sync::atomic::AtomicUsize::new(0);
    // Reused read buffers. Fresh 4 MB buffers per chunk meant faulting in + zeroing 2.7 GB of new
    // pages, which serializes on the process memory lock and got *slower* with more threads.
    let pool = std::sync::Mutex::new(Vec::<AlignedBuf>::new());
    let buf_cap = chunk.div_ceil(bps).saturating_mul(bps) as usize;
    crate::prof(&format!("mft: {n} records, {} chunks, {} MB", chunks.len(), mft_size >> 20), t0.elapsed());

    let mut nodes: Vec<Node> = Vec::new();
    // READERS threads read chunks (each its own handle: a synchronous handle serializes reads).
    // Uncached (NO_BUFFERING): straight DMA from the SSD, so cold scans run as fast as warm ones.
    // Each chunk is then parsed straight into its own node slice as a rayon task: all cores, no merge step.
    let (tx, rx) = sync_channel::<Result<(usize, AlignedBuf), String>>(64);
    let ovl = knob("WIZ_OVL", 1) != 0;
    let qd = knob("WIZ_QD", 16) as usize;
    let cached = knob("WIZ_CACHED", 0) != 0;
    std::thread::scope(|s| {
        if ovl {
            // one thread, one overlapped handle, `qd` reads in flight
            let (tx, chunks, pool) = (tx.clone(), &chunks, &pool);
            s.spawn(move || {
                let res = (|| -> Result<(), String> {
                    // declared before `vol` so `vol` drops first (its Drop waits out pending reads)
                    let mut bufs: Vec<Option<AlignedBuf>> = (0..qd.clamp(1, 64)).map(|_| None).collect();
                    let mut vol = crate::sys::AsyncVolume::open(letter, qd, cached)?;
                    let depth = vol.depth();
                    let mut slot_chunk = vec![0usize; depth];
                    let mut busy: Vec<usize> = Vec::with_capacity(depth);
                    let mut next_chunk = 0usize;
                    let start = |s: usize, i: usize, vol: &mut crate::sys::AsyncVolume, bufs: &mut Vec<Option<AlignedBuf>>| -> Result<(), String> {
                        let (off, _, take) = chunks[i];
                        let mut b = pool.lock().unwrap().pop().unwrap_or_else(|| AlignedBuf::new(buf_cap));
                        b.len = take.div_ceil(bps).saturating_mul(bps) as usize; // sector-aligned length
                        let p = b.as_mut_ptr();
                        unsafe { vol.start(s, p, b.len, off)? };
                        bufs[s] = Some(b);
                        Ok(())
                    };
                    for sl in 0..depth {
                        if next_chunk < chunks.len() {
                            start(sl, next_chunk, &mut vol, &mut bufs)?;
                            slot_chunk[sl] = next_chunk;
                            busy.push(sl);
                            next_chunk += 1;
                        }
                    }
                    while !busy.is_empty() {
                        let (sl, got) = vol.wait(&busy)?;
                        busy.retain(|&x| x != sl);
                        let i = slot_chunk[sl];
                        let take = chunks[i].2 as usize;
                        let mut b = bufs[sl].take().ok_or("internal: empty slot")?;
                        if got < take {
                            return Err(format!("short read ({got} of {take} bytes)"));
                        }
                        b.len = take;
                        if tx.send(Ok((i, b))).is_err() {
                            return Ok(());
                        }
                        if next_chunk < chunks.len() {
                            start(sl, next_chunk, &mut vol, &mut bufs)?;
                            slot_chunk[sl] = next_chunk;
                            busy.push(sl);
                            next_chunk += 1;
                        }
                    }
                    Ok(())
                })();
                if let Err(e) = res {
                    let _ = tx.send(Err(e));
                }
            });
        }
        for _ in 0..if ovl { 0 } else { readers } {
            let (tx, chunks, next, pool) = (tx.clone(), &chunks, &next, &pool);
            s.spawn(move || {
                use std::os::windows::fs::OpenOptionsExt;
                const FILE_FLAG_NO_BUFFERING: u32 = 0x2000_0000;
                let f = match std::fs::OpenOptions::new().read(true).custom_flags(FILE_FLAG_NO_BUFFERING).open(format!(r"\\.\{letter}:")) {
                    Ok(f) => f,
                    Err(e) => {
                        let _ = tx.send(Err(format!("open volume: {e}")));
                        return;
                    }
                };
                loop {
                    let i = next.fetch_add(1, Relaxed);
                    let Some(&(off, _, take)) = chunks.get(i) else { return };
                    let mut buf = pool.lock().unwrap().pop().unwrap_or_else(|| AlignedBuf::new(buf_cap));
                    // uncached reads need sector-aligned offset, length and buffer address
                    buf.len = take.div_ceil(bps).saturating_mul(bps) as usize;
                    if let Err(e) = read_at(&f, &mut buf, off) {
                        let _ = tx.send(Err(e));
                        return;
                    }
                    buf.len = take as usize;
                    if tx.send(Ok((i, buf))).is_err() {
                        return;
                    }
                }
            });
        }
        drop(tx);
        // allocate the ~250 MB node table while the first reads are in flight
        nodes = (0..n).into_par_iter().map(|_| Node::empty()).collect();
        crate::prof("mft nodes allocated", t0.elapsed());
        let mut slices: Vec<Option<&mut [Node]>> = Vec::with_capacity(chunks.len());
        let mut rest: &mut [Node] = &mut nodes;
        for &(_, _, take) in &chunks {
            let r = std::mem::take(&mut rest);
            let k = ((take / rec_size as u64) as usize).min(r.len());
            let (a, b) = r.split_at_mut(k);
            slices.push(Some(a));
            rest = b;
        }
        rayon::scope(|rs| {
            for msg in rx {
                let (i, mut buf) = match msg {
                    Ok(m) => m,
                    Err(e) => {
                        err = Some(e);
                        break;
                    }
                };
                let Some(slice) = slices[i].take() else { continue };
                let (ext, pool) = (&ext, &pool);
                rs.spawn(move |_| {
                    let mut local_ext = Vec::new();
                    for (nd, rec) in slice.iter_mut().zip(buf.chunks_exact_mut(rec_size)) {
                        if no_parse {
                            break;
                        }
                        let Some(p) = parse(rec) else { continue };
                        if p.base != NONE {
                            local_ext.push(p);
                            continue;
                        }
                        nd.is_dir = p.is_dir;
                        nd.mtime = p.mtime;
                        nd.attrs = p.attrs;
                        if let Some((s, a)) = p.data {
                            nd.size = s;
                            nd.alloc = a;
                        }
                        if let Some((parent, name)) = p.name {
                            nd.parent = parent;
                            nd.name = name;
                        }
                    }
                    if !local_ext.is_empty() {
                        ext.lock().unwrap().append(&mut local_ext);
                    }
                    prog.done.fetch_add(slice.len() as u64, Relaxed);
                    pool.lock().unwrap().push(buf);
                });
            }
        });
    });
    if let Some(e) = err {
        return Err(e);
    }
    crate::prof("mft read+parse", t0.elapsed());
    let ext = ext.into_inner().unwrap();
    // extension records: sizes / names that didn't fit in the base record
    for p in ext {
        let Some(b) = nodes.get_mut(p.base as usize) else { continue };
        if let Some((s, a)) = p.data {
            b.size = s;
            b.alloc = a;
        }
        if let Some((parent, name)) = p.name {
            if b.name.is_empty() {
                b.parent = parent;
                b.name = name;
            }
        }
    }
    let root = nodes.get_mut(ROOT as usize).ok_or("no root record")?;
    if !root.is_dir {
        return Err("root record is not a directory".into());
    }
    root.parent = ROOT;
    root.name = root_path.to_string_lossy().into();
    crate::prof("mft ext records", t0.elapsed());
    Ok(finish(nodes, ROOT, root_path.to_path_buf(), 0, "MFT".into(), t0))
}
