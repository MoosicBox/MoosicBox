#!/usr/bin/env bash
# Repairs apt's sources on Ubuntu runner images that lack Ubuntu's archive.
# Sourced by action.sh; run directly by the action before anything uses apt.

# Adds Ubuntu's own archive to apt's sources when a runner image lacks it, so
# installing system packages works on any runner. (ubuntu-26.04 image
# 20261207.23.1 shipped with only packages.microsoft.com configured, failing
# every case that installs a -dev package.) Does nothing off Ubuntu or when the
# archive is configured. CLIPPIER_APT_ROOT redirects the paths, for tests.
ensure_ubuntu_apt_sources() {
    local root="${CLIPPIER_APT_ROOT:-}"
    if [[ -z "$root" ]] && { [[ "${RUNNER_OS:-}" != "Linux" ]] || ! command -v apt-get >/dev/null 2>&1; }; then
        return 0
    fi
    [[ -r "$root/etc/os-release" ]] || return 0
    local id codename
    id=$(. "$root/etc/os-release" && echo "${ID:-}")
    codename=$(. "$root/etc/os-release" && echo "${VERSION_CODENAME:-}")
    [[ "$id" == "ubuntu" && -n "$codename" ]] || return 0
    if cat "$root/etc/apt/sources.list" "$root"/etc/apt/sources.list.d/* 2>/dev/null |
        grep -qE 'ubuntu\.com/ubuntu'; then
        return 0
    fi
    local arch="${CLIPPIER_APT_ARCH:-$(dpkg --print-architecture 2>/dev/null || echo amd64)}"
    local uri="http://archive.ubuntu.com/ubuntu/" security="http://security.ubuntu.com/ubuntu/"
    if [[ "$arch" != "amd64" && "$arch" != "i386" ]]; then
        uri="http://ports.ubuntu.com/ubuntu-ports/"
        security="$uri"
    fi
    echo "⚠️  apt has no Ubuntu archive configured (runner image ${ImageOS:-unknown} ${ImageVersion:-}); adding $uri for $codename" >&2
    local sources="$root/etc/apt/sources.list.d/clippier-ubuntu.sources"
    local content="Types: deb
URIs: $uri
Suites: $codename $codename-updates $codename-backports
Components: main restricted universe multiverse
Signed-By: /usr/share/keyrings/ubuntu-archive-keyring.gpg

Types: deb
URIs: $security
Suites: $codename-security
Components: main restricted universe multiverse
Signed-By: /usr/share/keyrings/ubuntu-archive-keyring.gpg"
    if [[ -n "$root" ]]; then
        mkdir -p "$(dirname "$sources")" && printf '%s\n' "$content" > "$sources"
    else
        printf '%s\n' "$content" | sudo tee "$sources" >/dev/null
        # The image never fetched Ubuntu's package lists either: fetch them, so
        # apt knows its packages for whatever removes or installs them next.
        if ! sudo apt-get update -qq; then
            echo "⚠️  apt-get update failed after adding Ubuntu's archive" >&2
        fi
    fi
}

if [[ "${BASH_SOURCE[0]}" == "$0" ]]; then
    ensure_ubuntu_apt_sources
fi
