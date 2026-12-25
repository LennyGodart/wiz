# Bei wiz mitmachen

[English](CONTRIBUTING.md)

Beiträge sind willkommen: Fehler beheben, Tempo, Linux, bessere Texte.

## So kommt eine Änderung hinein

1. Das Repo forken (Knopf „Fork“ oben rechts), einen Branch anlegen, ändern. Code, Tests und README gehören zusammen.
2. Einen Pull Request gegen `main` öffnen: was sich ändert und warum. Bei der Oberfläche ein Bild dazu, beim Scan die Zeiten vorher und nachher (`wiz C: --bench 5`).
3. Die Tests laufen dort für Windows und Linux von selbst. Beim ersten Beitrag muss Lenny sie einmal freigeben.
4. Lenny schaut es an und übernimmt es. In `main` kommt nichts ohne dieses OK.

Bei größeren Ideen bitte erst ein Issue öffnen, damit nichts doppelt gebaut wird. Beiträge stehen unter derselben [MIT-Lizenz](LICENSE).

## Bauen

Man braucht Rust (stable), unter Windows dazu die C++ Build Tools von Visual Studio.

```
cargo build --release       target/release/wizgui.exe und wiz.exe
installer/bauen.ps1         target/installer/wiz-<Version>.msi (braucht WiX 4)
linux/bauen.sh              target/linux/*.deb, *.rpm und *.tar.gz
cargo test
```

## Grundsätze

- Tempo zuerst. Was den Scan langsamer macht, braucht einen guten Grund.
- Jeder Start misst von vorn. wiz speichert kein Ergebnis auf der Platte.
- Auf Servern wird nur gelesen, installiert wird dort nichts.
- Die Oberfläche ist eckig und schlicht, wie ein klassisches Windows-Programm.
- Texte auf Deutsch, kurz und ohne Fachwörter.

## So arbeitet der Scan unter Windows

1. NTFS führt über alle Dateien ein einziges Verzeichnis, die MFT. wiz liest sie roh vom Laufwerk, mit vielen Aufträgen gleichzeitig und am Windows-Cache vorbei. Leere Bereiche werden übersprungen.
2. Jeder Prozessorkern wertet seine Stücke selbst aus, sobald sie ankommen.
3. Was sich gerade ändert und noch nicht auf der Platte steht, kommt aus dem Änderungsjournal dazu.
4. Danach werden Ordner verknüpft und Summen gebildet (rund 45 ms bei 5 Mio. Dateien). Sortiert wird ein Ordner erst, wenn man ihn ansieht.

Bei BitLocker und in anderen Sonderfällen liest wiz über das Laufwerk von Windows statt direkt vom Datenträger. Netzlaufwerke, exFAT und einzelne Ordner werden Ordner für Ordner gelesen, unter Linux alles.

Ohne Adminrechte gibt Windows die MFT nicht her. Dann liest wiz jeden Ordner einzeln und merkt sich seine Kennung. Beim nächsten F5 nennt das Änderungsjournal jedem Benutzer, in welchen Ordnern sich etwas getan hat, nur ohne Namen; genau diese Ordner werden neu gelesen.

Bei F5 liest ein eigener Thread nur, was sich geändert hat. Eingetragen wird es danach direkt in den vorhandenen Baum: So liegt er nie doppelt im Speicher. Freie Nummern werden dabei neu vergeben, dieselbe Datei ist deshalb nur, was noch am selben Pfad liegt.

## Was wo steht

| Datei | Inhalt |
|---|---|
| `src/mft.rs`, `src/ntfs.rs` | MFT lesen und auswerten |
| `src/disk.rs` | überlappendes Lesen |
| `src/live.rs` | Änderungsjournal |
| `src/windows/trail.rs` | Änderungen holen ohne Adminrechte |
| `src/relocate.rs` | Dateiliste frisch ablegen |
| `src/remote.rs`, `src/shellport/` | Server über Shellport |
| `src/remove.rs` | Löschen mit und ohne Papierkorb |
| `src/tree.rs`, `src/nodes.rs`, `src/names.rs` | Baum, Summen, Einträge, Namen |
| `src/walk.rs` | Scan Ordner für Ordner |
| `src/search.rs` | Suche nach Name, Größe und Alter |
| `src/clean.rs`, `src/twins.rs`, `src/gui/tidy.rs` | Aufräumen: was weg kann, doppelte Dateien, der Reiter dazu |
| `src/mcp.rs` | Werkzeug für KI-Agenten |
| `src/update.rs`, `src/install.rs`, `src/gui/updates.rs` | Auto-Update: prüfen, Unterschrift, einspielen, Fenster |
| `src/windows/`, `src/linux/` | was sich je System unterscheidet |
| `src/bin/wizgui.rs`, `src/gui/` | Oberfläche |

`WIZ_PROFILE=1` zeigt die Zeit jedes Schritts. `WIZ_UPDATE_FEED=file:///…/latest.json` lässt das Update eine eigene Datei statt GitHub fragen, zum Ausprobieren.

Eine neue Version: Tag `v<Version>` setzen, GitHub baut sie als Entwurf. Dann unterschreibt `installer/unterschreiben.ps1 <Version>` den Installer und gibt das Release frei. Das kann nur, wer den privaten Schlüssel hat.
