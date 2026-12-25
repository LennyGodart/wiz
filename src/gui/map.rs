//! Die Karte: jede Datei ein Grundstück, Fläche = Platzbedarf, Ordner liegen ineinander.
use crate::theme::{age_of, bytes, now, Theme, AGES, KINDS};
use eframe::egui::{self, pos2, vec2, Color32, Pos2, Rect};
use rayon::prelude::*;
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

/// Das Bild auf der Grafikkarte. Der Treiber behält den Platz jedes weggeworfenen Bildes noch lange,
/// darum wird dasselbe weiter benutzt. Es ist etwas größer als nötig, damit auch andere Größen passen.
#[derive(Clone)]
pub struct Sheet {
    tex: egui::TextureHandle,
    /// so viel davon gilt
    px: [usize; 2],
}

impl Sheet {
    fn new(ctx: &egui::Context, old: Option<Sheet>, img: egui::ColorImage) -> Self {
        let px = img.resolution();
        let had = old.as_ref().map_or([0, 0], |o| o.tex.resolution());
        let mut tex = old.map(|o| o.tex).filter(|_| had[0] >= px[0] && had[1] >= px[1]).unwrap_or_else(|| {
            let most = ctx.input(|i| i.max_texture_side);
            let room = [0, 1].map(|i| had[i].max(px[i]).next_multiple_of(256).min(most).max(px[i]));
            ctx.load_texture("karte", egui::ColorImage::filled(room, Color32::BLACK), egui::TextureOptions::LINEAR)
        });
        tex.set_partial([0, 0], img, egui::TextureOptions::LINEAR);
        Sheet { tex, px }
    }

    pub fn same(&self, other: &Sheet) -> bool {
        self.tex.id() == other.tex.id()
    }

    pub fn show(&self, p: &egui::Painter, r: Rect, tint: Color32) {
        let [w, h] = self.tex.resolution().map(|n| n.max(1) as f32);
        p.image(self.tex.id(), r, Rect::from_min_max(Pos2::ZERO, pos2(self.px[0] as f32 / w, self.px[1] as f32 / h)), tint);
    }

    /// Nur einzelne Stücke zeichnen: (wo im Bild, wo auf dem Schirm).
    pub fn show_parts(&self, p: &egui::Painter, parts: impl Iterator<Item = (Rect, Rect)>) {
        let [w, h] = self.tex.resolution().map(|n| n.max(1) as f32);
        let mut all = egui::Mesh::with_texture(self.tex.id());
        for (from, to) in parts {
            all.add_rect_with_uv(to, Rect::from_min_max(pos2(from.min.x / w, from.min.y / h), pos2(from.max.x / w, from.max.y / h)), Color32::WHITE);
        }
        p.add(all);
    }
}

pub struct Map {
    pub key: Key,
    pub sheet: Sheet,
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

/// Eine gefüllte Fläche, in Pixeln der Karte.
#[derive(Clone, Copy)]
struct Tile {
    x: [usize; 2],
    y: [usize; 2],
    c: Color32,
    /// mit Licht von oben links: helle und dunkle Kante, dazwischen ein leichter Verlauf
    raised: bool,
}

impl Tile {
    fn new(r: Rect, [w, h]: [usize; 2], c: Color32, raised: bool) -> Self {
        let clamp = |v: f32, m: usize| (v.round().max(0.0) as usize).min(m);
        let (x0, x1, y0, y1) = (clamp(r.min.x, w), clamp(r.max.x, w), clamp(r.min.y, h), clamp(r.max.y, h));
        let raised = raised && x1 >= x0 + 4 && y1 >= y0 + 4;
        // auch schmale Streifen bekommen mindestens ein Pixel
        Tile { x: [x0, x1.max((x0 + 1).min(w))], y: [y0, y1.max((y0 + 1).min(h))], c, raised }
    }

    /// Den Teil malen, der in diese Zeilen fällt; `first`: Nummer der obersten.
    fn paint(&self, px: &mut [Color32], width: usize, first: usize) {
        let Tile { x: [x0, x1], y: [y0, y1], c, raised } = *self;
        let rows = y0.max(first)..y1.min(first + px.len() / width);
        if rows.is_empty() || x0 == x1 {
            return;
        }
        let at = |y: usize| (y - first) * width + x0..(y - first) * width + x1;
        if !raised {
            rows.for_each(|y| px[at(y)].fill(c));
            return;
        }
        let (w, h) = (x1 - x0, y1 - y0);
        let (hi, lo) = (mix(c, Color32::WHITE, 0.34), mix(c, Color32::BLACK, 0.40));
        let ramp: Option<[Color32; 64]> = (w > 12 && h > 12).then(|| std::array::from_fn(|i| {
            let t = i as f32 / 63.0;
            if t < 0.5 { mix(c, Color32::WHITE, (0.5 - t) * 0.22) } else { mix(c, Color32::BLACK, (t - 0.5) * 0.30) }
        }));
        let (fx, fy) = (32 * 1024 / w, 32 * 1024 / h);
        for y in rows {
            let row = &mut px[at(y)];
            if y == y1 - 1 {
                row.fill(lo);
                continue;
            }
            if y == y0 {
                row.fill(hi);
            } else if let Some(ramp) = &ramp {
                let down = (y - y0) * fy;
                row.iter_mut().enumerate().for_each(|(x, p)| *p = ramp[((x * fx + down) >> 10).min(63)]);
            } else {
                row.fill(c);
            }
            (row[0], row[w - 1]) = (hi, lo);
        }
    }
}

/// Alle Flächen der Reihe nach malen, jeder Thread seinen Streifen.
fn paint(tiles: &[Tile], [w, h]: [usize; 2], back: Color32) -> Vec<Color32> {
    let mut px = vec![back; w * h];
    let rows = h.div_ceil(rayon::current_num_threads() * 2).max(16);
    px.par_chunks_mut((w * rows).max(1)).enumerate().for_each(|(i, px)| tiles.iter().for_each(|t| t.paint(px, w, i * rows)));
    px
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
    px: [usize; 2],
}

/// Was dabei herauskommt.
#[derive(Default)]
struct Out {
    tiles: Vec<Tile>,
    hits: Vec<(Rect, u32)>,
    labels: Vec<Label>,
}

impl Out {
    fn add(&mut self, mut more: Out) {
        self.tiles.append(&mut more.tiles);
        self.hits.append(&mut more.hits);
        self.labels.append(&mut more.labels);
    }
}

impl Draw<'_> {
    fn fill(&self, out: &mut Out, r: Rect, c: Color32, raised: bool) {
        out.tiles.push(Tile::new(r, self.px, c, raised));
    }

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

    fn node(&self, out: &mut Out, id: u32, r: Rect, depth: u32, inside: bool) {
        out.hits.push((r, id));
        let (w, h, s) = (r.width(), r.height(), self.scale);
        // ein Pixel Abstand zum Nachbarn, aber nur wenn danach noch etwas übrig bleibt
        let gap = if w > 4.0 && h > 4.0 { 1.0 } else { 0.0 };
        let tile = Rect::from_min_max(r.min, r.max - vec2(gap, gap));
        if !self.t.is_dir(id) {
            let shown = self.shown(id, inside);
            let c = self.file_color(id, shown);
            // was Filter oder Suche ausblenden, bleibt flach
            self.fill(out, tile, c, shown);
            if w > 64.0 * s && h > 20.0 * s {
                out.labels.push(Label { area: tile, name: title(self.t, id, origin).into(), size: bytes(self.t.weight(id)), dir: false, ink: ink_on(c) });
            }
            return;
        }
        let inside = inside || self.found(id);
        let total = self.t.weight(id) as f64;
        if w < 5.0 || h < 5.0 || total == 0.0 {
            let (c, shown) = self.dominant(id, inside);
            self.fill(out, tile, c, shown);
            return;
        }
        // Ordnerfläche: je tiefer, desto näher an der Linienfarbe
        let ground = mix(self.th.back, self.th.line, (0.35 + depth as f32 * 0.18).min(1.0));
        self.fill(out, tile, ground, false);
        let head = w > 72.0 * s && h > 52.0 * s;
        if head && depth > 0 {
            out.labels.push(Label {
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
        let mut other = ground;
        if let Some(k) = rest.filter(|_| left * per >= 1.0) {
            items.push((wiz::NONE, left));
            let at = items.iter().position(|i| i.1 < left).unwrap_or(items.len() - 1);
            let last = items.len() - 1;
            items[at..=last].rotate_right(1);
            other = mix(self.dominant(k, inside).0, ground, 0.35);
        }
        let areas = squarify(&items, inner);
        let draw = |out: &mut Out, &(k, r): &(u32, Rect)| if k == wiz::NONE { self.fill(out, r, other, false) } else { self.node(out, k, r, depth + 1, inside) };
        // die großen Ordner auf alle Kerne verteilen, sie stehen vorn
        let least = (self.px[0] * self.px[1]) as f32 / 100.0;
        let (big, small) = areas.split_at(areas.iter().take_while(|a| a.1.area() >= least).count());
        if big.len() < 2 {
            areas.iter().for_each(|a| draw(out, a));
            return;
        }
        let alone = |a: &[(u32, Rect)]| {
            let mut out = Out::default();
            a.iter().for_each(|a| draw(&mut out, a));
            out
        };
        let (big, small) = rayon::join(|| big.par_chunks(1).map(alone).collect::<Vec<_>>(), || alone(small));
        big.into_iter().for_each(|o| out.add(o));
        out.add(small);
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
    let now = now();
    let want = Some(key.query.trim()).filter(|q| !q.is_empty()).map(|q| Wanted::read(q, now));
    let d = Draw { t, kinds, th, focus: key.focus, aged: key.aged, now, want, scale, px: key.px };
    let (mut up, mut inside) = (key.root, false);
    while up != t.root && !inside {
        up = t.nodes[up as usize].parent;
        inside = d.found(up);
    }
    (d, inside)
}

/// `fresh`: Diesen Ordner gab es in diesem Stand noch nicht zu sehen. `old` wird übermalt.
#[allow(clippy::too_many_arguments)]
pub fn build(ctx: &egui::Context, t: &Tree, kinds: &[u8], th: Theme, key: Key, scale: f32, fresh: bool, old: Option<Sheet>) -> Map {
    let start = std::time::Instant::now();
    let [w, h] = key.px;
    let (d, inside) = begin(t, kinds, th, &key, scale);
    if fresh {
        // was weniger als 25 Pixel bekommt, wird nicht mehr aufgeteilt
        t.sort_ahead(key.root, (t.weight(key.root) as f64 * 25.0 / (w * h) as f64) as u64);
        wiz::prof("Karte: sortiert", start.elapsed());
    }
    let mut out = Out::default();
    d.node(&mut out, key.root, Rect::from_min_size(Pos2::ZERO, vec2(w as f32, h as f32)), 0, inside);
    let Out { tiles, hits, labels } = out;
    wiz::prof(&format!("Karte: {} Flächen", hits.len()), start.elapsed());
    let img = egui::ColorImage::new([w, h], paint(&tiles, [w, h], th.back));
    wiz::prof("Karte: gemalt", start.elapsed());
    let sheet = Sheet::new(ctx, old, img);
    wiz::prof("Karte fertig", start.elapsed());
    Map { key, sheet, hits, labels }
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
    fn streifen_ergeben_dasselbe_bild() {
        let (w, h, c) = (90usize, 200usize, Color32::from_rgb(200, 80, 60));
        let at = |x: f32, y: f32, x1: f32, y1: f32| Rect::from_min_max(pos2(x, y), pos2(x1, y1));
        let tiles: Vec<Tile> = [
            (at(0.0, 0.0, 90.0, 200.0), false),
            (at(5.0, 3.0, 80.0, 150.0), true),
            (at(10.0, 14.0, 20.0, 17.9), true),
            (at(30.0, 40.0, 35.0, 90.0), true),
            (at(88.0, 199.0, 95.0, 300.0), true),
            (at(50.0, 160.2, 50.1, 160.3), false),
        ]
        .into_iter()
        .map(|(r, raised)| Tile::new(r, [w, h], c, raised))
        .collect();
        let mut whole = vec![Color32::BLACK; w * h];
        tiles.iter().for_each(|t| t.paint(&mut whole, w, 0));
        assert!(paint(&tiles, [w, h], Color32::BLACK) == whole);
        for rows in [1, 7, 16, 199] {
            let mut px = vec![Color32::BLACK; w * h];
            px.chunks_mut(w * rows).enumerate().for_each(|(i, px)| tiles.iter().for_each(|t| t.paint(px, w, i * rows)));
            assert!(px == whole, "{rows}");
        }
        // Kanten: oben und links hell, unten und rechts dunkel
        let px = |x: usize, y: usize| whole[y * w + x];
        let (hi, lo) = (mix(c, Color32::WHITE, 0.34), mix(c, Color32::BLACK, 0.40));
        assert_eq!([px(5, 3), px(78, 3), px(5, 148)], [hi; 3]);
        assert_eq!([px(79, 3), px(79, 149), px(5, 149)], [lo; 3]);
        assert_eq!((px(89, 199), px(50, 160)), (c, c)); // zu schmal für Kanten, aber da
        assert_eq!(paint(&[], [0, 0], c), []);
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
