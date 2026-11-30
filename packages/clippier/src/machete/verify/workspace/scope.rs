//! Scratch-workspace scope reduction for members whose sources are unavailable.
//!
//! A workspace member (or a path dependency) whose manifest lives in an absent or
//! empty local source makes `cargo metadata` fail for the whole workspace. The
//! disposable copy instead drops exactly those members, and every member whose
//! path-dependency closure reaches them, so the rest still compiles. The
//! checkout is never edited, and each reduction is reported.
use super::super::super::source_availability::{SourceAvailabilityReport, match_missing_path};
use super::super::BoxError;
use serde::Serialize;
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Component, Path, PathBuf},
};
use toml_edit::{DocumentMut, Item, Value};

/// A directory removed from the scratch workspace, with the reason.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ScopeReduction {
    /// Project-relative package directory.
    pub path: PathBuf,
    /// Package name, when its manifest is available.
    pub package: Option<String>,
    /// Why it cannot be compiled from local sources.
    pub reason: String,
}

const DEPENDENCY_SECTIONS: [&str; 3] = ["dependencies", "dev-dependencies", "build-dependencies"];

/// Lexically normalize a project-relative path; `None` if it escapes the project.
fn normalize(path: &Path) -> Option<PathBuf> {
    let mut result = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                if !result.pop() {
                    return None;
                }
            }
            Component::Normal(part) => result.push(part),
            Component::RootDir | Component::Prefix(_) => return None,
        }
    }
    Some(result)
}

fn strings(item: Option<&Item>) -> Vec<String> {
    item.and_then(Item::as_array)
        .map_or_else(Vec::new, |array| {
            array
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect()
        })
}

fn glob_set(patterns: &[String]) -> Result<globset::GlobSet, BoxError> {
    let mut builder = globset::GlobSetBuilder::new();
    for pattern in patterns {
        builder.add(
            globset::GlobBuilder::new(pattern.trim_end_matches('/'))
                .literal_separator(true)
                .build()?,
        );
    }
    Ok(builder.build()?)
}

/// Every package manifest directory in the project, keyed by relative path.
fn manifests(project: &Path) -> BTreeMap<PathBuf, DocumentMut> {
    let mut result = BTreeMap::new();
    let mut pending = vec![PathBuf::new()];
    while let Some(relative) = pending.pop() {
        let Ok(entries) = fs::read_dir(project.join(&relative)) else {
            continue;
        };
        for entry in entries.flatten() {
            let name = entry.file_name();
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            if kind.is_dir() && !super::omitted_operational_name(&name) {
                pending.push(relative.join(&name));
            } else if kind.is_file()
                && name == "Cargo.toml"
                && let Ok(text) = fs::read_to_string(entry.path())
                && let Ok(document) = text.parse::<DocumentMut>()
            {
                result.insert(relative.clone(), document);
            }
        }
    }
    result
}

/// Project-relative directories this manifest depends on through `path` keys,
/// including `workspace = true` inheritance of workspace path dependencies.
fn path_dependencies(
    directory: &Path,
    document: &DocumentMut,
    workspace_dependencies: Option<&Item>,
) -> BTreeSet<PathBuf> {
    let mut tables = DEPENDENCY_SECTIONS
        .iter()
        .filter_map(|section| document.get(section))
        .collect::<Vec<_>>();
    if let Some(targets) = document.get("target").and_then(Item::as_table_like) {
        for (_, target) in targets.iter() {
            tables.extend(
                DEPENDENCY_SECTIONS
                    .iter()
                    .filter_map(|section| target.get(section)),
            );
        }
    }
    let mut result = BTreeSet::new();
    for table in tables.into_iter().filter_map(Item::as_table_like) {
        for (key, item) in table.iter() {
            let inherited = || {
                (item.get("workspace").and_then(Item::as_bool) == Some(true))
                    .then(|| {
                        workspace_dependencies
                            .and_then(|dependencies| dependencies.get(key))
                            .and_then(|dependency| dependency.get("path"))
                            .and_then(Item::as_str)
                            .and_then(|path| normalize(Path::new(path)))
                    })
                    .flatten()
            };
            result.extend(
                item.get("path")
                    .and_then(Item::as_str)
                    .map_or_else(inherited, |path| normalize(&directory.join(path))),
            );
        }
    }
    result
}

/// Remove unavailable members and their path-dependents from the scratch
/// workspace manifest at `project/Cargo.toml`, returning what was removed.
///
/// Missing manifests that are not inside an absent/empty local source are left
/// alone, so Cargo still reports them as ordinary errors. If the root package
/// itself depends on an unavailable manifest, nothing is changed.
///
/// # Errors
/// * Unreadable or invalid root manifest, invalid member globs, or write failures.
pub(super) fn reduce(
    project: &Path,
    sources: &SourceAvailabilityReport,
) -> Result<Vec<ScopeReduction>, BoxError> {
    let root_path = project.join("Cargo.toml");
    let mut root: DocumentMut = fs::read_to_string(&root_path)?.parse()?;
    let reductions = find(project, &root, sources)?;
    if reductions.is_empty() {
        return Ok(Vec::new());
    }
    apply(project, &mut root, &reductions, sources)?;
    fs::write(&root_path, root.to_string())?;
    Ok(reductions
        .into_iter()
        .map(|(path, reason)| ScopeReduction {
            package: fs::read_to_string(project.join(&path).join("Cargo.toml"))
                .ok()
                .and_then(|text| text.parse::<DocumentMut>().ok())
                .and_then(|document| {
                    document
                        .get("package")
                        .and_then(|package| package.get("name"))
                        .and_then(Item::as_str)
                        .map(str::to_owned)
                }),
            path,
            reason,
        })
        .collect())
}

/// Directories that cannot be compiled from local sources, with reasons.
fn find(
    project: &Path,
    root: &DocumentMut,
    sources: &SourceAvailabilityReport,
) -> Result<BTreeMap<PathBuf, String>, BoxError> {
    let Some(workspace) = root.get("workspace") else {
        return Ok(BTreeMap::new());
    };
    let members = strings(workspace.get("members"));
    let excluded = glob_set(&strings(workspace.get("exclude")))?;
    let member_globs = glob_set(&members)?;
    let workspace_dependencies = workspace.get("dependencies").cloned();
    let manifests = manifests(project);
    let unavailable = |directory: &Path| {
        (!project.join(directory).join("Cargo.toml").is_file())
            .then(|| match_missing_path(sources, &directory.join("Cargo.toml")))
            .flatten()
    };

    let mut reductions: BTreeMap<PathBuf, String> = BTreeMap::new();
    for member in &members {
        if member.contains(['*', '?', '[', '{']) {
            continue;
        }
        if let Some(directory) = normalize(Path::new(member))
            && let Some(source) = unavailable(&directory)
        {
            reductions.insert(
                directory,
                format!(
                    "manifest is in unavailable local source {}",
                    source.source_path.display()
                ),
            );
        }
    }
    // Fixpoint over path dependencies: a manifest is unusable when it depends on
    // an unavailable manifest or on another unusable one.
    let dependencies = manifests
        .iter()
        .map(|(directory, document)| {
            (
                directory.clone(),
                path_dependencies(directory, document, workspace_dependencies.as_ref()),
            )
        })
        .collect::<BTreeMap<_, _>>();
    loop {
        let mut added = false;
        for (directory, targets) in &dependencies {
            if reductions.contains_key(directory) {
                continue;
            }
            for target in targets {
                let reason = if let Some(source) = unavailable(target) {
                    Some(format!(
                        "path dependency {} is in unavailable local source {}",
                        target.display(),
                        source.source_path.display()
                    ))
                } else {
                    reductions.get(target).map(|_| {
                        format!(
                            "path dependency {} cannot be compiled from local sources",
                            target.display()
                        )
                    })
                };
                if let Some(reason) = reason {
                    reductions.insert(directory.clone(), reason);
                    added = true;
                    break;
                }
            }
        }
        if !added {
            break;
        }
    }
    // Only members and the manifests they reach are part of the workspace;
    // unrelated manifests (fixtures, nested projects) are not reported.
    let mut in_workspace = manifests
        .keys()
        .filter(|directory| {
            let text = directory.to_string_lossy();
            (directory.as_os_str().is_empty() && root.get("package").is_some())
                || (member_globs.is_match(text.as_ref()) && !excluded.is_match(text.as_ref()))
        })
        .cloned()
        .collect::<BTreeSet<_>>();
    in_workspace.extend(
        members
            .iter()
            .filter_map(|member| normalize(Path::new(member)))
            .filter(|directory| reductions.contains_key(directory)),
    );
    let mut pending = in_workspace.iter().cloned().collect::<Vec<_>>();
    while let Some(directory) = pending.pop() {
        for target in dependencies.get(&directory).into_iter().flatten() {
            if in_workspace.insert(target.clone()) {
                pending.push(target.clone());
            }
        }
    }
    reductions.retain(|directory, _| in_workspace.contains(directory));
    if reductions.contains_key(Path::new("")) {
        reductions.clear();
    }
    Ok(reductions)
}

/// Rewrite the scratch root manifest so Cargo never loads `reductions`.
fn apply(
    project: &Path,
    root: &mut DocumentMut,
    reductions: &BTreeMap<PathBuf, String>,
    sources: &SourceAvailabilityReport,
) -> Result<(), BoxError> {
    let workspace = root.get("workspace").ok_or("workspace table missing")?;
    let member_globs = glob_set(&strings(workspace.get("members")))?;
    let excluded = glob_set(&strings(workspace.get("exclude")))?;
    let unavailable = |directory: &Path| {
        (!project.join(directory).join("Cargo.toml").is_file())
            .then(|| match_missing_path(sources, &directory.join("Cargo.toml")))
            .flatten()
    };

    let reduced = |entry: &str| {
        normalize(Path::new(entry)).is_some_and(|directory| reductions.contains_key(&directory))
    };
    let workspace = root["workspace"]
        .as_table_like_mut()
        .ok_or("workspace table missing")?;
    for key in ["members", "default-members"] {
        if let Some(array) = workspace.get_mut(key).and_then(Item::as_array_mut) {
            array.retain(|value| value.as_str().is_none_or(|entry| !reduced(entry)));
        }
    }
    // Members still matched by a glob must be excluded explicitly; existing
    // unusable directories are excluded whether or not a glob matches them.
    let exclusions = reductions
        .keys()
        .filter(|directory| {
            let text = directory.to_string_lossy();
            project.join(directory).is_dir()
                && member_globs.is_match(text.as_ref())
                && !excluded.is_match(text.as_ref())
        })
        .map(|directory| directory.to_string_lossy().into_owned())
        .collect::<Vec<_>>();
    if !exclusions.is_empty() {
        let exclude = workspace
            .entry("exclude")
            .or_insert_with(|| Item::Value(Value::Array(toml_edit::Array::new())));
        let array = exclude
            .as_array_mut()
            .ok_or("workspace.exclude is not an array")?;
        for directory in exclusions {
            array.push(directory);
        }
    }
    // Patches pointing at unusable manifests would fail to load as well.
    if let Some(patches) = root.get_mut("patch").and_then(Item::as_table_like_mut) {
        for (_, registry) in patches.iter_mut() {
            if let Some(entries) = registry.as_table_like_mut() {
                let remove = entries
                    .iter()
                    .filter(|(_, entry)| {
                        entry
                            .get("path")
                            .and_then(Item::as_str)
                            .and_then(|path| normalize(Path::new(path)))
                            .is_some_and(|directory| {
                                reductions.contains_key(&directory)
                                    || unavailable(&directory).is_some()
                            })
                    })
                    .map(|(key, _)| key.to_owned())
                    .collect::<Vec<_>>();
                for key in remove {
                    entries.remove(&key);
                }
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(root: &Path, path: &str, text: &str) {
        let path = root.join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }

    fn package(root: &Path, directory: &str, dependencies: &str) {
        write(
            root,
            &format!("{directory}/Cargo.toml"),
            &format!(
                "[package]\nname='{}'\nversion='0.1.0'\n[dependencies]\n{dependencies}",
                directory.replace(['/', ' '], "_")
            ),
        );
    }

    /// Declares `vendor/missing crate` as a submodule that is not checked out.
    fn project(manifest: &str) -> tempfile::TempDir {
        let root = tempfile::tempdir().unwrap();
        write(root.path(), "Cargo.toml", manifest);
        write(
            root.path(),
            ".gitmodules",
            "[submodule \"anything\"]\npath = vendor/missing crate\nurl = https://invalid.example/never-fetch\n",
        );
        package(root.path(), "healthy", "");
        root
    }

    fn reduce_in(root: &Path) -> (Vec<ScopeReduction>, DocumentMut) {
        let sources = super::super::super::super::source_availability::discover(root);
        let reductions = reduce(root, &sources).unwrap();
        let manifest = fs::read_to_string(root.join("Cargo.toml"))
            .unwrap()
            .parse()
            .unwrap();
        (reductions, manifest)
    }

    fn paths(reductions: &[ScopeReduction]) -> Vec<&str> {
        reductions
            .iter()
            .map(|reduction| reduction.path.to_str().unwrap())
            .collect()
    }

    #[test]
    fn unavailable_members_and_their_path_dependents_leave_the_scratch_workspace() {
        let root = project(
            "[workspace]\nmembers=['healthy','vendor/missing crate','crates/*']\n\
             [workspace.dependencies]\nmissing={path='vendor/missing crate'}\n\
             [patch.crates-io]\nmissing={path='vendor/missing crate'}\n",
        );
        // Direct (inherited) and transitive path-dependents, both glob members.
        package(root.path(), "crates/direct", "missing={workspace=true}\n");
        package(root.path(), "crates/chained", "direct={path='../direct'}\n");
        package(
            root.path(),
            "crates/independent",
            "healthy={path='../../healthy'}\n",
        );
        // An unrelated manifest outside the workspace is never reported.
        package(
            root.path(),
            "tests/fixture",
            "missing={path='../../vendor/missing crate'}\n",
        );
        let (reductions, manifest) = reduce_in(root.path());
        assert_eq!(
            paths(&reductions),
            ["crates/chained", "crates/direct", "vendor/missing crate"]
        );
        assert!(reductions[2].reason.contains("unavailable local source"));
        assert!(reductions[0].reason.contains("crates/direct"));
        let workspace = &manifest["workspace"];
        assert_eq!(strings(workspace.get("members")), ["healthy", "crates/*"]);
        assert_eq!(
            strings(workspace.get("exclude")),
            ["crates/chained", "crates/direct"]
        );
        assert!(manifest["patch"]["crates-io"].get("missing").is_none());
    }

    #[test]
    fn missing_manifests_outside_unavailable_sources_are_left_to_cargo() {
        let manifest = "[workspace]\nmembers=['healthy','typo']\n";
        let root = project(manifest);
        let (reductions, _) = reduce_in(root.path());
        assert_eq!(reductions, Vec::new());
        assert_eq!(
            fs::read_to_string(root.path().join("Cargo.toml")).unwrap(),
            manifest
        );
    }

    #[test]
    fn a_root_package_needing_unavailable_source_is_not_reduced() {
        let manifest = "[package]\nname='root'\nversion='0.1.0'\n\
                        [dependencies]\nmissing={path='vendor/missing crate'}\n\
                        [workspace]\nmembers=['healthy']\n";
        let root = project(manifest);
        let (reductions, _) = reduce_in(root.path());
        assert_eq!(reductions, Vec::new());
        assert_eq!(
            fs::read_to_string(root.path().join("Cargo.toml")).unwrap(),
            manifest
        );
    }
}
