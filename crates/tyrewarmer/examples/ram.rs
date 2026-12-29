//! Serves a disk that lives in memory, to measure the protocol alone: `ram <address:port> <MiB>`.

use std::net::TcpListener;
use tyrewarmer::{disk::Ram, iscsi::Target};

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let mb: u64 = args[2].parse().unwrap();
    let listener = TcpListener::bind(&args[1]).unwrap();
    Target::ram("iqn.2026-12.tyrewarmer:test", Ram::new(mb << 20)).serve(listener).unwrap();
}
