<div align="center">

<img src="assets/wiz.png" width="72" alt="">

# wiz

**Zeigt, was auf der Platte Platz braucht. Schnell.**

[![Tests](https://github.com/LennyGodart/wiz/actions/workflows/tests.yml/badge.svg?branch=main&event=push)](https://github.com/LennyGodart/wiz/actions/workflows/tests.yml)
[![Release](https://img.shields.io/github/v/release/LennyGodart/wiz?label=Release)](https://github.com/LennyGodart/wiz/releases/latest)
[![Lizenz: MIT](https://img.shields.io/badge/Lizenz-MIT-blue.svg)](LICENSE)

[Installieren](#installieren) · [Tempo](#tempo) · [Bedienung](#bedienung) · [Kommandozeile](#kommandozeile) · [Für Entwickler](#für-entwickler)

*Fast disk space analyzer for Windows and Linux, written in Rust. The interface is in German.*

</div>

![wiz mit einem gescannten Ordner](docs/screenshots/karte.png)

## Installieren

Alles liegt unter [Releases](https://github.com/LennyGodart/wiz/releases/latest).

| System | Datei | |
|---|---|---|
| Windows 10 und 11 | `wiz-<Version>.msi` | starten und durchklicken |
| Windows ohne Installation | `wizgui.exe` | einfach starten |
| Ubuntu ab 22.04, Debian ab 12, Mint | `wiz_<Version>_amd64.deb` | `sudo apt install ./wiz_<Version>_amd64.deb` |
| Fedora, openSUSE Tumbleweed | `wiz-<Version>-1.x86_64.rpm` | `sudo dnf install ./wiz-<Version>-1.x86_64.rpm`, bei openSUSE `sudo zypper install --allow-unsigned-rpm ./wiz-<Version>-1.x86_64.rpm` |
| anderes Linux (x86-64) | `wiz-<Version>-linux-x86_64.tar.gz` | entpacken, dann `sudo ./install.sh` |

Eine neuere Version einfach darüber installieren. Die Programme sind nicht signiert, deshalb kann Windows beim ersten Start warnen: „Weitere Informationen“, dann „Trotzdem ausführen“.

**Windows** fragt beim Start nach Adminrechten. Nur damit darf wiz die Dateiliste der Platte direkt lesen. Wer ablehnt, bekommt den langsameren Weg über die Ordner. Dateien und Explorer öffnet wiz immer ohne Adminrechte.

**Linux** hat keine solche Dateiliste, dort liest wiz immer Ordner für Ordner, mit allen Prozessorkernen. Ordner anderer Benutzer fehlen; alles misst `sudo wiz /` im Terminal. Andere eingehängte Laufwerke zählen nicht mit: Sie stehen als „eigenes Laufwerk“ in der Liste und haben oben einen Knopf. Bei btrfs gehören alle Teile eines Laufwerks zusammen, also auch `/home` zu `/`. Schnappschüsse zählen nicht.

![wiz unter Linux](docs/screenshots/linux.png)

## Tempo

Gemessen unter Windows 11 (Samsung 980 PRO, i9-11900K), ganzes Laufwerk C: mit 2,29 Mio. Dateien:

| | Zeit |
|---|---|
| Voller Scan nach dem Start | 0,86 s |
| F5 bei offener App | 0,06 s |

Das meiste davon ist reines Lesen: Die Dateiliste dieser Platte ist 5,7 GB groß, das Rechnen danach dauert unter 50 ms. Mit 4,87 Mio. Dateien waren es auf derselben Platte 1,15 s.

**F5 holt unter Windows nur die Änderungen** seit dem letzten Scan, darüber führt Windows lückenlos Buch. Fehlt dort etwas, liest wiz alles neu. Umschalt+F5 liest immer alles neu. Auf der Platte wird kein Ergebnis gespeichert: Der erste Scan nach dem Start ist immer vollständig.

## Bedienung

- **Messlatte:** das ganze Laufwerk nach Dateiarten, rechts der freie Platz. Ein Klick filtert Karte und Dateiliste.
- **Karte:** jede Datei eine Fläche, so groß wie ihr Platzbedarf. Doppelklick oder Mausrad geht in einen Ordner hinein, Rücktaste wieder hinaus.
- **Listen:** Ordnerbaum, alle Dateien, Endungen. Ein Klick auf einen Spaltenkopf sortiert, ein zweiter dreht um. Suche mit Teilen des Namens oder `*.mp4`, Groß und Klein ist egal.
- **Belegt oder Dateigröße:** Komprimierte Dateien und solche, die nur in der Cloud liegen, belegen weniger, als sie groß sind.

| Taste | |
|---|---|
| F5 | Änderungen seit dem letzten Scan holen |
| Umschalt+F5 | ganze Platte neu lesen (Linux: macht F5 immer) |
| Strg+F | suchen |
| Pfeile | durch den Ordnerbaum |
| Rücktaste | Karte eine Ebene höher |
| Entf | Auswahl in den Papierkorb, mit Rückfrage |
| Umschalt+Entf | Auswahl endgültig löschen, mit Rückfrage |
| Esc | laufenden Scan stoppen, sonst Suche oder Filter aufheben |

Ist eine Datei unter Windows noch geöffnet, nennt wiz das Programm und bietet an, es zu beenden. Beim endgültigen Löschen werden Verknüpfungen nur selbst entfernt, ihr Ziel bleibt unberührt, und in eingehängte Laufwerke geht wiz nicht hinein. Die Grundordner des Systems und das eigene Benutzerverzeichnis lassen sich nicht als Ganzes löschen.

## Server ansehen

Die Windows-Version kann auch Linux-Server messen. Dafür braucht sie Shellport ab 2.3, einen eigenen SSH-Client, der noch nicht öffentlich ist. Oben ins Feld kommt dann zum Beispiel `NAS:/volume1`.

wiz ist dort ein Plugin. Beim ersten Server zeigt wiz den Ordner, der einmal in Shellport unter Einstellungen, Plugins hinzugefügt wird (im Terminal: `wiz --shellport-plugin`). Shellport zeigt das Skript und fragt vor jeder Messung, bis man einen Server auf „Immer“ stellt. Umgekehrt kann Shellport wiz auch selbst starten, per Rechtsklick auf einen Server.

Auf dem Server wird nichts installiert und nichts verändert, dort läuft nur [`scan.sh`](src/shellport/scan.sh) mit `find` und `awk`. Wer eine Messung stoppt, bekommt sofort die Anzeige zurück; der Server liest seinen Durchgang mit niedrigster Priorität noch zu Ende.

Der Server liest mit vielen Kernen gleichzeitig. Andere Laufwerke im gemessenen Ordner zählen nicht mit, sie stehen als „eigenes Laufwerk“ in der Liste. Nur bei `/` zählt alles.

## Für KI-Agenten

wiz ist auch ein MCP-Werkzeug: Ein Agent kann damit nachsehen, welche Ordner Platz brauchen. Er darf nur lesen.

```
claude mcp add -s user wiz -- wiz --mcp
```

Unter Windows steht statt `wiz` der volle Pfad, nach der Installation `"C:\Program Files\wiz\wiz.exe"`.

## Kommandozeile

```
wiz C: -d 2 -k 15 -f 20     Baum bis Ebene 2, je 15 Einträge, 20 größte Dateien
wiz C: --endungen 30        Endungen nach Platzbedarf
wiz C: --bench 5            fünf volle Scans hintereinander
wiz C: --pruefen 20000      20.000 zufällige Ordner mit Windows vergleichen
wiz C: --rescan 10          zehnmal Änderungen holen, dann mit einem vollen Scan vergleichen
wiz C: --mft-probe          nachrechnen, ob sich die Dateiliste frisch ablegen lässt
wiz C: --mft-neu            Dateiliste frisch ablegen (siehe unten)
wiz --mcp                   Werkzeug für KI-Agenten
```

`--pruefen`, `--rescan` und `--mft-…` gibt es nur unter Windows.

### Dateiliste frisch ablegen

Nur Windows: Auf einer vollen, lange benutzten Platte liegt die Dateiliste (MFT) oft verstreut im Flash und lässt sich nur langsam lesen. `--mft-neu` legt sie einmal an einen freien, möglichst zusammenhängenden Platz. Das übernimmt Windows selbst über die Schnittstelle, die auch die Defragmentierung benutzt; wiz schreibt dabei nicht direkt auf die Platte. Auf der Testplatte dauerte es 161 s, danach war `chkdsk` ohne Befund. Ein Teil des Gewinns geht mit der Zeit wieder verloren. `--mft-probe` rechnet vorher nur nach und ändert nichts.

## Für Entwickler

```
cargo build --release       target/release/wizgui.exe und wiz.exe
installer/bauen.ps1         target/installer/wiz-<Version>.msi (braucht WiX 4)
linux/bauen.sh              target/linux/*.deb, *.rpm und *.tar.gz
cargo test
```

So arbeitet der Scan unter Windows:

1. NTFS führt über alle Dateien ein einziges Verzeichnis, die MFT. wiz liest sie roh vom Laufwerk, mit vielen Aufträgen gleichzeitig und am Windows-Cache vorbei. Leere Bereiche werden übersprungen.
2. Jeder Prozessorkern wertet seine Stücke selbst aus, sobald sie ankommen.
3. Was sich gerade ändert und noch nicht auf der Platte steht, kommt aus dem Änderungsjournal dazu.
4. Danach werden Ordner verknüpft und Summen gebildet (rund 45 ms bei 5 Mio. Dateien). Sortiert wird ein Ordner erst, wenn man ihn ansieht.

Bei BitLocker und in anderen Sonderfällen liest wiz über das Laufwerk von Windows statt direkt vom Datenträger. Netzlaufwerke, exFAT und einzelne Ordner werden Ordner für Ordner gelesen, unter Linux alles.

| Datei | Inhalt |
|---|---|
| `src/mft.rs`, `src/ntfs.rs` | MFT lesen und auswerten |
| `src/disk.rs` | überlappendes Lesen |
| `src/live.rs` | Änderungsjournal |
| `src/relocate.rs` | Dateiliste frisch ablegen |
| `src/remote.rs`, `src/shellport/` | Server über Shellport |
| `src/remove.rs` | Löschen mit und ohne Papierkorb |
| `src/tree.rs`, `src/names.rs` | Baum, Summen, Namen |
| `src/walk.rs` | Scan Ordner für Ordner |
| `src/search.rs` | Suchmuster |
| `src/mcp.rs` | Werkzeug für KI-Agenten |
| `src/windows/`, `src/linux/` | was sich je System unterscheidet |
| `src/bin/wizgui.rs`, `src/gui/` | Oberfläche |

`WIZ_PROFILE=1` zeigt die Zeit jedes Schritts.

## Lizenz

[MIT](LICENSE), Lenny Godart. Du darfst wiz benutzen, ändern und weitergeben, auch in eigenen Programmen. Der Hinweis auf den Urheber muss dabei bleiben.
