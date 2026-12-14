//! Arch User Repository `-bin` packages.
//!
//! The package repackages the Linux release archives (the GNU build of each
//! architecture when there is one) and, for service products, installs the
//! same systemd unit, sysusers.d and tmpfiles.d files as the deb and rpm
//! packages. `.SRCINFO` is generated alongside, in the exact format of
//! `makepkg --printsrcinfo`, so publishing needs no Arch tooling.

use std::{fmt::Write as _, path::PathBuf};

use sha2::{Digest as _, Sha256};

use super::{ArchiveAsset, archive_asset};
use crate::dist::{
    DistDir, DistError, ProductKind, Result,
    package::service,
    plan::Release,
    target::{Arch, linux_package_target},
    util::{hex, shell_quote, write_file},
};

/// The AUR package name of `release`.
#[must_use]
pub fn package_name(release: &Release) -> String {
    format!("{}-bin", release.plan.product)
}

/// The `pkgver` of a release version: `-` is not allowed in it.
#[must_use]
pub fn pkgver(version: &str) -> String {
    version.replace('-', "_")
}

/// A file shipped next to the PKGBUILD and installed by it.
struct LocalSource {
    name: String,
    contents: String,
    installed: String,
}

/// Everything the PKGBUILD and `.SRCINFO` are written from.
struct Package {
    name: String,
    pkgver: String,
    pkgdesc: String,
    url: String,
    license: String,
    depends: Vec<String>,
    optdepends: Vec<String>,
    provides: String,
    local: Vec<LocalSource>,
    archives: Vec<(&'static str, ArchiveAsset)>,
}

impl Package {
    fn new(release: &Release, dist: &DistDir) -> Result<Self> {
        let product = release.product();
        let targets = release.targets();
        let archives = [Arch::X86_64, Arch::Aarch64]
            .into_iter()
            .filter_map(|arch| linux_package_target(&targets, arch))
            .map(|target| {
                let arch = target.linux_arch().expect("Linux targets have an arch");
                Ok((arch, archive_asset(release, dist, target)?))
            })
            .collect::<Result<Vec<_>>>()?;
        if archives.is_empty() {
            return Err(DistError::Payload(format!(
                "the AUR package needs a Linux target, but `{}` builds none",
                product.id
            )));
        }

        // GNU builds link against glibc and Rust's unwinder in libgcc_s.
        let mut depends = Vec::new();
        if archives.iter().any(|(_, asset)| !asset.target.is_musl()) {
            depends.extend(["gcc-libs".to_string(), "glibc".to_string()]);
        }
        for depend in &product.linux.arch_depends {
            if !depends.contains(depend) {
                depends.push(depend.clone());
            }
        }

        let local = if product.kind == ProductKind::Service {
            let id = &product.id;
            vec![
                LocalSource {
                    name: format!("{id}.service"),
                    contents: service::systemd_unit(release),
                    installed: service::unit_path(release),
                },
                LocalSource {
                    name: format!("{id}.sysusers"),
                    contents: service::sysusers(release),
                    installed: service::sysusers_path(release),
                },
                LocalSource {
                    name: format!("{id}.tmpfiles"),
                    contents: service::tmpfiles(release),
                    installed: service::tmpfiles_path(release),
                },
            ]
        } else {
            Vec::new()
        };

        Ok(Self {
            name: package_name(release),
            pkgver: pkgver(&release.plan.version),
            pkgdesc: release.plan.description.clone(),
            url: release.plan.homepage.clone(),
            license: if release.plan.license.is_empty() {
                "LicenseRef-unknown".to_string()
            } else {
                release.plan.license.clone()
            },
            depends,
            optdepends: product.linux.arch_optdepends.clone(),
            provides: product.id.clone(),
            local,
            archives,
        })
    }

    fn arches(&self) -> impl Iterator<Item = &'static str> + '_ {
        self.archives.iter().map(|(arch, _)| *arch)
    }

    fn local_sha256sums(&self) -> Vec<String> {
        self.local
            .iter()
            .map(|source| hex(&Sha256::digest(source.contents.as_bytes())))
            .collect()
    }
}

/// Writes `PKGBUILD`, `.SRCINFO` and, for services, the unit, sysusers.d and
/// tmpfiles.d sources into the `<id>-bin` directory of the aur manifests
/// and returns their paths.
///
/// # Errors
///
/// * [`DistError::Payload`] if the release has no Linux targets or one of
///   their archives is missing
/// * [`DistError::Io`] if a file cannot be written
pub fn render(release: &Release, dist: &DistDir) -> Result<Vec<PathBuf>> {
    let package = Package::new(release, dist)?;
    let dir = dist.manifests("aur").join(&package.name);
    let mut files = vec![
        ("PKGBUILD".to_string(), pkgbuild(release, &package)),
        (".SRCINFO".to_string(), srcinfo(&package)),
    ];
    files.extend(
        package
            .local
            .iter()
            .map(|source| (source.name.clone(), source.contents.clone())),
    );
    files
        .into_iter()
        .map(|(name, contents)| {
            let path = dir.join(name);
            write_file(&path, contents)?;
            Ok(path)
        })
        .collect()
}

/// A bash array of single-quoted words.
fn array(words: impl IntoIterator<Item = impl AsRef<str>>) -> String {
    let words: Vec<String> = words
        .into_iter()
        .map(|word| shell_quote(word.as_ref()))
        .collect();
    format!("({})", words.join(" "))
}

fn pkgbuild(release: &Release, package: &Package) -> String {
    let product = release.product();
    let mut out = String::new();
    let mut line = |text: &str| {
        let _ = writeln!(out, "{text}");
    };
    line(&format!("# Maintainer: {}", release.config.maintainer));
    line("# Generated by clippier dist");
    line("");
    line(&format!("pkgname={}", package.name));
    line(&format!("pkgver={}", package.pkgver));
    line("pkgrel=1");
    line(&format!("pkgdesc={}", shell_quote(&package.pkgdesc)));
    line(&format!("arch={}", array(package.arches())));
    line(&format!("url={}", shell_quote(&package.url)));
    line(&format!("license={}", array([&package.license])));
    if !package.depends.is_empty() {
        line(&format!("depends={}", array(&package.depends)));
    }
    if !package.optdepends.is_empty() {
        line(&format!("optdepends={}", array(&package.optdepends)));
    }
    line(&format!("provides={}", array([&package.provides])));
    line(&format!("conflicts={}", array([&package.provides])));
    line("options=('!strip' '!debug')");
    if !package.local.is_empty() {
        line(&format!(
            "source={}",
            array(package.local.iter().map(|source| &source.name))
        ));
        line(&format!("sha256sums={}", array(package.local_sha256sums())));
    }
    for (arch, asset) in &package.archives {
        line(&format!(
            "source_{arch}={}",
            array([format!("{}::{}", asset.name, asset.url)])
        ));
        line(&format!("sha256sums_{arch}={}", array([&asset.sha256])));
    }
    line("");
    line("package() {");
    for bin in product.bins() {
        line(&format!(
            "  install -Dm755 {} \"$pkgdir/usr/bin/{bin}\"",
            shell_quote(bin)
        ));
    }
    for source in &package.local {
        line(&format!(
            "  install -Dm644 {} \"$pkgdir{}\"",
            shell_quote(&source.name),
            source.installed
        ));
    }
    for license in &release.config.license_files {
        if let Some(name) = license.file_name().and_then(|name| name.to_str()) {
            line(&format!(
                "  install -Dm644 {} \"$pkgdir/usr/share/licenses/{}/{name}\"",
                shell_quote(name),
                product.id
            ));
        }
    }
    line("}");
    out
}

/// The `.SRCINFO` of `package`, as `makepkg --printsrcinfo` prints it.
fn srcinfo(package: &Package) -> String {
    let mut out = String::new();
    let mut field = |key: &str, value: &str| {
        let _ = writeln!(out, "\t{key} = {value}");
    };
    field("pkgdesc", &package.pkgdesc);
    field("pkgver", &package.pkgver);
    field("pkgrel", "1");
    field("url", &package.url);
    for arch in package.arches() {
        field("arch", arch);
    }
    field("license", &package.license);
    for depend in &package.depends {
        field("depends", depend);
    }
    for optdepend in &package.optdepends {
        field("optdepends", optdepend);
    }
    field("provides", &package.provides);
    field("conflicts", &package.provides);
    field("options", "!strip");
    field("options", "!debug");
    for source in &package.local {
        field("source", &source.name);
    }
    for sum in package.local_sha256sums() {
        field("sha256sums", &sum);
    }
    for (arch, asset) in &package.archives {
        field(
            &format!("source_{arch}"),
            &format!("{}::{}", asset.name, asset.url),
        );
        field(&format!("sha256sums_{arch}"), &asset.sha256);
    }
    format!(
        "pkgbase = {}\n{out}\npkgname = {}\n",
        package.name, package.name
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dist::{archive::asset_sha256, fixtures::archived};

    #[test]
    fn package_of_a_service() {
        let root = tempfile::tempdir().unwrap();
        let (release, dist) = archived(root.path());
        let paths = render(&release, &dist).unwrap();
        let dir = dist.manifests("aur").join("tool-bin");
        assert_eq!(
            paths,
            [
                "PKGBUILD",
                ".SRCINFO",
                "tool.service",
                "tool.sysusers",
                "tool.tmpfiles"
            ]
            .map(|name| dir.join(name))
        );
        let read = |name: &str| std::fs::read_to_string(dir.join(name)).unwrap();
        let sha = |triple: &str| {
            asset_sha256(&dist.artifacts(), &format!("tool-1.2.3-{triple}.tar.gz")).unwrap()
        };
        let local = |name: &str| hex(&Sha256::digest(read(name).as_bytes()));
        let url = "https://github.com/acme/tool/releases/download/tool-v1.2.3";
        assert_eq!(
            read("PKGBUILD"),
            format!(
                "# Maintainer: Acme <dev@acme.test>
# Generated by clippier dist

pkgname=tool-bin
pkgver=1.2.3
pkgrel=1
pkgdesc='A tool for tests'
arch=('x86_64' 'aarch64')
url='https://github.com/acme/tool'
license=('MPL-2.0')
depends=('gcc-libs' 'glibc')
provides=('tool')
conflicts=('tool')
options=('!strip' '!debug')
source=('tool.service' 'tool.sysusers' 'tool.tmpfiles')
sha256sums=('{}' '{}' '{}')
source_x86_64=('tool-1.2.3-x86_64-unknown-linux-gnu.tar.gz::{url}/tool-1.2.3-x86_64-unknown-linux-gnu.tar.gz')
sha256sums_x86_64=('{}')
source_aarch64=('tool-1.2.3-aarch64-unknown-linux-gnu.tar.gz::{url}/tool-1.2.3-aarch64-unknown-linux-gnu.tar.gz')
sha256sums_aarch64=('{}')

package() {{
  install -Dm755 'tool' \"$pkgdir/usr/bin/tool\"
  install -Dm755 'tool-helper' \"$pkgdir/usr/bin/tool-helper\"
  install -Dm644 'tool.service' \"$pkgdir/usr/lib/systemd/system/tool.service\"
  install -Dm644 'tool.sysusers' \"$pkgdir/usr/lib/sysusers.d/tool.conf\"
  install -Dm644 'tool.tmpfiles' \"$pkgdir/usr/lib/tmpfiles.d/tool.conf\"
  install -Dm644 'LICENSE' \"$pkgdir/usr/share/licenses/tool/LICENSE\"
}}
",
                local("tool.service"),
                local("tool.sysusers"),
                local("tool.tmpfiles"),
                sha("x86_64-unknown-linux-gnu"),
                sha("aarch64-unknown-linux-gnu"),
            )
        );
        let srcinfo = read(".SRCINFO");
        assert!(srcinfo.starts_with("pkgbase = tool-bin\n\tpkgdesc = A tool for tests\n"));
        assert!(srcinfo.ends_with("\n\npkgname = tool-bin\n"));
        assert_eq!(read("tool.service"), service::systemd_unit(&release));
    }

    #[test]
    fn pkgver_has_no_hyphens() {
        assert_eq!(pkgver("1.2.3-nightly.20261214"), "1.2.3_nightly.20261214");
    }
}
