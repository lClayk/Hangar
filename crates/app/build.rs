//! Embeds Hangar's icons (hangar.rc) in Hangar.exe. Does nothing when not building for Windows.

fn main() {
    for path in ["hangar.rc", "assets/brand/hangar.ico"] {
        println!("cargo:rerun-if-changed={path}");
    }
    embed_resource::compile("hangar.rc", embed_resource::NONE).manifest_optional().expect("hangar.rc compiles");
}
