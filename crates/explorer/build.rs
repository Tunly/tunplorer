//! Puts the icon and the version into the program.

#[path = "../../installer/version.rs"]
mod version;

fn main() {
    println!("cargo:rerun-if-changed=assets/logo.ico");
    embed_resource::compile("assets/logo.rc", embed_resource::NONE)
        .manifest_required()
        .expect("the icon could not be embedded");
    version::embed("tunplorer", "Tunplorer");
}
