#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
#![warn(clippy::all, clippy::pedantic, clippy::nursery, clippy::cargo)]
#![allow(clippy::multiple_crate_versions)]
// Allow for utoipa::OpenApi derive macro generated code
#![allow(clippy::needless_for_each)]

//! HTTP API layer for music service provider management.
//!
//! This crate provides the REST API endpoints only music sources have in `MoosicBox`
//! (`/music-api`): library scanning, new releases, and lyrics. Listing sources, signing
//! in, settings, and search are shared with video sources: see
//! `moosicbox_media_api_api` (`/media-api`).
//!
//! # Modules
//!
//! * [`api`] - HTTP endpoint handlers for Actix-Web (requires `api` feature)

#[cfg(feature = "api")]
pub mod api;
