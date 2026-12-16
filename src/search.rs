//! Suchmuster für Namen. Groß und klein ist egal, auch bei Umlauten.

/// Einmal vorbereitet, dann auf Millionen Namen angewendet. Ohne `*` und `?` reicht es, wenn der
/// Text irgendwo vorkommt; mit ihnen muss der ganze Name passen.
pub struct Pattern {
    /// Stücke zwischen den Sternen, klein geschrieben. Das erste gehört an den Anfang, das letzte ans Ende.
    parts: Vec<Vec<u8>>,
}

/// So viele Bytes hat das Zeichen, das mit diesem Byte beginnt.
fn width(b: u8) -> usize {
    match b {
        0..=0xBF => 1,
        0xC0..=0xDF => 2,
        0xE0..=0xEF => 3,
        _ => 4,
    }
}

/// Passt das Stück auf den Anfang des Textes? Liefert, wie viel es davon verbraucht.
fn fits(part: &[u8], text: &[u8]) -> Option<usize> {
    let mut at = 0;
    for &p in part {
        let b = *text.get(at)?;
        at += match p {
            b'?' => width(b),
            _ if p == b.to_ascii_lowercase() => 1,
            _ => return None,
        };
    }
    Some(at)
}

/// Alle Stellen, an denen ein Zeichen beginnt.
fn starts(text: &[u8]) -> impl Iterator<Item = usize> + '_ {
    (0..=text.len()).filter(|&i| text.get(i).is_none_or(|b| b & 0xC0 != 0x80))
}

impl Pattern {
    pub fn new(text: &str) -> Self {
        let low = text.to_lowercase();
        let low = if low.contains(['*', '?']) { low } else { format!("*{low}*") };
        Pattern { parts: low.split('*').map(|p| p.as_bytes().to_vec()).collect() }
    }

    pub fn matches(&self, name: &str) -> bool {
        // Kleinschreiben kostet Speicher; nötig ist es nur bei Umlauten und Ähnlichem
        if name.is_ascii() { self.check(name.as_bytes()) } else { self.check(name.to_lowercase().as_bytes()) }
    }

    fn check(&self, mut text: &[u8]) -> bool {
        let (first, rest) = self.parts.split_first().unwrap();
        let Some(used) = fits(first, text) else { return false };
        text = &text[used..];
        let Some((last, middle)) = rest.split_last() else { return text.is_empty() };
        for part in middle.iter().filter(|p| !p.is_empty()) {
            let Some(end) = starts(text).find_map(|i| Some(i + fits(part, &text[i..])?)) else { return false };
            text = &text[end..];
        }
        last.is_empty() || starts(text).any(|i| text.len() - i >= last.len() && fits(last, &text[i..]) == Some(text.len() - i))
    }
}

#[cfg(test)]
mod tests {
    use super::Pattern;

    #[test]
    fn muster() {
        let yes = [
            ("", "irgendwas"), ("film", "Mein FILM.mkv"), ("*.mkv", "Film.MKV"), ("f?lm*", "Film.mkv"), ("*", ""), ("a*c*e", "abcde"), ("*ab", "aab"),
            ("zo?", "Zoë"), ("*?.txt", "ë.txt"), ("ÜBUNG", "übung.pdf"), ("üb*", "ÜBUNG.pdf"), ("*ë*s", "Noëls"), ("a**b", "ab"), ("?*", "x"),
        ];
        for (p, n) in yes {
            assert!(Pattern::new(p).matches(n), "{p} muss auf {n} passen");
        }
        for (p, n) in [("*.mkv", "film.mp4"), ("film?", "film"), ("a*c*e", "abcd"), ("zo??", "Zoë"), ("ab*ba", "aba"), ("?", "")] {
            assert!(!Pattern::new(p).matches(n), "{p} darf nicht auf {n} passen");
        }
    }
}
