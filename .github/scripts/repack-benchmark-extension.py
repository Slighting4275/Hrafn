from io import BytesIO
from pathlib import Path
from sys import argv
from zipfile import ZipFile

packages, extension = map(Path, argv[1:3])
files = {
    name: (extension / name).read_bytes()
    for name in ("hrafn_ext.js", "hrafn_ext_bg.wasm")
}

def replace_zip(source, destination, replacements):
    with ZipFile(source) as original, ZipFile(destination, "w") as updated:
        missing = replacements.keys() - set(original.namelist())
        if missing:
            raise ValueError(f"missing entries: {sorted(missing)}")
        for entry in original.infolist():
            data = replacements[entry.filename] if entry.filename in replacements else original.read(entry)
            updated.writestr(entry, data)

for name in ("hrafn-linux-x64.zip", "hrafn-windows.zip"):
    original = packages / name
    with ZipFile(original) as package:
        addon = BytesIO(package.read("hrafn/hrafn.xpi"))
    updated_addon = BytesIO()
    replace_zip(addon, updated_addon, files)
    replacements = {
        f"hrafn/{directory}/{name}": data
        for directory in ("extension", "extension-firefox")
        for name, data in files.items()
    }
    replacements["hrafn/hrafn.xpi"] = updated_addon.getvalue()
    replace_zip(original, Path(name), replacements)
    with ZipFile(name) as archive:
        if damaged := archive.testzip():
            raise ValueError(f"{name}: damaged entry {damaged}")
