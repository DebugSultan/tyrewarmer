//! Caches the image of a drive, to see what happens when it is changed elsewhere:
//! `image <image of the drive> <file of the cache>`. Everything is read once; before that, the
//! copies kept from the last time are compared with the drive. See `scripts/elsewhere.sh`.

use std::{
    fs::{File, OpenOptions},
    io,
    sync::Arc,
};
use tyrewarmer::{
    buf::Buf,
    cache::{Cache, Memory},
    disk::{read_at, write_at, Disk},
};

struct Image(File, u64);

impl Image {
    fn open(path: &str) -> Arc<Self> {
        let f = OpenOptions::new().read(true).write(true).open(path).unwrap();
        let len = f.metadata().unwrap().len();
        Arc::new(Self(f, len))
    }
}

impl Disk for Image {
    fn len(&self) -> u64 {
        self.1
    }
    fn read(&self, offset: u64, buf: &mut [u8]) -> io::Result<()> {
        read_at(&self.0, buf, offset)
    }
    fn write(&self, offset: u64, data: &[u8]) -> io::Result<()> {
        write_at(&self.0, data, offset)
    }
    fn flush(&self) -> io::Result<()> {
        self.0.sync_data()
    }
}

struct Never;
impl Memory for Never {
    fn failed(&self) -> bool {
        false
    }
    fn set_failed(&self, _: bool) -> io::Result<()> {
        Err(io::ErrorKind::Unsupported.into())
    }
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let (cache, start) = Cache::open(Image::open(&args[1]), Image::open(&args[2]), "image", Box::new(Never)).unwrap();
    let workers = cache.start_workers();
    let (compared, different) = cache.check().unwrap();
    println!("{start:?}, {compared} compared, {different} different");
    let mut b = Buf::new(1 << 20);
    for at in (0..cache.len()).step_by(b.len()) {
        cache.read(at, &mut b).unwrap();
        cache.settle();
    }
    cache.close().unwrap();
    workers.into_iter().for_each(|w| w.join().unwrap());
}
