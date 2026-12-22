//! `powerd`: power and heat management for DTT OS on the 70mai A800S (PLAN §5).
//!
//! [`daemon::Daemon`] makes every decision from samples and time, without I/O. [`hw`] holds
//! the hardware traits and their sysfs implementations, [`server`] the local socket, [`run`] the
//! loop, and [`sim`] a scripted scenario runner.

pub mod cli;
pub mod clock;
pub mod daemon;
pub mod heat;
pub mod hw;
pub mod run;
pub mod server;
pub mod settings;
pub mod sim;
