//! Die Hilfe auf F1: alle Tasten, was die Maus kann, wonach sich suchen lässt.
use crate::parts::{left, title_bar, Button};
use crate::theme::{font, strong, Theme};
use eframe::egui::{self, vec2, Align, Layout, Sense, Stroke, Ui};

const KEYS: &[(&str, &str)] = &[
    ("F5", "neu scannen, holt nur die Änderungen"),
    ("Umschalt+F5", "neu scannen, liest alles von vorn"),
    ("Strg+F oder einfach tippen", "suchen"),
    ("Strg+L", "Pfad oder Server eintippen"),
    ("Strg+1 bis Strg+4", "Reiter wechseln"),
    ("Pfeile, Bild auf/ab, Pos1, Ende", "durch die Liste"),
    ("Umschalt und Pfeile", "mehrere auswählen"),
    ("Strg+A", "alles in der Dateiliste auswählen"),
    ("Strg+C", "Pfade kopieren"),
    #[cfg(windows)]
    ("Strg+X", "ausschneiden, dann im Explorer einfügen"),
    ("Eingabe", "aufklappen, öffnen oder zeigen"),
    ("Leertaste", "unter Aufräumen ankreuzen"),
    ("Rücktaste", "Karte eine Ebene höher"),
    ("Alt+Links, Alt+Rechts", "Karte zurück und vor"),
    ("Entf", "in den Papierkorb"),
    ("Umschalt+Entf", "endgültig löschen"),
    ("Strg+Z", "zuletzt Gelöschtes aus dem Papierkorb holen"),
    ("Esc", "Scan stoppen, sonst Suche leeren"),
    ("Strg+Plus, Strg+Minus", "alles größer oder kleiner"),
    ("F1", "diese Hilfe"),
];
const MOUSE: &[(&str, &str)] = &[
    ("Rechte Taste", "Menü mit allem, was geht"),
    ("Strg oder Umschalt", "mehrere auswählen"),
    ("Doppelklick", "Karte rechts: in den Ordner hinein"),
    ("Mausrad", "Karte: hinein und wieder hinaus"),
    ("Daumentasten", "Karte zurück und vor"),
    ("Spaltenkopf", "sortieren, zweiter Klick dreht um"),
    ("Ordner hereinziehen", "diesen Ordner scannen"),
];

const LINE: f32 = 21.0;

fn list(ui: &mut Ui, th: &Theme, title: &str, first: f32, rows: impl Iterator<Item = (&'static str, &'static str)>) {
    let w = ui.available_width();
    let (r, _) = ui.allocate_exact_size(vec2(w, LINE + 3.0), Sense::hover());
    left(ui, r.min.x, r.center().y, title, strong(13.0), th.text, w);
    for (key, what) in rows {
        let (r, resp) = ui.allocate_exact_size(vec2(w, LINE), Sense::hover());
        resp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Label, true, format!("{key}: {what}")));
        left(ui, r.min.x, r.center().y, key, font(13.0), th.text, first - 8.0);
        left(ui, r.min.x + first, r.center().y, what, font(13.0), th.soft, w - first);
    }
}

/// Wahr, wenn sie zugehen soll.
pub fn show(ctx: &egui::Context, th: &Theme) -> bool {
    let mut close = false;
    let frame = egui::Frame::new().fill(th.panel).stroke(Stroke::new(1.0, th.edge));
    // Reicht der Platz nicht, kommt alles untereinander, und was nicht hineinpasst, lässt sich rollen.
    let room = ctx.content_rect().size();
    // Unter Linux ist die Schrift eine andere und oft breiter: Jede Spalte bekommt, was ihr längster Text braucht
    let rest: Vec<_> = MOUSE.iter().copied().chain(crate::EXAMPLES.iter().map(|x| (x.2, x.1))).collect();
    let need = |rows: &[(&str, &str)], keys: f32, what: f32| {
        let wide = |s: &str| ctx.fonts_mut(|f| f.layout_no_wrap(s.to_owned(), font(13.0), th.text).size().x);
        rows.iter().fold([keys, what], |w, r| [w[0].max(wide(r.0) + 12.0), w[1].max(wide(r.1) + 4.0)])
    };
    let ([k1, w1], [k2, w2]) = (need(KEYS, 200.0, 270.0), need(&rest, 180.0, 220.0));
    let beside = room.x > k1 + w1 + k2 + w2 + 48.0;
    let one = k1.max(k2);
    let all = if beside { k1 + w1 + k2 + w2 + 32.0 } else { (one + w1.max(w2) + 48.0).min((room.x - 16.0).max(0.0)) };
    let m = egui::Modal::new(egui::Id::unique("hilfe")).frame(frame).show(ctx, |ui| {
        ui.set_width(all);
        ui.spacing_mut().item_spacing = vec2(0.0, 0.0);
        let (bar, _) = ui.allocate_exact_size(vec2(all, 28.0), Sense::hover());
        title_bar(ui, th, bar, concat!("Hilfe zu wiz ", env!("CARGO_PKG_VERSION")));
        egui::Frame::new().inner_margin(egui::Margin { left: 16, right: 16, top: 10, bottom: 16 }).show(ui, |ui| {
            let keys = |ui: &mut Ui| list(ui, th, "Tasten", if beside { k1 } else { one }, KEYS.iter().copied());
            let more = |ui: &mut Ui, first| {
                list(ui, th, "Maus", first, MOUSE.iter().copied());
                ui.add_space(8.0);
                list(ui, th, "Suche", first, crate::EXAMPLES.iter().map(|x| (x.2, x.1)));
            };
            egui::ScrollArea::vertical().max_height((room.y - 116.0).max(60.0)).show(ui, |ui| {
                if beside {
                    ui.horizontal_top(|ui| {
                        ui.allocate_ui_with_layout(vec2(k1 + w1, 0.0), Layout::top_down(Align::Min), keys);
                        ui.allocate_ui_with_layout(vec2(k2 + w2, 0.0), Layout::top_down(Align::Min), |ui| more(ui, k2));
                    });
                } else {
                    keys(ui);
                    ui.add_space(8.0);
                    more(ui, one);
                }
            });
            ui.add_space(14.0);
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let b = Button { text: "Schließen", min: 96.0, ..Default::default() }.show(ui, th);
                if ui.memory(|m| m.focused().is_none()) {
                    b.request_focus();
                }
                close |= b.clicked();
            });
        });
    });
    close | m.should_close()
}
