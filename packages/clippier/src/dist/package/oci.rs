//! Multi-platform OCI image build contexts made from staged Linux payloads.
//!
//! The context at `<dist>/oci/` holds a `Dockerfile` and one directory per
//! platform, named by Docker's `TARGETARCH` (`amd64`, `arm64`), with the
//! verified executables of that platform. Build it with
//!
//! ```sh
//! docker buildx build --platform linux/amd64,linux/arm64 <dist>/oci
//! ```
//!
//! The base image depends on what the product needs at run time:
//!
//! * with `[oci] base` or `[oci] packages` set, the GNU builds run on that
//!   base (default `debian:bookworm-slim`) with the packages installed
//! * otherwise the static musl builds run on distroless `static`, or, when
//!   some platform only has a GNU build, every platform runs on distroless
//!   `cc`
//!
//! Images run as a non-root user: the product's service user on Debian
//! bases, `nonroot` on distroless. Services work in their state directory,
//! which is also their `HOME`.

use std::{
    collections::BTreeMap,
    fmt::Write as _,
    fs,
    path::{Path, PathBuf},
};

use crate::dist::{
    DistDir, DistError, ProductKind, Result,
    error::IoContext as _,
    inventory::{refuse_links, verify},
    plan::Release,
    target::{Arch, Target, linux_package_target, linux_static_target},
    util::{create_dir_all, file_identity, quote, set_mode, write_file},
};

/// Subdirectory of a dist directory holding the OCI build context.
pub const OCI_DIR: &str = "oci";

/// The base image of GNU builds when `[oci] packages` is set without a base.
pub const DEBIAN_BASE: &str = "debian:bookworm-slim";

/// The base image when every platform has a static musl build.
pub const DISTROLESS_STATIC: &str = "gcr.io/distroless/static-debian12:nonroot";

/// The base image of GNU builds without extra packages.
pub const DISTROLESS_CC: &str = "gcr.io/distroless/cc-debian12:nonroot";

/// The directory executables are installed to in the image.
const BIN_DIR: &str = "/usr/local/bin";

/// The architectures images are built for, with Docker's names for them.
const PLATFORMS: [(Arch, &str); 2] = [(Arch::X86_64, "amd64"), (Arch::Aarch64, "arm64")];

/// What the image is built on.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Base {
    /// A Debian-like image with a package manager and a shell.
    Debian {
        image: String,
        packages: Vec<String>,
    },
    /// A distroless image running as its `nonroot` user.
    Distroless(&'static str),
}

/// The platforms of the image, each with the target whose payload it holds.
fn platforms(release: &Release, debian: bool) -> Vec<(&'static str, Target)> {
    let targets = release.targets();
    PLATFORMS
        .iter()
        .filter_map(|(arch, name)| {
            let target = if debian {
                linux_package_target(&targets, *arch)
            } else {
                linux_static_target(&targets, *arch)
            };
            target.map(|target| (*name, target))
        })
        .collect()
}

/// The Dockerfile of `release` on `base`.
fn dockerfile(release: &Release, base: &Base) -> String {
    let product = release.product();
    let oci = &product.oci;
    let service = product.kind == ProductKind::Service;
    let state_dir = product.service_state_dir();
    let expand = |value: &str| super::service::expand(release, value);
    // A service's own environment and arguments are the image's defaults;
    // `[oci]` settings add to and override them.
    let service_config = product.service.clone().unwrap_or_default();
    let json = |words: &[String]| {
        serde_json::to_string(words).expect("serializing strings to JSON cannot fail")
    };
    let entrypoint = if service {
        product.service_bin()
    } else {
        release.plan.bins.first().unwrap_or(&product.id)
    };

    let mut file = String::new();
    let mut line = |text: &str| {
        file.push_str(text);
        file.push('\n');
    };
    let image = match base {
        Base::Debian { image, .. } => image.as_str(),
        Base::Distroless(image) => image,
    };
    line(&format!("FROM {image}"));
    line("ARG TARGETARCH");

    let labels = BTreeMap::from([
        ("title", product.id.clone()),
        ("description", release.plan.description.clone()),
        ("version", release.plan.version.clone()),
        ("licenses", release.plan.license.clone()),
        ("source", release.config.repository_url()),
        ("url", release.plan.homepage.clone()),
        ("vendor", release.config.vendor()),
    ]);
    let mut label = String::from("LABEL");
    for (key, value) in &labels {
        let _ = write!(
            label,
            " \\\n      org.opencontainers.image.{key}={}",
            quote(value)
        );
    }
    line(&label);

    let user = match base {
        Base::Debian { packages, .. } => {
            let user = product.service_user();
            if !packages.is_empty() {
                line(&format!(
                    "RUN apt-get update \\\n && apt-get install -y --no-install-recommends {} \\\n && rm -rf /var/lib/apt/lists/*",
                    packages.join(" ")
                ));
            }
            if service {
                line(&format!(
                    "RUN useradd --system --user-group --home-dir {state_dir} --shell /usr/sbin/nologin {user} \\\n && mkdir -p {state_dir} \\\n && chown {user}:{user} {state_dir}"
                ));
            } else {
                line(&format!(
                    "RUN useradd --system --user-group --no-create-home --shell /usr/sbin/nologin {user}"
                ));
            }
            user.to_string()
        }
        Base::Distroless(_) => "nonroot".to_string(),
    };
    line(&format!("COPY ${{TARGETARCH}}/ {BIN_DIR}/"));

    let mut environment = BTreeMap::new();
    if service {
        environment.insert("HOME".to_string(), state_dir.clone());
    }
    for (key, value) in service_config.environment.iter().chain(&oci.environment) {
        environment.insert(key.clone(), expand(value));
    }
    for (key, value) in &environment {
        line(&format!("ENV {key}={}", quote(value)));
    }
    line(&format!("USER {user}:{user}"));
    if service {
        // Created after USER, so BuildKit makes it owned by the user.
        line(&format!("WORKDIR {state_dir}"));
    }
    if !oci.volumes.is_empty() {
        let volumes: Vec<String> = oci.volumes.iter().map(|v| expand(v)).collect();
        line(&format!("VOLUME {}", json(&volumes)));
    }
    for port in &oci.expose {
        line(&format!("EXPOSE {port}"));
    }
    line(&format!(
        "ENTRYPOINT {}",
        json(&[format!("{BIN_DIR}/{entrypoint}")])
    ));
    let args = if oci.args.is_empty() {
        &service_config.args
    } else {
        &oci.args
    };
    if !args.is_empty() {
        let args: Vec<String> = args.iter().map(|a| expand(a)).collect();
        line(&format!("CMD {}", json(&args)));
    }
    file
}

/// Copies the verified executables of the payload in `stage` into `dir`.
fn copy_executables(stage: &Path, dir: &Path) -> Result<()> {
    let inventory = verify(stage)?;
    create_dir_all(dir)?;
    for executable in inventory.executables() {
        let source = stage.join(&executable.relative_path);
        let destination = dir.join(&executable.relative_path);
        fs::copy(&source, &destination)
            .context(|| format!("copying {} to {}", source.display(), destination.display()))?;
        set_mode(&destination, 0o755)?;
        if file_identity(&destination)? != (executable.bytes, executable.sha256.clone()) {
            return Err(DistError::Payload(format!(
                "`{}` changed while copying",
                executable.relative_path
            )));
        }
    }
    Ok(())
}

/// Writes the OCI build context of `release` (a `Dockerfile` and one
/// payload per platform) and returns its directory.
///
/// An existing context is replaced.
///
/// # Errors
///
/// * [`DistError::Config`] if the product has no Linux target
/// * [`DistError::Payload`] if a chosen target is not staged
/// * Any error of [`verify`] on the staged payloads
/// * [`DistError::Io`] if a file cannot be written
pub fn context(release: &Release, dist: &DistDir) -> Result<PathBuf> {
    let oci = &release.product().oci;
    let debian = oci.base.is_some() || !oci.packages.is_empty();
    let platforms = platforms(release, debian);
    if platforms.is_empty() {
        return Err(DistError::Config(format!(
            "product `{}` has no Linux target to build an OCI image from",
            release.plan.product
        )));
    }
    for (_, target) in &platforms {
        if !dist.stage(target).is_dir() {
            return Err(DistError::Payload(format!(
                "the OCI image needs the {target} payload; stage it into {} first",
                dist.stage(target).display()
            )));
        }
    }
    let base = if debian {
        Base::Debian {
            image: oci.base.clone().unwrap_or_else(|| DEBIAN_BASE.to_string()),
            packages: oci.packages.clone(),
        }
    } else if platforms.iter().all(|(_, target)| target.is_musl()) {
        Base::Distroless(DISTROLESS_STATIC)
    } else {
        Base::Distroless(DISTROLESS_CC)
    };

    let dir = dist.root().join(OCI_DIR);
    refuse_links(&dir)?;
    if dir.exists() {
        fs::remove_dir_all(&dir).context(|| format!("removing {}", dir.display()))?;
    }
    for (name, target) in &platforms {
        copy_executables(&dist.stage(target), &dir.join(name))?;
    }
    write_file(&dir.join("Dockerfile"), dockerfile(release, &base))?;
    Ok(dir)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dist::fixtures::{release, stage_all};

    fn setup() -> (tempfile::TempDir, Release, DistDir) {
        let root = tempfile::tempdir().unwrap();
        let release = release(root.path());
        let dist = DistDir::new(root.path().join("dist"));
        stage_all(&release, &dist);
        (root, release, dist)
    }

    #[test]
    fn distroless_context_holds_one_payload_per_platform() {
        let (_root, release, dist) = setup();
        let dir = context(&release, &dist).unwrap();
        // amd64 has a musl build, arm64 only a GNU one, so both run on cc.
        let amd64 = fs::read_to_string(dir.join("amd64/tool")).unwrap();
        assert!(amd64.contains("x86_64-unknown-linux-musl"), "{amd64}");
        let arm64 = fs::read_to_string(dir.join("arm64/tool-helper")).unwrap();
        assert!(arm64.contains("aarch64-unknown-linux-gnu"), "{arm64}");
        assert!(!dir.join("amd64/LICENSE").exists());
        assert_eq!(
            fs::read_to_string(dir.join("Dockerfile")).unwrap(),
            r#"FROM gcr.io/distroless/cc-debian12:nonroot
ARG TARGETARCH
LABEL \
      org.opencontainers.image.description="A tool for tests" \
      org.opencontainers.image.licenses="MPL-2.0" \
      org.opencontainers.image.source="https://github.com/acme/tool" \
      org.opencontainers.image.title="tool" \
      org.opencontainers.image.url="https://github.com/acme/tool" \
      org.opencontainers.image.vendor="Acme" \
      org.opencontainers.image.version="1.2.3"
COPY ${TARGETARCH}/ /usr/local/bin/
ENV HOME="/var/lib/tool"
ENV TOOL_DATA="/var/lib/tool"
USER nonroot:nonroot
WORKDIR /var/lib/tool
ENTRYPOINT ["/usr/local/bin/tool"]
CMD ["--port","8001"]
"#
        );
    }

    #[test]
    fn static_base_when_every_platform_is_musl() {
        let (_root, mut release, dist) = setup();
        release
            .plan
            .targets
            .retain(|planned| planned.target.triple() != "aarch64-unknown-linux-gnu");
        let dir = context(&release, &dist).unwrap();
        let dockerfile = fs::read_to_string(dir.join("Dockerfile")).unwrap();
        assert!(dockerfile.starts_with(&format!("FROM {DISTROLESS_STATIC}\n")));
        assert!(
            !dir.join("arm64").exists(),
            "the previous context is replaced"
        );
    }

    #[test]
    fn debian_base_installs_packages_and_a_service_user() {
        let (_root, mut release, dist) = setup();
        let oci = &mut release.config.products[0].oci;
        oci.packages = vec!["ca-certificates".into(), "libasound2".into()];
        oci.expose = vec![8001];
        oci.volumes = vec!["{state_dir}".into()];
        oci.environment = BTreeMap::from([("TOOL_DATA".into(), "{state_dir}/data".into())]);
        oci.args = vec!["--port".into(), "8001".into()];
        let dir = context(&release, &dist).unwrap();
        let amd64 = fs::read_to_string(dir.join("amd64/tool")).unwrap();
        assert!(
            amd64.contains("x86_64-unknown-linux-gnu"),
            "GNU builds on Debian"
        );
        let dockerfile = fs::read_to_string(dir.join("Dockerfile")).unwrap();
        let body = dockerfile.split_once("COPY").unwrap();
        assert!(
            body.0
                .starts_with("FROM debian:bookworm-slim\nARG TARGETARCH\n")
        );
        assert!(body.0.ends_with(
            "RUN apt-get update \\
 && apt-get install -y --no-install-recommends ca-certificates libasound2 \\
 && rm -rf /var/lib/apt/lists/*
RUN useradd --system --user-group --home-dir /var/lib/tool --shell /usr/sbin/nologin tool \\
 && mkdir -p /var/lib/tool \\
 && chown tool:tool /var/lib/tool
"
        ));
        assert_eq!(
            body.1,
            r#" ${TARGETARCH}/ /usr/local/bin/
ENV HOME="/var/lib/tool"
ENV TOOL_DATA="/var/lib/tool/data"
USER tool:tool
WORKDIR /var/lib/tool
VOLUME ["/var/lib/tool"]
EXPOSE 8001
ENTRYPOINT ["/usr/local/bin/tool"]
CMD ["--port","8001"]
"#
        );
    }

    #[test]
    fn needs_linux_payloads() {
        let root = tempfile::tempdir().unwrap();
        let mut release = release(root.path());
        let dist = DistDir::new(root.path().join("dist"));
        let error = context(&release, &dist).unwrap_err();
        assert!(error.to_string().contains("stage it"), "{error}");
        release
            .plan
            .targets
            .retain(|planned| planned.target.os() != crate::dist::target::Os::Linux);
        let error = context(&release, &dist).unwrap_err();
        assert!(error.to_string().contains("no Linux target"), "{error}");
    }

    /// Writes the fixture's distroless and Debian contexts under
    /// `CLIPPIER_DIST_OCI_OUT` for building with Docker. Run with
    /// `cargo test -p clippier --lib -- --ignored writes_contexts`.
    #[test]
    #[ignore = "writes contexts for a Docker build"]
    fn writes_contexts_for_docker() {
        let out = PathBuf::from(std::env::var_os("CLIPPIER_DIST_OCI_OUT").unwrap());
        let (_root, mut release, _) = setup();
        for name in ["distroless", "debian"] {
            let dist = DistDir::new(out.join(name));
            let _ = fs::remove_dir_all(dist.root());
            stage_all(&release, &dist);
            context(&release, &dist).unwrap();
            let oci = &mut release.config.products[0].oci;
            oci.packages = vec!["ca-certificates".into()];
            oci.environment = BTreeMap::from([("TOOL_DATA".into(), "{state_dir}/data".into())]);
            oci.expose = vec![8001];
            oci.args = vec!["--port".into(), "8001".into()];
        }
    }
}
