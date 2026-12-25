# Contributing to wiz

[Deutsch](CONTRIBUTING.de.md)

Contributions are welcome: fixes, speed, Linux, better texts. Issues and pull requests may be in English or German. The comments in the code are in German.

## How a change gets in

1. Fork the repository (the "Fork" button at the top right), create a branch, make your change. Code, tests and README belong together.
2. Open a pull request against `main`: what changes and why. Add a picture for the interface, and the times before and after for the scan (`wiz C: --bench 5`).
3. The tests for Windows and Linux run there on their own. For a first contribution Lenny has to allow the run once.
4. Lenny reviews it and merges it. Nothing gets into `main` without that.

For bigger ideas please open an issue first, so nobody builds the same thing twice. Contributions are under the same [MIT License](LICENSE).

## Build

You need Rust (stable), and on Windows the C++ Build Tools from Visual Studio.

```
cargo build --release       target/release/wizgui.exe and wiz.exe
installer/bauen.ps1         target/installer/wiz-<version>.msi (needs WiX 4)
linux/bauen.sh              target/linux/*.deb, *.rpm and *.tar.gz
cargo test
```

## Principles

- Speed first. Whatever slows down the scan needs a good reason.
- Every start measures from scratch. wiz stores no result on the disk.
- Servers are only read, nothing is installed there.
- The interface is square and plain, like a classic Windows program.
- Interface texts are in German, short and without jargon.

## How the scan works on Windows

1. NTFS keeps a single directory of all files, the MFT. wiz reads it raw from the drive, with many requests at once and past the Windows cache. Empty areas are skipped.
2. Every processor core evaluates its own pieces as soon as they arrive.
3. Whatever is changing right now and is not on the disk yet is added from the change journal.
4. Then folders are linked and totals are calculated (about 45 ms for 5 million files). A folder is only sorted once someone looks at it.

With BitLocker and in other special cases wiz reads through the Windows volume instead of directly from the disk. Network drives, exFAT and single folders are read folder by folder, on Linux everything is.

Without administrator rights Windows does not hand out the MFT. wiz then reads every folder on its own and remembers its ID. At the next F5 the change journal tells any user in which folders something happened, just without names; exactly those folders are read again.

On F5 a separate thread only reads what has changed. The changes then go straight into the existing tree, so it never sits in memory twice. Free numbers are reused in the process, so an entry only counts as the same file if it is still at the same path.

## What is where

| File | Contents |
|---|---|
| `src/mft.rs`, `src/ntfs.rs` | read and evaluate the MFT |
| `src/disk.rs` | overlapped reading |
| `src/live.rs` | change journal |
| `src/windows/trail.rs` | fetch changes without administrator rights |
| `src/relocate.rs` | lay out the file list fresh |
| `src/remote.rs`, `src/shellport/` | servers through Shellport |
| `src/remove.rs` | delete with and without the recycle bin |
| `src/tree.rs`, `src/nodes.rs`, `src/names.rs` | tree, totals, entries, names |
| `src/walk.rs` | scan folder by folder |
| `src/search.rs` | search by name, size and age |
| `src/clean.rs`, `src/twins.rs`, `src/gui/tidy.rs` | clean up: what can go, duplicate files, and the tab for it |
| `src/mcp.rs` | tools for AI agents |
| `src/update.rs`, `src/install.rs`, `src/gui/updates.rs` | auto-update: check, signature, install, window |
| `src/windows/`, `src/linux/` | what differs per system |
| `src/bin/wizgui.rs`, `src/gui/` | interface |

`WIZ_PROFILE=1` shows the time of every step. `WIZ_UPDATE_FEED=file:///…/latest.json` makes the update ask a file of your own instead of GitHub, for trying it out.

A new version: push the tag `v<version>`, GitHub builds it as a draft. Then `installer/unterschreiben.ps1 <version>` signs the installer and publishes the release. Only whoever holds the private key can do that.
