//! MeshCore's Bluetooth connection: a serial link over Bluetooth LE.
//!
//! Linux does the radio work and the encryption. Pair the radio once with
//! `bluetoothctl`, and the Pi remembers it. What is left is a handful of ATT
//! requests to find the two ends of the serial link and use them.

use std::fs::File;
use std::io::{self, Read, Write};
use std::time::{Duration, Instant};

/// Where we write, and where the radio answers (6E400002 and 6E400003-B5A3-...).
const TO_RADIO: [u8; 16] = uart(2);
const FROM_RADIO: [u8; 16] = uart(3);

const fn uart(n: u8) -> [u8; 16] {
    [0x9E, 0xCA, 0xDC, 0x24, 0x0E, 0xE5, 0xA9, 0xE0, 0x93, 0xF3, 0xA3, 0xB5, n, 0, 0x40, 0x6E]
}

const ERROR: u8 = 0x01;
const MTU: u8 = 0x02;
const FIND: u8 = 0x04;
const READ_BY_TYPE: u8 = 0x08;
const WRITE: u8 = 0x12;
const NOTIFY: u8 = 0x1B;
const INDICATE: u8 = 0x1D;
const CONFIRM: u8 = 0x1E;

const OUR_MTU: u16 = 247;
const NOTHING_FOUND: u8 = 0x0A;

fn bad(why: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, why)
}

fn u16at(b: &[u8], i: usize) -> u16 {
    u16::from_le_bytes([b[i], b[i + 1]])
}

/// The radio may ask us things too. We have nothing to offer, but it must get
/// an answer or it stops talking.
fn answer(socket: &mut File, p: &[u8]) -> io::Result<()> {
    match p[0] {
        MTU => socket.write_all(&[MTU + 1, OUR_MTU as u8, (OUR_MTU >> 8) as u8]),
        INDICATE => socket.write_all(&[CONFIRM]),
        // Other requests: not supported
        n if n < 0x18 && n % 2 == 0 => socket.write_all(&[ERROR, n, 0, 0, 0x06]),
        _ => Ok(()),
    }
}

/// Send a request and wait for its answer. `Ok(Err(code))` if it was refused.
fn ask(socket: &mut File, request: &[u8]) -> io::Result<Result<Vec<u8>, u8>> {
    socket.write_all(request)?;
    let until = Instant::now() + Duration::from_secs(10);
    let mut buf = [0; 512];
    while Instant::now() < until {
        let n = match socket.read(&mut buf) {
            Ok(0) => return Err(bad("the radio hung up")),
            Ok(n) => n,
            Err(e) if matches!(e.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut) => continue,
            Err(e) => return Err(e),
        };
        let p = &buf[..n];
        if p[0] == request[0] + 1 {
            return Ok(Ok(p[1..].to_vec()));
        }
        if p[0] == ERROR && n >= 5 && p[1] == request[0] {
            return Ok(Err(p[4]));
        }
        answer(socket, p)?;
    }
    Err(bad("the radio did not answer"))
}

/// Find the serial link on an open connection and switch it on.
pub fn start(mut socket: File) -> io::Result<(Receiver, Transmitter)> {
    let s = &mut socket;
    let mtu = match ask(s, &[MTU, OUR_MTU as u8, (OUR_MTU >> 8) as u8])? {
        Ok(r) if r.len() >= 2 => u16at(&r, 0).clamp(23, OUR_MTU),
        _ => 23,
    };

    let (mut to, mut from, mut at) = (0, 0, 1u16);
    while to == 0 || from == 0 {
        let [lo, hi] = at.to_le_bytes();
        let list = match ask(s, &[READ_BY_TYPE, lo, hi, 0xFF, 0xFF, 0x03, 0x28])? {
            Ok(r) if r.len() > 1 && r[0] >= 7 => r,
            Err(NOTHING_FOUND) => return Err(bad("this Bluetooth device is not a MeshCore companion radio")),
            _ => return Err(bad("unexpected answer from the radio")),
        };
        for c in list[1..].chunks_exact(list[0] as usize) {
            at = u16at(c, 0).checked_add(1).ok_or_else(|| bad("no serial link"))?;
            if c[5..] == TO_RADIO {
                to = u16at(c, 3);
            } else if c[5..] == FROM_RADIO {
                from = u16at(c, 3);
            }
        }
    }

    // Right after the value comes the switch for its notifications
    let [lo, hi] = from.wrapping_add(1).to_le_bytes();
    let list = ask(s, &[FIND, lo, hi, 0xFF, 0xFF])?.map_err(|_| bad("the radio can't send notifications"))?;
    let size = if list.first() == Some(&1) { 4 } else { 18 };
    let switch = list.get(1..).unwrap_or(&[]).chunks_exact(size).find(|c| c[2..] == [0x02, 0x29]);
    let switch = switch.map(|c| [c[0], c[1]]).ok_or_else(|| bad("the radio can't send notifications"))?;
    match ask(s, &[WRITE, switch[0], switch[1], 1, 0])? {
        Ok(_) => {}
        // Not authenticated, not authorised, or not encrypted
        Err(0x05 | 0x08 | 0x0C | 0x0F) => return Err(bad("pair this radio first, with bluetoothctl")),
        Err(n) => return Err(bad(&format!("the radio refused, code {n}"))),
    }
    let half = socket.try_clone()?;
    Ok((Receiver { socket, from, ready: vec![] }, Transmitter { socket: half, to, mtu, part: vec![] }))
}

/// Gives the radio's messages in the format used on a cable.
pub struct Receiver {
    socket: File,
    from: u16,
    ready: Vec<u8>,
}

impl Read for Receiver {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        while self.ready.is_empty() {
            let mut buf = [0; 512];
            let n = self.socket.read(&mut buf)?;
            let p = &buf[..n];
            if n == 0 {
                return Ok(0);
            } else if p[0] == NOTIFY && n > 3 && u16at(p, 1) == self.from {
                self.ready = crate::proto::frame::encode(crate::proto::frame::FROM_RADIO, &p[3..]);
            } else {
                answer(&mut self.socket, p)?;
            }
        }
        let n = out.len().min(self.ready.len());
        out[..n].copy_from_slice(&self.ready[..n]);
        self.ready.drain(..n);
        Ok(n)
    }
}

/// Takes commands in the format used on a cable.
pub struct Transmitter {
    socket: File,
    to: u16,
    mtu: u16,
    part: Vec<u8>,
}

impl Write for Transmitter {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        self.part.extend_from_slice(data);
        while self.part.len() >= 3 {
            let end = 3 + u16at(&self.part, 1) as usize;
            if self.part.len() < end {
                break;
            }
            if end > self.mtu as usize {
                self.part.clear();
                return Err(bad("too long for this Bluetooth connection"));
            }
            let [lo, hi] = self.to.to_le_bytes();
            let packet = [&[WRITE, lo, hi], &self.part[3..end]].concat();
            self.part.drain(..end);
            self.socket.write_all(&packet)?;
        }
        Ok(data.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// `AA:BB:CC:DD:EE:FF`, in the order the kernel wants.
pub fn address(s: &str) -> Option<[u8; 6]> {
    let mut a = [0; 6];
    let mut parts = s.split(':');
    for x in a.iter_mut().rev() {
        let p = parts.next().filter(|p| p.len() == 2 && p.bytes().all(|b| b.is_ascii_hexdigit()))?;
        *x = u8::from_str_radix(p, 16).ok()?;
    }
    parts.next().is_none().then_some(a)
}

#[cfg(target_os = "linux")]
pub fn connect(to: &str, quiet: Duration) -> io::Result<(Receiver, Transmitter)> {
    let to = address(to).ok_or_else(|| bad("not a Bluetooth address"))?;
    // ESP32 radios use a public address, nRF52 radios a random one
    let socket = linux::open(to, 1).or_else(|_| linux::open(to, 2))?;
    linux::timeout(&socket, libc::SO_RCVTIMEO, quiet)?;
    start(socket)
}

#[cfg(not(target_os = "linux"))]
pub fn connect(_: &str, _: Duration) -> io::Result<(Receiver, Transmitter)> {
    Err(io::Error::new(io::ErrorKind::Unsupported, "Bluetooth works on Linux only"))
}

#[cfg(target_os = "linux")]
mod linux {
    use super::*;
    use std::os::fd::{AsRawFd, FromRawFd};

    /// From the kernel's bluetooth.h and l2cap.h.
    #[repr(C)]
    #[derive(Default)]
    struct Address {
        family: u16,
        port: u16,
        device: [u8; 6],
        channel: u16,
        kind: u8,
    }
    const AF_BLUETOOTH: libc::c_int = 31;
    const SOL_BLUETOOTH: libc::c_int = 274;
    const BT_SECURITY: libc::c_int = 4;
    /// Encrypted, with a key from pairing with the PIN.
    const HIGH: u8 = 3;
    const ATT: u16 = 4;

    fn check(r: libc::c_int) -> io::Result<libc::c_int> {
        if r < 0 { Err(io::Error::last_os_error()) } else { Ok(r) }
    }

    fn option<T>(s: &File, level: libc::c_int, name: libc::c_int, v: &T) -> io::Result<()> {
        let size = std::mem::size_of::<T>() as libc::socklen_t;
        // SAFETY: `v` is a live value of exactly this size
        check(unsafe { libc::setsockopt(s.as_raw_fd(), level, name, (v as *const T).cast(), size) }).map(drop)
    }

    pub fn timeout(s: &File, which: libc::c_int, t: Duration) -> io::Result<()> {
        // SAFETY: a plain C struct for which zero is valid
        let mut v: libc::timeval = unsafe { std::mem::zeroed() };
        v.tv_sec = t.as_secs() as _;
        option(s, libc::SOL_SOCKET, which, &v)
    }

    pub fn open(device: [u8; 6], kind: u8) -> io::Result<File> {
        let size = std::mem::size_of::<Address>() as libc::socklen_t;
        // SAFETY: the descriptor is new and owned by the `File`; both
        // addresses are live values of the size given
        unsafe {
            let fd = check(libc::socket(AF_BLUETOOTH, libc::SOCK_SEQPACKET | libc::SOCK_CLOEXEC, 0))?;
            let s = File::from_raw_fd(fd);
            let ours = Address { family: AF_BLUETOOTH as u16, channel: ATT.to_le(), kind: 1, ..Default::default() };
            check(libc::bind(fd, (&ours as *const Address).cast(), size))?;
            option(&s, SOL_BLUETOOTH, BT_SECURITY, &[HIGH, 0u8])?;
            timeout(&s, libc::SO_SNDTIMEO, Duration::from_secs(12))?;
            let radio = Address { family: AF_BLUETOOTH as u16, device, channel: ATT.to_le(), kind, ..Default::default() };
            check(libc::connect(fd, (&radio as *const Address).cast(), size))?;
            Ok(s)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::proto::frame::{self, Decoder};
    use std::os::fd::OwnedFd;
    use std::os::unix::net::UnixDatagram;

    fn pair() -> (File, UnixDatagram) {
        let (a, b) = UnixDatagram::pair().unwrap();
        a.set_read_timeout(Some(Duration::from_millis(200))).unwrap();
        b.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        (File::from(OwnedFd::from(a)), b)
    }

    /// A radio with a battery service in front of the serial link, laid out
    /// as Espressif's library does it. `refuse` is the code for the switch.
    fn radio(s: UnixDatagram, refuse: Option<u8>) {
        let entry = |at: u8, value: u8, uuid: &[u8]| [&[at, 0, 0x12, value, 0][..], uuid].concat();
        let mut buf = [0; 512];
        while let Ok(n) = s.recv(&mut buf) {
            let p = &buf[..n];
            let reply: Vec<u8> = match p {
                [MTU, ..] => {
                    // Ask something in the middle, like phones and some boards do
                    s.send(&[MTU, 185, 0]).unwrap();
                    vec![3, 176, 0]
                }
                [READ_BY_TYPE, 1, 0, ..] => [&[9, 7][..], &entry(2, 3, &[0x19, 0x2A])].concat(),
                [READ_BY_TYPE, 3, 0, ..] => [&[9, 21][..], &entry(41, 42, &FROM_RADIO)].concat(),
                [READ_BY_TYPE, 42, 0, ..] => [&[9, 21][..], &entry(44, 45, &TO_RADIO)].concat(),
                [READ_BY_TYPE, ..] => vec![ERROR, READ_BY_TYPE, 0, 0, NOTHING_FOUND],
                [FIND, 43, 0, ..] => vec![5, 1, 43, 0, 0x02, 0x29, 44, 0, 0x03, 0x28],
                [WRITE, 43, 0, 1, 0] => match refuse {
                    Some(n) => vec![ERROR, WRITE, 43, 0, n],
                    None => vec![0x13],
                },
                [WRITE, 45, 0, command @ ..] => {
                    s.send(&[0x13]).unwrap();
                    s.send(&[NOTIFY, 9, 0, 1, 2, 3]).unwrap(); // someone else's
                    [&[NOTIFY, 42, 0, 0xAA][..], command].concat()
                }
                // Our answer to its question
                [3, ..] => continue,
                other => panic!("unexpected {other:?}"),
            };
            s.send(&reply).unwrap();
        }
    }

    #[test]
    fn commands_and_answers_pass_through() {
        let (ours, theirs) = pair();
        let t = std::thread::spawn(move || radio(theirs, None));
        let (mut from, mut to) = start(ours).unwrap();
        for command in [&[10][..], &[7; 163]] {
            to.write_all(&frame::encode(frame::TO_RADIO, command)).unwrap();
            let (mut got, mut d, mut buf) = (vec![], Decoder::new(frame::FROM_RADIO), [0; 50]);
            while got.is_empty() {
                let n = from.read(&mut buf).unwrap();
                d.push(&buf[..n], |f| got = f.to_vec());
            }
            assert_eq!(got, [&[0xAA], command].concat());
        }
        // Longer than the radio accepts: an error, not a cut-off message
        assert!(to.write_all(&frame::encode(frame::TO_RADIO, &[7; 174])).is_err());
        // Silence is not the end of the connection
        let quiet = from.read(&mut [0; 50]).unwrap_err().kind();
        assert!(matches!(quiet, io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut));
        drop((from, to));
        t.join().unwrap();
    }

    #[test]
    fn says_what_is_wrong() {
        let (ours, theirs) = pair();
        std::thread::spawn(move || radio(theirs, Some(0x05)));
        assert!(start(ours).err().unwrap().to_string().contains("pair this radio first"));
        // A pair of headphones, say
        let (ours, theirs) = pair();
        std::thread::spawn(move || {
            let mut buf = [0; 64];
            while theirs.recv(&mut buf).is_ok() {
                theirs.send(&[ERROR, buf[0], 0, 0, NOTHING_FOUND]).unwrap();
            }
        });
        assert!(start(ours).err().unwrap().to_string().contains("not a MeshCore"));
    }

    #[test]
    fn addresses() {
        assert_eq!(address("F4:12:FA:01:02:0a"), Some([0x0A, 2, 1, 0xFA, 0x12, 0xF4]));
        for s in ["", "F4:12:FA:01:02", "F4:12:FA:01:02:03:04", "F4-12-FA-01-02-03", "G4:12:FA:01:02:03", "+4:12:FA:01:02:03"] {
            assert_eq!(address(s), None, "{s}");
        }
    }
}
