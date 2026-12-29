//! `gregg` is a keyboard-driven terminal monitor for [`greggd`](https://crates.io/crates/greggd),
//! built with [`ratatui`](https://crates.io/crates/ratatui). It exposes client
//! components for configuration, polling, state, and rendering. See
//! `architecture/gregg-client.md` for the client design.

pub mod action;
pub mod cli;
pub mod clientd;
pub mod clock;
pub mod config;
pub mod cron;
pub mod eggpool;
pub mod eggpool_endpoint;
pub mod endpoint;
pub mod event;
pub mod input;
pub mod normalized;
pub mod poller;
pub mod qualification;
pub mod sanitize;
pub mod scheduler;
pub mod state;
pub mod terminal;
pub mod ui;
pub mod uninstall;
pub mod update;

#[cfg(test)]
mod mixed_fleet_evidence;

pub mod startup_support;
#[cfg(test)]
mod sustained_workload;
