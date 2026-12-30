//! TyreWarmer shows a hard drive to Windows as a new disk, whose hot blocks are read from an SSD.
//!
//! The new disk is served over iSCSI on the loopback interface to the initiator that is part of
//! Windows, so that no kernel driver has to be written, signed or trusted.

pub mod behind;
pub mod bench;
pub mod buf;
pub mod cache;
pub mod config;
pub mod disk;
pub mod index;
pub mod iscsi;
pub mod ntfs;
pub mod reports;
pub mod scsi;
pub mod sizing;
pub mod witness;
#[cfg(windows)]
pub mod win;
mod turns;
