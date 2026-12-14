//! Publishing to winget, through komac.
//!
//! komac opens a pull request to `microsoft/winget-pkgs` that adds the new
//! version of a package from its installer URLs, reusing the metadata of
//! the previous version. It needs `GITHUB_TOKEN` (or `GH_TOKEN`) with the
//! `public_repo` scope. A package's first version cannot be added this way:
//! submit the manifests of `clippier dist render winget` instead.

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
/// * [`DistError::Config`] if the package is not in winget yet, explaining
///   how to submit its first version
/// * [`DistError::Payload`] if the release has no Windows targets
/// * [`DistError::Spawn`] or [`DistError::Command`] if komac fails
pub fn publish(release: &Release, dist: &DistDir, options: PublishOptions) -> Result<()> {
    let token = ["GITHUB_TOKEN", "GH_TOKEN"]
        .into_iter()
        .find_map(|name| std::env::var(name).ok().filter(|token| !token.is_empty()))
        .ok_or_else(|| {
            DistError::Config("publishing to winget needs GITHUB_TOKEN or GH_TOKEN".into())
        })?;
    let id = release.product().winget_id(&release.config);

    let versions =
        komac(&token, &["list-versions", &id, "--json"], false).map_err(|error| match &error {
            DistError::Command { stderr, .. } if is_missing_package(stderr) => {
                first_submission(release, dist, &id)
            }
            _ => error,
        })?;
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

/// The error explaining how to submit the first version of a package.
fn first_submission(release: &Release, dist: &DistDir, id: &str) -> DistError {
    let manifests = manifest_dir(&dist.manifests("winget"), release);
    DistError::Config(format!(
        "{id} is not in winget yet, and komac only adds versions to existing packages. \
         Submit the first version yourself: run `clippier dist render winget` and open a pull \
         request to microsoft/winget-pkgs adding {} at the same path (or run `komac submit {}`); \
         later versions are published automatically",
        manifests.display(),
        manifests.display()
    ))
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
    fn a_missing_package_explains_the_first_submission() {
        let root = tempfile::tempdir().unwrap();
        let (release, dist) = archived(root.path());
        assert!(is_missing_package(
            "Error: \n   0: Acme.tool does not exist in microsoft/winget-pkgs\n"
        ));
        assert!(!is_missing_package("Error: rate limited"));
        let message = first_submission(&release, &dist, "Acme.tool").to_string();
        assert!(message.contains("manifests/a/Acme/tool/1.2.3"), "{message}");
        assert!(message.contains("microsoft/winget-pkgs"), "{message}");
    }
}
