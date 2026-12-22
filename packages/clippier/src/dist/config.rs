//! The `[dist]` section of `clippier.toml`.
//!
//! ```toml
//! [dist]
//! repository = "MoosicBox/MoosicBox"
//! maintainer = "Jane Doe <jane@example.com>"
//! packages-url = "https://packages.example.com/moosicbox"
//!
//! [dist.npm]
//! scope = "@moosicbox"
//!
//! [dist.homebrew]
//! tap = "MoosicBox/homebrew-tap"
//!
//! [[dist.products]]
//! id = "openport"
//! package = "openport"
//! formats = ["archive", "deb", "rpm", "npm", "homebrew"]
//! ```

use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Path, PathBuf},
};

use serde::{Deserialize, Serialize};

use super::{
    DistError, Result,
    target::{DEFAULT_TARGETS, Target},
};

/// The configuration file `[dist]` is read from.
pub const CONFIG_FILE: &str = "clippier.toml";

/// The default release tag template of a product.
pub const DEFAULT_TAG: &str = "{id}-v{version}";

/// The placeholder of a service's state directory in configured values.
#[allow(clippy::literal_string_with_formatting_args)]
pub const STATE_DIR_PLACEHOLDER: &str = "{state_dir}";

/// The placeholder of the version in tag templates.
#[allow(clippy::literal_string_with_formatting_args)]
pub const VERSION_PLACEHOLDER: &str = "{version}";

/// A distribution channel or artifact format a product is released through.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Format {
    /// `.tar.gz` (Unix) and `.zip` (Windows) archives on the GitHub release.
    Archive,
    /// Debian packages, and an apt repository.
    Deb,
    /// RPM packages, and a yum/dnf repository.
    Rpm,
    /// Alpine packages.
    Apk,
    /// npm packages with one optional dependency per platform.
    Npm,
    /// A Homebrew formula in a tap.
    Homebrew,
    /// A Scoop manifest in a bucket.
    Scoop,
    /// winget manifests (portable zip installers).
    Winget,
    /// An Arch User Repository `-bin` package.
    Aur,
    /// A Nix derivation of the prebuilt binaries.
    Nix,
    /// A multi-platform OCI image build context.
    Oci,
    /// `cargo binstall` metadata pointing at the release archives.
    Binstall,
    /// `curl | sh` and PowerShell install scripts.
    Installer,
}

impl Format {
    /// Every format, in pipeline order.
    pub const ALL: &[Self] = &[
        Self::Archive,
        Self::Deb,
        Self::Rpm,
        Self::Apk,
        Self::Npm,
        Self::Homebrew,
        Self::Scoop,
        Self::Winget,
        Self::Aur,
        Self::Nix,
        Self::Oci,
        Self::Binstall,
        Self::Installer,
    ];

    /// Whether this format is built from the release archives, so it needs
    /// [`Format::Archive`] too.
    #[must_use]
    pub const fn needs_archives(self) -> bool {
        matches!(
            self,
            Self::Homebrew
                | Self::Scoop
                | Self::Winget
                | Self::Aur
                | Self::Nix
                | Self::Binstall
                | Self::Installer
        )
    }
}

/// What kind of executable a product is.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ProductKind {
    /// A command-line tool.
    #[default]
    Cli,
    /// A long-running service: Linux packages install a systemd unit, a
    /// system user and a state directory; Homebrew gets a `service` block.
    Service,
}

/// The `[dist]` section of `clippier.toml`.
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct DistConfig {
    /// The GitHub repository releases are published to, as `owner/name`.
    pub repository: String,
    /// Package maintainer, as `Name <email>`.
    pub maintainer: String,
    /// Vendor shown in Linux packages; defaults to the maintainer's name.
    #[serde(default)]
    pub vendor: Option<String>,
    /// Project homepage; defaults to each package's `homepage`, then the
    /// GitHub repository.
    #[serde(default)]
    pub homepage: Option<String>,
    /// Base URL of the self-hosted package host (apt/rpm repositories,
    /// install scripts, `latest.json`), without a trailing slash.
    #[serde(default)]
    pub packages_url: Option<String>,
    /// Target triples released by default.
    #[serde(default = "default_targets")]
    pub targets: Vec<Target>,
    /// License files, relative to the workspace root, included in every
    /// payload.
    #[serde(default)]
    pub license_files: Vec<PathBuf>,
    /// npm settings.
    #[serde(default)]
    pub npm: NpmConfig,
    /// Homebrew settings.
    #[serde(default)]
    pub homebrew: Option<HomebrewConfig>,
    /// Scoop settings.
    #[serde(default)]
    pub scoop: Option<ScoopConfig>,
    /// winget settings.
    #[serde(default)]
    pub winget: Option<WingetConfig>,
    /// The released products.
    #[serde(default)]
    pub products: Vec<ProductConfig>,
}

fn default_targets() -> Vec<Target> {
    DEFAULT_TARGETS
        .iter()
        .map(|triple| triple.parse().expect("default targets are supported"))
        .collect()
}

/// Workspace-wide npm settings.
#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct NpmConfig {
    /// The scope platform packages are published under, such as `@moosicbox`.
    #[serde(default)]
    pub scope: Option<String>,
}

/// Homebrew tap settings.
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct HomebrewConfig {
    /// The tap repository, as `owner/homebrew-name`.
    pub tap: String,
}

/// Scoop bucket settings.
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct ScoopConfig {
    /// The bucket repository, as `owner/name`.
    pub bucket: String,
}

/// winget settings.
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct WingetConfig {
    /// The publisher shown in winget, and the first part of identifiers.
    pub publisher: String,
}

/// One released product: one or more executables versioned and tagged
/// together, of one Cargo package unless [`Self::bin_packages`] says
/// otherwise.
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct ProductConfig {
    /// The product id: package, formula and archive name.
    pub id: String,
    /// The Cargo package that builds it.
    pub package: String,
    /// The executables shipped; defaults to `[id]`.
    #[serde(default)]
    pub bins: Vec<String>,
    /// The Cargo packages of the bins that [`Self::package`] does not build,
    /// by bin. Each such package is built on its own with its default
    /// features; `features` and `no-default-features` are `package`'s.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub bin_packages: BTreeMap<String, String>,
    /// One-line description; defaults to the package description.
    #[serde(default)]
    pub description: Option<String>,
    /// Kind of product.
    #[serde(default)]
    pub kind: ProductKind,
    /// Release tag template; `{id}` and `{version}` are substituted.
    #[serde(default)]
    pub tag: Option<String>,
    /// Cargo features to enable.
    #[serde(default)]
    pub features: Vec<String>,
    /// Build without the package's default features.
    #[serde(default)]
    pub no_default_features: bool,
    /// Targets to release; defaults to `[dist] targets`.
    #[serde(default)]
    pub targets: Option<Vec<Target>>,
    /// Formats and channels to release through.
    pub formats: BTreeSet<Format>,
    /// Extra files, relative to the workspace root, added to the payload.
    #[serde(default)]
    pub extra_files: Vec<PathBuf>,
    /// Linux package relationships.
    #[serde(default)]
    pub linux: LinuxPackageConfig,
    /// Service settings, for [`ProductKind::Service`].
    #[serde(default)]
    pub service: Option<ServiceConfig>,
    /// npm package names.
    #[serde(default)]
    pub npm: ProductNpmConfig,
    /// OCI image settings.
    #[serde(default)]
    pub oci: OciConfig,
    /// winget identifier; defaults to `<publisher>.<id>`.
    #[serde(default)]
    pub winget_id: Option<String>,
}

/// Dependencies and relationships of Linux packages.
#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct LinuxPackageConfig {
    /// Debian package dependencies.
    #[serde(default)]
    pub deb_depends: Vec<String>,
    /// Debian recommended packages.
    #[serde(default)]
    pub deb_recommends: Vec<String>,
    /// RPM package dependencies.
    #[serde(default)]
    pub rpm_depends: Vec<String>,
    /// RPM weak dependencies (`Recommends:`).
    #[serde(default)]
    pub rpm_recommends: Vec<String>,
    /// Alpine package dependencies.
    #[serde(default)]
    pub apk_depends: Vec<String>,
    /// Arch Linux package dependencies.
    #[serde(default)]
    pub arch_depends: Vec<String>,
    /// Arch Linux optional dependencies, as `name: why`.
    #[serde(default)]
    pub arch_optdepends: Vec<String>,
}

/// How a [`ProductKind::Service`] runs.
#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct ServiceConfig {
    /// The executable the service runs; defaults to the first bin.
    #[serde(default)]
    pub bin: Option<String>,
    /// Arguments passed to it.
    #[serde(default)]
    pub args: Vec<String>,
    /// Environment of the service. `{state_dir}` is substituted.
    #[serde(default)]
    pub environment: BTreeMap<String, String>,
    /// The system user (and group) it runs as; defaults to the product id.
    #[serde(default)]
    pub user: Option<String>,
    /// Its state directory; defaults to `/var/lib/<id>`.
    #[serde(default)]
    pub state_dir: Option<String>,
    /// The unit description; defaults to the product description.
    #[serde(default)]
    pub description: Option<String>,
}

/// npm names of one product.
#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct ProductNpmConfig {
    /// The main package name; defaults to `{scope}/{id}`, or the product id
    /// without a scope.
    #[serde(default)]
    pub name: Option<String>,
    /// Template of platform package names; `{scope}`, `{id}` and
    /// `{platform}` are substituted. Defaults to `{scope}/{id}-{platform}`,
    /// or `{id}-{platform}` without a scope.
    #[serde(default)]
    pub platform_package: Option<String>,
    /// More names the main package is also published under, each with the
    /// same launchers and platform dependencies (such as `@bmux/cli` beside
    /// `bmux`).
    #[serde(default)]
    pub aliases: Vec<String>,
}

/// OCI image settings of one product.
#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct OciConfig {
    /// Base image; defaults to `debian:bookworm-slim` for GNU builds and
    /// `scratch`-like `gcr.io/distroless/static-debian12` for musl builds.
    #[serde(default)]
    pub base: Option<String>,
    /// Debian packages installed into a Debian-based image.
    #[serde(default)]
    pub packages: Vec<String>,
    /// Exposed ports.
    #[serde(default)]
    pub expose: Vec<u16>,
    /// Volumes.
    #[serde(default)]
    pub volumes: Vec<String>,
    /// Image environment.
    #[serde(default)]
    pub environment: BTreeMap<String, String>,
    /// Arguments appended to the entrypoint.
    #[serde(default)]
    pub args: Vec<String>,
}

#[derive(Deserialize)]
struct ConfigDocument {
    #[serde(default)]
    dist: Option<DistConfig>,
}

impl DistConfig {
    /// Loads `[dist]` from `clippier.toml` in `workspace_root`.
    ///
    /// # Errors
    ///
    /// * [`DistError::Io`] if the file cannot be read
    /// * [`DistError::ConfigParse`] if it is not valid TOML for this schema
    /// * [`DistError::Config`] if it has no `[dist]` section or is inconsistent
    pub fn load(workspace_root: &Path) -> Result<Self> {
        let path = workspace_root.join(CONFIG_FILE);
        let text = fs::read_to_string(&path)
            .map_err(|source| DistError::io(format!("reading {}", path.display()), source))?;
        Self::parse(&text, &path)
    }

    /// Parses `[dist]` from the text of a `clippier.toml`.
    ///
    /// # Errors
    ///
    /// * [`DistError::ConfigParse`] if it is not valid TOML for this schema
    /// * [`DistError::Config`] if it has no `[dist]` section or is inconsistent
    pub fn parse(text: &str, path: &Path) -> Result<Self> {
        let document: ConfigDocument =
            toml::from_str(text).map_err(|source| DistError::ConfigParse {
                path: path.to_path_buf(),
                source: Box::new(source),
            })?;
        let config = document.dist.ok_or_else(|| {
            DistError::Config(format!("{} has no [dist] section", path.display()))
        })?;
        config.validate()?;
        Ok(config)
    }

    /// Checks the configuration for inconsistencies serde cannot express.
    ///
    /// # Errors
    ///
    /// * [`DistError::Config`] describing the first problem found
    pub fn validate(&self) -> Result<()> {
        let invalid = |message: String| Err(DistError::Config(message));
        if self.repository.split('/').count() != 2 || self.repository.split('/').any(str::is_empty)
        {
            return invalid(format!(
                "repository `{}` must be `owner/name`",
                self.repository
            ));
        }
        if let Some(scope) = &self.npm.scope
            && (!scope.starts_with('@') || scope.len() < 2 || scope.contains('/'))
        {
            return invalid(format!("npm scope `{scope}` must look like `@name`"));
        }
        let mut ids = BTreeSet::new();
        for product in &self.products {
            if !is_safe_name(&product.id) {
                return invalid(format!(
                    "product id `{}` must be lowercase letters, digits and `-`",
                    product.id
                ));
            }
            if !ids.insert(&product.id) {
                return invalid(format!("product `{}` is defined twice", product.id));
            }
            if product.formats.is_empty() {
                return invalid(format!("product `{}` has no formats", product.id));
            }
            for bin in product.bins() {
                if !is_safe_file_name(bin) {
                    return invalid(format!(
                        "product `{}` bin `{bin}` is not a safe file name",
                        product.id
                    ));
                }
            }
            if let Some(bin) = product
                .bin_packages
                .keys()
                .find(|bin| !product.bins().any(|b| b == *bin))
            {
                return invalid(format!(
                    "product `{}` bin-packages names `{bin}`, which is not one of its bins",
                    product.id
                ));
            }
            if !product
                .bins()
                .any(|bin| product.bin_package(bin) == product.package)
            {
                return invalid(format!(
                    "product `{}` ships no bin of its package `{}`",
                    product.id, product.package
                ));
            }
            if let Some(format) = product
                .formats
                .iter()
                .find(|format| format.needs_archives())
                && !product.formats.contains(&Format::Archive)
            {
                return invalid(format!(
                    "product `{}` format `{}` is built from release archives; add \"archive\"",
                    product.id,
                    format_name(*format)
                ));
            }
            for (format, channel) in [
                (Format::Homebrew, self.homebrew.is_some()),
                (Format::Scoop, self.scoop.is_some()),
                (Format::Winget, self.winget.is_some()),
            ] {
                if product.formats.contains(&format) && !channel {
                    return invalid(format!(
                        "product `{}` uses `{}` but [dist.{}] is not configured",
                        product.id,
                        format_name(format),
                        format_name(format)
                    ));
                }
            }
            if product.service.is_some() && product.kind != ProductKind::Service {
                return invalid(format!(
                    "product `{}` has [service] settings but is not kind = \"service\"",
                    product.id
                ));
            }
            if let Some(service) = &product.service
                && let Some(bin) = &service.bin
                && !product.bins().any(|b| b == bin)
            {
                return invalid(format!(
                    "product `{}` service bin `{bin}` is not one of its bins",
                    product.id
                ));
            }
            if product.targets.as_ref().is_some_and(Vec::is_empty) {
                return invalid(format!("product `{}` has an empty target list", product.id));
            }
        }
        Ok(())
    }

    /// The product named `id`.
    ///
    /// # Errors
    ///
    /// * [`DistError::UnknownProduct`] if no product has that id
    pub fn product(&self, id: &str) -> Result<&ProductConfig> {
        self.products
            .iter()
            .find(|product| product.id == id)
            .ok_or_else(|| DistError::UnknownProduct(id.to_string()))
    }

    /// The `https://github.com/owner/name` URL of the repository.
    #[must_use]
    pub fn repository_url(&self) -> String {
        format!("https://github.com/{}", self.repository)
    }

    /// The vendor shown in Linux packages.
    #[must_use]
    pub fn vendor(&self) -> String {
        self.vendor.clone().unwrap_or_else(|| {
            self.maintainer
                .split('<')
                .next()
                .unwrap_or(&self.maintainer)
                .trim()
                .to_string()
        })
    }
}

impl ProductConfig {
    /// The shipped executables.
    pub fn bins(&self) -> impl Iterator<Item = &str> {
        let default = self.bins.is_empty().then_some(self.id.as_str());
        self.bins.iter().map(String::as_str).chain(default)
    }

    /// The Cargo package that builds `bin`.
    #[must_use]
    pub fn bin_package(&self, bin: &str) -> &str {
        self.bin_packages.get(bin).unwrap_or(&self.package)
    }

    /// The release targets of this product.
    #[must_use]
    pub fn targets<'a>(&'a self, config: &'a DistConfig) -> &'a [Target] {
        self.targets.as_deref().unwrap_or(&config.targets)
    }

    /// Whether this product is released through `format`.
    #[must_use]
    pub fn has_format(&self, format: Format) -> bool {
        self.formats.contains(&format)
    }

    /// The release tag of `version`.
    #[must_use]
    pub fn tag(&self, version: &str) -> String {
        self.tag
            .as_deref()
            .unwrap_or(DEFAULT_TAG)
            .replace("{id}", &self.id)
            .replace(VERSION_PLACEHOLDER, version)
    }

    /// The executable a service runs.
    #[must_use]
    pub fn service_bin(&self) -> &str {
        self.service
            .as_ref()
            .and_then(|service| service.bin.as_deref())
            .or_else(|| self.bins().next())
            .unwrap_or(&self.id)
    }

    /// The system user a service runs as.
    #[must_use]
    pub fn service_user(&self) -> &str {
        self.service
            .as_ref()
            .and_then(|service| service.user.as_deref())
            .unwrap_or(&self.id)
    }

    /// The state directory of a service.
    #[must_use]
    pub fn service_state_dir(&self) -> String {
        self.service
            .as_ref()
            .and_then(|service| service.state_dir.clone())
            .unwrap_or_else(|| format!("/var/lib/{}", self.id))
    }

    /// The main npm package name: the configured name, else the product
    /// id under the workspace's npm scope, else the bare product id.
    #[must_use]
    pub fn npm_name(&self, config: &DistConfig) -> String {
        self.npm.name.clone().unwrap_or_else(|| {
            config
                .npm
                .scope
                .as_ref()
                .map_or_else(|| self.id.clone(), |scope| format!("{scope}/{}", self.id))
        })
    }

    /// Every name the main npm package is published under: [`Self::npm_name`]
    /// first, then the configured aliases.
    #[must_use]
    pub fn npm_main_names(&self, config: &DistConfig) -> Vec<String> {
        std::iter::once(self.npm_name(config))
            .chain(self.npm.aliases.iter().cloned())
            .collect()
    }

    /// The npm package name of the binaries for `target`.
    #[must_use]
    pub fn npm_platform_package(&self, config: &DistConfig, target: &Target) -> String {
        let template = self.npm.platform_package.as_deref().unwrap_or_else(|| {
            if config.npm.scope.is_some() {
                "{scope}/{id}-{platform}"
            } else {
                "{id}-{platform}"
            }
        });
        template
            .replace("{scope}", config.npm.scope.as_deref().unwrap_or(""))
            .replace("{id}", &self.id)
            .replace("{platform}", &target.npm_platform())
    }

    /// The winget package identifier.
    #[must_use]
    pub fn winget_id(&self, config: &DistConfig) -> String {
        self.winget_id.clone().unwrap_or_else(|| {
            let publisher = config
                .winget
                .as_ref()
                .map_or_else(|| config.vendor(), |winget| winget.publisher.clone());
            format!("{}.{}", publisher.replace(' ', ""), self.id)
        })
    }
}

/// The name of `format` as written in `clippier.toml`.
#[must_use]
pub const fn format_name(format: Format) -> &'static str {
    match format {
        Format::Archive => "archive",
        Format::Deb => "deb",
        Format::Rpm => "rpm",
        Format::Apk => "apk",
        Format::Npm => "npm",
        Format::Homebrew => "homebrew",
        Format::Scoop => "scoop",
        Format::Winget => "winget",
        Format::Aur => "aur",
        Format::Nix => "nix",
        Format::Oci => "oci",
        Format::Binstall => "binstall",
        Format::Installer => "installer",
    }
}

/// Whether `name` is a safe product id: lowercase ASCII letters, digits and
/// inner hyphens.
#[must_use]
pub fn is_safe_name(name: &str) -> bool {
    !name.is_empty()
        && !name.starts_with('-')
        && !name.ends_with('-')
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

/// Whether `name` is a safe flat file name: it starts with an ASCII letter or
/// digit and contains only letters, digits, `_`, `.` and `-`.
#[must_use]
pub fn is_safe_file_name(name: &str) -> bool {
    name.as_bytes()
        .first()
        .is_some_and(u8::is_ascii_alphanumeric)
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_.-".contains(&b))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(text: &str) -> Result<DistConfig> {
        DistConfig::parse(text, Path::new("clippier.toml"))
    }

    const BASE: &str = r#"
[dist]
repository = "MoosicBox/MoosicBox"
maintainer = "Jane Doe <jane@example.com>"

[dist.npm]
scope = "@moosicbox"

[dist.homebrew]
tap = "MoosicBox/homebrew-tap"

[[dist.products]]
id = "openport"
package = "openport"
formats = ["archive", "npm", "homebrew"]

[[dist.products]]
id = "moosicbox-server"
package = "moosicbox_server"
kind = "service"
tag = "server-v{version}"
targets = ["x86_64-unknown-linux-gnu"]
formats = ["archive", "deb"]

[dist.products.service]
args = ["8001"]
"#;

    #[test]
    fn parses_products_and_defaults() {
        let config = parse(BASE).unwrap();
        assert_eq!(config.targets.len(), DEFAULT_TARGETS.len());
        assert_eq!(config.vendor(), "Jane Doe");
        let openport = config.product("openport").unwrap();
        assert_eq!(openport.bins().collect::<Vec<_>>(), ["openport"]);
        assert_eq!(openport.tag("1.2.3"), "openport-v1.2.3");
        let linux: Target = "x86_64-unknown-linux-musl".parse().unwrap();
        assert_eq!(
            openport.npm_platform_package(&config, &linux),
            "@moosicbox/openport-linux-x64-musl"
        );
        let server = config.product("moosicbox-server").unwrap();
        assert_eq!(server.tag("0.6.0"), "server-v0.6.0");
        assert_eq!(server.targets(&config).len(), 1);
        assert_eq!(server.service_user(), "moosicbox-server");
        assert_eq!(server.service_state_dir(), "/var/lib/moosicbox-server");
        assert!(matches!(
            config.product("missing"),
            Err(DistError::UnknownProduct(_))
        ));
    }

    #[test]
    fn bins_may_come_from_other_packages() {
        let bins = |setting: &str| {
            parse(&BASE.replace(
                "package = \"openport\"\n",
                &format!("package = \"openport\"\n{setting}\n"),
            ))
        };
        let config =
            bins("bins = [\"openport\", \"probe\"]\nbin-packages = { probe = \"openport_probe\" }")
                .unwrap();
        let product = config.product("openport").unwrap();
        assert_eq!(product.bin_package("openport"), "openport");
        assert_eq!(product.bin_package("probe"), "openport_probe");

        let error = bins("bin-packages = { probe = \"openport_probe\" }").unwrap_err();
        assert!(error.to_string().contains("not one of its bins"), "{error}");
        let error = bins("bin-packages = { openport = \"other\" }").unwrap_err();
        assert!(
            error.to_string().contains("no bin of its package"),
            "{error}"
        );
    }

    #[test]
    fn manifest_channels_require_archives() {
        let text = BASE.replace(
            r#"formats = ["archive", "npm", "homebrew"]"#,
            r#"formats = ["homebrew"]"#,
        );
        let error = parse(&text).unwrap_err().to_string();
        assert!(error.contains("add \"archive\""), "{error}");
    }

    #[test]
    fn channels_require_their_section() {
        let text = BASE.replace("[dist.homebrew]\ntap = \"MoosicBox/homebrew-tap\"\n", "");
        let error = parse(&text).unwrap_err().to_string();
        assert!(error.contains("[dist.homebrew]"), "{error}");
    }

    #[test]
    fn rejects_duplicate_and_unsafe_ids() {
        let duplicate = format!(
            "{BASE}\n[[dist.products]]\nid = \"openport\"\npackage = \"x\"\nformats = [\"archive\"]\n"
        );
        assert!(parse(&duplicate).unwrap_err().to_string().contains("twice"));
        let unsafe_id = BASE.replace("id = \"openport\"", "id = \"Open_Port\"");
        assert!(parse(&unsafe_id).is_err());
    }

    #[test]
    fn rejects_unknown_fields_and_targets() {
        assert!(parse(&BASE.replace("kind = \"service\"", "kind = \"daemon\"")).is_err());
        assert!(parse(&BASE.replace("x86_64-unknown-linux-gnu", "sparc-sun-solaris")).is_err());
        assert!(parse(&BASE.replace("maintainer =", "maintainers =")).is_err());
    }

    #[test]
    fn missing_section_is_an_error() {
        let error = parse("[release]\n").unwrap_err().to_string();
        assert!(error.contains("no [dist] section"), "{error}");
    }
}
