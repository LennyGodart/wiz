<div align="center">

<img src="assets/wiz.png" width="72" alt="">

# wiz

**Shows what takes up space on your disk. Fast.**

[![Tests](https://github.com/LennyGodart/wiz/actions/workflows/tests.yml/badge.svg?branch=main&event=push)](https://github.com/LennyGodart/wiz/actions/workflows/tests.yml)
[![Security](https://github.com/LennyGodart/wiz/actions/workflows/security.yml/badge.svg?branch=main&event=push)](https://github.com/LennyGodart/wiz/actions/workflows/security.yml)
[![Release](https://img.shields.io/github/v/release/LennyGodart/wiz?label=Release)](https://github.com/LennyGodart/wiz/releases/latest)
[![License: MIT](https://img.shields.io/badge/License-MIT-blue.svg)](LICENSE)

**English** · [Deutsch](README.de.md)

[Install](#install) · [Speed](#speed) · [Using wiz](#using-wiz) · [AI agents](#for-ai-agents) · [Command line](#command-line) · [Contributing](CONTRIBUTING.md)

</div>

![wiz with a scanned folder: the gauge by kind of file on top, the folder tree on the left, the map on the right](docs/screenshots/karte.png)

- **Fast.** A whole drive with 2.3 million files in under a second, after that only the changes.
- **Light.** Nothing stays in memory after you close it, and no scan result is stored on the disk.
- **No account, no ads, no tracking.** The only thing wiz asks the internet is whether GitHub has a newer version, and that can be switched off.
- **Free and open.** MIT license, all the source is here.

For Windows and Linux, written in Rust. The interface is in German for now.

## Install

Everything is under [Releases](https://github.com/LennyGodart/wiz/releases/latest).

| System | File | |
|---|---|---|
| Windows 10 and 11 | `wiz-<version>.msi` | run it and click through |
| Windows without installing | `wizgui.exe` | just run it |
| Ubuntu 22.04 or newer, Debian 12 or newer, Mint | `wiz_<version>_amd64.deb` | `sudo apt install ./wiz_<version>_amd64.deb` |
| Fedora, openSUSE Tumbleweed | `wiz-<version>-1.x86_64.rpm` | `sudo dnf install ./wiz-<version>-1.x86_64.rpm`, on openSUSE `sudo zypper install --allow-unsigned-rpm ./wiz-<version>-1.x86_64.rpm` |
| other Linux (x86-64) | `wiz-<version>-linux-x86_64.tar.gz` | unpack, then `sudo ./install.sh` |

The programs are not signed by Microsoft, so Windows may warn at the first start: "More info", then "Run anyway".

### Updates

At the start wiz asks GitHub in the background whether there is a newer version. If there is, a window shows what is new, once the scan is done. Nothing is installed until you click **Update now**; **Later** asks again at the next start, **Skip this version** waits for the one after. The button with the arrow at the top right switches the check off and on.

Before installing, wiz checks that the installer carries the wiz signature. The key for it is not on GitHub, so even someone who took over the GitHub account could not slip in a fake update. If anything goes wrong, the old version stays. On Linux the window only says that there is a new version; update through your package as before. You can always install a newer version over the old one by hand, too.

**Windows** asks for administrator rights at the start. Only with them may wiz read the file list of the drive directly. If you decline, wiz takes the slower way through the folders. Files and Explorer are always opened without administrator rights.

**Linux** has no such file list, so wiz always reads folder by folder, on all processor cores. Folders of other users are missing; `sudo wiz /` in the terminal measures everything. Other mounted drives are not counted: they are listed as a drive of their own and have a button at the top. On btrfs all parts of a drive belong together, so `/home` is part of `/`. Snapshots are not counted.

![wiz on Linux](docs/screenshots/linux.png)

## Speed

Measured on Windows 11 (Samsung 980 PRO, i9-11900K), the whole drive C: with 2.49 million files:

| | Time |
|---|---|
| Full scan after the start | 1.16 s |
| F5 while the app is open | 0.04 s |
| Full scan without administrator rights | about 6 s |
| F5 without administrator rights | 0.1 to 0.5 s |

Most of it is plain reading: the file list of this drive is 5.7 GB, the calculation afterwards takes less than 50 ms. The number of files hardly matters: on the same drive it was 0.86 s with 2.29 million files and 1.15 s with 4.87 million.

**On Windows, F5 only fetches the changes** since the last scan, Windows keeps a complete record of them. This works without administrator rights, too. If something is missing there, wiz reads everything again. When you come back to wiz from another program, it shows the new state without F5. Shift+F5 always reads everything. No result is stored on the disk: the first scan after the start is always a full one.

### Memory

Measured on the same drive, with administrator rights:

| | Memory |
|---|---|
| Window open | 380 MB |
| for a moment while scanning | up to 450 MB |
| Window minimized | 3 MB |
| wiz closed | 0 |

wiz reads the file list past the Windows cache, so it does not stay there either. When minimized it hands its memory to Windows and takes it back when you open it again. Without administrator rights wiz walks through every folder and needs less itself, about 300 MB for 2.5 million files. Windows then remembers much of that (about 2.6 GB here) and gives it back as soon as a program needs the space.

## Using wiz

- **Gauge:** the whole drive by kind of file, free space on the right. A click filters the map and the file list. "Alter" (age) switches gauge, map and lists from the kind of file to how long it has not changed, from blue (less than a month) to red (more than 5 years).
- **Map:** every file is an area as big as the space it takes. Double-click or the mouse wheel goes into a folder, Backspace goes back out. The side buttons of the mouse go back and forward. Rest the mouse on a small area and its name and size appear beside it. During a search only the matches light up.
- **Lists:** folder tree, all files, extensions. While the map shows a folder, one tick limits files and extensions to it. "Größte Dateien darin" (largest files inside) in the right-click menu does both in one go. A click on a column head sorts, a second one reverses. Double-click an extension to list all its files. Ctrl and Shift select several entries, on the map as well, to delete them or copy their paths in one go.
- **Bottom line:** full path, size and date. For well-known items it says what they are, for example `pagefile.sys`, `WinSxS` or anything the clean-up tab knows.
- **Search:** part of a name or `*.mp4`, case does not matter. `*.mp4 | *.mkv` finds both, `!steamapps` leaves out everything called so or inside such a folder. `Downloads\*.zip` only looks in folders called so, and a copied path goes straight to that folder. Size and age work too: `*.mp4 >1 GB`, `<10 MB`, `>1 year` (not changed for a year), `<7 days` (changed in the last 7 days). German units like `Tage` and `Jahr` work as well. The arrow in the search field offers examples to click.
- **Clean up ("Aufräumen"):** what usually can go, in groups: recycle bin with the old names and places (right click puts things back), temporary files, caches of browsers and programs (Spotify, WhatsApp, Teams, FiveM servers and many more), build output of projects, old installers and leftover updates. Tick, confirm once, gone. On request wiz also looks for duplicate files of 1 MB and more and compares them byte by byte. One copy of each always stays. A folder that exists twice shows up as one line, and one tick clears the copies out of either side. The same search finds ZIP and RAR files whose contents already lie unpacked next to them, checked against the checksums in the archive. Whatever has not changed in the downloads folder for a month is listed for going through one by one. Large games have a group of their own, for Steam with the day they were last played, and can be uninstalled from there through Steam.
- **Store packed ("Gepackt speichern", Windows only):** save space without deleting anything. In the right-click menu wiz estimates within a fraction of a second how much smaller Windows can store a folder, and packs it if you want. Games and programs often shrink to between half and three quarters. Everything stays where it is, Windows unpacks on its own when a file is opened. Large files load a little slower, and whatever an update changes is back to its old size afterwards. Unpacking works in the same place. The clean-up tab suggests on its own the games for which it pays off.
- **Long scans:** when wiz reads folder by folder, it already shows which folders are the largest while it reads. "Bisheriges zeigen" ends the scan early and shows what has been read so far. Whatever is missing is marked, and F5 then reads everything. The progress also shows in the taskbar, and wiz flashes there when the scan is done.
- **Space taken or file size:** compressed files and files that are only in the cloud take less space than their size.

| Key | |
|---|---|
| F5 | fetch the changes since the last scan |
| Shift+F5 | read the whole drive again (on Linux F5 always does) |
| Ctrl+F or just type | search |
| Ctrl+L | type a path or server |
| Ctrl+1 to Ctrl+4 | folders, files, extensions, clean up |
| Arrow keys, Page Up/Down, Home, End | move through the lists, with Shift select several |
| Ctrl+A | select everything in the file list |
| Ctrl+C | copy the paths of the selection |
| Enter | open or close a folder, open a file, show it in Explorer from the file list, list the files of an extension |
| Space | tick the line in the clean-up tab |
| Backspace | map one level up |
| Alt+Left, Alt+Right | map back and forward |
| Del | move the selection to the recycle bin, asks first |
| Shift+Del | delete the selection for good, asks first |
| Ctrl+Z | put back what wiz last moved to the recycle bin |
| Ctrl+X | cut. Pasted in Explorer, Windows moves the files there |
| Ctrl+Plus, Ctrl+Minus | make everything larger or smaller, Ctrl+0 resets |
| F1 | all keys and search examples inside the app |
| Esc | stop a running scan, otherwise clear search or filter |

If a file is still open on Windows, wiz names the program and offers to close it. When deleting for good, only a link itself is removed, its target stays untouched, and wiz does not go into mounted drives. The base folders of the system and your own user folder cannot be deleted as a whole.

## Looking at servers

The Windows version can also measure Linux servers. It needs Shellport 2.3 or newer, an SSH client of our own that is not public yet. Then you type for example `NAS:/volume1` into the field at the top.

There, wiz is a plugin. At the first server wiz shows the folder you add once in Shellport under Settings, Plugins (in the terminal: `wiz --shellport-plugin`). Shellport shows the script and asks before every scan until you set a server to "Always". The other way round, Shellport can start wiz with a right-click on a server.

Nothing is installed or changed on the server, only [`scan.sh`](src/shellport/scan.sh) runs there, with `find` and `awk`. It reads on many cores at once, at the lowest priority. If you stop a scan you get the window back at once, while the server finishes its pass. Other drives inside the measured folder are not counted but listed as a drive of their own. Only `/` counts everything.

## For AI agents

wiz is also an MCP server: an agent like Claude Code can use it to see what takes up space. It may only read, it cannot delete anything through wiz.

```
claude mcp add -s user wiz -- wiz --mcp
```

On Windows use the full path instead of `wiz`, after installing `"C:\Program Files\wiz\wiz.exe"`.

| Tool | |
|---|---|
| `scan_disk` | measures a folder, a drive or a server: folder tree, biggest files, space per file type |
| `find_files` | finds files or folders by name, size and age, for example all videos over 1 GB or all `node_modules` together |
| `cleanup_ideas` | what usually can be deleted, in groups |
| `find_duplicates` | identical files of 1 MB and more, compared byte by byte, and ZIP and RAR files that are already unpacked |
| `list_drives` | drives with their free space, without a scan |

A scan serves further questions for 15 minutes, those answers come at once. On Windows wiz first fetches what has changed since. After that wiz frees the memory. An agent usually runs without administrator rights, so its first scan of a whole drive takes longer than in the window.

## Command line

```
wiz C: -d 2 -k 15 -f 20     tree down to level 2, 15 entries each, 20 biggest files
wiz C: --endungen 30        extensions by space
wiz C: --suche "*.mp4 >1 GB"   like the search field: name, size, age
wiz C: --aufraeumen         what usually can go, in groups (deletes nothing)
wiz C: --doppelte           identical files of 1 MB and more (deletes nothing)
wiz C: --bench 5            five full scans in a row
wiz C: --pruefen 20000      compare 20,000 random folders with Windows
wiz C: --rescan 10          fetch changes ten times, then compare with a full scan
wiz C: --mft-probe          check whether the file list can be laid out fresh
wiz C: --mft-neu            lay out the file list fresh (see below)
wiz --mcp                   MCP server for AI agents
```

`--pruefen`, `--rescan` and `--mft-…` only exist on Windows.

### Laying out the file list fresh

Windows only: on a full drive that has been in use for long, the file list (MFT) is often scattered across the flash and slow to read. `--mft-neu` moves it once to a free place, in one piece if possible. Windows does this itself through the interface that defragmentation uses; wiz never writes to the disk directly. On the test drive it took 161 s, and `chkdsk` found no problems afterwards. Part of the gain is lost again over time. `--mft-probe` only does the calculation and changes nothing.

## Contributing

Bugs and ideas are welcome as an [issue](https://github.com/LennyGodart/wiz/issues), changes as a pull request. How to build wiz, how the scan works and what each file is for is in [CONTRIBUTING.md](CONTRIBUTING.md). Please do not report security problems in public, see [SECURITY.md](SECURITY.md).

wiz was made together with Claude, the AI model by Anthropic.

## License

[MIT](LICENSE), Lenny Godart. You may use, change and share wiz, also in your own programs. The copyright notice has to stay with it.
