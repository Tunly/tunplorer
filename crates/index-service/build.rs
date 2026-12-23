//! Puts the version into the program.

#[path = "../../installer/version.rs"]
mod version;

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    version::embed("tunplorer-service", "Tunplorer-Suchdienst");
}
