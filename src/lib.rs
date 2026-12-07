//! Hustle Tracker shared core library.
//!
//! Unifies configuration, embedded SQLite storage, window-title parsing,
//! event-driven tracking, daemon service, and TUI viewer.

pub mod config;
pub mod daemon;
pub mod database;
pub mod models;
pub mod parser;
pub mod rules;
pub mod sync;
pub mod tracker;
pub mod ui;
pub mod web;
