//! `curl | sh` and PowerShell install scripts.
//!
//! `<dist>/manifests/installer/install.sh` installs a product's Unix
//! release archives and `install.ps1` its Windows ones. Neither embeds a
//! version: both resolve the newest release of the channel when run (from
//! the package host's `latest.json` when `[dist] packages-url` is set,
//! otherwise from the GitHub releases API), so the same script can be
//! served for every release.
//!
//! Both scripts check the archive against the release's `SHA256SUMS` before
//! opening it, accept only flat archives of regular files, and install each
//! version into its own directory, never modifying an installed version:
//!
//! * `install.sh`: `<prefix>/lib/<id>/versions/<version>-<target>`, with
//!   `<prefix>/bin/<bin>` atomically re-pointed at it.
//! * `install.ps1`: `<prefix>\versions\<version>-<target>`, with the
//!   executables copied into `<prefix>\bin` (renaming running ones aside)
//!   and `<prefix>\bin` added to the user `PATH`.
//!
//! `<ID>_DOWNLOAD_URL` replaces the GitHub release download URL, for
//! mirrors and tests (`file://` works with curl), and
//! `<ID>_INSTALL_PREFIX` the default prefix, where `<ID>` is the product
//! id in upper case with `_` for `-`.

use std::path::PathBuf;

use crate::dist::{
    DistDir, DistError, Result,
    config::{DEFAULT_TAG, VERSION_PLACEHOLDER},
    plan::Release,
    util::{set_mode, shell_quote, write_file},
};

/// The manifests channel the scripts are written to.
pub const CHANNEL: &str = "installer";

/// The prefix of the environment variables the scripts read, such as
/// `MOOSICBOX_SERVER` for `moosicbox-server`.
#[must_use]
pub fn env_prefix(product: &str) -> String {
    let name: String = product
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() {
                c.to_ascii_uppercase()
            } else {
                '_'
            }
        })
        .collect();
    // Shell variable names cannot start with a digit.
    if name.starts_with(|c: char| c.is_ascii_digit()) {
        format!("_{name}")
    } else {
        name
    }
}

/// The text before and after the version in the product's release tags.
fn tag_parts(release: &Release) -> Result<(String, String)> {
    let product = release.product();
    let template = product
        .tag
        .as_deref()
        .unwrap_or(DEFAULT_TAG)
        .replace("{id}", &product.id);
    template
        .split_once(VERSION_PLACEHOLDER)
        .map(|(prefix, suffix)| (prefix.to_string(), suffix.to_string()))
        .ok_or_else(|| {
            DistError::Config(format!(
                "product `{}` tag template `{template}` has no {VERSION_PLACEHOLDER}",
                product.id
            ))
        })
}

/// Values both scripts embed, unquoted.
struct ScriptValues {
    product: String,
    env: String,
    bins: Vec<String>,
    unix_targets: Vec<String>,
    windows_targets: Vec<String>,
    repository: String,
    tag_prefix: String,
    tag_suffix: String,
    packages_url: String,
    channel: String,
}

impl ScriptValues {
    fn new(release: &Release) -> Result<Self> {
        let (tag_prefix, tag_suffix) = tag_parts(release)?;
        let targets = release.targets();
        let triples = |unix: bool| {
            targets
                .iter()
                .filter(|target| target.is_unix() == unix)
                .map(|target| target.triple().to_string())
                .collect()
        };
        Ok(Self {
            product: release.plan.product.clone(),
            env: env_prefix(&release.plan.product),
            bins: release.plan.bins.clone(),
            unix_targets: triples(true),
            windows_targets: triples(false),
            repository: release.config.repository.clone(),
            tag_prefix,
            tag_suffix,
            packages_url: release
                .config
                .packages_url
                .clone()
                .unwrap_or_default()
                .trim_end_matches('/')
                .to_string(),
            channel: release.plan.channel.name().to_string(),
        })
    }
}

/// `install.sh` of `release`, or `None` without Unix targets.
///
/// # Errors
///
/// * [`DistError::Config`] if the product's tag template has no version
pub fn install_sh(release: &Release) -> Result<Option<String>> {
    let values = ScriptValues::new(release)?;
    if values.unix_targets.is_empty() {
        return Ok(None);
    }
    Ok(Some(
        INSTALL_SH
            .replace("@PRODUCT@", &shell_quote(&values.product))
            .replace("@BINS@", &shell_quote(&values.bins.join(" ")))
            .replace("@TARGETS@", &shell_quote(&values.unix_targets.join(" ")))
            .replace("@REPOSITORY@", &shell_quote(&values.repository))
            .replace("@TAG_PREFIX@", &shell_quote(&values.tag_prefix))
            .replace("@TAG_SUFFIX@", &shell_quote(&values.tag_suffix))
            .replace("@PACKAGES_URL@", &shell_quote(&values.packages_url))
            .replace("@CHANNEL@", &shell_quote(&values.channel))
            .replace("@NAME@", &values.product)
            .replace("@ENV@", &values.env),
    ))
}

/// A single-quoted PowerShell string of `text`.
fn ps_quote(text: &str) -> String {
    format!("'{}'", text.replace('\'', "''"))
}

/// `install.ps1` of `release`, or `None` without Windows targets.
///
/// # Errors
///
/// * [`DistError::Config`] if the product's tag template has no version
pub fn install_ps1(release: &Release) -> Result<Option<String>> {
    let values = ScriptValues::new(release)?;
    if values.windows_targets.is_empty() {
        return Ok(None);
    }
    let list = |items: &[String]| {
        items
            .iter()
            .map(|item| ps_quote(item))
            .collect::<Vec<_>>()
            .join(", ")
    };
    Ok(Some(
        INSTALL_PS1
            .replace("@PRODUCT@", &ps_quote(&values.product))
            .replace("@BINS@", &list(&values.bins))
            .replace("@TARGETS@", &list(&values.windows_targets))
            .replace("@REPOSITORY@", &ps_quote(&values.repository))
            .replace("@TAG_PREFIX@", &ps_quote(&values.tag_prefix))
            .replace("@TAG_SUFFIX@", &ps_quote(&values.tag_suffix))
            .replace("@PACKAGES_URL@", &ps_quote(&values.packages_url))
            .replace("@CHANNEL@", &ps_quote(&values.channel))
            .replace("@NAME@", &values.product)
            .replace("@ENV@", &values.env),
    ))
}

/// Writes `install.sh` (for Unix targets) and `install.ps1` (for Windows
/// targets) of `release` under `<dist>/manifests/installer` and returns
/// them.
///
/// # Errors
///
/// * [`DistError::Config`] if the product's tag template has no version
/// * [`DistError::Io`] if a script cannot be written
pub fn render(release: &Release, dist: &DistDir) -> Result<Vec<PathBuf>> {
    let dir = dist.manifests(CHANNEL);
    let mut written = Vec::new();
    if let Some(script) = install_sh(release)? {
        let path = dir.join("install.sh");
        write_file(&path, script)?;
        set_mode(&path, 0o755)?;
        written.push(path);
    }
    if let Some(script) = install_ps1(release)? {
        let path = dir.join("install.ps1");
        write_file(&path, script)?;
        written.push(path);
    }
    Ok(written)
}

/// `install.sh`. `@ENV@` and `@NAME@` are substituted raw, the other
/// placeholders as single-quoted shell words.
const INSTALL_SH: &str = r#"#!/bin/sh
# Installs @NAME@ from its GitHub releases.
# Generated by `clippier dist`; do not edit.
#
#   curl -fsSL <url>/install.sh | sh
#   curl -fsSL <url>/install.sh | sh -s -- --version 1.2.3 --prefix /usr/local
#
# The release archive is checked against the release's SHA256SUMS before it
# is opened. Each version is installed into its own directory,
# <prefix>/lib/@NAME@/versions/<version>-<target>, and activated by pointing
# the commands in <prefix>/bin at it; installed versions are never modified.
#
# Environment:
#   @ENV@_INSTALL_PREFIX  default for --prefix (otherwise $HOME/.local)
#   @ENV@_DOWNLOAD_URL    base URL of the release assets, replacing the
#                         GitHub release (for mirrors; file:// needs curl)

set -eu

PRODUCT=@PRODUCT@
BINS=@BINS@
TARGETS=@TARGETS@
REPOSITORY=@REPOSITORY@
TAG_PREFIX=@TAG_PREFIX@
TAG_SUFFIX=@TAG_SUFFIX@
PACKAGES_URL=@PACKAGES_URL@
CHANNEL=@CHANNEL@

usage() {
    cat <<EOF
Install $PRODUCT.

Usage: install.sh [--version VERSION] [--prefix DIR] [--target TARGET]

Options:
  --version VERSION  install VERSION instead of the latest $CHANNEL release
  --prefix DIR       install under DIR (default: \$@ENV@_INSTALL_PREFIX,
                     or \$HOME/.local)
  --target TARGET    install the build for TARGET instead of detecting it;
                     one of: $TARGETS
  -h, --help         show this help
EOF
}

say() {
    printf '%s\n' "$*"
}

fail() {
    printf '%s-install: %s\n' "$PRODUCT" "$*" >&2
    exit 1
}

has() {
    command -v "$1" >/dev/null 2>&1
}

# Whether $1 is one of the space-separated words in $2.
contains() {
    for word in $2; do
        if [ "$word" = "$1" ]; then
            return 0
        fi
    done
    return 1
}

# download URL FILE: downloads URL into FILE over HTTPS (or file:// with curl).
download() {
    case $1 in
        https://*) ;;
        file://*) has curl || fail "downloading $1 needs curl" ;;
        *) fail "refusing to download $1: not an https:// URL" ;;
    esac
    if has curl; then
        curl --proto '=https,file' --proto-redir '=https' -fsSL --retry 3 -o "$2" "$1" ||
            fail "could not download $1"
    elif has wget; then
        wget --https-only -q -O "$2" "$1" || fail "could not download $1"
    else
        fail 'this installer needs curl or wget'
    fi
}

# sha256_of FILE: prints the lowercase hex SHA-256 digest of FILE.
sha256_of() {
    if has sha256sum; then
        sha256sum "$1" | awk '{ print $1 }'
    elif has shasum; then
        shasum -a 256 "$1" | awk '{ print $1 }'
    else
        fail 'this installer needs sha256sum or shasum'
    fi
}

# Prints the newest version of the channel.
latest_version() {
    if [ -n "$PACKAGES_URL" ]; then
        download "$PACKAGES_URL/$CHANNEL/$PRODUCT/latest.json" "$TMP/latest.json"
        sed -n 's/^[[:space:]]*"version"[[:space:]]*:[[:space:]]*"\([^"]*\)".*/\1/p' \
            "$TMP/latest.json" | head -n 1
        return
    fi
    download "https://api.github.com/repos/$REPOSITORY/releases?per_page=100" \
        "$TMP/releases.json"
    # Releases are listed newest first, each with "tag_name" before "draft"
    # and "prerelease". Splitting at commas puts every top-level field on a
    # line of its own whether or not the JSON is pretty-printed; quotes in
    # strings are escaped, so release notes cannot fake a field.
    tr ',' '\n' <"$TMP/releases.json" | awk \
        -v prefix="$TAG_PREFIX" -v suffix="$TAG_SUFFIX" -v channel="$CHANNEL" '
        function value(line) {
            sub(/^[^:]*:[[:space:]]*/, "", line)
            gsub(/["[:space:]]/, "", line)
            return line
        }
        /^[[:space:]{]*"tag_name"[[:space:]]*:/ { tag = value($0); draft = "" }
        /^[[:space:]]*"draft"[[:space:]]*:/ { draft = value($0) }
        /^[[:space:]]*"prerelease"[[:space:]]*:/ {
            pre = value($0)
            n = length(tag) - length(prefix) - length(suffix)
            if (tag != "" && draft == "false" && (pre == "false" || channel != "stable") &&
                n > 0 && substr(tag, 1, length(prefix)) == prefix &&
                substr(tag, length(tag) - length(suffix) + 1) == suffix) {
                version = substr(tag, length(prefix) + 1, n)
                if (version ~ /^[0-9]/) { print version; exit }
            }
            tag = ""
        }'
}

# Whether this Linux system uses musl rather than glibc.
is_musl() {
    ldd_version=$(ldd --version 2>&1 || true)
    case $ldd_version in
        *musl*) return 0 ;;
        *GNU* | *GLIBC* | *glibc*) return 1 ;;
    esac
    for loader in /lib/ld-musl-*.so.1; do
        if [ -e "$loader" ]; then
            return 0
        fi
    done
    return 1
}

# pick TARGET...: prints the first of the given targets that is released.
pick() {
    for candidate in "$@"; do
        if contains "$candidate" "$TARGETS"; then
            say "$candidate"
            return 0
        fi
    done
    fail "no $PRODUCT build for this system (wanted $*; released: $TARGETS)"
}

# Prints the release target for this system.
detect_target() {
    arch=$(uname -m)
    case $arch in
        x86_64 | amd64) arch=x86_64 ;;
        aarch64 | arm64) arch=aarch64 ;;
        *) fail "no $PRODUCT builds for $arch CPUs" ;;
    esac
    os=$(uname -s)
    case $os in
        Darwin)
            # An x86_64 shell under Rosetta 2 runs on Apple silicon.
            if [ "$arch" = x86_64 ] &&
                [ "$(sysctl -n sysctl.proc_translated 2>/dev/null || true)" = 1 ]; then
                arch=aarch64
            fi
            # Apple silicon also runs x86_64 builds, under Rosetta 2.
            if [ "$arch" = aarch64 ]; then
                pick aarch64-apple-darwin x86_64-apple-darwin
            else
                pick x86_64-apple-darwin
            fi
            ;;
        Linux)
            # glibc systems run static musl builds too; musl systems only those.
            if is_musl; then
                pick "$arch-unknown-linux-musl"
            else
                pick "$arch-unknown-linux-gnu" "$arch-unknown-linux-musl"
            fi
            ;;
        *) fail "no $PRODUCT builds for $os; see https://github.com/$REPOSITORY/releases" ;;
    esac
}

cleanup() {
    rm -rf "$TMP"
    if [ -n "$STAGING" ]; then
        rm -rf "$STAGING"
    fi
}

main() {
    VERSION=''
    TARGET=''
    PREFIX=${@ENV@_INSTALL_PREFIX:-}
    while [ $# -gt 0 ]; do
        case $1 in
            --version | --prefix | --target)
                [ $# -ge 2 ] || fail "$1 needs a value"
                case $1 in
                    --version) VERSION=$2 ;;
                    --prefix) PREFIX=$2 ;;
                    --target) TARGET=$2 ;;
                esac
                shift 2
                ;;
            --version=*) VERSION=${1#*=} && shift ;;
            --prefix=*) PREFIX=${1#*=} && shift ;;
            --target=*) TARGET=${1#*=} && shift ;;
            -h | --help) usage && exit 0 ;;
            *) fail "unknown argument '$1' (see --help)" ;;
        esac
    done

    if [ -z "$PREFIX" ]; then
        [ -n "${HOME:-}" ] || fail 'HOME is not set; pass --prefix'
        PREFIX=$HOME/.local
    fi
    case $PREFIX in
        /*) ;;
        *) PREFIX=$(pwd)/$PREFIX ;;
    esac

    for tool in uname tar mktemp awk sed tr; do
        has "$tool" || fail "this installer needs $tool"
    done
    has curl || has wget || fail 'this installer needs curl or wget'
    has sha256sum || has shasum || fail 'this installer needs sha256sum or shasum'

    STAGING=''
    TMP=$(mktemp -d "${TMPDIR:-/tmp}/$PRODUCT-install.XXXXXX")
    trap cleanup EXIT
    trap 'exit 1' HUP INT TERM

    if [ -z "$VERSION" ]; then
        VERSION=$(latest_version)
        [ -n "$VERSION" ] || fail "found no $CHANNEL release of $PRODUCT"
    fi
    case $VERSION in
        [0-9]*) ;;
        *) fail "invalid version '$VERSION'" ;;
    esac
    case $VERSION in
        *[!0-9A-Za-z.+-]*) fail "invalid version '$VERSION'" ;;
    esac
    if [ -n "$TARGET" ]; then
        contains "$TARGET" "$TARGETS" || fail "unknown target '$TARGET'; one of: $TARGETS"
    else
        TARGET=$(detect_target)
    fi

    TAG=$TAG_PREFIX$VERSION$TAG_SUFFIX
    ARCHIVE=$PRODUCT-$VERSION-$TARGET.tar.gz
    BASE_URL=${@ENV@_DOWNLOAD_URL:-https://github.com/$REPOSITORY/releases/download/$TAG}
    BASE_URL=${BASE_URL%/}

    say "Downloading $PRODUCT $VERSION for $TARGET"
    download "$BASE_URL/$ARCHIVE" "$TMP/$ARCHIVE"
    download "$BASE_URL/SHA256SUMS" "$TMP/SHA256SUMS"

    # Exactly one well-formed checksum for the archive, checked before the
    # archive is opened.
    expected=$(awk -v file="$ARCHIVE" '
        { name = $2; sub(/^\*/, "", name) }
        NF == 2 && name == file { count++; hash = $1 }
        END {
            if (count != 1 || length(hash) != 64 || hash ~ /[^0-9a-f]/) exit 1
            print hash
        }' "$TMP/SHA256SUMS") || fail "SHA256SUMS lists no single checksum for $ARCHIVE"
    actual=$(sha256_of "$TMP/$ARCHIVE")
    [ "$actual" = "$expected" ] ||
        fail "$ARCHIVE does not match SHA256SUMS (expected $expected, got $actual)"

    # Release archives are flat: unique plain names of regular files, no
    # directories, links, paths or names starting with '-'.
    LC_ALL=C tar -tzf "$TMP/$ARCHIVE" >"$TMP/names" || fail "cannot list $ARCHIVE"
    awk '!/^[A-Za-z0-9][A-Za-z0-9_.-]*$/ || seen[$0]++ { exit 1 }' "$TMP/names" ||
        fail "$ARCHIVE has an unsafe or duplicate member"
    LC_ALL=C tar -tvzf "$TMP/$ARCHIVE" >"$TMP/listing" || fail "cannot list $ARCHIVE"
    awk 'substr($1, 1, 1) != "-" { exit 1 }' "$TMP/listing" ||
        fail "$ARCHIVE has a member that is not a regular file"
    [ "$(awk 'END { print NR }' "$TMP/names")" = "$(awk 'END { print NR }' "$TMP/listing")" ] ||
        fail "cannot list $ARCHIVE consistently"

    mkdir "$TMP/extracted"
    tar -xzf "$TMP/$ARCHIVE" -C "$TMP/extracted"
    for bin in $BINS; do
        if [ ! -f "$TMP/extracted/$bin" ] || [ -h "$TMP/extracted/$bin" ]; then
            fail "$ARCHIVE lacks the executable $bin"
        fi
    done

    versions=$PREFIX/lib/$PRODUCT/versions
    destination=$versions/$VERSION-$TARGET
    if [ -e "$destination" ] || [ -h "$destination" ]; then
        fail "$destination exists; installed versions are never replaced"
    fi
    mkdir -p "$versions" "$PREFIX/bin"

    # Assemble the version next to its final place, then rename it there.
    STAGING=$(mktemp -d "$versions/.$VERSION-$TARGET.XXXXXX")
    while IFS= read -r name; do
        cp "$TMP/extracted/$name" "$STAGING/$name"
        chmod 644 "$STAGING/$name"
    done <"$TMP/names"
    for bin in $BINS; do
        chmod 755 "$STAGING/$bin"
    done
    chmod 755 "$STAGING"
    mv "$STAGING" "$destination"
    STAGING=''

    # Point each command at the new version. rename(2) replaces the old
    # link atomically, so the command is never missing.
    for bin in $BINS; do
        link=$PREFIX/bin/$bin
        if [ -d "$link" ]; then
            fail "$link is a directory"
        fi
        next=$PREFIX/bin/.$bin.install-$$
        rm -f "$next"
        ln -s "$destination/$bin" "$next"
        mv -f "$next" "$link"
    done

    say "Installed $PRODUCT $VERSION ($TARGET) into $destination"
    for bin in $BINS; do
        say "  $PREFIX/bin/$bin"
    done
    case ":${PATH:-}:" in
        *":$PREFIX/bin:"*) ;;
        *)
            say ''
            say "$PREFIX/bin is not on your PATH; add it with:"
            say "  export PATH=\"$PREFIX/bin:\$PATH\""
            ;;
    esac
}

main "$@"
"#;

/// `install.ps1`. `@ENV@` and `@NAME@` are substituted raw, the other
/// placeholders as single-quoted PowerShell strings (or lists of them).
const INSTALL_PS1: &str = r#"# Installs @NAME@ on Windows from its GitHub releases.
# Generated by `clippier dist`; do not edit.
#
#   irm <url>/install.ps1 | iex
#   & ([scriptblock]::Create((irm <url>/install.ps1))) -Version 1.2.3
#
# The release archive is checked against the release's SHA256SUMS before it
# is opened. Each version is extracted into its own directory,
# <prefix>\versions\<version>-<target>, and its executables are copied into
# <prefix>\bin, which is added to the user PATH. Installed versions are
# never modified.
#
# Environment:
#   @ENV@_INSTALL_PREFIX  default for -Prefix (otherwise
#                         %LOCALAPPDATA%\Programs\@NAME@)
#   @ENV@_DOWNLOAD_URL    base URL of the release assets, replacing the
#                         GitHub release (for mirrors)

param(
    [string]$Version = '',
    [string]$Prefix = ''
)

$ErrorActionPreference = 'Stop'
Set-StrictMode -Version 2.0
# Progress bars make Invoke-WebRequest very slow in Windows PowerShell.
$ProgressPreference = 'SilentlyContinue'

$Product = @PRODUCT@
$Bins = @(@BINS@)
$Targets = @(@TARGETS@)
$Repository = @REPOSITORY@
$TagPrefix = @TAG_PREFIX@
$TagSuffix = @TAG_SUFFIX@
$PackagesUrl = @PACKAGES_URL@
$Channel = @CHANNEL@

function Fail([string]$Message) {
    throw "$Product-install: $Message"
}

# The newest version of the channel.
function Get-LatestVersion {
    if ($PackagesUrl) {
        $Latest = Invoke-RestMethod -UseBasicParsing -Uri "$PackagesUrl/$Channel/$Product/latest.json"
        return [string]$Latest.version
    }
    $Releases = Invoke-RestMethod -UseBasicParsing `
        -Uri "https://api.github.com/repos/$Repository/releases?per_page=100" `
        -Headers @{ 'User-Agent' = "$Product-installer" }
    # Releases are listed newest first.
    foreach ($Release in @($Releases)) {
        if ($Release.draft -or ($Release.prerelease -and $Channel -eq 'stable')) { continue }
        $Tag = [string]$Release.tag_name
        $Length = $Tag.Length - $TagPrefix.Length - $TagSuffix.Length
        if ($Length -gt 0 -and
            $Tag.StartsWith($TagPrefix, [StringComparison]::Ordinal) -and
            $Tag.EndsWith($TagSuffix, [StringComparison]::Ordinal)) {
            $Candidate = $Tag.Substring($TagPrefix.Length, $Length)
            if ($Candidate -cmatch '^[0-9]') { return $Candidate }
        }
    }
    Fail "found no $Channel release of $Product in $Repository"
}

# The release target for this system.
function Get-Target {
    $Arch = $env:PROCESSOR_ARCHITECTURE
    if ($env:PROCESSOR_ARCHITEW6432) { $Arch = $env:PROCESSOR_ARCHITEW6432 }
    switch ($Arch) {
        'AMD64' { $Wanted = @('x86_64-pc-windows-msvc') }
        # Windows on Arm also runs x64 executables, under emulation.
        'ARM64' { $Wanted = @('aarch64-pc-windows-msvc', 'x86_64-pc-windows-msvc') }
        default { Fail "no $Product builds for $Arch CPUs" }
    }
    foreach ($Candidate in $Wanted) {
        if ($Targets -contains $Candidate) { return $Candidate }
    }
    Fail "no $Product build for this system (wanted $($Wanted -join ', '); released: $($Targets -join ', '))"
}

# Copies $Source to the command $Active, renaming a running copy aside:
# a running executable cannot be replaced, but it can be renamed.
function Set-Command([string]$Source, [string]$Active) {
    $BinDir = Split-Path -Parent $Active
    $Name = Split-Path -Leaf $Active
    $Next = Join-Path $BinDir ".$Name.new-$([guid]::NewGuid().ToString('N'))"
    Copy-Item -LiteralPath $Source -Destination $Next
    if (Test-Path -LiteralPath $Active) {
        $Retired = Join-Path $BinDir ".$Name.retired-$([guid]::NewGuid().ToString('N'))"
        Move-Item -LiteralPath $Active -Destination $Retired
    }
    Move-Item -LiteralPath $Next -Destination $Active
    # Copies that are still running stay until a later install.
    Get-ChildItem -LiteralPath $BinDir -Force -Filter ".$Name.retired-*" | ForEach-Object {
        Remove-Item -LiteralPath $_.FullName -Force -ErrorAction SilentlyContinue
    }
}

if (-not $Version) { $Version = Get-LatestVersion }
if ($Version -cnotmatch '^[0-9][0-9A-Za-z.+-]*$') { Fail "invalid version '$Version'" }
if (-not $Prefix) {
    if ($env:@ENV@_INSTALL_PREFIX) {
        $Prefix = $env:@ENV@_INSTALL_PREFIX
    } else {
        $Prefix = Join-Path $env:LOCALAPPDATA "Programs\$Product"
    }
}
$Prefix = [IO.Path]::GetFullPath($Prefix)
$Target = Get-Target
$Tag = "$TagPrefix$Version$TagSuffix"
$Archive = "$Product-$Version-$Target.zip"
if ($env:@ENV@_DOWNLOAD_URL) {
    $BaseUrl = $env:@ENV@_DOWNLOAD_URL.TrimEnd('/')
} else {
    $BaseUrl = "https://github.com/$Repository/releases/download/$Tag"
}
$Versions = Join-Path $Prefix 'versions'
$Destination = Join-Path $Versions "$Version-$Target"
$BinDir = Join-Path $Prefix 'bin'
if (Test-Path -LiteralPath $Destination) {
    Fail "$Destination exists; installed versions are never replaced"
}

[Net.ServicePointManager]::SecurityProtocol = [Net.ServicePointManager]::SecurityProtocol -bor [Net.SecurityProtocolType]::Tls12
$Temp = Join-Path ([IO.Path]::GetTempPath()) "$Product-install-$([guid]::NewGuid().ToString('N'))"
New-Item -ItemType Directory -Path $Temp | Out-Null
$Staging = $null
try {
    $ArchivePath = Join-Path $Temp $Archive
    $SumsPath = Join-Path $Temp 'SHA256SUMS'
    Write-Host "Downloading $Product $Version for $Target"
    Invoke-WebRequest -UseBasicParsing -Uri "$BaseUrl/$Archive" -OutFile $ArchivePath
    Invoke-WebRequest -UseBasicParsing -Uri "$BaseUrl/SHA256SUMS" -OutFile $SumsPath

    # Exactly one well-formed checksum for the archive, checked before the
    # archive is opened.
    $Expected = @(Get-Content -LiteralPath $SumsPath | ForEach-Object {
        $Fields = $_ -split '\s+', 2
        if ($Fields.Count -eq 2 -and $Fields[1].TrimStart('*') -ceq $Archive) { $Fields[0] }
    })
    if ($Expected.Count -ne 1 -or $Expected[0] -cnotmatch '^[0-9a-f]{64}$') {
        Fail "SHA256SUMS lists no single checksum for $Archive"
    }
    $Actual = (Get-FileHash -Algorithm SHA256 -LiteralPath $ArchivePath).Hash.ToLowerInvariant()
    if ($Actual -ne $Expected[0]) {
        Fail "$Archive does not match SHA256SUMS (expected $($Expected[0]), got $Actual)"
    }

    # Release archives are flat: unique plain file names, no directories or
    # paths. Every entry is checked before anything is extracted.
    Add-Type -AssemblyName System.IO.Compression
    Add-Type -AssemblyName System.IO.Compression.FileSystem
    New-Item -ItemType Directory -Force -Path $Versions | Out-Null
    $Staging = Join-Path $Versions ".$Version-$Target.$([guid]::NewGuid().ToString('N'))"
    New-Item -ItemType Directory -Path $Staging | Out-Null
    $Zip = [IO.Compression.ZipFile]::OpenRead($ArchivePath)
    try {
        $Seen = @{}
        foreach ($Entry in $Zip.Entries) {
            $Name = $Entry.FullName
            if ($Name -cnotmatch '^[A-Za-z0-9][A-Za-z0-9_.-]*$' -or $Seen.ContainsKey($Name)) {
                Fail "$Archive has an unsafe or duplicate member '$Name'"
            }
            $Seen[$Name] = $true
        }
        foreach ($Bin in $Bins) {
            if (-not $Seen.ContainsKey("$Bin.exe")) { Fail "$Archive lacks the executable $Bin.exe" }
        }
        foreach ($Entry in $Zip.Entries) {
            [IO.Compression.ZipFileExtensions]::ExtractToFile($Entry, (Join-Path $Staging $Entry.FullName))
        }
    } finally {
        $Zip.Dispose()
    }
    Move-Item -LiteralPath $Staging -Destination $Destination
    $Staging = $null

    New-Item -ItemType Directory -Force -Path $BinDir | Out-Null
    foreach ($Bin in $Bins) {
        Set-Command (Join-Path $Destination "$Bin.exe") (Join-Path $BinDir "$Bin.exe")
    }

    Write-Host "Installed $Product $Version ($Target) into $Destination"
    foreach ($Bin in $Bins) { Write-Host "  $(Join-Path $BinDir "$Bin.exe")" }

    $UserPath = [Environment]::GetEnvironmentVariable('Path', 'User')
    $Entries = @("$UserPath" -split ';' | Where-Object { $_ })
    if (@($Entries | ForEach-Object { $_.TrimEnd('\') }) -notcontains $BinDir.TrimEnd('\')) {
        [Environment]::SetEnvironmentVariable('Path', (@($Entries) + $BinDir) -join ';', 'User')
        $env:Path = "$env:Path;$BinDir"
        Write-Host "Added $BinDir to your user PATH; open a new terminal to use $Product."
    }
} finally {
    if ($Staging) { Remove-Item -LiteralPath $Staging -Recurse -Force -ErrorAction SilentlyContinue }
    Remove-Item -LiteralPath $Temp -Recurse -Force -ErrorAction SilentlyContinue
}
"#;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dist::fixtures::{has_program, release};

    #[test]
    fn env_prefixes_are_shell_names() {
        assert_eq!(env_prefix("moosicbox-server"), "MOOSICBOX_SERVER");
        assert_eq!(env_prefix("7zip"), "_7ZIP");
    }

    #[test]
    fn scripts_embed_the_product() {
        let root = tempfile::tempdir().unwrap();
        let release = release(root.path());
        let dist = DistDir::new(root.path().join("dist"));
        let written = render(&release, &dist).unwrap();
        let dir = dist.manifests(CHANNEL);
        assert_eq!(written, [dir.join("install.sh"), dir.join("install.ps1")]);

        let sh = std::fs::read_to_string(&written[0]).unwrap();
        assert!(sh.starts_with("#!/bin/sh\n"));
        assert!(sh.contains("\nBINS='tool tool-helper'\n"));
        assert!(sh.contains(
            "\nTARGETS='x86_64-unknown-linux-gnu aarch64-unknown-linux-gnu \
             x86_64-unknown-linux-musl aarch64-apple-darwin x86_64-apple-darwin'\n"
        ));
        assert!(sh.contains("\nTAG_PREFIX='tool-v'\nTAG_SUFFIX=''\n"));
        assert!(sh.contains("${TOOL_DOWNLOAD_URL:-"));
        assert!(sh.contains("PREFIX=${TOOL_INSTALL_PREFIX:-}"));

        let ps1 = std::fs::read_to_string(&written[1]).unwrap();
        assert!(ps1.contains("$Bins = @('tool', 'tool-helper')"));
        assert!(ps1.contains("$Targets = @('x86_64-pc-windows-msvc')"));
        assert!(ps1.contains("$env:TOOL_DOWNLOAD_URL"));

        for script in [&sh, &ps1] {
            for placeholder in ["@PRODUCT@", "@BINS@", "@TARGETS@", "@ENV@", "@NAME@"] {
                assert!(!script.contains(placeholder), "{placeholder}");
            }
        }
    }

    /// Checks the syntax of `install.sh` with every POSIX shell at hand,
    /// shellcheck, and `install.ps1` with PowerShell, when installed.
    #[test]
    fn scripts_parse() {
        let root = tempfile::tempdir().unwrap();
        let release = release(root.path());
        let dist = DistDir::new(root.path().join("dist"));
        let written = render(&release, &dist).unwrap();
        let check = |program: &str, args: &[&str], path: &std::path::Path| {
            if !has_program(program) {
                eprintln!("{program} is not installed; skipping");
                return;
            }
            let output = std::process::Command::new(program)
                .args(args)
                .arg(path)
                .output()
                .unwrap();
            assert!(output.status.success(), "{program}: {output:?}");
        };
        if cfg!(unix) {
            for shell in ["sh", "dash", "bash", "zsh"] {
                check(shell, &["-n"], &written[0]);
            }
            check("shellcheck", &["--shell=sh"], &written[0]);
        }
        if has_program("pwsh") {
            let script = format!(
                "$errors = $null; [System.Management.Automation.Language.Parser]::ParseFile('{}', [ref]$null, [ref]$errors) | Out-Null; if ($errors) {{ $errors; exit 1 }}",
                written[1].display()
            );
            let output = std::process::Command::new("pwsh")
                .args(["-NoProfile", "-Command", &script])
                .output()
                .unwrap();
            assert!(output.status.success(), "pwsh: {output:?}");
        } else {
            eprintln!("pwsh is not installed; skipping");
        }
    }

    /// Installs the fixture release with `install.sh` from `file://`
    /// assets, then checks that tampered checksums and unsafe archives are
    /// refused.
    #[cfg(unix)]
    #[test]
    fn install_sh_installs_verified_archives() {
        use std::{fs, path::Path, process::Command};

        use crate::dist::{
            archive::{write_archive, write_checksums},
            fixtures::{HOST_TARGET, stage_all},
            target::Target,
        };

        if !has_program("curl") || !has_program("tar") {
            eprintln!("curl or tar is not installed; skipping");
            return;
        }
        let root = tempfile::tempdir().unwrap();
        let release = release(root.path());
        let dist = DistDir::new(root.path().join("dist"));
        stage_all(&release, &dist);
        let target: Target = HOST_TARGET.parse().unwrap();
        write_archive(&dist.stage(&target), &dist.artifacts()).unwrap();
        write_checksums(&dist.artifacts()).unwrap();
        let script = render(&release, &dist).unwrap().remove(0);

        let install = |assets: &Path, prefix: &Path| {
            Command::new("sh")
                .arg(&script)
                .args(["--version", "1.2.3", "--target", HOST_TARGET, "--prefix"])
                .arg(prefix)
                .env("TOOL_DOWNLOAD_URL", format!("file://{}", assets.display()))
                .output()
                .unwrap()
        };

        let prefix = root.path().join("prefix");
        let output = install(&dist.artifacts(), &prefix);
        assert!(output.status.success(), "{output:?}");
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(stdout.contains("is not on your PATH"), "{stdout}");
        let version_dir = prefix.join(format!("lib/tool/versions/1.2.3-{HOST_TARGET}"));
        assert!(version_dir.join("artifacts.json").is_file());
        for bin in ["tool", "tool-helper"] {
            let command = prefix.join("bin").join(bin);
            assert_eq!(fs::read_link(&command).unwrap(), version_dir.join(bin));
            let output = Command::new(&command).output().unwrap();
            assert_eq!(
                String::from_utf8_lossy(&output.stdout),
                format!("{bin} {HOST_TARGET}\n")
            );
        }

        // Installed versions are never replaced.
        let output = install(&dist.artifacts(), &prefix);
        assert!(!output.status.success());
        assert!(String::from_utf8_lossy(&output.stderr).contains("never replaced"));

        // A checksum that does not match is refused before extraction.
        let tampered = root.path().join("tampered");
        fs::create_dir(&tampered).unwrap();
        let archive = release.archive_name(&target);
        fs::copy(dist.artifacts().join(&archive), tampered.join(&archive)).unwrap();
        fs::write(
            tampered.join("SHA256SUMS"),
            format!("{}  {archive}\n", "0".repeat(64)),
        )
        .unwrap();
        let fresh = root.path().join("fresh");
        let output = install(&tampered, &fresh);
        assert!(!output.status.success());
        assert!(
            String::from_utf8_lossy(&output.stderr).contains("does not match SHA256SUMS"),
            "{output:?}"
        );
        assert!(!fresh.join("lib").exists());

        // So is a second checksum line for the archive.
        let sums = fs::read_to_string(dist.artifacts().join("SHA256SUMS")).unwrap();
        fs::write(tampered.join("SHA256SUMS"), format!("{sums}{sums}")).unwrap();
        let output = install(&tampered, &fresh);
        assert!(
            String::from_utf8_lossy(&output.stderr).contains("no single checksum"),
            "{output:?}"
        );

        // An archive with a link in it is refused, even with a valid checksum.
        let file = fs::File::create(tampered.join(&archive)).unwrap();
        let mut builder = tar::Builder::new(flate2::write::GzEncoder::new(
            file,
            flate2::Compression::fast(),
        ));
        for bin in ["tool", "tool-helper"] {
            let mut header = tar::Header::new_gnu();
            header.set_entry_type(tar::EntryType::Symlink);
            header.set_size(0);
            header.set_mode(0o777);
            builder.append_link(&mut header, bin, "/bin/sh").unwrap();
        }
        builder.into_inner().unwrap().finish().unwrap();
        fs::remove_file(tampered.join("SHA256SUMS")).unwrap();
        write_checksums(&tampered).unwrap();
        let output = install(&tampered, &fresh);
        assert!(
            String::from_utf8_lossy(&output.stderr).contains("not a regular file"),
            "{output:?}"
        );
        assert!(!fresh.join("lib").exists());
    }
}
