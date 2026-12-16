//! Symbole. Unter Windows kommen sie aus der Symbolschrift des Systems. Auf Linux gibt es keine,
//! auf die man sich verlassen kann, dort zeichnet wiz sie selbst.
use eframe::egui::{vec2, Align2, Color32, FontFamily, FontId, Painter, Pos2, Rect, Shape, Stroke};
use std::f32::consts::TAU;

#[derive(Clone, Copy, PartialEq, Debug, Default)]
pub enum Sign {
    #[default]
    None,
    Folder,
    Open,
    Search,
    Copy,
    Trash,
    Close,
    Right,
    Rescan,
    Warn,
    Up,
    Sun,
    Moon,
    Stop,
}

const DRAWN: bool = true;

impl Sign {
    /// Mittig um `at`, `size` wie eine Schriftgröße.
    pub fn paint(self, p: &Painter, at: Pos2, size: f32, c: Color32) {
        if DRAWN {
            return self.draw(p, at, size, c);
        }
        let code = match self {
            Sign::None => return,
            Sign::Folder => '\u{E8D5}',
            Sign::Open => '\u{E8A7}',
            Sign::Search => '\u{E721}',
            Sign::Copy => '\u{E8C8}',
            Sign::Trash => '\u{E74D}',
            Sign::Close => '\u{E711}',
            Sign::Right => '\u{E76C}',
            Sign::Rescan => '\u{E72C}',
            Sign::Warn => '\u{E7BA}',
            Sign::Up => '\u{E74A}',
            Sign::Sun => '\u{E706}',
            Sign::Moon => '\u{E708}',
            Sign::Stop => '\u{E71A}',
        };
        p.text(at, Align2::CENTER_CENTER, code, FontId::new(size, FontFamily::Name("zeichen".into())), c);
    }

    /// Auf einem Raster von 16 × 16, Mitte bei (8, 8).
    fn draw(self, p: &Painter, at: Pos2, size: f32, c: Color32) {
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
            Sign::Rescan => {
                path(&arc(8.0, 8.0, 6.0, 0.0, 0.86), false);
                path(&[(12.8, 0.8), (12.8, 4.6), (9.0, 4.6)], false);
            }
            Sign::Warn => {
                path(&[(8.0, 1.5), (15.5, 14.5), (0.5, 14.5)], true);
                path(&[(8.0, 6.0), (8.0, 10.5)], false);
                fill(7.3, 12.0, 8.7, 13.3);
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
                // großer Kreis, aus dem rechts oben ein zweiter ausgeschnitten ist
                let mut edge = arc(8.0, 8.0, 6.5, 0.045, 0.734);
                edge.extend(arc(11.0, 5.5, 5.5, 0.625, 0.154));
                path(&edge, true);
            }
        }
    }
}

/// Alle nebeneinander, zum Ansehen.
#[cfg(test)]
pub const ALL: [Sign; 13] =
    [Sign::Folder, Sign::Open, Sign::Search, Sign::Copy, Sign::Trash, Sign::Close, Sign::Right, Sign::Rescan, Sign::Warn, Sign::Up, Sign::Sun, Sign::Moon, Sign::Stop];

#[cfg(test)]
mod tests {
    use super::*;
    use eframe::egui::{self, pos2};

    /// Nichts ragt weit über sein Feld hinaus, und jedes Symbol zeichnet etwas.
    #[test]
    fn bleiben_im_feld() {
        let ctx = egui::Context::default();
        let mut out = ctx.run_ui(Default::default(), |ui| {
            for (i, s) in ALL.into_iter().enumerate() {
                let p = ui.ctx().layer_painter(egui::LayerId::new(egui::Order::Foreground, egui::Id::unique("zeichen").with(i)));
                s.draw(&p, pos2(100.0, 100.0), 16.0, Color32::WHITE);
                let mut all = Rect::NOTHING;
                p.for_each_shape(|x| all = all.union(x.shape.visual_bounding_rect()));
                assert!(all.is_positive(), "{s:?} zeichnet nichts");
                assert!(Rect::from_center_size(pos2(100.0, 100.0), vec2(19.0, 19.0)).contains_rect(all), "{s:?} ragt hinaus: {all:?}");
            }
        });
        out.textures_delta.clear();
    }
}
