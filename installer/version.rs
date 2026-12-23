//! Name and version in the file properties. Used by the build scripts.

use std::path::Path;
use std::{env, fs};

pub fn embed(program: &str, description: &str) {
    let version = env::var("CARGO_PKG_VERSION").unwrap();
    let numbers = format!("{},0", version.replace('.', ","));
    let text = format!(
        r#"#pragma code_page(65001)
1 VERSIONINFO
FILEVERSION {numbers}
PRODUCTVERSION {numbers}
FILEOS 0x40004
FILETYPE 1
BEGIN
    BLOCK "StringFileInfo"
    BEGIN
        BLOCK "040704B0"
        BEGIN
            VALUE "CompanyName", "Karim Mahmoudi"
            VALUE "FileDescription", "{description}"
            VALUE "FileVersion", "{version}"
            VALUE "InternalName", "{program}"
            VALUE "LegalCopyright", "© 2026 Karim Mahmoudi, GPL-3.0-or-later"
            VALUE "OriginalFilename", "{program}.exe"
            VALUE "ProductName", "Tunplorer"
            VALUE "ProductVersion", "{version}"
        END
    END
    BLOCK "VarFileInfo"
    BEGIN
        VALUE "Translation", 0x0407, 0x04B0
    END
END
"#
    );
    let file = Path::new(&env::var("OUT_DIR").unwrap()).join("version.rc");
    fs::write(&file, text).unwrap();
    embed_resource::compile(&file, embed_resource::NONE)
        .manifest_required()
        .expect("the version could not be embedded");
}
