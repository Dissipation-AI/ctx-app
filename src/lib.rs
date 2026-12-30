//! CTX.app: the native macOS window for the `ctx` server. It holds no shells and no scrollback of
//! its own; it shows what the server has and sends it your keys.

#![allow(clippy::type_complexity)]

pub mod app;
pub mod boxes;
pub mod client;
pub mod config;
pub mod format;
pub mod headless;
pub mod keys;
pub mod layout;
pub mod links;
pub mod model;
pub mod process;
pub mod render;
pub mod selection;
pub mod sgr;
pub mod shortcuts;
pub mod ssh;
pub mod state;
pub mod text;
pub mod theme;
pub mod time;
pub mod zsh_history;
