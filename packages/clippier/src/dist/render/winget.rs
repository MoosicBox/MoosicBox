//! winget manifests.
//!
//! A multi-file manifest (version, installer and default locale) laid out
//! as in `microsoft/winget-pkgs`, installing the Windows release archives as
//! portable zip packages. New versions of an existing package are submitted
//! with komac (see [`crate::dist::publish::winget`]); these files are what
//! the first submission of a package is made from.

use std::path::{Path, PathBuf};

use serde::Serialize;

use super::archive_asset;
use crate::dist::{DistDir, DistError, Result, plan::Release, target::Os, util::write_file};

/// The winget manifest schema version written.
pub const MANIFEST_VERSION: &str = "1.9.0";

/// The locale of the default locale manifest.
const LOCALE: &str = "en-US";

#[derive(Debug, Serialize)]
#[serde(rename_all = "PascalCase")]
struct VersionManifest<'a> {
    package_identifier: &'a str,
    package_version: &'a str,
    default_locale: &'a str,
    manifest_type: &'a str,
    manifest_version: &'a str,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "PascalCase")]
struct InstallerManifest<'a> {
    package_identifier: &'a str,
    package_version: &'a str,
    installer_type: &'a str,
    nested_installer_type: &'a str,
    nested_installer_files: Vec<NestedInstallerFile>,
    commands: Vec<String>,
    installers: Vec<Installer>,
    manifest_type: &'a str,
    manifest_version: &'a str,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "PascalCase")]
struct NestedInstallerFile {
    relative_file_path: String,
    portable_command_alias: String,
}

// The field names are winget's.
#[allow(clippy::struct_field_names)]
#[derive(Debug, Serialize)]
#[serde(rename_all = "PascalCase")]
struct Installer {
    architecture: &'static str,
    installer_url: String,
    installer_sha256: String,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "PascalCase")]
struct LocaleManifest<'a> {
    package_identifier: &'a str,
    package_version: &'a str,
    package_locale: &'a str,
    publisher: &'a str,
    publisher_url: String,
    package_name: &'a str,
    package_url: &'a str,
    #[serde(skip_serializing_if = "str::is_empty")]
    license: &'a str,
    short_description: &'a str,
    release_notes_url: String,
    manifest_type: &'a str,
    manifest_version: &'a str,
}

/// The directory of the manifests of `release`, under `root`:
/// `manifests/<first letter>/<Publisher>/<Name...>/<version>`.
#[must_use]
pub fn manifest_dir(root: &Path, release: &Release) -> PathBuf {
    let id = release.product().winget_id(&release.config);
    let first = id.get(..1).unwrap_or_default().to_ascii_lowercase();
    let mut dir = root.join("manifests").join(first);
    dir.extend(id.split('.'));
    dir.join(&release.plan.version)
}

/// Writes the version, installer and default locale manifests under the
/// winget manifests directory and returns their paths.
///
/// # Errors
///
/// * [`DistError::Payload`] if the release has no Windows targets or one of
///   their archives is missing
/// * [`DistError::Config`] if a manifest cannot be serialized
/// * [`DistError::Io`] if a manifest cannot be written
pub fn render(release: &Release, dist: &DistDir) -> Result<Vec<PathBuf>> {
    let product = release.product();
    let id = product.winget_id(&release.config);
    let version = release.plan.version.as_str();
    let publisher = release.config.winget.as_ref().map_or_else(
        || release.config.vendor(),
        |winget| winget.publisher.clone(),
    );

    let installers = installers(release, dist)?;

    let owner = release
        .config
        .repository
        .split('/')
        .next()
        .unwrap_or_default();
    let manifests = [
        (
            format!("{id}.yaml"),
            "version",
            yaml(&VersionManifest {
                package_identifier: &id,
                package_version: version,
                default_locale: LOCALE,
                manifest_type: "version",
                manifest_version: MANIFEST_VERSION,
            })?,
        ),
        (
            format!("{id}.installer.yaml"),
            "installer",
            yaml(&InstallerManifest {
                package_identifier: &id,
                package_version: version,
                installer_type: "zip",
                nested_installer_type: "portable",
                nested_installer_files: product
                    .bins()
                    .map(|bin| NestedInstallerFile {
                        relative_file_path: format!("{bin}.exe"),
                        portable_command_alias: bin.to_string(),
                    })
                    .collect(),
                commands: product.bins().map(str::to_string).collect(),
                installers,
                manifest_type: "installer",
                manifest_version: MANIFEST_VERSION,
            })?,
        ),
        (
            format!("{id}.locale.{LOCALE}.yaml"),
            "defaultLocale",
            yaml(&LocaleManifest {
                package_identifier: &id,
                package_version: version,
                package_locale: LOCALE,
                publisher: &publisher,
                publisher_url: format!("https://github.com/{owner}"),
                package_name: &product.id,
                package_url: &release.plan.homepage,
                license: &release.plan.license,
                short_description: &release.plan.description,
                release_notes_url: format!(
                    "{}/releases/tag/{}",
                    release.config.repository_url(),
                    release.plan.tag
                ),
                manifest_type: "defaultLocale",
                manifest_version: MANIFEST_VERSION,
            })?,
        ),
    ];

    let dir = manifest_dir(&dist.manifests("winget"), release);
    manifests
        .into_iter()
        .map(|(file, schema, body)| {
            let path = dir.join(file);
            write_file(
                &path,
                format!(
                    "# Created with clippier dist\n\
                     # yaml-language-server: $schema=https://aka.ms/winget-manifest.{schema}.{MANIFEST_VERSION}.schema.json\n\n\
                     {body}"
                ),
            )?;
            Ok(path)
        })
        .collect()
}

/// One installer per Windows target.
fn installers(release: &Release, dist: &DistDir) -> Result<Vec<Installer>> {
    let windows: Vec<_> = release
        .targets()
        .into_iter()
        .filter(|target| target.os() == Os::Windows)
        .collect();
    if windows.is_empty() {
        return Err(DistError::Payload(format!(
            "winget needs a Windows target, but `{}` builds none",
            release.plan.product
        )));
    }
    windows
        .into_iter()
        .map(|target| {
            let asset = archive_asset(release, dist, target)?;
            Ok(Installer {
                architecture: target.winget_arch(),
                installer_url: asset.url,
                installer_sha256: asset.sha256.to_ascii_uppercase(),
            })
        })
        .collect()
}

fn yaml(manifest: &impl Serialize) -> Result<String> {
    serde_yaml::to_string(manifest)
        .map_err(|error| DistError::Config(format!("serializing a winget manifest: {error}")))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dist::{archive::asset_sha256, fixtures::archived};

    #[test]
    fn manifests_install_portable_executables_from_the_zip() {
        let root = tempfile::tempdir().unwrap();
        let (release, dist) = archived(root.path());
        let paths = render(&release, &dist).unwrap();
        let dir = dist.manifests("winget").join("manifests/a/Acme/tool/1.2.3");
        assert_eq!(
            paths,
            [
                dir.join("Acme.tool.yaml"),
                dir.join("Acme.tool.installer.yaml"),
                dir.join("Acme.tool.locale.en-US.yaml"),
            ]
        );
        let read = |path: &PathBuf| std::fs::read_to_string(path).unwrap();
        let sha = asset_sha256(&dist.artifacts(), "tool-1.2.3-x86_64-pc-windows-msvc.zip")
            .unwrap()
            .to_ascii_uppercase();

        assert_eq!(
            read(&paths[0]),
            "# Created with clippier dist
# yaml-language-server: $schema=https://aka.ms/winget-manifest.version.1.9.0.schema.json

PackageIdentifier: Acme.tool
PackageVersion: 1.2.3
DefaultLocale: en-US
ManifestType: version
ManifestVersion: 1.9.0
"
        );
        assert_eq!(
            read(&paths[1]),
            format!(
                "# Created with clippier dist
# yaml-language-server: $schema=https://aka.ms/winget-manifest.installer.1.9.0.schema.json

PackageIdentifier: Acme.tool
PackageVersion: 1.2.3
InstallerType: zip
NestedInstallerType: portable
NestedInstallerFiles:
- RelativeFilePath: tool.exe
  PortableCommandAlias: tool
- RelativeFilePath: tool-helper.exe
  PortableCommandAlias: tool-helper
Commands:
- tool
- tool-helper
Installers:
- Architecture: x64
  InstallerUrl: https://github.com/acme/tool/releases/download/tool-v1.2.3/tool-1.2.3-x86_64-pc-windows-msvc.zip
  InstallerSha256: {sha}
ManifestType: installer
ManifestVersion: 1.9.0
"
            )
        );
        assert_eq!(
            read(&paths[2]),
            "# Created with clippier dist
# yaml-language-server: $schema=https://aka.ms/winget-manifest.defaultLocale.1.9.0.schema.json

PackageIdentifier: Acme.tool
PackageVersion: 1.2.3
PackageLocale: en-US
Publisher: Acme
PublisherUrl: https://github.com/acme
PackageName: tool
PackageUrl: https://github.com/acme/tool
License: MPL-2.0
ShortDescription: A tool for tests
ReleaseNotesUrl: https://github.com/acme/tool/releases/tag/tool-v1.2.3
ManifestType: defaultLocale
ManifestVersion: 1.9.0
"
        );
        for path in &paths {
            let _: serde_yaml::Value = serde_yaml::from_str(&read(path)).unwrap();
        }
    }

    #[test]
    fn values_that_look_like_other_types_are_quoted() {
        let text = yaml(&VersionManifest {
            package_identifier: "Acme.tool",
            package_version: "1.0",
            default_locale: LOCALE,
            manifest_type: "version",
            manifest_version: MANIFEST_VERSION,
        })
        .unwrap();
        assert!(text.contains("PackageVersion: '1.0'\n"), "{text}");
    }
}
