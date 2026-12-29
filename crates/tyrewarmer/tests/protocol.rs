//! Speaks raw iSCSI to the target, to check what a well behaved initiator would never do.

use std::{
    io::{self, Read, Write},
    net::{SocketAddr, TcpListener, TcpStream},
    time::Duration,
};
use tyrewarmer::{
    disk::{Disk, Ram, DAMAGED},
    iscsi::Target,
    scsi::{Reply, Unit},
};

const NAME: &str = "iqn.2026-12.tyrewarmer:test";

fn target() -> SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    std::thread::spawn(move || Target::ram(NAME, Ram::new(16 << 20)).serve(listener));
    addr
}

struct Client {
    s: TcpStream,
    sn: u32,
}

fn pdu(op: u8, flags: u8, tag: u32, sn: u32) -> [u8; 48] {
    let mut p = [0; 48];
    (p[0], p[1]) = (op, flags);
    p[16..20].copy_from_slice(&tag.to_be_bytes());
    p[24..28].copy_from_slice(&sn.to_be_bytes());
    p
}

impl Client {
    fn send(&mut self, mut p: [u8; 48], data: &[u8]) {
        p[5..8].copy_from_slice(&(data.len() as u32).to_be_bytes()[1..]);
        let _ = self.s.write_all(&[&p, data, &vec![0; data.len().next_multiple_of(4) - data.len()]].concat());
    }
    /// The next answer, or `None` if the target closed the connection.
    fn receive(&mut self) -> Option<([u8; 48], Vec<u8>)> {
        let mut p = [0; 48];
        self.s.read_exact(&mut p).ok()?;
        let len = u32::from_be_bytes([0, p[5], p[6], p[7]]) as usize;
        let mut data = vec![0; len.next_multiple_of(4)];
        self.s.read_exact(&mut data).ok()?;
        data.truncate(len);
        Some((p, data))
    }
    fn login(addr: SocketAddr, who: &str, isid: u8, extra: &str) -> (Self, u8) {
        let s = TcpStream::connect(addr).unwrap();
        s.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        let mut c = Self { s, sn: 1 };
        let mut p = pdu(0x43, 0x87, 1, 1);
        p[13] = isid;
        c.send(p, format!("InitiatorName={who}\0{extra}").replace("\\0", "\0").as_bytes());
        let status = c.receive().map_or(0xff, |(p, _)| p[36]);
        (c, status)
    }
    fn normal(addr: SocketAddr) -> Self {
        let (c, status) = Self::login(addr, "a", 1, &format!("TargetName={NAME}\\0"));
        assert_eq!(status, 0);
        c
    }
    fn command(&mut self, tag: u32, flags: u8, cdb: &[u8], expected: u32, data: &[u8]) {
        let mut p = pdu(0x01, flags, tag, self.sn);
        self.sn += 1;
        p[20..24].copy_from_slice(&expected.to_be_bytes());
        p[32..32 + cdb.len()].copy_from_slice(cdb);
        self.send(p, data);
    }
}

fn read10(sector: u32, count: u16) -> [u8; 10] {
    let (s, c) = (sector.to_be_bytes(), count.to_be_bytes());
    [0x28, 0, s[0], s[1], s[2], s[3], 0, c[0], c[1], 0]
}

#[test]
fn writes_and_reads_back() {
    let mut c = Client::normal(target());
    let data: Vec<u8> = (0..1024).map(|i| i as u8).collect();
    let mut write = read10(100, 2);
    write[0] = 0x2a;
    c.command(1, 0xa0, &write, 1024, &data);
    let (p, _) = c.receive().unwrap();
    assert_eq!((p[0], p[3]), (0x21, 0));
    c.command(2, 0xc0, &read10(100, 2), 1024, &[]);
    let (p, got) = c.receive().unwrap();
    assert_eq!((p[0], p[1] & 1, p[3]), (0x25, 1, 0));
    assert_eq!(got, data);
}

#[test]
fn a_discovery_session_cannot_reach_the_disk() {
    let (mut c, status) = Client::login(target(), "a", 1, "SessionType=Discovery\\0");
    assert_eq!(status, 0);
    c.command(1, 0xc0, &read10(0, 1), 512, &[]);
    assert!(c.receive().is_none());
}

#[test]
fn the_wrong_name_is_refused() {
    assert_eq!(Client::login(target(), "a", 1, "TargetName=iqn.other\\0").1, 2);
    assert_eq!(Client::login(target(), "a", 1, "").1, 2);
}

#[test]
fn a_second_initiator_cannot_take_over_but_the_first_can_recover() {
    let addr = target();
    let mut first = Client::normal(addr);
    assert_eq!(Client::login(addr, "b", 1, &format!("TargetName={NAME}\\0")).1, 3);
    assert_eq!(Client::login(addr, "a", 2, &format!("TargetName={NAME}\\0")).1, 3);
    first.command(1, 0x80, &[0], 0, &[]);
    assert!(first.receive().is_some());
    let mut again = Client::normal(addr);
    again.command(1, 0x80, &[0], 0, &[]);
    assert!(again.receive().is_some());
    assert!(first.receive().is_none());
}

#[test]
fn absurd_requests_do_not_allocate_or_crash() {
    let addr = target();
    let mut c = Client::normal(addr);
    // READ(16) of the whole address space, then of the whole disk in one command.
    let mut cdb = [0u8; 16];
    cdb[0] = 0x88;
    cdb[10..14].fill(0xff);
    c.command(1, 0xc0, &cdb, u32::MAX, &[]);
    assert!(c.receive().is_none(), "a transfer over the maximum ends the session");
    let mut c = Client::normal(addr);
    c.command(1, 0xc0, &cdb, 512, &[]);
    assert_eq!(c.receive().unwrap().0[3], 2);
    c.command(2, 0xc0, &read10(32767, 2), 1024, &[]);
    assert_eq!(c.receive().unwrap().0[3], 2, "beyond the end");
    c.command(3, 0xc0, &[0xff], 0, &[]);
    assert_eq!(c.receive().unwrap().0[3], 2, "unknown command");
}

#[test]
fn commands_out_of_the_window_end_the_session() {
    let mut c = Client::normal(target());
    c.sn += 5;
    c.command(1, 0x80, &[0], 0, &[]);
    assert!(c.receive().is_none());
}

#[test]
fn garbage_ends_the_session_only() {
    let addr = target();
    let mut s = TcpStream::connect(addr).unwrap();
    s.write_all(&[0xff; 4096]).unwrap();
    let mut c = Client::normal(addr);
    c.command(1, 0x80, &[0], 0, &[]);
    assert!(c.receive().is_some());
}

fn write10(sector: u32, count: u16) -> [u8; 10] {
    let mut w = read10(sector, count);
    w[0] = 0x2a;
    w
}

#[test]
fn a_tag_in_use_cannot_be_used_again() {
    let mut c = Client::normal(target());
    c.command(5, 0xa0, &write10(0, 128), 65536, &[]);
    assert_eq!(c.receive().unwrap().0[0], 0x31, "asks for the data");
    c.command(5, 0xa0, &write10(0, 128), 65536, &[]);
    assert!(c.receive().is_none());
}

#[test]
fn commands_outside_of_the_queue_are_limited() {
    let mut c = Client::normal(target());
    let mut accepted = 0;
    for tag in 0..400 {
        let mut p = pdu(0x41, 0xa0, tag, c.sn);
        p[20..24].copy_from_slice(&(4u32 << 20).to_be_bytes());
        p[32..42].copy_from_slice(&write10(0, 8192));
        c.send(p, &[]);
    }
    while c.receive().is_some() {
        accepted += 1;
    }
    assert!(accepted <= 136, "{accepted} writes of 4 MiB were accepted");
}

#[test]
fn a_full_queue_is_served_and_its_tags_can_be_reused_at_once() {
    let mut c = Client::normal(target());
    for round in 0..20u8 {
        for tag in 0..128 {
            c.command(tag, 0xa0, &write10(tag * 8, 8), 4096, &[]);
        }
        let mut done = 0;
        while done < 128 {
            let (p, _) = c.receive().expect("a well behaved initiator must not be cut off");
            let tag = u32::from_be_bytes(p[16..20].try_into().unwrap());
            if p[0] == 0x31 {
                let mut d = pdu(0x05, 0x80, tag, 0);
                d[20..24].copy_from_slice(&p[20..24]);
                c.send(d, &[round; 4096]);
            } else {
                assert_eq!((p[0], p[3]), (0x21, 0));
                done += 1;
            }
        }
    }
    // One tag over and over: its reply is on the wire before the target is done with it.
    for _ in 0..5000 {
        c.command(1, 0xc0, &read10(8, 1), 512, &[]);
        assert_eq!(c.receive().expect("tag reused after the reply").1, [19; 512]);
    }
}

#[test]
fn stopping_ends_everything() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let target = Target::ram(NAME, Ram::new(16 << 20));
    let (done, ended) = std::sync::mpsc::channel();
    {
        let target = target.clone();
        std::thread::spawn(move || {
            target.serve(listener).unwrap();
            done.send(()).unwrap();
        });
    }
    let mut c = Client::normal(addr);
    c.command(1, 0xc0, &read10(0, 1), 512, &[]);
    assert!(c.receive().is_some());
    target.stop(addr);
    ended.recv_timeout(Duration::from_secs(5)).expect("still serving after the stop");
    assert!(c.receive().is_none());
}

#[test]
fn a_disk_that_is_removed_is_not_there_any_more() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let t = Target::ram(NAME, Ram::new(1 << 20));
    let server = t.clone();
    std::thread::spawn(move || server.serve(listener));
    let mut c = Client::normal(addr);
    let luns = [0xa0, 0, 0, 0, 0, 0, 0, 0, 0, 16, 0, 0];
    c.command(1, 0xc0, &luns, 16, &[]);
    assert_eq!(c.receive().unwrap().1[..4], [0, 0, 0, 8]);
    t.remove_disk();
    c.command(2, 0xc0, &luns, 16, &[]);
    assert_eq!(c.receive().unwrap().1[..4], [0; 4]);
    c.command(3, 0xc0, &[0x12, 0, 0, 0, 36, 0], 36, &[]);
    assert_eq!(c.receive().unwrap().1[0], 0x7f);
    c.command(4, 0xc0, &read10(0, 1), 512, &[]);
    let (header, sense) = c.receive().unwrap();
    assert_eq!((header[3], sense[4] & 0xf, sense[14]), (2, 5, 0x25));
}

/// Fails in one way.
struct Broken(io::ErrorKind);
impl Disk for Broken {
    fn len(&self) -> u64 {
        1 << 20
    }
    fn read(&self, _: u64, _: &mut [u8]) -> io::Result<()> {
        Err(self.0.into())
    }
    fn write(&self, _: u64, _: &[u8]) -> io::Result<()> {
        Err(self.0.into())
    }
    fn flush(&self) -> io::Result<()> {
        Err(self.0.into())
    }
}

/// NTFS never uses again a sector that is reported as damaged.
#[test]
fn a_drive_that_is_gone_is_not_a_damaged_sector() {
    let key = |kind: io::ErrorKind, cdb: &[u8], data: &[u8]| {
        let unit = Unit::new(Box::new(Broken(kind)), String::new(), String::new());
        let mut c = [0; 16];
        c[..cdb.len()].copy_from_slice(cdb);
        match unit.execute(0, &c, data) {
            Reply::Check(key, ..) => key,
            Reply::Good(_) => 0,
        }
    };
    let verify = [0x2f, 0, 0, 0, 0, 0, 0, 0, 1, 0];
    let flush = [0x35, 0, 0, 0, 0, 0, 0, 0, 0, 0];
    let commands: [(&[u8], &[u8]); 4] = [(&read10(0, 1), &[]), (&write10(0, 1), &[0; 512]), (&verify, &[]), (&flush, &[])];
    for (cdb, data) in commands {
        assert_eq!(key(DAMAGED, cdb, data), 3, "medium error of {:#x}", cdb[0]);
        assert_eq!(key(io::ErrorKind::NotConnected, cdb, data), 4, "hardware error of {:#x}", cdb[0]);
    }
}
