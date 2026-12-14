//! Scoop manifests.
//!
//! The manifest installs the Windows release archives and keeps itself
//! current: `checkver` finds the newest release tag of this product and
//! `autoupdate` rebuilds the URLs and reads the digests from the release's
//! `SHA256SUMS`.

use std::{collections::BTreeMap, path::PathBuf};

use serde::Serialize;

use super::{archive_asset, archive_url_template, tag_template};
use crate::dist::{
    CHECKSUMS_FILE, DistDir, DistError, Result,
    plan::Release,
    target::{Os, Target},
    util::write_file,
};

/// Scoop's placeholder for the version in `autoupdate`.
const VERSION: &str = "$version";

#[derive(Debug, Serialize)]
struct Manifest {
    version: String,
    description: String,
    homepage: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    license: String,
    architecture: BTreeMap<&'static str, Download>,
    bin: Vec<String>,
    checkver: Checkver,
    autoupdate: Autoupdate,
}

#[derive(Debug, Serialize)]
struct Download {
    url: String,
    hash: String,
}

#[derive(Debug, Serialize)]
struct Checkver {
    url: String,
    regex: String,
}

#[derive(Debug, Serialize)]
struct Autoupdate {
    architecture: BTreeMap<&'static str, AutoupdateDownload>,
}

#[derive(Debug, Serialize)]
struct AutoupdateDownload {
    url: String,
    hash: AutoupdateHash,
}

#[derive(Debug, Serialize)]
struct AutoupdateHash {
    url: String,
    regex: String,
}

/// Writes `<id>.json` under the scoop manifests directory and returns its
/// path.
///
/// # Errors
///
/// * [`DistError::Payload`] if the release has no Windows targets or one of
///   their archives is missing
/// * [`DistError::Json`] or [`DistError::Io`] if the manifest cannot be written
pub fn render(release: &Release, dist: &DistDir) -> Result<Vec<PathBuf>> {
    let path = dist
        .manifests("scoop")
        .join(format!("{}.json", release.plan.product));
    let mut json = serde_json::to_string_pretty(&manifest(release, dist)?)
        .map_err(|source| DistError::json(path.display().to_string(), source))?;
    json.push('\n');
    write_file(&path, json)?;
    Ok(vec![path])
}

/// Scoop's name of the architecture of `target`.
const fn scoop_arch(target: Target) -> &'static str {
    match target.arch() {
        crate::dist::target::Arch::X86_64 => "64bit",
        crate::dist::target::Arch::Aarch64 => "arm64",
    }
}

fn manifest(release: &Release, dist: &DistDir) -> Result<Manifest> {
    let product = release.product();
    let windows: Vec<Target> = release
        .targets()
        .into_iter()
        .filter(|target| target.os() == Os::Windows)
        .collect();
    if windows.is_empty() {
        return Err(DistError::Payload(format!(
            "Scoop needs a Windows target, but `{}` builds none",
            product.id
        )));
    }

    let mut architecture = BTreeMap::new();
    let mut autoupdate = BTreeMap::new();
    for target in &windows {
        let asset = archive_asset(release, dist, *target)?;
        architecture.insert(
            scoop_arch(*target),
            Download {
                url: asset.url,
                hash: asset.sha256,
            },
        );
        autoupdate.insert(
            scoop_arch(*target),
            AutoupdateDownload {
                url: archive_url_template(release, target, VERSION),
                hash: AutoupdateHash {
                    url: format!("$baseurl/{CHECKSUMS_FILE}"),
                    regex: "$sha256\\s+$basename".to_string(),
                },
            },
        );
    }

    // The releases API lists every product of the repository, newest first;
    // matching on the tag of this product skips the others, which a
    // `releases/latest` check would not.
    let tag_regex = regex_escape(&tag_template(release, "\u{0}")).replace('\u{0}', "([\\d.]+)");
    Ok(Manifest {
        version: release.plan.version.clone(),
        description: release.plan.description.clone(),
        homepage: release.plan.homepage.clone(),
        license: release.plan.license.clone(),
        architecture,
        bin: product.bins().map(|bin| format!("{bin}.exe")).collect(),
        checkver: Checkver {
            url: format!(
                "https://api.github.com/repos/{}/releases?per_page=100",
                release.config.repository
            ),
            regex: format!("\"tag_name\":\\s*\"{tag_regex}\""),
        },
        autoupdate: Autoupdate {
            architecture: autoupdate,
        },
    })
}

/// Escapes the regular expression metacharacters of `text`.
fn regex_escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        if "\\.+*?()|[]{}^$#".contains(c) {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dist::{archive::asset_sha256, fixtures::archived};

    #[test]
    fn manifest_installs_and_updates_the_windows_archive() {
        let root = tempfile::tempdir().unwrap();
        let (release, dist) = archived(root.path());
        let paths = render(&release, &dist).unwrap();
        assert_eq!(paths, [dist.manifests("scoop").join("tool.json")]);
        let text = std::fs::read_to_string(&paths[0]).unwrap();
        let json: serde_json::Value = serde_json::from_str(&text).unwrap();
        let archive = "tool-1.2.3-x86_64-pc-windows-msvc.zip";
        let expected = serde_json::json!({
            "version": "1.2.3",
            "description": "A tool for tests",
            "homepage": "https://github.com/acme/tool",
            "license": "MPL-2.0",
            "architecture": {
                "64bit": {
                    "url": format!("https://github.com/acme/tool/releases/download/tool-v1.2.3/{archive}"),
                    "hash": asset_sha256(&dist.artifacts(), archive).unwrap(),
                }
            },
            "bin": ["tool.exe", "tool-helper.exe"],
            "checkver": {
                "url": "https://api.github.com/repos/acme/tool/releases?per_page=100",
                "regex": r#""tag_name":\s*"tool-v([\d.]+)""#,
            },
            "autoupdate": {
                "architecture": {
                    "64bit": {
                        "url": "https://github.com/acme/tool/releases/download/tool-v$version/tool-$version-x86_64-pc-windows-msvc.zip",
                        "hash": {
                            "url": "$baseurl/SHA256SUMS",
                            "regex": r"$sha256\s+$basename",
                        }
                    }
                }
            }
        });
        assert_eq!(json, expected);
        assert!(text.starts_with("{\n  \"version\": \"1.2.3\","), "{text}");
    }

    #[test]
    fn tag_regex_escapes_metacharacters() {
        assert_eq!(regex_escape("v1.2+x"), r"v1\.2\+x");
    }
}
