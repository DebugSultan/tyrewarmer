//! A small iSCSI target (RFC 7143): one disk, one session, one connection, error recovery level 0.

use crate::{
    buf::Buf,
    scsi::{self, Data, Reply, Unit},
};
use std::{
    collections::HashMap,
    io::{self, ErrorKind, IoSlice, Read, Write},
    net::{Shutdown, TcpListener, TcpStream},
    sync::{
        atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering::SeqCst},
        Arc, Condvar, Mutex,
    },
};

/// Commands the initiator may have outstanding.
const QUEUE: u32 = 128;
/// Commands and requests outside of the queue that may be pending besides those.
const EXTRA: usize = 8;
const WORKERS: usize = 32;
/// Largest data segment we accept in one PDU.
const MAX_SEGMENT: u32 = 1 << 20;
const MAX_BURST: u32 = 4 << 20;
/// Largest transfer of one command. More is a protocol error, not a reason to allocate memory.
/// With the limits above, a session can never hold more than about half a GiB.
pub const MAX_TRANSFER: u32 = 4 << 20;
const NO_TAG: u32 = u32::MAX;

pub struct Target {
    name: String,
    unit: Unit,
    /// Decides whether to talk to a peer at all.
    allow: Box<dyn Fn(&TcpStream) -> bool + Send + Sync>,
    session: Mutex<Option<Arc<Conn>>>,
    stopping: AtomicBool,
}

struct Task {
    conn: Arc<Conn>,
    cmd: Command,
    data: Option<Buf>,
}

#[derive(Clone, Copy)]
struct Command {
    tag: u32,
    lun: [u8; 8],
    cdb: [u8; 16],
    expected: u32,
    reads: bool,
    immediate: bool,
}

/// Name and session identifier: the same pair means the same session, being recovered.
#[derive(Clone, Default, PartialEq, Eq)]
struct Initiator {
    name: String,
    isid: [u8; 6],
}

struct Conn {
    stream: TcpStream,
    initiator: Initiator,
    /// A discovery session may only ask for the name of the target.
    discovery: bool,
    /// Negotiated: largest data segment the initiator accepts, and largest burst.
    segment: u32,
    burst: u32,
    out: Mutex<u32>, // next StatSN; also serialises the writes to the socket
    expected_cmd: AtomicU32,
    /// Highest command number allowed: grows as commands complete.
    max_cmd: AtomicU32,
    running: Mutex<HashMap<u32, Phase>>,
    changed: Condvar,
    /// Requests to abort something that are waiting for it to end.
    aborts: AtomicUsize,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Phase {
    Running,
    /// As above, but nobody wants the reply any more.
    Cancelled,
    /// Done with the disk and with the data.
    Replying,
}

fn put(pdu: &mut [u8; 48], at: usize, v: u32) {
    pdu[at..at + 4].copy_from_slice(&v.to_be_bytes());
}
fn get(pdu: &[u8; 48], at: usize) -> u32 {
    u32::from_be_bytes(pdu[at..at + 4].try_into().unwrap())
}
fn segment_len(pdu: &[u8; 48]) -> u32 {
    get(pdu, 4) & 0xff_ffff
}
fn protocol_error(what: &str) -> io::Error {
    io::Error::new(ErrorKind::InvalidData, what)
}

fn read_header(mut stream: &TcpStream) -> io::Result<[u8; 48]> {
    let mut pdu = [0; 48];
    stream.read_exact(&mut pdu)?;
    let mut extra = [0; 1020];
    stream.read_exact(&mut extra[..usize::from(pdu[4]) * 4])?;
    Ok(pdu)
}

/// Reads the data segment announced by `pdu` into `into`, and its padding.
fn read_segment(mut stream: &TcpStream, into: &mut [u8]) -> io::Result<()> {
    stream.read_exact(into)?;
    let mut pad = [0; 3];
    stream.read_exact(&mut pad[..into.len().next_multiple_of(4) - into.len()])
}

fn read_text(stream: &TcpStream, pdu: &[u8; 48]) -> io::Result<Vec<u8>> {
    let len = segment_len(pdu);
    if len > 65536 {
        return Err(protocol_error("text too long"));
    }
    let mut text = vec![0; len as usize];
    read_segment(stream, &mut text)?;
    Ok(text)
}

fn write_all(mut stream: &TcpStream, parts: &[&[u8]]) -> io::Result<()> {
    let mut slices: Vec<IoSlice> = parts.iter().filter(|p| !p.is_empty()).map(|p| IoSlice::new(p)).collect();
    let mut left = &mut slices[..];
    while !left.is_empty() {
        match stream.write_vectored(left) {
            Ok(0) => return Err(ErrorKind::WriteZero.into()),
            Ok(n) => IoSlice::advance_slices(&mut left, n),
            Err(e) if e.kind() == ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

fn pairs(text: &[u8]) -> impl Iterator<Item = (&str, &str)> {
    text.split(|b| *b == 0).filter_map(|kv| std::str::from_utf8(kv).ok()?.split_once('='))
}

impl Conn {
    /// Sends a PDU that carries a status number. `data` is padded as required.
    fn send(&self, mut pdu: [u8; 48], data: &[u8]) -> io::Result<()> {
        let mut stat = self.out.lock().unwrap();
        let len = (data.len() as u32).to_be_bytes();
        pdu[5..8].copy_from_slice(&len[1..]);
        put(&mut pdu, 24, *stat);
        *stat = stat.wrapping_add(1);
        self.stamp(&mut pdu);
        write_all(&self.stream, &[&pdu, data, &[0; 3][..data.len().next_multiple_of(4) - data.len()]])
    }

    fn stamp(&self, pdu: &mut [u8; 48]) {
        put(pdu, 28, self.expected_cmd.load(SeqCst));
        put(pdu, 32, self.max_cmd.load(SeqCst));
    }

    fn send_r2t(&self, cmd: &Command, number: u32, offset: u32, len: u32) -> io::Result<()> {
        let mut pdu = [0; 48];
        (pdu[0], pdu[1]) = (0x31, 0x80);
        pdu[8..16].copy_from_slice(&cmd.lun);
        put(&mut pdu, 16, cmd.tag);
        put(&mut pdu, 20, cmd.tag & 0x7fff_ffff);
        put(&mut pdu, 36, number);
        put(&mut pdu, 40, offset);
        put(&mut pdu, 44, len);
        let stat = self.out.lock().unwrap();
        put(&mut pdu, 24, *stat);
        self.stamp(&mut pdu);
        write_all(&self.stream, &[&pdu])
    }

    fn send_reply(&self, cmd: &Command, reply: Reply) -> io::Result<()> {
        let mut pdu = [0; 48];
        (pdu[0], pdu[1]) = (0x21, 0x80);
        put(&mut pdu, 16, cmd.tag);
        let data: &[u8] = match &reply {
            Reply::Check(key, code, qualifier) => {
                pdu[3] = 2; // CHECK CONDITION
                pdu[1] |= if cmd.expected > 0 { 0x02 } else { 0 };
                put(&mut pdu, 44, cmd.expected);
                let mut sense = [0; 20];
                (sense[1], sense[2], sense[4], sense[9]) = (18, 0x70, *key, 10);
                (sense[14], sense[15]) = (*code, *qualifier);
                return self.send(pdu, &sense);
            }
            Reply::Good(Data::None) => &[],
            Reply::Good(Data::Small(v)) => v,
            Reply::Good(Data::Large(b)) => b,
        };
        let moved = if cmd.reads { data.len() as u32 } else { scsi::write_len(&cmd.cdb).unwrap_or(0) as u32 };
        let (flag, residual) = match moved.cmp(&cmd.expected) {
            std::cmp::Ordering::Less => (0x02, cmd.expected - moved),
            std::cmp::Ordering::Equal => (0, 0),
            std::cmp::Ordering::Greater => (0x04, moved - cmd.expected),
        };
        let data = if cmd.reads { &data[..data.len().min(cmd.expected as usize)] } else { &[] };
        if data.is_empty() {
            pdu[1] |= flag;
            put(&mut pdu, 44, residual);
            return self.send(pdu, &[]);
        }
        // Data-In PDUs, the last of which also carries the status.
        let mut stat = self.out.lock().unwrap();
        let mut headers = Vec::with_capacity(data.len() / self.segment as usize + 1);
        let mut chunks = Vec::with_capacity(headers.capacity());
        let mut at = 0;
        while at < data.len() {
            let burst_left = self.burst as usize - at % self.burst as usize;
            let end = data.len().min(at + burst_left.min(self.segment as usize));
            let mut h = [0; 48];
            h[0] = 0x25;
            h[1] = if end == data.len() { 0x81 | flag } else { u8::from(end % self.burst as usize == 0) << 7 };
            h[5..8].copy_from_slice(&((end - at) as u32).to_be_bytes()[1..]);
            put(&mut h, 16, cmd.tag);
            put(&mut h, 20, NO_TAG);
            if end == data.len() {
                put(&mut h, 24, *stat);
                put(&mut h, 44, residual);
            }
            self.stamp(&mut h);
            put(&mut h, 36, headers.len() as u32);
            put(&mut h, 40, at as u32);
            headers.push(h);
            chunks.push(&data[at..end]);
            at = end;
        }
        *stat = stat.wrapping_add(1);
        let pad = [0; 3];
        let mut parts: Vec<&[u8]> = headers.iter().zip(&chunks).flat_map(|(h, c)| [&h[..], c]).collect();
        parts.push(&pad[..data.len().next_multiple_of(4) - data.len()]);
        write_all(&self.stream, &parts)
    }

    fn start(&self, tag: u32) {
        self.running.lock().unwrap().insert(tag, Phase::Running);
    }

    /// Whether one more command can be accepted. A tag is free again once its reply is received,
    /// which can be just before we take note of having sent it.
    fn admit(&self, tag: u32, incoming: &HashMap<u32, Incoming>) -> bool {
        let mut running = self.running.lock().unwrap();
        while running.get(&tag) == Some(&Phase::Replying) {
            running = self.changed.wait(running).unwrap();
        }
        let busy = running.values().filter(|p| **p != Phase::Replying).count() + incoming.len();
        !running.contains_key(&tag) && !incoming.contains_key(&tag) && busy < QUEUE as usize + EXTRA
    }

    /// Ends a command and sends its reply, unless it was aborted.
    fn finish(&self, cmd: &Command, reply: Reply) {
        let before = self.running.lock().unwrap().insert(cmd.tag, Phase::Replying);
        self.max_cmd.fetch_add(u32::from(!cmd.immediate), SeqCst);
        if before == Some(Phase::Running) && self.send_reply(cmd, reply).is_err() {
            // The reader notices and ends the session.
            let _ = self.stream.shutdown(Shutdown::Both);
        }
        self.running.lock().unwrap().remove(&cmd.tag);
        self.changed.notify_all();
    }

    /// Cancels the reply of one command, or all, and waits until they no longer touch the disk.
    fn abort(&self, tag: Option<u32>) -> bool {
        let mut running = self.running.lock().unwrap();
        let tags: Vec<u32> = running.keys().copied().filter(|t| tag.is_none_or(|x| x == *t)).collect();
        for t in &tags {
            running.entry(*t).and_modify(|p| {
                if *p == Phase::Running {
                    *p = Phase::Cancelled;
                }
            });
        }
        while tags.iter().any(|t| running.contains_key(t)) {
            running = self.changed.wait(running).unwrap();
        }
        !tags.is_empty()
    }

    fn end(&self) {
        let _ = self.stream.shutdown(Shutdown::Both);
        self.abort(None);
    }
}

struct Login {
    initiator: Initiator,
    discovery: bool,
    segment: u32,
    burst: u32,
    cmd_sn: u32,
    stat_sn: u32,
    /// Header of the final reply, sent once the session is in place.
    reply: [u8; 48],
    keys: Vec<u8>,
}

/// A write whose data is still arriving.
struct Incoming {
    cmd: Command,
    buf: Buf,
    got: u32,
    requests: u32,
}

impl Target {
    pub fn new(name: String, unit: Unit, allow: impl Fn(&TcpStream) -> bool + Send + Sync + 'static) -> Arc<Self> {
        Arc::new(Self { name, unit, allow: Box::new(allow), session: Mutex::new(None), stopping: AtomicBool::new(false) })
    }

    /// A disk that lives in memory, for tests.
    pub fn ram(name: &str, disk: crate::disk::Ram) -> Arc<Self> {
        Self::new(name.into(), Unit::new(Box::new(disk), "RAM test".into(), "RAM0001".into()), |_| true)
    }

    /// Serves until [`Target::stop`]. When it returns no command is running any more.
    pub fn serve(self: &Arc<Self>, listener: TcpListener) -> io::Result<()> {
        let (queue, tasks) = crossbeam_channel::unbounded::<Task>();
        std::thread::scope(move |scope| {
            for _ in 0..WORKERS {
                let tasks = tasks.clone();
                scope.spawn(move || {
                    for Task { conn, cmd, data } in tasks {
                        let lun = u64::from(u16::from_be_bytes([cmd.lun[0] & 0x3f, cmd.lun[1]]));
                        let reply = self.unit.execute(lun, &cmd.cdb, data.as_deref().unwrap_or(&[]));
                        drop(data);
                        conn.finish(&cmd, reply);
                    }
                });
            }
            drop(tasks);
            for stream in listener.incoming() {
                if self.stopping.load(SeqCst) {
                    break;
                }
                let Ok(stream) = stream else { continue };
                if !(self.allow)(&stream) {
                    continue;
                }
                let queue = queue.clone();
                scope.spawn(move || {
                    let _ = self.connection(stream, &queue);
                });
            }
            if let Some(conn) = self.session.lock().unwrap().take() {
                conn.end();
            }
            // The workers go on until nobody can give them work.
            drop(queue);
        });
        Ok(())
    }

    /// Lets the initiator find no disk any more, as if it had been unplugged. It has to look again
    /// to notice.
    pub fn remove_disk(&self) {
        self.unit.remove();
    }

    /// Makes [`Target::serve`] return. The caller must have detached the disk from the system.
    pub fn stop(&self, listener: std::net::SocketAddr) {
        self.stopping.store(true, SeqCst);
        let _ = TcpStream::connect(listener);
    }

    fn connection(&self, stream: TcpStream, queue: &crossbeam_channel::Sender<Task>) -> io::Result<()> {
        stream.set_nodelay(true)?;
        stream.set_read_timeout(Some(std::time::Duration::from_secs(15)))?;
        let login = self.login(&stream)?;
        stream.set_read_timeout(None)?;
        let conn = Arc::new(Conn {
            stream,
            initiator: login.initiator,
            discovery: login.discovery,
            segment: login.segment,
            burst: login.burst,
            out: Mutex::new(login.stat_sn),
            expected_cmd: AtomicU32::new(login.cmd_sn),
            max_cmd: AtomicU32::new(login.cmd_sn.wrapping_add(QUEUE - 1)),
            running: Mutex::default(),
            changed: Condvar::new(),
            aborts: AtomicUsize::new(0),
        });
        let mut reply = login.reply;
        if !login.discovery {
            let mut session = self.session.lock().unwrap();
            match session.take() {
                // Another system is using the disk: two would corrupt the file system.
                Some(old) if old.initiator != conn.initiator => {
                    *session = Some(old);
                    (reply[1], reply[36], reply[37]) = (0, 3, 2);
                    return conn.send(reply, &[]);
                }
                // The initiator is recovering a broken connection. Commands of the old one must
                // be over, or an old write could land on top of a new one.
                Some(old) => old.end(),
                None => {}
            }
            if self.stopping.load(SeqCst) {
                return Ok(());
            }
            *session = Some(conn.clone());
        }
        let result = conn.send(reply, &login.keys).and_then(|()| self.session_loop(&conn, queue));
        conn.end();
        let mut session = self.session.lock().unwrap();
        if session.as_ref().is_some_and(|s| Arc::ptr_eq(s, &conn)) {
            *session = None;
        }
        result
    }

    /// Negotiates until the full feature phase. The last reply is left to the caller.
    fn login(&self, stream: &TcpStream) -> io::Result<Login> {
        let mut l = Login { initiator: Initiator::default(), discovery: false, segment: 8192, burst: 262_144, cmd_sn: 0, stat_sn: 0, reply: [0; 48], keys: Vec::new() };
        let mut target_name = None;
        let mut first = true;
        loop {
            let pdu = read_header(stream)?;
            if pdu[0] & 0x3f != 0x03 {
                return Err(protocol_error("login expected"));
            }
            let text = read_text(stream, &pdu)?;
                        l.cmd_sn = get(&pdu, 24);
            let mut keys = Vec::new();
            let mut answer = |k: &str, v: &str| keys.extend(format!("{k}={v}\0").bytes());
            if first {
                // What the session is cannot change while it is being negotiated.
                let named = |k: &str| pairs(&text).find(|(key, _)| *key == k).map(|(_, v)| v.to_string());
                l.initiator = Initiator { name: named("InitiatorName").unwrap_or_default(), isid: pdu[8..14].try_into().unwrap() };
                l.discovery = named("SessionType").as_deref() == Some("Discovery");
                target_name = named("TargetName");
            }
            for (key, value) in pairs(&text) {
                let number = value.parse::<u32>().unwrap_or(0);
                match key {
                    "InitiatorName" | "InitiatorAlias" | "TargetName" | "SessionType" => {}
                    "AuthMethod" | "HeaderDigest" | "DataDigest" => answer(key, if value.split(',').any(|v| v == "None") { "None" } else { "Reject" }),
                    "MaxRecvDataSegmentLength" => l.segment = number.clamp(512, MAX_SEGMENT) / 512 * 512,
                    "MaxBurstLength" => {
                        l.burst = number.clamp(512, MAX_BURST) / 512 * 512;
                        answer(key, &l.burst.to_string());
                    }
                    "FirstBurstLength" => answer(key, &number.clamp(512, MAX_BURST).to_string()),
                    "InitialR2T" | "ImmediateData" | "DataPDUInOrder" | "DataSequenceInOrder" => {
                        answer(key, if key.starts_with("DataP") || key.starts_with("DataS") { "Yes" } else { value })
                    }
                    "MaxConnections" | "MaxOutstandingR2T" => answer(key, "1"),
                    "ErrorRecoveryLevel" | "DefaultTime2Retain" => answer(key, "0"),
                    "DefaultTime2Wait" => answer(key, &number.to_string()),
                    "IFMarker" | "OFMarker" => answer(key, "No"),
                    _ => answer(key, "NotUnderstood"),
                }
            }
            if first && !l.discovery {
                answer("TargetPortalGroupTag", "1");
            }
            let (transit, current, next) = (pdu[1] & 0x80 != 0, pdu[1] >> 2 & 3, pdu[1] & 3);
            if current == 1 {
                answer("MaxRecvDataSegmentLength", &MAX_SEGMENT.to_string());
            }
            let mut reply = [0; 48];
            (reply[0], reply[1]) = (0x23, pdu[1] & 0x8f);
            reply[8..16].copy_from_slice(&pdu[8..16]);
            reply[16..20].copy_from_slice(&pdu[16..20]);
            if first && !l.discovery && target_name.as_deref() != Some(&self.name) {
                (reply[1], reply[36], reply[37]) = (0, 2, 3); // not found
            } else if transit && next == 3 {
                reply[15] = 1; // session handle
                (l.reply, l.keys) = (reply, keys);
                return Ok(l);
            }
            put(&mut reply, 24, l.stat_sn);
            put(&mut reply, 28, l.cmd_sn);
            put(&mut reply, 32, l.cmd_sn);
            reply[5..8].copy_from_slice(&(keys.len() as u32).to_be_bytes()[1..]);
            l.stat_sn = l.stat_sn.wrapping_add(1);
            write_all(stream, &[&reply, &keys, &[0; 3][..keys.len().next_multiple_of(4) - keys.len()]])?;
            if reply[36] != 0 {
                return Err(protocol_error("login refused"));
            }
            first = false;
        }
    }

    fn session_loop(&self, conn: &Arc<Conn>, queue: &crossbeam_channel::Sender<Task>) -> io::Result<()> {
        let stream = &conn.stream;
        let mut incoming: HashMap<u32, Incoming> = HashMap::new();
        let submit = |cmd: Command, data: Option<Buf>| {
            conn.start(cmd.tag);
            let _ = queue.send(Task { conn: conn.clone(), cmd, data });
        };
        loop {
            let pdu = read_header(stream)?;
            let (opcode, immediate, tag, len) = (pdu[0] & 0x3f, pdu[0] & 0x40 != 0, get(&pdu, 16), segment_len(&pdu));
            if len > MAX_SEGMENT {
                return Err(protocol_error("segment too long"));
            }
            if conn.discovery && !matches!(opcode, 0x00 | 0x04 | 0x06) {
                return Err(protocol_error("not allowed in a discovery session"));
            }
            if opcode != 0x05 && !immediate {
                // On one connection commands arrive in order; more than the window is an abuse.
                let number = get(&pdu, 24);
                if number != conn.expected_cmd.load(SeqCst) || conn.max_cmd.load(SeqCst).wrapping_sub(number) >= QUEUE {
                    return Err(protocol_error("command out of the window"));
                }
                conn.expected_cmd.store(number.wrapping_add(1), SeqCst);
            }
            if opcode == 0x01 && !conn.admit(tag, &incoming) {
                return Err(protocol_error("too many commands at once, or a tag used twice"));
            }
            let mut reply = [0; 48];
            reply[1] = 0x80;
            put(&mut reply, 16, tag);
            match opcode {
                0x01 => {
                    let cmd = Command { tag, lun: pdu[8..16].try_into().unwrap(), cdb: pdu[32..48].try_into().unwrap(), expected: get(&pdu, 20), reads: pdu[1] & 0x40 != 0, immediate };
                    if cmd.expected > MAX_TRANSFER || len > cmd.expected {
                        return Err(protocol_error("transfer too long"));
                    }
                    if pdu[1] & 0x20 == 0 {
                        read_segment(stream, &mut vec![0; len as usize])?;
                        submit(cmd, None);
                        continue;
                    }
                    let mut w = Incoming { cmd, buf: Buf::any(cmd.expected as usize), got: len, requests: 0 };
                    read_segment(stream, &mut w.buf[..len as usize])?;
                    self.advance(conn, w, pdu[1] & 0x80 != 0, &mut incoming, &submit)?;
                }
                0x05 => {
                    let Some(mut w) = incoming.remove(&tag) else {
                        // Data of a command that was aborted meanwhile.
                        read_segment(stream, &mut vec![0; len as usize])?;
                        continue;
                    };
                    let at = get(&pdu, 40);
                    if at != w.got || len > w.cmd.expected - at {
                        return Err(protocol_error("data out of order"));
                    }
                    read_segment(stream, &mut w.buf[at as usize..(at + len) as usize])?;
                    w.got += len;
                    self.advance(conn, w, pdu[1] & 0x80 != 0, &mut incoming, &submit)?;
                }
                0x00 => {
                    let mut echo = vec![0; len as usize];
                    read_segment(stream, &mut echo)?;
                    if tag != NO_TAG {
                        reply[0] = 0x20;
                        put(&mut reply, 20, NO_TAG);
                        conn.max_cmd.fetch_add(u32::from(!immediate), SeqCst);
                        conn.send(reply, &echo)?;
                    }
                }
                0x02 => {
                    reply[0] = 0x22;
                    let one = (pdu[1] & 0x7f == 1).then(|| get(&pdu, 20));
                    let (mut dropped, mut numbered) = (false, u32::from(!immediate));
                    incoming.retain(|t, w| {
                        let keep = one.is_some_and(|x| x != *t);
                        dropped |= !keep;
                        numbered += u32::from(!keep && !w.cmd.immediate);
                        keep
                    });
                    conn.max_cmd.fetch_add(numbered, SeqCst);
                    if conn.aborts.fetch_add(1, SeqCst) >= EXTRA {
                        return Err(protocol_error("too many requests to abort"));
                    }
                    // Waiting for the disk must not stop the connection.
                    let conn = conn.clone();
                    std::thread::spawn(move || {
                        let found = conn.abort(one) || dropped;
                        reply[2] = u8::from(one.is_some() && !found);
                        let _ = conn.send(reply, &[]);
                        conn.aborts.fetch_sub(1, SeqCst);
                    });
                }
                0x04 => {
                    let text = read_text(stream, &pdu)?;
                    reply[0] = 0x24;
                    put(&mut reply, 20, NO_TAG);
                    conn.max_cmd.fetch_add(u32::from(!immediate), SeqCst);
                    let mut answer = String::new();
                    if pairs(&text).any(|(k, _)| k == "SendTargets") {
                        answer = format!("TargetName={}\0TargetAddress={},1\0", self.name, stream.local_addr()?);
                    }
                    conn.send(reply, answer.as_bytes())?;
                }
                0x06 => {
                    conn.abort(None);
                    reply[0] = 0x26;
                    conn.send(reply, &[])?;
                    return Ok(());
                }
                _ => return Err(protocol_error("unknown request")),
            }
        }
    }

    /// Runs a write if its data is complete, or asks for more once the current burst is over.
    fn advance(&self, conn: &Conn, mut w: Incoming, burst_over: bool, incoming: &mut HashMap<u32, Incoming>, submit: &impl Fn(Command, Option<Buf>)) -> io::Result<()> {
        if w.got == w.cmd.expected {
            submit(w.cmd, Some(w.buf));
            return Ok(());
        }
        if burst_over {
            conn.send_r2t(&w.cmd, w.requests, w.got, (w.cmd.expected - w.got).min(conn.burst))?;
            w.requests += 1;
        }
        incoming.insert(w.cmd.tag, w);
        Ok(())
    }
}
