//! Network libraries. Sockets are there; the rest answers as on a console without a network connection.

use super::{Call, Library, sysutil::error};
use crate::socket::{self, Address, Sock, Value, errno::*};
use crate::{mem, once};
use std::net::{Ipv4Addr, ToSocketAddrs};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

pub const NETCTL: Library = &[
    ("cellNetCtlInit", |_| 0),
    ("cellNetCtlTerm", |_| 0),
    ("cellNetCtlGetState", |c| {
        mem::w32(c.arg(0), 0); // disconnected
        0
    }),
    ("cellNetCtlGetInfo", |_| error(0x8013_0106)),
    ("cellNetCtlGetNatInfo", |_| error(0x8013_0106)),
    ("cellNetCtlAddHandler", |c| {
        mem::w32(c.arg(2), 0);
        0
    }),
    ("cellNetCtlDelHandler", |_| 0),
    ("cellNetCtlNetStartDialogLoadAsync", |_| {
        super::sysutil::post(0x801, 0);
        super::sysutil::post(0x802, 0);
        0
    }),
    ("cellNetCtlNetStartDialogUnloadAsync", |c| {
        mem::w32(c.arg(0) + 4, 0x8013_0190); // cancelled
        super::sysutil::post(0x803, 0);
        0
    }),
];

/// Sockets work only with `MECH_ONLINE=1`, until the rest of online play is there. Without it, the program runs as on a console
/// without a network, and gets that as an error.
fn online() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var("MECH_ONLINE").is_ok_and(|v| v == "1"))
}

thread_local! {
    /// The last error of this thread, in the guest's memory. The program gets the address and reads it there.
    static ERRNO: u32 = mem::system(16);
    /// What `gethostbyname` and `inet_ntoa` return, until their next call.
    static ANSWER: u32 = mem::system(0xa0 + NAME);
}
const NAME: u32 = 0xa0;

/// Network functions return -1 for an error, and leave its number behind.
fn result(r: socket::R<u32>) -> u64 {
    match r {
        Ok(n) => n as u64,
        Err(e) => {
            ERRNO.with(|at| mem::w32(*at, e));
            -1i64 as u64
        }
    }
}
fn done(r: socket::R<()>) -> u64 {
    result(r.map(|()| 0))
}
fn sock(c: &Call) -> socket::R<Arc<Sock>> {
    socket::get(c.int(0))
}

/// `sockaddr_in`: its length, 2 for the family, port, address, and for players the virtual port.
fn address(at: u32, len: u32) -> socket::R<Address> {
    if at == 0 {
        return Err(EFAULT);
    }
    if len < 16 {
        return Err(EINVAL);
    }
    let b = mem::bytes(at, 16);
    if b[1] != 2 {
        return Err(EAFNOSUPPORT);
    }
    let word = |n: usize| u16::from_be_bytes([b[n], b[n + 1]]);
    Ok(Address { port: word(2), ip: Ipv4Addr::new(b[4], b[5], b[6], b[7]), virtual_port: word(8) })
}
fn put_address(at: u32, len: u32, a: Address) {
    if at == 0 || len == 0 {
        return;
    }
    let mut b = [0; 16];
    b[0] = 16;
    b[1] = 2;
    b[2..4].copy_from_slice(&a.port.to_be_bytes());
    b[4..8].copy_from_slice(&a.ip.octets());
    b[8..10].copy_from_slice(&a.virtual_port.to_be_bytes());
    let n = mem::r32(len).min(16);
    mem::bytes(at, n).copy_from_slice(&b[..n as usize]);
    mem::w32(len, 16);
}

/// `timeval`: seconds and millionths, each with 64 bits. In milliseconds, rounded up.
fn milliseconds(at: u32) -> u64 {
    let (s, us) = (mem::r64(at), mem::r64(at + 8));
    s.saturating_mul(1000).saturating_add(us.div_ceil(1000))
}

fn poll(c: &mut Call) -> socket::R<u32> {
    let (list, count, time) = (c.arg(0), c.arg(1), c.int(2));
    if count > 1024 {
        return Err(EINVAL);
    }
    // `pollfd`: the socket, what is asked for, what is so. A negative number is to be left out.
    let at = |n: u32| list + 8 * n;
    let used: Vec<u32> = (0..count).filter(|n| mem::r32(at(*n)) as i32 >= 0).collect();
    let all: Vec<_> = used
        .iter()
        .map(|n| {
            let asked = mem::r16(at(*n) + 4);
            let events = asked & (socket::IN | socket::OUT) | if asked & 0x40 != 0 { socket::IN } else { 0 };
            (socket::get(mem::r32(at(*n)) as i32).ok(), events)
        })
        .collect();
    let found = socket::poll(&all, (time >= 0).then(|| Duration::from_millis(time as u64)))?;
    (0..count).for_each(|n| mem::w16(at(n) + 6, 0));
    for (n, f) in used.iter().zip(&found) {
        // It has two names for "something to read".
        let f = f | if f & socket::IN != 0 { mem::r16(at(*n) + 4) & 0x40 } else { 0 };
        mem::w16(at(*n) + 6, f);
    }
    Ok(found.iter().filter(|f| **f != 0).count() as u32)
}

fn select(c: &mut Call) -> socket::R<u32> {
    let count = c.arg(0).min(1024);
    let sets = [c.arg(1), c.arg(2), c.arg(3)];
    // Sets of 1024 bits in words of 32, the first one in the lowest bit.
    let has = |set: u32, n: u32| set != 0 && mem::r32(set + n / 32 * 4) >> (n % 32) & 1 != 0;
    let used: Vec<u32> = (0..count).filter(|n| sets.iter().any(|s| has(*s, *n))).collect();
    let mut all = Vec::new();
    for n in &used {
        let events = if has(sets[0], *n) { socket::IN } else { 0 } | if has(sets[1], *n) { socket::OUT } else { 0 };
        all.push((Some(socket::get(*n as i32)?), events));
    }
    let time = (c.arg(4) != 0).then(|| Duration::from_millis(milliseconds(c.arg(4)).min(u32::MAX as u64)));
    let found = socket::poll(&all, time)?;
    for set in sets.into_iter().filter(|s| *s != 0) {
        (0..count.div_ceil(32)).for_each(|n| mem::w32(set + 4 * n, 0));
    }
    let mut bits = 0;
    for ((n, f), (_, asked)) in used.iter().zip(&found).zip(&all) {
        // An error or an end lets both reading and writing go on, which then say what it is.
        let over = f & (socket::ERR | socket::HUP) != 0;
        for (set, event) in sets.into_iter().zip([socket::IN, socket::OUT]) {
            if asked & event != 0 && (f & event != 0 || over) {
                let word = set + n / 32 * 4;
                mem::w32(word, mem::r32(word) | 1 << (n % 32));
                bits += 1;
            }
        }
    }
    Ok(bits)
}

/// `hostent`: name, other names, family, length of an address, and a list of addresses.
fn host_entry(name: &str, all: &[Ipv4Addr]) -> u32 {
    let at = ANSWER.with(|a| *a) + 0x20;
    let (list, addresses, text) = (at + 0x18, at + 0x18 + 4 * 9, at + 0x80);
    mem::put_cstr(text, NAME, name);
    let all = &all[..all.len().min(8)];
    for (n, ip) in all.iter().enumerate() {
        mem::w32(addresses + 4 * n as u32, (*ip).into());
        mem::w32(list + 4 * n as u32, addresses + 4 * n as u32);
    }
    let end = list + 4 * all.len() as u32;
    mem::w32(end, 0);
    for (n, v) in [text, end, 2, 4, list].into_iter().enumerate() {
        mem::w32(at + 4 * n as u32, v);
    }
    at
}

fn receive(c: &mut Call, from: u32, len: u32) -> u64 {
    let run = |c: &mut Call| {
        let (n, a) = sock(c)?.receive(mem::bytes(c.arg(1), c.arg(2)), c.arg(3))?;
        put_address(from, len, a);
        Ok(n as u32)
    };
    result(run(c))
}
fn send(c: &mut Call, to: socket::R<Option<Address>>) -> u64 {
    let run = |c: &mut Call| Ok(sock(c)?.send(mem::bytes(c.arg(1), c.arg(2)), c.arg(3), to?)? as u32);
    result(run(c))
}

pub const NET: Library = &[
    ("sys_net_initialize_network_ex", |_| {
        if !online() {
            once!("sockets are off: the program runs as on a console without a network");
        }
        0
    }),
    ("sys_net_finalize_network", |_| 0),
    ("sys_net_free_thread_context", |_| 0),
    ("_sys_net_errno_loc", |_| ERRNO.with(|at| *at) as u64),
    ("sys_net_abort_socket", |c| done(sock(c).map(|s| s.abort()))),
    ("socket", |c| {
        result(if online() { socket::open(c.int(0), c.int(1), c.int(2)).map(|n| n as u32) } else { Err(ENETDOWN) })
    }),
    ("socketclose", |c| done(socket::close(c.int(0)))),
    ("bind", |c| done(sock(c).and_then(|s| s.bind(address(c.arg(1), c.arg(2))?)))),
    ("listen", |c| done(sock(c).and_then(|s| s.listen(c.int(1))))),
    ("connect", |c| done(sock(c).and_then(|s| s.connect(address(c.arg(1), c.arg(2))?)))),
    ("accept", |c| {
        result(sock(c).and_then(|s| {
            let (n, from) = s.accept()?;
            put_address(c.arg(1), c.arg(2), from);
            Ok(n as u32)
        }))
    }),
    ("shutdown", |c| done(sock(c).and_then(|s| s.shutdown(c.int(1))))),
    ("getsockname", |c| done(sock(c).and_then(|s| s.local()).map(|a| put_address(c.arg(1), c.arg(2), a)))),
    ("getpeername", |c| done(sock(c).and_then(|s| s.peer()).map(|a| put_address(c.arg(1), c.arg(2), a)))),
    ("recv", |c| receive(c, 0, 0)),
    ("recvfrom", |c| receive(c, c.arg(4), c.arg(5))),
    ("send", |c| send(c, Ok(None))),
    ("sendto", |c| {
        let to = if c.arg(4) == 0 { Ok(None) } else { address(c.arg(4), c.arg(5)).map(Some) };
        send(c, to)
    }),
    ("setsockopt", |c| {
        let (level, option, at, len) = (c.int(1), c.int(2), c.arg(3), c.arg(4));
        let is_time = level == socket::SOCKET && matches!(option, socket::SEND_LIMIT | socket::RECEIVE_LIMIT);
        done(sock(c).and_then(|s| {
            let value = match len {
                _ if at == 0 => return Err(EFAULT),
                16.. if is_time => milliseconds(at).min(u32::MAX as u64) as u32,
                4.. if !is_time => mem::r32(at),
                _ => return Err(EINVAL),
            };
            s.set(level, option, Value(value))
        }))
    }),
    ("getsockopt", |c| {
        let (level, option, at, len) = (c.int(1), c.int(2), c.arg(3), c.arg(4));
        let is_time = level == socket::SOCKET && matches!(option, socket::SEND_LIMIT | socket::RECEIVE_LIMIT);
        done(sock(c).and_then(|s| {
            let Value(n) = s.option(level, option)?;
            if at == 0 || len == 0 {
                return Err(EFAULT);
            }
            let size = if is_time { 16 } else { 4 };
            if mem::r32(len) < size {
                return Err(EINVAL);
            }
            if is_time {
                mem::w64(at, n as u64 / 1000);
                mem::w64(at + 8, n as u64 % 1000 * 1000);
            } else {
                mem::w32(at, n);
            }
            mem::w32(len, size);
            Ok(())
        }))
    }),
    ("socketpoll", |c| result(poll(c))),
    ("socketselect", |c| result(select(c))),
    // A text such as 127.0.0.1, also with fewer parts, which this game does not use.
    ("inet_addr", |c| c.text(0).parse::<Ipv4Addr>().map_or(u32::MAX as u64, |ip| u32::from(ip) as u64)),
    ("inet_ntoa", |c| {
        let at = ANSWER.with(|a| *a);
        mem::put_cstr(at, 0x20, &Ipv4Addr::from(c.arg(0)).to_string());
        at as u64
    }),
    ("gethostbyname", |c| {
        let name = c.text(0);
        if !online() || name.len() >= NAME as usize {
            return 0;
        }
        let all: Vec<Ipv4Addr> = match (&*name, 0).to_socket_addrs() {
            Ok(a) => a
                .filter_map(|a| match a {
                    std::net::SocketAddr::V4(a) => Some(*a.ip()),
                    _ => None,
                })
                .collect(),
            Err(e) => {
                eprintln!("note: {name} was not found: {e}");
                return 0;
            }
        };
        if all.is_empty() { 0 } else { host_entry(&name, &all) as u64 }
    }),
    // The name of a computer by its address: nothing here can tell it, and "not found" is an answer that it may give.
    ("gethostbyaddr", |_| {
        once!("the program asked for the name of an address, which is answered with \"not found\"");
        0
    }),
];

const OFFLINE: u32 = 0x8002_aa0c;
fn none(c: &mut Call) -> u64 {
    mem::w32(c.arg(0), 0);
    0
}
pub const NP: Library = &[
    ("sceNpManagerRegisterCallback", |_| 0),
    ("sceNpManagerUnregisterCallback", |_| 0),
    ("sceNpManagerGetStatus", |c| {
        mem::w32(c.arg(0), -1i32 as u32); // offline
        0
    }),
    ("sceNpManagerGetNpId", |_| error(OFFLINE)),
    ("sceNpManagerGetOnlineName", |_| error(OFFLINE)),
    ("sceNpBasicRegisterContextSensitiveHandler", |_| 0),
    ("sceNpBasicUnregisterHandler", |_| 0),
    ("sceNpLookupInit", |_| 0),
    ("sceNpLookupTerm", |_| 0),
    ("sceNpScoreInit", |_| 0),
    ("sceNpScoreTerm", |_| 0),
    // Without a network the console has no friends list and answers the rest with "offline".
    ("sceNpBasicGetFriendListEntryCount", none),
    ("sceNpBasicGetBlockListEntryCount", none),
    ("sceNpBasicGetMatchingInvitationEntryCount", none),
    ("sceNpManagerRequestTicket2", |_| error(OFFLINE)),
    ("sceNpManagerGetTicket", |_| error(OFFLINE)),
    ("sceNpManagerGetEntitlementIdList", |_| error(OFFLINE)),
    ("sceNpManagerGetEntitlementById", |_| error(OFFLINE)),
    ("sceNpManagerGetAvatarUrl", |_| error(OFFLINE)),
    ("sceNpManagerGetContentRatingFlag", |_| error(OFFLINE)),
    ("sceNpManagerGetChatRestrictionFlag", |_| error(OFFLINE)),
    ("sceNpManagerGetNetworkTime", |_| error(OFFLINE)),
    ("sceNpBasicGetFriendListEntry", |_| error(OFFLINE)),
    ("sceNpBasicGetBlockListEntry", |_| error(OFFLINE)),
    ("sceNpBasicSendMessageGui", |_| error(OFFLINE)),
    ("sceNpBasicRecvMessageCustom", |_| error(OFFLINE)),
    ("sceNpBasicRecvMessageAttachmentLoad", |_| error(OFFLINE)),
    ("sceNpBasicAddPlayersHistoryAsync", |_| error(OFFLINE)),
    ("sceNpScoreCreateTitleCtx", |_| error(OFFLINE)),
    ("sceNpLookupCreateTitleCtx", |_| error(OFFLINE)),
    ("sceNpSignalingCreateCtx", |_| error(OFFLINE)),
    ("sceNpProfileCallGui", |_| error(OFFLINE)),
];
pub const NP2: Library =
    &[("sceNp2Init", |_| 0), ("sceNp2Term", |_| 0), ("sceNpMatching2Init2", |_| 0), ("sceNpMatching2Term2", |_| 0)];
pub const COMMERCE: Library = &[("sceNpCommerce2Init", |_| 0)];
pub const SSL: Library = &[("cellSslInit", |_| 0), ("cellSslEnd", |_| 0)];
pub const HTTP: Library =
    &[("cellHttpInit", |_| 0), ("cellHttpEnd", |_| 0), ("cellHttpsInit", |_| 0), ("cellHttpsEnd", |_| 0)];
pub const USER: Library = &[
    ("cellUserInfoGetStat", |c| {
        // CellUserInfoUserStat: id, then a name of 64 bytes.
        mem::w32(c.arg(1), 1);
        mem::put_cstr(c.arg(1) + 4, 64, "Raven");
        0
    }),
    ("cellUserInfoGetList", |c| {
        // Up to 16 user numbers, their count, and the current user.
        mem::w32(c.arg(0), 1);
        if c.arg(1) != 0 {
            mem::bytes(c.arg(1), 64).fill(0);
            mem::w32(c.arg(1), 1);
        }
        if c.arg(2) != 0 {
            mem::w32(c.arg(2), 1);
        }
        0
    }),
];
