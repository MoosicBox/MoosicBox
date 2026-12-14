//! Release archives: `.tar.gz` for Unix targets and `.zip` for Windows.
//!
//! Archives are flat (every member at the root, so `cargo binstall` and the
//! install scripts find executables by name) and reproducible: members are
//! sorted and carry a fixed modification time and normalized permissions.

use std::{
    fmt::Write as _,
    fs::{self, File},
    io::{BufWriter, Write as _},
    path::{Path, PathBuf},
};

use super::{
    DistError, Result,
    error::IoContext as _,
    inventory::{INVENTORY_FILE, Inventory, verify},
    plan::archive_name,
};

/// The modification time stored in archives: 1980-01-01, the earliest time
/// a zip archive can represent.
const ARCHIVE_MTIME: u64 = 315_532_800;

/// Writes the release archive of the verified payload in `stage` into
/// `out_dir` and returns its path.
///
/// # Errors
///
/// * Any error of [`verify`]
/// * [`DistError::Io`] or [`DistError::Zip`] if writing fails
pub fn write_archive(stage: &Path, out_dir: &Path) -> Result<PathBuf> {
    let inventory = verify(stage)?;
    fs::create_dir_all(out_dir).context(|| format!("creating {}", out_dir.display()))?;
    let path = out_dir.join(archive_name(
        &inventory.product,
        &inventory.version,
        &inventory.target,
    ));
    let mut members: Vec<(String, bool)> = inventory
        .artifacts
        .iter()
        .map(|artifact| (artifact.relative_path.clone(), artifact.executable))
        .chain(std::iter::once((INVENTORY_FILE.to_string(), false)))
        .collect();
    members.sort();
    if inventory.target.is_unix() {
        write_tar_gz(stage, &members, &path)?;
    } else {
        write_zip(stage, &members, &path)?;
    }
    Ok(path)
}

fn write_tar_gz(stage: &Path, members: &[(String, bool)], path: &Path) -> Result<()> {
    let file = File::create(path).context(|| format!("creating {}", path.display()))?;
    let encoder = flate2::GzBuilder::new()
        .mtime(0)
        .write(BufWriter::new(file), flate2::Compression::best());
    let mut builder = tar::Builder::new(encoder);
    builder.mode(tar::HeaderMode::Deterministic);
    for (name, executable) in members {
        let source = stage.join(name);
        let data = fs::read(&source).context(|| format!("reading {}", source.display()))?;
        let mut header = tar::Header::new_gnu();
        header.set_size(data.len() as u64);
        header.set_mode(if *executable { 0o755 } else { 0o644 });
        header.set_mtime(ARCHIVE_MTIME);
        header.set_uid(0);
        header.set_gid(0);
        header.set_entry_type(tar::EntryType::Regular);
        header.set_cksum();
        builder
            .append_data(&mut header, name, data.as_slice())
            .context(|| format!("adding {name} to {}", path.display()))?;
    }
    let encoder = builder
        .into_inner()
        .context(|| format!("finishing {}", path.display()))?;
    let mut writer = encoder
        .finish()
        .context(|| format!("compressing {}", path.display()))?;
    writer
        .flush()
        .context(|| format!("writing {}", path.display()))
}

fn write_zip(stage: &Path, members: &[(String, bool)], path: &Path) -> Result<()> {
    let file = File::create(path).context(|| format!("creating {}", path.display()))?;
    let mut zip = zip::ZipWriter::new(BufWriter::new(file));
    for (name, executable) in members {
        let source = stage.join(name);
        let data = fs::read(&source).context(|| format!("reading {}", source.display()))?;
        let options = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Deflated)
            .last_modified_time(zip::DateTime::default())
            .unix_permissions(if *executable { 0o755 } else { 0o644 });
        zip.start_file(name.as_str(), options)?;
        zip.write_all(&data)
            .context(|| format!("adding {name} to {}", path.display()))?;
    }
    let mut writer = zip.finish()?;
    writer
        .flush()
        .context(|| format!("writing {}", path.display()))
}

/// Writes `SHA256SUMS` listing every file in `dir` (except itself), sorted
/// by name, in the format `sha256sum --check` reads.
///
/// # Errors
///
/// * [`DistError::Io`] if the directory cannot be read or written
/// * [`DistError::Payload`] if a file name is not UTF-8 or contains whitespace
pub fn write_checksums(dir: &Path) -> Result<PathBuf> {
    let mut names = Vec::new();
    for entry in fs::read_dir(dir).context(|| format!("reading {}", dir.display()))? {
        let entry = entry.context(|| format!("reading {}", dir.display()))?;
        if !entry
            .file_type()
            .context(|| format!("inspecting {}", entry.path().display()))?
            .is_file()
        {
            continue;
        }
        let name = entry.file_name().into_string().map_err(|name| {
            DistError::Payload(format!("non-UTF-8 asset {}", name.to_string_lossy()))
        })?;
        if name == super::CHECKSUMS_FILE {
            continue;
        }
        if name.contains(char::is_whitespace) {
            return Err(DistError::Payload(format!(
                "asset name `{name}` has whitespace"
            )));
        }
        names.push(name);
    }
    names.sort();
    let mut text = String::new();
    for name in names {
        let digest = super::util::sha256_file(&dir.join(&name))?;
        writeln!(text, "{digest}  {name}").expect("writing to a String cannot fail");
    }
    let path = dir.join(super::CHECKSUMS_FILE);
    fs::write(&path, text).context(|| format!("writing {}", path.display()))?;
    Ok(path)
}

/// Reads a `SHA256SUMS` file into `(file name, digest)` pairs.
///
/// # Errors
///
/// * [`DistError::Io`] if it cannot be read
/// * [`DistError::Payload`] if a line is malformed
pub fn read_checksums(path: &Path) -> Result<Vec<(String, String)>> {
    let text = fs::read_to_string(path).context(|| format!("reading {}", path.display()))?;
    text.lines()
        .filter(|line| !line.trim().is_empty())
        .map(|line| {
            let (digest, name) = line
                .split_once("  ")
                .or_else(|| line.split_once(" *"))
                .ok_or_else(|| DistError::Payload(format!("malformed checksum line `{line}`")))?;
            if digest.len() != 64 || !digest.bytes().all(|b| b.is_ascii_hexdigit()) {
                return Err(DistError::Payload(format!(
                    "malformed checksum line `{line}`"
                )));
            }
            Ok((name.to_string(), digest.to_ascii_lowercase()))
        })
        .collect()
}

/// The digest of release asset `name` in `dir`: read from `SHA256SUMS` if
/// it lists it, otherwise computed from the file.
///
/// # Errors
///
/// * [`DistError::Payload`] if the asset is neither listed nor present
pub fn asset_sha256(dir: &Path, name: &str) -> Result<String> {
    let sums = dir.join(super::CHECKSUMS_FILE);
    if sums.is_file()
        && let Some((_, digest)) = read_checksums(&sums)?.into_iter().find(|(n, _)| n == name)
    {
        return Ok(digest);
    }
    let path = dir.join(name);
    if path.is_file() {
        super::util::sha256_file(&path)
    } else {
        Err(DistError::Payload(format!(
            "release asset {} is missing; package it first",
            path.display()
        )))
    }
}

/// The inventory of a staged payload, for callers that only need metadata.
///
/// # Errors
///
/// * Any error of [`verify`]
pub fn staged_inventory(stage: &Path) -> Result<Inventory> {
    verify(stage)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dist::{
        DistDir,
        fixtures::{release, stage_all},
        target::Target,
    };
    use std::io::Read as _;

    #[test]
    fn archives_are_flat_reproducible_and_listed_in_checksums() {
        let root = tempfile::tempdir().unwrap();
        let release = release(root.path());
        let dist = DistDir::new(root.path().join("dist"));
        stage_all(&release, &dist);
        let linux: Target = "x86_64-unknown-linux-gnu".parse().unwrap();
        let windows: Target = "x86_64-pc-windows-msvc".parse().unwrap();

        let tarball = write_archive(&dist.stage(&linux), &dist.artifacts()).unwrap();
        assert_eq!(
            tarball.file_name().unwrap(),
            "tool-1.2.3-x86_64-unknown-linux-gnu.tar.gz"
        );
        let first = fs::read(&tarball).unwrap();
        fs::remove_file(&tarball).unwrap();
        write_archive(&dist.stage(&linux), &dist.artifacts()).unwrap();
        assert_eq!(
            first,
            fs::read(&tarball).unwrap(),
            "archives are reproducible"
        );

        let decoder = flate2::read::GzDecoder::new(first.as_slice());
        let mut archive = tar::Archive::new(decoder);
        let mut names = Vec::new();
        for entry in archive.entries().unwrap() {
            let entry = entry.unwrap();
            let path = entry.path().unwrap().to_string_lossy().into_owned();
            if path == "tool" {
                assert_eq!(entry.header().mode().unwrap(), 0o755);
            }
            names.push(path);
        }
        assert_eq!(names, ["LICENSE", "artifacts.json", "tool", "tool-helper"]);

        let zip_path = write_archive(&dist.stage(&windows), &dist.artifacts()).unwrap();
        let mut zip = zip::ZipArchive::new(File::open(&zip_path).unwrap()).unwrap();
        let mut exe = String::new();
        zip.by_name("tool.exe")
            .unwrap()
            .read_to_string(&mut exe)
            .unwrap();
        assert!(exe.contains("x86_64-pc-windows-msvc"));

        let sums = write_checksums(&dist.artifacts()).unwrap();
        let entries = read_checksums(&sums).unwrap();
        assert_eq!(entries.len(), 2);
        assert_eq!(
            asset_sha256(&dist.artifacts(), "tool-1.2.3-x86_64-pc-windows-msvc.zip").unwrap(),
            crate::dist::util::sha256_file(&zip_path).unwrap()
        );
        assert!(asset_sha256(&dist.artifacts(), "missing.zip").is_err());
    }
}
