#!/usr/bin/env bash
# Prepares a runner for the checks of the agents' jobs: what the packages' clippier.toml files ask for
# on Ubuntu with their default features.
set -euo pipefail

# The whole workspace does not fit beside what the runner comes with.
sudo rm -rf /usr/local/lib/android /usr/share/dotnet /usr/share/swift /opt/ghc /usr/local/.ghcup

rustup toolchain install stable --profile minimal --component clippy,rustfmt

sudo apt-get update -q
sudo apt-get install -y -q \
    build-essential \
    ffmpeg \
    libasound2-dev \
    libayatana-appindicator3-dev \
    libgl1-mesa-dev \
    libglu1-mesa-dev \
    libgtk-3-dev \
    libpango1.0-dev \
    libpulse-dev \
    librsvg2-dev \
    libsoup-3.0-dev \
    libsqlite3-dev \
    libssl-dev \
    libvips-dev \
    libwayland-dev \
    libwebkit2gtk-4.1-dev \
    libx11-dev \
    libxcursor-dev \
    libxext-dev \
    libxfixes-dev \
    libxft-dev \
    libxinerama-dev \
    libxkbcommon-dev \
    libxrender-dev
npm install --global --no-fund --no-audit pnpm

# The Tauri app includes this directory when it is compiled.
mkdir -p packages/app/tauri/hyperchad_gen

# The server's default features need a token when they are compiled.
echo STATIC_TOKEN=123 >>"$GITHUB_ENV"
