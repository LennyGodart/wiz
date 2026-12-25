//! Reiter „Aufräumen“: bekannte Platzfresser und doppelte Dateien zum Ankreuzen. Berechnet wird erst,
//! wenn ihn jemand öffnet, und beim Schließen ist alles weg.
use super::*;
use parts::{tick, Tick};
use wiz::clean::{Group, How};
use wiz::twins::{self, Found, Search};

const TALL: f32 = 38.0;
const TWINS: &str = "Doppelte Dateien";

/// Was aufgeklappt ist; Gruppen am Namen, gleiche Dateien an der ersten.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum Fold {
    Group(&'static str),
    Set(u32),
}

#[derive(Clone, Copy)]
enum Line {
    Group(usize),
    /// (Gruppe, Knoten)
    Item(usize, u32),
    Twins,
    Set(usize),
    Copy(u32),
}

/// Was ein Klick in der Liste auslöst.
enum Do {
    Fold(Fold),
    Mark(Line, bool),
    Find,
    Stop,
    Windows,
}

#[derive(Default)]
pub struct Tidy {
    groups: Option<Vec<Group>>,
    found: Option<Found>,
    job: Option<(Arc<Progress>, Receiver<Result<Found, String>>)>,
    open: HashSet<Fold>,
    marks: HashSet<u32>,
}

impl Drop for Tidy {
    fn drop(&mut self) {
        self.halt();
    }
}

fn now() -> u32 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs() as u32)
}

impl Tidy {
    pub fn busy(&self) -> bool {
        self.job.is_some()
    }

    fn halt(&mut self) {
        if let Some((prog, _)) = self.job.take() {
            prog.stop.store(true, Relaxed);
        }
    }

    /// Anderes Laufwerk oder neue Nummern: nichts davon gilt mehr.
    pub fn reset(&mut self) {
        self.halt();
        (self.groups, self.found) = (None, None);
        self.marks.clear();
    }

    /// Der Baum ist derselbe, aber einzelnes darin hat sich geändert.
    pub fn refresh(&mut self, t: &Tree) {
        self.groups = None;
        self.marks.retain(|&i| t.exists(i));
        if let Some(f) = &mut self.found {
            f.sets.iter_mut().for_each(|s| s.files.retain(|f| t.exists(f.0) && t.nodes[f.0 as usize].size == s.size && t.mtime(f.0) == f.1));
            f.sets.retain(|s| s.files.len() > 1);
        }
    }

    pub fn clear_marks(&mut self) {
        self.marks.clear();
    }

    /// Ergebnis der Suche abholen. Liefert eine Meldung, wenn etwas schiefging.
    pub fn poll(&mut self, t: Option<&Tree>) -> Option<String> {
        let res = self.job.as_ref()?.1.try_recv().ok()?;
        self.job = None;
        match res {
            Ok(f) => {
                self.found = Some(f);
                self.open.insert(Fold::Group(TWINS));
                // inzwischen kann neu gescannt worden sein
                if let Some(t) = t {
                    self.refresh(t);
                }
                None
            }
            Err(e) => Some(e),
        }
    }

    fn find(&mut self, t: &Tree, ctx: &egui::Context) {
        self.halt();
        self.found = None;
        let (prog, (tx, rx), ctx) = (Arc::new(Progress::default()), channel(), ctx.clone());
        let (search, p) = (Search::new(t, t.root, now()), prog.clone());
        std::thread::spawn(move || {
            let _ = tx.send(search.run(&p));
            ctx.request_repaint();
        });
        self.job = Some((prog, rx));
    }

    fn sets(&self) -> &[twins::Set] {
        self.found.as_ref().map_or(&[], |f| &f.sets)
    }

    fn lines(&self) -> Vec<Line> {
        let mut out = Vec::new();
        for (i, g) in self.groups.iter().flatten().enumerate() {
            out.push(Line::Group(i));
            if self.open.contains(&Fold::Group(g.name)) {
                out.extend(g.ids.iter().map(|&id| Line::Item(i, id)));
            }
        }
        out.push(Line::Twins);
        if self.open.contains(&Fold::Group(TWINS)) {
            for (i, s) in self.sets().iter().enumerate() {
                out.push(Line::Set(i));
                if self.open.contains(&Fold::Set(s.files[0].0)) {
                    out.extend(s.files.iter().map(|f| Line::Copy(f.0)));
                }
            }
        }
        out
    }

    /// Ankreuzen, was zu dieser Zeile gehört. Von gleichen Dateien bleibt immer eine frei.
    fn mark(&mut self, l: Line, on: bool) {
        let ids: Vec<u32> = match l {
            Line::Group(g) => self.groups.as_ref().map_or(vec![], |all| all[g].ids.clone()),
            Line::Item(_, id) | Line::Copy(id) => vec![id],
            // nicht alle auf einmal: Kopien in Projekten und Spielen sind oft Absicht
            Line::Twins => vec![],
            Line::Set(s) => self.sets()[s].files[on as usize..].iter().map(|f| f.0).collect(),
        };
        for &i in &ids {
            if on { self.marks.insert(i) } else { self.marks.remove(&i) };
        }
        if on {
            let full: Vec<u32> = self.sets().iter().filter(|s| s.files.iter().all(|f| self.marks.contains(&f.0))).map(|s| s.files[0].0).collect();
            for i in full {
                self.marks.remove(&i);
            }
        }
    }

    fn state(&self, ids: impl Iterator<Item = u32>, spare: usize) -> Tick {
        let (mut n, mut on) = (0, 0);
        for i in ids {
            n += 1;
            on += self.marks.contains(&i) as usize;
        }
        if on == 0 { Tick::Off } else if on + spare >= n { Tick::On } else { Tick::Some }
    }

    /// Angekreuztes ohne das, was ohnehin mit einem angekreuzten Ordner verschwindet.
    pub fn chosen(&self, t: &Tree) -> Vec<u32> {
        let covered = |i: u32| {
            let mut up = i;
            while up != t.root {
                up = t.nodes[up as usize].parent;
                if self.marks.contains(&up) {
                    return true;
                }
            }
            false
        };
        let mut v: Vec<u32> = self.marks.iter().copied().filter(|&i| t.exists(i) && !covered(i)).collect();
        // Liegt die letzte Kopie in einem Ordner, der auch weg soll, bleibt die angekreuzte
        for s in self.sets() {
            let gone = |i: u32| self.marks.contains(&i) || covered(i);
            if s.files.iter().all(|f| gone(f.0)) {
                v.retain(|i| s.files.iter().all(|f| f.0 != *i));
            }
        }
        v.sort_by_key(|&i| (std::cmp::Reverse(t.alloc(i)), i));
        v
    }

    /// Nur den Inhalt löschen? So bleiben Ordner, die Programme fest erwarten.
    pub fn inside(&self, id: u32) -> bool {
        self.groups.iter().flatten().any(|g| g.how == How::Empty && g.ids.contains(&id))
    }

    /// Zu einer doppelten Datei eine, die bleibt: (Größe, Änderung, Knoten der anderen, deren Änderung)
    pub fn other(&self, id: u32, gone: &[u32]) -> Option<(u64, u32, u32, u32)> {
        let s = self.sets().iter().find(|s| s.files.iter().any(|f| f.0 == id))?;
        let me = s.files.iter().find(|f| f.0 == id)?;
        let keep = s.files.iter().find(|f| !gone.contains(&f.0))?;
        Some((s.size, me.1, keep.0, keep.1))
    }
}

/// Eine Zeile, fertig zum Zeichnen.
struct View {
    key: egui::Id,
    level: f32,
    name: String,
    below: String,
    size: Option<u64>,
    side: String,
    tick: Option<Tick>,
    fold: Option<Fold>,
    id: Option<u32>,
}

impl App {
    /// Alter Ort und Löschdatum von etwas im Papierkorb, gemerkt bis zum nächsten Scan.
    pub fn origin(&self, t: &Tree, id: u32) -> Option<(String, u32)> {
        self.origins.borrow_mut().entry(id).or_insert_with(|| clean::origin(t, id)).clone()
    }

    fn view(&self, t: &Tree, l: Line) -> View {
        let y = &self.tidy;
        let key = egui::Id::unique("zeile");
        let entries = |n: usize| if n == 1 { "1 Eintrag".to_owned() } else { format!("{} Einträge", num(n as u64)) };
        let date = |id: u32| sys::fmt_time(t.mtime(id)).get(..10).unwrap_or("").to_owned();
        match l {
            Line::Group(i) => {
                let g = &y.groups.as_ref().unwrap()[i];
                let tick = (g.how != How::Windows).then(|| y.state(g.ids.iter().copied(), 0));
                View { key: key.with(g.name), level: 0.0, name: g.name.into(), below: g.hint.into(), size: Some(g.sum), side: entries(g.ids.len()), tick, fold: Some(Fold::Group(g.name)), id: None }
            }
            Line::Item(g, id) => {
                let g = &y.groups.as_ref().unwrap()[g];
                let tick = (g.how != How::Windows).then(|| y.state([id].into_iter(), 0));
                let up = t.nodes[id as usize].parent;
                let (mut name, mut below, mut side) = (t.name(id).to_owned(), t.label(up), date(id));
                if g.name.ends_with("in Projekten") {
                    // sonst hießen alle Zeilen „target“
                    name = format!("{}{}{name}", t.name(up), std::path::MAIN_SEPARATOR);
                } else if let Some((path, when)) = self.origin(t, id) {
                    let (folder, file) = path.rsplit_once('\\').unwrap_or(("", &path));
                    (name, below, side) = (file.into(), folder.into(), sys::fmt_time(when).get(..10).unwrap_or("").into());
                }
                View { key: key.with(id), level: 1.0, name, below, size: Some(t.alloc(id)), side, tick, fold: None, id: Some(id) }
            }
            Line::Twins => {
                let sets = y.sets();
                let (size, side) = if sets.is_empty() { (None, String::new()) } else { (Some(sets.iter().map(|s| s.spare()).sum()), entries(sets.len())) };
                let below = match (&y.job, &y.found) {
                    (Some((p, _)), _) => match (p.step.load(Relaxed), p.done.load(Relaxed), p.total.load(Relaxed)) {
                        (0, done, all) => format!("{} von {} gleich großen Dateien angesehen", num(done), num(all)),
                        (_, done, all) => format!("{} von {} verglichen", bytes(done), bytes(all)),
                    },
                    (_, Some(f)) => {
                        let skipped = if f.skipped > 0 { format!(". {} nicht lesbar", num(f.skipped)) } else { String::new() };
                        if sets.is_empty() { format!("Keine gefunden{skipped}") } else { format!("Genau gleicher Inhalt. In Projekten sind Kopien oft Absicht{skipped}") }
                    }
                    _ => "Vergleicht alle Dateien ab 1 MB, ohne Programme und Spiele".into(),
                };
                View { key: key.with(TWINS), level: 0.0, name: TWINS.into(), below, size, side, tick: None, fold: (!sets.is_empty()).then_some(Fold::Group(TWINS)), id: None }
            }
            Line::Set(i) => {
                let s = &y.sets()[i];
                let (first, n) = (s.files[0].0, s.files.len());
                View {
                    key: key.with(("satz", first)),
                    level: 1.0,
                    name: t.name(first).into(),
                    below: format!("{n} mal vorhanden, je {}", bytes(s.size)),
                    size: Some(s.spare()),
                    side: "zu viel".into(),
                    tick: Some(y.state(s.files.iter().map(|f| f.0), 1)),
                    fold: Some(Fold::Set(first)),
                    id: None,
                }
            }
            Line::Copy(id) => View { key: key.with(("kopie", id)), level: 2.0, name: t.name(id).into(), below: t.label(t.nodes[id as usize].parent), size: None, side: date(id), tick: Some(y.state([id].into_iter(), 0)), fold: None, id: Some(id) },
        }
    }

    pub fn cleaning(&mut self, ui: &mut Ui, d: &Data, acts: &mut Vec<Act>) {
        let th = self.th;
        let t = &d.tree;
        let all = ui.available_rect_before_wrap();
        if t.is_remote() {
            left(ui, all.min.x + 8.0, all.min.y + 18.0, "Auf Servern zeigt wiz nur an, aufräumen lässt sich dort nichts", font(13.0), th.soft, all.width() - 16.0);
            return;
        }
        if self.tidy.groups.is_none() {
            self.tidy.groups = Some(clean::find(t, now()));
        }
        let sum: u64 = self.tidy.groups.iter().flatten().filter(|g| g.how != How::Windows).map(|g| g.sum).sum();
        let head = Rect::from_min_size(all.min, vec2(all.width(), 22.0));
        ui.painter().rect_filled(head, 0, th.raised);
        ui.painter().rect_filled(Rect::from_min_max(pos2(head.min.x, head.max.y - 1.0), head.max), 0, th.edge);
        left(ui, head.min.x + 8.0, head.center().y, &format!("Das kann meistens weg: {}", bytes(sum)), font(12.0), th.text, head.width() - 90.0);
        right(ui, head.max.x - BAR - 8.0, head.center().y, "Größe", font(12.0), th.soft);

        let foot = Rect::from_min_max(pos2(all.min.x, all.max.y - 38.0), all.max);
        let place = Rect::from_min_max(pos2(all.min.x, head.max.y), pos2(all.max.x, foot.min.y));
        let mut list = ui.new_child(egui::UiBuilder::new().id_salt("aufraeumen").max_rect(place).layout(Layout::top_down(Align::Min)));
        list.set_clip_rect(place.intersect(ui.clip_rect()));
        list.spacing_mut().item_spacing.y = 0.0;
        let lines = self.tidy.lines();
        let mut todo = Vec::new();
        Self::scroller("aufraeumen").show_rows(&mut list, TALL, lines.len(), |ui, range| {
            for &l in &lines[range] {
                self.line(ui, d, l, acts, &mut todo);
            }
        });

        ui.painter().rect_filled(foot, 0, th.raised);
        ui.painter().rect_filled(Rect::from_min_size(foot.min, vec2(foot.width(), 1.0)), 0, th.edge);
        let ids = self.tidy.chosen(t);
        let text = if ids.is_empty() { "Ankreuzen, was weg soll".to_owned() } else { format!("{} angekreuzt, {}", num(ids.len() as u64), bytes(ids.iter().map(|&i| t.alloc(i)).sum())) };
        left(ui, foot.min.x + 8.0, foot.center().y, &text, font(13.0), if ids.is_empty() { th.soft } else { th.text }, foot.width() - 140.0);
        let mut c = ui.new_child(egui::UiBuilder::new().id_salt("weg damit").max_rect(foot.shrink2(vec2(6.0, 6.0))).layout(Layout::right_to_left(Align::Center)));
        let off = ids.is_empty() || self.bin.is_some() || self.run.is_some();
        if (Button { icon: Sign::Trash, text: "Löschen …", min: 110.0, off, ..Default::default() }).show(&mut c, &th).clicked() {
            acts.push(Act::Ask(Ask { ids, forever: true, tidy: true }));
        }

        for x in todo {
            match x {
                Do::Fold(f) => {
                    if !self.tidy.open.remove(&f) {
                        self.tidy.open.insert(f);
                    }
                }
                Do::Mark(l, on) => self.tidy.mark(l, on),
                Do::Find => self.tidy.find(t, ui.ctx()),
                Do::Stop => self.tidy.halt(),
                Do::Windows => sys::open("ms-settings:storagesense"),
            }
            ui.ctx().request_repaint();
        }
        if self.tidy.busy() {
            ui.ctx().request_repaint_after(std::time::Duration::from_millis(100));
        }
    }

    fn line(&self, ui: &mut Ui, d: &Data, l: Line, acts: &mut Vec<Act>, todo: &mut Vec<Do>) {
        let (th, t) = (self.th, &d.tree);
        let v = self.view(t, l);
        let (r, _) = ui.allocate_exact_size(vec2(ui.available_width(), TALL), Sense::hover());
        let resp = ui.interact(r, v.key, Sense::click());
        resp.widget_info(|| egui::WidgetInfo::selected(egui::Role::CheckBox, true, matches!(v.tick, Some(Tick::On)), &v.name));
        let on = v.id.is_some() && v.id == self.sel;
        let [text, _, mute] = self.row_back(ui, r, &resp, on);
        let (y1, y2) = (r.min.y + 12.0, r.min.y + 27.0);
        let mut x = r.min.x + 14.0 + v.level * 20.0;
        if let Some(f) = v.fold {
            Sign::knob(ui.painter(), pos2(x, y1), &th, self.tidy.open.contains(&f));
        }
        x += 20.0;
        let box_at = pos2(x, y1);
        if let Some(s) = v.tick {
            tick(ui, &th, box_at, s);
        }
        x += 20.0;
        if let Some(id) = v.id {
            if t.is_dir(id) {
                Sign::Folder.paint(ui.painter(), pos2(x, y1), 15.0, th.folder);
            } else {
                let k = d.kinds.get(t.nodes[id as usize].ext as usize).copied().unwrap_or(OTHER);
                chip(ui, x, y1, KINDS[k as usize].1);
            }
            x += 13.0;
        } else {
            x -= 7.0;
        }

        // Knopf in der Zeile, wo es etwas zu starten gibt
        let mut end = r.max.x - 8.0;
        let button = match l {
            Line::Twins if self.tidy.busy() => Some((Button { icon: Sign::Stop, ink: Some(th.danger), text: "Stoppen", min: 100.0, ..Default::default() }, Do::Stop)),
            Line::Twins if self.tidy.found.is_none() => Some((Button { icon: Sign::Search, text: "Suchen", min: 100.0, off: self.run.is_some(), ..Default::default() }, Do::Find)),
            Line::Twins => Some((Button { icon: Sign::Rescan, ink: Some(th.accent), hint: "Noch einmal suchen", off: self.run.is_some(), ..Default::default() }, Do::Find)),
            Line::Group(g) if cfg!(windows) && self.tidy.groups.as_ref().unwrap()[g].how == How::Windows => Some((Button { icon: Sign::Open, hint: "Speicher-Einstellungen von Windows öffnen", ..Default::default() }, Do::Windows)),
            _ => None,
        };
        let mut wide = 72.0;
        if let Some((b, a)) = button {
            let place = Rect::from_min_max(pos2(r.max.x - 190.0, r.min.y), pos2(end, r.max.y));
            let mut c = ui.new_child(egui::UiBuilder::new().id_salt(v.key.with("knopf")).max_rect(place).layout(Layout::right_to_left(Align::Center)));
            let b = b.show(&mut c, &th);
            end = b.rect.min.x - 8.0;
            wide = if v.size.is_some() { 72.0 } else { 0.0 };
            if b.clicked() {
                todo.push(a);
            }
        }
        if let Some(s) = v.size {
            right(ui, end, y1, &bytes(s), font(13.0), text);
        }
        right(ui, end, if v.size.is_some() { y2 } else { y1 }, &v.side, font(if v.size.is_some() { 11.0 } else { 12.0 }), mute);
        let room = end - wide - x - 8.0;
        left(ui, x, y1, &v.name, if v.level == 0.0 { strong(13.0) } else { font(13.0) }, text, room);
        let cut = fit(ui, &v.below, font(11.0), mute, room).elided;
        left(ui, x, y2, &v.below, font(11.0), mute, room);
        if let (Line::Twins, Some((p, _))) = (l, &self.tidy.job) {
            // zwei Schritte auf einem Balken, damit er nicht zurückspringt
            let part = p.done.load(Relaxed) as f32 / p.total.load(Relaxed).max(1) as f32;
            let share = Some(if p.step.load(Relaxed) == 0 { part * 0.4 } else { 0.4 + part * 0.6 });
            progress(ui, &th, Rect::from_min_max(pos2(x + 130.0, r.min.y + 4.0), pos2(end, y1 + 7.0)), share);
        }
        focus_ring(ui, &th, &resp);

        if resp.clicked() {
            let near = resp.interact_pointer_pos().is_some_and(|q| (q.x - box_at.x).abs() < 11.0);
            match (v.tick, v.fold, v.id) {
                (Some(s), ..) if near => todo.push(Do::Mark(l, s != Tick::On)),
                (_, Some(f), _) => todo.push(Do::Fold(f)),
                (.., Some(id)) => acts.push(Act::Pick(id)),
                _ => {}
            }
        }
        if let Some(id) = v.id {
            if resp.double_clicked() {
                acts.push(Act::Explorer(id));
            }
            resp.context_menu(|ui| menu(ui, &th, t, id, acts));
        } else if cut {
            resp.on_hover_text(&v.below);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::{finish_delete, Stage};
    use super::*;

    fn click(s: &mut Stage, key: impl egui::AsIdSalt, x: f32) {
        s.time += 2.0;
        let r = s.ctx.read_response(egui::Id::unique("zeile").with(key)).expect("Zeile fehlt").rect;
        s.click(pos2(r.min.x + x, r.min.y + 12.0), 1);
        s.step(vec![]);
    }

    #[test]
    fn ankreuzen_und_loeschen() {
        const LIBS: &str = "Bibliotheken in Projekten";
        let mut s = Stage::set("aufraeumen", |d| {
            let put = |p: &str, b: Vec<u8>| {
                std::fs::create_dir_all(d.join(p).parent().unwrap()).unwrap();
                std::fs::write(d.join(p), b).unwrap();
            };
            put("web/package.json", vec![1]);
            put("web/package-lock.json", vec![1]);
            put("web/node_modules/x/y.js", vec![1; 3 << 20]);
            put("a/urlaub.mov", vec![5; 2 << 20]);
            put("b/urlaub kopie.mov", vec![5; 2 << 20]);
            put("c/anders.mov", vec![6; 2 << 20]);
        });
        s.app.tab = Tab::Tidy;
        s.step(vec![]);
        let libs = s.id("node_modules");
        // aufklappen, ankreuzen
        click(&mut s, LIBS, 80.0);
        assert!(s.app.tidy.marks.is_empty());
        click(&mut s, libs, 54.0);
        assert_eq!(s.app.tidy.chosen(&s.app.data.as_ref().unwrap().tree), [libs]);
        click(&mut s, LIBS, 34.0);
        assert!(s.app.tidy.marks.is_empty());

        // doppelte suchen
        let d = s.app.data.clone().unwrap();
        let ctx = s.ctx.clone();
        s.app.tidy.find(&d.tree, &ctx);
        drop(d);
        s.settle();
        let (one, two) = (s.id("urlaub.mov"), s.id("urlaub kopie.mov"));
        let mut got: Vec<u32> = s.app.tidy.sets()[0].files.iter().map(|f| f.0).collect();
        let first = got[0];
        got.sort();
        assert_eq!((s.app.tidy.sets().len(), got), (1, vec![one.min(two), one.max(two)]));
        // alle ankreuzen lässt eine frei, auch wenn man die letzte selbst anklickt
        click(&mut s, ("satz", first), 54.0);
        assert!(s.app.tidy.marks.len() == 1 && !s.app.tidy.marks.contains(&first));
        click(&mut s, ("satz", first), 80.0);
        click(&mut s, ("kopie", first), 74.0);
        assert_eq!(s.app.tidy.marks.len(), 1);

        // löschen: erst die Rückfrage, dann Ordner und doppelte Datei zusammen
        click(&mut s, LIBS, 34.0);
        let ids = s.app.tidy.chosen(&s.app.data.as_ref().unwrap().tree);
        assert_eq!(ids.len(), 2);
        s.app.act(&ctx, Act::Ask(Ask { ids: ids.clone(), forever: true, tidy: true }));
        s.step(vec![]);
        s.step(vec![]);
        assert!(s.ctx.memory(|m| m.top_modal_layer().is_some()));
        s.key(K::Enter); // der Fokus liegt auf Abbrechen
        assert!(s.app.ask.is_none() && s.dir.join("web/node_modules").exists());
        s.app.act(&ctx, Act::Delete(Ask { ids, forever: true, tidy: true }));
        finish_delete(&mut s);
        assert!(!s.dir.join("web/node_modules").exists() && s.dir.join("web/package.json").exists());
        assert_eq!(s.dir.join("a/urlaub.mov").exists() as u8 + s.dir.join("b/urlaub kopie.mov").exists() as u8, 1);
        assert!(s.app.tidy.marks.is_empty() && s.app.tidy.sets().is_empty() && s.app.stuck.is_none());
        let t = &s.app.data.as_ref().unwrap().tree;
        assert_eq!(t.dir(t.root).unwrap().files, 4 + 3);
    }

    #[test]
    fn letzte_kopie_bleibt() {
        let mut s = Stage::set("letzte", |d| {
            for p in ["a.mov", "b.mov"] {
                std::fs::write(d.join(p), vec![5; 2 << 20]).unwrap();
            }
        });
        let ctx = s.ctx.clone();
        let d = s.app.data.clone().unwrap();
        s.app.tidy.find(&d.tree, &ctx);
        drop(d);
        s.settle();
        s.app.tidy.mark(Line::Set(0), true);
        let ids = s.app.tidy.chosen(&s.app.data.as_ref().unwrap().tree);
        // Die andere verschwindet, bevor gelöscht wird: dann bleibt die angekreuzte
        let gone = if s.app.data.as_ref().unwrap().tree.name(ids[0]) == "a.mov" { "b.mov" } else { "a.mov" };
        std::fs::remove_file(s.dir.join(gone)).unwrap();
        s.app.act(&ctx, Act::Delete(Ask { ids, forever: true, tidy: true }));
        finish_delete(&mut s);
        assert_eq!(s.dir.join("a.mov").exists() as u8 + s.dir.join("b.mov").exists() as u8, 1);
    }
}
