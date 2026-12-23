//! The app being built, as Cargo sees it: its crate and config, the plugins in
//! its dependencies, and the toolkits in the `HyperChad` checkout its lock file
//! pins (so the Kotlin, Swift and Dart are always those of the Rust).

use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    path::{Path, PathBuf},
};

use anyhow::{Context as _, Result, bail};
use cargo_metadata::{Metadata, MetadataCommand, Package, PackageId};

use crate::config::{AppConfig, PluginConfig};

/// A plugin: its config and its crate's directory, which its sources are
/// relative to.
#[derive(Clone, Debug)]
pub struct Plugin {
    pub config: PluginConfig,
    pub dir: PathBuf,
}

#[derive(Debug)]
pub struct Project {
    /// The workspace the app's crate is in, where Cargo runs.
    pub workspace: PathBuf,
    /// Cargo's target directory.
    pub target: PathBuf,
    /// The app's crate.
    pub package: String,
    /// Its directory, which the config's paths are relative to.
    pub dir: PathBuf,
    /// The library it builds (`moosicbox_app_mobile` for
    /// `libmoosicbox_app_mobile.so`).
    pub library: String,
    pub version: String,
    pub config: AppConfig,
    /// In dependency order, the app's own (if it has one) last.
    pub plugins: Vec<Plugin>,
    /// `hyperchad_renderer_android`'s toolkit: the Gradle modules.
    pub android_toolkit: Option<PathBuf>,
    /// `hyperchad_renderer_ios`'s toolkit: the Swift sources and `build-app.sh`.
    pub ios_toolkit: Option<PathBuf>,
    /// The Flutter toolkit (`hyperchad_flutter`) and its example, whose iOS
    /// project the Flutter apps start from.
    pub flutter_toolkit: Option<PathBuf>,
    /// The `rustls-platform-verifier-android` version Cargo resolved, if the
    /// app verifies HTTPS with Android's trust store: its Kotlin half must
    /// match.
    pub rustls_verifier: Option<String>,
}

impl Project {
    /// The app crate `package` (or the one in the current directory) of the
    /// workspace in the current directory.
    pub fn load(package: Option<&str>) -> Result<Self> {
        let metadata = MetadataCommand::new()
            .exec()
            .context("running cargo metadata")?;
        let root = if let Some(name) = package {
            metadata
                .workspace_packages()
                .into_iter()
                .find(|candidate| candidate.name.as_str() == name)
                .with_context(|| format!("no package {name} in this workspace"))?
        } else {
            let here = std::env::current_dir()?;
            metadata
                .workspace_packages()
                .into_iter()
                .find(|candidate| {
                    candidate.manifest_path.parent().map(Path::new) == Some(here.as_path())
                })
                .context("not in an app crate's directory: pass --package")?
        };
        let app = root.metadata.pointer("/hyperchad/app").with_context(|| {
            format!(
                "{} has no [package.metadata.hyperchad.app]",
                root.name.as_str()
            )
        })?;
        let config: AppConfig = serde_json::from_value(app.clone()).with_context(|| {
            format!("{}'s [package.metadata.hyperchad.app]", root.name.as_str())
        })?;
        let library = root
            .targets
            .iter()
            .find(|target| {
                target
                    .kind
                    .iter()
                    .any(|kind| matches!(kind.to_string().as_str(), "cdylib" | "staticlib"))
            })
            .map(|target| target.name.replace('-', "_"))
            .with_context(|| format!("{} builds no cdylib or staticlib", root.name.as_str()))?;
        let dir = package_dir(root);
        let plugins = plugins(&metadata, root)?;
        let toolkit = |crate_name: &str, sub: &str| {
            metadata
                .packages
                .iter()
                .find(|candidate| candidate.name.as_str() == crate_name)
                .map(|found| package_dir(found).join(sub))
                .filter(|path| path.is_dir())
        };
        Ok(Self {
            workspace: metadata.workspace_root.clone().into_std_path_buf(),
            target: metadata.target_directory.clone().into_std_path_buf(),
            package: root.name.to_string(),
            version: root.version.to_string(),
            dir,
            library,
            config,
            plugins,
            android_toolkit: toolkit("hyperchad_renderer_android", "toolkit"),
            ios_toolkit: toolkit("hyperchad_renderer_ios", "toolkit"),
            flutter_toolkit: toolkit("hyperchad_renderer_native", "../flutter"),
            rustls_verifier: metadata
                .packages
                .iter()
                .find(|candidate| candidate.name.as_str() == "rustls-platform-verifier-android")
                .map(|found| found.version.to_string()),
        })
    }

    /// The name people see.
    pub fn name(&self) -> String {
        self.config
            .name
            .clone()
            .unwrap_or_else(|| self.package.clone())
    }

    /// The application / bundle id.
    pub fn id(&self) -> String {
        self.config
            .id
            .clone()
            .unwrap_or_else(|| format!("com.example.{}", self.package.replace('-', "_")))
    }

    /// Android's application id.
    pub fn android_id(&self) -> String {
        self.config.android.id.clone().unwrap_or_else(|| self.id())
    }

    /// iOS's bundle id.
    pub fn ios_id(&self) -> String {
        self.config.ios.id.clone().unwrap_or_else(|| self.id())
    }

    /// The name under iOS's home screen icon.
    pub fn ios_display_name(&self) -> String {
        self.config
            .ios
            .display_name
            .clone()
            .unwrap_or_else(|| self.name())
    }

    /// A path from the app's config, relative to its crate.
    pub fn path(&self, relative: &Path) -> PathBuf {
        self.dir.join(relative)
    }

    /// Where `hyperchad-app` keeps what it generates for `toolkit`.
    pub fn build_dir(&self, toolkit: &str) -> PathBuf {
        self.target
            .join("hyperchad")
            .join(&self.package)
            .join(toolkit)
    }

    /// Where the built apps go.
    pub fn out_dir(&self) -> PathBuf {
        self.target
            .join("hyperchad")
            .join(&self.package)
            .join("out")
    }

    /// The Cargo features `toolkit` builds the app's crate with.
    pub fn features(&self, toolkit: &str) -> Vec<String> {
        self.config
            .features
            .get(toolkit)
            .cloned()
            .unwrap_or_default()
    }

    pub fn require<'a>(dir: Option<&'a PathBuf>, what: &str) -> Result<&'a PathBuf> {
        match dir {
            Some(dir) => Ok(dir),
            None => bail!("the app doesn't depend on {what}"),
        }
    }
}

fn package_dir(package: &Package) -> PathBuf {
    package
        .manifest_path
        .parent()
        .map_or_else(PathBuf::new, |dir| dir.as_std_path().to_path_buf())
}

/// The plugins among `root`'s dependencies (and `root` itself, if it declares
/// one), dependencies before their dependents.
fn plugins(metadata: &Metadata, root: &Package) -> Result<Vec<Plugin>> {
    let resolve = metadata
        .resolve
        .as_ref()
        .context("cargo metadata resolved no dependencies")?;
    let nodes = resolve
        .nodes
        .iter()
        .map(|node| (&node.id, node))
        .collect::<BTreeMap<&PackageId, _>>();
    let packages = metadata
        .packages
        .iter()
        .map(|package| (&package.id, package))
        .collect::<BTreeMap<&PackageId, _>>();
    // Breadth-first from the app, normal dependencies only, then reversed so
    // dependencies come first.
    let mut seen = BTreeSet::new();
    let mut queue = VecDeque::from([&root.id]);
    let mut order = Vec::new();
    while let Some(id) = queue.pop_front() {
        if !seen.insert(id) {
            continue;
        }
        order.push(id);
        if let Some(node) = nodes.get(id) {
            for dep in &node.deps {
                let normal = dep
                    .dep_kinds
                    .iter()
                    .any(|kind| kind.kind == cargo_metadata::DependencyKind::Normal);
                if normal {
                    queue.push_back(&dep.pkg);
                }
            }
        }
    }
    order.reverse();
    let mut found = Vec::new();
    for id in order {
        let Some(package) = packages.get(id) else {
            continue;
        };
        if let Some(plugin) = package.metadata.pointer("/hyperchad/plugin") {
            let config: PluginConfig =
                serde_json::from_value(plugin.clone()).with_context(|| {
                    format!(
                        "{}'s [package.metadata.hyperchad.plugin]",
                        package.name.as_str()
                    )
                })?;
            found.push(Plugin {
                config,
                dir: package_dir(package),
            });
        }
    }
    for plugin in &found {
        let uses = plugin
            .config
            .android
            .iter()
            .flat_map(|android| &android.plugins);
        for name in uses {
            if !found.iter().any(|other| other.config.name == *name) {
                anyhow::bail!(
                    "the plugin `{}` uses the plugin `{name}`, which isn't among the app's dependencies",
                    plugin.config.name
                );
            }
        }
    }
    Ok(found)
}
