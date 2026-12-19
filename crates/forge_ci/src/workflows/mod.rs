//! Workflow definitions for CI/CD

mod autofix;
mod bounty;
mod ci;
mod fork_pages;
mod fork_release;
mod labels;
mod release_drafter;
mod release_publish;
mod stale;

pub use autofix::*;
pub use bounty::*;
pub use ci::*;
pub use fork_pages::*;
pub use fork_release::*;
pub use labels::*;
pub use release_drafter::*;
pub use release_publish::*;
pub use stale::*;
