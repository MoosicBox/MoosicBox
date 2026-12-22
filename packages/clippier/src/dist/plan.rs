//! Resolving what one product release is: version, tag, channel and the
//! build matrix.

use std::{
    collections::BTreeSet,
    path::{Path, PathBuf},
};

use serde::{Deserialize, Serialize};

use super::{
    DistConfig, DistError, Format, ProductConfig, Result,
    config::format_name,
    target::{Os, Target},
};

/// A release channel.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, clap::ValueEnum)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum Channel {
    /// Tagged releases.
    #[default]
    Stable,
    /// Builds of the default branch, versioned `<version>-nightly.<id>`.
    Nightly,
}

impl Channel {
    /// The channel's lowercase name, used in URLs and repository paths.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Stable => "stable",
            Self::Nightly => "nightly",
        }
    }
}

/// One entry of the build matrix.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlannedTarget {
    /// The target triple.
    pub target: Target,
    /// The GitHub Actions runner that builds it.
    pub runner: String,
    /// The release archive file name.
    pub archive: String,
}

/// Shipped executables built by another package than the product's.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlannedPackage {
    /// The Cargo package.
    pub package: String,
    /// The executables it builds.
    pub bins: Vec<String>,
    /// Cargo features they require (`required-features`).
    pub features: Vec<String>,
}

/// Everything later pipeline steps need to know about one product release.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReleasePlan {
    /// The product id.
    pub product: String,
    /// The Cargo package.
    pub package: String,
    /// The shipped executables, those of [`Self::other_packages`] included.
    pub bins: Vec<String>,
    /// Cargo features the build of `package` enables: the product's, plus
    /// every feature a shipped executable requires (`required-features`).
    pub features: Vec<String>,
    /// The other packages that build shipped executables.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub other_packages: Vec<PlannedPackage>,
    /// The release version.
    pub version: String,
    /// The Git tag and GitHub release name.
    pub tag: String,
    /// The release channel.
    pub channel: Channel,
    /// Whether the version is a prerelease.
    pub prerelease: bool,
    /// One-line description.
    pub description: String,
    /// SPDX license expression.
    pub license: String,
    /// Project homepage.
    pub homepage: String,
    /// The package README, relative to the workspace root, if any.
    pub readme: Option<PathBuf>,
    /// Formats released.
    pub formats: Vec<String>,
    /// The build matrix.
    pub targets: Vec<PlannedTarget>,
}

/// How to choose the product and version of a release.
#[derive(Debug, Clone, Default)]
pub struct PlanOptions {
    /// The product id. Either this or `tag` is required.
    pub product: Option<String>,
    /// A release tag naming the product and version, such as
    /// `openport-v1.2.3`; its version must equal the package version.
    pub tag: Option<String>,
    /// The channel.
    pub channel: Channel,
    /// Overrides the version taken from `Cargo.toml`.
    pub version: Option<String>,
    /// Identifies a nightly build, such as `20261214.42`; required for the
    /// nightly channel unless `version` is given.
    pub nightly_id: Option<String>,
}

/// A resolved product release: the configuration, the product and its plan.
#[derive(Debug, Clone)]
pub struct Release {
    /// The workspace root.
    pub workspace_root: PathBuf,
    /// The `[dist]` configuration.
    pub config: DistConfig,
    /// The plan.
    pub plan: ReleasePlan,
}

impl Release {
    /// Loads `[dist]` from `workspace_root` and plans one product release.
    ///
    /// # Errors
    ///
    /// * Any error of [`DistConfig::load`]
    /// * [`DistError::Metadata`] if `cargo metadata` fails
    /// * [`DistError::UnknownProduct`] if the product or tag matches nothing
    /// * [`DistError::Config`] if the package or its bins do not exist
    /// * [`DistError::Version`] if the version is invalid or disagrees with the tag
    pub fn resolve(workspace_root: &Path, options: &PlanOptions) -> Result<Self> {
        let config = DistConfig::load(workspace_root)?;
        let metadata = cargo_metadata::MetadataCommand::new()
            .manifest_path(workspace_root.join("Cargo.toml"))
            .no_deps()
            .exec()?;
        let plan = plan(&config, &metadata, options)?;
        Ok(Self {
            workspace_root: workspace_root.to_path_buf(),
            config,
            plan,
        })
    }

    /// The product being released.
    ///
    /// # Panics
    ///
    /// * Never: a plan is only made for a configured product
    #[must_use]
    pub fn product(&self) -> &ProductConfig {
        self.config
            .product(&self.plan.product)
            .expect("planned product is configured")
    }

    /// The release targets.
    #[must_use]
    pub fn targets(&self) -> Vec<Target> {
        self.plan.targets.iter().map(|t| t.target).collect()
    }

    /// The download URL of release asset `file`.
    #[must_use]
    pub fn asset_url(&self, file: &str) -> String {
        format!(
            "{}/releases/download/{}/{file}",
            self.config.repository_url(),
            self.plan.tag
        )
    }

    /// The release archive file name of `target`.
    #[must_use]
    pub fn archive_name(&self, target: &Target) -> String {
        archive_name(&self.plan.product, &self.plan.version, target)
    }
}

/// The release archive file name of `product` `version` for `target`.
#[must_use]
pub fn archive_name(product: &str, version: &str, target: &Target) -> String {
    format!(
        "{product}-{version}-{}.{}",
        target.triple(),
        target.archive_extension()
    )
}

/// Plans one product release from loaded configuration and Cargo metadata.
///
/// # Errors
///
/// * See [`Release::resolve`]
#[allow(clippy::too_many_lines)]
pub fn plan(
    config: &DistConfig,
    metadata: &cargo_metadata::Metadata,
    options: &PlanOptions,
) -> Result<ReleasePlan> {
    let find_package = |product: &ProductConfig, name: &str| -> Result<&cargo_metadata::Package> {
        metadata
            .workspace_packages()
            .into_iter()
            .find(|package| package.name.as_str() == name)
            .ok_or_else(|| {
                DistError::Config(format!(
                    "product `{}` package `{name}` is not a workspace member",
                    product.id
                ))
            })
    };

    let (product, tag_version) = match (&options.product, &options.tag) {
        (Some(id), None) => (config.product(id)?, None),
        (product_id, Some(tag)) => {
            let (product, version) = product_for_tag(config, tag)?;
            if product_id.as_ref().is_some_and(|id| *id != product.id) {
                return Err(DistError::Config(format!(
                    "tag `{tag}` belongs to product `{}`, not `{}`",
                    product.id,
                    product_id.as_deref().unwrap_or_default()
                )));
            }
            (product, Some(version))
        }
        (None, None) => {
            return Err(DistError::Config(
                "a release needs --product or --tag".to_string(),
            ));
        }
    };
    let package = find_package(product, &product.package)?;

    let mut features: BTreeSet<String> = product.features.iter().cloned().collect();
    let mut other_packages: Vec<PlannedPackage> = Vec::new();
    for bin in product.bins() {
        let name = product.bin_package(bin);
        let target = find_package(product, name)?
            .targets
            .iter()
            .find(|target| target.name == bin && target.is_bin())
            .ok_or_else(|| {
                DistError::Config(format!(
                    "product `{}` bin `{bin}` is not a binary target of `{name}`",
                    product.id
                ))
            })?;
        if name == product.package {
            features.extend(target.required_features.iter().cloned());
            continue;
        }
        let at = other_packages
            .iter()
            .position(|other| other.package == name)
            .unwrap_or_else(|| {
                other_packages.push(PlannedPackage {
                    package: name.to_string(),
                    bins: Vec::new(),
                    features: Vec::new(),
                });
                other_packages.len() - 1
            });
        let other = &mut other_packages[at];
        other.bins.push(bin.to_string());
        for feature in &target.required_features {
            if !other.features.contains(feature) {
                other.features.push(feature.clone());
            }
        }
    }

    let cargo_version = package.version.to_string();
    let version = match (options.channel, &options.version) {
        (_, Some(version)) => version.clone(),
        (Channel::Stable, None) => cargo_version,
        (Channel::Nightly, None) => {
            let id = options.nightly_id.as_deref().ok_or_else(|| {
                DistError::Config("the nightly channel needs --nightly-id or --version".into())
            })?;
            nightly_version(&cargo_version, id)?
        }
    };
    validate_version(&version)?;
    if let Some(tag_version) = tag_version
        && tag_version != version
    {
        return Err(DistError::Version {
            version: tag_version,
            reason: format!(
                "the tag's version does not match `{}` version {version}",
                product.package
            ),
        });
    }
    let prerelease = semver::Version::parse(&version).is_ok_and(|v| !v.pre.is_empty());

    let targets = product
        .targets(config)
        .iter()
        .map(|target| PlannedTarget {
            target: *target,
            runner: target.runner().to_string(),
            archive: archive_name(&product.id, &version, target),
        })
        .collect();

    let readme = package.readme.as_ref().map(|readme| {
        let absolute = package
            .manifest_path
            .parent()
            .map_or_else(PathBuf::new, |dir| dir.as_std_path().to_path_buf())
            .join(readme.as_std_path());
        absolute
            .strip_prefix(metadata.workspace_root.as_std_path())
            .map_or_else(|_| absolute.clone(), Path::to_path_buf)
    });

    Ok(ReleasePlan {
        product: product.id.clone(),
        package: product.package.clone(),
        bins: product.bins().map(str::to_string).collect(),
        features: features.into_iter().collect(),
        other_packages,
        tag: product.tag(&version),
        prerelease,
        channel: options.channel,
        description: product
            .description
            .clone()
            .or_else(|| package.description.clone())
            .unwrap_or_else(|| product.id.clone())
            .trim()
            .to_string(),
        license: package.license.clone().unwrap_or_default(),
        homepage: config
            .homepage
            .clone()
            .or_else(|| package.homepage.clone())
            .unwrap_or_else(|| config.repository_url()),
        readme,
        formats: product
            .formats
            .iter()
            .map(|format| format_name(*format).to_string())
            .collect(),
        targets,
        version,
    })
}

/// Finds the product whose tag template matches `tag`, and the version in it.
fn product_for_tag<'a>(config: &'a DistConfig, tag: &str) -> Result<(&'a ProductConfig, String)> {
    let mut matches = config.products.iter().filter_map(|product| {
        let template = product
            .tag
            .as_deref()
            .unwrap_or(super::config::DEFAULT_TAG)
            .replace("{id}", &product.id);
        let (prefix, suffix) = template.split_once(super::config::VERSION_PLACEHOLDER)?;
        let version = tag.strip_prefix(prefix)?.strip_suffix(suffix)?;
        (!version.is_empty() && version.as_bytes()[0].is_ascii_digit())
            .then(|| (product, version.to_string()))
    });
    let found = matches
        .next()
        .ok_or_else(|| DistError::UnknownProduct(format!("for tag `{tag}`")))?;
    if let Some((other, _)) = matches.next() {
        return Err(DistError::Config(format!(
            "tag `{tag}` matches both `{}` and `{}`",
            found.0.id, other.id
        )));
    }
    Ok(found)
}

/// The nightly version of `version`: `<version>-nightly.<id>`, or
/// `<version>.nightly.<id>` appended to an existing prerelease.
///
/// # Errors
///
/// * [`DistError::Version`] if `id` is not dot-separated alphanumerics
pub fn nightly_version(version: &str, id: &str) -> Result<String> {
    if id.is_empty()
        || id
            .split('.')
            .any(|part| part.is_empty() || !part.bytes().all(|b| b.is_ascii_alphanumeric()))
    {
        return Err(DistError::Version {
            version: id.to_string(),
            reason: "a nightly id is dot-separated letters and digits".to_string(),
        });
    }
    let separator = if version.contains('-') { '.' } else { '-' };
    Ok(format!("{version}{separator}nightly.{id}"))
}

/// Checks that `version` is a semantic version without build metadata, so
/// every channel (Debian, RPM, npm, winget) can represent it.
///
/// # Errors
///
/// * [`DistError::Version`] describing why it is refused
pub fn validate_version(version: &str) -> Result<()> {
    let parsed = semver::Version::parse(version).map_err(|error| DistError::Version {
        version: version.to_string(),
        reason: error.to_string(),
    })?;
    if !parsed.build.is_empty() {
        return Err(DistError::Version {
            version: version.to_string(),
            reason: "build metadata (`+...`) is not supported by package channels".to_string(),
        });
    }
    Ok(())
}

/// The GitHub Actions matrix of a plan, as `{"include": [...]}` JSON.
#[must_use]
pub fn matrix(plan: &ReleasePlan) -> serde_json::Value {
    let include: Vec<_> = plan
        .targets
        .iter()
        .map(|planned| {
            serde_json::json!({
                "target": planned.target.triple(),
                "runner": planned.runner,
                "archive": planned.archive,
                "os": match planned.target.os() {
                    Os::Linux => "linux",
                    Os::Macos => "macos",
                    Os::Windows => "windows",
                },
            })
        })
        .collect();
    serde_json::json!({ "include": include })
}

/// Whether the plan releases `format`.
#[must_use]
pub fn has_format(plan: &ReleasePlan, format: Format) -> bool {
    plan.formats.iter().any(|name| name == format_name(format))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config() -> DistConfig {
        DistConfig::parse(
            r#"
[dist]
repository = "o/r"
maintainer = "M <m@example.com>"

[[dist.products]]
id = "clippier"
package = "clippier"
formats = ["archive"]

[[dist.products]]
id = "suite"
package = "clippier"
bins = ["clippier"]
tag = "v{version}"
targets = ["x86_64-pc-windows-msvc"]
formats = ["archive"]
"#,
            Path::new("clippier.toml"),
        )
        .unwrap()
    }

    fn metadata() -> cargo_metadata::Metadata {
        cargo_metadata::MetadataCommand::new()
            .manifest_path(concat!(env!("CARGO_MANIFEST_DIR"), "/Cargo.toml"))
            .no_deps()
            .exec()
            .unwrap()
    }

    #[test]
    fn plans_a_product_with_its_cargo_version() {
        let metadata = metadata();
        let plan = plan(
            &config(),
            &metadata,
            &PlanOptions {
                product: Some("clippier".into()),
                ..PlanOptions::default()
            },
        )
        .unwrap();
        let version = env!("CARGO_PKG_VERSION");
        assert_eq!(plan.version, version);
        assert_eq!(plan.tag, format!("clippier-v{version}"));
        assert_eq!(plan.bins, ["clippier"]);
        assert!(!plan.prerelease);
        assert_eq!(plan.targets.len(), 6);
        assert!(plan.readme.is_some());
        let matrix = matrix(&plan);
        assert_eq!(matrix["include"].as_array().unwrap().len(), 6);
    }

    #[test]
    fn bins_of_other_packages_are_planned_with_their_package() {
        let metadata = metadata();
        let (other, bin, features) = metadata
            .workspace_packages()
            .into_iter()
            .filter(|package| package.name.as_str() != "clippier")
            .find_map(|package| {
                let target = package.targets.iter().find(|target| target.is_bin())?;
                Some((
                    package.name.to_string(),
                    target.name.clone(),
                    target.required_features.clone(),
                ))
            })
            .unwrap();
        let mut config = config();
        let product = config
            .products
            .iter_mut()
            .find(|product| product.id == "clippier")
            .unwrap();
        product.bins = vec!["clippier".into(), bin.clone()];
        let options = PlanOptions {
            product: Some("clippier".into()),
            ..PlanOptions::default()
        };
        let error = super::plan(&config, &metadata, &options).unwrap_err();
        assert!(
            error.to_string().contains("binary target of `clippier`"),
            "{error}"
        );

        let product = config
            .products
            .iter_mut()
            .find(|product| product.id == "clippier")
            .unwrap();
        product.bin_packages.insert(bin.clone(), other.clone());
        let plan = super::plan(&config, &metadata, &options).unwrap();
        assert_eq!(plan.package, "clippier");
        assert_eq!(plan.version, env!("CARGO_PKG_VERSION"));
        assert_eq!(plan.bins, ["clippier", bin.as_str()]);
        assert_eq!(
            plan.other_packages,
            [PlannedPackage {
                package: other,
                bins: vec![bin],
                features,
            }]
        );
    }

    #[test]
    fn tags_resolve_their_product_and_must_match_the_version() {
        let metadata = metadata();
        let version = env!("CARGO_PKG_VERSION");
        let plan = plan(
            &config(),
            &metadata,
            &PlanOptions {
                tag: Some(format!("v{version}")),
                ..PlanOptions::default()
            },
        )
        .unwrap();
        assert_eq!(plan.product, "suite");
        assert_eq!(
            plan.targets[0].archive,
            format!("suite-{version}-x86_64-pc-windows-msvc.zip")
        );

        let error = super::plan(
            &config(),
            &metadata,
            &PlanOptions {
                tag: Some("clippier-v999.0.0".into()),
                ..PlanOptions::default()
            },
        )
        .unwrap_err();
        assert!(matches!(error, DistError::Version { .. }), "{error}");
    }

    #[test]
    fn nightly_versions() {
        assert_eq!(
            nightly_version("1.2.3", "20261214.7").unwrap(),
            "1.2.3-nightly.20261214.7"
        );
        assert_eq!(
            nightly_version("1.2.3-rc.1", "5").unwrap(),
            "1.2.3-rc.1.nightly.5"
        );
        assert!(nightly_version("1.2.3", "a/b").is_err());
        let metadata = metadata();
        let plan = plan(
            &config(),
            &metadata,
            &PlanOptions {
                product: Some("clippier".into()),
                channel: Channel::Nightly,
                nightly_id: Some("20261214.1".into()),
                ..PlanOptions::default()
            },
        )
        .unwrap();
        assert!(plan.prerelease);
        assert!(plan.version.ends_with("-nightly.20261214.1"));
    }

    #[test]
    fn versions_with_build_metadata_are_refused() {
        assert!(validate_version("1.0.0+abc").is_err());
        assert!(validate_version("1.0").is_err());
        assert!(validate_version("1.0.0-beta.1").is_ok());
    }
}
