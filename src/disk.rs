//! Ungepuffertes Lesen mit vielen Anfragen gleichzeitig und die Steuerbefehle (FSCTL) des Volumes.
use std::collections::VecDeque;
use std::ffi::c_void;
use std::ptr::{null, null_mut};

type Handle = isize;

#[repr(C)]
#[derive(Default)]
pub(crate) struct Overlapped {
    internal: usize,
    internal_high: usize,
    offset: u32,
    offset_high: u32,
    event: Handle,
}

#[link(name = "kernel32")]
extern "system" {
    fn CreateFileW(name: *const u16, access: u32, share: u32, sa: *const c_void, disp: u32, flags: u32, tmpl: Handle) -> Handle;
    fn CloseHandle(h: Handle) -> i32;
    fn ReadFile(h: Handle, buf: *mut c_void, n: u32, read: *mut u32, ov: *mut Overlapped) -> i32;
    fn GetOverlappedResult(h: Handle, ov: *mut Overlapped, n: *mut u32, wait: i32) -> i32;
    fn CreateEventW(sa: *const c_void, manual: i32, initial: i32, name: *const u16) -> Handle;
    fn CancelIoEx(h: Handle, ov: *mut Overlapped) -> i32;
    fn GetLastError() -> u32;
    fn DeviceIoControl(h: Handle, code: u32, inp: *const c_void, inl: u32, out: *mut c_void, outl: u32, ret: *mut u32, ov: *mut Overlapped) -> i32;
}
const PENDING: u32 = 997;

/// Auf 4096 ausgerichteter Puffer: das verlangt ungepuffertes Lesen.
pub struct Buf {
    ptr: *mut u8,
    len: usize,
}
unsafe impl Send for Buf {}
impl Buf {
    fn layout(len: usize) -> std::alloc::Layout {
        std::alloc::Layout::from_size_align(len.max(4096), 4096).unwrap()
    }
    pub fn new(len: usize) -> Self {
        let l = Self::layout(len);
        let ptr = unsafe { std::alloc::alloc_zeroed(l) };
        if ptr.is_null() {
            std::alloc::handle_alloc_error(l);
        }
        Buf { ptr, len }
    }
}
impl Drop for Buf {
    fn drop(&mut self) {
        unsafe { std::alloc::dealloc(self.ptr, Self::layout(self.len)) }
    }
}
impl std::ops::Deref for Buf {
    type Target = [u8];
    fn deref(&self) -> &[u8] {
        unsafe { std::slice::from_raw_parts(self.ptr, self.len) }
    }
}
impl std::ops::DerefMut for Buf {
    fn deref_mut(&mut self) -> &mut [u8] {
        unsafe { std::slice::from_raw_parts_mut(self.ptr, self.len) }
    }
}

/// Offenes Laufwerk, Volume oder Datei. Darf von vielen Threads gleichzeitig benutzt werden.
pub struct Device {
    h: Handle,
    /// wird auf jede Leseposition addiert (Anfang der Partition auf dem Laufwerk)
    pub base: u64,
}

impl Device {
    fn open(path: &str, access: u32, flags: u32) -> Result<Self, String> {
        let w: Vec<u16> = path.encode_utf16().chain(Some(0)).collect();
        // teilen: lesen|schreiben|löschen; nur Vorhandenes öffnen; FILE_FLAG_OVERLAPPED
        let h = unsafe { CreateFileW(w.as_ptr(), access, 7, null(), 3, 0x4000_0000 | flags, 0) };
        if h == -1 {
            return Err(format!("{path} nicht lesbar (Fehler {})", unsafe { GetLastError() }));
        }
        Ok(Device { h, base: 0 })
    }
    /// Zum Lesen am Windows-Zwischenspeicher vorbei.
    pub fn direct(path: &str, base: u64) -> Result<Self, String> {
        let mut d = Self::open(path, 0x8000_0000, 0x2000_0000)?;
        d.base = base;
        Ok(d)
    }
    /// Nur für Steuerbefehle, ohne Leserecht auf die Daten.
    pub fn query(path: &str) -> Result<Self, String> {
        Self::open(path, 0, 0)
    }
    /// Für Steuerbefehle, die Leserecht verlangen (Änderungsjournal, MFT-Einträge).
    pub fn control(path: &str) -> Result<Self, String> {
        Self::open(path, 0x8000_0000, 0)
    }

    /// Nur die Lage einer Datei, kein Zugriff auf den Inhalt (FILE_READ_ATTRIBUTES | SYNCHRONIZE).
    pub fn attributes(path: &str) -> Result<Self, String> {
        Self::open(path, 0x0010_0080, 0x0200_0000)
    }
    pub(crate) fn raw(&self) -> isize {
        self.h
    }

    /// Ein einzelner Lesevorgang; Länge wird auf 4096 aufgerundet.
    pub fn read(&self, off: u64, len: usize) -> Result<Buf, String> {
        let cap = len.next_multiple_of(4096);
        let mut lane = Lane::new(self, 1, cap)?;
        lane.start(off, cap, 0)?;
        let (_, got, buf) = lane.finish()?.ok_or("nichts gelesen")?;
        if got < len {
            return Err(format!("zu wenig gelesen ({got} von {len})"));
        }
        let mut out = Buf::new(len);
        out.copy_from_slice(&buf[..len]);
        Ok(out)
    }

    /// Steuerbefehl. Ok(Anzahl Bytes) oder der Windows-Fehlercode.
    pub fn ioctl(&self, ev: &Event, code: u32, inp: &[u8], out: &mut [u8]) -> Result<usize, u32> {
        let mut ov = Overlapped { event: ev.0, ..Default::default() };
        let mut n = 0u32;
        unsafe {
            if DeviceIoControl(self.h, code, inp.as_ptr().cast(), inp.len() as u32, out.as_mut_ptr().cast(), out.len() as u32, &mut n, &mut ov) == 0 {
                let e = GetLastError();
                if e != PENDING {
                    return Err(e);
                }
            }
            if GetOverlappedResult(self.h, &mut ov, &mut n, 1) == 0 {
                return Err(GetLastError());
            }
        }
        Ok(n as usize)
    }
}
impl Drop for Device {
    fn drop(&mut self) {
        unsafe { CloseHandle(self.h) };
    }
}

pub struct Event(Handle);
unsafe impl Send for Event {}
impl Event {
    pub fn new() -> Result<Self, String> {
        match unsafe { CreateEventW(null(), 1, 0, null()) } {
            0 => Err("CreateEvent fehlgeschlagen".into()),
            h => Ok(Event(h)),
        }
    }
}
impl Drop for Event {
    fn drop(&mut self) {
        unsafe { CloseHandle(self.0) };
    }
}

struct Slot {
    ov: Box<Overlapped>, // fester Platz: Windows schreibt hinein, solange gelesen wird
    ev: Event,
    buf: Buf,
    tag: usize,
}

/// Leseschlange eines Threads: mehrere Anfragen laufen, die älteste wird zuerst abgeholt.
pub struct Lane<'a> {
    dev: &'a Device,
    slots: Vec<Slot>,
    free: Vec<usize>,
    busy: VecDeque<usize>,
}

impl<'a> Lane<'a> {
    pub fn new(dev: &'a Device, depth: usize, cap: usize) -> Result<Self, String> {
        let slots = (0..depth)
            .map(|_| Ok(Slot { ov: Box::default(), ev: Event::new()?, buf: Buf::new(cap), tag: 0 }))
            .collect::<Result<Vec<_>, String>>()?;
        Ok(Lane { dev, free: (0..depth).collect(), busy: VecDeque::new(), slots })
    }

    pub fn has_room(&self) -> bool {
        !self.free.is_empty()
    }

    pub fn start(&mut self, off: u64, len: usize, tag: usize) -> Result<(), String> {
        let i = *self.free.last().ok_or("Leseschlange voll")?;
        let s = &mut self.slots[i];
        assert!(len <= s.buf.len);
        let off = off + self.dev.base;
        *s.ov = Overlapped { offset: off as u32, offset_high: (off >> 32) as u32, event: s.ev.0, ..Default::default() };
        s.tag = tag;
        if unsafe { ReadFile(self.dev.h, s.buf.ptr.cast(), len as u32, null_mut(), &mut *s.ov) } == 0 {
            let e = unsafe { GetLastError() };
            if e != PENDING {
                return Err(format!("Lesefehler {e} bei {off}"));
            }
        }
        self.free.pop();
        self.busy.push_back(i);
        Ok(())
    }

    /// Älteste Anfrage abholen: (Kennung, Bytes, Puffer). None = nichts unterwegs.
    pub fn finish(&mut self) -> Result<Option<(usize, usize, &mut [u8])>, String> {
        let Some(i) = self.busy.pop_front() else { return Ok(None) };
        self.free.push(i);
        let s = &mut self.slots[i];
        let mut n = 0u32;
        if unsafe { GetOverlappedResult(self.dev.h, &mut *s.ov, &mut n, 1) } == 0 {
            return Err(format!("Lesefehler {}", unsafe { GetLastError() }));
        }
        Ok(Some((s.tag, n as usize, &mut s.buf[..])))
    }
}

impl Drop for Lane<'_> {
    fn drop(&mut self) {
        // Puffer erst freigeben, wenn Windows sicher nicht mehr hineinschreibt
        for &i in &self.busy {
            let mut n = 0u32;
            unsafe {
                CancelIoEx(self.dev.h, &mut *self.slots[i].ov);
                GetOverlappedResult(self.dev.h, &mut *self.slots[i].ov, &mut n, 1);
            }
        }
    }
}
