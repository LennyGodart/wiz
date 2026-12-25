//! „Gepackt speichern“: erst schätzen, was es bringt, dann auf Wunsch packen oder wieder auspacken.
use super::*;
use wiz::pack::{guess, run, Report, Stock};

struct Question {
    path: String,
    prog: Arc<Progress>,
    rx: Receiver<(Stock, u64)>,
    /// was da liegt, und wie viel das Packen spart
    found: Option<(Stock, u64)>,
}

struct Work {
    name: String,
    back: bool,
    prog: Arc<Progress>,
    rx: Receiver<Result<Report, String>>,
}

#[derive(Default)]
pub struct Packer {
    ask: Option<Question>,
    work: Option<Work>,
}

impl Drop for Packer {
    fn drop(&mut self) {
        self.close();
        self.halt();
    }
}

impl Packer {
    /// Es wird gerade gepackt.
    pub fn busy(&self) -> bool {
        self.work.is_some()
    }

    /// Das Fenster ist offen.
    pub fn asking(&self) -> bool {
        self.ask.is_some()
    }

    fn close(&mut self) {
        if let Some(q) = self.ask.take() {
            q.prog.stop.store(true, Relaxed);
        }
    }

    pub fn halt(&self) {
        if let Some(w) = &self.work {
            w.prog.stop.store(true, Relaxed);
        }
    }

    pub fn ask(&mut self, ctx: &egui::Context, d: Arc<Data>, id: u32) {
        let (path, prog) = (d.tree.label(id), Arc::new(Progress::default()));
        let ((tx, rx), p, c) = (channel(), prog.clone(), ctx.clone());
        std::thread::spawn(move || {
            let mut stock = Stock::new(&d.tree, id);
            drop(d);
            stock.check(&p);
            let gain = guess(&stock.plain, 600, &p).unwrap_or(0);
            let _ = tx.send((stock, gain));
            c.request_repaint();
        });
        self.ask = Some(Question { path, prog, rx, found: None });
    }

    /// Wartet auf den Knopfdruck. Das Zweite: Ein Teil ist schon gepackt.
    #[cfg(test)]
    pub fn ready(&self) -> Option<(bool, bool)> {
        self.ask.as_ref()?.found.as_ref().map(|(s, g)| (worth(s, *g), !s.packed.is_empty()))
    }

    pub fn start(&mut self, ctx: &egui::Context, back: bool) {
        let Some((q, (stock, _))) = self.ask.take().and_then(|mut q| q.found.take().map(|f| (q, f))) else { return };
        let (items, prog) = (if back { stock.packed } else { stock.plain }, Arc::new(Progress::default()));
        let ((tx, rx), p, c) = (channel(), prog.clone(), ctx.clone());
        std::thread::spawn(move || {
            let _ = tx.send(run(&items, back, &p));
            c.request_repaint();
        });
        let name = q.path.rsplit('\\').next().unwrap_or(&q.path).to_owned();
        self.work = Some(Work { name, back, prog, rx });
    }

    /// Text und Anteil für die Fußzeile.
    pub fn state(&self) -> Option<(String, f32)> {
        let w = self.work.as_ref()?;
        let (done, all) = (w.prog.done.load(Relaxed), w.prog.total.load(Relaxed));
        let what = if w.back { "ausgepackt" } else { "gepackt" };
        let text = if w.prog.stop.load(Relaxed) { format!("{}: Die angefangenen Dateien werden noch fertig", w.name) } else { format!("{} wird {what}: {} von {}", w.name, bytes(done), bytes(all)) };
        Some((text, done as f32 / all.max(1) as f32))
    }

    /// Fertig? Dann, was zu sagen ist, und ob etwas schiefging.
    pub fn poll(&mut self) -> Option<(String, bool)> {
        let res = sent(&self.work.as_ref()?.rx)?;
        let w = self.work.take()?;
        let Some(Ok(r)) = res else { return Some((format!("{}: Beim Packen ist etwas schiefgegangen", w.name), true)) };
        // im letzten Augenblick angehalten, und es war doch alles fertig?
        let halted = w.prog.stop.load(Relaxed) && w.prog.done.load(Relaxed) < w.prog.total.load(Relaxed);
        let mut s = match (r.files, w.back) {
            (0, false) if halted => format!("{}: Packen abgebrochen", w.name),
            (0, true) if halted => format!("{}: Auspacken abgebrochen", w.name),
            (_, false) if halted => format!("{}: Packen abgebrochen, das spart bisher {}", w.name, bytes(r.room)),
            (_, true) if halted => format!("{}: Auspacken abgebrochen, belegt bisher {} mehr", w.name, bytes(r.room)),
            (0, false) => format!("{}: nichts gepackt", w.name),
            (0, true) => format!("{}: nichts ausgepackt", w.name),
            (_, false) => format!("{} gepackt, das spart {}", w.name, bytes(r.room)),
            (_, true) => format!("{} ausgepackt, belegt {} mehr", w.name, bytes(r.room)),
        };
        if r.busy > 0 {
            s += &format!(". Gesperrt oder in Benutzung: {}", files(r.busy));
        }
        if r.full {
            s += ". Das Laufwerk ist voll";
        } else if r.never {
            s += ". Windows kann das auf diesem Laufwerk nicht";
        }
        Some((s, r.full || r.never))
    }

    pub fn show(&mut self, ctx: &egui::Context, th: &Theme) {
        let Some(q) = &mut self.ask else { return };
        if let Some(Some(f)) = sent(&q.rx) {
            q.found = Some(f);
        }
        let mut go = None;
        let soft = |ui: &mut Ui, s: String| ui.label(egui::RichText::new(s).color(th.soft));
        let body = |ui: &mut Ui| {
            ui.add(egui::Label::new(egui::RichText::new(&q.path).font(strong(13.0))).wrap_mode(egui::TextWrapMode::Wrap));
            soft(ui, "Windows legt die Dateien kleiner ab und packt sie beim Öffnen von selbst wieder aus. Alles bleibt, wo es ist, und lässt sich jederzeit wieder auspacken.".into());
            let Some((stock, gain)) = &q.found else {
                ui.label("Wird geschätzt …");
                return;
            };
            let all: u64 = stock.plain.iter().map(|i| i.size).sum();
            if worth(stock, *gain) {
                ui.label(egui::RichText::new(format!("Spart etwa {} von {}", bytes(*gain), bytes(all))).font(strong(13.0)));
                soft(ui, "Gut für Spiele und Programme, auch wenn große Dateien etwas langsamer laden. Was ein Update ändert, ist danach wieder so groß wie vorher.".into());
            } else if !stock.plain.is_empty() || stock.packed.is_empty() {
                ui.label("Hier bringt es fast nichts. Filme, Bilder und Archive sind schon so klein, wie es geht.");
            }
            if !stock.packed.is_empty() {
                soft(ui, format!("Schon gepackt: {}, das spart {}.", files(stock.packed.len() as u64), bytes(stock.saved())));
            }
            if stock.direct && worth(stock, *gain) {
                ui.label(egui::RichText::new("Dieses Spiel lädt direkt in die Grafikkarte (DirectStorage). Gepackt lädt es langsamer, besser so lassen.").color(th.danger));
            }
        };
        let close = parts::dialog_as(ctx, th, (Sign::Pack, th.accent), "Gepackt speichern", body, |ui, _| {
            let Some((stock, gain)) = &q.found else { return };
            if worth(stock, *gain) && (Button { icon: Sign::Pack, text: "Packen", min: 96.0, ..Default::default() }).show(ui, th).clicked() {
                go = Some(false);
            }
            if !stock.packed.is_empty() && (Button { text: "Auspacken", min: 96.0, ..Default::default() }).show(ui, th).clicked() {
                go = Some(true);
            }
        });
        if let Some(back) = go {
            self.start(ctx, back);
        } else if close {
            self.close();
        }
    }
}

/// Unter zwei Prozent ist die Mühe nicht wert.
fn worth(s: &Stock, gain: u64) -> bool {
    gain * 50 > s.plain.iter().map(|i| i.size).sum()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn angehalten_ist_nicht_fertig() {
        let told = |stop: bool, done: u64, back: bool, files: u64| {
            let ((tx, rx), prog) = (channel(), Arc::new(Progress::default()));
            prog.stop.store(stop, Relaxed);
            prog.done.store(done, Relaxed);
            prog.total.store(10, Relaxed);
            tx.send(Ok(Report { room: 1 << 30, files, busy: 0, full: false, never: files == 0 && !stop })).unwrap();
            Packer { ask: None, work: Some(Work { name: "Spiel".into(), back, prog, rx }) }.poll().unwrap().0
        };
        assert_eq!(told(false, 10, false, 5), "Spiel gepackt, das spart 1,00 GB");
        assert_eq!(told(true, 10, false, 5), "Spiel gepackt, das spart 1,00 GB", "war doch schon fertig");
        assert_eq!(told(true, 4, false, 5), "Spiel: Packen abgebrochen, das spart bisher 1,00 GB");
        assert_eq!(told(true, 4, true, 5), "Spiel: Auspacken abgebrochen, belegt bisher 1,00 GB mehr");
        assert_eq!(told(true, 4, false, 0), "Spiel: Packen abgebrochen");
        assert_eq!(told(false, 10, false, 0), "Spiel: nichts gepackt. Windows kann das auf diesem Laufwerk nicht");
    }
}
