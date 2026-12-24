//! kureha reads makiba's pending entries through `makiba screen model`, the read-only JSON makiba
//! prints for its screen, and records observations of them in its own SQLite file. It never opens
//! makiba's own database or files.
//!
//! `kureha bot` is the person's conversation entry: a Discord bot that answers the person's DM
//! only, and stops everything at once without asking the model ([`bot`]).

pub mod backup;
pub mod bot;
pub mod doctor;
pub mod error;
pub mod launchd;
pub mod model_tools;
pub mod order;
mod port_probe;
pub mod proposal;
pub mod screen;
pub mod service;
pub mod store;
pub mod week;

pub use error::Error;
