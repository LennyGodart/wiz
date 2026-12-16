//! Symbol und Versionsangaben in die EXE schreiben.
fn main() {
    println!("cargo:rerun-if-changed=assets/wiz.ico");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    let mut r = winresource::WindowsResource::new();
    r.set_icon("assets/wiz.ico").set("ProductName", "wiz").set("FileDescription", "wiz");
    r.compile().expect("Symbol einbetten (braucht das Windows SDK)");
}
