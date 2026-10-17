//! Lossless rustc extern syntax and bounded, cwd-aware artifact resolution.
use std::{
    collections::BTreeSet,
    fs,
    path::{Path, PathBuf},
};

/// One occurrence, not a map: rustc permits repeated extern names and forms.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub(super) struct ExternArgument {
    pub alias: String,
    pub modifiers: Vec<String>,
    pub path: Option<PathBuf>,
}

pub(super) fn parse(args: &[String]) -> Result<Vec<ExternArgument>, String> {
    let mut result = Vec::new();
    let mut index = 0;
    while index < args.len() {
        let value = if args[index] == "--extern" {
            index += 1;
            Some(
                args.get(index)
                    .ok_or("--extern is missing its value")?
                    .as_str(),
            )
        } else {
            args[index].strip_prefix("--extern=")
        };
        if let Some(value) = value {
            let (name, path) = value
                .split_once('=')
                .map_or((value, None), |(name, path)| (name, Some(path)));
            let (modifiers, alias) = name
                .split_once(':')
                .map_or((None, name), |(modifiers, alias)| (Some(modifiers), alias));
            if alias.is_empty()
                || !alias.chars().enumerate().all(|(i, ch)| {
                    ch == '_'
                        || if i == 0 {
                            ch.is_alphabetic()
                        } else {
                            ch.is_alphanumeric()
                        }
                })
            {
                return Err(format!("invalid --extern crate name in {value:?}"));
            }
            let modifiers: Vec<_> = modifiers.map_or_else(Vec::new, |value| {
                value.split(',').map(str::to_owned).collect()
            });
            let mut seen = BTreeSet::new();
            for modifier in &modifiers {
                if !matches!(
                    modifier.as_str(),
                    "priv" | "noprelude" | "nounused" | "force"
                ) {
                    return Err(format!(
                        "unsupported --extern modifier {modifier:?} for {alias}"
                    ));
                }
                if !seen.insert(modifier) {
                    return Err(format!(
                        "duplicate --extern modifier {modifier:?} for {alias}"
                    ));
                }
            }
            if path == Some("") {
                return Err(format!("empty --extern artifact path for {alias}"));
            }
            result.push(ExternArgument {
                alias: alias.to_owned(),
                modifiers,
                path: path.map(PathBuf::from),
            });
        }
        index += 1;
    }
    Ok(result)
}

#[derive(Debug)]
pub(super) struct ResolvedExtern {
    pub alias: String,
    pub artifact: PathBuf,
    pub sysroot: bool,
}

pub(super) fn resolve(
    args: &[String],
    cwd: &Path,
    rustc: &Path,
) -> Result<Vec<ResolvedExtern>, String> {
    let inventory = parse(args)?;
    let mut result = Vec::new();
    for argument in &inventory {
        if argument
            .modifiers
            .iter()
            .any(|modifier| modifier == "nounused")
        {
            return Err(format!(
                "extern {} uses nounused; exhaustive usage classification unavailable",
                argument.alias
            ));
        }
        if argument.path.is_none()
            && inventory
                .iter()
                .any(|other| other.alias == argument.alias && other.path.is_some())
        {
            continue;
        }
        let (artifact, sysroot) = if let Some(path) = &argument.path {
            (explicit_path(path, cwd)?, false)
        } else {
            (sysroot_artifact(&argument.alias, args, cwd, rustc)?, true)
        };
        result.push(ResolvedExtern {
            alias: argument.alias.clone(),
            artifact,
            sysroot,
        });
    }
    Ok(result)
}

pub(super) fn explicit_path(path: &Path, cwd: &Path) -> Result<PathBuf, String> {
    let path = if path.is_absolute() {
        path.to_owned()
    } else {
        cwd.join(path)
    };
    path.canonicalize()
        .map_err(|error| format!("extern artifact {}: {error}", path.display()))
}

/// Resolve a name-only extern only inside the selected compiler's sysroot.
/// An absent/ambiguous match is not an absent dependency observation.
pub(super) fn sysroot_artifact(
    alias: &str,
    args: &[String],
    cwd: &Path,
    rustc: &Path,
) -> Result<PathBuf, String> {
    let option = |name: &str| -> Result<Option<String>, String> {
        let mut values = Vec::new();
        for (index, arg) in args.iter().enumerate() {
            if arg == name {
                values.push(
                    args.get(index + 1)
                        .ok_or_else(|| format!("{name} value missing"))?
                        .clone(),
                );
            } else if let Some(value) = arg.strip_prefix(&format!("{name}=")) {
                values.push(value.to_owned());
            }
        }
        if values.len() > 1 {
            return Err(format!(
                "repeated {name} prevents unambiguous sysroot resolution"
            ));
        }
        Ok(values.pop())
    };
    let root = option("--sysroot")?.map_or_else(
        || {
            rustc
                .parent()
                .and_then(Path::parent)
                .map(Path::to_owned)
                .ok_or_else(|| "compiler has no sysroot parent".to_owned())
        },
        |root| Ok(cwd.join(root)),
    )?;
    let rustlib = root.join("lib/rustlib");
    let targets = sysroot_targets(alias, &rustlib, option("--target")?)?;
    let mut matches = BTreeSet::new();
    for target in targets {
        let directory = target.join("lib");
        let entries = fs::read_dir(&directory)
            .map_err(|e| format!("name-only extern {alias}: {}: {e}", directory.display()))?;
        for (index, entry) in entries.enumerate() {
            if index >= 10_000 {
                return Err("sysroot artifact inventory bound exceeded".into());
            }
            let path = entry.map_err(|e| e.to_string())?.path();
            let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
                continue;
            };
            // rlib and rmeta are equivalent representations only when their stem matches.
            if name.starts_with(&format!("lib{alias}-"))
                && matches!(
                    path.extension().and_then(|s| s.to_str()),
                    Some("rlib" | "rmeta")
                )
            {
                matches.insert(path.with_extension(""));
            }
        }
    }
    if matches.len() != 1 {
        return Err(format!(
            "name-only extern {alias}: expected one sysroot artifact identity, found {}",
            matches.len()
        ));
    }
    let stem = matches.pop_first().ok_or("sysroot artifact missing")?;
    let path = if stem.with_extension("rlib").is_file() {
        stem.with_extension("rlib")
    } else {
        stem.with_extension("rmeta")
    };
    explicit_path(&path, cwd)
}

fn sysroot_targets(
    alias: &str,
    rustlib: &Path,
    target: Option<String>,
) -> Result<Vec<PathBuf>, String> {
    let targets = if let Some(target) = target {
        if Path::new(&target).components().count() != 1 || target == "." || target == ".." {
            return Err("custom target sysroot resolution is unsupported".into());
        }
        vec![rustlib.join(target)]
    } else {
        let mut hosts = Vec::new();
        let mut targets = Vec::new();
        for (index, entry) in fs::read_dir(rustlib)
            .map_err(|e| {
                format!(
                    "name-only extern {alias}: cannot inspect {}: {e}",
                    rustlib.display()
                )
            })?
            .enumerate()
        {
            if index >= 256 {
                return Err("sysroot target inventory bound exceeded".into());
            }
            let entry = entry.map_err(|e| e.to_string())?;
            let path = entry.path();
            if let Some(name) = path
                .file_name()
                .and_then(|name| name.to_str())
                .and_then(|name| name.strip_prefix("manifest-rustc-"))
            {
                hosts.push(rustlib.join(name));
            }
            if path.join("lib").is_dir() {
                targets.push(path);
            }
        }
        if hosts.len() == 1 {
            hosts
        } else if hosts.is_empty() && targets.len() == 1 {
            targets
        } else {
            return Err(format!(
                "name-only extern {alias}: compiler host sysroot is ambiguous"
            ));
        }
    };
    Ok(targets)
}

#[cfg(test)]
mod tests {
    use super::*;
    fn args(values: &[&str]) -> Vec<String> {
        values.iter().map(|s| (*s).to_owned()).collect()
    }
    #[test]
    fn modifiers_repetitions_and_name_only_are_lossless() {
        let values = parse(&args(&[
            "--extern",
            "priv,noprelude:dep=../lib=a.rlib",
            "--extern=dep=other",
            "--extern",
            "std",
        ]))
        .unwrap();
        assert_eq!(values.len(), 3);
        assert_eq!(values[0].modifiers, ["priv", "noprelude"]);
        assert_eq!(values[0].path, Some(PathBuf::from("../lib=a.rlib")));
        assert_eq!(values[2].path, None);
    }
    #[test]
    fn repeated_name_only_and_explicit_forms_resolve_without_sysroot_guessing() {
        let temp = tempfile::tempdir().unwrap();
        fs::write(temp.path().join("dep=a.rmeta"), b"test").unwrap();
        let inventory = resolve(
            &args(&[
                "--extern=dep",
                "--extern",
                "priv:dep=dep=a.rmeta",
                "--extern=dep=./dep=a.rmeta",
            ]),
            temp.path(),
            Path::new("/absent/rustc"),
        )
        .unwrap();
        assert_eq!(inventory.len(), 2);
        assert_eq!(inventory[0].artifact, inventory[1].artifact);
        assert!(!inventory[0].sysroot);
        assert!(
            resolve(
                &args(&["--extern=nounused:dep=dep=a.rmeta"]),
                temp.path(),
                Path::new("/absent/rustc")
            )
            .unwrap_err()
            .contains("exhaustive")
        );
    }
    #[test]
    fn malformed_values_have_specific_errors() {
        for value in ["", "2dep=x", "dep=", "unknown:dep=x", "priv,priv:dep=x"] {
            assert!(parse(&args(&["--extern", value])).is_err(), "{value}");
        }
        assert!(parse(&args(&["--extern"])).unwrap_err().contains("missing"));
    }
    #[test]
    fn relative_paths_and_sysroot_are_hermetic() {
        let temp = tempfile::tempdir().unwrap();
        let lib = temp.path().join("lib/rustlib/test-target/lib");
        fs::create_dir_all(&lib).unwrap();
        fs::write(lib.join("libstd-abc.rlib"), b"test").unwrap();
        fs::write(lib.join("libstd-abc.rmeta"), b"test").unwrap();
        let arguments = args(&[
            "--sysroot",
            temp.path().to_str().unwrap(),
            "--target=test-target",
        ]);
        let path =
            sysroot_artifact("std", &arguments, temp.path(), Path::new("/unused/rustc")).unwrap();
        assert_eq!(
            path,
            explicit_path(
                Path::new("lib/rustlib/test-target/lib/libstd-abc.rlib"),
                temp.path()
            )
            .unwrap()
        );
        fs::write(lib.join("libstd-other.rlib"), b"other").unwrap();
        assert!(
            sysroot_artifact("std", &arguments, temp.path(), Path::new("/unused/rustc"))
                .unwrap_err()
                .contains("found 2")
        );
    }
}
