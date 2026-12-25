//! Installer für das Auto-Update unterschreiben. Nur für den, der wiz herausgibt.
//!
//!   cargo run --example signieren -- neu                 neuen Schlüssel anlegen
//!   cargo run --example signieren -- <msi> <Version>     <msi>.sig schreiben
//!
//! Der private Schlüssel liegt in %APPDATA%\wiz-signatur\schluessel (Linux:
//! ~/.config/wiz-signatur/schluessel), nie im Repo. Ohne ihn lässt sich kein
//! Update mehr herausgeben: also sichern. Der öffentliche Teil gehört nach
//! `KEY` in src/update.rs.
use ed25519_dalek::{Signer, SigningKey};
use std::path::PathBuf;
use wiz::update::{from_hex, message, to_hex, verify_with};

fn key_file() -> PathBuf {
    let base = std::env::var_os("APPDATA").map(PathBuf::from).or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config"))).expect("kein Benutzerordner");
    base.join("wiz-signatur").join("schluessel")
}

fn fail(why: String) -> ! {
    eprintln!("{why}");
    std::process::exit(1)
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let file = key_file();
    match args.as_slice() {
        [cmd] if cmd == "neu" => {
            if file.exists() {
                fail(format!("Es gibt schon einen Schlüssel: {}. Ein neuer würde alle installierten wiz aussperren.", file.display()));
            }
            let mut seed = [0u8; 32];
            getrandom::getrandom(&mut seed).unwrap_or_else(|e| fail(format!("Zufall: {e}")));
            std::fs::create_dir_all(file.parent().unwrap()).unwrap_or_else(|e| fail(e.to_string()));
            std::fs::write(&file, to_hex(&seed)).unwrap_or_else(|e| fail(e.to_string()));
            println!("Schlüssel gespeichert: {}", file.display());
            println!("Öffentlicher Teil für src/update.rs: {}", to_hex(SigningKey::from_bytes(&seed).verifying_key().as_bytes()));
        }
        [msi, version] => {
            let seed = std::fs::read_to_string(&file).ok().and_then(|s| from_hex(&s)).and_then(|s| <[u8; 32]>::try_from(s).ok()).unwrap_or_else(|| fail(format!("Kein Schlüssel in {}", file.display())));
            let sk = SigningKey::from_bytes(&seed);
            let data = std::fs::read(msi).unwrap_or_else(|e| fail(format!("{msi}: {e}")));
            let sig = to_hex(&sk.sign(&message(version, &data)).to_bytes());
            // gegen den eingebauten Schlüssel prüfen, sonst nimmt wiz die Datei nicht
            if !verify_with(wiz::update::KEY, version, &data, &sig) {
                fail("Der Schlüssel passt nicht zu KEY in src/update.rs".into());
            }
            let out = format!("{msi}.sig");
            std::fs::write(&out, &sig).unwrap_or_else(|e| fail(e.to_string()));
            println!("{out}");
        }
        _ => fail("signieren neu | signieren <msi> <Version>".into()),
    }
}
