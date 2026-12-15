<div align="center">

<img src="assets/wiz.png" width="72" alt="">

# wiz

**Zeigt, was auf der Platte Platz braucht. Schnell.**

[![Tests](https://github.com/LennyGodart/wiz/actions/workflows/tests.yml/badge.svg?branch=main&event=push)](https://github.com/LennyGodart/wiz/actions/workflows/tests.yml)
[![Lizenz: MIT](https://img.shields.io/badge/Lizenz-MIT-blue.svg)](LICENSE)

[Tempo](#tempo) · [Bedienung](#bedienung) · [Kommandozeile](#kommandozeile) · [Für Entwickler](#für-entwickler)

</div>

![wiz mit einem gescannten Ordner](docs/screenshots/karte.png)

## Tempo

Gemessen auf derselben Platte (4,87 Mio. Dateien, 433.534 Ordner, Samsung 980 PRO, i9-11900K), je fünf Läufe im Wechsel:

| | Zeit |
|---|---|
| Erster Stand (0.1) | 2,54–2,78 s |
| Version 0.2 | 1,66–1,68 s |

Davon sind rund 1,57 s reines Lesen: Das Verzeichnis dieser Platte ist 5,9 GB groß und im Flash stark zerstückelt. Eine frische Kopie derselben Daten liest wiz in rund 1,04 s. Platten mit weniger Dateien sind entsprechend schneller fertig.

**Jeder Scan liest die Platte neu**, auch F5. Es wird kein früheres Ergebnis geladen.

## Download

Fertige Programme liegen unter [Releases](https://github.com/LennyGodart/wiz/releases) oder als Artifact im letzten [Build](https://github.com/LennyGodart/wiz/actions/workflows/build.yml). `wizgui.exe` läuft ohne Installation ab Windows 10.

Beim Start fragt wiz nach Adminrechten. Nur damit lässt Windows das direkte Lesen der Platte zu. Wer ablehnt, bekommt den langsameren Weg über die Ordner. Dateien und Explorer öffnet wiz immer ohne Adminrechte.

## Bedienung

- **Messlatte:** das ganze Laufwerk nach Dateiarten, rechts der freie Platz. Ein Klick filtert Karte und Dateiliste.
- **Karte:** jede Datei eine Fläche, so groß wie ihr Platzbedarf. Doppelklick oder Mausrad geht in einen Ordner hinein, Rücktaste wieder hinaus.
- **Listen:** Ordnerbaum, alle Dateien nach Größe, Endungen. Suche mit Teilen des Namens oder `*.mp4`.
- **Belegt oder Dateigröße:** Komprimierte Dateien und solche, die nur in der Cloud liegen, belegen weniger, als sie groß sind.

| Taste | |
|---|---|
| F5 | neu scannen |
| Strg+F | suchen |
| Pfeile | durch den Ordnerbaum |
| Rücktaste | Karte eine Ebene höher |
| Entf | Auswahl in den Papierkorb, mit Rückfrage |
| Esc | Suche oder Filter aufheben |

## Kommandozeile

```
wiz C: -d 2 -k 15 -f 20     Baum bis Ebene 2, je 15 Einträge, 20 größte Dateien
wiz C: --endungen 30        Endungen nach Platzbedarf
wiz C: --bench 5            fünf volle Scans hintereinander
wiz C: --pruefen 20000      20.000 zufällige Ordner mit Windows vergleichen
wiz --mcp                   Werkzeug für KI-Agenten
```

## Für Entwickler

```
cargo build --release       target/release/wizgui.exe und wiz.exe
cargo test
```

So arbeitet der Scan:

1. NTFS führt über alle Dateien ein einziges Verzeichnis, die MFT. wiz liest sie roh vom Laufwerk, mit vielen Aufträgen gleichzeitig und am Windows-Cache vorbei. Leere Bereiche werden übersprungen.
2. Jeder Prozessorkern wertet seine Stücke selbst aus, sobald sie ankommen.
3. Was sich gerade ändert und noch nicht auf der Platte steht, kommt aus dem Änderungsjournal dazu.
4. Danach werden Ordner verknüpft, Summen gebildet und sortiert (rund 70 ms bei 5 Mio. Dateien).

Bei BitLocker und in anderen Sonderfällen liest wiz über das Laufwerk von Windows statt direkt vom Datenträger. Netzlaufwerke, exFAT und einzelne Ordner werden Ordner für Ordner gelesen.

| Datei | Inhalt |
|---|---|
| `src/mft.rs`, `src/ntfs.rs` | MFT lesen und auswerten |
| `src/disk.rs` | überlappendes Lesen |
| `src/live.rs` | Änderungsjournal |
| `src/tree.rs`, `src/names.rs` | Baum, Summen, Namen |
| `src/walk.rs` | Scan ohne Adminrechte |
| `src/bin/wizgui.rs`, `src/gui/` | Oberfläche |

`WIZ_PROFILE=1` zeigt die Zeit jedes Schritts.
