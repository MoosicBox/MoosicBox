//! Turning staged payloads into packages: deb/rpm/apk (through nFPM), npm
//! packages and OCI image build contexts. Archives live in
//! [`super::archive`].

pub mod nfpm;
pub mod npm;
pub mod oci;
pub mod service;

/// A Linux package format built by nFPM.
#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
pub enum LinuxPackager {
    /// A Debian package.
    Deb,
    /// An RPM package.
    Rpm,
    /// An Alpine package.
    Apk,
}

impl LinuxPackager {
    /// nFPM's name for the packager.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Deb => "deb",
            Self::Rpm => "rpm",
            Self::Apk => "apk",
        }
    }
}
