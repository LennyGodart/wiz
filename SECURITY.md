# Security

wiz runs with administrator rights on Windows and can delete files. If you find a vulnerability, please do not describe it in a public issue.

- On GitHub: the **Security** tab of this repository, then **Report a vulnerability**.
- If that button is missing: open an [issue](https://github.com/LennyGodart/wiz/issues) that only says you have found something, without details. You will then get a private way to send them.

Updates: wiz only installs an update whose installer is signed with the wiz key (Ed25519). The public half is built into the program (`src/update.rs`), the private half never leaves the publisher's PC. Releases stay drafts until the installer is signed.

Please include what you found, how to reproduce it and which version you tested. Only the latest version gets fixes. There is no bug bounty, this is a hobby project.

**Deutsch:** Bitte Sicherheitslücken nicht öffentlich beschreiben, sondern über **Security**, **Report a vulnerability** melden. Fehlt der Knopf, reicht ein Issue ohne Einzelheiten.
