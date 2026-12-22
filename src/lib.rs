//! Ennyn-vnc: an Apple-dialect RFB server for the Mac's Screen Sharing app, reached through
//! its own forwarding-only SSH listener, or directly on a LAN or VPN.

pub mod approval;
pub mod auth;
pub mod backend;
pub mod bonjour;
pub mod capture;
pub mod clipboard;
pub mod config;
pub mod config_edit;
pub mod control;
pub mod cursor;
pub mod display;
pub mod encode;
pub mod firewall;
pub mod input;
pub mod launcher;
pub mod passwd;
pub mod rfb;
pub mod service;
pub mod setup;
pub mod source;
pub mod ssh;
pub mod unattended;
pub mod viewers;

#[cfg(test)]
mod replay_tests;

#[cfg(test)]
mod tunnel_tests;
