//! Homebrew formulae.
//!
//! The formula installs the prebuilt executables from the release archives
//! of every macOS and Linux architecture that was built, and runs service
//! products through `brew services`.

use std::{fmt::Write as _, path::PathBuf};

use super::{ArchiveAsset, License, archive_asset, summary};
use crate::dist::{
    DistDir, DistError, ProductKind, Result,
    plan::Release,
    target::{Arch, Os, Target, linux_package_target},
    util::{quote, write_file},
};

/// The longest description `brew audit` accepts.
const MAX_DESC: usize = 80;

/// Writes `Formula/<id>.rb` under the homebrew manifests directory and
/// returns its path.
///
/// # Errors
///
/// * [`DistError::Payload`] if the release has no macOS or Linux targets
/// * [`DistError::Payload`] if one of their archives is missing
/// * [`DistError::Io`] if the formula cannot be written
pub fn render(release: &Release, dist: &DistDir) -> Result<Vec<PathBuf>> {
    let path = dist
        .manifests("homebrew")
        .join("Formula")
        .join(format!("{}.rb", release.plan.product));
    write_file(&path, formula(release, dist)?)?;
    Ok(vec![path])
}

/// The archives of one operating system, by architecture.
struct Platform {
    block: &'static str,
    arm: Option<ArchiveAsset>,
    intel: Option<ArchiveAsset>,
}

fn platforms(release: &Release, dist: &DistDir) -> Result<Vec<Platform>> {
    let targets = release.targets();
    let macos = |arch: Arch| {
        targets
            .iter()
            .copied()
            .find(|target| target.os() == Os::Macos && target.arch() == arch)
    };
    let linux = |arch: Arch| linux_package_target(&targets, arch);
    let asset = |target: Option<Target>| {
        target
            .map(|target| archive_asset(release, dist, target))
            .transpose()
    };
    let platforms: Vec<Platform> = [
        Platform {
            block: "on_macos",
            arm: asset(macos(Arch::Aarch64))?,
            intel: asset(macos(Arch::X86_64))?,
        },
        Platform {
            block: "on_linux",
            arm: asset(linux(Arch::Aarch64))?,
            intel: asset(linux(Arch::X86_64))?,
        },
    ]
    .into_iter()
    .filter(|platform| platform.arm.is_some() || platform.intel.is_some())
    .collect();
    if platforms.is_empty() {
        return Err(DistError::Payload(format!(
            "Homebrew needs a macOS or Linux target, but `{}` builds none",
            release.plan.product
        )));
    }
    Ok(platforms)
}

/// The text of the formula.
fn formula(release: &Release, dist: &DistDir) -> Result<String> {
    let product = release.product();
    let id = &product.id;
    let mut rb = String::new();
    let mut line = |indent: usize, text: &str| {
        let _ = writeln!(rb, "{:indent$}{text}", "");
    };

    line(0, &format!("class {} < Formula", class_name(id)));
    line(
        2,
        &format!(
            "desc {}",
            ruby_string(&summary(&release.plan.description, MAX_DESC))
        ),
    );
    line(
        2,
        &format!("homepage {}", ruby_string(&release.plan.homepage)),
    );
    line(
        2,
        &format!("version {}", ruby_string(&release.plan.version)),
    );
    if let Some(license) = license(&release.plan.license) {
        line(2, &format!("license {license}"));
    }
    for platform in platforms(release, dist)? {
        line(0, "");
        line(2, &format!("{} do", platform.block));
        for (block, asset) in [("on_arm", &platform.arm), ("on_intel", &platform.intel)] {
            if let Some(asset) = asset {
                line(4, &format!("{block} do"));
                line(6, &format!("url {}", ruby_string(&asset.url)));
                line(6, &format!("sha256 {}", ruby_string(&asset.sha256)));
                line(4, "end");
            }
        }
        line(2, "end");
    }

    let bins: Vec<String> = product.bins().map(ruby_string).collect();
    line(0, "");
    line(2, "def install");
    line(4, &format!("bin.install {}", bins.join(", ")));
    line(2, "end");

    if product.kind == ProductKind::Service {
        let service = product.service.clone().unwrap_or_default();
        let state_dir = format!("var/{}", ruby_string(id));
        let value = |text: &str| ruby_template(text, &state_dir);
        let program = format!("opt_bin/{}", ruby_string(product.service_bin()));
        let run = if service.args.is_empty() {
            program
        } else {
            let args: Vec<String> = service.args.iter().map(|arg| value(arg)).collect();
            format!("[{program}, {}]", args.join(", "))
        };
        let log = format!("var/{}", ruby_string(&format!("log/{id}.log")));

        line(0, "");
        line(2, "def post_install");
        line(4, &format!("({state_dir}).mkpath"));
        line(2, "end");
        line(0, "");
        line(2, "service do");
        line(4, &format!("run {run}"));
        line(4, "keep_alive true");
        line(4, &format!("working_dir {state_dir}"));
        line(4, &format!("log_path {log}"));
        line(4, &format!("error_log_path {log}"));
        if !service.environment.is_empty() {
            let variables: Vec<String> = service
                .environment
                .iter()
                .map(|(key, text)| format!("{}: {}", ruby_key(key), value(text)))
                .collect();
            line(
                4,
                &format!("environment_variables {}", variables.join(", ")),
            );
        }
        line(2, "end");
    }

    line(0, "");
    line(2, "test do");
    for bin in &bins {
        line(4, &format!("assert_predicate bin/{bin}, :executable?"));
    }
    line(2, "end");
    line(0, "end");
    Ok(rb)
}

/// The Ruby class name Homebrew derives from formula name `name`
/// (`Formulary.class_s`): `moosicbox-server` becomes `MoosicboxServer`,
/// `python@3.12` becomes `PythonAT312`.
#[must_use]
pub fn class_name(name: &str) -> String {
    let mut chars = name.chars();
    let mut capitalized: String = chars
        .next()
        .into_iter()
        .flat_map(char::to_uppercase)
        .collect();
    capitalized.extend(chars.flat_map(char::to_lowercase));

    let mut class = String::with_capacity(capitalized.len());
    let mut chars = capitalized.chars().peekable();
    while let Some(c) = chars.next() {
        match chars.peek() {
            Some(next) if "-_. ".contains(c) && next.is_ascii_alphanumeric() => {
                class.extend(next.to_uppercase());
                chars.next();
            }
            _ => class.push(if c == '+' { 'x' } else { c }),
        }
    }

    // `(.)@(\d)` becomes `\1AT\2`, once.
    if let Some(at) = class
        .char_indices()
        .skip(1)
        .find(|&(i, c)| c == '@' && class[i + 1..].starts_with(|d: char| d.is_ascii_digit()))
        .map(|(i, _)| i)
    {
        class.replace_range(at..=at, "AT");
    }
    class
}

/// The argument of the `license` stanza.
fn license(expression: &str) -> Option<String> {
    let list = |ids: &[String]| {
        ids.iter()
            .map(|id| ruby_string(id))
            .collect::<Vec<_>>()
            .join(", ")
    };
    match License::parse(expression) {
        License::None => None,
        License::Single(id) => Some(ruby_string(&id)),
        License::AnyOf(ids) => Some(format!("any_of: [{}]", list(&ids))),
        License::AllOf(ids) => Some(format!("all_of: [{}]", list(&ids))),
        License::Complex(_) => Some(":cannot_represent".to_string()),
    }
}

/// A double-quoted Ruby string literal of `text`.
fn ruby_string(text: &str) -> String {
    // `quote` never emits `#`; escaping it prevents `#{}` interpolation.
    quote(text).replace('#', "\\#")
}

/// A Ruby expression for a configured service value, with `{state_dir}`
/// replaced by the formula's state directory expression `state_dir`.
fn ruby_template(text: &str, state_dir: &str) -> String {
    const PLACEHOLDER: &str = "{state_dir}";
    if text == PLACEHOLDER {
        return state_dir.to_string();
    }
    if !text.contains(PLACEHOLDER) {
        return ruby_string(text);
    }
    let literal = |part: &str| {
        let quoted = ruby_string(part);
        quoted[1..quoted.len() - 1].to_string()
    };
    let parts: Vec<String> = text.split(PLACEHOLDER).map(literal).collect();
    format!("\"{}\"", parts.join(&format!("#{{{state_dir}}}")))
}

/// A Ruby hash key in symbol shorthand, quoted when it is not an identifier.
fn ruby_key(key: &str) -> String {
    let identifier = key.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_')
        && key.chars().all(|c| c.is_ascii_alphanumeric() || c == '_');
    if identifier {
        key.to_string()
    } else {
        ruby_string(key)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dist::{archive::asset_sha256, fixtures::archived};

    #[test]
    fn class_names_follow_homebrew() {
        assert_eq!(class_name("moosicbox-server"), "MoosicboxServer");
        assert_eq!(class_name("openport"), "Openport");
        assert_eq!(class_name("python@3.12"), "PythonAT312");
        assert_eq!(class_name("gtk+3"), "Gtkx3");
        assert_eq!(class_name("foo_bar.baz"), "FooBarBaz");
        assert_eq!(class_name("x264"), "X264");
        assert_eq!(class_name("a-1"), "A1");
    }

    #[test]
    fn values_are_ruby_literals() {
        assert_eq!(ruby_string("#{system}"), r#""\#{system}""#);
        assert_eq!(ruby_template("{state_dir}", "var/\"t\""), "var/\"t\"");
        assert_eq!(
            ruby_template("--data={state_dir}/db", "var/\"t\""),
            r#""--data=#{var/"t"}/db""#
        );
        assert_eq!(ruby_key("TOOL_DATA"), "TOOL_DATA");
        assert_eq!(ruby_key("1X"), "\"1X\"");
        assert_eq!(
            license("MIT OR Apache-2.0").unwrap(),
            r#"any_of: ["MIT", "Apache-2.0"]"#
        );
        assert!(license("").is_none());
    }

    #[test]
    fn formula_of_a_service() {
        let root = tempfile::tempdir().unwrap();
        let (release, dist) = archived(root.path());
        let paths = render(&release, &dist).unwrap();
        assert_eq!(
            paths,
            [dist.manifests("homebrew").join("Formula").join("tool.rb")]
        );
        let sha = |triple: &str| {
            asset_sha256(&dist.artifacts(), &format!("tool-1.2.3-{triple}.tar.gz")).unwrap()
        };
        let url = "https://github.com/acme/tool/releases/download/tool-v1.2.3";
        let expected = format!(
            r#"class Tool < Formula
  desc "Tool for tests"
  homepage "https://github.com/acme/tool"
  version "1.2.3"
  license "MPL-2.0"

  on_macos do
    on_arm do
      url "{url}/tool-1.2.3-aarch64-apple-darwin.tar.gz"
      sha256 "{}"
    end
    on_intel do
      url "{url}/tool-1.2.3-x86_64-apple-darwin.tar.gz"
      sha256 "{}"
    end
  end

  on_linux do
    on_arm do
      url "{url}/tool-1.2.3-aarch64-unknown-linux-gnu.tar.gz"
      sha256 "{}"
    end
    on_intel do
      url "{url}/tool-1.2.3-x86_64-unknown-linux-gnu.tar.gz"
      sha256 "{}"
    end
  end

  def install
    bin.install "tool", "tool-helper"
  end

  def post_install
    (var/"tool").mkpath
  end

  service do
    run [opt_bin/"tool", "--port", "8001"]
    keep_alive true
    working_dir var/"tool"
    log_path var/"log/tool.log"
    error_log_path var/"log/tool.log"
    environment_variables TOOL_DATA: var/"tool"
  end

  test do
    assert_predicate bin/"tool", :executable?
    assert_predicate bin/"tool-helper", :executable?
  end
end
"#,
            sha("aarch64-apple-darwin"),
            sha("x86_64-apple-darwin"),
            sha("aarch64-unknown-linux-gnu"),
            sha("x86_64-unknown-linux-gnu"),
        );
        assert_eq!(std::fs::read_to_string(&paths[0]).unwrap(), expected);
    }

    #[test]
    fn missing_archives_are_reported() {
        let root = tempfile::tempdir().unwrap();
        let (release, dist) = archived(root.path());
        std::fs::remove_file(dist.artifacts().join(crate::dist::CHECKSUMS_FILE)).unwrap();
        std::fs::remove_file(
            dist.artifacts()
                .join("tool-1.2.3-x86_64-apple-darwin.tar.gz"),
        )
        .unwrap();
        let error = render(&release, &dist).unwrap_err();
        assert!(matches!(error, DistError::Payload(_)), "{error}");
        assert!(error.to_string().contains("x86_64-apple-darwin"), "{error}");
    }
}
