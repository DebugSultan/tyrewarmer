//! Platform independent logic of TyreWarmer.
//!
//! Everything that decides *what* to read, keep, free or delete lives here, so that it can be
//! tested exhaustively without Windows. The `tyrewarmer` crate only carries the decisions out.

pub mod evict;
pub mod groups;
pub mod paths;
pub mod ranges;
pub mod reconcile;
pub mod store;
