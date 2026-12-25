//! Die Karte: jede Datei ein Grundstück, Fläche = Platzbedarf, Ordner liegen ineinander.
use crate::theme::{age_of, bytes, now, Theme, AGES, KINDS};
use eframe::egui::{self, pos2, vec2, Color32, Pos2, Rect};
use wiz::clean::{origin, title};
use wiz::search::Wanted;
use wiz::Tree;

/// Höhe der Namenszeile eines Ordners in Punkten.
const HEAD: f32 = 17.0;

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Focus {
    All,
    Kind(u8),
    Ext(u32),
    Age(u8),
}

pub struct Label {
    /// in Pixeln der Karte
    pub area: Rect,
    pub name: String,
    pub size: String,
    pub dir: bool,
    pub ink: Color32,
}

/// Alles, wovon das Bild abhängt. Ändert sich etwas, wird neu gezeichnet.
#[derive(Clone, PartialEq)]
pub struct Key {
    pub root: u32,
    pub px: [usize; 2],
    pub focus: Focus,
    /// Farben nach Alter statt nach Art
    pub aged: bool,
    /// was im Suchfeld steht
    pub query: String,
    pub dark: bool,
    pub version: u64,
}

pub struct Map {
    pub key: Key,
    pub tex: egui::TextureHandle,
    /// Eltern stehen vor ihren Kindern
    pub hits: Vec<(Rect, u32)>,
    pub labels: Vec<Label>,
}

impl Map {
    /// Oberstes Element unter einem Punkt (in Kartenpixeln).
    pub fn at(&self, p: Pos2) -> Option<u32> {
        self.hits.iter().rev().find(|h| h.0.contains(p)).map(|h| h.1)
    }
    pub fn area(&self, id: u32) -> Option<Rect> {
        self.hits.iter().find(|h| h.1 == id).map(|h| h.0)
    }
    pub fn areas(&self, which: impl Fn(u32) -> bool) -> Vec<Rect> {
        self.hits.iter().filter(|h| which(h.1)).map(|h| h.0).collect()
    }
}

struct Canvas {
    w: usize,
    h: usize,
    px: Vec<Color32>,
}

impl Canvas {
    fn fill(&mut self, r: Rect, c: Color32) {
        let clamp = |v: f32, m: usize| (v.round().max(0.0) as usize).min(m);
        let (x0, x1) = (clamp(r.min.x, self.w), clamp(r.max.x, self.w));
        let (y0, y1) = (clamp(r.min.y, self.h), clamp(r.max.y, self.h));
        // auch schmale Streifen bekommen mindestens ein Pixel
        let (x1, y1) = (x1.max((x0 + 1).min(self.w)), y1.max((y0 + 1).min(self.h)));
        for y in y0..y1 {
            self.px[y * self.w + x0..y * self.w + x1].fill(c);
        }
    }

    /// Kachel mit Licht von oben links: helle und dunkle Kante, dazwischen ein leichter Verlauf.
    fn tile(&mut self, r: Rect, c: Color32) {
        self.fill(r, c);
        let clamp = |v: f32, m: usize| (v.round().max(0.0) as usize).min(m);
        let (x0, x1, y0, y1) = (clamp(r.min.x, self.w), clamp(r.max.x, self.w), clamp(r.min.y, self.h), clamp(r.max.y, self.h));
        let (w, h) = (x1.saturating_sub(x0), y1.saturating_sub(y0));
        if w < 4 || h < 4 {
            return;
        }
        let (hi, lo) = (mix(c, Color32::WHITE, 0.34), mix(c, Color32::BLACK, 0.40));
        if w > 12 && h > 12 {
            let ramp: [Color32; 64] = std::array::from_fn(|i| {
                let t = i as f32 / 63.0;
                if t < 0.5 { mix(c, Color32::WHITE, (0.5 - t) * 0.22) } else { mix(c, Color32::BLACK, (t - 0.5) * 0.30) }
            });
            let (fx, fy) = (32 * 1024 / w, 32 * 1024 / h);
            for y in 0..h {
                let row = &mut self.px[(y0 + y) * self.w + x0..][..w];
                for (x, p) in row.iter_mut().enumerate() {
                    *p = ramp[((x * fx + y * fy) >> 10).min(63)];
                }
            }
        }
        for y in y0..y1 {
            self.px[y * self.w + x0] = hi;
            self.px[y * self.w + x1 - 1] = lo;
        }
        self.px[y0 * self.w + x0..y0 * self.w + x1 - 1].fill(hi);
        self.px[(y1 - 1) * self.w + x0..(y1 - 1) * self.w + x1].fill(lo);
    }
}

pub fn mix(a: Color32, b: Color32, t: f32) -> Color32 {
    let f = |x: u8, y: u8| (x as f32 + (y as f32 - x as f32) * t).round() as u8;
    Color32::from_rgb(f(a.r(), b.r()), f(a.g(), b.g()), f(a.b(), b.b()))
}

/// Dunkle oder helle Schrift, je nachdem was auf der Fläche besser lesbar ist.
fn ink_on(c: Color32) -> Color32 {
    let lin = |v: u8| (v as f32 / 255.0).powf(2.2);
    let l = 0.2126 * lin(c.r()) + 0.7152 * lin(c.g()) + 0.0722 * lin(c.b());
    if (l + 0.05) / 0.055 > 1.05 / (l + 0.05) { Color32::from_rgb(12, 16, 13) } else { Color32::WHITE }
}

struct Draw<'a> {
    t: &'a Tree,
    kinds: &'a [u8],
    th: Theme,
    focus: Focus,
    aged: bool,
    now: u32,
    want: Option<Wanted>,
    scale: f32,
    cv: Canvas,
    hits: Vec<(Rect, u32)>,
    labels: Vec<Label>,
}

impl Draw<'_> {
    fn kind(&self, id: u32) -> u8 {
        self.kinds.get(self.t.nodes[id as usize].ext() as usize).copied().unwrap_or(crate::theme::OTHER)
    }

    /// Ein Ordner, den die Suche findet: dann gehört alles darin zu den Treffern.
    fn found(&self, dir: u32) -> bool {
        self.want.as_ref().is_some_and(|w| w.dirs && w.fits(self.t, dir, &self.t.nodes[dir as usize]))
    }

    fn shown(&self, id: u32, inside: bool) -> bool {
        let n = &self.t.nodes[id as usize];
        let kind = match self.focus {
            Focus::All => true,
            Focus::Kind(x) => x == self.kind(id),
            Focus::Ext(e) => e == n.ext(),
            Focus::Age(a) => a == age_of(n.mtime, self.now),
        };
        kind && self.want.as_ref().is_none_or(|w| inside && !w.unwanted(self.t, id) || w.fits(self.t, id, n))
    }

    fn file_color(&self, id: u32, shown: bool) -> Color32 {
        let n = &self.t.nodes[id as usize];
        let c = if self.aged { AGES[age_of(n.mtime, self.now) as usize].1 } else { KINDS[self.kind(id) as usize].1 };
        if !shown {
            // blasser als der Grund, damit die Kacheln trotzdem zu erkennen sind
            return if self.th.dark { mix(self.th.back, c, 0.10) } else { mix(mix(self.th.back, Color32::WHITE, 0.5), c, 0.10) };
        }
        // Nachbarordner leicht unterschiedlich hell, damit Grenzen auch ohne Linie sichtbar sind
        let h = (n.parent.wrapping_mul(0x9E37_79B1) >> 24) as f32 / 255.0;
        mix(c, if self.th.dark { Color32::BLACK } else { Color32::WHITE }, h * 0.20)
    }

    /// Farbe eines Bereichs, der zu klein für Einzelheiten ist: die seiner größten Datei.
    fn dominant(&self, mut id: u32, mut inside: bool) -> (Color32, bool) {
        for _ in 0..256 {
            if !self.t.is_dir(id) {
                let shown = self.shown(id, inside);
                return (self.file_color(id, shown), shown);
            }
            inside |= self.found(id);
            match self.t.heaviest(id) {
                Some(k) => id = k,
                None => break,
            }
        }
        (mix(self.th.back, KINDS[8].1, 0.5), false)
    }

    fn node(&mut self, id: u32, r: Rect, depth: u32, inside: bool) {
        self.hits.push((r, id));
        let (w, h, s) = (r.width(), r.height(), self.scale);
        // ein Pixel Abstand zum Nachbarn, aber nur wenn danach noch etwas übrig bleibt
        let gap = if w > 4.0 && h > 4.0 { 1.0 } else { 0.0 };
        let tile = Rect::from_min_max(r.min, r.max - vec2(gap, gap));
        if !self.t.is_dir(id) {
            let shown = self.shown(id, inside);
            let c = self.file_color(id, shown);
            // was Filter oder Suche ausblenden, bleibt flach
            if shown { self.cv.tile(tile, c) } else { self.cv.fill(tile, c) }
            if w > 64.0 * s && h > 20.0 * s {
                self.labels.push(Label { area: tile, name: title(self.t, id, origin).into(), size: bytes(self.t.weight(id)), dir: false, ink: ink_on(c) });
            }
            return;
        }
        let inside = inside || self.found(id);
        let total = self.t.weight(id) as f64;
        if w < 5.0 || h < 5.0 || total == 0.0 {
            let (c, shown) = self.dominant(id, inside);
            if shown { self.cv.tile(tile, c) } else { self.cv.fill(tile, c) }
            return;
        }
        // Ordnerfläche: je tiefer, desto näher an der Linienfarbe
        let ground = mix(self.th.back, self.th.line, (0.35 + depth as f32 * 0.18).min(1.0));
        self.cv.fill(tile, ground);
        let head = w > 72.0 * s && h > 52.0 * s;
        if head && depth > 0 {
            self.labels.push(Label {
                area: Rect::from_min_size(tile.min, vec2(tile.width(), HEAD * s)),
                name: title(self.t, id, origin).into(),
                size: bytes(total as u64),
                dir: true,
                ink: self.th.text,
            });
        }
        let pad = if w > 24.0 * s && h > 24.0 * s && depth > 0 { (2.0 * s).round() } else { 0.0 };
        let top = if head && depth > 0 { (HEAD * s).round() } else { pad };
        let inner = Rect::from_min_max(tile.min + vec2(pad, top), tile.max - vec2(pad, pad));
        if inner.width() < 1.0 || inner.height() < 1.0 {
            return;
        }
        // Kinder sind nach Größe sortiert: ab der ersten zu kleinen den Rest zusammenfassen
        let per = (inner.width() * inner.height()) as f64 / total;
        let (mut items, mut left, mut rest) = (Vec::new(), total, None);
        for &k in self.t.kids(id) {
            let x = self.t.weight(k) as f64;
            if x * per < 2.0 {
                rest = Some(k);
                break;
            }
            items.push((k, x));
            left -= x;
        }
        if let Some(k) = rest.filter(|_| left * per >= 1.0) {
            items.push((wiz::NONE, left));
            let at = items.iter().position(|i| i.1 < left).unwrap_or(items.len() - 1);
            let last = items.len() - 1;
            items[at..=last].rotate_right(1);
            let c = mix(self.dominant(k, inside).0, ground, 0.35);
            for (k, r) in squarify(&items, inner) {
                if k == wiz::NONE { self.cv.fill(r, c) } else { self.node(k, r, depth + 1, inside) }
            }
            return;
        }
        for (k, r) in squarify(&items, inner) {
            self.node(k, r, depth + 1, inside);
        }
    }
}

/// Aufteilung in möglichst quadratische Flächen. `items` absteigend sortiert.
/// Kanten liegen auf ganzen Pixeln, damit nichts verschwimmt.
fn squarify(items: &[(u32, f64)], area: Rect) -> Vec<(u32, Rect)> {
    let mut out = Vec::with_capacity(items.len());
    let (mut x, mut y, mut w, mut h) = (area.min.x as f64, area.min.y as f64, area.width() as f64, area.height() as f64);
    let mut left: f64 = items.iter().map(|i| i.1).sum();
    let mut i = 0;
    while i < items.len() && w > 0.0 && h > 0.0 && left > 0.0 {
        let per = w * h / left;
        let side = w.min(h);
        let worst = |sum: f64, max: f64, min: f64| {
            let (s, m) = (sum * per, side * side);
            (m * max * per / (s * s)).max(s * s / (m * min * per))
        };
        let (mut j, mut sum) = (i + 1, items[i].1);
        let mut best = worst(sum, items[i].1, items[i].1);
        while j < items.len() {
            let s = sum + items[j].1;
            let v = worst(s, items[i].1, items[j].1);
            if v > best {
                break;
            }
            (best, sum) = (v, s);
            j += 1;
        }
        let thick = if j == items.len() { if w >= h { w } else { h } } else { sum * per / side };
        let mut at = 0.0;
        for &(id, v) in &items[i..j] {
            let (a, b) = (at / sum * side, (at + v) / sum * side);
            at += v;
            let (x0, y0, x1, y1) = if w >= h { (x, y + a, x + thick, y + b) } else { (x + a, y, x + b, y + thick) };
            out.push((id, Rect::from_min_max(pos2(x0.round() as f32, y0.round() as f32), pos2(x1.round() as f32, y1.round() as f32))));
        }
        if w >= h {
            x += thick;
            w -= thick;
        } else {
            y += thick;
            h -= thick;
        }
        left -= sum;
        i = j;
    }
    out
}

/// Alles ist bereit zum Zeichnen; `true`: Die ganze Karte steckt in einem gefundenen Ordner.
fn begin<'a>(t: &'a Tree, kinds: &'a [u8], th: Theme, key: &Key, scale: f32) -> (Draw<'a>, bool) {
    let [w, h] = key.px;
    let now = now();
    let want = Some(key.query.trim()).filter(|q| !q.is_empty()).map(|q| Wanted::read(q, now));
    let d = Draw { t, kinds, th, focus: key.focus, aged: key.aged, now, want, scale, cv: Canvas { w, h, px: vec![th.back; w * h] }, hits: Vec::new(), labels: Vec::new() };
    let (mut up, mut inside) = (key.root, false);
    while up != t.root && !inside {
        up = t.nodes[up as usize].parent;
        inside = d.found(up);
    }
    (d, inside)
}

/// `fresh`: Diesen Ordner gab es in diesem Stand noch nicht zu sehen.
pub fn build(ctx: &egui::Context, t: &Tree, kinds: &[u8], th: Theme, key: Key, scale: f32, fresh: bool) -> Map {
    let start = std::time::Instant::now();
    let [w, h] = key.px;
    let (mut d, inside) = begin(t, kinds, th, &key, scale);
    if fresh {
        // was weniger als 25 Pixel bekommt, wird nicht mehr aufgeteilt
        t.sort_ahead(key.root, (t.weight(key.root) as f64 * 25.0 / (w * h) as f64) as u64);
        wiz::prof("Karte: sortiert", start.elapsed());
    }
    d.node(key.root, Rect::from_min_size(Pos2::ZERO, vec2(w as f32, h as f32)), 0, inside);
    let Draw { cv, hits, labels, .. } = d;
    wiz::prof(&format!("Karte: {} Flächen", hits.len()), start.elapsed());
    let img = egui::ColorImage::new([w, h], cv.px);
    let tex = ctx.load_texture("karte", img, egui::TextureOptions::LINEAR);
    wiz::prof("Karte fertig", start.elapsed());
    Map { key, tex, hits, labels }
}

#[cfg(test)]
mod tests {
    use super::super::tests::Stage;
    use super::*;

    #[test]
    fn suche_auf_der_karte() {
        let s = Stage::new("kartensuche");
        let d = s.app.data.as_ref().unwrap();
        let t = &d.tree;
        let files: Vec<u32> = (0..t.nodes.len() as u32).filter(|&i| t.exists(i) && !t.is_dir(i)).collect();
        let lit = |query: &str, focus: Focus, root: u32| {
            let key = Key { root, px: [400, 300], focus, aged: false, query: query.into(), dark: true, version: 0 };
            let (d, inside) = begin(t, &d.kinds, crate::theme::DARK, &key, 1.0);
            let within = |i: u32| {
                let (mut up, mut on) = (i, inside);
                while up != t.root {
                    up = t.nodes[up as usize].parent;
                    on |= d.found(up);
                }
                on
            };
            let mut v: Vec<&str> = files.iter().filter(|&&i| d.shown(i, within(i))).map(|&i| t.name(i)).collect();
            v.sort();
            v
        };
        let (all, dir) = (lit("", Focus::All, t.root), s.id("gross"));
        assert_eq!(all.len(), files.len());
        assert_eq!(lit("film", Focus::All, t.root), ["film.mp4"]);
        // ein gefundener Ordner leuchtet samt Inhalt, auch wenn man schon darin ist
        let inside: Vec<&str> = lit("gross", Focus::All, t.root);
        assert!(inside.contains(&"film.mp4") && inside.contains(&"ton.mp3") && inside.len() < all.len(), "{inside:?}");
        assert_eq!(lit("gross", Focus::All, dir), inside);
        // Größe gilt für die Dateien, nicht für den Ordner darum
        let most = files.iter().copied().max_by_key(|&i| t.weight(i)).unwrap();
        assert_eq!(lit(&format!(">{} bytes", t.weight(most)), Focus::All, t.root), [t.name(most)]);
        let kind = d.kinds[t.nodes[s.id("ton.mp3") as usize].ext() as usize];
        assert_eq!(lit("gross", Focus::Kind(kind), t.root), ["ton.mp3"]);
    }

    #[test]
    fn flaechen_stimmen_und_ueberlappen_nicht() {
        let items: Vec<(u32, f64)> = [600.0, 300.0, 200.0, 100.0, 50.0, 30.0, 20.0].iter().enumerate().map(|(i, &v)| (i as u32, v)).collect();
        let area = Rect::from_min_size(pos2(10.0, 20.0), vec2(800.0, 500.0));
        let r = squarify(&items, area);
        assert_eq!(r.len(), items.len());
        let total: f32 = r.iter().map(|x| x.1.area()).sum();
        assert!((total - area.area()).abs() < 1.0, "{total}");
        for (i, a) in r.iter().enumerate() {
            assert!(area.contains_rect(a.1));
            let want = items[i].1 / 1300.0 * 400_000.0;
            assert!((a.1.area() as f64 / want - 1.0).abs() < 0.06, "{i}: {} statt {want}", a.1.area());
            for b in &r[i + 1..] {
                let x = a.1.intersect(b.1);
                assert!(x.width() <= 0.0 || x.height() <= 0.0);
            }
        }
    }
}
