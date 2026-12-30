//! Rlex's desktop application library.

pub mod app;
pub mod awake;
pub mod detail;
pub mod instance;
pub mod pages;
pub mod player;
pub mod shell;
#[cfg(test)]
mod tests;
#[cfg(windows)]
pub mod window_icon;
