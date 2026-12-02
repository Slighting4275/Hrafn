use super::PLATFORM;
use hrafn_proto::install::{
    ARCHIVE_ROOT, CHROMIUM, Change, FIREFOX, PACKAGE_LIMIT, PackagePaths, XPI,
};
use std::io::{Cursor, Read};
use std::path::PathBuf;
use zip::ZipArchive;

const EXTENSION_FILES: &[&str] = &[
    "background.js",
    "page.js",
    "hrafn_ext.js",
    "hrafn_ext_bg.wasm",
    "manifest.json",
];

pub(super) fn changes(layout: &PackagePaths, bytes: &[u8]) -> Result<Vec<Change>, String> {
    let mut zip =
        ZipArchive::new(Cursor::new(bytes)).map_err(|e| format!("open update ZIP: {e}"))?;
    let names = zip
        .file_names()
        .map(|name| name.map(|name| name.into_owned()))
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| format!("list update ZIP: {e}"))?;
    let [cli, host] = PLATFORM.programs();

    let mut out = Vec::new();
    let mut add = |name: &str, target: PathBuf, executable: bool| -> Result<(), String> {
        let archive_name = format!("{ARCHIVE_ROOT}/{name}");
        let entry = zip
            .by_name(&archive_name)
            .map_err(|e| format!("read {archive_name}: {e}"))?;
        if !entry.is_file()
            || entry.is_symlink()
            || entry.compression() != zip::CompressionMethod::Stored
            || entry.size() == 0
            || entry.size() > PACKAGE_LIMIT
        {
            return Err(format!("invalid update ZIP entry: {archive_name}"));
        }
        let size = entry.size();
        let mut bytes = Vec::new();
        entry
            .take(size + 1)
            .read_to_end(&mut bytes)
            .map_err(|e| format!("read {archive_name}: {e}"))?;
        if bytes.len() as u64 != size {
            return Err(format!("wrong ZIP entry size: {archive_name}"));
        }
        out.push(Change::new(target, bytes, executable));
        Ok(())
    };

    // The executables have fixed destinations. Extension assets can add files
    // within their existing flat package folders in later commits.
    add(host, layout.host.clone(), true)?;
    add(XPI, layout.xpi.clone(), false)?;
    for (name, folder) in [(CHROMIUM, &layout.chromium), (FIREFOX, &layout.firefox)] {
        let prefix = format!("{ARCHIVE_ROOT}/{name}/");
        for file in names.iter().filter_map(|path| path.strip_prefix(&prefix)) {
            if EXTENSION_FILES.contains(&file) {
                continue;
            }
            if !safe_extension_filename(file) {
                return Err(format!("invalid extension asset name: {file}"));
            }
            add(&format!("{name}/{file}"), folder.join(file), false)?;
        }
        for file in EXTENSION_FILES {
            add(&format!("{name}/{file}"), folder.join(file), false)?;
        }
    }
    // Last, so a failed earlier change can be retried from the existing CLI.
    add(cli, layout.cli.clone(), true)?;
    Ok(out)
}

fn safe_extension_filename(name: &str) -> bool {
    let stem = name.split('.').next().unwrap_or_default();
    let reserved = matches!(stem, "con" | "prn" | "aux" | "nul")
        || (stem.len() == 4
            && (stem.starts_with("com") || stem.starts_with("lpt"))
            && stem.as_bytes()[3].is_ascii_digit());
    !stem.is_empty()
        && !reserved
        && !name.ends_with('.')
        && !name.ends_with(".hrafn-part")
        && !name.ends_with(".hrafn-prev")
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"-_.".contains(&b))
}
