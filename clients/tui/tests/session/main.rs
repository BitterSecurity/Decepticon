//! Whole sessions in a real terminal, compared with the original client.
//!
//! `RECORD='node …/dist/index.js' cargo test --test session` plays the same
//! sessions with the original and writes what it showed.
#![cfg(unix)]

mod backend;
#[path = "../common/mod.rs"]
mod common;
mod emulator;
mod exits;
mod play;
mod pty;
mod scripts;
