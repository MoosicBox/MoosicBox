//! Publishing to winget, through komac.
//!
//! komac opens a pull request to `microsoft/winget-pkgs` that adds the new
//! version of a package from its installer URLs, reusing the metadata of
//! the previous version. It needs `GITHUB_TOKEN` (or `GH_TOKEN`) with the
//! `public_repo` scope. A package winget does not have yet is submitted
//! from the manifests of `clippier dist render winget` (`komac submit`);
//! winget's moderators review a new package before it is published.

use std::process::{Command, Stdio};

use super::PublishOptions;
use crate::dist::{
    DistDir, DistError, Result, plan::Release, render::winget::manifest_dir, target::Os,
    util::display_command,
};

/// Publishes `release` to winget, through komac. A version winget already
/// has is skipped.
///
/// # Errors
///
/// * [`DistError::Config`] if no GitHub token is set
/// * [`DistError::Payload`] if the release has no Windows targets, or the
///   package is new and its manifests have not been rendered
/// * [`DistError::Spawn`] or [`DistError::Command`] if komac fails
pub fn publish(release: &Release, dist: &DistDir, options: PublishOptions) -> Result<()> {
    let token = ["GITHUB_TOKEN", "GH_TOKEN"]
        .into_iter()
        .find_map(|name| std::env::var(name).ok().filter(|token| !token.is_empty()))
        .ok_or_else(|| {
            DistError::Config("publishing to winget needs GITHUB_TOKEN or GH_TOKEN".into())
        })?;
    let id = release.product().winget_id(&release.config);

    let versions = match komac(&token, &["list-versions", &id, "--json"], false) {
        Ok(versions) => versions,
        Err(DistError::Command { stderr, .. }) if is_missing_package(&stderr) => {
            let args = submit_args(release, dist, options)?;
            let args: Vec<&str> = args.iter().map(String::as_str).collect();
            println!("{id} is new to winget; submitting its first version for review");
            komac(&token, &args, true)?;
            return Ok(());
        }
        Err(error) => return Err(error),
    };
    let versions: Vec<String> = serde_json::from_str(versions.trim())
        .map_err(|source| DistError::json(format!("komac list-versions {id}"), source))?;
    if versions.contains(&release.plan.version) {
        println!("winget already has {id} {}", release.plan.version);
        return Ok(());
    }

    let args = update_args(release, options)?;
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    komac(&token, &args, true)?;
    Ok(())
}

/// The `komac update` arguments that add the version of `release`.
///
/// # Errors
///
/// * [`DistError::Payload`] if the release has no Windows targets
pub fn update_args(release: &Release, options: PublishOptions) -> Result<Vec<String>> {
    let urls: Vec<String> = release
        .targets()
        .iter()
        .filter(|target| target.os() == Os::Windows)
        .map(|target| release.asset_url(&release.archive_name(target)))
        .collect();
    if urls.is_empty() {
        return Err(DistError::Payload(format!(
            "winget needs a Windows target, but `{}` builds none",
            release.plan.product
        )));
    }
    let mut args = vec![
        "update".to_string(),
        release.product().winget_id(&release.config),
        "--version".to_string(),
        release.plan.version.clone(),
        "--urls".to_string(),
    ];
    args.extend(urls);
    args.extend([
        "--release-notes-url".to_string(),
        format!(
            "{}/releases/tag/{}",
            release.config.repository_url(),
            release.plan.tag
        ),
        if options.dry_run {
            "--dry-run"
        } else {
            "--submit"
        }
        .to_string(),
    ]);
    Ok(args)
}

/// Whether komac's error output says the package is not in winget.
fn is_missing_package(stderr: &str) -> bool {
    stderr.contains("does not exist in microsoft/winget-pkgs")
}

/// The `komac submit` arguments that submit the rendered manifests of a
/// package winget does not have yet.
///
/// # Errors
///
/// * [`DistError::Payload`] if the manifests have not been rendered
fn submit_args(release: &Release, dist: &DistDir, options: PublishOptions) -> Result<Vec<String>> {
    let manifests = manifest_dir(&dist.manifests("winget"), release);
    if !manifests.is_dir() {
        return Err(DistError::Payload(format!(
            "{} is missing; run `clippier dist render winget` first",
            manifests.display()
        )));
    }
    Ok(vec![
        "submit".to_string(),
        manifests.display().to_string(),
        if options.dry_run {
            "--dry-run"
        } else {
            "--yes"
        }
        .to_string(),
    ])
}

/// Runs komac with `args`, passing it the GitHub token in its environment.
/// Its output is shown when `show_output` is set, and returned otherwise;
/// its standard error is captured for the error.
fn komac(token: &str, args: &[&str], show_output: bool) -> Result<String> {
    let mut command = Command::new("komac");
    command
        .args(args)
        .env("GITHUB_TOKEN", token)
        .env("NO_COLOR", "1")
        .stdin(Stdio::null())
        .stderr(Stdio::piped())
        .stdout(if show_output {
            Stdio::inherit()
        } else {
            Stdio::piped()
        });
    let display = display_command(&command);
    log::info!("running {display}");
    let output = command.output().map_err(|source| DistError::Spawn {
        program: "komac".into(),
        source,
    })?;
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    if output.status.success() {
        eprint!("{stderr}");
        Ok(String::from_utf8_lossy(&output.stdout).into_owned())
    } else {
        Err(DistError::Command {
            command: display,
            status: output.status,
            stderr,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dist::fixtures::archived;

    #[test]
    fn update_adds_the_windows_installers() {
        let root = tempfile::tempdir().unwrap();
        let (release, _) = archived(root.path());
        let url = "https://github.com/acme/tool/releases/download/tool-v1.2.3";
        assert_eq!(
            update_args(&release, PublishOptions::default()).unwrap(),
            [
                "update",
                "Acme.tool",
                "--version",
                "1.2.3",
                "--urls",
                &format!("{url}/tool-1.2.3-x86_64-pc-windows-msvc.zip"),
                "--release-notes-url",
                "https://github.com/acme/tool/releases/tag/tool-v1.2.3",
                "--submit",
            ]
        );
        let dry_run = update_args(&release, PublishOptions { dry_run: true }).unwrap();
        assert_eq!(dry_run.last().unwrap(), "--dry-run");
        assert!(!dry_run.iter().any(|arg| arg == "--submit"));
    }

    #[test]
    fn a_new_package_submits_its_rendered_manifests() {
        let root = tempfile::tempdir().unwrap();
        let (release, dist) = archived(root.path());
        assert!(is_missing_package(
            "Error: \n   0: Acme.tool does not exist in microsoft/winget-pkgs\n"
        ));
        assert!(!is_missing_package("Error: rate limited"));
        assert!(submit_args(&release, &dist, PublishOptions::default()).is_err());
        crate::dist::render::winget::render(&release, &dist).unwrap();
        let args = submit_args(&release, &dist, PublishOptions::default()).unwrap();
        assert_eq!(args[0], "submit");
        assert!(args[1].ends_with("manifests/a/Acme/tool/1.2.3"), "{args:?}");
        assert_eq!(args[2], "--yes");
        let dry_run = submit_args(&release, &dist, PublishOptions { dry_run: true }).unwrap();
        assert_eq!(dry_run[2], "--dry-run");
    }
}
