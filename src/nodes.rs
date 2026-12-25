//! Die Liste aller Einträge. Sie bekommt gleich zu Anfang viel Adressraum und belegt Speicher erst
//! nach Bedarf: So muss sie beim Wachsen nie umziehen und liegt nie doppelt im Speicher.
use crate::names::space;
use crate::tree::Node;
use std::ops::{Deref, DerefMut};
use std::sync::atomic::{AtomicUsize, Ordering::*};
use std::sync::Mutex;

const NODE: usize = size_of::<Node>();
/// Platz für gut 200 Millionen Einträge
const ROOM: usize = 8 << 30;
const STEP: usize = 4 << 20;

pub struct Nodes {
    base: *mut Node,
    len: usize,
    /// so viele Bytes sind belegt; was hinter `len` liegt, ist noch 0
    ready: usize,
    /// so viele Bytes sind reserviert
    room: usize,
}
// gehört wie ein Vec nur seinem Besitzer
unsafe impl Send for Nodes {}
unsafe impl Sync for Nodes {}

impl Nodes {
    /// `n` leere Einträge. Kostet erst beim Beschreiben etwas.
    pub fn empty(n: usize) -> Self {
        let room = ROOM.max(n * NODE * 2);
        let base = space::reserve(room).cast::<Node>();
        assert!(!base.is_null(), "kein Adressraum für Einträge");
        let mut list = Nodes { base, len: 0, ready: 0, room };
        list.grow(n);
        list
    }

    /// Auf `n` Einträge verlängern, die neuen sind leer.
    pub fn grow(&mut self, n: usize) {
        self.ready = commit(self.base, self.ready, self.room, n);
        self.len = self.len.max(n);
    }

    pub fn push(&mut self, n: Node) {
        self.grow(self.len + 1);
        let last = self.len - 1;
        self[last] = n;
    }
}

/// Platz für `n` Einträge schaffen, `ready` Bytes sind es schon. Liefert, wie viele es jetzt sind.
fn commit(base: *mut Node, ready: usize, room: usize, n: usize) -> usize {
    let end = n * NODE;
    if end <= ready {
        return ready;
    }
    assert!(end <= room, "zu viele Einträge");
    let want = end.next_multiple_of(STEP).min(room);
    // liegt ganz im eigenen reservierten Bereich
    assert!(unsafe { space::commit(base.cast::<u8>().add(ready), want - ready) }, "Speicher voll");
    want
}

impl Deref for Nodes {
    type Target = [Node];
    fn deref(&self) -> &[Node] {
        // belegt und mindestens genullt, und Node besteht nur aus Zahlen
        unsafe { std::slice::from_raw_parts(self.base, self.len) }
    }
}

impl DerefMut for Nodes {
    fn deref_mut(&mut self) -> &mut [Node] {
        unsafe { std::slice::from_raw_parts_mut(self.base, self.len) }
    }
}

impl From<Vec<Node>> for Nodes {
    fn from(v: Vec<Node>) -> Self {
        let mut list = Nodes::empty(v.len());
        list.copy_from_slice(&v);
        list
    }
}

impl Drop for Nodes {
    fn drop(&mut self) {
        unsafe { space::release(self.base.cast(), self.room) };
    }
}

/// Dieselbe Liste, solange sie entsteht: Viele Threads hängen gleichzeitig hinten an.
pub(crate) struct Store {
    list: Nodes,
    next: AtomicUsize,
    ready: AtomicUsize,
    grow: Mutex<()>,
}

impl Store {
    pub fn new() -> Self {
        Store { list: Nodes::empty(0), next: AtomicUsize::new(0), ready: AtomicUsize::new(0), grow: Mutex::new(()) }
    }

    /// Hinten anhängen; liefert die Nummer des ersten.
    pub fn add(&self, items: &[Node]) -> u32 {
        let at = self.next.fetch_add(items.len(), Relaxed);
        let end = at + items.len();
        if end * NODE > self.ready.load(Acquire) {
            let _one = self.grow.lock().unwrap();
            self.ready.store(commit(self.list.base, self.ready.load(Relaxed), self.list.room, end), Release);
        }
        // dieses Stück gehört nur diesem Aufruf
        unsafe { std::ptr::copy_nonoverlapping(items.as_ptr(), self.list.base.add(at), items.len()) };
        at as u32
    }

    pub fn done(self) -> Nodes {
        let Store { mut list, next, ready, .. } = self;
        (list.len, list.ready) = (next.into_inner(), ready.into_inner());
        list
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn node(size: u64) -> Node {
        Node { size, ..Default::default() }
    }

    #[test]
    fn waechst_ohne_umzug() {
        let mut list = Nodes::empty(3);
        assert_eq!((list.len(), list[2]), (3, Node::default()));
        let base = list.as_ptr();
        list.grow(STEP / NODE + 5);
        let n = list.len();
        assert!(list.iter().all(|n| *n == Node::default()));
        for i in 0..300_000 {
            list.push(node(i));
        }
        assert_eq!((list.as_ptr(), list.len(), list[n].size, list[n + 299_999].size), (base, n + 300_000, 0, 299_999));
        list.grow(5); // kürzer wird sie nie
        assert_eq!(list.len(), n + 300_000);
        let list = Nodes::from(vec![node(7), node(8)]);
        assert_eq!(&*list, &[node(7), node(8)]);
    }

    #[test]
    fn viele_haengen_gleichzeitig_an() {
        let store = Store::new();
        std::thread::scope(|s| {
            for t in 0..8u64 {
                let store = &store;
                s.spawn(move || {
                    for i in 0..5000u64 {
                        let id = t * 1_000_000 + i;
                        let at = store.add(&[node(id), node(id), node(id)]);
                        assert_eq!(at % 3, 0);
                    }
                });
            }
        });
        let mut list = store.done();
        assert_eq!(list.len(), 8 * 5000 * 3);
        assert!(list.chunks(3).all(|c| c[0] == c[1] && c[1] == c[2]));
        let mut all: Vec<u64> = list.iter().step_by(3).map(|n| n.size).collect();
        all.sort();
        all.dedup();
        assert_eq!(all.len(), 40_000);
        list.push(node(1));
        assert_eq!(list.last(), Some(&node(1)));
    }
}
