//! The `clippier dist` command line.

use std::{
    io::Write as _,
    path::{Path, PathBuf},
};

use clap::{Args, Subcommand, ValueEnum};

use super::{
    DistDir, DistError, Format, Result, archive, build,
    inventory::{self, INVENTORY_FILE},
    package::{self, LinuxPackager},
    plan::{self, Channel, PlanOptions, Release},
    publish::{self, PublishOptions, git::GitChannel, repo::RepoKind},
    render,
    target::Target,
};

/// Which product release a command works on.
#[derive(Debug, Clone, Args)]
pub struct ReleaseArgs {
    /// Path to the workspace root holding `clippier.toml`.
    #[arg(long, default_value = ".")]
    pub workspace_root: PathBuf,
    /// The product id from `[[dist.products]]`.
    #[arg(short, long)]
    pub product: Option<String>,
    /// A release tag naming the product and version (such as
    /// `openport-v1.2.3`); its version must equal the package version.
    #[arg(long)]
    pub tag: Option<String>,
    /// The release channel.
    #[arg(long, value_enum, default_value_t = Channel::Stable)]
    pub channel: Channel,
    /// Overrides the version from `Cargo.toml`.
    #[arg(long)]
    pub version: Option<String>,
    /// Identifies a nightly build, such as `20261214.42`.
    #[arg(long)]
    pub nightly_id: Option<String>,
    /// The dist directory; defaults to `target/dist/<product>` in the
    /// workspace.
    #[arg(long)]
    pub dist: Option<PathBuf>,
}

impl ReleaseArgs {
    fn resolve(&self) -> Result<(Release, DistDir)> {
        let release = Release::resolve(
            &self.workspace_root,
            &PlanOptions {
                product: self.product.clone(),
                tag: self.tag.clone(),
                channel: self.channel,
                version: self.version.clone(),
                nightly_id: self.nightly_id.clone(),
            },
        )?;
        let dist = DistDir::new(self.dist.clone().unwrap_or_else(|| {
            self.workspace_root
                .join("target")
                .join("dist")
                .join(&release.plan.product)
        }));
        Ok((release, dist))
    }
}

/// How `dist plan` prints the plan.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, ValueEnum)]
pub enum PlanOutput {
    /// The full plan as JSON.
    #[default]
    Json,
    /// `key=value` lines appended to `$GITHUB_OUTPUT` (or printed):
    /// `product`, `version`, `tag`, `channel`, `prerelease`, `matrix`, `formats`.
    Github,
}

/// Formats `dist package` produces.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum PackageFormat {
    /// The release archive of one target.
    Archive,
    /// A Debian package of one Linux target.
    Deb,
    /// An RPM package of one Linux target.
    Rpm,
    /// An Alpine package of one Linux target.
    Apk,
    /// The npm platform package of one target.
    Npm,
    /// The main npm package (needs no target).
    NpmMain,
    /// The OCI build context of every staged Linux target.
    Oci,
    /// `SHA256SUMS` over every release asset.
    Checksums,
}

/// Manifests `dist render` writes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum RenderFormat {
    /// Every manifest the product's formats call for.
    All,
    /// A Homebrew formula.
    Homebrew,
    /// A Scoop manifest.
    Scoop,
    /// winget manifests.
    Winget,
    /// An AUR `-bin` package.
    Aur,
    /// A Nix derivation of the prebuilt binaries.
    Nix,
    /// `cargo binstall` metadata.
    Binstall,
    /// Install scripts.
    Installer,
    /// The channel's `latest.json`.
    Latest,
}

/// Where `dist publish` publishes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum PublishTarget {
    /// The GitHub release with every asset.
    Github,
    /// npm, platform packages first.
    Npm,
    /// The Homebrew tap.
    Homebrew,
    /// The Scoop bucket.
    Scoop,
    /// The AUR.
    Aur,
    /// winget, through komac.
    Winget,
}

/// `clippier dist` subcommands.
#[derive(Debug, Subcommand)]
pub enum DistCommand {
    /// Resolve a product release: version, tag, channel and build matrix
    Plan {
        #[command(flatten)]
        release: ReleaseArgs,
        /// Output format.
        #[arg(short, long, value_enum, default_value_t = PlanOutput::Json)]
        output: PlanOutput,
    },
    /// List the configured products
    Products {
        /// Path to the workspace root holding `clippier.toml`.
        #[arg(long, default_value = ".")]
        workspace_root: PathBuf,
    },
    /// Build a product for one target with Cargo
    Build {
        #[command(flatten)]
        release: ReleaseArgs,
        /// The target triple.
        #[arg(long)]
        target: Target,
        /// The Cargo profile.
        #[arg(long, default_value = "release")]
        profile: String,
        /// The build program: `cargo`, `cross` or `cargo-zigbuild`.
        #[arg(long, default_value = "cargo")]
        cargo: String,
        /// Stage the payload after building.
        #[arg(long)]
        stage: bool,
        /// Extra arguments for the build program.
        #[arg(last = true)]
        extra_args: Vec<String>,
    },
    /// Copy build outputs into a verified payload with an `artifacts.json` inventory
    Stage {
        #[command(flatten)]
        release: ReleaseArgs,
        /// The target triple.
        #[arg(long)]
        target: Target,
        /// The directory holding the built executables.
        #[arg(long)]
        artifact_dir: PathBuf,
    },
    /// Verify a staged or extracted payload against its inventory
    Verify {
        /// The payload directory.
        payload: PathBuf,
    },
    /// Install a verified payload into an immutable version directory and activate it
    Install {
        /// The payload directory (an extracted release archive).
        payload: PathBuf,
        /// The installation prefix; commands go to `<prefix>/bin`.
        #[arg(long)]
        prefix: PathBuf,
    },
    /// Build packages from staged payloads
    Package {
        #[command(flatten)]
        release: ReleaseArgs,
        /// What to build.
        #[arg(long, value_enum)]
        format: Vec<PackageFormat>,
        /// The target, for per-target formats; defaults to every staged target.
        #[arg(long)]
        target: Option<Target>,
        /// The nFPM program used for deb, rpm and apk.
        #[arg(long, default_value = "nfpm")]
        nfpm: String,
    },
    /// Generate channel manifests from the packaged release assets
    Render {
        #[command(flatten)]
        release: ReleaseArgs,
        /// What to render.
        #[arg(long, value_enum, default_value = "all")]
        format: Vec<RenderFormat>,
    },
    /// Publish a packaged release to a channel
    Publish {
        #[command(flatten)]
        release: ReleaseArgs,
        /// Where to publish.
        #[arg(long = "to", value_enum)]
        to: Vec<PublishTarget>,
        /// Print what would be published without publishing.
        #[arg(long)]
        dry_run: bool,
    },
    /// Add packages to a local apt or rpm repository tree and re-sign its metadata
    Repo {
        /// The repository kind.
        #[arg(value_enum)]
        kind: RepoKind,
        /// The dist directories whose packages are added.
        #[arg(long = "dist", required = true)]
        dists: Vec<PathBuf>,
        /// The local repository tree (synchronized from the package host).
        #[arg(long)]
        repo_dir: PathBuf,
        /// The channel (apt suite), such as `stable`.
        #[arg(long, default_value = "stable")]
        channel: String,
        /// Origin and label of the repository.
        #[arg(long)]
        origin: String,
        /// GPG key id signing the metadata.
        #[arg(long)]
        gpg_key: Option<String>,
    },
}

/// Runs a `clippier dist` command.
///
/// # Errors
///
/// * Any error of the command
#[allow(clippy::too_many_lines)]
pub fn run(command: DistCommand) -> Result<()> {
    match command {
        DistCommand::Plan { release, output } => {
            let (release, _) = release.resolve()?;
            print_plan(&release.plan, output)
        }
        DistCommand::Products { workspace_root } => {
            let config = super::DistConfig::load(&workspace_root)?;
            for product in &config.products {
                println!("{}\t{}", product.id, product.package);
            }
            Ok(())
        }
        DistCommand::Build {
            release,
            target,
            profile,
            cargo,
            stage,
            extra_args,
        } => {
            let (release, dist) = release.resolve()?;
            let artifact_dir = build::build(
                &release,
                &target,
                &build::BuildOptions {
                    profile,
                    cargo,
                    extra_args,
                },
            )?;
            if stage {
                stage_target(&release, &dist, target, &artifact_dir)?;
            } else {
                println!("{}", artifact_dir.display());
            }
            Ok(())
        }
        DistCommand::Stage {
            release,
            target,
            artifact_dir,
        } => {
            let (release, dist) = release.resolve()?;
            stage_target(&release, &dist, target, &artifact_dir)
        }
        DistCommand::Verify { payload } => {
            let inventory = inventory::verify(&payload)?;
            println!(
                "{} {} {}: {} members verified",
                inventory.product,
                inventory.version,
                inventory.target,
                inventory.artifacts.len()
            );
            Ok(())
        }
        DistCommand::Install { payload, prefix } => {
            let installation = inventory::install(&payload, &prefix)?;
            for command in installation.commands {
                println!("{}", command.display());
            }
            Ok(())
        }
        DistCommand::Package {
            release,
            format,
            target,
            nfpm,
        } => {
            let (release, dist) = release.resolve()?;
            for format in format {
                for path in package_format(&release, &dist, format, target, &nfpm)? {
                    println!("{}", path.display());
                }
            }
            Ok(())
        }
        DistCommand::Render { release, format } => {
            let (release, dist) = release.resolve()?;
            for path in render_formats(&release, &dist, &format)? {
                println!("{}", path.display());
            }
            Ok(())
        }
        DistCommand::Publish {
            release,
            to,
            dry_run,
        } => {
            let (release, dist) = release.resolve()?;
            let options = PublishOptions { dry_run };
            for to in to {
                match to {
                    PublishTarget::Github => publish::github::publish(&release, &dist, options)?,
                    PublishTarget::Npm => publish::npm::publish(&release, &dist, options)?,
                    PublishTarget::Homebrew => {
                        publish::git::publish(&release, &dist, GitChannel::Homebrew, options)?;
                    }
                    PublishTarget::Scoop => {
                        publish::git::publish(&release, &dist, GitChannel::Scoop, options)?;
                    }
                    PublishTarget::Aur => {
                        publish::git::publish(&release, &dist, GitChannel::Aur, options)?;
                    }
                    PublishTarget::Winget => publish::winget::publish(&release, &dist, options)?,
                }
            }
            Ok(())
        }
        DistCommand::Repo {
            kind,
            dists,
            repo_dir,
            channel,
            origin,
            gpg_key,
        } => {
            let dists: Vec<_> = dists.into_iter().map(DistDir::new).collect();
            publish::repo::update(
                kind,
                &dists,
                &repo_dir,
                &publish::repo::RepoOptions {
                    channel,
                    origin,
                    gpg_key,
                },
            )
        }
    }
}

fn stage_target(
    release: &Release,
    dist: &DistDir,
    target: Target,
    artifact_dir: &Path,
) -> Result<()> {
    let destination = dist.stage(&target);
    let inventory = inventory::stage(release, &target, artifact_dir, &destination)?;
    println!(
        "staged {} members of {} {} for {} in {}",
        inventory.artifacts.len(),
        inventory.product,
        inventory.version,
        target,
        destination.display()
    );
    Ok(())
}

fn print_plan(plan: &plan::ReleasePlan, output: PlanOutput) -> Result<()> {
    match output {
        PlanOutput::Json => {
            let text = serde_json::to_string_pretty(plan)
                .map_err(|source| DistError::json("serializing the plan", source))?;
            println!("{text}");
        }
        PlanOutput::Github => {
            let matrix = serde_json::to_string(&plan::matrix(plan))
                .map_err(|source| DistError::json("serializing the matrix", source))?;
            let formats = serde_json::to_string(&plan.formats)
                .map_err(|source| DistError::json("serializing the formats", source))?;
            let lines = format!(
                "product={}\nversion={}\ntag={}\nchannel={}\nprerelease={}\nmatrix={matrix}\nformats={formats}\n",
                plan.product,
                plan.version,
                plan.tag,
                plan.channel.name(),
                plan.prerelease,
            );
            match std::env::var_os("GITHUB_OUTPUT") {
                Some(path) => {
                    let mut file = std::fs::OpenOptions::new()
                        .append(true)
                        .create(true)
                        .open(&path)
                        .map_err(|e| DistError::io("opening $GITHUB_OUTPUT", e))?;
                    file.write_all(lines.as_bytes())
                        .map_err(|e| DistError::io("writing $GITHUB_OUTPUT", e))?;
                    print!("{lines}");
                }
                None => print!("{lines}"),
            }
        }
    }
    Ok(())
}

/// The staged targets of `release` (those with a payload in `dist`).
fn staged_targets(release: &Release, dist: &DistDir) -> Vec<Target> {
    release
        .targets()
        .into_iter()
        .filter(|target| dist.stage(target).join(INVENTORY_FILE).is_file())
        .collect()
}

fn package_format(
    release: &Release,
    dist: &DistDir,
    format: PackageFormat,
    target: Option<Target>,
    nfpm: &str,
) -> Result<Vec<PathBuf>> {
    let targets = || -> Result<Vec<Target>> {
        let targets = target.map_or_else(|| staged_targets(release, dist), |t| vec![t]);
        if targets.is_empty() {
            return Err(DistError::Payload(format!(
                "no staged payloads in {}; run `clippier dist stage` first",
                dist.root().display()
            )));
        }
        Ok(targets)
    };
    let linux = |packager: LinuxPackager| -> Result<Vec<PathBuf>> {
        targets()?
            .iter()
            .filter(|target| target.os() == super::target::Os::Linux)
            .filter(|target| {
                packager == LinuxPackager::Apk || !target.is_musl() || !has_gnu(release, **target)
            })
            .filter(|target| packager != LinuxPackager::Apk || target.is_musl())
            .map(|target| package::nfpm::package(release, dist, target, packager, nfpm))
            .collect()
    };
    match format {
        PackageFormat::Archive => targets()?
            .iter()
            .map(|target| archive::write_archive(&dist.stage(target), &dist.artifacts()))
            .collect(),
        PackageFormat::Deb => linux(LinuxPackager::Deb),
        PackageFormat::Rpm => linux(LinuxPackager::Rpm),
        PackageFormat::Apk => linux(LinuxPackager::Apk),
        PackageFormat::Npm => targets()?
            .iter()
            .map(|target| package::npm::platform_package(release, dist, target))
            .collect(),
        PackageFormat::NpmMain => Ok(vec![package::npm::main_package(release, dist)?]),
        PackageFormat::Oci => Ok(vec![package::oci::context(release, dist)?]),
        PackageFormat::Checksums => Ok(vec![archive::write_checksums(&dist.artifacts())?]),
    }
}

/// Whether `release` also builds the GNU target of musl `target`'s
/// architecture, which deb and rpm packages prefer.
fn has_gnu(release: &Release, target: Target) -> bool {
    release
        .targets()
        .iter()
        .any(|other| other.arch() == target.arch() && other.os() == target.os() && !other.is_musl())
}

fn render_formats(
    release: &Release,
    dist: &DistDir,
    formats: &[RenderFormat],
) -> Result<Vec<PathBuf>> {
    let product = release.product();
    let all = formats.contains(&RenderFormat::All);
    let wanted = |render: RenderFormat, format: Format| {
        formats.contains(&render) || (all && product.has_format(format))
    };
    let mut written = Vec::new();
    if wanted(RenderFormat::Homebrew, Format::Homebrew) {
        written.extend(render::homebrew::render(release, dist)?);
    }
    if wanted(RenderFormat::Scoop, Format::Scoop) {
        written.extend(render::scoop::render(release, dist)?);
    }
    if wanted(RenderFormat::Winget, Format::Winget) {
        written.extend(render::winget::render(release, dist)?);
    }
    if wanted(RenderFormat::Aur, Format::Aur) {
        written.extend(render::aur::render(release, dist)?);
    }
    if wanted(RenderFormat::Nix, Format::Nix) {
        written.extend(render::nix::render(release, dist)?);
    }
    if wanted(RenderFormat::Binstall, Format::Binstall) {
        written.extend(render::binstall::render(release, dist)?);
    }
    if wanted(RenderFormat::Installer, Format::Installer) {
        written.extend(render::installer::render(release, dist)?);
    }
    if formats.contains(&RenderFormat::Latest) || all {
        written.extend(render::latest::render(release, dist)?);
    }
    Ok(written)
}
