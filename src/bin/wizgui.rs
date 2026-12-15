#![windows_subsystem = "windows"] // no console window behind the GUI

use eframe::egui::{self, pos2, vec2, Align, Align2, Color32, FontId, Layout, Rect, Sense, Shape, Stroke};
use egui_extras::{Column, TableBuilder};
use std::collections::HashSet;
use std::sync::atomic::Ordering::Relaxed;
use std::sync::mpsc::{channel, Receiver};
use std::sync::Arc;
use std::time::Instant;
use wiz::{human, init_pool, scan_path, sys, Progress, Tree};

/// Colors for the biggest file types (WizTree-style); everything else is gray.
const EXT_COLORS: [Color32; 18] = [
    Color32::from_rgb(230, 120, 20),
    Color32::from_rgb(200, 200, 30),
    Color32::from_rgb(40, 170, 60),
    Color32::from_rgb(150, 60, 220),
    Color32::from_rgb(200, 40, 110),
    Color32::from_rgb(30, 130, 230),
    Color32::from_rgb(120, 110, 240),
    Color32::from_rgb(200, 40, 200),
    Color32::from_rgb(230, 30, 30),
    Color32::from_rgb(20, 190, 190),
    Color32::from_rgb(140, 200, 40),
    Color32::from_rgb(240, 160, 90),
    Color32::from_rgb(60, 90, 200),
    Color32::from_rgb(170, 120, 60),
    Color32::from_rgb(90, 200, 140),
    Color32::from_rgb(220, 90, 150),
    Color32::from_rgb(110, 160, 220),
    Color32::from_rgb(180, 180, 110),
];
const OTHER: Color32 = Color32::from_gray(95);
const DIR_BG: Color32 = Color32::from_gray(38);
const FOLDER_YELLOW: Color32 = Color32::from_rgb(240, 200, 60);
const BAR: Color32 = Color32::from_rgb(110, 110, 120);

fn ext_color(i: u32) -> Color32 {
    EXT_COLORS.get(i as usize).copied().unwrap_or(OTHER)
}

struct Scanning {
    prog: Arc<Progress>,
    rx: Receiver<Result<Tree, String>>,
    started: Instant,
}

/// Treemap rendered once into a texture; hits/labels in texture pixels.
struct Treemap {
    size: [usize; 2],
    root: u32,
    hl: Option<u32>,
    tex: egui::TextureHandle,
    hits: Vec<(Rect, u32)>,
    labels: Vec<(Rect, String, bool)>, // (strip, text, is_dir)
}

#[derive(PartialEq)]
enum Tab {
    Tree,
    Files,
}

struct App {
    input: String,
    drives: Vec<String>,
    admin: bool,
    tree: Option<Tree>,
    scanning: Option<Scanning>,
    expanded: HashSet<u32>,
    rows: Vec<(u32, u16)>,
    selected: Option<u32>,
    scroll_to: Option<usize>,
    tm: Option<Treemap>,
    hovered: Option<u32>,
    space: Option<(u64, u64)>,
    error: Option<String>,
    autoscan: bool,
    tab: Tab,
    /// folder the treemap shows (None = scan root)
    tm_root: Option<u32>,
    /// highlighted extension in the treemap
    hl_ext: Option<u32>,
    pending_delete: Option<u32>,
    filter: String,
    fsort: FSort,
    /// File View rows (filtered + sorted); None = recompute
    matches: Option<Vec<u32>>,
    status: String,
}

#[derive(PartialEq, Clone, Copy)]
enum FSort {
    Size,
    Name,
    Modified,
}

enum Act {
    Delete(u32),
    Zoom(u32),
}

/// Right-click menu shared by tree, file view and treemap.
fn item_menu(ui: &mut egui::Ui, t: &Tree, id: u32, acts: &mut Vec<Act>) {
    let p = t.path_of(id);
    let ps = p.display().to_string();
    if ui.button("Open").clicked() {
        sys::open(&ps);
        ui.close();
    }
    if ui.button("Open in Explorer").clicked() {
        open_in_explorer(&p);
        ui.close();
    }
    if ui.button("Copy Path").clicked() {
        ui.ctx().copy_text(ps);
        ui.close();
    }
    if t.nodes[id as usize].is_dir && ui.button("Show in Treemap").clicked() {
        acts.push(Act::Zoom(id));
        ui.close();
    }
    if id != t.root {
        ui.separator();
        if ui.button("Delete (Recycle Bin)...").clicked() {
            acts.push(Act::Delete(id));
            ui.close();
        }
    }
}

// ---------- treemap ----------

/// Squarified treemap. `sizes` sorted descending. Returns (index, rect) per item.
fn squarify(sizes: &[(usize, f64)], mut r: Rect) -> Vec<(usize, Rect)> {
    let mut out = Vec::with_capacity(sizes.len());
    let worst = |row: &[(usize, f64)], side: f64, scale: f64| {
        let (mut sum, mut mx, mut mn) = (0f64, 0f64, f64::MAX);
        for x in row {
            let a = x.1 * scale;
            sum += a;
            mx = mx.max(a);
            mn = mn.min(a);
        }
        (side * side * mx / (sum * sum)).max(sum * sum / (side * side * mn))
    };
    let mut remaining: f64 = sizes.iter().map(|x| x.1).sum();
    let mut i = 0;
    while i < sizes.len() && r.width() > 0.0 && r.height() > 0.0 && remaining > 0.0 {
        let (w, h) = (r.width() as f64, r.height() as f64);
        let scale = w * h / remaining;
        let side = w.min(h);
        let mut j = i + 1;
        let mut best = worst(&sizes[i..j], side, scale);
        while j < sizes.len() {
            let wv = worst(&sizes[i..j + 1], side, scale);
            if wv > best {
                break;
            }
            best = wv;
            j += 1;
        }
        let row_sum: f64 = sizes[i..j].iter().map(|x| x.1).sum();
        let row_area = row_sum * scale;
        if w >= h {
            let thick = (row_area / h) as f32;
            let mut y = r.min.y;
            for &(idx, s) in &sizes[i..j] {
                let hh = (s * scale / thick as f64) as f32;
                out.push((idx, Rect::from_min_size(pos2(r.min.x, y), vec2(thick, hh))));
                y += hh;
            }
            r.min.x += thick;
        } else {
            let thick = (row_area / w) as f32;
            let mut x = r.min.x;
            for &(idx, s) in &sizes[i..j] {
                let ww = (s * scale / thick as f64) as f32;
                out.push((idx, Rect::from_min_size(pos2(x, r.min.y), vec2(ww, thick))));
                x += ww;
            }
            r.min.y += thick;
        }
        remaining -= row_sum;
        i = j;
    }
    out
}

struct Canvas {
    w: usize,
    h: usize,
    px: Vec<u8>, // RGBA
}

impl Canvas {
    /// Fill a rect; `cushion` shades light top-left to dark bottom-right.
    fn fill(&mut self, r: Rect, c: Color32, cushion: bool) {
        let x0 = (r.min.x.round().max(0.0) as usize).min(self.w);
        let y0 = (r.min.y.round().max(0.0) as usize).min(self.h);
        let x1 = ((r.max.x.round().max(0.0) as usize).min(self.w)).max((x0 + 1).min(self.w));
        let y1 = ((r.max.y.round().max(0.0) as usize).min(self.h)).max((y0 + 1).min(self.h));
        let (fw, fh) = ((x1 - x0).max(1) as f32, (y1 - y0).max(1) as f32);
        for y in y0..y1 {
            let v = (y - y0) as f32 / fh;
            for x in x0..x1 {
                let s = if cushion {
                    let u = (x - x0) as f32 / fw;
                    // bright ridge near top-left, falls off to the edges
                    1.30 - 0.55 * (u + v) * 0.5 - 0.25 * ((u - 0.35).powi(2) + (v - 0.35).powi(2))
                } else {
                    1.0
                };
                let o = (y * self.w + x) * 4;
                self.px[o] = (c.r() as f32 * s).min(255.0) as u8;
                self.px[o + 1] = (c.g() as f32 * s).min(255.0) as u8;
                self.px[o + 2] = (c.b() as f32 * s).min(255.0) as u8;
                self.px[o + 3] = 255;
            }
        }
    }
}

/// Color of a file, dimmed when another extension is highlighted.
fn file_color(ext: u32, hl: Option<u32>) -> Color32 {
    let c = ext_color(ext);
    match hl {
        Some(h) if h != ext => Color32::from_rgb(c.r() / 6 + 20, c.g() / 6 + 20, c.b() / 6 + 20),
        _ => c,
    }
}

/// Color for a block too small to show its contents: the type of its biggest file.
fn dominant(t: &Tree, mut id: u32, hl: Option<u32>) -> Color32 {
    for _ in 0..256 {
        let n = &t.nodes[id as usize];
        if !n.is_dir {
            return file_color(n.ext, hl);
        }
        match n.kids.first() {
            Some(&k) => id = k,
            None => break,
        }
    }
    OTHER
}

struct Ctx<'a> {
    t: &'a Tree,
    hl: Option<u32>,
    cv: Canvas,
    hits: Vec<(Rect, u32)>,
    labels: Vec<(Rect, String, bool)>,
}

fn layout(c: &mut Ctx, id: u32, r: Rect) {
    let t = c.t;
    let n = &t.nodes[id as usize];
    c.hits.push((r, id));
    if !n.is_dir {
        c.cv.fill(r, file_color(n.ext, c.hl), true);
        if r.width() > 90.0 && r.height() > 28.0 {
            c.labels.push((Rect::from_min_size(r.min, vec2(r.width(), 12.0)), format!("{} ({})", n.name, human(n.size)), false));
        }
        return;
    }
    if r.width() < 4.0 || r.height() < 4.0 || n.kids.is_empty() {
        // too small to subdivide: one cushion in the color of what fills it
        c.cv.fill(r, dominant(t, id, c.hl), true);
        return;
    }
    c.cv.fill(r, DIR_BG, false); // shows as 1 px frame + header strip
    let strip = r.width() > 60.0 && r.height() > 40.0;
    if strip {
        c.labels.push((Rect::from_min_size(r.min, vec2(r.width(), 12.0)), format!("{} ({})", n.name, human(n.size)), true));
    }
    let inner = Rect::from_min_max(r.min + vec2(1.0, if strip { 12.0 } else { 1.0 }), r.max - vec2(1.0, 1.0));
    if inner.width() < 1.0 || inner.height() < 1.0 || n.size == 0 {
        return;
    }
    let scale = inner.area() as f64 / n.size as f64;
    let mut items: Vec<(usize, f64)> = Vec::new();
    let (mut rest, mut rest_first) = (0f64, None);
    for &k in &n.kids {
        let s = t.nodes[k as usize].size as f64;
        if s == 0.0 {
            break; // kids sorted biggest first
        }
        if s * scale < 2.0 {
            rest += s; // sub-pixel items: lump together
            rest_first.get_or_insert(k);
        } else {
            items.push((k as usize, s));
        }
    }
    if rest > 0.0 {
        items.push((usize::MAX, rest));
    }
    for (k, kr) in squarify(&items, inner) {
        if k == usize::MAX {
            let col = rest_first.map_or(OTHER, |f| dominant(t, f, c.hl));
            c.cv.fill(kr, col, true);
        } else {
            layout(c, k as u32, kr);
        }
    }
}

fn build_treemap(ctx: &egui::Context, t: &Tree, root: u32, hl: Option<u32>, w: usize, h: usize) -> Treemap {
    let mut c = Ctx { t, hl, cv: Canvas { w, h, px: vec![0; w * h * 4] }, hits: Vec::new(), labels: Vec::new() };
    layout(&mut c, root, Rect::from_min_size(pos2(0.0, 0.0), vec2(w as f32, h as f32)));
    let Ctx { cv, hits, labels, .. } = c;
    let img = egui::ColorImage::from_rgba_unmultiplied([w, h], &cv.px);
    let tex = ctx.load_texture("treemap", img, egui::TextureOptions::NEAREST);
    Treemap { size: [w, h], root, hl, tex, hits, labels }
}

// ---------- app ----------

impl App {
    fn start_scan(&mut self, ctx: &egui::Context) {
        let input = self.input.clone();
        let prog = Arc::new(Progress::default());
        let (tx, rx) = channel();
        let (p2, ctx2) = (prog.clone(), ctx.clone());
        let spawned = std::thread::Builder::new().stack_size(64 << 20).spawn(move || {
            let _ = tx.send(scan_path(&input, &p2));
            ctx2.request_repaint();
        });
        match spawned {
            Ok(_) => {
                self.error = None;
                self.scanning = Some(Scanning { prog, rx, started: Instant::now() });
            }
            Err(e) => self.error = Some(e.to_string()),
        }
    }

    fn rebuild_rows(&mut self) {
        self.rows.clear();
        let Some(t) = &self.tree else { return };
        let mut st = vec![(t.root, 0u16)];
        while let Some((i, d)) = st.pop() {
            self.rows.push((i, d));
            if self.expanded.contains(&i) {
                for &k in t.nodes[i as usize].kids.iter().rev() {
                    st.push((k, d + 1));
                }
            }
        }
    }

    /// Select a node, expand its ancestors and scroll the tree to it.
    fn reveal(&mut self, id: u32) {
        let Some(t) = &self.tree else { return };
        let mut p = t.nodes[id as usize].parent;
        let mut guard = 0;
        while p != wiz::NONE && guard < 4096 {
            self.expanded.insert(p);
            if p == t.root {
                break;
            }
            p = t.nodes[p as usize].parent;
            guard += 1;
        }
        self.selected = Some(id);
        self.rebuild_rows();
        self.scroll_to = self.rows.iter().position(|r| r.0 == id);
        self.tab = Tab::Tree;
    }

    fn top_bar(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        ui.add_space(4.0);
        ui.horizontal(|ui| {
            ui.vertical(|ui| {
                ui.horizontal(|ui| {
                    ui.label("Select:");
                    egui::ComboBox::from_id_salt("drive").selected_text(&self.input).width(110.0).show_ui(ui, |ui| {
                        for d in &self.drives {
                            if ui.selectable_label(self.input == *d, d).clicked() {
                                self.input = d.clone();
                            }
                        }
                    });
                    let edit = ui.add(egui::TextEdit::singleline(&mut self.input).desired_width(200.0).hint_text("or type a folder"));
                    let enter = edit.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                    let busy = self.scanning.is_some();
                    if (ui.add_enabled(!busy, egui::Button::new("  Scan  ")).clicked() || enter) && !busy {
                        self.start_scan(ctx);
                    }
                });
                if let Some(s) = &self.scanning {
                    let (done, total) = (s.prog.done.load(Relaxed), s.prog.total.load(Relaxed));
                    let secs = s.started.elapsed().as_secs_f32();
                    let (frac, text) = if total > 0 {
                        (done as f32 / total as f32, format!("Reading MFT  {done} / {total} records  {secs:.1}s"))
                    } else {
                        ((secs / 20.0).fract(), format!("Scanning  {done} items  {secs:.1}s"))
                    };
                    ui.add(egui::ProgressBar::new(frac).text(text).desired_width(440.0));
                } else if let Some(t) = &self.tree {
                    ui.label(format!("Scan complete in {:.2} seconds  ({})", t.secs, t.method));
                    ui.add(egui::ProgressBar::new(1.0).desired_width(440.0).desired_height(6.0));
                }
                if let Some(e) = &self.error {
                    ui.colored_label(Color32::LIGHT_RED, e);
                }
                if !self.admin {
                    ui.horizontal(|ui| {
                        ui.colored_label(Color32::from_rgb(240, 190, 80), "Not admin: using slower folder scan.");
                        if ui.button("Restart as Administrator").clicked() {
                            let arg = self.input.trim_end_matches('\\');
                            if sys::relaunch_admin(&format!("\"{arg}\"")) {
                                std::process::exit(0);
                            }
                        }
                    });
                }
            });
            ui.separator();
            egui::Grid::new("info").num_columns(2).spacing([14.0, 2.0]).show(ui, |ui| {
                let sel = self.tree.as_ref().zip(self.selected).map(|(t, i)| (t.path_of(i), t.nodes[i as usize].size));
                ui.label("Selection:");
                ui.strong(sel.as_ref().map(|s| s.0.display().to_string()).unwrap_or_default());
                ui.end_row();
                ui.label("Selection Size:");
                ui.strong(sel.map(|s| human(s.1)).unwrap_or_default());
                ui.end_row();
                if let Some((total, free)) = self.space {
                    let used = total - free;
                    let pct = |x: u64| if total == 0 { 0.0 } else { x as f64 * 100.0 / total as f64 };
                    ui.label("Total Space:");
                    ui.strong(human(total));
                    ui.end_row();
                    ui.label("Space Used:");
                    ui.strong(format!("{}  ({:.1}%)", human(used), pct(used)));
                    ui.end_row();
                    ui.label("Space Free:");
                    ui.strong(format!("{}  ({:.1}%)", human(free), pct(free)));
                    ui.end_row();
                }
            });
        });
        ui.add_space(4.0);
    }
}

fn right_label(ui: &mut egui::Ui, text: impl Into<egui::WidgetText>) {
    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
        ui.label(text);
    });
}

fn pct_bar(ui: &mut egui::Ui, frac: f64, color: Color32) {
    let (r, _) = ui.allocate_exact_size(vec2(ui.available_width(), 16.0), Sense::hover());
    let p = ui.painter();
    p.rect_filled(r, 0.0, Color32::from_gray(30));
    let w = r.width() * frac.clamp(0.0, 1.0) as f32;
    p.rect_filled(Rect::from_min_size(r.min, vec2(w, r.height())), 0.0, color);
    p.text(r.right_center() - vec2(4.0, 0.0), Align2::RIGHT_CENTER, format!("{:.1} %", frac * 100.0), FontId::proportional(13.0), Color32::WHITE);
}

fn attr_str(a: u32) -> String {
    [(1, 'R'), (2, 'H'), (4, 'S')].iter().filter(|(b, _)| a & b != 0).map(|(_, c)| *c).collect()
}

fn open_in_explorer(p: &std::path::Path) {
    let _ = std::process::Command::new("explorer").arg(format!("/select,{}", p.display())).spawn();
}

impl App {
    /// Filtered + sorted File View rows.
    fn compute_matches(&self) -> Vec<u32> {
        let Some(t) = &self.tree else { return Vec::new() };
        let pat = self.filter.trim();
        let mut v: Vec<u32> = t.all_files().into_iter().filter(|&i| wiz::name_matches(pat, &t.nodes[i as usize].name)).collect();
        let n = &t.nodes;
        match self.fsort {
            FSort::Size => v.sort_unstable_by(|a, b| n[*b as usize].size.cmp(&n[*a as usize].size)),
            FSort::Name => v.sort_unstable_by(|a, b| n[*a as usize].name.to_lowercase().cmp(&n[*b as usize].name.to_lowercase())),
            FSort::Modified => v.sort_unstable_by(|a, b| n[*b as usize].mtime.cmp(&n[*a as usize].mtime)),
        }
        v
    }

    fn do_delete(&mut self, id: u32) {
        let Some(t) = &mut self.tree else { return };
        let path = t.path_of(id).display().to_string();
        match sys::recycle(&path) {
            Ok(()) => {
                let size = t.nodes[id as usize].size;
                t.remove(id);
                self.status = format!("Moved to Recycle Bin: {path} ({})", human(size));
                if self.selected == Some(id) {
                    self.selected = Some(t.root);
                }
                if self.tm_root.is_some_and(|r| t.is_under(r, id)) {
                    self.tm_root = None;
                }
                self.tm = None;
                self.matches = None;
                self.rebuild_rows();
            }
            Err(e) => self.status = format!("Could not delete {path}: {e}"),
        }
    }
}

impl eframe::App for App {
    fn ui(&mut self, root: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = root.ctx().clone();
        let ctx = &ctx;
        if std::mem::take(&mut self.autoscan) || (ctx.input(|i| i.key_pressed(egui::Key::F5)) && self.scanning.is_none()) {
            self.start_scan(ctx);
        }
        // finished scan?
        if let Some(s) = &self.scanning {
            match s.rx.try_recv() {
                Ok(res) => {
                    self.scanning = None;
                    match res {
                        Ok(t) => {
                            let r = t.root_path.to_string_lossy().into_owned();
                            self.space = sys::disk_space(&r[..r.len().min(3)]);
                            self.expanded = HashSet::from([t.root]);
                            self.selected = Some(t.root);
                            self.tree = Some(t);
                            self.tm = None;
                            self.tm_root = None;
                            self.hl_ext = None;
                            self.matches = None;
                            self.status.clear();
                            self.rebuild_rows();
                        }
                        Err(e) => self.error = Some(e),
                    }
                }
                Err(_) => ctx.request_repaint_after(std::time::Duration::from_millis(100)),
            }
        }

        egui::Panel::top("bar").show(root, |ui| self.top_bar(ui, ctx));

        // status bar: message, else hovered (treemap) or selected path
        egui::Panel::bottom("status").show(root, |ui| {
            let id = self.hovered.or(self.selected);
            let text = if !self.status.is_empty() && self.hovered.is_none() {
                self.status.clone()
            } else {
                self.tree.as_ref().zip(id).map(|(t, i)| t.path_of(i).display().to_string()).unwrap_or_default()
            };
            ui.horizontal_centered(|ui| ui.label(text));
        });

        if self.tree.is_none() {
            egui::CentralPanel::default().show(root, |ui| {
                ui.centered_and_justified(|ui| ui.heading("Pick a drive and hit Scan"));
            });
            return;
        }

        let mut select: Option<u32> = None;
        let mut reveal: Option<u32> = None;
        let mut toggle: Option<u32> = None;
        let mut acts: Vec<Act> = Vec::new();
        let mut new_tm_root: Option<Option<u32>> = None;
        let mut new_hl: Option<Option<u32>> = None;

        // ---- treemap ----
        egui::Panel::bottom("treemap").resizable(true).default_size(520.0).min_size(120.0).show(root, |ui| {
            let t = self.tree.as_ref().unwrap();
            let tm_root = self.tm_root.unwrap_or(t.root);
            ui.horizontal(|ui| {
                if ui.add_enabled(tm_root != t.root, egui::Button::new("^ Up")).clicked() {
                    let p = t.nodes[tm_root as usize].parent;
                    new_tm_root = Some(if p == t.root || p == wiz::NONE { None } else { Some(p) });
                }
                ui.label(format!("{}  ({})", t.path_of(tm_root).display(), human(t.nodes[tm_root as usize].size)));
                if let Some(h) = self.hl_ext {
                    if ui.small_button(format!("x highlight {}", t.exts[h as usize].name)).clicked() {
                        new_hl = Some(None);
                    }
                }
                ui.weak("double-click a block to zoom in");
            });
            let (rect, resp) = ui.allocate_exact_size(ui.available_size(), Sense::click());
            let ppp = ctx.pixels_per_point();
            let (w, h) = ((rect.width() * ppp) as usize, (rect.height() * ppp) as usize);
            if w < 2 || h < 2 {
                return;
            }
            if self.tm.as_ref().is_none_or(|m| m.size != [w, h] || m.root != tm_root || m.hl != self.hl_ext) {
                self.tm = Some(build_treemap(ctx, t, tm_root, self.hl_ext, w, h));
            }
            let tm = self.tm.as_ref().unwrap();
            let painter = ui.painter_at(rect);
            painter.image(tm.tex.id(), rect, Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)), Color32::WHITE);
            let to_pts = |r: Rect| Rect::from_min_max(rect.min + r.min.to_vec2() / ppp, rect.min + r.max.to_vec2() / ppp);
            for (r, text, is_dir) in &tm.labels {
                let pr = to_pts(*r);
                let color = if *is_dir { Color32::from_gray(230) } else { Color32::BLACK };
                painter.with_clip_rect(pr.intersect(rect)).text(pr.min + vec2(3.0, 0.0), Align2::LEFT_TOP, text, FontId::proportional(10.0), color);
            }
            // hover: deepest rect under the pointer (children come after parents in `hits`)
            self.hovered = resp.hover_pos().and_then(|p| {
                let q = ((p - rect.min) * ppp).to_pos2();
                tm.hits.iter().rev().find(|(r, _)| r.contains(q)).map(|h| h.1)
            });
            if let Some(sel) = self.selected {
                if let Some((r, _)) = tm.hits.iter().find(|h| h.1 == sel) {
                    painter.rect_stroke(to_pts(*r), 0.0, Stroke::new(2.0, Color32::YELLOW), egui::StrokeKind::Inside);
                }
            }
            if let Some(hv) = self.hovered {
                if let Some((r, _)) = tm.hits.iter().rev().find(|h| h.1 == hv) {
                    painter.rect_stroke(to_pts(*r), 0.0, Stroke::new(1.0, Color32::WHITE), egui::StrokeKind::Inside);
                }
                if resp.double_clicked() {
                    // zoom into the folder under the pointer (a file zooms to its folder)
                    let n = &t.nodes[hv as usize];
                    let target = if n.is_dir { hv } else { n.parent };
                    if target != tm_root && target != wiz::NONE {
                        new_tm_root = Some(if target == t.root { None } else { Some(target) });
                    }
                } else if resp.clicked() {
                    reveal = Some(hv);
                }
                resp.context_menu(|ui| item_menu(ui, t, hv, &mut acts));
                let n = &t.nodes[hv as usize];
                resp.on_hover_text_at_pointer(format!("{}\n{}  ({} allocated)", t.path_of(hv).display(), human(n.size), human(n.alloc)));
            }
        });

        // ---- file types ----
        egui::Panel::right("exts").resizable(true).default_size(560.0).show(root, |ui| {
            let t = self.tree.as_ref().unwrap();
            let total = t.nodes[t.root as usize].size.max(1);
            TableBuilder::new(ui)
                .striped(true)
                .resizable(true)
                .sense(Sense::click())
                .cell_layout(Layout::left_to_right(Align::Center))
                .column(Column::initial(120.0).clip(true))
                .column(Column::initial(90.0))
                .column(Column::initial(85.0))
                .column(Column::initial(85.0))
                .column(Column::remainder())
                .header(22.0, |mut hd| {
                    for (i, h) in ["Extension", "Percent", "Size", "Allocated", "Files"].iter().enumerate() {
                        hd.col(|ui| {
                            if i == 0 { ui.strong(*h); } else { right_label(ui, egui::RichText::new(*h).strong()); }
                        });
                    }
                })
                .body(|body| {
                    body.rows(20.0, t.exts.len(), |mut row| {
                        let i = row.index();
                        let e = &t.exts[i];
                        row.set_selected(self.hl_ext == Some(i as u32));
                        row.col(|ui| {
                            let (r, _) = ui.allocate_exact_size(vec2(12.0, 14.0), Sense::hover());
                            ui.painter().rect_filled(r, 1.0, ext_color(i as u32));
                            ui.add(egui::Label::new(&e.name).selectable(false));
                        });
                        row.col(|ui| pct_bar(ui, e.size as f64 / total as f64, BAR));
                        row.col(|ui| right_label(ui, human(e.size)));
                        row.col(|ui| right_label(ui, human(e.alloc)));
                        row.col(|ui| right_label(ui, e.files.to_string()));
                        if row.response().clicked() {
                            // click a type: highlight it in the treemap; click again to clear
                            new_hl = Some(if self.hl_ext == Some(i as u32) { None } else { Some(i as u32) });
                        }
                    });
                });
        });

        // ---- tree view / file view ----
        egui::CentralPanel::default().show(root, |ui| {
            ui.horizontal(|ui| {
                ui.selectable_value(&mut self.tab, Tab::Tree, "Tree View");
                ui.selectable_value(&mut self.tab, Tab::Files, "File View");
            });
            if self.tab == Tab::Files {
                ui.horizontal(|ui| {
                    ui.label("Search:");
                    let r = ui.add(egui::TextEdit::singleline(&mut self.filter).desired_width(260.0).hint_text("name, or wildcard like *.mp4"));
                    if r.changed() {
                        self.matches = None;
                    }
                    for (s, label) in [(FSort::Size, "Size"), (FSort::Name, "Name"), (FSort::Modified, "Modified")] {
                        if ui.selectable_label(self.fsort == s, format!("Sort: {label}")).clicked() && self.fsort != s {
                            self.fsort = s;
                            self.matches = None;
                        }
                    }
                });
                if self.matches.is_none() {
                    self.matches = Some(self.compute_matches());
                }
                let t = self.tree.as_ref().unwrap();
                let m = self.matches.as_ref().unwrap();
                let total: u64 = m.iter().map(|&i| t.nodes[i as usize].size).sum();
                ui.label(format!("{} files  {}", m.len(), human(total)));
                TableBuilder::new(ui)
                    .striped(true)
                    .resizable(true)
                    .sense(Sense::click())
                    .cell_layout(Layout::left_to_right(Align::Center))
                    .column(Column::initial(260.0).clip(true))
                    .column(Column::initial(90.0))
                    .column(Column::initial(90.0))
                    .column(Column::initial(130.0))
                    .column(Column::remainder().clip(true))
                    .header(22.0, |mut hd| {
                        for h in ["Name", "Size", "Allocated", "Modified", "Folder"] {
                            hd.col(|ui| { ui.strong(h); });
                        }
                    })
                    .body(|body| {
                        body.rows(20.0, m.len(), |mut row| {
                            let id = m[row.index()];
                            let n = &t.nodes[id as usize];
                            row.set_selected(self.selected == Some(id));
                            row.col(|ui| {
                                let (r, _) = ui.allocate_exact_size(vec2(10.0, 12.0), Sense::hover());
                                ui.painter().rect_filled(r, 1.0, ext_color(n.ext));
                                ui.add(egui::Label::new(&*n.name).selectable(false));
                            });
                            row.col(|ui| right_label(ui, human(n.size)));
                            row.col(|ui| right_label(ui, human(n.alloc)));
                            row.col(|ui| { ui.label(sys::fmt_time(n.mtime)); });
                            row.col(|ui| { ui.label(t.path_of(n.parent).display().to_string()); });
                            let resp = row.response();
                            if resp.clicked() {
                                select = Some(id);
                            }
                            if resp.double_clicked() {
                                reveal = Some(id);
                            }
                            resp.context_menu(|ui| item_menu(ui, t, id, &mut acts));
                        });
                    });
                return;
            }
            let t = self.tree.as_ref().unwrap();
            let mut tb = TableBuilder::new(ui)
                .striped(true)
                .resizable(true)
                .sense(Sense::click())
                .cell_layout(Layout::left_to_right(Align::Center))
                .column(Column::initial(330.0).at_least(120.0).clip(true))
                .column(Column::initial(95.0))
                .column(Column::initial(85.0))
                .column(Column::initial(85.0))
                .column(Column::initial(80.0))
                .column(Column::initial(80.0))
                .column(Column::initial(75.0))
                .column(Column::initial(125.0))
                .column(Column::remainder());
            if let Some(r) = self.scroll_to.take() {
                tb = tb.scroll_to_row(r, Some(Align::Center));
            }
            tb.header(22.0, |mut hd| {
                for (i, h) in ["Folder", "% of Parent", "Allocated", "Size", "Items", "Files", "Folders", "Modified", "Attributes"].iter().enumerate() {
                    hd.col(|ui| {
                        if i == 0 || i >= 7 { ui.strong(*h); } else { right_label(ui, egui::RichText::new(*h).strong()); }
                    });
                }
            })
            .body(|body| {
                body.rows(20.0, self.rows.len(), |mut row| {
                    let (id, depth) = self.rows[row.index()];
                    let n = &t.nodes[id as usize];
                    let is_root = id == t.root;
                    row.set_selected(self.selected == Some(id));
                    row.col(|ui| {
                        ui.add_space(depth as f32 * 16.0);
                        let (r, resp) = ui.allocate_exact_size(vec2(14.0, 14.0), Sense::click());
                        if n.is_dir && !n.kids.is_empty() {
                            let c = r.center();
                            let pts = if self.expanded.contains(&id) {
                                vec![c + vec2(-4.0, -2.0), c + vec2(4.0, -2.0), c + vec2(0.0, 3.0)]
                            } else {
                                vec![c + vec2(-2.0, -4.0), c + vec2(3.0, 0.0), c + vec2(-2.0, 4.0)]
                            };
                            ui.painter().add(Shape::convex_polygon(pts, Color32::from_gray(190), Stroke::NONE));
                            if resp.clicked() {
                                toggle = Some(id);
                            }
                        }
                        let (ir, _) = ui.allocate_exact_size(vec2(16.0, 12.0), Sense::hover());
                        if n.is_dir {
                            ui.painter().rect_filled(ir, 1.0, FOLDER_YELLOW);
                        } else {
                            ui.painter().rect_filled(ir.shrink2(vec2(3.0, 0.0)), 1.0, ext_color(n.ext));
                        }
                        let name = if is_root { t.root_path.display().to_string() } else { n.name.to_string() };
                        let hidden = n.attrs & 2 != 0;
                        ui.add(egui::Label::new(if hidden { egui::RichText::new(name).weak() } else { egui::RichText::new(name) }).selectable(false));
                    });
                    let parent_size = if is_root { n.size } else { t.nodes[n.parent as usize].size };
                    row.col(|ui| pct_bar(ui, if parent_size == 0 { 0.0 } else { n.size as f64 / parent_size as f64 }, BAR));
                    row.col(|ui| right_label(ui, human(n.alloc)));
                    row.col(|ui| right_label(ui, human(n.size)));
                    if n.is_dir {
                        row.col(|ui| right_label(ui, (n.files as u64 + n.folders as u64).to_string()));
                        row.col(|ui| right_label(ui, n.files.to_string()));
                        row.col(|ui| right_label(ui, n.folders.to_string()));
                    } else {
                        for _ in 0..3 {
                            row.col(|_| {});
                        }
                    }
                    row.col(|ui| { ui.label(sys::fmt_time(n.mtime)); });
                    row.col(|ui| { ui.label(attr_str(n.attrs)); });
                    let resp = row.response();
                    if resp.clicked() {
                        select = Some(id);
                    }
                    if resp.double_clicked() && n.is_dir {
                        toggle = Some(id);
                    }
                    resp.context_menu(|ui| item_menu(ui, t, id, &mut acts));
                });
            });
        });

        // ---- delete confirmation ----
        if let Some(id) = self.pending_delete {
            let t = self.tree.as_ref().unwrap();
            let (path, size) = (t.path_of(id).display().to_string(), human(t.nodes[id as usize].size));
            let mut answer = None;
            egui::Window::new("Delete?")
                .collapsible(false)
                .resizable(false)
                .anchor(Align2::CENTER_CENTER, [0.0, 0.0])
                .show(ctx, |ui| {
                    ui.label(format!("Move to the Recycle Bin?\n\n{path}\n{size}"));
                    ui.weak("If it is too big for the Recycle Bin, Windows asks before deleting it for good.");
                    ui.horizontal(|ui| {
                        if ui.button("Move to Recycle Bin").clicked() {
                            answer = Some(true);
                        }
                        if ui.button("Cancel").clicked() {
                            answer = Some(false);
                        }
                    });
                });
            if let Some(yes) = answer {
                self.pending_delete = None;
                if yes {
                    self.do_delete(id);
                }
            }
        }

        for a in acts {
            match a {
                Act::Delete(id) => self.pending_delete = Some(id),
                Act::Zoom(id) => {
                    let root = self.tree.as_ref().map(|t| t.root);
                    new_tm_root = Some(if Some(id) == root { None } else { Some(id) });
                }
            }
        }
        if let Some(r) = new_tm_root {
            self.tm_root = r;
        }
        if let Some(h) = new_hl {
            self.hl_ext = h;
        }
        if let Some(id) = toggle {
            if !self.expanded.remove(&id) {
                self.expanded.insert(id);
            }
            self.rebuild_rows();
        }
        if let Some(id) = select {
            self.selected = Some(id);
        }
        if let Some(id) = reveal {
            self.reveal(id);
        }
    }
}

fn main() -> eframe::Result {
    // join args so an unquoted path with spaces (C:\Program Files) still works
    let arg = std::env::args().skip(1).collect::<Vec<_>>().join(" ");
    // MFT read needs admin: relaunch elevated (one UAC prompt). If declined, run anyway with the slower walk.
    if !sys::is_admin() && std::env::var_os("WIZ_NO_ELEVATE").is_none() {
        let a = arg.trim().trim_end_matches('\\');
        if sys::relaunch_admin(&if a.is_empty() { String::new() } else { format!("\"{a}\"") }) {
            return Ok(());
        }
    }
    init_pool();
    let autoscan = !arg.is_empty();
    let input = if autoscan { arg } else { "C:\\".into() };
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default().with_inner_size([1600.0, 1000.0]).with_title("wiz"),
        ..Default::default()
    };
    eframe::run_native(
        "wiz",
        options,
        Box::new(move |_cc| {
            Ok(Box::new(App {
                input,
                drives: sys::drives(),
                admin: sys::is_admin(),
                tree: None,
                scanning: None,
                expanded: HashSet::new(),
                rows: Vec::new(),
                selected: None,
                scroll_to: None,
                tm: None,
                hovered: None,
                space: None,
                error: None,
                autoscan,
                tab: Tab::Tree,
                tm_root: None,
                hl_ext: None,
                pending_delete: None,
                filter: String::new(),
                fsort: FSort::Size,
                matches: None,
                status: String::new(),
            }))
        }),
    )
}