//! A client for RPCN, the server of the RPCS3 project that takes the place of the PlayStation Network. OveredLink runs one for this game.
//!
//! Written after the source of the server (<https://github.com/RipleyTom/rpcn>, AGPL-3.0), not after RPCS3's client.
//!
//! Every packet starts with 15 bytes: what it is (1), the command (2), the length with these 15 (4), and a number (8)
//! that comes back in the answer. All numbers are little-endian. In an answer, one byte follows that says how it went.

use crate::Certificate;
use rustls::ClientConnection;
use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::{Shutdown, TcpStream, ToSocketAddrs};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// The version of the protocol that this was written for.
const VERSION: u32 = 34;
const HEADER: usize = 15;
/// What the server takes at most.
const LARGEST: usize = 0x80_0000;
const PATIENCE: Duration = Duration::from_secs(20);

const ANSWER: u8 = 1;
const NOTICE: u8 = 2;
const GREETING: u8 = 3;

/// The commands that are used here, by the server's numbers.
#[derive(Clone, Copy, PartialEq, Debug)]
#[repr(u16)]
enum Command {
    Login = 0,
    Terminate = 1,
    Create = 2,
    SendToken = 4,
    GetServerList = 12,
    GetWorldList = 13,
    RequestTicket = 28,
    GetNetworkTime = 37,
}

#[derive(Clone, PartialEq, Debug)]
pub enum Error {
    /// The server said no, with its number for the reason.
    Refused(u8),
    /// There is no connection (any more), and why.
    Gone(String),
    /// The server's answer makes no sense.
    Strange(&'static str),
}
impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        let text = match self {
            Error::Refused(5) => "The server could not log you in.",
            Error::Refused(6) => "This account is already logged in somewhere else.",
            Error::Refused(7) => "There is no account with this name.",
            Error::Refused(8) => "The password is wrong.",
            Error::Refused(9) => "The code from the e-mail is missing or wrong.",
            Error::Refused(3) => "The server does not accept this name or e-mail address.",
            Error::Refused(11) => "Somebody has this name already.",
            Error::Refused(12) => "The server does not take addresses of this e-mail provider.",
            Error::Refused(13) => "There is already an account with this e-mail address.",
            Error::Refused(25) => "The server could not send an e-mail.",
            Error::Refused(4) => "That was too soon after the last time. Try again later.",
            Error::Refused(n) => return write!(f, "The server refused (reason {n})."),
            Error::Gone(why) => return write!(f, "No connection to the server: {why}"),
            Error::Strange(what) => return write!(f, "The server's answer could not be read: {what}"),
        };
        f.write_str(text)
    }
}
impl std::error::Error for Error {}
type R<T> = Result<T, Error>;
fn gone(e: impl std::fmt::Display) -> Error {
    Error::Gone(e.to_string())
}

/// What the server gets instead of the password, so that it never learns one that is used elsewhere too.
pub fn secret(password: &str) -> String {
    let mut key = [0; 32];
    let salt = b"No matter where you go, everybody's connected.";
    pbkdf2::pbkdf2_hmac::<sha3::Sha3_256>(password.as_bytes(), salt, 200_000, &mut key);
    key.iter().map(|b| format!("{b:02X}")).collect()
}

/// Something that the server says by itself.
#[derive(Clone, PartialEq, Debug)]
pub struct Notice {
    pub kind: u16,
    pub data: Vec<u8>,
}

/// The parts of a packet, one after the other.
struct Parts<'a>(&'a [u8]);
impl<'a> Parts<'a> {
    fn bytes(&mut self, n: usize) -> R<&'a [u8]> {
        let (a, b) = self.0.split_at_checked(n).ok_or(Error::Strange("it is too short"))?;
        self.0 = b;
        Ok(a)
    }
    fn u16(&mut self) -> R<u16> {
        Ok(u16::from_le_bytes(self.bytes(2)?.try_into().unwrap()))
    }
    fn u32(&mut self) -> R<u32> {
        Ok(u32::from_le_bytes(self.bytes(4)?.try_into().unwrap()))
    }
    fn u64(&mut self) -> R<u64> {
        Ok(u64::from_le_bytes(self.bytes(8)?.try_into().unwrap()))
    }
    /// Up to a zero.
    fn text(&mut self) -> R<String> {
        let n = self.0.iter().position(|b| *b == 0).ok_or(Error::Strange("a text has no end"))?;
        let text = String::from_utf8_lossy(self.bytes(n)?).into_owned();
        self.bytes(1)?;
        Ok(text)
    }
    /// With its length before it.
    fn data(&mut self) -> R<&'a [u8]> {
        let n = self.u32()? as usize;
        self.bytes(n)
    }
}
/// Texts with a zero behind each. One inside would shift all that follows, so it is refused.
fn texts(all: &[&str]) -> R<Vec<u8>> {
    let mut data = Vec::new();
    for t in all {
        if t.contains('\0') {
            return Err(Error::Refused(3));
        }
        data.extend(t.as_bytes());
        data.push(0);
    }
    Ok(data)
}

/// Finds whole packets in what comes in. Returns them and leaves the rest.
fn packets(came: &mut Vec<u8>) -> R<Vec<(u8, u16, u64, Vec<u8>)>> {
    let mut all = Vec::new();
    let mut at = 0;
    while came.len() - at >= HEADER {
        let mut head = Parts(&came[at..]);
        let kind = head.bytes(1)?[0];
        let (command, length, number) = (head.u16()?, head.u32()? as usize, head.u64()?);
        if !(HEADER..=LARGEST).contains(&length) {
            return Err(Error::Strange("a length is impossible"));
        }
        if came.len() - at < length {
            break;
        }
        all.push((kind, command, number, came[at + HEADER..at + length].to_vec()));
        at += length;
    }
    came.drain(..at);
    Ok(all)
}

struct Shared {
    tls: Mutex<ClientConnection>,
    tcp: TcpStream,
    /// Who waits for which answer. `None` once the connection is gone.
    waiting: Mutex<Option<HashMap<u64, Sender<(u16, Vec<u8>)>>>>,
    why_gone: Mutex<String>,
}
impl Shared {
    fn flush(&self, tls: &mut ClientConnection) -> R<()> {
        while tls.wants_write() {
            tls.write_tls(&mut &self.tcp).map_err(gone)?;
        }
        Ok(())
    }
    /// Reads until the connection ends. The network is read without holding the lock, so that others can send meanwhile.
    fn read(&self, greeting: Sender<u32>, notices: Sender<Notice>) -> R<()> {
        let (mut raw, mut plain) = (vec![0; 0x4000], Vec::new());
        loop {
            let n = (&self.tcp).read(&mut raw).map_err(gone)?;
            if n == 0 {
                return Err(gone("the server ended it"));
            }
            let mut rest = &raw[..n];
            while !rest.is_empty() {
                let mut tls = self.tls.lock().unwrap();
                tls.read_tls(&mut rest).map_err(gone)?;
                let state = tls.process_new_packets();
                // Also after an error: the server is told what is wrong.
                let sent = self.flush(&mut tls);
                let there = state.map_err(gone)?.plaintext_bytes_to_read();
                sent?;
                let old = plain.len();
                plain.resize(old + there, 0);
                tls.reader().read_exact(&mut plain[old..]).map_err(gone)?;
            }
            for (kind, command, number, data) in packets(&mut plain)? {
                match kind {
                    ANSWER => {
                        let who = self.waiting.lock().unwrap().as_mut().and_then(|w| w.remove(&number));
                        // Nobody, if it came too late.
                        let _ = who.map(|w| w.send((command, data)));
                    }
                    NOTICE => drop(notices.send(Notice { kind: command, data })),
                    GREETING => drop(greeting.send(Parts(&data).u32()?)),
                    _ => return Err(Error::Strange("a packet of an unknown kind")),
                }
            }
        }
    }
}

pub struct Client {
    shared: Arc<Shared>,
    next: Mutex<u64>,
}

/// The player, as the server knows them.
#[derive(Clone, PartialEq, Debug)]
pub struct Account {
    pub name: String,
    pub online_name: String,
    pub picture: String,
    pub number: u64,
}

impl Client {
    /// Connects, and returns what the server says by itself as a second channel.
    pub fn connect(host: &str, port: u16, certificate: Certificate) -> R<(Client, Receiver<Notice>)> {
        let mut last = gone(format!("{host} was not found"));
        let mut tcp = None;
        for a in (host, port).to_socket_addrs().map_err(gone)? {
            match TcpStream::connect_timeout(&a, Duration::from_secs(8)) {
                Ok(t) => {
                    tcp = Some(t);
                    break;
                }
                Err(e) => last = gone(e),
            }
        }
        let tcp = tcp.ok_or(last)?;
        tcp.set_nodelay(true).map_err(gone)?;
        // A send that takes this long will not come to an end.
        tcp.set_write_timeout(Some(PATIENCE)).map_err(gone)?;
        let mut tls = crate::tls::client(host, certificate).map_err(gone)?;
        // The greeting of the encryption.
        while tls.wants_write() {
            tls.write_tls(&mut &tcp).map_err(gone)?;
        }
        let shared = Arc::new(Shared {
            tls: Mutex::new(tls),
            tcp,
            waiting: Mutex::new(Some(HashMap::new())),
            why_gone: Mutex::default(),
        });
        let (greeting, greeted) = channel();
        let (notices, theirs) = channel();
        let reads = shared.clone();
        let run = move || {
            if let Err(e) = reads.read(greeting, notices) {
                *reads.why_gone.lock().unwrap() = match e {
                    Error::Gone(why) => why,
                    e => e.to_string(),
                };
            }
            // Whoever waits is woken by this.
            *reads.waiting.lock().unwrap() = None;
            let _ = reads.tcp.shutdown(Shutdown::Both);
        };
        std::thread::Builder::new().name("rpcn".into()).spawn(run).map_err(gone)?;
        let client = Client { shared, next: Mutex::new(1) };
        match greeted.recv_timeout(PATIENCE) {
            Ok(VERSION) => Ok((client, theirs)),
            Ok(n) => Err(gone(format!("it speaks version {n} of the protocol, and this program version {VERSION}"))),
            Err(RecvTimeoutError::Timeout) => Err(gone("it does not answer")),
            Err(RecvTimeoutError::Disconnected) => Err(client.why()),
        }
    }
    fn why(&self) -> Error {
        // Written just before the waiting ones are let go.
        Error::Gone(self.shared.why_gone.lock().unwrap().clone())
    }

    fn send(&self, command: Command, data: &[u8]) -> R<Receiver<(u16, Vec<u8>)>> {
        let number = {
            let mut next = self.next.lock().unwrap();
            *next += 1;
            *next
        };
        let mut all = vec![0];
        all.extend((command as u16).to_le_bytes());
        all.extend(((HEADER + data.len()) as u32).to_le_bytes());
        all.extend(number.to_le_bytes());
        all.extend(data);
        let (answer, theirs) = channel();
        match &mut *self.shared.waiting.lock().unwrap() {
            Some(w) => w.insert(number, answer),
            None => return Err(self.why()),
        };
        let mut tls = self.shared.tls.lock().unwrap();
        // In parts, because the encryption keeps only a limited amount that is not sent yet.
        for part in all.chunks(0x4000) {
            tls.writer().write_all(part).map_err(gone)?;
            self.shared.flush(&mut tls)?;
        }
        Ok(theirs)
    }
    /// Sends a command and waits for the answer, without the byte that says "good".
    fn ask(&self, command: Command, data: &[u8]) -> R<Vec<u8>> {
        let (theirs, mut answer) = self.send(command, data)?.recv_timeout(PATIENCE).map_err(|e| match e {
            RecvTimeoutError::Timeout => gone("it does not answer"),
            RecvTimeoutError::Disconnected => self.why(),
        })?;
        if theirs != command as u16 {
            return Err(Error::Strange("it is for another question"));
        }
        match answer.first() {
            Some(0) => {
                answer.remove(0);
                Ok(answer)
            }
            Some(n) => Err(Error::Refused(*n)),
            None => Err(Error::Strange("it is empty")),
        }
    }

    /// `secret` is what [`secret`] makes of the password. `code` is the one from the e-mail, if the server wants it.
    pub fn login(&self, name: &str, secret: &str, code: &str) -> R<Account> {
        let answer = self.ask(Command::Login, &texts(&[name, secret, code])?)?;
        let mut p = Parts(&answer);
        // Friends follow.
        Ok(Account { name: name.into(), online_name: p.text()?, picture: p.text()?, number: p.u64()? })
    }
    /// The server ends the connection afterwards.
    pub fn create(&self, name: &str, secret: &str, mail: &str) -> R<()> {
        self.ask(
            Command::Create,
            &texts(&[name, secret, name, "https://rpcs3.net/cdn/netplay/DefaultAvatar.png", mail])?,
        )
        .map(drop)
    }
    /// Has the e-mail with the code sent again. The server ends the connection afterwards.
    pub fn send_code_again(&self, name: &str, secret: &str) -> R<()> {
        self.ask(Command::SendToken, &texts(&[name, secret])?).map(drop)
    }

    /// Proves to another server who the player is.
    pub fn ticket(&self, service: &str, cookie: &[u8]) -> R<Vec<u8>> {
        let mut data = texts(&[service])?;
        data.extend((cookie.len() as u32).to_le_bytes());
        data.extend(cookie);
        Ok(Parts(&self.ask(Command::RequestTicket, &data)?).data()?.to_vec())
    }
    pub fn servers(&self, game: &[u8; 12]) -> R<Vec<u16>> {
        let answer = self.ask(Command::GetServerList, game)?;
        let mut p = Parts(&answer);
        (0..p.u16()?).map(|_| p.u16()).collect()
    }
    pub fn worlds(&self, game: &[u8; 12], server: u16) -> R<Vec<u32>> {
        let answer = self.ask(Command::GetWorldList, &[&game[..], &server.to_le_bytes()].concat())?;
        let mut p = Parts(&answer);
        (0..p.u32()?).map(|_| p.u32()).collect()
    }
    /// Millionths of a second since the year 1.
    pub fn time(&self) -> R<u64> {
        Parts(&self.ask(Command::GetNetworkTime, &[])?).u64()
    }
}
impl Drop for Client {
    fn drop(&mut self) {
        // So that the server lets the player in again at once.
        let _ = self.send(Command::Terminate, &[]);
        let _ = self.shared.tcp.shutdown(Shutdown::Both);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_password_becomes_what_others_make_of_it() {
        // From OveredLink's tests for all programs that use its server.
        assert_eq!(secret("password"), "B09A048D27C3129F9AF3023CCECCB4C42ADAD43C10B50B22277DF68F83C9D9F7");
        assert_eq!(secret("TestPass123!"), "C7FDB24398678D24CB1662F3FB162DE1E0C570732D3053ED8823606F3C44CCA3");
        assert_eq!(secret(&"A".repeat(64)), "26076E00A0B59BD0417C964ABD62D50D5AA6BA0E08196EEE62D0F5FAF238606F");
    }

    #[test]
    fn packets_come_in_pieces() {
        let mut one = vec![ANSWER, 28, 0, 17, 0, 0, 0, 5, 0, 0, 0, 0, 0, 0, 0, 0, 9];
        let two = vec![NOTICE, 3, 0, 15, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];
        one.extend(&two[..7]);
        let first = packets(&mut one).unwrap();
        assert_eq!(first, [(ANSWER, 28, 5, vec![0, 9])]);
        one.extend(&two[7..]);
        assert_eq!(packets(&mut one).unwrap(), [(NOTICE, 3, 0, vec![])]);
        assert!(one.is_empty());
        let mut wrong = vec![0xff; 20];
        assert!(packets(&mut wrong).is_err());
    }

    #[test]
    fn answers_that_end_too_early() {
        assert_eq!(Parts(&[1]).u16(), Err(Error::Strange("it is too short")));
        assert!(Parts(b"no end").text().is_err());
        assert!(Parts(&[255, 255, 255, 255, 1]).data().is_err());
        assert_eq!(texts(&["a", ""]).unwrap(), b"a\0\0");
        assert!(texts(&["a\0b"]).is_err());
    }

    /// Against a server on this computer: `MECH_RPCN=127.0.0.1 MECH_RPCN_CERTIFICATE=<sha-256> cargo test -p mech-net a_server -- --ignored`
    #[test]
    #[ignore = "needs an RPCN server of your own"]
    fn a_server() {
        let host = std::env::var("MECH_RPCN").unwrap();
        let certificate = Certificate::parse(&std::env::var("MECH_RPCN_CERTIFICATE").unwrap()).unwrap();
        let connect = || Client::connect(&host, 31313, certificate).unwrap().0;
        let name = format!("mech{}", std::process::id());
        let secret = secret("only for a test");
        assert_eq!(connect().login(&name, &secret, ""), Err(Error::Refused(7)));
        connect().create(&name, &secret, &format!("{name}@example.com")).unwrap();
        assert_eq!(connect().login(&name, &super::secret("wrong"), ""), Err(Error::Refused(8)));

        let c = connect();
        let me = c.login(&name, &secret, "").unwrap();
        assert_eq!((&*me.name, &*me.online_name), (&*name, &*name));
        assert_eq!(connect().login(&name, &secret, ""), Err(Error::Refused(6)));
        let game = b"NPWR04749_00";
        let servers = c.servers(game).unwrap();
        assert!(!servers.is_empty());
        assert!(!c.worlds(game, servers[0]).unwrap().is_empty());
        assert!(c.time().unwrap() > 63_000_000_000_000_000);
        let ticket = c.ticket("EP0700-BLES01898_00", &[7; 16]).unwrap();
        assert_eq!(ticket[..4], [0x21, 1, 0, 0]);
        for part in [name.as_bytes(), b"EP0700-BLES01898_00", &[7; 16]] {
            assert!(ticket.windows(part.len()).any(|w| w == part));
        }
        // After leaving, the way is free again.
        drop(c);
        std::thread::sleep(Duration::from_millis(500));
        connect().login(&name, &secret, "").unwrap();

        // Any other certificate is refused, before anything is sent.
        let other = Client::connect(&host, 31313, Certificate([1; 32])).map(drop);
        assert!(matches!(other, Err(Error::Gone(_))), "{other:?}");
    }
}
