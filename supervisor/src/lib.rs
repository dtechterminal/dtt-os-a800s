//! DTT OS service supervision (supervisor/README.md).
//!
//! busybox init is PID 1 (reaps orphans, runs the shutdown actions, owns the
//! serial console) and starts one long-running program: `dtt-supervisor`, which
//! starts the services in order as their own users with only the capabilities
//! they need, restarts them with exponential backoff, pets the hardware
//! watchdog, and stops them in reverse order on shutdown.

pub mod caps;
pub mod config;
pub mod core;
pub mod journal;
pub mod nvpersist;
pub mod recorder;
pub mod runtime;
