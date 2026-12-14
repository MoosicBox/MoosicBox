//! Channel manifests generated from the release archives and their digests.

pub mod aur;
pub mod binstall;
pub mod homebrew;
pub mod installer;
pub mod latest;
pub mod nix;
pub mod scoop;
pub mod winget;

use crate::dist::{DistDir, Result, archive::asset_sha256, plan::Release, target::Target};

/// A release archive a manifest points at.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArchiveAsset {
    /// The target the archive was built for.
    pub target: Target,
    /// The archive file name.
    pub name: String,
    /// Its download URL.
    pub url: String,
    /// Its lowercase hex SHA-256 digest.
    pub sha256: String,
}

/// The release archive of `target`, with its URL and digest.
///
/// # Errors
///
/// * [`crate::dist::DistError::Payload`] if the archive is neither listed in
///   `SHA256SUMS` nor present in the artifacts directory
pub fn archive_asset(release: &Release, dist: &DistDir, target: Target) -> Result<ArchiveAsset> {
    let name = release.archive_name(&target);
    Ok(ArchiveAsset {
        target,
        sha256: asset_sha256(&dist.artifacts(), &name)?,
        url: release.asset_url(&name),
        name,
    })
}

/// The download URL of the archive of `target` with the version replaced by
/// `placeholder`, for channels that update themselves to new versions.
#[must_use]
pub fn archive_url_template(release: &Release, target: &Target, placeholder: &str) -> String {
    format!(
        "{}/releases/download/{}/{}",
        release.config.repository_url(),
        tag_template(release, placeholder),
        crate::dist::plan::archive_name(&release.plan.product, placeholder, target)
    )
}

/// The release tag template with the version replaced by `placeholder`.
#[must_use]
pub fn tag_template(release: &Release, placeholder: &str) -> String {
    release.product().tag(placeholder)
}

/// A package-manager style summary of `description`.
///
/// The summary is one line of at most `max` characters, starts with a
/// capital letter instead of an article and has no trailing period (the
/// Homebrew and Nixpkgs conventions).
#[must_use]
pub fn summary(description: &str, max: usize) -> String {
    let line = description.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut text = line.as_str();
    for article in ["A ", "An ", "The "] {
        if text.len() > article.len()
            && text
                .get(..article.len())
                .is_some_and(|start| start.eq_ignore_ascii_case(article))
        {
            text = &text[article.len()..];
            break;
        }
    }
    let mut text = text.to_string();
    if text.chars().count() > max {
        let cut: String = text.chars().take(max.saturating_add(1)).collect();
        text = cut.rsplit_once(' ').map_or_else(
            || cut.chars().take(max).collect(),
            |(head, _)| head.to_string(),
        );
    }
    let mut text = text
        .trim_end_matches(|c: char| {
            c == '.' || c == ',' || c == ';' || c == ':' || c.is_whitespace()
        })
        .to_string();
    if let Some(first) = text.chars().next()
        && first.is_lowercase()
    {
        text.replace_range(..first.len_utf8(), &first.to_uppercase().to_string());
    }
    text
}

/// An SPDX license expression as package managers that understand
/// alternatives and conjunctions of plain identifiers model it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum License {
    /// No license is declared.
    None,
    /// One license identifier.
    Single(String),
    /// Any one of these licenses applies (`A OR B`, or Cargo's legacy `A/B`).
    AnyOf(Vec<String>),
    /// All of these licenses apply (`A AND B`).
    AllOf(Vec<String>),
    /// An expression with parentheses, mixed operators or `WITH`.
    Complex(String),
}

impl License {
    /// Parses a Cargo `license` field.
    #[must_use]
    pub fn parse(expression: &str) -> Self {
        let expression = expression.trim();
        if expression.is_empty() {
            return Self::None;
        }
        let words: Vec<&str> = expression.split_whitespace().collect();
        let complex = words
            .iter()
            .any(|word| word.contains(['(', ')']) || word.eq_ignore_ascii_case("WITH"));
        let has = |op: &str| words.iter().any(|word| word.eq_ignore_ascii_case(op));
        let terms = |op: &str| -> Vec<String> {
            words
                .iter()
                .filter(|word| !word.eq_ignore_ascii_case(op))
                .map(|word| (*word).to_string())
                .collect()
        };
        match (complex, has("OR"), has("AND")) {
            (false, false, false) if words.len() == 1 && expression.contains('/') => {
                Self::AnyOf(expression.split('/').map(str::to_string).collect())
            }
            (false, false, false) if words.len() == 1 => Self::Single(expression.to_string()),
            (false, true, false) => Self::AnyOf(terms("OR")),
            (false, false, true) => Self::AllOf(terms("AND")),
            _ => Self::Complex(expression.to_string()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn summaries_follow_package_manager_conventions() {
        assert_eq!(summary("A tool for tests.", 80), "Tool for tests");
        assert_eq!(summary("an  open\nport", 80), "Open port");
        assert_eq!(summary("The", 80), "The");
        assert_eq!(summary("Apex tool", 80), "Apex tool");
        assert_eq!(
            summary(
                "Fast music server for all of your local and remote libraries",
                30
            ),
            "Fast music server for all of"
        );
        assert_eq!(summary("abcdefghij", 5), "Abcde");
    }

    #[test]
    fn licenses_parse_into_simple_forms() {
        assert_eq!(License::parse(""), License::None);
        assert_eq!(License::parse("MPL-2.0"), License::Single("MPL-2.0".into()));
        assert_eq!(
            License::parse("MIT OR Apache-2.0"),
            License::AnyOf(vec!["MIT".into(), "Apache-2.0".into()])
        );
        assert_eq!(
            License::parse("MIT/Apache-2.0"),
            License::AnyOf(vec!["MIT".into(), "Apache-2.0".into()])
        );
        assert_eq!(
            License::parse("MIT AND Zlib"),
            License::AllOf(vec!["MIT".into(), "Zlib".into()])
        );
        assert!(matches!(
            License::parse("(MIT OR Apache-2.0) AND Zlib"),
            License::Complex(_)
        ));
        assert!(matches!(
            License::parse("GPL-2.0 WITH Classpath-exception-2.0"),
            License::Complex(_)
        ));
    }
}
