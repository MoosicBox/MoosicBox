//! The `latest.json` channel manifest.
//!
//! The package host serves it as `<packages-url>/<channel>/<product>/latest.json`
//! so install scripts and updaters can find the newest release of a channel
//! and its archives without the GitHub API:
//!
//! ```json
//! {
//!   "product": "tool",
//!   "version": "1.2.3",
//!   "tag": "tool-v1.2.3",
//!   "channel": "stable",
//!   "prerelease": false,
//!   "release_url": "https://github.com/acme/tool/releases/tag/tool-v1.2.3",
//!   "assets": {
//!     "x86_64-unknown-linux-gnu": { "file": "...", "url": "...", "sha256": "..." }
//!   }
//! }
//! ```
//!
//! It is deterministic: rendering the same release twice gives the same
//! bytes.

use std::path::PathBuf;

use serde_json::{Map, json};

use crate::dist::{
    DistDir, DistError, Result, archive::asset_sha256, plan::Release, target::Target,
    util::write_file,
};

/// The manifests channel `latest.json` is written to.
pub const CHANNEL: &str = "latest";
/// The file name of the manifest.
pub const FILE: &str = "latest.json";

/// The `latest.json` of `release`, listing the archive of every target
/// that has one in the artifacts directory.
///
/// # Errors
///
/// * [`DistError::Payload`] if no target has a release archive
/// * Any error of [`asset_sha256`]
pub fn manifest(release: &Release, dist: &DistDir) -> Result<serde_json::Value> {
    let artifacts = dist.artifacts();
    let mut assets = Map::new();
    let mut targets = release.targets();
    targets.sort_by_key(Target::triple);
    for target in targets {
        let file = release.archive_name(&target);
        if !artifacts.join(&file).is_file() {
            continue;
        }
        assets.insert(
            target.triple().to_string(),
            json!({
                "file": file,
                "url": release.asset_url(&file),
                "sha256": asset_sha256(&artifacts, &file)?,
            }),
        );
    }
    if assets.is_empty() {
        return Err(DistError::Payload(format!(
            "no release archive of {} {} in {}; package the archives first",
            release.plan.product,
            release.plan.version,
            artifacts.display()
        )));
    }
    let plan = &release.plan;
    Ok(json!({
        "product": plan.product,
        "version": plan.version,
        "tag": plan.tag,
        "channel": plan.channel.name(),
        "prerelease": plan.prerelease,
        "release_url": format!(
            "{}/releases/tag/{}",
            release.config.repository_url(),
            plan.tag
        ),
        "assets": assets,
    }))
}

/// Writes `<dist>/manifests/latest/latest.json` of `release` and returns
/// its path.
///
/// # Errors
///
/// * Any error of [`manifest`]
/// * [`DistError::Json`] or [`DistError::Io`] if it cannot be written
pub fn render(release: &Release, dist: &DistDir) -> Result<Vec<PathBuf>> {
    let manifest = manifest(release, dist)?;
    let mut text =
        serde_json::to_string_pretty(&manifest).map_err(|source| DistError::json(FILE, source))?;
    text.push('\n');
    let path = dist.manifests(CHANNEL).join(FILE);
    write_file(&path, text)?;
    Ok(vec![path])
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dist::{
        archive::{write_archive, write_checksums},
        fixtures::{release, stage_all},
        target::Target,
        util::sha256_file,
    };

    #[test]
    fn lists_every_archived_target() {
        let root = tempfile::tempdir().unwrap();
        let release = release(root.path());
        let dist = DistDir::new(root.path().join("dist"));
        assert!(render(&release, &dist).is_err(), "no archives yet");

        stage_all(&release, &dist);
        let linux: Target = "x86_64-unknown-linux-gnu".parse().unwrap();
        let windows: Target = "x86_64-pc-windows-msvc".parse().unwrap();
        let tarball = write_archive(&dist.stage(&linux), &dist.artifacts()).unwrap();
        write_archive(&dist.stage(&windows), &dist.artifacts()).unwrap();
        write_checksums(&dist.artifacts()).unwrap();

        let paths = render(&release, &dist).unwrap();
        assert_eq!(paths, [dist.manifests("latest").join("latest.json")]);
        let first = std::fs::read_to_string(&paths[0]).unwrap();
        render(&release, &dist).unwrap();
        assert_eq!(first, std::fs::read_to_string(&paths[0]).unwrap());

        let json: serde_json::Value = serde_json::from_str(&first).unwrap();
        let keys: Vec<_> = json.as_object().unwrap().keys().cloned().collect();
        assert_eq!(
            keys,
            [
                "product",
                "version",
                "tag",
                "channel",
                "prerelease",
                "release_url",
                "assets"
            ]
        );
        assert_eq!(json["version"], "1.2.3");
        assert_eq!(json["channel"], "stable");
        assert_eq!(json["prerelease"], false);
        assert_eq!(
            json["release_url"],
            "https://github.com/acme/tool/releases/tag/tool-v1.2.3"
        );
        let assets = json["assets"].as_object().unwrap();
        assert_eq!(
            assets.keys().collect::<Vec<_>>(),
            ["x86_64-pc-windows-msvc", "x86_64-unknown-linux-gnu"]
        );
        let linux = &assets["x86_64-unknown-linux-gnu"];
        assert_eq!(linux["file"], "tool-1.2.3-x86_64-unknown-linux-gnu.tar.gz");
        assert_eq!(
            linux["url"],
            "https://github.com/acme/tool/releases/download/tool-v1.2.3/tool-1.2.3-x86_64-unknown-linux-gnu.tar.gz"
        );
        assert_eq!(linux["sha256"], sha256_file(&tarball).unwrap());
    }
}
