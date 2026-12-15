<div align="center">

<img src="assets/wiz.png" width="72" alt="">

# wiz

**Zeigt, was auf der Platte Platz braucht. Schnell.**

[![Tests](https://github.com/LennyGodart/wiz/actions/workflows/tests.yml/badge.svg?branch=main&event=push)](https://github.com/LennyGodart/wiz/actions/workflows/tests.yml)
[![Lizenz: MIT](https://img.shields.io/badge/Lizenz-MIT-blue.svg)](LICENSE)

[Installieren](#installieren) · [Tempo](#tempo) · [Bedienung](#bedienung) · [Kommandozeile](#kommandozeile) · [Für Entwickler](#für-entwickler)

</div>

![wiz mit einem gescannten Ordner](docs/screenshots/karte.png)

## Installieren

`wiz-<Version>.msi` starten und durchklicken. wiz liegt danach auf dem Desktop und im Startmenü, entfernen geht über die Windows-Einstellungen unter „Apps“. Eine neuere Version einfach darüber installieren. Der Installer ist nicht signiert, deshalb kann Windows beim ersten Start warnen: „Weitere Informationen“, dann „Trotzdem ausführen“.

## Tempo

Gemessen auf derselben Platte (4,87 Mio. Dateien, 433.534 Ordner, Samsung 980 PRO, i9-11900K), je vier bis zehn Läufe:

| | Zeit |
|---|---|
| Erster Stand (0.1) | 2,54–2,78 s |
| Version 0.2 | 1,66–1,68 s |
| Dateiliste frisch abgelegt, kurz danach | 1,03 s |
| 20 Minuten später, Berechnung beschleunigt | 1,15–1,19 s |
| Nach dem Aufräumen der Platte, nur noch 2,29 Mio. Dateien | 0,86 s |
| F5 bei offener App | 0,06 s |

Das meiste davon ist reines Lesen: Das Verzeichnis dieser Platte ist 5,9 GB groß, davon 5,4 GB belegt. Das Rechnen danach dauert rund 45 ms. Wie schnell die SSD das Verzeichnis liefert, hängt davon ab, wie verstreut es im Flash liegt; gemessen wurden 3,4 bis 6,0 GB/s, normale Dateien schaffen dort 6,5 GB/s. Platten mit weniger Dateien sind entsprechend schneller fertig.

**F5 holt nur die Änderungen** seit dem letzten Scan, das dauert auf dieser Platte rund 0,06 s. Windows führt darüber lückenlos Buch. Fehlt dort etwas, liest wiz alles neu. Umschalt+F5 liest immer alles neu. Auf der Platte wird kein Ergebnis gespeichert: Der erste Scan nach dem Start ist immer vollständig.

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
| F5 | Änderungen seit dem letzten Scan holen |
| Umschalt+F5 | ganze Platte neu lesen |
| Strg+F | suchen |
| Pfeile | durch den Ordnerbaum |
| Rücktaste | Karte eine Ebene höher |
| Entf | Auswahl in den Papierkorb, mit Rückfrage |
| Umschalt+Entf | Auswahl endgültig löschen, mit Rückfrage |
| Esc | Suche oder Filter aufheben |

Ist eine Datei noch geöffnet, nennt wiz das Programm und bietet an, es zu beenden. Beim endgültigen Löschen werden Verknüpfungen auf andere Ordner nur selbst entfernt, ihr Ziel bleibt unberührt. Die Grundordner von Windows und das eigene Benutzerprofil lassen sich nicht als Ganzes löschen.

## Linux-Server

Oben ins Feld den Namen eines Servers aus [Shellport](https://github.com/LennyGodart/Shellport) schreiben: `NAS`, `NAS:/volume1` oder `GameServer:/var`. Shellport meldet sich an und fragt bei Befehlen mit sudo nach der Freigabe. Auf dem Server wird nichts installiert und nichts verändert, dort laufen nur `find` und `awk`. Eingebundene Netzlaufwerke zählen nicht mit.

Auch KI-Agenten können so nachsehen, welche Ordner auf dem PC oder einem Server Platz brauchen:

```
claude mcp add -s user wiz -- C:\Pfad\zu\wiz.exe --mcp
```

## Kommandozeile

```
wiz C: -d 2 -k 15 -f 20     Baum bis Ebene 2, je 15 Einträge, 20 größte Dateien
wiz C: --endungen 30        Endungen nach Platzbedarf
wiz C: --bench 5            fünf volle Scans hintereinander
wiz C: --pruefen 20000      20.000 zufällige Ordner mit Windows vergleichen
wiz C: --rescan 10          zehnmal Änderungen holen, dann mit einem vollen Scan vergleichen
wiz C: --mft-probe          nachrechnen, ob sich die Dateiliste frisch ablegen lässt
wiz C: --mft-neu            Dateiliste frisch ablegen (siehe unten)
wiz NAS:/volume1 -d 2       Linux-Server über Shellport
wiz --mcp                   Werkzeug für KI-Agenten
```

### Dateiliste frisch ablegen

Auf einer vollen, lange benutzten Platte liegt die Dateiliste (MFT) oft verstreut im Flash und lässt sich nur langsam lesen. `--mft-neu` legt sie einmal an einen freien, möglichst zusammenhängenden Platz. Das übernimmt Windows selbst über die Schnittstelle, die auch die Defragmentierung benutzt; wiz schreibt dabei nicht direkt auf die Platte. Auf der Testplatte dauerte es 161 s, danach war `chkdsk` ohne Befund. Ein Teil des Gewinns geht mit der Zeit wieder verloren. `--mft-probe` rechnet vorher nur nach und ändert nichts.

## Für Entwickler

```
cargo build --release       target/release/wizgui.exe und wiz.exe
installer/bauen.ps1         target/installer/wiz-<Version>.msi (braucht WiX 4)
cargo test
```

So arbeitet der Scan:

1. NTFS führt über alle Dateien ein einziges Verzeichnis, die MFT. wiz liest sie roh vom Laufwerk, mit vielen Aufträgen gleichzeitig und am Windows-Cache vorbei. Leere Bereiche werden übersprungen.
2. Jeder Prozessorkern wertet seine Stücke selbst aus, sobald sie ankommen.
3. Was sich gerade ändert und noch nicht auf der Platte steht, kommt aus dem Änderungsjournal dazu.
4. Danach werden Ordner verknüpft und Summen gebildet (rund 45 ms bei 5 Mio. Dateien). Sortiert wird ein Ordner erst, wenn man ihn ansieht.

Bei BitLocker und in anderen Sonderfällen liest wiz über das Laufwerk von Windows statt direkt vom Datenträger. Netzlaufwerke, exFAT und einzelne Ordner werden Ordner für Ordner gelesen.

| Datei | Inhalt |
|---|---|
| `src/mft.rs`, `src/ntfs.rs` | MFT lesen und auswerten |
| `src/disk.rs` | überlappendes Lesen |
| `src/live.rs` | Änderungsjournal |
| `src/relocate.rs` | Dateiliste frisch ablegen |
| `src/remote.rs` | Server über Shellport |
| `src/remove.rs` | Löschen mit und ohne Papierkorb |
| `src/tree.rs`, `src/names.rs` | Baum, Summen, Namen |
| `src/walk.rs` | Scan ohne Adminrechte |
| `src/bin/wizgui.rs`, `src/gui/` | Oberfläche |

`WIZ_PROFILE=1` zeigt die Zeit jedes Schritts.
