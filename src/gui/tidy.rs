//! Reiter „Aufräumen“: bekannte Platzfresser und doppelte Dateien zum Ankreuzen. Berechnet wird erst,
//! wenn ihn jemand öffnet, und beim Schließen ist alles weg.
use super::*;
use parts::{tick, Tick};
use wiz::clean::{Group, How};
use wiz::games::{self, Libraries, Steam};
use wiz::pack::{guess, loose, Stock};
use wiz::twins::archive::Archive;
use wiz::twins::{self, Found, Search, Twin};

const TALL: f32 = 38.0;
const TWINS: &str = "Doppelte Dateien";
const ARCHIVES: &str = "Ausgepackte Archive";
const GAMES: &str = "Spiele";
/// So groß muss ein Spiel sein. Zum Packen vorgeschlagen wird, was genauso viel spart, dazu mindestens ein Zwanzigstel.
const GAME: u64 = if cfg!(test) { 1 << 20 } else { games::LEAST };

/// Was aufgeklappt ist; Gruppen am Namen, gleiche Dateien an der ersten.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
enum Fold {
    Group(&'static str),
    Set(u32),
    /// gleiche Ordner, an der Prüfsumme ihrer Nummern
    Folders(u64),
}

#[derive(Clone, Copy)]
enum Line {
    Group(usize),
    /// (Gruppe, Knoten)
    Item(usize, u32),
    Twins,
    /// Ordner mit denselben Dateien
    Folders(usize),
    /// (Zeile `Folders`, der wievielte Ordner)
    Side(usize, usize),
    /// `true`: eingerückt unter `Folders`
    Set(usize, bool),
    Copy(u32, bool),
    Games,
    Game(usize),
}

/// Was ein Klick in der Liste auslöst.
enum Do {
    Fold(Fold),
    Mark(Line, bool),
    Find,
    Stop,
    /// diese Zeile hat jetzt die Tasten; `true`: ausgewählt wird sie schon anderswo
    Here(Line, bool),
    Windows(usize),
    Pack(u32),
    Leave(usize),
}

/// Ein Spiel und was das Packen ungefähr spart, 0 = lohnt nicht.
#[derive(Clone, PartialEq, Debug)]
struct Game {
    id: u32,
    gain: u64,
    steam: Option<Steam>,
}

#[derive(Default)]
pub struct Tidy {
    groups: Option<Vec<Group>>,
    found: Option<Found>,
    /// was sich in `found` zu ganzen Ordnern zusammenfassen lässt
    folders: Vec<twins::Folders>,
    /// diese Ordner und alle übrigen Gruppen, das meiste zuerst
    order: Vec<twins::Row>,
    /// Datei -> Gruppe
    whose: HashMap<u32, usize>,
    job: Option<(Arc<Progress>, Receiver<Result<Found, String>>)>,
    /// was lange niemand gespielt hat, zuerst. Nachgesehen wird im Hintergrund, sobald der Reiter offen ist
    games: Option<Vec<Game>>,
    tasting: Option<(Arc<Progress>, Receiver<Vec<(Game, String, u64)>>)>,
    /// Rückfrage: dieses Spiel deinstallieren? Dazu, was es belegt.
    leave: Option<(Steam, u64)>,
    /// schon geschätzt: Pfad -> (belegt, gespart)
    tasted: HashMap<String, (u64, u64)>,
    open: HashSet<Fold>,
    marks: HashSet<u32>,
    /// Kennung der Zeile, von der aus die Pfeiltasten weitergehen
    at: Option<egui::Id>,
    /// die wievielte das war
    row: usize,
    /// was auf der Karte hell bleibt: die Zeile unter der Maus, sonst alles Angekreuzte
    pub shine: Vec<u32>,
}

impl Drop for Tidy {
    fn drop(&mut self) {
        self.halt();
        self.forget_games();
    }
}

fn now() -> u32 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs() as u32)
}

impl Tidy {
    pub fn busy(&self) -> bool {
        self.job.is_some()
    }

    pub fn asking(&self) -> bool {
        self.leave.is_some()
    }

    /// Gelöscht wird dabei nichts, das übernimmt Steam.
    pub fn ask(&mut self, ctx: &egui::Context, th: &Theme) {
        let Some((g, room)) = &self.leave else { return };
        let mut go = false;
        let body = |ui: &mut Ui| {
            ui.add(egui::Label::new(egui::RichText::new(&g.name).font(strong(13.0))).wrap_mode(egui::TextWrapMode::Wrap));
            ui.label(format!("Macht {} frei. Das Deinstallieren übernimmt Steam, dafür öffnet es sich.", bytes(*room)));
            ui.label(egui::RichText::new("Herunterladen lässt sich das Spiel jederzeit wieder. Spielstände und Mods, die nicht bei Steam gesichert sind, können dabei verloren gehen.").color(th.soft));
        };
        let close = parts::dialog(ctx, th, "Spiel deinstallieren", body, |ui, _| {
            go = (Button { icon: Sign::Trash, text: "Deinstallieren", ..Default::default() }).show(ui, th).clicked();
        });
        if go && !cfg!(test) {
            sys::open(&format!("steam://uninstall/{}", g.app));
        }
        if go || close {
            self.leave = None;
        }
    }

    /// Auf- oder zuklappen.
    fn turn(&mut self, f: Fold) {
        if !self.open.remove(&f) {
            self.open.insert(f);
        }
    }

    fn halt(&mut self) {
        if let Some((prog, _)) = self.job.take() {
            prog.stop.store(true, Relaxed);
        }
    }

    fn forget_games(&mut self) {
        self.games = None;
        if let Some((prog, _)) = self.tasting.take() {
            prog.stop.store(true, Relaxed);
        }
    }

    /// Bei welchen Spielen lohnt sich das Packen? Gelesen werden je Spiel nur ein paar Stücke.
    fn taste(&mut self, d: Arc<Data>, ctx: &egui::Context) {
        if let Some((_, rx)) = &self.tasting {
            if let Some(got) = sent(rx) {
                self.tasting = None;
                let mut all = Vec::new();
                for (g, path, used) in got.unwrap_or_default() {
                    self.tasted.insert(path, (used, g.gain));
                    let gain = if g.gain >= GAME && g.gain * 20 >= used { g.gain } else { 0 };
                    all.push(Game { gain, ..g });
                }
                // die Reihenfolge nach Größe bleibt, wo nichts bekannt ist
                all.sort_by_key(|g| games::order(g.steam.as_ref()));
                self.games = Some(all);
            }
            return;
        }
        if self.games.is_some() {
            return;
        }
        let (prog, (tx, rx), ctx, known) = (Arc::new(Progress::default()), channel(), ctx.clone(), self.tasted.clone());
        let p = prog.clone();
        std::thread::spawn(move || {
            let t = &d.tree;
            let look = |id: u32| {
                let (path, used) = (t.label(id), t.alloc(id));
                let gain = known.get(&path).filter(|k| k.0 == used).map(|k| k.1);
                (id, path, used, gain.ok_or_else(|| if loose(t, id) { Stock::new(t, id) } else { Stock::default() }))
            };
            let all: Vec<_> = games::folders(t, GAME).into_iter().map(look).collect();
            drop(d); // solange ihn jemand hält, wartet das Eintragen von Änderungen
            let mut libs = Libraries::default();
            let taste = |(id, path, used, gain): (u32, String, u64, Result<u64, Stock>)| {
                let gain = match gain {
                    Ok(g) => g,
                    // was direkt in die Grafikkarte lädt, bleibt besser, wie es ist
                    Err(s) if s.direct => 0,
                    Err(s) => guess(&s.plain, 150, &p).ok()?,
                };
                Some((Game { id, gain, steam: libs.find(&path) }, path, used))
            };
            let _ = tx.send(all.into_iter().map_while(taste).collect());
            ctx.request_repaint();
        });
        self.tasting = Some((prog, rx));
    }

    /// Anderes Laufwerk oder neue Nummern: nichts davon gilt mehr.
    pub fn reset(&mut self) {
        self.halt();
        self.forget_games();
        (self.groups, self.found) = (None, None);
        self.arrange(None);
        self.marks.clear();
    }

    pub fn marks(&self) -> &HashSet<u32> {
        &self.marks
    }

    /// Nach einem Rescan: Häkchen nur an dem lassen, was `same` wiedererkennt.
    pub fn keep(&mut self, same: impl Fn(u32) -> bool) {
        self.marks.retain(|&i| same(i));
    }

    /// Häkchen gibt es nur an Zeilen, die in der Liste stehen, und von gleichen Dateien bleibt eine frei.
    fn prune(&mut self) {
        if self.marks.is_empty() {
            return;
        }
        let groups = self.groups.iter().flatten().filter(|g| g.how != How::Windows).flat_map(|g| g.ids.iter().copied());
        let shown: HashSet<u32> = groups.chain(self.sets().iter().flat_map(|s| s.files.iter().map(|f| f.id))).collect();
        self.marks.retain(|i| shown.contains(i));
        self.free_one();
    }

    fn free_one(&mut self) {
        let full: Vec<u32> = self.sets().iter().filter(|s| s.files.iter().all(|f| self.marks.contains(&f.id))).map(|s| s.files[0].id).collect();
        for i in full {
            self.marks.remove(&i);
        }
    }

    /// Wovon es den Inhalt noch einmal gibt: doppelte Dateien und ausgepackte Archive.
    fn spare(&self) -> HashSet<u32> {
        self.whose.keys().copied().chain(self.found.iter().flat_map(|f| f.archives.iter().map(|z| z.file.id))).collect()
    }

    /// Der Baum ist derselbe, aber einzelnes darin hat sich geändert.
    pub fn refresh(&mut self, t: &Tree) {
        let was = self.spare();
        self.groups = None;
        self.forget_games();
        self.marks.retain(|&i| t.exists(i));
        if let Some(f) = &mut self.found {
            f.sets.iter_mut().for_each(|s| s.files.retain(|f| f.here(t, s.size)));
            f.sets.retain(|s| s.files.len() > 1);
            f.archives.retain(|z| z.here(t));
        }
        self.arrange(Some(t));
        // Angekreuzt, weil es das noch einmal gab: Auch wenn es in einer anderen Gruppe steht, gilt der Grund nicht mehr
        let still = self.spare();
        self.marks.retain(|i| !was.contains(i) || still.contains(i));
    }

    /// `found` ist neu oder kleiner geworden.
    fn arrange(&mut self, t: Option<&Tree>) {
        self.folders = t.map_or(vec![], |t| twins::folders(t, self.sets()));
        self.whose = self.sets().iter().enumerate().flat_map(|(i, s)| s.files.iter().map(move |f| (f.id, i))).collect();
        self.order = twins::rows(self.sets(), &self.folders);
    }

    fn fold(&self, i: usize) -> Fold {
        let mut h = std::hash::DefaultHasher::new();
        std::hash::Hash::hash(&self.folders[i].tops, &mut h);
        Fold::Folders(std::hash::Hasher::finish(&h))
    }

    fn ready(&mut self, t: &Tree) -> &[Group] {
        if self.groups.is_none() {
            let mut all = clean::find(t, now());
            let ids: Vec<u32> = self.found.iter().flat_map(|f| f.archives.iter().map(|z| z.file.id)).collect();
            if !ids.is_empty() {
                // gleich über den doppelten Dateien, mit denen sie gesucht wurden
                all.push(Group { name: ARCHIVES, hint: "Der ganze Inhalt liegt unverändert daneben. Selbst gepackte zum Weitergeben behalten", how: How::Delete, sum: ids.iter().map(|&i| t.alloc(i)).sum(), ids, age: 0, young: 0 });
            }
            self.groups = Some(all);
            self.prune();
        }
        self.groups.as_deref().unwrap()
    }

    /// Die Gruppe, in der dieser Eintrag oder ein Ordner darüber steht.
    pub fn group(&mut self, t: &Tree, mut i: u32) -> Option<&'static str> {
        let groups = self.ready(t);
        while i != t.root {
            if let Some(g) = groups.iter().find(|g| g.ids.contains(&i)) {
                return Some(g.name);
            }
            i = t.nodes[i as usize].parent;
        }
        None
    }

    pub fn clear_marks(&mut self) {
        self.marks.clear();
    }

    /// Diese hier sind weg, mitsamt Inhalt.
    pub fn unmark(&mut self, t: &Tree, ids: &[u32]) {
        self.marks.retain(|&m| !t.exists(m) || !ids.iter().any(|&i| t.exists(i) && t.is_under(m, i)));
    }

    /// Steht es in einer der Gruppen oder unter den doppelten Dateien?
    pub fn lists(&self, id: u32) -> bool {
        self.whose.contains_key(&id) || self.groups.iter().flatten().any(|g| g.how != How::Windows && g.ids.contains(&id))
    }

    /// Ergebnis der Suche abholen. Liefert eine Meldung, wenn etwas schiefging.
    pub fn poll(&mut self, t: Option<&Tree>) -> Option<String> {
        let res = sent(&self.job.as_ref()?.1)?;
        self.job = None;
        match res.unwrap_or_else(|| Err("Beim Vergleichen ist etwas schiefgegangen, bitte noch einmal versuchen".into())) {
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
        (self.groups, self.found) = (None, None);
        self.arrange(None);
        self.ready(t);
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
            let set = |i: usize, deep: bool, out: &mut Vec<Line>| {
                let files = &self.sets()[i].files;
                out.push(Line::Set(i, deep));
                if self.open.contains(&Fold::Set(files[0].id)) {
                    out.extend(files.iter().map(|f| Line::Copy(f.id, deep)));
                }
            };
            for &l in &self.order {
                match l {
                    twins::Row::Set(i) => set(i, false, &mut out),
                    twins::Row::Folders(i) => {
                        out.push(Line::Folders(i));
                        if self.open.contains(&self.fold(i)) {
                            let f = &self.folders[i];
                            out.extend((0..f.tops.len()).map(|k| Line::Side(i, k)));
                            f.sets.iter().for_each(|&s| set(s, true, &mut out));
                        }
                    }
                }
            }
        }
        let games = self.games.as_ref().map_or(0, Vec::len);
        if games > 0 {
            out.push(Line::Games);
            if self.open.contains(&Fold::Group(GAMES)) {
                out.extend((0..games).map(Line::Game));
            }
        }
        out
    }

    /// Kennung einer Zeile. Bleibt, wenn sich die Liste ringsum ändert.
    fn key(&self, l: Line) -> egui::Id {
        let key = egui::Id::unique("zeile");
        match l {
            Line::Group(i) => key.with(self.groups.as_ref().unwrap()[i].name),
            Line::Item(_, id) => key.with(id),
            Line::Twins => key.with(TWINS),
            Line::Folders(i) => key.with(self.fold(i)),
            Line::Side(i, k) => key.with((self.fold(i), k)),
            Line::Set(i, _) => key.with(("satz", self.sets()[i].files[0].id)),
            Line::Copy(id, _) => key.with(("kopie", id)),
            Line::Games => key.with(GAMES),
            Line::Game(i) => key.with(("spiel", self.games.as_ref().unwrap()[i].id)),
        }
    }

    /// Der eine Eintrag, für den die Zeile steht.
    fn own(&self, l: Line) -> Option<u32> {
        match l {
            Line::Item(_, id) | Line::Copy(id, _) => Some(id),
            Line::Game(i) => self.games.as_ref().map(|all| all[i].id),
            _ => None,
        }
    }

    /// Ankreuzen, was zu dieser Zeile gehört. Von gleichen Dateien bleibt immer eine frei.
    fn mark(&mut self, l: Line, on: bool) {
        let ids: Vec<u32> = match l {
            Line::Group(g) => self.groups.as_ref().map_or(vec![], |all| if all[g].how == How::Pick { vec![] } else { all[g].ids.clone() }),
            Line::Item(_, id) | Line::Copy(id, _) => vec![id],
            // nicht alle auf einmal: Kopien in Projekten und Spielen sind oft Absicht. Und in welchem Ordner
            // sie bleiben sollen, weiß nur, wer ankreuzt
            Line::Twins | Line::Folders(_) | Line::Games | Line::Game(_) => vec![],
            Line::Side(i, k) => {
                let f = &self.folders[i];
                if on {
                    // die Dateien in diesem Ordner sollen weg, also bleiben sie in einem anderen
                    let other = &f.files[(k == 0) as usize];
                    for (n, &keep) in other.iter().enumerate() {
                        if (0..f.files.len()).all(|x| x == k || self.marks.contains(&f.files[x][n])) {
                            self.marks.remove(&keep);
                        }
                    }
                }
                f.files[k].clone()
            }
            Line::Set(s, _) => self.sets()[s].files[on as usize..].iter().map(|f| f.id).collect(),
        };
        for &i in &ids {
            if on { self.marks.insert(i) } else { self.marks.remove(&i) };
        }
        if on {
            self.free_one();
        }
    }

    /// Alles, was zu dieser Zeile gehört.
    fn under(&self, l: Line) -> Vec<u32> {
        let files = |s: &twins::Set| s.files.iter().map(|f| f.id).collect::<Vec<_>>();
        match l {
            Line::Group(g) => self.groups.as_ref().map_or(vec![], |all| all[g].ids.clone()),
            Line::Item(_, id) | Line::Copy(id, _) => vec![id],
            Line::Twins => self.sets().iter().flat_map(files).collect(),
            Line::Folders(i) => self.folders[i].tops.clone(),
            Line::Side(i, k) => vec![self.folders[i].tops[k]],
            Line::Set(s, _) => files(&self.sets()[s]),
            Line::Games => self.games.iter().flatten().map(|g| g.id).collect(),
            Line::Game(i) => self.games.as_ref().map_or(vec![], |all| vec![all[i].id]),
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
            if s.files.iter().all(|f| gone(f.id)) {
                v.retain(|i| s.files.iter().all(|f| f.id != *i));
            }
        }
        v.sort_by_key(|&i| (std::cmp::Reverse(t.alloc(i)), i));
        v
    }

    /// Nur den Inhalt löschen? So bleiben Ordner, die Programme fest erwarten.
    pub fn inside(&self, id: u32) -> bool {
        self.groups.iter().flatten().any(|g| g.how == How::Empty && g.ids.contains(&id))
    }

    /// Was nur als alt hier steht -> seit wie vielen Tagen
    pub fn aged(&self) -> HashMap<u32, u32> {
        self.groups.iter().flatten().filter(|g| g.age > 0).flat_map(|g| g.ids.iter().map(|&i| (i, g.age))).collect()
    }

    /// Ein ausgepacktes Archiv.
    pub fn archive(&self, id: u32) -> Option<&Archive> {
        self.found.as_ref()?.archives.iter().find(|z| z.file.id == id)
    }

    /// Zu einer doppelten Datei eine, die bleibt, auch wenn `gone` mitsamt Inhalt verschwindet:
    /// (Größe, sie selbst, die andere). Err: Sie wäre die letzte.
    pub fn other(&self, t: &Tree, id: u32, gone: &HashSet<u32>) -> Result<Option<(u64, Twin, Twin)>, ()> {
        let Some(s) = self.whose.get(&id).map(|&i| &self.sets()[i]) else { return Ok(None) };
        let Some(me) = s.files.iter().copied().find(|f| f.id == id) else { return Ok(None) };
        let goes = |mut i: u32| loop {
            if gone.contains(&i) {
                break true;
            }
            if i == t.root {
                break false;
            }
            i = t.nodes[i as usize].parent;
        };
        s.files.iter().find(|f| !goes(f.id)).map(|&keep| Some((s.size, me, keep))).ok_or(())
    }

    /// Sind doppelte Dateien dabei?
    pub fn any_twin(&self, ids: &[u32]) -> bool {
        ids.iter().any(|i| self.whose.contains_key(i))
    }
}

/// Eine Zeile, fertig zum Zeichnen.
struct View {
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
    pub fn title<'a>(&self, t: &'a Tree, id: u32) -> std::borrow::Cow<'a, str> {
        clean::title(t, id, |t, i| self.origin(t, i))
    }

    pub fn origin(&self, t: &Tree, id: u32) -> Option<(String, u32)> {
        self.origins.borrow_mut().entry(id).or_insert_with(|| clean::origin(t, id)).clone()
    }

    fn view(&self, t: &Tree, l: Line) -> View {
        let y = &self.tidy;
        let entries = |n: usize| if n == 1 { "1 Eintrag".to_owned() } else { format!("{} Einträge", num(n as u64)) };
        let date = |id: u32| sys::fmt_time(t.mtime(id)).get(..10).unwrap_or("").to_owned();
        match l {
            Line::Group(i) => {
                let g = &y.groups.as_ref().unwrap()[i];
                let tick = (!matches!(g.how, How::Windows | How::Pick)).then(|| y.state(g.ids.iter().copied(), 0));
                View { level: 0.0, name: g.name.into(), below: g.text(bytes), size: Some(g.sum), side: entries(g.ids.len()), tick, fold: Some(Fold::Group(g.name)), id: None }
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
                View { level: 1.0, name, below, size: Some(t.alloc(id)), side, tick, fold: None, id: Some(id) }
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
                    _ => "Ab 1 MB, dazu schon ausgepackte Archive. Ohne Programme und Spiele".into(),
                };
                View { level: 0.0, name: TWINS.into(), below, size, side, tick: None, fold: (!sets.is_empty()).then_some(Fold::Group(TWINS)), id: None }
            }
            Line::Folders(i) => {
                let f = &y.folders[i];
                let up = |i: u32| t.nodes[i as usize].parent;
                let names: Vec<&str> = f.tops.iter().map(|&i| t.name(i)).collect();
                let name = match names[..] {
                    [a, b] => format!("{a} und {b}"),
                    [a, b, c] => format!("{a}, {b} und {c}"),
                    _ => format!("{}, {} und {} weitere Ordner", names[0], names[1], names.len() - 2),
                };
                let place = if f.tops.iter().all(|&i| up(i) == up(f.tops[0])) { format!(" in {}", t.label(up(f.tops[0]))) } else { String::new() };
                let below = format!("{} gleiche Dateien{place}", num(f.sets.len() as u64));
                View { level: 1.0, name, below, size: Some(f.spare), side: "zu viel".into(), tick: None, fold: Some(y.fold(i)), id: None }
            }
            Line::Side(i, k) => {
                let f = &y.folders[i];
                let (top, list) = (f.tops[k], &f.files[k]);
                View {
                    level: 2.0,
                    name: format!("Die Kopien in {}", t.name(top)),
                    below: t.label(top),
                    size: Some(list.iter().map(|&i| t.alloc(i)).sum()),
                    side: files(list.len() as u64),
                    tick: Some(y.state(list.iter().copied(), 0)),
                    fold: None,
                    id: Some(top),
                }
            }
            Line::Set(i, deep) => {
                let s = &y.sets()[i];
                let (first, n) = (s.files[0].id, s.files.len());
                View {
                    level: 1.0 + deep as u8 as f32,
                    name: t.name(first).into(),
                    below: format!("{n} mal vorhanden, je {}", bytes(s.size)),
                    size: Some(s.spare()),
                    side: "zu viel".into(),
                    tick: Some(y.state(s.files.iter().map(|f| f.id), 1)),
                    fold: Some(Fold::Set(first)),
                    id: None,
                }
            }
            Line::Games => {
                let all = y.games.as_deref().unwrap_or_default();
                let side = if all.len() == 1 { "1 Spiel".to_owned() } else { format!("{} Spiele", all.len()) };
                let gain: u64 = all.iter().map(|g| g.gain).sum();
                let pack = if gain > 0 { format!(". Packen spart etwa {} und löscht nichts", bytes(gain)) } else { String::new() };
                let below = format!("{}{pack}", games::HINT);
                View { level: 0.0, name: GAMES.into(), below, size: Some(all.iter().map(|g| t.alloc(g.id)).sum()), side, tick: None, fold: Some(Fold::Group(GAMES)), id: None }
            }
            Line::Game(i) => {
                let g = &y.games.as_ref().unwrap()[i];
                let below = g.steam.as_ref().map(Steam::last).filter(|l| !l.is_empty()).unwrap_or_else(|| t.label(t.nodes[g.id as usize].parent));
                let name = g.steam.as_ref().map(|s| s.name.clone()).filter(|n| !n.is_empty()).unwrap_or_else(|| t.name(g.id).into());
                let side = if g.gain > 0 { format!("Packen spart {}", bytes(g.gain)) } else { String::new() };
                View { level: 1.0, name, below, size: Some(t.alloc(g.id)), side, tick: None, fold: None, id: Some(g.id) }
            }
            Line::Copy(id, deep) => View { level: 2.0 + deep as u8 as f32, name: t.name(id).into(), below: t.label(t.nodes[id as usize].parent), size: None, side: date(id), tick: Some(y.state([id].into_iter(), 0)), fold: None, id: Some(id) },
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
        self.tidy.ready(t);
        if let Some(d) = self.data.clone() {
            self.tidy.taste(d, ui.ctx());
        }
        let sum = clean::total(self.tidy.groups.iter().flatten());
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
        let (mut todo, mut over) = (Vec::new(), None);
        let at = if std::mem::take(&mut self.scroll) { lines.iter().position(|&l| Some(self.tidy.key(l)) == self.tidy.at) } else { None };
        scrolled(&list, "aufraeumen", TALL, at).show_rows(&mut list, TALL, lines.len(), |ui, range| {
            for &l in &lines[range] {
                if self.line(ui, d, l, acts, &mut todo) {
                    over = Some(l);
                }
            }
        });

        ui.painter().rect_filled(foot, 0, th.raised);
        ui.painter().rect_filled(Rect::from_min_size(foot.min, vec2(foot.width(), 1.0)), 0, th.edge);
        let ids = self.tidy.chosen(t);
        self.tidy.shine = over.map_or_else(|| ids.clone(), |l| self.tidy.under(l));
        let text = if ids.is_empty() { "Ankreuzen, was weg soll".to_owned() } else { format!("{} angekreuzt, {}", num(ids.len() as u64), bytes(ids.iter().map(|&i| t.alloc(i)).sum())) };
        left(ui, foot.min.x + 8.0, foot.center().y, &text, font(13.0), if ids.is_empty() { th.soft } else { th.text }, foot.width() - 140.0);
        let mut c = ui.new_child(egui::UiBuilder::new().id_salt("weg damit").max_rect(foot.shrink2(vec2(6.0, 6.0))).layout(Layout::right_to_left(Align::Center)));
        let off = ids.is_empty() || self.bin.is_some() || self.run.is_some();
        if (Button { icon: Sign::Trash, text: "Löschen …", min: 110.0, off, ..Default::default() }).show(&mut c, &th).clicked() {
            acts.push(Act::Ask(Ask { ids, forever: true, tidy: true }));
        }

        for x in todo {
            match x {
                Do::Fold(f) => self.tidy.turn(f),
                Do::Here(l, true) => self.tidy.at = Some(self.tidy.key(l)),
                Do::Here(l, false) => {
                    self.stand(t, l);
                    self.scroll = false;
                }
                Do::Mark(l, on) => self.tidy.mark(l, on),
                Do::Find => self.tidy.find(t, ui.ctx()),
                Do::Stop => self.tidy.halt(),
                Do::Pack(id) => acts.push(Act::Pack(id)),
                Do::Windows(g) => {
                    let g = &self.tidy.groups.as_ref().unwrap()[g];
                    let own = g.ids.first().and_then(|&i| wiz::known::settings(t, i));
                    sys::open(own.as_ref().map_or("ms-settings:storagesense", |x| &x.1));
                }
                Do::Leave(i) => {
                    let g = &self.tidy.games.as_ref().unwrap()[i];
                    match g.steam.clone() {
                        Some(s) => {
                            let name = if s.name.is_empty() { t.name(g.id).into() } else { s.name };
                            self.tidy.leave = Some((Steam { name, ..s }, t.alloc(g.id)));
                        }
                        None => sys::open("ms-settings:appsfeatures"),
                    }
                }
            }
            ui.ctx().request_repaint();
        }
        if self.tidy.busy() {
            ui.ctx().request_repaint_after(std::time::Duration::from_millis(100));
        }
    }

    /// Die Tasten für diese Liste. `by` Zeilen weiter, falls es eine Taste dafür war.
    pub fn tidy_keys(&mut self, ctx: &egui::Context, t: &Tree, by: Option<isize>, acts: &mut Vec<Act>) {
        if t.is_remote() {
            return;
        }
        self.tidy.ready(t);
        let lines = self.tidy.lines();
        let at = lines.iter().position(|&l| self.tidy.at == Some(self.tidy.key(l)));
        // Dieselbe Datei kann in zwei Gruppen stehen, dann gilt die Zeile, auf der man ist
        let here = at.filter(|&i| self.sel.is_none() || self.tidy.own(lines[i]) == self.sel).or_else(|| lines.iter().position(|&l| self.sel.is_some() && self.tidy.own(l) == self.sel));
        if let Some(by) = by {
            // noch nirgends: oben anfangen. Gibt es die Zeile nicht mehr, geht es an ihrem Platz weiter
            let to = match here.or(at) {
                Some(i) => i.saturating_add_signed(by),
                None => self.tidy.at.map_or(0, |_| self.tidy.row),
            };
            let to = to.min(lines.len() - 1);
            self.tidy.row = to;
            return self.stand(t, lines[to]);
        }
        let Some(i) = here else { return };
        let (l, v) = (lines[i], self.view(t, lines[i]));
        let open = v.fold.is_some_and(|f| self.tidy.open.contains(&f));
        let hit = |k| ctx.input(|i| i.key_pressed(k));
        if hit(egui::Key::Space) {
            if let Some(s) = v.tick {
                self.tidy.mark(l, s != Tick::On);
            }
        } else if hit(egui::Key::Enter) || hit(if open { egui::Key::ArrowLeft } else { egui::Key::ArrowRight }) {
            match (v.fold, v.id) {
                _ if matches!(l, Line::Twins) && self.tidy.found.is_none() => {
                    if hit(egui::Key::Enter) && !self.tidy.busy() && self.run.is_none() {
                        self.tidy.find(t, ctx);
                    }
                }
                (Some(f), _) => self.tidy.turn(f),
                (_, Some(id)) if hit(egui::Key::Enter) => acts.push(Act::Explorer(id)),
                _ => {}
            }
        } else if hit(egui::Key::ArrowLeft) {
            if let Some(&up) = lines[..i].iter().rev().find(|&&x| self.view(t, x).level < v.level) {
                self.stand(t, up);
            }
        }
    }

    /// Auf diese Zeile gehen. Ausgewählt ist dann nur, was dort steht, sonst träfe Entf etwas anderes.
    fn stand(&mut self, t: &Tree, l: Line) {
        self.pick(self.tidy.own(l).filter(|&i| t.exists(i)));
        self.tidy.at = Some(self.tidy.key(l));
        self.scroll = true;
    }

    /// Zeichnet eine Zeile und sagt, ob die Maus darauf steht.
    fn line(&self, ui: &mut Ui, d: &Data, l: Line, acts: &mut Vec<Act>, todo: &mut Vec<Do>) -> bool {
        let (th, t) = (self.th, &d.tree);
        let (v, key) = (self.view(t, l), self.tidy.key(l));
        let (r, _) = ui.allocate_exact_size(vec2(ui.available_width(), TALL), Sense::hover());
        let resp = ui.interact(r, key, Sense::click());
        resp.widget_info(|| egui::WidgetInfo::selected(egui::Role::CheckBox, true, matches!(v.tick, Some(Tick::On)), &v.name));
        let on = self.sel.is_none() && self.tidy.at == Some(key) || v.id.is_some_and(|i| self.is_on(i));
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
        } else if matches!(l, Line::Folders(_)) {
            Sign::Folder.paint(ui.painter(), box_at, 15.0, th.folder);
        }
        x += 20.0;
        if let Some(id) = v.id {
            if t.is_dir(id) {
                Sign::Folder.paint(ui.painter(), pos2(x, y1), 15.0, th.folder);
            } else {
                chip(ui, x, y1, self.color(d, id));
            }
            x += 13.0;
        } else {
            x -= 7.0;
        }

        // Knopf in der Zeile, wo es etwas zu starten gibt
        let mut end = r.max.x - 8.0;
        let one = match l {
            Line::Twins if self.tidy.busy() => Some((Button { icon: Sign::Stop, ink: Some(th.danger), text: "Stoppen", min: 100.0, ..Default::default() }, Do::Stop)),
            Line::Twins if self.tidy.found.is_none() => Some((Button { icon: Sign::Search, text: "Suchen", min: 100.0, off: self.run.is_some(), ..Default::default() }, Do::Find)),
            Line::Twins => Some((Button { icon: Sign::Rescan, ink: Some(th.accent), hint: "Noch einmal suchen", off: self.run.is_some(), ..Default::default() }, Do::Find)),
            Line::Game(i) => {
                let hint = if self.tidy.games.as_ref().unwrap()[i].steam.is_some() { "Mit Steam deinstallieren …" } else { "Installierte Apps in Windows öffnen, dort lässt es sich deinstallieren" };
                Some((Button { icon: Sign::Trash, hint, ..Default::default() }, Do::Leave(i))).filter(|_| cfg!(windows) || hint.starts_with("Mit"))
            }
            Line::Group(g) if cfg!(windows) && self.tidy.groups.as_ref().unwrap()[g].how == How::Windows => Some((Button { text: "Öffnen …", hint: "Passende Einstellung in Windows öffnen", ..Default::default() }, Do::Windows(g))),
            _ => None,
        };
        let two = match l {
            Line::Game(i) => Some(&self.tidy.games.as_ref().unwrap()[i]).filter(|g| g.gain > 0),
            _ => None,
        }
        .map(|g| (Button { icon: Sign::Pack, text: "Packen …", min: 100.0, off: self.moving() || self.run.is_some(), ..Default::default() }, Do::Pack(g.id)));
        let mut wide = 72.0;
        for (n, (b, a)) in [one, two].into_iter().enumerate().filter_map(|(n, b)| Some((n, b?))) {
            let place = Rect::from_min_max(pos2(r.max.x - 190.0, r.min.y), pos2(end, r.max.y));
            let mut c = ui.new_child(egui::UiBuilder::new().id_salt(key.with(("knopf", n))).max_rect(place).layout(Layout::right_to_left(Align::Center)));
            let b = b.show(&mut c, &th);
            end = b.rect.min.x - 8.0;
            wide = if v.size.is_some() { 72.0 } else { 0.0 };
            if b.clicked() {
                todo.push(a);
            }
        }
        if matches!(l, Line::Game(_)) {
            end = r.max.x - 150.0; // die Zahlen stehen untereinander, mit und ohne Knopf
        }
        if let Some(s) = v.size {
            right(ui, end, y1, &bytes(s), font(13.0), text);
        }
        right(ui, end, if v.size.is_some() { y2 } else { y1 }, &v.side, font(if v.size.is_some() { 11.0 } else { 12.0 }), mute);
        let room = end - wide - x - 8.0;
        left(ui, x, y1, &v.name, if v.level == 0.0 { strong(13.0) } else { font(13.0) }, text, room);
        let below = if v.id.is_some() { shorten(ui, &v.below, font(11.0), room) } else { v.below.clone() };
        let cut = below != v.below || fit(ui, &below, font(11.0), mute, room).elided;
        left(ui, x, y2, &below, font(11.0), mute, room);
        if let (Line::Twins, Some((p, _))) = (l, &self.tidy.job) {
            // zwei Schritte auf einem Balken, damit er nicht zurückspringt
            let part = p.done.load(Relaxed) as f32 / p.total.load(Relaxed).max(1) as f32;
            let share = Some(if p.step.load(Relaxed) == 0 { part * 0.4 } else { 0.4 + part * 0.6 });
            progress(ui, &th, Rect::from_min_max(pos2(x + 130.0, r.min.y + 4.0), pos2(end, y1 + 7.0)), share);
        }
        focus_ring(ui, &th, &resp);

        let over = resp.contains_pointer();
        if resp.clicked() {
            // mit Tab hierher und Leertaste ist wie ein Klick ins Kästchen
            let near = resp.interact_pointer_pos().map_or_else(|| ui.input(|i| i.key_pressed(egui::Key::Space)), |q| (q.x - box_at.x).abs() < 11.0);
            let mut picks = false;
            match (v.tick, v.fold, v.id) {
                // die ganze Zeile: Wäre hier der Ordner ausgewählt, nähme Entf auch alles andere darin mit
                (Some(s), ..) if near || matches!(l, Line::Side(..)) => todo.push(Do::Mark(l, s != Tick::On)),
                (_, Some(f), _) => todo.push(Do::Fold(f)),
                (.., Some(id)) => {
                    acts.push(Act::Pick(id));
                    picks = true;
                }
                _ => {}
            }
            todo.push(Do::Here(l, picks));
        }
        if let Some(id) = v.id {
            if resp.double_clicked() {
                acts.push(Act::Explorer(id));
            }
            if matches!(l, Line::Side(..)) {
                resp.on_hover_text(format!("{}\nDoppelklick öffnet den Ordner", v.below));
            } else {
                self.row_menu(&resp, t, id, acts);
            }
        } else if cut {
            resp.on_hover_text(&v.below);
        }
        over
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
        // auf der Karte leuchtet die Zeile unter der Maus, sonst das Angekreuzte
        assert_eq!(s.app.tidy.shine, [libs]);
        let other = s.ctx.read_response(egui::Id::unique("zeile").with(TWINS)).unwrap().rect.center();
        s.step(vec![egui::Event::PointerMoved(other)]);
        s.step(vec![]);
        assert!(s.app.tidy.shine.is_empty(), "noch nichts gesucht");
        s.step(vec![egui::Event::PointerGone]);
        s.step(vec![]);
        assert_eq!(s.app.tidy.shine, [libs]);
        click(&mut s, LIBS, 34.0);
        assert!(s.app.tidy.marks.is_empty());

        // doppelte suchen
        let d = s.app.data.clone().unwrap();
        let ctx = s.ctx.clone();
        s.app.tidy.find(&d.tree, &ctx);
        drop(d);
        s.settle();
        let (one, two) = (s.id("urlaub.mov"), s.id("urlaub kopie.mov"));
        let mut got: Vec<u32> = s.app.tidy.sets()[0].files.iter().map(|f| f.id).collect();
        let first = got[0];
        got.sort();
        assert_eq!((s.app.tidy.sets().len(), got), (1, vec![one.min(two), one.max(two)]));
        // alle ankreuzen lässt eine frei, auch wenn man die letzte selbst anklickt
        click(&mut s, ("satz", first), 54.0);
        assert!(s.app.tidy.marks.len() == 1 && !s.app.tidy.marks.contains(&first));
        click(&mut s, ("satz", first), 80.0);
        click(&mut s, ("kopie", first), 74.0);
        assert_eq!(s.app.tidy.marks.len(), 1);

        // dasselbe nur mit Tasten
        s.app.tidy.marks.clear();
        s.app.tidy.open.clear();
        let on = |s: &Stage, k: egui::Id| s.app.tidy.at == Some(k);
        let row = egui::Id::unique("zeile");
        s.key(K::Home);
        assert!(on(&s, row.with(LIBS)) && s.app.sel.is_none());
        s.key(K::ArrowDown);
        assert!(!on(&s, row.with(libs)), "noch zugeklappt");
        s.key(K::ArrowUp);
        s.key(K::ArrowRight);
        s.key(K::ArrowRight); // schon offen, bleibt offen
        s.key(K::ArrowDown);
        assert!(on(&s, row.with(libs)) && s.app.sel == Some(libs));
        s.key(K::Space);
        assert!(s.app.tidy.marks.contains(&libs));
        s.key(K::ArrowLeft);
        assert!(on(&s, row.with(LIBS)) && s.app.sel.is_none() && s.app.tidy.open.contains(&Fold::Group(LIBS)));
        s.key(K::Space);
        assert!(s.app.tidy.marks.is_empty());
        s.key(K::ArrowLeft);
        assert!(s.app.tidy.open.is_empty());
        // Entf auf einer Überschrift trifft nichts, auch nicht das zuvor Ausgewählte
        s.key(K::Delete);
        assert!(s.app.ask.is_none());
        s.key(K::End);
        s.key(K::Enter);
        assert!(!s.app.tidy.open.is_empty());
        click(&mut s, LIBS, 80.0);
        click(&mut s, libs, 54.0);
        assert!(s.app.sel == Some(libs), "das Kästchen wählt die Zeile auch aus");
        s.app.tidy.marks.clear();
        s.app.tidy.open = [Fold::Group(LIBS), Fold::Group(TWINS)].into();
        s.step(vec![]);
        click(&mut s, ("satz", first), 54.0);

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

    /// Dieselbe Datei in zwei Gruppen: Die Pfeiltasten gehen von der Zeile weiter, auf der man ist. Und Entf hält
    /// sich an das, was die Gruppe verspricht.
    #[test]
    fn dieselbe_datei_in_zwei_gruppen() {
        let mut s = pair("zweimal");
        s.app.tab = Tab::Tidy;
        s.step(vec![]);
        let copies: Vec<u32> = s.app.tidy.sets()[0].files.iter().map(|f| f.id).collect();
        let list = |how, name| Group { name, hint: "", how, sum: 1, ids: copies.clone(), age: 0, young: 0 };
        s.app.tidy.groups = Some(vec![list(How::Empty, "oben")]);
        s.app.tidy.open = [Fold::Group("oben"), Fold::Group(TWINS), Fold::Set(copies[0])].into();
        s.key(K::Home);
        let mut way = vec![s.app.tidy.at];
        for _ in 0..6 {
            s.key(K::ArrowDown);
            way.push(s.app.tidy.at);
        }
        let lines: Vec<_> = s.app.tidy.lines().into_iter().map(|l| Some(s.app.tidy.key(l))).collect();
        assert!(lines.len() >= 7 && way == lines[..7], "{way:?} {lines:?}");
        // Verschwindet die Zeile, geht es an ihrem Platz weiter
        s.app.tidy.open.remove(&Fold::Set(copies[0]));
        s.app.pick(None);
        s.key(K::ArrowUp);
        assert_eq!(s.app.tidy.at, lines[s.app.tidy.lines().len() - 1]);

        s.app.pick(Some(copies[0]));
        s.key(K::Delete);
        let ask = s.app.ask.take().unwrap();
        assert!(ask.tidy && s.app.tidy.inside(ask.ids[0]));
        // Häkchen an anderen Zeilen bleiben, wenn eine einzelne gelöscht wird
        s.app.tidy.marks = copies.iter().copied().collect();
        s.app.tidy.unmark(&s.app.data.clone().unwrap().tree, &copies[..1]);
        assert_eq!(s.app.tidy.marks, copies[1..].iter().copied().collect());
    }

    /// Die Suche startet auch mit der Eingabetaste.
    #[test]
    fn suche_mit_der_eingabetaste() {
        let mut s = pair("eingabe");
        s.app.tidy.found = None;
        s.app.tidy.arrange(None);
        s.app.tab = Tab::Tidy;
        s.step(vec![]);
        s.key(K::End);
        for _ in 0..9 {
            if s.app.tidy.at != Some(egui::Id::unique("zeile").with(TWINS)) {
                s.key(K::ArrowUp);
            }
        }
        s.key(K::Enter);
        s.settle();
        assert_eq!(s.app.tidy.sets().len(), 1);
    }

    /// Zwei gleiche Dateien, die Suche ist schon fertig.
    fn pair(tag: &str) -> Stage {
        let mut s = Stage::set(tag, |d| {
            // beide gleich alt
            let when = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_000);
            for p in ["eins/a.mov", "zwei/a.mov"] {
                std::fs::create_dir_all(d.join(p).parent().unwrap()).unwrap();
                std::fs::write(d.join(p), vec![5; 2 << 20]).unwrap();
                std::fs::File::options().write(true).open(d.join(p)).unwrap().set_modified(when).unwrap();
            }
        });
        search(&mut s);
        s
    }

    fn search(s: &mut Stage) {
        let (d, ctx) = (s.app.data.clone().unwrap(), s.ctx.clone());
        s.app.tidy.find(&d.tree, &ctx);
        drop(d);
        s.settle();
    }

    fn left(s: &Stage) -> usize {
        ["eins/a.mov", "zwei/a.mov"].iter().filter(|p| s.dir.join(p).exists()).count()
    }

    /// Spiele, die sich lohnen, stehen von selbst da, und nach dem Packen nicht mehr.
    #[cfg(windows)]
    #[test]
    fn spiele_vorschlagen() {
        let mut s = Stage::set("spiele", |d| {
            let mut x = 1u64;
            let mut noise = std::iter::repeat_with(|| {
                x = x.wrapping_mul(0x9E37_79B9_7F4A_7C15).rotate_left(31) ^ 5;
                x as u8
            });
            for (p, b) in [("Weltraum/daten.pak", vec![7u8; 3 << 20]), ("Klein/daten.pak", vec![7; 1000]), ("Weltraum/ton.ogg", noise.by_ref().take(2 << 20).collect()), ("Filme/film.bik", noise.take(3 << 20).collect()), ("Direkt/dstorage.dll", vec![7; 3 << 20]), ("Launcher/x.dll", vec![7; 3 << 20])] {
                let p = d.join("steamapps/common").join(p);
                std::fs::create_dir_all(p.parent().unwrap()).unwrap();
                std::fs::write(p, b).unwrap();
            }
            for (app, dir, name, played) in [(5, "Weltraum", "Der Weltraum", 1_700_000_000), (6, "Filme", "Kino", 1_500_000_000)] {
                let text = format!("\"AppState\"\n{{\n\"appid\" \"{app}\"\n\"name\" \"{name}\"\n\"installdir\" \"{dir}\"\n\"LastPlayed\" \"{played}\"\n}}\n");
                std::fs::write(d.join(format!("steamapps/appmanifest_{app}.acf")), text).unwrap();
            }
            std::fs::create_dir_all(d.join("common/Anderes")).unwrap();
            std::fs::write(d.join("common/Anderes/x"), vec![7u8; 3 << 20]).unwrap();
        });
        s.app.tab = Tab::Tidy;
        let list = |s: &mut Stage| {
            for _ in 0..3000 {
                s.step(vec![]);
                if let Some(g) = &s.app.tidy.games {
                    return g.iter().map(|g| (s.app.data.as_ref().unwrap().tree.name(g.id).to_owned(), g.gain > 0)).collect::<Vec<_>>();
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            panic!("wird nicht fertig");
        };
        // am längsten nicht gespielt zuerst, Unbekanntes am Ende
        let want = |pack| [("Filme".to_owned(), false), ("Weltraum".into(), pack), ("Direkt".into(), false)];
        assert_eq!(list(&mut s), want(cfg!(windows)));
        click(&mut s, GAMES, 80.0);
        let id = s.id("Weltraum");
        s.step(vec![]);
        let r = s.ctx.read_response(egui::Id::unique("zeile").with(("spiel", id))).expect("Zeile fehlt").rect;
        s.click(pos2(r.max.x - 20.0, r.center().y), 1);
        s.step(vec![]);
        assert_eq!(s.app.tidy.leave.as_ref().map(|l| (l.0.app, l.0.name.as_str())), Some((5, "Der Weltraum")));
        s.key(egui::Key::Escape);
        s.step(vec![]);
        assert!(!s.app.tidy.asking() && s.dir.join("steamapps/common/Weltraum").exists());
        if !cfg!(windows) {
            return; // packen kann nur Windows
        }
        s.time += 2.0;
        s.click(pos2(r.max.x - 80.0, r.center().y), 1);
        assert!(s.app.pack.asking());
        for _ in 0..3000 {
            s.step(vec![]);
            if s.app.pack.ready().is_some() {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        let ctx = s.ctx.clone();
        s.app.pack.start(&ctx, false);
        while s.app.moving() {
            s.step(vec![]);
        }
        s.settle();
        if s.app.note.as_ref().is_some_and(|n| n.0.contains("auf diesem Laufwerk nicht")) {
            return; // auf manchen Laufwerken kann es auch Windows nicht
        }
        assert_eq!(list(&mut s), want(false), "schon gepackt");
    }

    /// Zwei Fassungen eines Ordners: eine Zeile, und mit einem Haken sind die Kopien aus einer davon weg.
    #[test]
    fn gleiche_ordner_auf_einmal() {
        let mut s = Stage::set("fassungen", |d| {
            for (n, p) in ["x/eins.bin", "x/zwei.bin", "drei.bin", "allein.bin"].iter().enumerate() {
                for top in ["Dev", "Prod"] {
                    let p = d.join(top).join(p);
                    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
                    // `allein` ist in jedem Ordner anders
                    std::fs::write(p, vec![n as u8 + if n == 3 { top.len() as u8 } else { 0 }; 2 << 20]).unwrap();
                }
            }
        });
        search(&mut s);
        s.app.tab = Tab::Tidy;
        s.step(vec![]);
        s.step(vec![]);
        let shown = |s: &Stage| s.app.tidy.lines().iter().filter(|l| matches!(l, Line::Folders(_) | Line::Side(..) | Line::Set(..))).count();
        assert_eq!((s.app.tidy.sets().len(), shown(&s)), (3, 1));
        let row = s.app.tidy.fold(0);
        click(&mut s, row, 80.0);
        assert_eq!(shown(&s), 1 + 2 + 3);
        let marked = |s: &Stage, top: &str| {
            let t = &s.app.data.as_ref().unwrap().tree;
            (s.app.tidy.marks.len(), s.app.tidy.marks.iter().filter(|&&i| t.is_under(i, s.id(top))).count())
        };
        // hier löschen, doch lieber dort, und wieder keins von beiden. Die ganze Zeile zählt, ausgewählt ist
        // der Ordner nie: Entf nähme sonst auch mit, was es nur dort gibt
        click(&mut s, (row, 0usize), 200.0);
        assert_eq!(marked(&s, "Dev"), (3, 3));
        assert_eq!(s.app.sel, None);
        click(&mut s, (row, 1usize), 74.0);
        assert_eq!(marked(&s, "Prod"), (3, 3));
        click(&mut s, (row, 1usize), 74.0);
        assert_eq!(marked(&s, "Prod"), (0, 0));
        // eine davon einzeln, dann der Rest: Die einzelne bleibt dafür im anderen Ordner
        let one = s.app.tidy.folders[0].files[0][1];
        s.app.tidy.mark(Line::Copy(one, true), true);
        click(&mut s, (row, 1usize), 74.0);
        assert_eq!(marked(&s, "Prod"), (3, 3));

        let (ctx, ids) = (s.ctx.clone(), s.app.tidy.chosen(&s.app.data.as_ref().unwrap().tree));
        s.app.act(&ctx, Act::Delete(Ask { ids, forever: true, tidy: true }));
        finish_delete(&mut s);
        let there = |top: &str| ["x/eins.bin", "x/zwei.bin", "drei.bin", "allein.bin"].map(|p| s.dir.join(top).join(p).exists());
        assert_eq!((there("Dev"), there("Prod")), ([true; 4], [false, false, false, true]));
        assert!(s.app.tidy.folders.is_empty() && s.app.tidy.sets().is_empty() && shown(&s) == 0);
    }

    /// VeraCrypt stellt nach dem Schreiben in einen Container das alte Datum wieder ein. Größe und Datum sagen dann
    /// nicht, dass er sich geändert hat.
    #[test]
    fn geaendert_mit_altem_datum() {
        let ask = |s: &mut Stage| {
            let (ctx, id) = (s.ctx.clone(), s.app.tidy.sets()[0].files[1].id);
            s.app.act(&ctx, Act::Delete(Ask { ids: vec![id], forever: true, tidy: true }));
            finish_delete(s);
        };
        let write = |s: &Stage, body: &[u8]| {
            use std::io::Write;
            for p in ["eins/a.mov", "zwei/a.mov"] {
                let mut f = std::fs::File::options().write(true).open(s.dir.join(p)).unwrap();
                let when = f.metadata().unwrap().modified().unwrap();
                f.write_all(if p.starts_with("eins") { body } else { &[5] }).unwrap();
                f.set_modified(when).unwrap();
            }
        };
        let mut s = pair("container");
        write(&s, &[6]);
        ask(&mut s);
        assert_eq!(left(&s), 2);
        assert!(s.app.note.as_ref().unwrap().0.contains("bleib"), "{:?}", s.app.note);
        // nur angefasst, der Inhalt ist noch derselbe
        write(&s, &[5]);
        search(&mut s);
        write(&s, &[5]);
        ask(&mut s);
        assert_eq!(left(&s), 1);
    }

    /// Angekreuzt als doppelt, dann verschwindet die andere: Auch wenn die Datei noch in einer anderen Gruppe steht,
    /// etwa als alte Installationsdatei, ist sie jetzt die letzte und nicht mehr angekreuzt.
    #[test]
    fn haekchen_nur_solange_es_doppelt_ist() {
        let mut s = pair("grundweg");
        std::fs::write(s.dir.join("allein"), "1").unwrap();
        s.key(K::F5);
        s.settle();
        search(&mut s);
        let (copy, alone, d) = (s.app.tidy.sets()[0].files[1].id, s.id("allein"), s.app.data.clone().unwrap());
        s.app.tidy.marks = [copy, alone].into();
        s.app.tidy.refresh(&d.tree);
        assert_eq!(s.app.tidy.marks, [copy, alone].into());
        s.app.tidy.found.as_mut().unwrap().sets[0].files.remove(0);
        s.app.tidy.refresh(&d.tree);
        assert_eq!(s.app.tidy.marks, [alone].into());
    }

    /// Wild ankreuzen, auf- und zuklappen, dazwischen verschwinden Dateien: Von jedem Inhalt bleibt immer
    /// eine Kopie, und was angekreuzt ist, steht auch in der Liste.
    #[test]
    fn eine_kopie_bleibt_immer() {
        let mut s = Stage::set("bleibt", |d| {
            for (n, places) in [&["a", "b", "b/alt"][..], &["a", "b", "b/alt"], &["b", "a", "b/alt"], &["a", "b"], &["a", "b"], &["a", "b"], &["c", "b"], &["c", "c/node_modules"], &["a/node_modules", "b", "c"]].iter().enumerate() {
                for (k, p) in places.iter().enumerate() {
                    std::fs::create_dir_all(d.join(p)).unwrap();
                    std::fs::write(d.join(p).join(if n == 6 { format!("{n}-{k}") } else { n.to_string() }), vec![n as u8; (1 << 20) + n]).unwrap();
                }
            }
        });
        search(&mut s);
        if s.app.data.as_ref().unwrap().tree.trail.is_none() {
            return; // ohne Änderungsjournal liest F5 alles neu, und die Suche fängt von vorn an
        }
        // erst nach der Suche: Jetzt lassen sich die Ordner node_modules mitsamt Kopien als Ganzes ankreuzen
        for p in ["a/package.json", "a/package-lock.json", "c/package.json", "c/package-lock.json"] {
            std::fs::write(s.dir.join(p), "{}").unwrap();
        }
        s.key(K::F5);
        s.settle();
        s.app.tab = Tab::Tidy;
        s.step(vec![]);
        let mut x = 0x9E37_79B9_7F4A_7C15u64;
        let mut any = move |n: usize| {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            (x >> 11) as usize % n
        };
        assert_eq!((s.app.tidy.folders.len(), s.app.tidy.groups.as_ref().unwrap()[0].ids.len()), (2, 2));
        for round in 0..4000 {
            let lines = s.app.tidy.lines();
            let l = lines[any(lines.len())];
            let v = s.app.view(&s.app.data.as_ref().unwrap().tree, l);
            match (v.tick, v.fold) {
                (Some(state), _) if any(3) > 0 => s.app.tidy.mark(l, state != Tick::On),
                (_, Some(f)) if !s.app.tidy.open.remove(&f) => _ = s.app.tidy.open.insert(f),
                _ => {}
            }
            if round % 700 == 699 {
                // eine Kopie verschwindet außerhalb
                let sets = s.app.tidy.sets();
                let id = sets[any(sets.len())].files[0].id;
                std::fs::remove_file(s.app.data.as_ref().unwrap().tree.label(id)).unwrap();
                s.key(K::F5);
                s.settle();
                s.step(vec![]);
            }
            let (y, t) = (&s.app.tidy, &s.app.data.as_ref().unwrap().tree);
            let ids = y.chosen(t);
            let gone: HashSet<u32> = ids.iter().copied().collect();
            for set in y.sets() {
                assert!(set.files.iter().any(|f| !ids.iter().any(|&i| t.is_under(f.id, i))), "Runde {round}: nichts bleibt von {}", t.label(set.files[0].id));
            }
            assert!(ids.iter().all(|&i| y.other(t, i, &gone).is_ok()), "Runde {round}");
            let known: HashSet<u32> = y.sets().iter().flat_map(|s| s.files.iter().map(|f| f.id)).chain(y.groups.iter().flatten().flat_map(|g| g.ids.iter().copied())).collect();
            assert!(y.marks.iter().all(|i| known.contains(i)), "Runde {round}: Haken ohne Zeile");
        }
    }

    /// Ein Archiv, dessen Inhalt daneben liegt, steht von selbst in der Liste. Soll auch der Inhalt weg, bleibt es.
    #[cfg(windows)]
    #[test]
    fn ausgepackte_archive() {
        let mut s = Stage::set("zips", |d| {
            let mut x = 5u64;
            let mut noise = || {
                x = x.wrapping_mul(0x9E37_79B9_7F4A_7C15).rotate_left(31) ^ 5;
                x as u8
            };
            for top in ["eins", "zwei", "drei"] {
                std::fs::create_dir_all(d.join(top).join("Übung")).unwrap();
                std::fs::write(d.join(top).join("bild.raw"), (0..3 << 19).map(|_| noise()).collect::<Vec<_>>()).unwrap();
                std::fs::write(d.join(top).join("Übung/text.txt"), "a".repeat(5000)).unwrap();
                // wie es andere Programme packen: verkleinert, einmal mit dem Ordner darin und einmal ohne
                let (dir, what) = if top == "eins" { (d.to_owned(), top) } else { (d.join(top), "*") };
                assert!(wiz::sys::quiet("tar").args(["-a", "-c", "-f"]).arg(d.join(format!("{top}.zip"))).arg("-C").arg(dir).arg(what).status().unwrap().success());
            }
        });
        s.app.tab = Tab::Tidy;
        s.step(vec![]);
        assert!(s.app.tidy.groups.as_ref().unwrap().is_empty());
        search(&mut s);
        s.step(vec![]);
        let group = &s.app.tidy.groups.as_ref().unwrap()[0];
        assert_eq!((group.name, group.ids.len()), (ARCHIVES, 3));
        click(&mut s, ARCHIVES, 34.0);
        let zips = ["eins.zip", "zwei.zip", "drei.zip"].map(|n| s.id(n));
        let mut ids = s.app.tidy.chosen(&s.app.data.as_ref().unwrap().tree);
        assert!(ids.len() == 3 && zips.iter().all(|z| ids.contains(z)));
        // ein Ordner soll auch weg, und in einem anderen hat sich etwas geändert
        ids.push(s.id("zwei"));
        std::fs::write(s.dir.join("drei/Übung/text.txt"), "b".repeat(5000)).unwrap();
        let ctx = s.ctx.clone();
        s.app.act(&ctx, Act::Delete(Ask { ids, forever: true, tidy: true }));
        finish_delete(&mut s);
        let there = ["eins.zip", "eins/bild.raw", "zwei.zip", "zwei", "drei.zip"].map(|p| s.dir.join(p).exists());
        assert_eq!(there, [false, true, true, false, true]);
        assert_eq!(s.app.note.as_ref().unwrap().0, "2 von 4 Einträgen gelöscht. Von 2 Dateien hat sich die andere Kopie oder der ausgepackte Inhalt geändert, darum bleiben sie");
    }

    /// Verschwindet die Zeile aus der Liste, muss auch ihr Häkchen weg sein.
    #[test]
    fn kein_haekchen_ohne_zeile() {
        let mut s = pair("haekchen");
        s.app.tab = Tab::Tidy;
        s.step(vec![]);
        s.app.tidy.mark(Line::Set(0, false), true);
        let marked = *s.app.tidy.marks.iter().next().unwrap();
        let path = |s: &Stage, i: u32| s.app.data.as_ref().unwrap().tree.label(i);
        let other = s.app.tidy.sets()[0].files.iter().find(|f| f.id != marked).unwrap().id;
        // die andere wird außerhalb gelöscht
        std::fs::remove_file(path(&s, other)).unwrap();
        s.key(K::F5);
        s.settle();
        s.step(vec![]);
        assert!(s.app.tidy.sets().is_empty() && s.app.tidy.marks.is_empty());
        assert!(s.app.tidy.chosen(&s.app.data.as_ref().unwrap().tree).is_empty());

        // während neu gesucht wird, gilt kein altes Häkchen
        let mut s = pair("haekchen2");
        s.app.tab = Tab::Tidy;
        s.step(vec![]);
        s.app.tidy.mark(Line::Set(0, false), true);
        let (d, ctx) = (s.app.data.clone().unwrap(), s.ctx.clone());
        s.app.tidy.find(&d.tree, &ctx);
        assert!(s.app.tidy.marks.is_empty());
        s.app.tidy.halt();
    }

    /// Während der Suche wird neu gescannt, und die Nummern gehören jetzt anderen Dateien.
    #[test]
    fn suche_ueberlebt_rescan() {
        let mut s = pair("suche");
        let before = s.app.tidy.sets()[0].files.clone();
        for p in ["eins/a.mov", "zwei/a.mov"] {
            std::fs::rename(s.dir.join(p), s.dir.join(p).with_extension("alt")).unwrap();
        }
        let old = Found { sets: vec![twins::Set { size: 2 << 20, files: before }], archives: vec![], skipped: 0 };
        s.key(K::F5);
        s.settle();
        // das Ergebnis der alten Suche kommt erst jetzt an
        let (tx, rx) = channel();
        s.app.tidy.job = Some((Arc::new(Progress::default()), rx));
        tx.send(Ok(old)).unwrap();
        s.step(vec![]);
        assert!(s.app.tidy.sets().is_empty());
    }

    /// Aus dem einen Ordner wird eine Verknüpfung auf den anderen: dann gibt es nur noch eine Datei.
    #[test]
    fn zwei_wege_zur_selben_datei() {
        selbe_datei("wege1", false, "Nichts gelöscht. Von 1 Datei hat sich die andere Kopie geändert, darum bleiben sie");
        selbe_datei("wege2", true, "Nichts gelöscht. 1 Eintrag bleibt: der Weg dorthin führt jetzt durch eine Verknüpfung, bitte neu scannen");
    }

    /// `own`: Der Ordner der Datei, die weg soll, wird zur Verknüpfung, sonst der andere.
    fn selbe_datei(name: &str, own: bool, says: &str) {
        let mut s = pair(name);
        s.app.tidy.mark(Line::Set(0, false), true);
        let t = &s.app.data.as_ref().unwrap().tree;
        let ids = s.app.tidy.chosen(t);
        let up = t.nodes[ids[0] as usize].parent;
        let (from, to) = if (t.name(up) == "eins") == own { ("eins", "zwei") } else { ("zwei", "eins") };
        std::fs::remove_dir_all(s.dir.join(from)).unwrap();
        #[cfg(windows)]
        {
            // in Pfaden mit / sieht mklink Schalter
            let path = |p: &str| s.dir.join(p).display().to_string().replace('/', "\\");
            assert!(wiz::sys::quiet("cmd").args(["/c", "mklink", "/J", &path(from), &path(to)]).output().unwrap().status.success());
        }
        #[cfg(not(windows))]
        std::os::unix::fs::symlink(s.dir.join(to), s.dir.join(from)).unwrap();
        let ctx = s.ctx.clone();
        s.app.act(&ctx, Act::Delete(Ask { ids, forever: true, tidy: true }));
        finish_delete(&mut s);
        assert!(s.dir.join(to).join("a.mov").exists());
        assert_eq!(s.app.note.as_ref().unwrap().0, says);
        std::fs::remove_dir(s.dir.join(from)).or_else(|_| std::fs::remove_file(s.dir.join(from))).unwrap();
    }

    /// Als Ersatz zählt keine Kopie, die in einem Ordner liegt, der selbst mit weg soll.
    #[test]
    fn ersatz_liegt_nicht_im_geloeschten_ordner() {
        let mut s = pair("ersatz");
        let t = &s.app.data.as_ref().unwrap().tree;
        let files = s.app.tidy.sets()[0].files.clone();
        let up = |i: u32| t.nodes[i as usize].parent;
        let gone = HashSet::from([files[0].id, up(files[1].id)]);
        assert!(s.app.tidy.other(t, files[0].id, &gone).is_err());
        let ids: Vec<u32> = gone.into_iter().collect();
        let ctx = s.ctx.clone();
        s.app.act(&ctx, Act::Delete(Ask { ids, forever: true, tidy: true }));
        finish_delete(&mut s);
        assert_eq!(left(&s), 1);
    }

    /// Endet die Suche, während noch gefragt wird, können beide Kopien in der Frage stehen.
    #[test]
    fn suche_endet_waehrend_der_frage() {
        let mut s = pair("frage");
        let (d, ctx) = (s.app.data.clone().unwrap(), s.ctx.clone());
        let ids: Vec<u32> = s.app.tidy.sets()[0].files.iter().map(|f| f.id).collect();
        s.app.tidy.find(&d.tree, &ctx);
        drop(d);
        s.app.ask = Some(Ask { ids, forever: true, tidy: true });
        s.settle();
        assert!(s.app.ask.is_none() && left(&s) == 2);
        assert!(s.app.note.as_ref().unwrap().0.contains("noch einmal"));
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
        s.app.tidy.mark(Line::Set(0, false), true);
        let ids = s.app.tidy.chosen(&s.app.data.as_ref().unwrap().tree);
        // Die andere verschwindet, bevor gelöscht wird: dann bleibt die angekreuzte
        let gone = if s.app.data.as_ref().unwrap().tree.name(ids[0]) == "a.mov" { "b.mov" } else { "a.mov" };
        std::fs::remove_file(s.dir.join(gone)).unwrap();
        s.app.act(&ctx, Act::Delete(Ask { ids, forever: true, tidy: true }));
        finish_delete(&mut s);
        assert_eq!(s.dir.join("a.mov").exists() as u8 + s.dir.join("b.mov").exists() as u8, 1);
    }
}
