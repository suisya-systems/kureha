//! kureha reads makiba's pending entries through `makiba screen model`, the read-only JSON makiba
//! prints for its screen, and records observations of them in its own SQLite file. It never opens
//! makiba's own database or files.

pub mod error;
pub mod order;
pub mod screen;
pub mod store;

pub use error::Error;
