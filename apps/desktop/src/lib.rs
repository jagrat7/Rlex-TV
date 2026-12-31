//! Rlex's desktop application library.

#![forbid(unsafe_code)]

pub mod app;
pub mod awake;
pub mod detail;
pub mod instance;
#[cfg(windows)]
pub mod native_window;
pub mod pages;
pub mod player;
pub mod shell;
#[cfg(test)]
mod tests;
