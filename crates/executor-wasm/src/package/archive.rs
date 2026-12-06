//! Read a bounded ZIP into owned bytes without extracting archive paths.
use crate::failure;
use std::{
    collections::{BTreeMap, BTreeSet},
    io::{Cursor, Read},
};
use tembra::Result;
use zip::{CompressionMethod, ZipArchive};

pub(super) const MAX_ARCHIVE_BYTES: usize = 64 * 1024 * 1024;
const MAX_UNPACKED_BYTES: u64 = 128 * 1024 * 1024;
const MAX_ENTRIES: usize = 4096;

/// Accept portable relative file names before reading or staging an entry.
fn check_path(path: &str) -> Result<()> {
    if path.len() > 1024
        || path
            .chars()
            .any(|c| c.is_control() || r#"\:<>|?*""#.contains(c))
        || path.split('/').any(|part| {
            let stem = part.split('.').next().unwrap().to_ascii_lowercase();
            let device = matches!(stem.as_str(), "con" | "prn" | "aux" | "nul")
                || ((stem.starts_with("com") || stem.starts_with("lpt"))
                    && matches!(stem.as_bytes(), [_, _, _, b'1'..=b'9']));
            part.is_empty() || part.len() > 255 || part.ends_with(['.', ' ']) || device
        })
    {
        return Err(failure(format!("Invalid Orb package path: {path:?}")));
    }
    Ok(())
}

/// Refuse duplicate directory entries and paths that would collide on a case-insensitive disk.
fn check_layout<'a>(
    paths: &mut BTreeMap<String, (&'a str, bool)>,
    name: &'a str,
    directory: bool,
) -> Result<()> {
    for (offset, _) in name.match_indices('/').chain([(name.len(), "")]) {
        let prefix = &name[..offset];
        let shape = (prefix, directory || offset < name.len());
        let previous = paths.insert(prefix.to_lowercase(), shape);
        if previous.is_some_and(|previous| previous != shape) {
            return Err(failure(format!("Conflicting ZIP path: {name}")));
        }
    }
    Ok(())
}

/// Check ZIP metadata, member checksums and decompression bounds before returning any bytes.
pub(super) fn read(bytes: &[u8]) -> Result<BTreeMap<String, Vec<u8>>> {
    if bytes.len() > MAX_ARCHIVE_BYTES {
        return Err(failure("Orb package exceeds the archive size limit"));
    }
    let mut zip = ZipArchive::new(Cursor::new(bytes)).map_err(failure)?;
    if zip.len() > MAX_ENTRIES {
        return Err(failure("Orb package has too many ZIP entries"));
    }
    if zip.has_duplicate_names() {
        return Err(failure("Duplicate ZIP path"));
    }
    zip.validate_header_consistency().map_err(failure)?;
    let names = zip
        .file_names()
        .collect::<zip::result::ZipResult<Vec<_>>>()
        .map_err(failure)?;
    let mut paths = BTreeMap::new();
    let mut seen = BTreeSet::new();
    for file in &names {
        let directory = file.ends_with('/');
        let name = file.strip_suffix('/').unwrap_or(file);
        check_path(name)?;
        if !seen.insert(name) {
            return Err(failure(format!("Duplicate ZIP path: {name}")));
        }
        check_layout(&mut paths, name, directory)?;
    }

    let mut files = BTreeMap::new();
    let mut total = 0u64;
    for index in 0..zip.len() {
        let entry = zip.by_index(index).map_err(failure)?;
        let name = entry.name().map_err(failure)?.into_owned();
        let directory = name.ends_with('/');
        let mode = entry.unix_mode().unwrap_or_default() & 0o170000;
        if mode != 0 && mode != if directory { 0o040000 } else { 0o100000 } {
            return Err(failure(format!("Invalid ZIP entry type: {name}")));
        }
        if !matches!(
            entry.compression(),
            CompressionMethod::Stored | CompressionMethod::Deflated
        ) {
            return Err(failure(format!("Unsupported ZIP compression: {name}")));
        }
        let size = entry.size();
        total = total.saturating_add(size);
        if total > MAX_UNPACKED_BYTES {
            return Err(failure("Orb package exceeds the unpacked size limit"));
        }
        if directory && size != 0 {
            return Err(failure(format!("ZIP directory contains data: {name}")));
        }
        let mut contents = Vec::new();
        entry
            .take(size + 1)
            .read_to_end(&mut contents)
            .map_err(failure)?;
        if contents.len() as u64 != size {
            return Err(failure(format!("Invalid ZIP entry size: {name}")));
        }
        if !directory {
            files.insert(name, contents);
        }
    }
    Ok(files)
}
