//! Publishing generated manifests by committing them to a Git repository:
//! a Homebrew tap, a Scoop bucket or an AUR package.
//!
//! The repository is shallow-cloned into a temporary directory, the
//! rendered files are copied in and committed as `<id> <version>`, and the
//! commit is pushed. Nothing is committed when the files are already
//! current. GitHub repositories authenticate with `GH_TOKEN` or
//! `GITHUB_TOKEN`, passed to Git through its environment so the token is
//! never written to disk, a URL or a command line; the AUR uses the SSH
//! key of the environment.

use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
};

use super::PublishOptions;
use crate::dist::{
    DistDir, DistError, Result,
    error::IoContext as _,
    plan::Release,
    render::aur::package_name,
    util::{base64, output, run},
};

/// The commit author used when `GIT_AUTHOR_NAME` is not set.
const DEFAULT_AUTHOR_NAME: &str = "github-actions[bot]";
/// The commit author email used when `GIT_AUTHOR_EMAIL` is not set.
const DEFAULT_AUTHOR_EMAIL: &str = "41898282+github-actions[bot]@users.noreply.github.com";

/// A Git-hosted channel.
#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
pub enum GitChannel {
    /// The Homebrew tap of `[dist.homebrew]`.
    Homebrew,
    /// The Scoop bucket of `[dist.scoop]`.
    Scoop,
    /// The AUR `-bin` package.
    Aur,
}

/// Set to `ssh` to reach GitHub repositories over SSH (with the key in
/// `GIT_SSH_COMMAND`, such as a repository deploy key) instead of HTTPS
/// with `GH_TOKEN`/`GITHUB_TOKEN`.
pub const GITHUB_PROTOCOL_ENV: &str = "CLIPPIER_DIST_GITHUB_PROTOCOL";

/// The clone URL of GitHub `repository` over SSH or HTTPS.
fn github_remote(repository: &str, ssh: bool) -> String {
    if ssh {
        format!("git@github.com:{repository}.git")
    } else {
        format!("https://github.com/{repository}.git")
    }
}

/// Files to commit to a repository.
#[derive(Debug, Clone)]
pub struct Publication {
    /// The repository to clone and push to.
    pub remote: String,
    /// The branch to create when the repository is empty.
    pub initial_branch: String,
    /// `(source file, path in the repository)` pairs.
    pub files: Vec<(PathBuf, String)>,
    /// The commit message.
    pub message: String,
}

impl Publication {
    /// What publishing the rendered manifests of `channel` commits, and
    /// where.
    ///
    /// # Errors
    ///
    /// * [`DistError::Config`] if the channel's repository is not configured
    /// * [`DistError::Payload`] if the manifests have not been rendered
    pub fn of(release: &Release, dist: &DistDir, channel: GitChannel) -> Result<Self> {
        let id = &release.plan.product;
        let github = |repository: &str| {
            github_remote(
                repository,
                std::env::var(GITHUB_PROTOCOL_ENV).is_ok_and(|protocol| protocol == "ssh"),
            )
        };
        let rendered = |path: PathBuf, channel: &str| {
            if path.exists() {
                Ok(path)
            } else {
                Err(DistError::Payload(format!(
                    "{} is missing; run `clippier dist render {channel}` first",
                    path.display()
                )))
            }
        };
        let (remote, initial_branch, files) = match channel {
            GitChannel::Homebrew => {
                let tap = &release
                    .config
                    .homebrew
                    .as_ref()
                    .ok_or_else(|| DistError::Config("[dist.homebrew] is not configured".into()))?
                    .tap;
                let formula = format!("Formula/{id}.rb");
                let source = rendered(dist.manifests("homebrew").join(&formula), "homebrew")?;
                (github(tap), "main", vec![(source, formula)])
            }
            GitChannel::Scoop => {
                let bucket = &release
                    .config
                    .scoop
                    .as_ref()
                    .ok_or_else(|| DistError::Config("[dist.scoop] is not configured".into()))?
                    .bucket;
                let source = rendered(dist.manifests("scoop").join(format!("{id}.json")), "scoop")?;
                (
                    github(bucket),
                    "main",
                    vec![(source, format!("bucket/{id}.json"))],
                )
            }
            GitChannel::Aur => {
                let package = package_name(release);
                let dir = rendered(dist.manifests("aur").join(&package), "aur")?;
                let mut files = Vec::new();
                for entry in fs::read_dir(&dir).context(|| format!("reading {}", dir.display()))? {
                    let entry = entry.context(|| format!("reading {}", dir.display()))?;
                    if let Some(name) = entry.file_name().to_str() {
                        files.push((entry.path(), name.to_string()));
                    }
                }
                files.sort();
                (
                    format!("ssh://aur@aur.archlinux.org/{package}.git"),
                    "master",
                    files,
                )
            }
        };
        Ok(Self {
            remote,
            initial_branch: initial_branch.to_string(),
            files,
            message: format!("{id} {}", release.plan.version),
        })
    }
}

/// Commits the rendered manifests of `channel` to its repository and
/// pushes them.
///
/// # Errors
///
/// * Any error of [`Publication::of`] or [`commit_and_push`]
pub fn publish(
    release: &Release,
    dist: &DistDir,
    channel: GitChannel,
    options: PublishOptions,
) -> Result<()> {
    commit_and_push(&Publication::of(release, dist, channel)?, options).map(|_| ())
}

/// Clones the repository of `publication`, commits its files and pushes
/// the commit (or, in a dry run, shows it). Returns whether anything
/// changed.
///
/// # Errors
///
/// * [`DistError::Io`] if the temporary clone cannot be made or written
/// * [`DistError::Spawn`] or [`DistError::Command`] if a Git command fails
pub fn commit_and_push(publication: &Publication, options: PublishOptions) -> Result<bool> {
    let temp = tempfile::tempdir().context(|| "creating a temporary directory".to_string())?;
    let repo = temp.path().join("repo");
    let git = |args: &[&str]| {
        let mut command = git_command();
        command.arg("-C").arg(&repo).args(args);
        command
    };

    let mut clone = git_command();
    clone
        .args([
            "clone",
            "--quiet",
            "--depth",
            "1",
            "--",
            &publication.remote,
        ])
        .arg(&repo);
    run(&mut clone)?;
    if output(&mut git(&["rev-parse", "--verify", "--quiet", "HEAD"])).is_err() {
        let branch = format!("refs/heads/{}", publication.initial_branch);
        output(&mut git(&["symbolic-ref", "HEAD", &branch]))?;
    }

    for (source, destination) in &publication.files {
        copy(source, &repo.join(destination))?;
    }
    let paths: Vec<&str> = publication
        .files
        .iter()
        .map(|(_, path)| path.as_str())
        .collect();
    output(git(&["add", "--"]).args(&paths))?;
    let status = output(git(&["status", "--porcelain", "--"]).args(&paths))?;
    if status.trim().is_empty() {
        println!("{} is already up to date", publication.remote);
        return Ok(false);
    }

    let name = std::env::var("GIT_AUTHOR_NAME").unwrap_or_else(|_| DEFAULT_AUTHOR_NAME.into());
    let email = std::env::var("GIT_AUTHOR_EMAIL").unwrap_or_else(|_| DEFAULT_AUTHOR_EMAIL.into());
    run(&mut git(&[
        "-c",
        &format!("user.name={name}"),
        "-c",
        &format!("user.email={email}"),
        "-c",
        "commit.gpgsign=false",
        "commit",
        "--quiet",
        "--no-verify",
        "-m",
        &publication.message,
    ]))?;

    if options.dry_run {
        println!("dry run: not pushing to {}", publication.remote);
        run(&mut git(&["--no-pager", "show", "--stat", "HEAD"]))?;
    } else {
        run(&mut git(&["push", "--quiet", "origin", "HEAD"]))?;
        println!("pushed `{}` to {}", publication.message, publication.remote);
    }
    Ok(true)
}

fn copy(source: &Path, destination: &Path) -> Result<()> {
    if let Some(parent) = destination.parent() {
        crate::dist::util::create_dir_all(parent)?;
    }
    fs::copy(source, destination)
        .context(|| format!("copying {} to {}", source.display(), destination.display()))?;
    Ok(())
}

/// A `git` command that never prompts and, when `GH_TOKEN` or
/// `GITHUB_TOKEN` is set, authenticates to GitHub through configuration
/// passed in its environment.
fn git_command() -> Command {
    let token = ["GH_TOKEN", "GITHUB_TOKEN"]
        .into_iter()
        .find_map(|name| std::env::var(name).ok().filter(|token| !token.is_empty()));
    let config_count = std::env::var("GIT_CONFIG_COUNT").ok();
    authenticated_git(token.as_deref(), config_count.as_deref())
}

/// A `git` command that never prompts and sends `token`, if any, to GitHub,
/// adding to the `GIT_CONFIG_COUNT` configuration entries already in the
/// environment.
fn authenticated_git(token: Option<&str>, config_count: Option<&str>) -> Command {
    let mut command = Command::new("git");
    command.env("GIT_TERMINAL_PROMPT", "0");
    if let Some(token) = token {
        let index = config_count
            .and_then(|count| count.parse::<usize>().ok())
            .unwrap_or(0);
        let (key, value) = github_auth_config(token);
        command
            .env("GIT_CONFIG_COUNT", (index + 1).to_string())
            .env(format!("GIT_CONFIG_KEY_{index}"), key)
            .env(format!("GIT_CONFIG_VALUE_{index}"), value);
    }
    command
}

/// The Git configuration entry that sends `token` to GitHub over HTTPS,
/// as `actions/checkout` does.
fn github_auth_config(token: &str) -> (&'static str, String) {
    (
        "http.https://github.com/.extraheader",
        format!(
            "AUTHORIZATION: basic {}",
            base64(format!("x-access-token:{token}").as_bytes())
        ),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dist::{fixtures::archived, render, util::display_command};
    use std::ffi::OsStr;

    fn git(dir: &Path, args: &[&str]) -> String {
        output(
            Command::new("git")
                .arg("-C")
                .arg(dir)
                .args(["-c", "user.name=t", "-c", "user.email=t@t.test"])
                .args([
                    "-c",
                    "commit.gpgsign=false",
                    "-c",
                    "init.defaultBranch=main",
                ])
                .args(args),
        )
        .unwrap()
    }

    /// A bare repository with one commit on `main`, as a `file://` URL.
    fn seeded_remote(root: &Path) -> (PathBuf, String) {
        let seed = root.join("seed");
        fs::create_dir_all(&seed).unwrap();
        git(&seed, &["init", "--quiet"]);
        fs::write(seed.join("README.md"), "tap\n").unwrap();
        git(&seed, &["add", "README.md"]);
        git(&seed, &["commit", "--quiet", "-m", "init"]);
        let bare = root.join("remote.git");
        git(root, &["clone", "--quiet", "--bare", "seed", "remote.git"]);
        let url = format!("file://{}", bare.display());
        (bare, url)
    }

    #[test]
    fn publications_name_the_channel_repositories() {
        let root = tempfile::tempdir().unwrap();
        let (release, dist) = archived(root.path());
        assert!(matches!(
            Publication::of(&release, &dist, GitChannel::Homebrew),
            Err(DistError::Payload(_))
        ));
        render::homebrew::render(&release, &dist).unwrap();
        render::scoop::render(&release, &dist).unwrap();
        render::aur::render(&release, &dist).unwrap();

        let homebrew = Publication::of(&release, &dist, GitChannel::Homebrew).unwrap();
        assert_eq!(homebrew.remote, "https://github.com/acme/homebrew-tap.git");
        assert_eq!(homebrew.files[0].1, "Formula/tool.rb");
        assert_eq!(homebrew.message, "tool 1.2.3");

        let scoop = Publication::of(&release, &dist, GitChannel::Scoop).unwrap();
        assert_eq!(scoop.remote, "https://github.com/acme/scoop-bucket.git");
        assert_eq!(scoop.files[0].1, "bucket/tool.json");

        assert_eq!(
            github_remote("acme/homebrew-tap", true),
            "git@github.com:acme/homebrew-tap.git"
        );

        let aur = Publication::of(&release, &dist, GitChannel::Aur).unwrap();
        assert_eq!(aur.remote, "ssh://aur@aur.archlinux.org/tool-bin.git");
        assert_eq!(aur.initial_branch, "master");
        let names: Vec<&str> = aur.files.iter().map(|(_, name)| name.as_str()).collect();
        assert_eq!(
            names,
            [
                ".SRCINFO",
                "PKGBUILD",
                "tool.service",
                "tool.sysusers",
                "tool.tmpfiles"
            ]
        );
    }

    #[test]
    fn commits_and_pushes_only_changes() {
        let root = tempfile::tempdir().unwrap();
        let (release, dist) = archived(root.path());
        render::homebrew::render(&release, &dist).unwrap();
        let (bare, url) = seeded_remote(root.path());
        let publication = Publication {
            remote: url,
            ..Publication::of(&release, &dist, GitChannel::Homebrew).unwrap()
        };

        let dry_run = PublishOptions { dry_run: true };
        assert!(commit_and_push(&publication, dry_run).unwrap());
        assert_eq!(
            git(&bare, &["log", "--format=%s"]),
            "init\n",
            "dry runs never push"
        );

        assert!(commit_and_push(&publication, PublishOptions::default()).unwrap());
        assert_eq!(git(&bare, &["log", "--format=%s"]), "tool 1.2.3\ninit\n");
        assert_eq!(
            git(&bare, &["show", "main:Formula/tool.rb"]),
            fs::read_to_string(&publication.files[0].0).unwrap()
        );
        assert_eq!(
            git(&bare, &["show", "main:README.md"]),
            "tap\n",
            "other files are kept"
        );

        assert!(!commit_and_push(&publication, PublishOptions::default()).unwrap());
        assert_eq!(git(&bare, &["rev-list", "--count", "main"]), "2\n");
    }

    #[test]
    fn pushes_the_first_commit_of_an_empty_repository() {
        let root = tempfile::tempdir().unwrap();
        let (release, dist) = archived(root.path());
        render::aur::render(&release, &dist).unwrap();
        let bare = root.path().join("tool-bin.git");
        git(root.path(), &["init", "--quiet", "--bare", "tool-bin.git"]);
        let publication = Publication {
            remote: format!("file://{}", bare.display()),
            ..Publication::of(&release, &dist, GitChannel::Aur).unwrap()
        };
        assert!(commit_and_push(&publication, PublishOptions::default()).unwrap());
        assert_eq!(
            git(&bare, &["log", "--format=%s", "master"]),
            "tool 1.2.3\n"
        );
        let files = git(&bare, &["ls-tree", "--name-only", "master"]);
        assert_eq!(
            files,
            ".SRCINFO\nPKGBUILD\ntool.service\ntool.sysusers\ntool.tmpfiles\n"
        );
    }

    #[test]
    fn github_tokens_reach_git_through_its_environment() {
        let header = format!("AUTHORIZATION: basic {}", base64(b"x-access-token:abc"));
        assert_eq!(
            github_auth_config("abc"),
            ("http.https://github.com/.extraheader", header.clone())
        );
        let mut command = authenticated_git(Some("abc"), None);
        command.args([
            "config",
            "--get-urlmatch",
            "http.extraheader",
            "https://github.com/acme/homebrew-tap.git",
        ]);
        assert_eq!(output(&mut command).unwrap().trim(), header);
        assert!(
            !display_command(&command).contains(&header),
            "the token is not on the command line"
        );

        let command = authenticated_git(Some("abc"), Some("2"));
        let envs: Vec<_> = command.get_envs().collect();
        assert!(envs.contains(&(OsStr::new("GIT_CONFIG_COUNT"), Some(OsStr::new("3")))));
        assert!(envs.contains(&(
            OsStr::new("GIT_CONFIG_KEY_2"),
            Some(OsStr::new("http.https://github.com/.extraheader"))
        )));
        assert!(
            authenticated_git(None, None)
                .get_envs()
                .all(|(key, _)| key != "GIT_CONFIG_COUNT")
        );
    }
}
