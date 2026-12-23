"""Packs the icons for file types into crates/explorer/assets/file-icons.json.

    python tools/file-icons.py PACKAGE

PACKAGE is the unpacked npm package `material-icon-theme` (MIT license). To
update, download and unpack a newer one from
https://registry.npmjs.org/material-icon-theme/latest and run this again.
"""

import json
import shutil
import sys
from pathlib import Path

# What the theme does not know, or means differently: icon -> file endings.
OURS = {
    "3d": "ydr yft ydd ybn ycd ynv ynd ymap ytyp ymf vmdl vmdl_c prefab_c uasset umap smd z3d "
    "usd usda usdc usdz",
    "audio": "als asd flp mid midi",
    "certificate": "der p12 pfx p7b csr",
    "console": "cgi wsf jse",
    "css": "uss tss qss",
    "database": "ldb sst db-wal db-journal db-shm sqlite-wal sqlite-shm mdb accdb",
    "disc": "img vhd vhdx vmdk vdi qcow2",
    "dll": "pyd dylib sys drv ocx",
    "document": "nfo info",
    "exe": "com scr msix appx appimage",
    "image": "ytd vtex_c rendertexture cubemap xbm xpm pam icns",
    "lib": "o rlib rmeta",
    "epub": "mobi azw3",
    "drawio": "vsdx",
    "log": "dmp etl",
    "makefile": "am m4 mk ninja",
    "minecraft": "nbt mca mcr",
    "onnx": "tflite caffemodel safetensors gguf",
    "palette": "mat vmat vmat_c icc icm terrainlayer",
    "proto": "pb binarypb protobin prototxt",
    "python-misc": "conda pyz",
    "settings": "pc prf pri gn gni xcconfig inputactions reg inf",
    "shader": "shadergraph shadersubgraph metal cso dxil sksl urtshader fxcb spv",
    "table": "numbers",
    "template": "in tt",
    "unity": "meta prefab asset asmdef asmref anim controller playable scenetemplate "
    "spriteatlas spriteatlasv2 lighting physicmaterial overridecontroller unitypackage vfx "
    "vfxoperator vfxblock",
    "url": "lnk webloc",
    "word": "pages",
    "xml": "uxml qrc ui",
    "zip": "rpf pak ucas utoc cab wad",
}


def main():
    package = Path(sys.argv[1])
    theme = json.loads((package / "dist/material-icons.json").read_text("utf-8"))
    version = json.loads((package / "package.json").read_text("utf-8"))["version"]

    def lower(icons):
        # Those with a path only count in certain folders.
        return {key.lower(): icon for key, icon in sorted(icons.items()) if "/" not in key}

    endings = lower(theme["fileExtensions"])
    for icon, own in OURS.items():
        endings.update(dict.fromkeys(own.split(), icon))
    light = theme["light"]
    packed = {
        "source": f"material-icon-theme {version}, MIT license, see file-icons.LICENSE",
        "other": theme["file"],
        "endings": endings,
        "names": lower(theme["fileNames"]),
        "light_endings": lower(light["fileExtensions"]),
        "light_names": lower(light["fileNames"]),
    }
    used = {packed["other"]}
    for key in ["endings", "names", "light_endings", "light_names"]:
        used.update(packed[key].values())
    packed["icons"] = {
        icon: (package / "dist" / theme["iconDefinitions"][icon]["iconPath"])
        .read_text("utf-8")
        .strip()
        for icon in sorted(used)
    }

    assets = Path(__file__).parent.parent / "crates/explorer/assets"
    text = json.dumps(packed, ensure_ascii=False, indent=1, sort_keys=True)
    (assets / "file-icons.json").write_text(text + "\n", "utf-8", newline="\n")
    shutil.copyfile(package / "LICENSE", assets / "file-icons.LICENSE")
    print(f"{len(used)} icons, {len(endings)} endings, {len(packed['names'])} names")


main()
