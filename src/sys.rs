//! Thin Win32/NT FFI. Only what wiz needs, declared by hand to avoid a big bindings crate.
#![allow(non_snake_case)]

use std::cell::RefCell;
use std::ffi::c_void;
use std::ptr::null;

type Handle = isize;
const INVALID: Handle = -1;
const STATUS_NO_MORE_FILES: i32 = 0x8000_0006u32 as i32;
const STATUS_NO_SUCH_FILE: i32 = 0xC000_000Fu32 as i32;

#[link(name = "kernel32")]
extern "system" {
    fn CreateFileW(name: *const u16, access: u32, share: u32, sa: *const c_void, disp: u32, flags: u32, tmpl: Handle) -> Handle;
    fn CloseHandle(h: Handle) -> i32;
    fn GetDiskFreeSpaceExW(root: *const u16, avail: *mut u64, total: *mut u64, free: *mut u64) -> i32;
    fn GetLogicalDrives() -> u32;
    fn FileTimeToLocalFileTime(ft: *const u64, out: *mut u64) -> i32;
    fn FileTimeToSystemTime(ft: *const u64, st: *mut u16) -> i32;
}

#[repr(C)]
pub struct Overlapped {
    internal: usize,
    internal_high: usize,
    offset: u32,
    offset_high: u32,
    event: Handle,
}

#[link(name = "kernel32")]
extern "system" {
    fn ReadFile(h: Handle, buf: *mut c_void, n: u32, read: *mut u32, ov: *mut Overlapped) -> i32;
    fn GetOverlappedResult(h: Handle, ov: *mut Overlapped, n: *mut u32, wait: i32) -> i32;
    fn CreateEventW(sa: *const c_void, manual: i32, initial: i32, name: *const u16) -> Handle;
    fn WaitForMultipleObjects(n: u32, handles: *const Handle, all: i32, ms: u32) -> u32;
    fn GetLastError() -> u32;
    fn CancelIoEx(h: Handle, ov: *mut Overlapped) -> i32;
}

/// Uncached, overlapped read handle on a whole volume (\\.\C:): many reads in flight from one thread.
pub struct AsyncVolume {
    h: Handle,
    slots: Vec<Box<Overlapped>>, // boxed: the kernel writes to it while a read is pending
    events: Vec<Handle>,
}

impl AsyncVolume {
    /// `cached`: go through the Windows file cache (repeat scans read RAM) instead of straight from disk.
    pub fn open(letter: char, depth: usize, cached: bool) -> Result<Self, String> {
        let w = wide(&format!(r"\\.\{letter}:"));
        // GENERIC_READ, share read|write, OPEN_EXISTING, FILE_FLAG_OVERLAPPED [| FILE_FLAG_NO_BUFFERING]
        let flags = 0x4000_0000 | if cached { 0x0800_0000 /* SEQUENTIAL_SCAN */ } else { 0x2000_0000 };
        let h = unsafe { CreateFileW(w.as_ptr(), 0x8000_0000, 3, null(), 3, flags, 0) };
        if h == INVALID {
            return Err(format!("open volume (error {})", unsafe { GetLastError() }));
        }
        let mut v = AsyncVolume { h, slots: Vec::new(), events: Vec::new() };
        for _ in 0..depth.clamp(1, 64) {
            let e = unsafe { CreateEventW(null(), 1, 0, null()) };
            if e == 0 {
                return Err("CreateEvent failed".into());
            }
            v.events.push(e);
            v.slots.push(Box::new(Overlapped { internal: 0, internal_high: 0, offset: 0, offset_high: 0, event: e }));
        }
        Ok(v)
    }

    pub fn depth(&self) -> usize {
        self.slots.len()
    }

    /// Start reading `len` bytes at `off` into `buf` on slot `s`.
    /// Safety: `buf` must stay alive and untouched until `wait` returns this slot.
    pub unsafe fn start(&mut self, s: usize, buf: *mut u8, len: usize, off: u64) -> Result<(), String> {
        let ov = &mut *self.slots[s];
        ov.internal = 0;
        ov.internal_high = 0;
        ov.offset = off as u32;
        ov.offset_high = (off >> 32) as u32;
        if ReadFile(self.h, buf.cast(), len as u32, std::ptr::null_mut(), ov) == 0 {
            let e = GetLastError();
            if e != 997 {
                return Err(format!("ReadFile failed (error {e})")); // 997 = ERROR_IO_PENDING
            }
        }
        Ok(())
    }

    /// Wait for any of the given busy slots; returns (slot, bytes read).
    pub fn wait(&mut self, busy: &[usize]) -> Result<(usize, usize), String> {
        let hs: Vec<Handle> = busy.iter().map(|&s| self.events[s]).collect();
        let r = unsafe { WaitForMultipleObjects(hs.len() as u32, hs.as_ptr(), 0, 0xFFFF_FFFF) };
        let k = r as usize;
        if k >= hs.len() {
            return Err(format!("wait failed ({r:#x})"));
        }
        let s = busy[k];
        let mut n = 0u32;
        if unsafe { GetOverlappedResult(self.h, &mut *self.slots[s], &mut n, 1) } == 0 {
            return Err(format!("read failed (error {})", unsafe { GetLastError() }));
        }
        Ok((s, n as usize))
    }
}

impl Drop for AsyncVolume {
    fn drop(&mut self) {
        unsafe {
            // reads may still be writing into caller buffers: cancel, then wait for each to finish
            CancelIoEx(self.h, std::ptr::null_mut());
            let mut n = 0u32;
            for ov in &mut self.slots {
                GetOverlappedResult(self.h, &mut **ov, &mut n, 1);
            }
            CloseHandle(self.h);
            for &e in &self.events {
                CloseHandle(e);
            }
        }
    }
}

#[link(name = "ntdll")]
extern "system" {
    fn NtQueryDirectoryFile(
        h: Handle, event: Handle, apc: *const c_void, apc_ctx: *const c_void, iosb: *mut usize,
        buf: *mut c_void, len: u32, class: u32, single: u8, name: *const c_void, restart: u8,
    ) -> i32;
}

#[repr(C)]
struct ShFileOp {
    hwnd: Handle,
    func: u32,
    from: *const u16,
    to: *const u16,
    flags: u16,
    aborted: i32,
    mappings: *mut c_void,
    title: *const u16,
}

#[link(name = "shell32")]
extern "system" {
    fn IsUserAnAdmin() -> i32;
    fn ShellExecuteW(hwnd: Handle, op: *const u16, file: *const u16, params: *const u16, dir: *const u16, show: i32) -> isize;
    fn SHFileOperationW(op: *mut ShFileOp) -> i32;
}

/// Move a file/folder to the Recycle Bin. Windows warns first if it would be deleted permanently.
pub fn recycle(path: &str) -> Result<(), String> {
    let mut from = wide(path);
    from.push(0); // list is double-NUL terminated
    // FO_DELETE; FOF_ALLOWUNDO | FOF_NOCONFIRMATION (we confirm in-app) | FOF_WANTNUKEWARNING
    let mut op = ShFileOp { hwnd: 0, func: 3, from: from.as_ptr(), to: null(), flags: 0x40 | 0x10 | 0x4000, aborted: 0, mappings: std::ptr::null_mut(), title: null() };
    match unsafe { SHFileOperationW(&mut op) } {
        0 if op.aborted == 0 => Ok(()),
        0 => Err("cancelled".into()),
        code => Err(format!("delete failed (code {code:#x})")),
    }
}

/// Open a file with its default app.
pub fn open(path: &str) {
    let (op, p) = (wide("open"), wide(path));
    unsafe { ShellExecuteW(0, op.as_ptr(), p.as_ptr(), null(), null(), 1) };
}

pub fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}

pub fn is_admin() -> bool {
    unsafe { IsUserAnAdmin() != 0 }
}

/// Relaunch this exe elevated (UAC prompt). True if it started.
pub fn relaunch_admin(args: &str) -> bool {
    let Ok(exe) = std::env::current_exe() else { return false };
    let (op, exe, args) = (wide("runas"), wide(&exe.to_string_lossy()), wide(args));
    unsafe { ShellExecuteW(0, op.as_ptr(), exe.as_ptr(), args.as_ptr(), null(), 1) > 32 }
}

/// (total, free) bytes of the volume holding `root` (e.g. "C:\").
pub fn disk_space(root: &str) -> Option<(u64, u64)> {
    let w = wide(root);
    let (mut avail, mut total, mut free) = (0u64, 0u64, 0u64);
    (unsafe { GetDiskFreeSpaceExW(w.as_ptr(), &mut avail, &mut total, &mut free) } != 0).then_some((total, free))
}

pub fn drives() -> Vec<String> {
    let m = unsafe { GetLogicalDrives() };
    (0..26u8).filter(|i| m & (1 << i) != 0).map(|i| format!("{}:\\", (b'A' + i) as char)).collect()
}

/// FILETIME -> local "YYYY-MM-DD HH:MM".
pub fn fmt_time(ft: u64) -> String {
    if ft == 0 {
        return String::new();
    }
    let (mut local, mut st) = (0u64, [0u16; 8]);
    unsafe {
        if FileTimeToLocalFileTime(&ft, &mut local) == 0 || FileTimeToSystemTime(&local, st.as_mut_ptr()) == 0 {
            return String::new();
        }
    }
    format!("{:04}-{:02}-{:02} {:02}:{:02}", st[0], st[1], st[3], st[4], st[5])
}

thread_local! {
    // u64 storage keeps entries 8-byte aligned as NT requires
    static BUF: RefCell<Vec<u64>> = RefCell::new(vec![0u64; 256 * 1024 / 8]);
}

fn rd32(b: &[u8], o: usize) -> u32 {
    u32::from_le_bytes(b[o..o + 4].try_into().unwrap())
}
fn rd64(b: &[u8], o: usize) -> u64 {
    u64::from_le_bytes(b[o..o + 8].try_into().unwrap())
}

/// List one directory with NtQueryDirectoryFile (FileDirectoryInformation, 256 KB batches).
/// Calls f(name, attributes, size, allocated, last_write). Returns false if it couldn't be read.
pub fn list_dir(path: &str, mut f: impl FnMut(&str, u32, u64, u64, u64)) -> bool {
    let full = if path.starts_with(r"\\") { path.to_string() } else { format!(r"\\?\{path}") };
    let w = wide(&full);
    // FILE_LIST_DIRECTORY, share all, OPEN_EXISTING, FILE_FLAG_BACKUP_SEMANTICS (needed for dirs)
    let h = unsafe { CreateFileW(w.as_ptr(), 1, 7, null(), 3, 0x0200_0000, 0) };
    if h == INVALID {
        return false;
    }
    let ok = BUF.with(|b| {
        let mut b = b.borrow_mut();
        let len = b.len() * 8;
        let mut restart = 1u8;
        let mut name16: Vec<u16> = Vec::new();
        loop {
            let mut iosb = [0usize; 2];
            let st = unsafe {
                NtQueryDirectoryFile(h, 0, null(), null(), iosb.as_mut_ptr(), b.as_mut_ptr().cast(), len as u32, 1, 0, null(), restart)
            };
            restart = 0;
            if st == STATUS_NO_MORE_FILES || st == STATUS_NO_SUCH_FILE {
                return true;
            }
            if st < 0 {
                return false;
            }
            let bytes = unsafe { std::slice::from_raw_parts(b.as_ptr().cast::<u8>(), len) };
            let mut off = 0usize;
            loop {
                let e = &bytes[off..];
                let next = rd32(e, 0) as usize;
                let nlen = rd32(e, 60) as usize / 2;
                name16.clear();
                name16.extend((0..nlen).map(|i| u16::from_le_bytes([e[64 + 2 * i], e[65 + 2 * i]])));
                if name16 != [46] && name16 != [46, 46] {
                    let name = String::from_utf16_lossy(&name16);
                    f(&name, rd32(e, 56), rd64(e, 40), rd64(e, 48), rd64(e, 24));
                }
                if next == 0 {
                    break;
                }
                off += next;
            }
        }
    });
    unsafe { CloseHandle(h) };
    ok
}
