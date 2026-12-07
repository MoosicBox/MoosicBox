#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
#![warn(clippy::all, clippy::pedantic, clippy::nursery, clippy::cargo)]
#![allow(clippy::multiple_crate_versions)]
// Allow for utoipa::OpenApi derive macro generated code
#![allow(clippy::needless_for_each)]

//! HTTP API for `MoosicBox` media sources, music and video alike.
//!
//! A profile's sources live in `moosicbox_media_api`'s `MediaApis`. These
//! endpoints list them, sign in and out of them, save their settings, and
//! search them all:
//!
//! * `GET /media-api`
//! * `POST /media-api/auth`, `DELETE /media-api/auth`
//! * `POST /media-api/settings`
//! * `GET /media-api/search`
//!
//! # Modules
//!
//! * [`api`] - HTTP endpoint handlers for Actix-Web (requires `api` feature)
//! * [`models`] - Data models for API request/response types

#[cfg(feature = "api")]
pub mod api;

pub mod models;
