<div align="center">

<img src="assets/wiz.png" width="72" alt="">

# wiz

**Zeigt, was auf der Platte Platz braucht. Schnell.**

[![Tests](https://github.com/LennyGodart/wiz/actions/workflows/tests.yml/badge.svg?branch=main&event=push)](https://github.com/LennyGodart/wiz/actions/workflows/tests.yml)
[![Sicherheit](https://github.com/LennyGodart/wiz/actions/workflows/security.yml/badge.svg?branch=main&event=push)](https://github.com/LennyGodart/wiz/actions/workflows/security.yml)
[![Release](https://img.shields.io/github/v/release/LennyGodart/wiz?label=Release)](https://github.com/LennyGodart/wiz/releases/latest)
[![Lizenz: MIT](https://img.shields.io/badge/Lizenz-MIT-blue.svg)](LICENSE)

[English](README.md) · **Deutsch**

[Installieren](#installieren) · [Tempo](#tempo) · [Bedienung](#bedienung) · [KI-Agenten](#für-ki-agenten) · [Kommandozeile](#kommandozeile) · [Mitmachen](CONTRIBUTING.de.md)

</div>

![wiz mit einem gescannten Ordner: oben die Messlatte nach Dateiarten, links der Ordnerbaum, rechts die Karte](docs/screenshots/karte.png)

- **Schnell.** Ein ganzes Laufwerk mit 2,3 Mio. Dateien in unter einer Sekunde, danach nur noch die Änderungen.
- **Sparsam.** Nach dem Schließen bleibt nichts im Arbeitsspeicher, kein Ergebnis wird auf der Platte gespeichert.
- **Ohne Konto, Werbung und Datensammeln.** Im Internet fragt wiz nur bei GitHub nach einer neueren Version, und das lässt sich abschalten.
- **Kostenlos und offen.** MIT-Lizenz, der ganze Quelltext liegt hier.

## Installieren

Alles liegt unter [Releases](https://github.com/LennyGodart/wiz/releases/latest).

| System | Datei | |
|---|---|---|
| Windows 10 und 11 | `wiz-<Version>.msi` | starten und durchklicken |
| Windows ohne Installation | `wizgui.exe` | einfach starten |
| Ubuntu ab 22.04, Debian ab 12, Mint | `wiz_<Version>_amd64.deb` | `sudo apt install ./wiz_<Version>_amd64.deb` |
| Fedora, openSUSE Tumbleweed | `wiz-<Version>-1.x86_64.rpm` | `sudo dnf install ./wiz-<Version>-1.x86_64.rpm`, bei openSUSE `sudo zypper install --allow-unsigned-rpm ./wiz-<Version>-1.x86_64.rpm` |
| anderes Linux (x86-64) | `wiz-<Version>-linux-x86_64.tar.gz` | entpacken, dann `sudo ./install.sh` |

Die Programme sind nicht von Microsoft signiert, deshalb kann Windows beim ersten Start warnen: „Weitere Informationen“, dann „Trotzdem ausführen“.

### Updates

Beim Start fragt wiz im Hintergrund bei GitHub, ob es eine neuere Version gibt. Wenn ja, zeigt ein Fenster nach dem Scan, was neu ist. Installiert wird erst nach einem Klick auf **Jetzt aktualisieren**. **Später** fragt beim nächsten Start wieder, **Diese Version überspringen** wartet auf die übernächste. Der Knopf mit dem Pfeil oben rechts schaltet die Suche aus und ein.

Vor dem Installieren prüft wiz, ob der Installer die Unterschrift von wiz trägt. Der Schlüssel dafür liegt nicht bei GitHub, so kann auch jemand, der das GitHub-Konto übernimmt, kein falsches Update unterschieben. Geht etwas schief, bleibt die alte Version. Unter Linux sagt das Fenster nur, dass es eine neue Version gibt, aktualisiert wird wie bisher über das Paket. Eine neuere Version lässt sich auch jederzeit von Hand darüber installieren.

**Windows** fragt beim Start nach Adminrechten. Nur damit darf wiz die Dateiliste der Platte direkt lesen. Wer ablehnt, bekommt den langsameren Weg über die Ordner. Dateien und Explorer öffnet wiz immer ohne Adminrechte.

**Linux** hat keine solche Dateiliste, dort liest wiz immer Ordner für Ordner, mit allen Prozessorkernen. Ordner anderer Benutzer fehlen; alles misst `sudo wiz /` im Terminal. Andere eingehängte Laufwerke zählen nicht mit: Sie stehen als „eigenes Laufwerk“ in der Liste und haben oben einen Knopf. Bei btrfs gehören alle Teile eines Laufwerks zusammen, also auch `/home` zu `/`. Schnappschüsse zählen nicht.

![wiz unter Linux](docs/screenshots/linux.png)

## Tempo

Gemessen unter Windows 11 (Samsung 980 PRO, i9-11900K), ganzes Laufwerk C: mit 2,49 Mio. Dateien:

| | Zeit |
|---|---|
| Voller Scan nach dem Start | 1,16 s |
| F5 bei offener App | 0,04 s |
| Voller Scan ohne Adminrechte | rund 6 s |
| F5 ohne Adminrechte | 0,1 bis 0,5 s |

Das meiste davon ist reines Lesen: Die Dateiliste dieser Platte ist 5,7 GB groß, das Rechnen danach dauert unter 50 ms. Die Zahl der Dateien macht wenig aus: Auf derselben Platte waren es 0,86 s mit 2,29 Mio. Dateien und 1,15 s mit 4,87 Mio.

**F5 holt unter Windows nur die Änderungen** seit dem letzten Scan, darüber führt Windows lückenlos Buch, auch ohne Adminrechte. Fehlt dort etwas, liest wiz alles neu. Wer aus einem anderen Programm zu wiz zurückkommt, sieht den neuen Stand auch ohne F5. Umschalt+F5 liest immer alles neu. Auf der Platte wird kein Ergebnis gespeichert: Der erste Scan nach dem Start ist immer vollständig.

### Arbeitsspeicher

Gemessen auf demselben Laufwerk, mit Adminrechten:

| | Arbeitsspeicher |
|---|---|
| Fenster offen | 380 MB |
| beim Scannen kurz | bis 450 MB |
| Fenster minimiert | 3 MB |
| wiz geschlossen | 0 |

wiz liest die Dateiliste am Zwischenspeicher von Windows vorbei, deshalb bleibt sie auch dort nicht liegen. Beim Minimieren gibt es seinen Speicher an Windows ab und holt ihn beim Öffnen zurück. Ohne Adminrechte geht wiz Ordner für Ordner durch und braucht selbst weniger, rund 300 MB bei 2,5 Mio. Dateien. Dabei merkt sich Windows selbst viel davon (hier rund 2,6 GB) und gibt es wieder her, sobald ein Programm den Platz braucht.

## Bedienung

- **Messlatte:** das ganze Laufwerk nach Dateiarten, rechts der freie Platz. Ein Klick filtert Karte und Dateiliste. Mit „Alter“ zeigen Messlatte, Karte und Listen statt der Dateiart, wie lange sich eine Datei nicht geändert hat, von blau (unter 1 Monat) bis rot (über 5 Jahre).
- **Karte:** jede Datei eine Fläche, so groß wie ihr Platzbedarf. Doppelklick oder Mausrad geht in einen Ordner hinein, Rücktaste wieder hinaus. Die Daumentasten der Maus blättern zurück und vor. Bleibt die Maus auf einer kleinen Fläche stehen, erscheinen Name und Größe daneben. Bei einer Suche leuchten nur die Treffer.
- **Listen:** Ordnerbaum, alle Dateien, Endungen. Zeigt die Karte einen Ordner, lassen sich Dateien und Endungen mit einem Haken auf ihn begrenzen. „Größte Dateien darin“ im Menü der rechten Maustaste macht beides auf einmal. Ein Klick auf einen Spaltenkopf sortiert, ein zweiter dreht um. Ein Doppelklick auf eine Endung listet alle ihre Dateien auf. Strg und Umschalt wählen mehrere Einträge aus, auch auf der Karte, zum Löschen oder Kopieren der Pfade auf einmal.
- **Zeile unten:** voller Pfad, Größe und Datum. Bei Bekanntem steht dabei, was es ist, zum Beispiel bei `pagefile.sys`, `WinSxS` oder allem, was der Reiter „Aufräumen“ kennt.
- **Suche:** Teile des Namens oder `*.mp4`, Groß und Klein ist egal. `*.mp4 | *.mkv` findet beides, `!steamapps` lässt alles aus, was so heißt oder in einem solchen Ordner liegt. `Downloads\*.zip` sucht nur in Ordnern, die so heißen, und ein kopierter Pfad führt direkt zu diesem Ordner. Dazu Größe und Alter: `*.mp4 >1 GB`, `<10 MB`, `>1 Jahr` (seitdem nicht geändert), `<7 Tage` (in dieser Zeit geändert). Der Pfeil im Suchfeld zeigt Beispiele zum Anklicken.
- **Aufräumen:** was meistens weg kann, nach Gruppen: Papierkorb mit altem Namen und Ort (Rechtsklick stellt einzelnes wieder her), temporäre Dateien, Zwischenspeicher von Browsern und Programmen (Spotify, WhatsApp, Teams, FiveM-Server und viele mehr), Bauergebnisse von Projekten, alte Installationsdateien und liegen gebliebene Updates. Ankreuzen, einmal bestätigen, weg. Auf Wunsch sucht wiz auch doppelte Dateien ab 1 MB und vergleicht sie Byte für Byte. Von jeder bleibt immer eine übrig. Gibt es einen ganzen Ordner zweimal, ist das eine Zeile, und ein Haken räumt die Kopien aus einem der beiden. Dieselbe Suche findet ZIP- und RAR-Dateien, deren Inhalt schon ausgepackt daneben liegt, geprüft mit den Prüfsummen im Archiv. Was im Download-Ordner seit einem Monat unverändert liegt, steht zum einzelnen Durchsehen da. Große Spiele stehen in einer eigenen Gruppe, bei Steam mit dem Tag, an dem sie zuletzt liefen, und lassen sich von dort über Steam deinstallieren.
- **Gepackt speichern (nur Windows):** Platz sparen, ohne etwas zu löschen. Im Menü der rechten Maustaste schätzt wiz in Sekundenbruchteilen, wie viel kleiner Windows einen Ordner ablegen kann, und packt ihn auf Wunsch. Spiele und Programme schrumpfen oft auf die Hälfte bis drei Viertel. Alles bleibt, wo es ist, Windows packt beim Öffnen von selbst aus. Große Dateien laden dabei etwas langsamer, und was ein Update ändert, ist danach wieder so groß wie vorher. Auspacken geht am selben Ort. Der Reiter „Aufräumen“ schlägt von selbst die Spiele vor, bei denen es sich lohnt.
- **Lange Scans:** Liest wiz Ordner für Ordner, zeigt es schon dabei, welche Ordner am größten sind. „Bisheriges zeigen“ hört vorzeitig auf und zeigt, was schon gelesen ist. Was fehlt, ist gekennzeichnet, und F5 liest danach alles. Der Fortschritt steht auch in der Taskleiste, und wiz blinkt dort, wenn der Scan fertig ist.
- **Belegt oder Dateigröße:** Komprimierte Dateien und solche, die nur in der Cloud liegen, belegen weniger, als sie groß sind.

| Taste | |
|---|---|
| F5 | neu scannen, holt nur die Änderungen |
| Umschalt+F5 | ganze Platte neu lesen (Linux: macht F5 immer) |
| Strg+F oder einfach tippen | suchen |
| Strg+L | Pfad oder Server eintippen |
| Strg+1 bis Strg+4 | Ordner, Dateien, Endungen, Aufräumen |
| Pfeile, Bild auf/ab, Pos1, Ende | durch die Listen, mit Umschalt mehrere auswählen |
| Strg+A | in der Dateiliste alles auswählen |
| Strg+C | Pfade der Auswahl kopieren |
| Eingabe | Ordner auf- und zuklappen, Datei öffnen, in der Dateiliste im Explorer zeigen, zu einer Endung die Dateien auflisten |
| Leertaste | die Zeile unter „Aufräumen“ ankreuzen |
| Rücktaste | Karte eine Ebene höher |
| Alt+Links, Alt+Rechts | Karte zurück und vor |
| Entf | Auswahl in den Papierkorb, mit Rückfrage |
| Umschalt+Entf | Auswahl endgültig löschen, mit Rückfrage |
| Strg+Z | was wiz zuletzt in den Papierkorb gelegt hat, wieder an den alten Ort |
| Strg+X | ausschneiden. Im Explorer eingefügt, verschiebt Windows die Dateien |
| Strg+Plus, Strg+Minus | alles größer oder kleiner, Strg+0 stellt zurück |
| F1 | alle Tasten und Beispiele für die Suche im Programm |
| Esc | laufenden Scan stoppen, sonst Suche oder Filter aufheben |

Ist eine Datei unter Windows noch geöffnet, nennt wiz das Programm und bietet an, es zu beenden. Beim endgültigen Löschen werden Verknüpfungen nur selbst entfernt, ihr Ziel bleibt unberührt, und in eingehängte Laufwerke geht wiz nicht hinein. Die Grundordner des Systems und das eigene Benutzerverzeichnis lassen sich nicht als Ganzes löschen.

## Server ansehen

Die Windows-Version kann auch Linux-Server messen. Dafür braucht sie Shellport ab 2.3, einen eigenen SSH-Client, der noch nicht öffentlich ist. Oben ins Feld kommt dann zum Beispiel `NAS:/volume1`.

wiz ist dort ein Plugin. Beim ersten Server zeigt wiz den Ordner, der einmal in Shellport unter Einstellungen, Plugins hinzugefügt wird (im Terminal: `wiz --shellport-plugin`). Shellport zeigt das Skript und fragt vor jeder Messung, bis man einen Server auf „Immer“ stellt. Umgekehrt kann Shellport wiz auch selbst starten, per Rechtsklick auf einen Server.

Auf dem Server wird nichts installiert und nichts verändert, dort läuft nur [`scan.sh`](src/shellport/scan.sh) mit `find` und `awk`. Wer eine Messung stoppt, bekommt sofort die Anzeige zurück; der Server liest seinen Durchgang mit niedrigster Priorität noch zu Ende.

Der Server liest mit vielen Kernen gleichzeitig. Andere Laufwerke im gemessenen Ordner zählen nicht mit, sie stehen als „eigenes Laufwerk“ in der Liste. Nur bei `/` zählt alles.

## Für KI-Agenten

wiz ist auch ein MCP-Server: Ein Agent wie Claude Code kann damit nachsehen, was Platz braucht. Er darf nur lesen, löschen kann er mit wiz nichts.

```
claude mcp add -s user wiz -- wiz --mcp
```

Unter Windows steht statt `wiz` der volle Pfad, nach der Installation `"C:\Program Files\wiz\wiz.exe"`.

| Werkzeug | |
|---|---|
| `scan_disk` | misst einen Ordner, ein Laufwerk oder einen Server: Ordnerbaum, größte Dateien, Platz je Dateityp |
| `find_files` | sucht Dateien oder Ordner nach Name, Größe und Alter, zum Beispiel alle Videos über 1 GB oder alle `node_modules` zusammen |
| `cleanup_ideas` | was sich üblicherweise löschen lässt, nach Gruppen |
| `find_duplicates` | gleiche Dateien ab 1 MB, Byte für Byte verglichen, und schon ausgepackte ZIP- und RAR-Dateien |
| `list_drives` | Laufwerke mit freiem Platz, ohne Scan |

Eine Messung gilt 15 Minuten für weitere Fragen, die Antworten kommen dann sofort. Unter Windows holt wiz vorher noch, was sich seitdem geändert hat. Danach gibt wiz den Arbeitsspeicher frei. Ein Agent läuft meist ohne Adminrechte, deshalb dauert sein erster Scan eines ganzen Laufwerks länger als im Fenster.

## Kommandozeile

```
wiz C: -d 2 -k 15 -f 20     Baum bis Ebene 2, je 15 Einträge, 20 größte Dateien
wiz C: --endungen 30        Endungen nach Platzbedarf
wiz C: --suche "*.mp4 >1 GB"   wie im Suchfeld: Name, Größe, Alter
wiz C: --aufraeumen         was meistens weg kann, nach Gruppen (löscht nichts)
wiz C: --doppelte           gleiche Dateien ab 1 MB (löscht nichts)
wiz C: --bench 5            fünf volle Scans hintereinander
wiz C: --pruefen 20000      20.000 zufällige Ordner mit Windows vergleichen
wiz C: --rescan 10          zehnmal Änderungen holen, dann mit einem vollen Scan vergleichen
wiz C: --mft-probe          nachrechnen, ob sich die Dateiliste frisch ablegen lässt
wiz C: --mft-neu            Dateiliste frisch ablegen (siehe unten)
wiz --mcp                   MCP-Server für KI-Agenten
```

`--pruefen`, `--rescan` und `--mft-…` gibt es nur unter Windows.

### Dateiliste frisch ablegen

Nur Windows: Auf einer vollen, lange benutzten Platte liegt die Dateiliste (MFT) oft verstreut im Flash und lässt sich nur langsam lesen. `--mft-neu` legt sie einmal an einen freien, möglichst zusammenhängenden Platz. Das übernimmt Windows selbst über die Schnittstelle, die auch die Defragmentierung benutzt; wiz schreibt dabei nicht direkt auf die Platte. Auf der Testplatte dauerte es 161 s, danach war `chkdsk` ohne Befund. Ein Teil des Gewinns geht mit der Zeit wieder verloren. `--mft-probe` rechnet vorher nur nach und ändert nichts.

## Mitmachen

Fehler und Ideen gern als [Issue](https://github.com/LennyGodart/wiz/issues), Änderungen als Pull Request. Wie man wiz baut, wie der Scan arbeitet und welche Datei wofür da ist, steht in [CONTRIBUTING.de.md](CONTRIBUTING.de.md). Sicherheitslücken bitte nicht öffentlich melden, siehe [SECURITY.md](SECURITY.md).

wiz ist zusammen mit Claude entstanden, dem KI-Modell von Anthropic.

## Lizenz

[MIT](LICENSE), Lenny Godart. Du darfst wiz benutzen, ändern und weitergeben, auch in eigenen Programmen. Der Hinweis auf den Urheber muss dabei bleiben.
