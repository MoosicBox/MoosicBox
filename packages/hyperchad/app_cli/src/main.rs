//! `hyperchad-app`: builds a `HyperChad` app for Android or iOS with any of
//! `HyperChad`'s toolkits, from its Rust crate and config alone.
//!
//! The app's crate declares the app in `[package.metadata.hyperchad.app]`
//! (see [`config::AppConfig`]); its dependencies bring platform plugins (see
//! [`config::PluginConfig`]). The platform project (Gradle, an iOS app
//! folder, Flutter) is generated into the target directory for each build and
//! never committed: it comes from templates in this crate and the toolkits in
//! the `HyperChad` checkout the app's lock file pins.
//!
//! ```sh
//! hyperchad-app build --toolkit android-views --release
//! hyperchad-app run --toolkit ios-swiftui
//! ```

#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
#![warn(clippy::all, clippy::pedantic, clippy::nursery, clippy::cargo)]
#![allow(clippy::multiple_crate_versions)]

mod android;
mod config;
mod files;
mod flutter;
mod icons;
mod ios;
mod project;
mod rust;

use std::process::Command;

use anyhow::Result;
use clap::{Parser, Subcommand, ValueEnum};

use crate::project::Project;

/// A platform and the toolkit that shows the app on it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub enum Toolkit {
    AndroidViews,
    AndroidCompose,
    AndroidEgui,
    AndroidFlutter,
    IosUikit,
    IosSwiftui,
    IosFlutter,
}

impl Toolkit {
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::AndroidViews => "android-views",
            Self::AndroidCompose => "android-compose",
            Self::AndroidEgui => "android-egui",
            Self::AndroidFlutter => "android-flutter",
            Self::IosUikit => "ios-uikit",
            Self::IosSwiftui => "ios-swiftui",
            Self::IosFlutter => "ios-flutter",
        }
    }

    const fn android(self) -> bool {
        matches!(
            self,
            Self::AndroidViews | Self::AndroidCompose | Self::AndroidEgui | Self::AndroidFlutter
        )
    }
}

/// How to build.
#[derive(Debug)]
pub struct BuildOptions {
    pub release: bool,
    /// Android ABIs.
    pub abis: Vec<String>,
    pub version_code: u32,
    /// Default: the crate's version.
    pub version_name: Option<String>,
}

#[derive(Parser)]
#[command(
    name = "hyperchad-app",
    about = "Builds HyperChad apps for Android and iOS"
)]
struct Cli {
    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand)]
enum Commands {
    /// Builds the app: an APK, or an iOS simulator app.
    Build(Args),
    /// Builds the app and runs it on the connected device or emulator, or the
    /// booted simulator.
    Run(Args),
    /// Writes the platform project only, to open in Android Studio or Xcode.
    Generate(Args),
}

#[derive(clap::Args)]
struct Args {
    #[arg(long, value_enum)]
    toolkit: Toolkit,
    /// The app's crate; default: the one in the current directory.
    #[arg(long, short)]
    package: Option<String>,
    #[arg(long)]
    release: bool,
    /// Android ABIs to build for.
    #[arg(long, value_delimiter = ',', default_value = "arm64-v8a")]
    abis: Vec<String>,
    /// Android's version code and iOS's build number: later builds need
    /// higher ones to update earlier ones.
    #[arg(long, env = "HYPERCHAD_APP_VERSION_CODE", default_value_t = 1)]
    version_code: u32,
    #[arg(long, env = "HYPERCHAD_APP_VERSION_NAME")]
    version_name: Option<String>,
}

impl Args {
    fn options(&self) -> BuildOptions {
        BuildOptions {
            release: self.release,
            abis: self.abis.clone(),
            version_code: self.version_code,
            version_name: self.version_name.clone(),
        }
    }
}

fn build(project: &Project, args: &Args) -> Result<std::path::PathBuf> {
    let options = args.options();
    match args.toolkit {
        Toolkit::AndroidViews | Toolkit::AndroidCompose | Toolkit::AndroidEgui => {
            android::build(project, args.toolkit, &options)
        }
        Toolkit::IosUikit | Toolkit::IosSwiftui => ios::build(project, args.toolkit, &options),
        Toolkit::AndroidFlutter | Toolkit::IosFlutter => {
            flutter::build(project, args.toolkit, &options)
        }
    }
}

fn main() -> Result<()> {
    let cli = Cli::parse();
    match cli.command {
        Commands::Build(args) => {
            let project = Project::load(args.package.as_deref())?;
            println!("{}", build(&project, &args)?.display());
        }
        Commands::Generate(args) => {
            let project = Project::load(args.package.as_deref())?;
            let options = args.options();
            let dir = match args.toolkit {
                Toolkit::AndroidViews | Toolkit::AndroidCompose | Toolkit::AndroidEgui => {
                    android::generate(&project, args.toolkit, &options)?
                }
                Toolkit::IosUikit | Toolkit::IosSwiftui => {
                    ios::generate(&project, args.toolkit, &options)?
                }
                Toolkit::AndroidFlutter | Toolkit::IosFlutter => {
                    flutter::generate(&project, args.toolkit, &options)?
                }
            };
            println!("{}", dir.display());
        }
        Commands::Run(args) => {
            let project = Project::load(args.package.as_deref())?;
            let built = build(&project, &args)?;
            if args.toolkit.android() {
                let id = project.android_id();
                files::run(Command::new("adb").args(["install", "-r"]).arg(&built))?;
                files::run(Command::new("adb").args([
                    "shell",
                    "monkey",
                    "-p",
                    &id,
                    "-c",
                    "android.intent.category.LAUNCHER",
                    "1",
                ]))?;
            } else {
                let id = project.ios_id();
                files::run(
                    Command::new("xcrun")
                        .args(["simctl", "install", "booted"])
                        .arg(&built),
                )?;
                files::run(Command::new("xcrun").args(["simctl", "launch", "booted", &id]))?;
            }
        }
    }
    Ok(())
}
