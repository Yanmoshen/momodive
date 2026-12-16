//! momodive's shared core. Every front end (the MCP server now, the desktop
//! app later) drives the same [`engine::Engine`]: one command grammar, one
//! safety gate, one privacy scope, one execution path.
//!
//! Nothing here calls the OS. The real capture, accessibility and input sit
//! behind the traits in [`backend`]; [`fakes`] implements them for tests.
//!
//! Derived from the Rust clients and brain of Freefall (MIT),
//! <https://github.com/walidboulanouar/freefall>.

pub mod acting;
pub mod backend;
pub mod brain;
pub mod engine;
pub mod fakes;
pub mod gate;
pub mod keynames;
pub mod lines;
pub mod model;
pub mod plan;
pub mod privacy;
pub mod safety;
pub mod service;
pub mod types;
pub mod worker;

pub use engine::{ActReport, ActRequest, Batch, Engine, LineResult, Observation};
pub use gate::guard::{Answer, Approver, Ask, Guard};
pub use service::{Confirm, Service, TaskStatus};
pub use types::{AxElement, Mode};
