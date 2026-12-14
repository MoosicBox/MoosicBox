//! Publishing a packaged release. Every publisher checks what already
//! exists and skips it: a published version is never replaced.

pub mod git;
pub mod github;
pub mod npm;
pub mod repo;
pub mod winget;

/// Options shared by publishers.
#[derive(Debug, Clone, Copy, Default)]
pub struct PublishOptions {
    /// Print what would be published without publishing.
    pub dry_run: bool,
}
