//! What to serve, and the messages between the command line and the service.

use crate::{behind::Waiting, cache::Stats};
use serde::{Deserialize, Serialize};
use std::{fs, io, path::Path};

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Config {
    pub disks: Vec<Entry>,
    /// Ports still reserved although their drive was detached, with the name of the target:
    /// Windows was not done with it, and would connect to whoever took the port.
    #[serde(default)]
    pub leftover: Vec<(String, u16)>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Entry {
    /// Identity of the hard drive: the one in its partition table.
    pub id: String,
    pub size: u64,
    pub model: String,
    /// Number it had, where to look for it first.
    #[serde(default)]
    pub number: u32,
    /// Where each of its volumes begins, and the letter it has.
    #[serde(default)]
    pub volumes: Vec<(u64, String)>,
    /// It was not connected for a while: others may have its letters for good reason.
    #[serde(default)]
    pub away: bool,
    /// File on the SSD that holds the copies.
    pub cache: String,
    pub port: u16,
    /// Bytes of that file where writes wait before they go to the hard drive, if they do.
    #[serde(default)]
    pub fast: Option<u64>,
    /// That is being turned off.
    #[serde(default)]
    pub leaving: bool,
}

impl Entry {
    /// Its letters, like `D: E:`, to talk about it.
    pub fn letters(&self) -> String {
        let mut l: Vec<&str> = self.volumes.iter().map(|v| v.1.as_str()).collect();
        l.sort_unstable();
        l.join(" ")
    }
}

#[derive(Debug, Serialize, Deserialize)]
pub enum Request {
    /// Letter of a volume of the hard drive, volume for the copies, and their size if not the
    /// recommended one. With `force`, even if programs are using the drive.
    Attach { letter: String, cache: String, size: Option<u64>, force: bool },
    /// With `force`, even if programs are using the drive.
    Detach { letter: String, force: bool },
    DetachAll { force: bool },
    /// Whether writes go to the SSD first, and how much of it they can take if not the recommended.
    Fast { letter: String, on: bool, size: Option<u64> },
    /// Forgets all the copies.
    Empty { letter: String },
    /// For so many seconds the hard drive is read as if there was no cache, to measure it. With zero
    /// that ends at once.
    Rest { letter: String, seconds: u64 },
    /// Starts again with a cache of another size, on the same SSD.
    Resize { letter: String, size: u64, force: bool },
    /// Compares all the copies with the hard drives.
    Check,
    Status,
}

#[derive(Debug, Serialize, Deserialize)]
pub enum Answer {
    Done(String),
    Failed(String),
    Status(Vec<DiskStatus>),
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct DiskStatus {
    pub model: String,
    pub size: u64,
    pub letters: String,
    pub cache: String,
    /// Bytes of that file.
    pub cache_size: u64,
    /// Empty if all is well.
    pub problem: String,
    /// Letters of the volumes whose copies are lost at every restart.
    pub forgotten: String,
    pub stats: Option<Stats>,
    /// If writes go to the SSD first.
    pub waiting: Option<Waiting>,
}

pub fn load(path: &Path) -> io::Result<Config> {
    match fs::read(path) {
        Ok(b) => serde_json::from_slice(&b).map_err(io::Error::from),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Config::default()),
        Err(e) => Err(e),
    }
}

/// Replaces the file in one step: a crash leaves either the old one or the new one.
pub fn save(path: &Path, value: &Config) -> io::Result<()> {
    let new = path.with_extension("new");
    let mut f = fs::File::create(&new)?;
    io::Write::write_all(&mut f, &serde_json::to_vec_pretty(value)?)?;
    f.sync_all()?;
    fs::rename(new, path)?;
    // The new name too: a drive is taken from Windows only once it is written that we have it.
    fs::File::options().write(true).open(path)?.sync_all()
}
