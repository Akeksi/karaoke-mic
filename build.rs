use embed_manifest::{embed_manifest, manifest::DpiAwareness, new_manifest};

fn main() {
    if std::env::var_os("CARGO_CFG_WINDOWS").is_some() {
        embed_manifest(new_manifest("KaraokeMic").dpi_awareness(DpiAwareness::System)).expect("manifest");
    }
    println!("cargo:rerun-if-changed=build.rs");
}
