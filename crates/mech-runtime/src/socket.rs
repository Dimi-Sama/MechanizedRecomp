//! The sockets of the console, on those of the computer. This half knows nothing of the guest's memory; `hle/net.rs` is
//! the other one.
//!
//! Sockets of the computer never block here. A guest's call that blocks waits in `poll`, in slices, so that
//! `sys_net_abort_socket` and `socketclose` can end it from another thread.
//!
//! The console has a kind of UDP socket of its own for players among each other. All of them share one UDP port of the
//! console, and are told apart by a second number, the virtual port. On the wire, each packet starts with six bytes for
//! it: to, from, and what it is, each with 16 bits, little-endian. **Not yet compared with packets of RPCS3.**

use socket2::{Domain, Protocol, SockAddr, Socket, Type};
use std::collections::{HashMap, VecDeque};
use std::io;
use std::mem::MaybeUninit;
use std::net::{Ipv4Addr, SocketAddrV4, UdpSocket};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering::SeqCst};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

/// The console's error numbers, which are those of BSD.
pub mod errno {
    pub const EINTR: u32 = 4;
    pub const EBADF: u32 = 9;
    pub const EFAULT: u32 = 14;
    pub const EINVAL: u32 = 22;
    pub const EMFILE: u32 = 24;
    pub const EAGAIN: u32 = 35;
    pub const EINPROGRESS: u32 = 36;
    pub const EDESTADDRREQ: u32 = 39;
    pub const ENOPROTOOPT: u32 = 42;
    pub const EPROTONOSUPPORT: u32 = 43;
    pub const EOPNOTSUPP: u32 = 45;
    pub const EAFNOSUPPORT: u32 = 47;
    pub const EADDRINUSE: u32 = 48;
    pub const ENETDOWN: u32 = 50;
    pub const ECONNRESET: u32 = 54;
    pub const ENOBUFS: u32 = 55;
}
use errno::*;
pub type R<T> = Result<T, u32>;

pub const IN: u16 = 1;
pub const OUT: u16 = 4;
pub const ERR: u16 = 8;
pub const HUP: u16 = 0x10;
pub const NVAL: u16 = 0x20;

/// Bits of `recv` and `send`.
pub const PEEK: u32 = 2;
pub const WAIT_ALL: u32 = 0x40;
pub const DO_NOT_WAIT: u32 = 0x80;

#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Address {
    pub ip: Ipv4Addr,
    pub port: u16,
    /// Only for sockets between players.
    pub virtual_port: u16,
}
impl Address {
    fn host(self) -> SockAddr {
        SocketAddrV4::new(self.ip, self.port).into()
    }
    fn of(a: &SockAddr) -> Address {
        let v4 = a.as_socket_ipv4();
        Address { ip: v4.map_or(Ipv4Addr::UNSPECIFIED, |a| *a.ip()), port: v4.map_or(0, |a| a.port()), virtual_port: 0 }
    }
}

/// An error of the computer as the console's number.
fn number(e: &io::Error) -> u32 {
    let raw = e.raw_os_error().unwrap_or(0);
    // Windows took the numbers of BSD and added 10000.
    #[cfg(windows)]
    let n = raw - 10000;
    #[cfg(target_os = "linux")]
    let n = match raw {
        libc::EAGAIN => 35,
        libc::EINPROGRESS => 36,
        libc::EALREADY => 37,
        libc::ENOTSOCK => 38,
        libc::EDESTADDRREQ => 39,
        libc::EMSGSIZE => 40,
        libc::EPROTOTYPE => 41,
        libc::ENOPROTOOPT => 42,
        libc::EPROTONOSUPPORT => 43,
        libc::EOPNOTSUPP => 45,
        libc::EAFNOSUPPORT => 47,
        libc::EADDRINUSE => 48,
        libc::EADDRNOTAVAIL => 49,
        libc::ENETDOWN => 50,
        libc::ENETUNREACH => 51,
        libc::ECONNABORTED => 53,
        libc::ECONNRESET => 54,
        libc::ENOBUFS => 55,
        libc::EISCONN => 56,
        libc::ENOTCONN => 57,
        libc::ESHUTDOWN => 58,
        libc::ETIMEDOUT => 60,
        libc::ECONNREFUSED => 61,
        libc::EHOSTDOWN => 64,
        libc::EHOSTUNREACH => 65,
        // Those below are the same everywhere.
        n if n < 35 => n,
        _ => 0,
    };
    #[cfg(not(any(windows, target_os = "linux")))]
    let n = raw;
    if (1..=65).contains(&n) {
        n as u32
    } else {
        eprintln!("note: a network error without a number of the console: {e}");
        EINVAL
    }
}
fn host<T>(r: io::Result<T>) -> R<T> {
    r.map_err(|e| number(&e))
}

/// One UDP port of the computer that sockets between players share. It stays open until the program ends, because the
/// program may want it again at once, and asks for a single one.
struct Port {
    number: u16,
    udp: UdpSocket,
    /// What came for each virtual port in use.
    came: Mutex<HashMap<u16, VecDeque<(Address, Vec<u8>)>>>,
}
/// Packets that wait for a virtual port. More are thrown away, as the network does.
const MOST_WAITING: usize = 1024;
const HEADER: usize = 6;
const IS_PACKET: u16 = 1;

static PORTS: Mutex<Vec<Arc<Port>>> = Mutex::new(Vec::new());

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap()
}

impl Port {
    fn get(number: u16) -> R<Arc<Port>> {
        let mut all = lock(&PORTS);
        if let Some(p) = all.iter().find(|p| p.number == number) {
            return Ok(p.clone());
        }
        let udp = host(UdpSocket::bind((Ipv4Addr::UNSPECIFIED, number)))?;
        let number = host(udp.local_addr())?.port();
        let port = Arc::new(Port { number, udp, came: Mutex::default() });
        let reads = port.clone();
        let run = move || {
            let mut data = vec![0; 65536];
            loop {
                match reads.udp.recv_from(&mut data) {
                    Ok((n, std::net::SocketAddr::V4(from))) => reads.sort(from, &data[..n]),
                    Ok(_) => {}
                    // Nothing came, or (Windows) an earlier packet of ours found nobody.
                    Err(e) if matches!(number_of(&e), EAGAIN | EINTR | ECONNRESET) => {}
                    Err(e) if matches!(e.kind(), io::ErrorKind::TimedOut | io::ErrorKind::ConnectionReset) => {}
                    Err(e) => {
                        eprintln!("note: receiving from other players: {e}");
                        std::thread::sleep(Duration::from_millis(100));
                    }
                }
            }
        };
        std::thread::Builder::new().name("players".into()).spawn(run).map_err(|_| ENOBUFS)?;
        all.push(port.clone());
        Ok(port)
    }

    fn sort(&self, from: SocketAddrV4, data: &[u8]) {
        let word = |n: usize| data.get(n..n + 2).map(|b| u16::from_le_bytes([b[0], b[1]]));
        let (Some(to), Some(virtual_port), Some(what)) = (word(0), word(2), word(4)) else { return };
        if to == 0 {
            crate::once!("packets to find other players came, which are not handled yet");
            return;
        }
        if what != IS_PACKET {
            crate::once!("packets between players of an unknown kind came");
            return;
        }
        if let Some(queue) = lock(&self.came).get_mut(&to)
            && queue.len() < MOST_WAITING
        {
            queue.push_back((Address { ip: *from.ip(), port: from.port(), virtual_port }, data[HEADER..].to_vec()));
        }
        changed();
    }
}
fn number_of(e: &io::Error) -> u32 {
    if e.raw_os_error().is_some() { number(e) } else { 0 }
}

/// A socket between players once it has its virtual port, which it gives back at the end.
struct Place {
    port: Arc<Port>,
    virtual_port: u16,
}
impl Drop for Place {
    fn drop(&mut self) {
        lock(&self.port.came).remove(&self.virtual_port);
    }
}

enum Kind {
    Host(Socket),
    Players(Mutex<Option<Arc<Place>>>),
}
pub struct Sock {
    kind: Kind,
    stream: bool,
    does_not_block: AtomicBool,
    broadcast: AtomicBool,
    /// Goes up when calls that wait for this socket have to end.
    aborted: AtomicU32,
    /// Its number is gone. Who still has it must not begin to wait.
    closed: AtomicBool,
    /// Milliseconds, 0 for no limit: receiving and sending.
    limits: [AtomicU32; 2],
}

/// The program puts them in sets of 1024 bits, so the numbers must be below that.
const FIRST: i32 = 64;
const LAST: i32 = 1023;
static OPEN: Mutex<Option<HashMap<i32, Arc<Sock>>>> = Mutex::new(None);

fn add(s: Sock) -> R<i32> {
    let mut open = lock(&OPEN);
    let open = open.get_or_insert_default();
    let n = (FIRST..=LAST).find(|n| !open.contains_key(n)).ok_or(EMFILE)?;
    open.insert(n, Arc::new(s));
    Ok(n)
}
pub fn get(n: i32) -> R<Arc<Sock>> {
    lock(&OPEN).as_ref().and_then(|o| o.get(&n)).cloned().ok_or(EBADF)
}

/// Counts changes that are not the computer's: packets sorted into virtual ports, and aborted calls.
static CHANGES: (Mutex<u32>, Condvar) = (Mutex::new(0), Condvar::new());
fn changed() {
    *lock(&CHANGES.0) += 1;
    CHANGES.1.notify_all();
}

const STREAM: i32 = 1;
const PACKETS: i32 = 2;
const PLAYERS_PACKETS: i32 = 6;

pub fn open(family: i32, kind: i32, protocol: i32) -> R<i32> {
    if family != 2 {
        return Err(EAFNOSUPPORT);
    }
    let of = |kind: Kind, stream: bool| Sock {
        kind,
        stream,
        does_not_block: false.into(),
        broadcast: false.into(),
        aborted: 0.into(),
        closed: false.into(),
        limits: [0.into(), 0.into()],
    };
    let computer = |t: Type, p: Protocol| -> R<Kind> {
        let s = host(Socket::new(Domain::IPV4, t, Some(p)))?;
        host(s.set_nonblocking(true))?;
        Ok(Kind::Host(s))
    };
    match (kind, protocol) {
        (STREAM, 0 | 6) => add(of(computer(Type::STREAM, Protocol::TCP)?, true)),
        (PACKETS, 0 | 17) => add(of(computer(Type::DGRAM, Protocol::UDP)?, false)),
        (PLAYERS_PACKETS, 0) => add(of(Kind::Players(Mutex::default()), false)),
        _ => {
            eprintln!("note: a socket of kind {kind}, protocol {protocol}, is not supported");
            Err(EPROTONOSUPPORT)
        }
    }
}

pub fn close(n: i32) -> R<()> {
    let s = lock(&OPEN).as_mut().and_then(|o| o.remove(&n)).ok_or(EBADF)?;
    s.closed.store(true, SeqCst);
    s.abort();
    Ok(())
}

impl Sock {
    pub fn is_players(&self) -> bool {
        matches!(self.kind, Kind::Players(_))
    }
    pub fn abort(&self) {
        self.aborted.fetch_add(1, SeqCst);
        changed();
    }
    fn computer(&self) -> R<&Socket> {
        match &self.kind {
            Kind::Host(s) => Ok(s),
            Kind::Players(_) => Err(EOPNOTSUPP),
        }
    }
    fn place(place: &Mutex<Option<Arc<Place>>>) -> R<Arc<Place>> {
        lock(place).clone().ok_or(EINVAL)
    }

    /// Waits until something of `events` is so. `Err(EAGAIN)` if the call does not wait or its time is over.
    /// `before` is what `aborted` was when the call began.
    fn wait(self: &Arc<Sock>, events: u16, flags: u32, limit: usize, before: u32) -> R<()> {
        if self.does_not_block.load(SeqCst) || flags & DO_NOT_WAIT != 0 {
            return Err(EAGAIN);
        }
        let time = match self.limits[limit].load(SeqCst) {
            0 => None,
            ms => Some(Duration::from_millis(ms.into())),
        };
        match poll_since(&[(Some(self.clone()), events)], time, before)?[0] {
            0 => Err(EAGAIN),
            _ => Ok(()),
        }
    }
    /// Does it, and again after waiting, until it does not say "not now".
    fn again<T>(self: &Arc<Sock>, events: u16, flags: u32, limit: usize, f: impl Fn() -> R<T>) -> R<T> {
        let before = self.aborted.load(SeqCst);
        loop {
            match f() {
                Err(EAGAIN) => self.wait(events, flags, limit, before)?,
                r => return r,
            }
        }
    }

    pub fn bind(&self, a: Address) -> R<()> {
        match &self.kind {
            Kind::Host(s) => host(s.bind(&a.host())),
            Kind::Players(place) => {
                let mut place = lock(place);
                if place.is_some() || a.virtual_port == 0 {
                    return Err(EINVAL);
                }
                let port = Port::get(a.port)?;
                {
                    let mut came = lock(&port.came);
                    if came.contains_key(&a.virtual_port) {
                        return Err(EADDRINUSE);
                    }
                    came.insert(a.virtual_port, VecDeque::new());
                }
                *place = Some(Arc::new(Place { port, virtual_port: a.virtual_port }));
                Ok(())
            }
        }
    }
    pub fn listen(&self, waiting: i32) -> R<()> {
        host(self.computer()?.listen(waiting))
    }
    pub fn accept(self: &Arc<Sock>) -> R<(i32, Address)> {
        let s = self.computer()?;
        let (new, from) = self.again(IN, 0, 0, || host(s.accept()))?;
        host(new.set_nonblocking(true))?;
        // It takes over what was set for the one that listens.
        let new = Sock {
            kind: Kind::Host(new),
            stream: true,
            does_not_block: self.does_not_block.load(SeqCst).into(),
            broadcast: false.into(),
            aborted: 0.into(),
            closed: false.into(),
            limits: [0, 1].map(|n| self.limits[n].load(SeqCst).into()),
        };
        Ok((add(new)?, Address::of(&from)))
    }
    pub fn connect(self: &Arc<Sock>, a: Address) -> R<()> {
        let before = self.aborted.load(SeqCst);
        let s = self.computer()?;
        match host(s.connect(&a.host())) {
            // Windows says the first, all others the second.
            Err(EAGAIN | EINPROGRESS) if self.stream => {}
            r => return r,
        }
        match self.wait(OUT, 0, 1, before) {
            // This one goes on by itself.
            Err(EAGAIN) => Err(EINPROGRESS),
            Err(e) => Err(e),
            Ok(()) => host(s.take_error())?.map_or(Ok(()), |e| Err(number(&e))),
        }
    }
    pub fn shutdown(&self, how: i32) -> R<()> {
        let how = match how {
            0 => std::net::Shutdown::Read,
            1 => std::net::Shutdown::Write,
            2 => std::net::Shutdown::Both,
            _ => return Err(EINVAL),
        };
        host(self.computer()?.shutdown(how))
    }
    pub fn local(&self) -> R<Address> {
        match &self.kind {
            // Windows does not say it before the socket has one.
            Kind::Host(s) => Ok(s
                .local_addr()
                .map_or(Address { ip: Ipv4Addr::UNSPECIFIED, port: 0, virtual_port: 0 }, |a| Address::of(&a))),
            Kind::Players(place) => {
                let p = lock(place).clone();
                let (port, virtual_port) = p.map_or((0, 0), |p| (p.port.number, p.virtual_port));
                Ok(Address { ip: Ipv4Addr::UNSPECIFIED, port, virtual_port })
            }
        }
    }
    pub fn peer(&self) -> R<Address> {
        host(self.computer()?.peer_addr()).map(|a| Address::of(&a))
    }

    pub fn send(self: &Arc<Sock>, data: &[u8], flags: u32, to: Option<Address>) -> R<usize> {
        match &self.kind {
            Kind::Players(place) => {
                let place = Sock::place(place)?;
                let to = to.ok_or(EDESTADDRREQ)?;
                let mut all = Vec::with_capacity(HEADER + data.len());
                for word in [to.virtual_port, place.virtual_port, IS_PACKET] {
                    all.extend(word.to_le_bytes());
                }
                all.extend(data);
                match host(place.port.udp.send_to(&all, SocketAddrV4::new(to.ip, to.port))) {
                    // An earlier packet found nobody. This one was not sent, which UDP allows.
                    Ok(_) | Err(ECONNRESET) => Ok(data.len()),
                    Err(e) => Err(e),
                }
            }
            Kind::Host(s) if self.stream => {
                let mut sent = 0;
                loop {
                    match self.again(OUT, flags, 1, || host(s.send(&data[sent..]))) {
                        Ok(n) => sent += n,
                        // What has gone out already counts.
                        Err(_) if sent > 0 => return Ok(sent),
                        Err(e) => return Err(e),
                    }
                    if sent == data.len() {
                        return Ok(sent);
                    }
                }
            }
            Kind::Host(s) => self.again(OUT, flags, 1, || {
                host(match to {
                    Some(to) => s.send_to(data, &to.host()),
                    None => s.send(data),
                })
            }),
        }
    }

    /// Returns how much was written to `data`, and who sent it.
    pub fn receive(self: &Arc<Sock>, data: &mut [u8], flags: u32) -> R<(usize, Address)> {
        let peek = flags & PEEK != 0;
        let s = match &self.kind {
            Kind::Players(place) => {
                let place = Sock::place(place)?;
                let (from, packet) = self.again(IN, flags, 0, || {
                    let mut came = lock(&place.port.came);
                    let queue = came.get_mut(&place.virtual_port).ok_or(EBADF)?;
                    if peek { queue.front().cloned() } else { queue.pop_front() }.ok_or(EAGAIN)
                })?;
                let n = packet.len().min(data.len());
                data[..n].copy_from_slice(&packet[..n]);
                return Ok((n, from));
            }
            Kind::Host(s) => s,
        };
        // The largest packet there is: Windows calls it an error if one does not fit, the console cuts it.
        let room = if self.stream { data.len() } else { 65536 };
        let mut read = 0;
        loop {
            let once = || loop {
                let r = host(filled(room - read, |to| if peek { s.peek_from(to) } else { s.recv_from(to) }));
                // For packets, this only says (on Windows) that an earlier one of ours found nobody.
                if self.stream || r.as_ref().err() != Some(&ECONNRESET) {
                    return r;
                }
            };
            let (part, from) = match self.again(IN, flags, 0, once) {
                Ok(p) => p,
                // What was read already counts.
                Err(_) if read > 0 => return Ok((read, self.peer()?)),
                Err(e) => return Err(e),
            };
            let n = part.len().min(data.len() - read);
            data[read..read + n].copy_from_slice(&part[..n]);
            read += n;
            if n == 0 || read == data.len() || peek || !self.stream || flags & WAIT_ALL == 0 {
                return Ok((read, Address::of(&from)));
            }
        }
    }

    /// Settings. The levels and numbers are the console's.
    pub fn set(&self, level: i32, option: i32, value: Value) -> R<()> {
        let n = value.0;
        match (level, option) {
            (SOCKET, DOES_NOT_BLOCK) => self.does_not_block.store(n != 0, SeqCst),
            (SOCKET, RECEIVE_LIMIT) => self.limits[0].store(n, SeqCst),
            (SOCKET, SEND_LIMIT) => self.limits[1].store(n, SeqCst),
            (SOCKET, BROADCAST) => {
                self.broadcast.store(n != 0, SeqCst);
                if let Kind::Host(s) = &self.kind {
                    host(s.set_broadcast(n != 0))?;
                }
            }
            // On Windows this would let two programs have the same port, and what it does on the console is always so.
            (SOCKET, REUSE_ADDRESS) =>
            {
                #[cfg(not(windows))]
                if let Kind::Host(s) = &self.kind {
                    host(s.set_reuse_address(n != 0))?;
                }
            }
            (SOCKET, KEEP_ALIVE) => host(self.computer()?.set_keepalive(n != 0))?,
            // The port for players is shared, and has what the computer gives.
            (SOCKET, SEND_BUFFER | RECEIVE_BUFFER) if self.is_players() => {}
            (SOCKET, SEND_BUFFER) => host(self.computer()?.set_send_buffer_size(n as usize))?,
            (SOCKET, RECEIVE_BUFFER) => host(self.computer()?.set_recv_buffer_size(n as usize))?,
            (TCP, NO_DELAY) => host(self.computer()?.set_tcp_nodelay(n != 0))?,
            _ => return Err(unknown(level, option)),
        }
        Ok(())
    }
    pub fn option(&self, level: i32, option: i32) -> R<Value> {
        let bool = |b: &AtomicBool| b.load(SeqCst) as u32;
        let n = match (level, option) {
            (SOCKET, DOES_NOT_BLOCK) => bool(&self.does_not_block),
            (SOCKET, BROADCAST) => bool(&self.broadcast),
            (SOCKET, RECEIVE_LIMIT) => self.limits[0].load(SeqCst),
            (SOCKET, SEND_LIMIT) => self.limits[1].load(SeqCst),
            (SOCKET, KIND) => match self.kind {
                Kind::Host(_) if self.stream => STREAM as u32,
                Kind::Host(_) => PACKETS as u32,
                Kind::Players(_) => PLAYERS_PACKETS as u32,
            },
            (SOCKET, ERROR) => match &self.kind {
                Kind::Host(s) => host(s.take_error())?.map_or(0, |e| number(&e)),
                Kind::Players(_) => 0,
            },
            (SOCKET, SEND_BUFFER | RECEIVE_BUFFER) if self.is_players() => 65536,
            (SOCKET, SEND_BUFFER) => host(self.computer()?.send_buffer_size())? as u32,
            (SOCKET, RECEIVE_BUFFER) => host(self.computer()?.recv_buffer_size())? as u32,
            (TCP, NO_DELAY) => host(self.computer()?.tcp_nodelay())? as u32,
            _ => return Err(unknown(level, option)),
        };
        Ok(Value(n))
    }
}
fn unknown(level: i32, option: i32) -> u32 {
    eprintln!("note: the option {option:#x} of sockets, level {level:#x}, is not supported");
    ENOPROTOOPT
}

/// A number, or a time in milliseconds.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Value(pub u32);
pub const SOCKET: i32 = 0xffff;
const TCP: i32 = 6;
const NO_DELAY: i32 = 1;
const REUSE_ADDRESS: i32 = 4;
const KEEP_ALIVE: i32 = 8;
const BROADCAST: i32 = 0x20;
const SEND_BUFFER: i32 = 0x1001;
const RECEIVE_BUFFER: i32 = 0x1002;
pub const SEND_LIMIT: i32 = 0x1005;
pub const RECEIVE_LIMIT: i32 = 0x1006;
const ERROR: i32 = 0x1007;
const KIND: i32 = 0x1008;
const DOES_NOT_BLOCK: i32 = 0x1100;

/// Lets `f` fill a new buffer, and returns the part that it filled.
fn filled<A>(room: usize, f: impl Fn(&mut [MaybeUninit<u8>]) -> io::Result<(usize, A)>) -> io::Result<(Vec<u8>, A)> {
    let mut data = Vec::with_capacity(room);
    let (n, a) = f(&mut data.spare_capacity_mut()[..room])?;
    assert!(n <= room);
    // SAFETY: `f` is one of the receiving functions of `socket2`, which say that the first `n` bytes are written. They
    // are inside the capacity, as checked.
    unsafe { data.set_len(n) };
    Ok((data, a))
}

/// How long a wait in the computer's `poll` is at most, before it looks whether the call was aborted.
const SLICE: Duration = Duration::from_millis(20);

/// Waits until something that is asked for is so, or the time is over. `None` among the sockets are numbers that no
/// socket has. Returns what is so for each.
pub fn poll(all: &[(Option<Arc<Sock>>, u16)], time: Option<Duration>) -> R<Vec<u16>> {
    poll_since(all, time, aborted(all))
}
fn aborted(all: &[(Option<Arc<Sock>>, u16)]) -> u32 {
    all.iter().flat_map(|(s, _)| s).fold(0, |n, s| n.wrapping_add(s.aborted.load(SeqCst)))
}
/// The same for a call that looked before it waits: `before` is what [`aborted`] was then. An end in between counts.
fn poll_since(all: &[(Option<Arc<Sock>>, u16)], time: Option<Duration>, before: u32) -> R<Vec<u16>> {
    let end = time.map(|t| Instant::now() + t);
    let computers = all.iter().flat_map(|(s, _)| s).filter(|s| !s.is_players()).count();
    let players = all.iter().flat_map(|(s, _)| s).filter(|s| s.is_players()).count();
    loop {
        // Before looking, so that nothing that comes afterwards is missed.
        let seen = *lock(&CHANGES.0);
        let left = end.map_or(SLICE, |e| e.saturating_duration_since(Instant::now())).min(SLICE);
        // The computer can only wait for its own sockets.
        let wait = if players == 0 { left } else { Duration::ZERO };
        let mut result = vec![0; all.len()];
        for (r, (s, events)) in result.iter_mut().zip(all) {
            match s.as_ref().map(|s| &s.kind) {
                None => *r = NVAL,
                Some(Kind::Players(place)) => {
                    let came = lock(place)
                        .as_ref()
                        .is_some_and(|p| lock(&p.port.came).get(&p.virtual_port).is_some_and(|q| !q.is_empty()));
                    *r = events & (OUT | if came { IN } else { 0 });
                }
                Some(Kind::Host(_)) => {}
            }
        }
        let found = result.iter().any(|r| *r != 0);
        if computers > 0 {
            computer_poll(all, &mut result, if found { Duration::ZERO } else { wait })?;
        }
        if result.iter().any(|r| *r != 0) {
            return Ok(result);
        }
        if aborted(all) != before || all.iter().flat_map(|(s, _)| s).any(|s| s.closed.load(SeqCst)) {
            return Err(EINTR);
        }
        if end.is_some_and(|e| Instant::now() >= e) {
            return Ok(result);
        }
        if computers == 0 || players > 0 {
            // With both kinds, the computer's are looked at each millisecond.
            let most = if computers > 0 { left.min(Duration::from_millis(1)) } else { left };
            let guard = lock(&CHANGES.0);
            drop(CHANGES.1.wait_timeout_while(guard, most, |n| *n == seen).unwrap());
        }
    }
}

#[cfg(windows)]
use windows_sys::Win32::Networking::WinSock as os;
#[cfg(unix)]
mod os {
    pub use libc::{POLLERR, POLLHUP, POLLIN, POLLNVAL, POLLOUT, pollfd as WSAPOLLFD};
}
fn computer_poll(all: &[(Option<Arc<Sock>>, u16)], result: &mut [u16], wait: Duration) -> R<()> {
    let mut list = Vec::new();
    let mut places = Vec::new();
    for (n, (s, events)) in all.iter().enumerate() {
        let Some(Kind::Host(s)) = s.as_ref().map(|s| &s.kind) else { continue };
        let mut e = 0;
        for (theirs, ours) in [(IN, os::POLLIN), (OUT, os::POLLOUT)] {
            e |= if events & theirs != 0 { ours } else { 0 };
        }
        #[cfg(windows)]
        let fd = std::os::windows::io::AsRawSocket::as_raw_socket(s) as usize;
        #[cfg(unix)]
        let fd = std::os::fd::AsRawFd::as_raw_fd(s);
        list.push(os::WSAPOLLFD { fd, events: e, revents: 0 });
        places.push(n);
    }
    // Up, so that the last part of a millisecond is not spent looking again and again.
    let ms = wait.as_micros().div_ceil(1000) as i32;
    // SAFETY: the pointer and the count are those of `list`. The sockets stay open during the call, because `all` holds them.
    #[cfg(windows)]
    let n = unsafe { os::WSAPoll(list.as_mut_ptr(), list.len() as u32, ms) };
    // SAFETY: as above.
    #[cfg(unix)]
    let n = unsafe { libc::poll(list.as_mut_ptr(), list.len() as _, ms) };
    if n < 0 {
        return match number(&io::Error::last_os_error()) {
            // A signal, not an abort: the caller looks again.
            EINTR => Ok(()),
            e => Err(e),
        };
    }
    for (n, f) in places.into_iter().zip(&list) {
        let of = [(os::POLLIN, IN), (os::POLLOUT, OUT), (os::POLLERR, ERR), (os::POLLHUP, HUP), (os::POLLNVAL, NVAL)];
        result[n] = of.iter().filter(|(ours, _)| f.revents & ours != 0).fold(0, |r, (_, theirs)| r | theirs);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    const HOME: Ipv4Addr = Ipv4Addr::LOCALHOST;
    fn at(port: u16, virtual_port: u16) -> Address {
        Address { ip: HOME, port, virtual_port }
    }
    fn new(kind: i32) -> (i32, Arc<Sock>) {
        let n = open(2, kind, 0).unwrap();
        (n, get(n).unwrap())
    }

    #[test]
    fn a_connection() {
        let (n, server) = new(STREAM);
        server.bind(at(0, 0)).unwrap();
        server.listen(1).unwrap();
        let port = server.local().unwrap().port;
        let there = std::thread::spawn(move || {
            let (n, _) = server.accept().unwrap();
            let s = get(n).unwrap();
            let mut data = [0; 200_000];
            assert_eq!(s.receive(&mut data, WAIT_ALL).unwrap().0, 200_000);
            assert!(data.iter().enumerate().all(|(n, b)| *b == n as u8));
            s.send(b"done", 0, None).unwrap();
            close(n).unwrap();
        });
        let (m, client) = new(STREAM);
        // As the game does it: without blocking, and `poll` says when.
        client.set(SOCKET, DOES_NOT_BLOCK, Value(1)).unwrap();
        assert_eq!(client.connect(at(port, 0)), Err(EINPROGRESS));
        assert_eq!(poll(&[(Some(client.clone()), OUT)], None).unwrap()[0] & (OUT | ERR), OUT);
        assert_eq!(client.option(SOCKET, ERROR), Ok(Value(0)));
        assert_eq!(client.peer().unwrap().port, port);
        assert_eq!(client.receive(&mut [0; 4], 0), Err(EAGAIN));
        client.set(SOCKET, DOES_NOT_BLOCK, Value(0)).unwrap();
        let data: Vec<u8> = (0..200_000).map(|n| n as u8).collect();
        assert_eq!(client.send(&data, 0, None), Ok(200_000));
        let mut answer = [0; 9];
        assert_eq!(client.receive(&mut answer, 0).unwrap().0, 4);
        assert_eq!(&answer[..4], b"done");
        // The end of the connection.
        assert_eq!(client.receive(&mut answer, 0).unwrap().0, 0);
        there.join().unwrap();
        close(n).unwrap();
        close(m).unwrap();
        assert_eq!(close(m), Err(EBADF));
    }

    #[test]
    fn nobody_listens() {
        // A port that was free a moment ago.
        let port = std::net::TcpListener::bind((HOME, 0)).unwrap().local_addr().unwrap().port();
        let (n, s) = new(STREAM);
        assert_eq!(s.connect(at(port, 0)), Err(61));
        close(n).unwrap();
    }

    #[test]
    fn packets() {
        let ((n, a), (m, b)) = (new(PACKETS), new(PACKETS));
        for s in [&a, &b] {
            s.bind(at(0, 0)).unwrap();
        }
        let (to, from) = (b.local().unwrap(), a.local().unwrap());
        assert_eq!(a.send(b"a long one", 0, Some(to)), Ok(10));
        let mut data = [0; 6];
        assert_eq!(b.receive(&mut data, PEEK), Ok((6, from)));
        // It is cut, and the rest is gone.
        assert_eq!(b.receive(&mut data, 0), Ok((6, from)));
        assert_eq!(&data, b"a long");
        assert_eq!(b.receive(&mut data, DO_NOT_WAIT), Err(EAGAIN));
        b.set(SOCKET, RECEIVE_LIMIT, Value(30)).unwrap();
        let start = Instant::now();
        assert_eq!(b.receive(&mut data, 0), Err(EAGAIN));
        assert!(start.elapsed() >= Duration::from_millis(29));
        close(n).unwrap();
        close(m).unwrap();
    }

    #[test]
    fn players_share_a_port() {
        let port = UdpSocket::bind((HOME, 0)).unwrap().local_addr().unwrap().port();
        let ((n, a), (m, b), (k, c)) = (new(PLAYERS_PACKETS), new(PLAYERS_PACKETS), new(PLAYERS_PACKETS));
        a.bind(at(port, 1)).unwrap();
        b.bind(at(port, 2)).unwrap();
        assert_eq!(c.bind(at(port, 2)), Err(EADDRINUSE));
        assert_eq!(a.local().unwrap(), Address { ip: Ipv4Addr::UNSPECIFIED, port, virtual_port: 1 });
        let other = std::thread::spawn({
            let b = b.clone();
            move || {
                let mut data = [0; 20];
                let (n, from) = b.receive(&mut data, 0).unwrap();
                (data[..n].to_vec(), from)
            }
        });
        std::thread::sleep(Duration::from_millis(30));
        assert_eq!(a.send(b"hello", 0, Some(at(port, 2))), Ok(5));
        assert_eq!(other.join().unwrap(), (b"hello".to_vec(), at(port, 1)));
        assert_eq!(poll(&[(Some(a.clone()), IN), (None, IN)], None), Ok(vec![0, NVAL]));
        // The place is free again when the socket is gone.
        close(m).unwrap();
        drop(b);
        c.bind(at(port, 2)).unwrap();
        close(n).unwrap();
        close(k).unwrap();
    }

    #[test]
    fn a_wait_can_be_ended() {
        for kind in [PACKETS, PLAYERS_PACKETS] {
            let (n, s) = new(kind);
            let port = UdpSocket::bind((HOME, 0)).unwrap().local_addr().unwrap().port();
            s.bind(at(port, 9)).unwrap();
            let waits = std::thread::spawn(move || s.receive(&mut [0; 4], 0));
            std::thread::sleep(Duration::from_millis(30));
            close(n).unwrap();
            assert_eq!(waits.join().unwrap(), Err(EINTR));
            // Closed before the wait begins, and at any moment around that.
            let (n, s) = new(kind);
            s.bind(at(port, 9)).unwrap();
            close(n).unwrap();
            assert_eq!(s.receive(&mut [0; 4], 0), Err(EINTR));
            drop(s);
            for spins in 0..200 {
                let (n, s) = new(kind);
                s.bind(at(port, 9)).unwrap();
                let waits = std::thread::spawn(move || s.receive(&mut [0; 4], 0));
                (0..spins * 50).for_each(|_| std::hint::spin_loop());
                close(n).unwrap();
                assert_eq!(waits.join().unwrap(), Err(EINTR));
            }
        }
    }
}
