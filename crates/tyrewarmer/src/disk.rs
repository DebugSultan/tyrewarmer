//! What the iSCSI target needs from a disk.

use std::{fs::File, io, sync::RwLock};

pub const SECTOR: u64 = 512;

/// Kind of the error when the drive says that a sector is damaged, and nothing else is wrong.
pub const DAMAGED: io::ErrorKind = io::ErrorKind::InvalidData;

/// A disk of 512 byte sectors. Offsets and lengths are in bytes and always whole sectors.
pub trait Disk: Send + Sync {
    fn len(&self) -> u64;
    fn read(&self, offset: u64, buf: &mut [u8]) -> io::Result<()>;
    fn write(&self, offset: u64, data: &[u8]) -> io::Result<()>;
    /// Several reads at once. If one fails, the content of all the buffers is undefined.
    fn read_many(&self, parts: &mut [(u64, &mut [u8])]) -> io::Result<()> {
        parts.iter_mut().try_for_each(|(offset, buf)| self.read(*offset, buf))
    }
    /// Makes every completed write durable.
    fn flush(&self) -> io::Result<()>;
    /// Whether many writes at once are welcome, because it puts them in order by itself.
    fn sorts(&self) -> bool {
        false
    }
}

/// A piece of a disk.
pub struct Part {
    pub disk: std::sync::Arc<dyn Disk>,
    pub from: u64,
    pub len: u64,
}

impl Disk for Part {
    fn len(&self) -> u64 {
        self.len
    }
    fn read(&self, offset: u64, buf: &mut [u8]) -> io::Result<()> {
        assert!(offset + buf.len() as u64 <= self.len);
        self.disk.read(self.from + offset, buf)
    }
    fn write(&self, offset: u64, data: &[u8]) -> io::Result<()> {
        assert!(offset + data.len() as u64 <= self.len);
        self.disk.write(self.from + offset, data)
    }
    fn flush(&self) -> io::Result<()> {
        self.disk.flush()
    }
}

/// Disk in memory, to test and to measure the overhead of everything else.
pub struct Ram(RwLock<Vec<u8>>);

impl Ram {
    pub fn new(len: u64) -> Self {
        Self(RwLock::new(vec![0; len as usize]))
    }
}

impl Disk for Ram {
    fn len(&self) -> u64 {
        self.0.read().unwrap().len() as u64
    }
    fn read(&self, offset: u64, buf: &mut [u8]) -> io::Result<()> {
        buf.copy_from_slice(&self.0.read().unwrap()[offset as usize..][..buf.len()]);
        Ok(())
    }
    fn write(&self, offset: u64, data: &[u8]) -> io::Result<()> {
        self.0.write().unwrap()[offset as usize..][..data.len()].copy_from_slice(data);
        Ok(())
    }
    fn flush(&self) -> io::Result<()> {
        Ok(())
    }
}

/// Reads exactly `buf.len()` bytes at `offset`, without moving a shared file position.
pub fn read_at(file: &File, buf: &mut [u8], offset: u64) -> io::Result<()> {
    #[cfg(unix)]
    return std::os::unix::fs::FileExt::read_exact_at(file, buf, offset);
    #[cfg(windows)]
    {
        let mut done = 0;
        while done < buf.len() {
            match std::os::windows::fs::FileExt::seek_read(file, &mut buf[done..], offset + done as u64)? {
                0 => return Err(io::ErrorKind::UnexpectedEof.into()),
                n => done += n,
            }
        }
        Ok(())
    }
}

/// Writes all of `data` at `offset`.
pub fn write_at(file: &File, data: &[u8], offset: u64) -> io::Result<()> {
    #[cfg(unix)]
    return std::os::unix::fs::FileExt::write_all_at(file, data, offset);
    #[cfg(windows)]
    {
        let mut done = 0;
        while done < data.len() {
            match std::os::windows::fs::FileExt::seek_write(file, &data[done..], offset + done as u64)? {
                0 => return Err(io::ErrorKind::WriteZero.into()),
                n => done += n,
            }
        }
        Ok(())
    }
}
