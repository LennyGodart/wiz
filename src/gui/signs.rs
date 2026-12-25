//! Symbole, selbst gezeichnet: Auf eine Symbolschrift im System ist unter Linux kein Verlass.
use crate::theme::Theme;
use eframe::egui::{vec2, Color32, Painter, Pos2, Rect, Shape, Stroke};
use std::f32::consts::TAU;

#[derive(Clone, Copy, PartialEq, Debug, Default)]
pub enum Sign {
    #[default]
    None,
    Folder,
    Open,
    Search,
    Copy,
    Cut,
    Trash,
    Close,
    Right,
    Down,
    Rescan,
    Warn,
    Up,
    Sun,
    Moon,
    Stop,
    Download,
    Check,
    Pack,
}

impl Sign {
    /// Plus oder Minus im Kästchen: klappt auf und zu.
    pub fn knob(p: &Painter, at: Pos2, th: &Theme, open: bool) {
        let r = Rect::from_center_size(at.round() + vec2(0.5, 0.5), vec2(9.0, 9.0));
        p.rect_filled(r, 0, th.mute);
        p.rect_filled(r.shrink(1.0), 0, th.well);
        p.rect_filled(Rect::from_min_size(r.min + vec2(2.0, 4.0), vec2(5.0, 1.0)), 0, th.text);
        if !open {
            p.rect_filled(Rect::from_min_size(r.min + vec2(4.0, 2.0), vec2(1.0, 5.0)), 0, th.text);
        }
    }

    /// Mittig um `at`, `size` wie eine Schriftgröße. Auf einem Raster von 16 × 16, Mitte bei (8, 8).
    pub fn paint(self, p: &Painter, at: Pos2, size: f32, c: Color32) {
        let k = size / 16.0;
        let to = |x: f32, y: f32| at + vec2(x - 8.0, y - 8.0) * k;
        let pen = Stroke::new((size / 12.0).clamp(1.0, 2.2), c);
        let path = |points: &[(f32, f32)], closed: bool| {
            let points: Vec<Pos2> = points.iter().map(|&(x, y)| to(x, y)).collect();
            p.add(if closed { Shape::closed_line(points, pen) } else { Shape::line(points, pen) });
        };
        let fill = |x0, y0, x1, y1| p.rect_filled(Rect::from_min_max(to(x0, y0), to(x1, y1)), 0, c);
        // Bogen um (x, y), Winkel in Teilen einer Umdrehung, 0 = rechts, im Uhrzeigersinn
        let arc = |x: f32, y: f32, r: f32, from: f32, until: f32| -> Vec<(f32, f32)> {
            (0..=24).map(|i| (from + (until - from) * i as f32 / 24.0) * TAU).map(|a| (x + r * a.cos(), y + r * a.sin())).collect()
        };
        match self {
            Sign::None => {}
            Sign::Stop => {
                fill(2.5, 2.5, 13.5, 13.5);
            }
            Sign::Folder => {
                fill(0.5, 2.0, 6.5, 4.5);
                fill(0.5, 4.0, 15.5, 14.0);
            }
            Sign::Open => {
                path(&[(8.0, 3.0), (2.0, 3.0), (2.0, 14.0), (13.0, 14.0), (13.0, 8.0)], false);
                path(&[(7.0, 9.0), (14.0, 2.0)], false);
                path(&[(10.0, 2.0), (14.0, 2.0), (14.0, 6.0)], false);
            }
            Sign::Search => {
                path(&arc(6.5, 6.5, 4.8, 0.0, 1.0), true);
                path(&[(10.0, 10.0), (14.5, 14.5)], false);
            }
            Sign::Copy => {
                path(&[(5.0, 11.0), (5.0, 1.5), (14.0, 1.5), (14.0, 11.0)], true);
                path(&[(5.0, 5.0), (2.0, 5.0), (2.0, 14.5), (11.0, 14.5), (11.0, 11.0)], false);
            }
            Sign::Cut => {
                path(&arc(4.0, 12.0, 2.3, 0.0, 1.0), true);
                path(&arc(12.0, 12.0, 2.3, 0.0, 1.0), true);
                path(&[(5.2, 10.0), (11.5, 1.0)], false);
                path(&[(10.8, 10.0), (4.5, 1.0)], false);
            }
            Sign::Trash => {
                path(&[(1.5, 4.0), (14.5, 4.0)], false);
                path(&[(5.5, 4.0), (5.5, 1.5), (10.5, 1.5), (10.5, 4.0)], false);
                path(&[(3.0, 4.0), (4.0, 14.5), (12.0, 14.5), (13.0, 4.0)], false);
                path(&[(6.5, 6.5), (6.5, 12.0)], false);
                path(&[(9.5, 6.5), (9.5, 12.0)], false);
            }
            Sign::Close => {
                path(&[(2.5, 2.5), (13.5, 13.5)], false);
                path(&[(13.5, 2.5), (2.5, 13.5)], false);
            }
            Sign::Right => path(&[(5.0, 1.5), (11.5, 8.0), (5.0, 14.5)], false),
            Sign::Down => path(&[(1.5, 5.0), (8.0, 11.5), (14.5, 5.0)], false),
            Sign::Rescan => {
                path(&arc(8.0, 8.0, 6.0, 0.0, 0.86), false);
                path(&[(12.8, 0.8), (12.8, 4.6), (9.0, 4.6)], false);
            }
            Sign::Warn => {
                path(&[(8.0, 1.5), (15.5, 14.5), (0.5, 14.5)], true);
                path(&[(8.0, 6.0), (8.0, 10.5)], false);
                fill(7.3, 12.0, 8.7, 13.3);
            }
            Sign::Download => {
                path(&[(8.0, 1.5), (8.0, 11.0)], false);
                path(&[(3.5, 6.5), (8.0, 11.0), (12.5, 6.5)], false);
                path(&[(2.0, 14.5), (14.0, 14.5)], false);
            }
            Sign::Check => path(&[(2.0, 8.0), (6.0, 12.5), (14.0, 3.0)], false),
            // zwei Pfeile drücken einen Stapel zusammen
            Sign::Pack => {
                path(&[(1.5, 6.5), (14.5, 6.5)], false);
                path(&[(1.5, 9.5), (14.5, 9.5)], false);
                path(&[(5.0, 1.2), (8.0, 4.2), (11.0, 1.2)], false);
                path(&[(5.0, 14.8), (8.0, 11.8), (11.0, 14.8)], false);
            }
            Sign::Up => {
                path(&[(8.0, 14.5), (8.0, 2.0)], false);
                path(&[(2.5, 7.5), (8.0, 2.0), (13.5, 7.5)], false);
            }
            Sign::Sun => {
                path(&arc(8.0, 8.0, 3.2, 0.0, 1.0), true);
                for i in 0..8 {
                    let (y, x) = (i as f32 / 8.0 * TAU).sin_cos();
                    path(&[(8.0 + 5.2 * x, 8.0 + 5.2 * y), (8.0 + 7.4 * x, 8.0 + 7.4 * y)], false);
                }
            }
            Sign::Moon => {
                // großer Kreis, aus dem rechts oben ein zweiter ausgeschnitten ist. Zwei Striche: An den
                // Spitzen einer geschlossenen Linie wachsen Stacheln
                path(&arc(8.0, 8.0, 6.5, 0.045, 0.734), false);
                path(&arc(11.0, 5.5, 5.5, 0.625, 0.154), false);
            }
        }
    }
}

/// Alle nebeneinander, zum Ansehen.
#[cfg(test)]
pub const ALL: [Sign; 18] =
    [Sign::Pack, Sign::Check, Sign::Folder, Sign::Open, Sign::Search, Sign::Copy, Sign::Cut, Sign::Trash, Sign::Close, Sign::Right, Sign::Down, Sign::Rescan, Sign::Warn, Sign::Up, Sign::Sun, Sign::Moon, Sign::Stop, Sign::Download];

#[cfg(test)]
mod tests {
    use super::*;
    use eframe::egui::{self, pos2};

    /// Nichts ragt weit über sein Feld hinaus, und jedes Symbol zeichnet etwas.
    #[test]
    fn bleiben_im_feld() {
        let ctx = egui::Context::default();
        let mut signs = Vec::new();
        let mut out = ctx.run_ui(Default::default(), |ui| {
            for (i, s) in ALL.into_iter().enumerate() {
                let p = ui.ctx().layer_painter(egui::LayerId::new(egui::Order::Foreground, egui::Id::unique("zeichen").with(i)));
                s.paint(&p, pos2(100.0, 100.0), 16.0, Color32::WHITE);
                let mut all = Rect::NOTHING;
                p.for_each_shape(|x| all = all.union(x.shape.visual_bounding_rect()));
                assert!(all.is_positive(), "{s:?} zeichnet nichts");
                assert!(Rect::from_center_size(pos2(100.0, 100.0), vec2(19.0, 19.0)).contains_rect(all), "{s:?} ragt hinaus: {all:?}");
                let mut shapes = Vec::new();
                p.for_each_shape(|x| shapes.push(x.clone()));
                signs.push((s, shapes));
            }
        });
        out.textures_delta.clear();
        // auch das, was wirklich auf dem Schirm landet: Spitze Ecken können weit hinausragen
        for (s, shapes) in signs {
            for m in ctx.tessellate(shapes, 1.0) {
                let egui::epaint::Primitive::Mesh(m) = m.primitive else { continue };
                assert!(Rect::from_center_size(pos2(100.0, 100.0), vec2(21.0, 21.0)).contains_rect(m.calc_bounds()), "{s:?} hat Stacheln: {:?}", m.calc_bounds());
            }
        }
    }
}
