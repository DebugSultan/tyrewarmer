//! Serves a disk that lives in memory, to measure the protocol alone:
//! `ram <address:port> <MiB> [delay of each read, in microseconds] [spin]`.

use std::{io, net::TcpListener, time::{Duration, Instant}};
use tyrewarmer::{
    disk::{Disk, Ram},
    iscsi::Target,
    scsi::Unit,
};

struct Slow(Ram, Duration, bool);

impl Disk for Slow {
    fn len(&self) -> u64 {
        self.0.len()
    }
    fn read(&self, offset: u64, buf: &mut [u8]) -> io::Result<()> {
        let start = Instant::now();
        if self.2 {
            while start.elapsed() < self.1 {
                std::hint::spin_loop();
            }
        } else if !self.1.is_zero() {
            std::thread::sleep(self.1);
        }
        self.0.read(offset, buf)
    }
    fn write(&self, offset: u64, data: &[u8]) -> io::Result<()> {
        self.0.write(offset, data)
    }
    fn flush(&self) -> io::Result<()> {
        Ok(())
    }
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let mb: u64 = args[2].parse().unwrap();
    let delay = Duration::from_micros(args.get(3).map_or(0, |d| d.parse().unwrap()));
    let listener = TcpListener::bind(&args[1]).unwrap();
    let unit = Unit { disk: Box::new(Slow(Ram::new(mb << 20), delay, args.get(4).is_some())), product: "RAM test".into(), serial: "RAM0001".into() };
    Target::new("iqn.2026-12.tyrewarmer:test".into(), unit, |_| true).serve(listener).unwrap();
}
