//! Multi-Protocol File Manager Library
//!
//! This library provides functionality for managing files across different protocols
//! including local filesystem, S3-compatible storage, and FTP.

#[cfg(feature = "desktop")]
extern crate gpui_kit as gpui;

#[cfg(feature = "cli")]
pub mod cli;
#[cfg(feature = "desktop")]
pub mod commands;
pub mod core;
#[cfg(feature = "desktop")]
pub mod gui;
pub mod mount;
pub mod protocols;
pub mod utils;

/// Library version
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
