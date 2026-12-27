//! Companion radio commands and responses (MeshCore companion protocol v3+).

pub type PubKey = [u8; 32];
pub type Prefix = [u8; 6];

/// Contact types, from the advert flags.
pub const TYPE_CHAT: u8 = 1;
pub const TYPE_REPEATER: u8 = 2;
pub const TYPE_ROOM: u8 = 3;

/// The radio stores this as the path length when it has no route to a contact.
pub const NO_PATH: u8 = 0xFF;

/// Frames at or above this code are pushed by the radio, not replies.
pub const PUSH: u8 = 0x80;
pub const PUSH_RX_LOG: u8 = 0x88;

/// Command builders. Each returns one frame payload.
pub mod cmd {
    use super::{Prefix, PubKey};

    fn with_key(code: u8, key: &PubKey) -> Vec<u8> {
        let mut v = vec![code];
        v.extend_from_slice(key);
        v
    }

    /// Also tells the radio which protocol version we understand.
    pub fn device_query() -> Vec<u8> {
        vec![22, 3]
    }
    pub fn app_start() -> Vec<u8> {
        let mut v = vec![1, 0, 0, 0, 0, 0, 0, 0];
        v.extend_from_slice(b"meshbbs");
        v
    }
    pub fn get_contacts(since: u32) -> Vec<u8> {
        let mut v = vec![4];
        v.extend_from_slice(&since.to_le_bytes());
        v
    }
    pub fn set_time(unix: u32) -> Vec<u8> {
        let mut v = vec![6];
        v.extend_from_slice(&unix.to_le_bytes());
        v
    }
    pub fn advert(flood: bool) -> Vec<u8> {
        vec![7, flood as u8]
    }
    pub fn set_name(name: &str) -> Vec<u8> {
        let mut v = vec![8];
        v.extend_from_slice(name.as_bytes());
        v
    }
    pub fn sync_next() -> Vec<u8> {
        vec![10]
    }
    pub fn set_radio(freq_khz: u32, bw_hz: u32, sf: u8, cr: u8) -> Vec<u8> {
        let mut v = vec![11];
        v.extend_from_slice(&freq_khz.to_le_bytes());
        v.extend_from_slice(&bw_hz.to_le_bytes());
        v.extend_from_slice(&[sf, cr]);
        v
    }
    pub fn set_tx_power(dbm: u8) -> Vec<u8> {
        vec![12, dbm]
    }
    pub fn reset_path(key: &PubKey) -> Vec<u8> {
        with_key(13, key)
    }
    pub fn get_contact(key: &PubKey) -> Vec<u8> {
        with_key(30, key)
    }
    pub fn stats(kind: u8) -> Vec<u8> {
        vec![56, kind]
    }
    pub fn send_text(to: &Prefix, unix: u32, attempt: u8, text: &str) -> Vec<u8> {
        let mut v = vec![2, 0, attempt];
        v.extend_from_slice(&unix.to_le_bytes());
        v.extend_from_slice(to);
        v.extend_from_slice(text.as_bytes());
        v
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Contact {
    pub key: PubKey,
    pub kind: u8,
    /// Marked as a favourite. Only someone holding the radio can do that.
    pub starred: bool,
    pub path_len: u8,
    pub name: String,
    pub last_advert: u32,
    /// Where its own advert says it is, in millionths of a degree.
    pub place: Option<(i32, i32)>,
    pub lastmod: u32,
}

#[derive(Debug, Clone, PartialEq)]
pub struct InText {
    pub from: Prefix,
    /// `None` when the message came by a direct route.
    pub hops: Option<u8>,
    pub snr4: Option<i8>,
    pub kind: u8,
    pub sent_at: u32,
    pub text: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct SelfInfo {
    pub key: PubKey,
    pub name: String,
    pub freq_khz: u32,
    pub bw_hz: u32,
    pub sf: u8,
    pub cr: u8,
}

#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct RadioStats {
    pub noise: i16,
    pub tx_air: u32,
    pub rx_air: u32,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Frame {
    Ok,
    Err(u8),
    ContactsStart,
    Contact(Contact),
    ContactsEnd(u32),
    SelfInfo(SelfInfo),
    Sent { flood: bool, ack: u32, timeout_ms: u32 },
    Text(InText),
    /// A queued message we don't use (channel text or data).
    OtherMessage,
    NoMoreMessages,
    DeviceInfo { protocol: u8, model: String, version: String },
    StatsCore { uptime: u32 },
    StatsRadio(RadioStats),
    StatsPackets { recv: u32, errors: Option<u32> },
    AdvertHeard(PubKey),
    PathUpdated(PubKey),
    Confirmed { ack: u32, rtt_ms: u32 },
    MessagesWaiting,
    NewAdvert(Contact),
    ContactsFull,
    Other(u8),
}

fn u32le(b: &[u8]) -> u32 {
    u32::from_le_bytes([b[0], b[1], b[2], b[3]])
}

fn key(b: &[u8]) -> PubKey {
    let mut k = [0; 32];
    k.copy_from_slice(&b[..32]);
    k
}

/// Text up to the first NUL. Names come from strangers' adverts, so control
/// characters are removed before they can reach a terminal, log or reply.
fn clean(b: &[u8]) -> String {
    let end = b.iter().position(|&c| c == 0).unwrap_or(b.len());
    String::from_utf8_lossy(&b[..end])
        .chars()
        .filter(|c| !c.is_control())
        .collect::<String>()
        .trim()
        .to_string()
}

fn contact(f: &[u8]) -> Option<Contact> {
    if f.len() < 148 {
        return None;
    }
    Some(Contact {
        key: key(&f[1..]),
        kind: f[33],
        starred: f[34] & 1 == 1,
        path_len: f[35],
        name: clean(&f[100..132]),
        last_advert: u32le(&f[132..]),
        place: match (u32le(&f[136..]) as i32, u32le(&f[140..]) as i32) {
            (0, 0) => None,
            (lat, lon) => (lat.abs() <= 90_000_000 && lon.abs() <= 180_000_000).then_some((lat, lon)),
        },
        lastmod: u32le(&f[144..]),
    })
}

fn text(f: &[u8], at: usize, snr4: Option<i8>) -> Option<InText> {
    let b = f.get(at..)?;
    if b.len() < 12 {
        return None;
    }
    let mut from = [0; 6];
    from.copy_from_slice(&b[..6]);
    let kind = b[7];
    // Signed messages carry four extra bytes before the text.
    let body = b.get(if kind == 2 { 16 } else { 12 }..)?;
    let end = body.iter().position(|&c| c == 0).unwrap_or(body.len());
    Some(InText {
        from,
        hops: (b[6] != 0xFF).then_some(b[6] & 0x3F),
        snr4,
        kind,
        sent_at: u32le(&b[8..]),
        text: String::from_utf8_lossy(&body[..end]).into_owned(),
    })
}

/// Decode one frame. Returns `None` if it is empty or too short for its type.
pub fn parse(f: &[u8]) -> Option<Frame> {
    let code = *f.first()?;
    let need = |n: usize| (f.len() >= n).then_some(());
    Some(match code {
        0 => Frame::Ok,
        1 => Frame::Err(f.get(1).copied().unwrap_or(0)),
        2 => Frame::ContactsStart,
        3 => Frame::Contact(contact(f)?),
        4 => Frame::ContactsEnd(if f.len() >= 5 { u32le(&f[1..]) } else { 0 }),
        5 => {
            need(58)?;
            Frame::SelfInfo(SelfInfo {
                key: key(&f[4..]),
                freq_khz: u32le(&f[48..]),
                bw_hz: u32le(&f[52..]),
                sf: f[56],
                cr: f[57],
                name: clean(&f[58..]),
            })
        }
        6 => {
            need(10)?;
            Frame::Sent { flood: f[1] == 1, ack: u32le(&f[2..]), timeout_ms: u32le(&f[6..]) }
        }
        7 => Frame::Text(text(f, 1, None)?),
        16 => Frame::Text(text(f, 4, Some(*f.get(1)? as i8))?),
        8 | 17 | 27 => Frame::OtherMessage,
        10 => Frame::NoMoreMessages,
        13 => {
            need(2)?;
            let field = |a: usize, b: usize| f.get(a..b).map(clean).unwrap_or_default();
            Frame::DeviceInfo { protocol: f[1], model: field(20, 60), version: field(60, 80) }
        }
        24 => match *f.get(1)? {
            0 => {
                need(11)?;
                Frame::StatsCore { uptime: u32le(&f[4..]) }
            }
            1 => {
                need(14)?;
                Frame::StatsRadio(RadioStats {
                    noise: i16::from_le_bytes([f[2], f[3]]),
                    tx_air: u32le(&f[6..]),
                    rx_air: u32le(&f[10..]),
                })
            }
            2 => {
                need(26)?;
                Frame::StatsPackets {
                    recv: u32le(&f[2..]),
                    errors: (f.len() >= 30).then(|| u32le(&f[26..])),
                }
            }
            _ => Frame::Other(code),
        },
        0x80 => {
            need(33)?;
            Frame::AdvertHeard(key(&f[1..]))
        }
        0x81 => {
            need(33)?;
            Frame::PathUpdated(key(&f[1..]))
        }
        0x82 => {
            need(9)?;
            Frame::Confirmed { ack: u32le(&f[1..]), rtt_ms: u32le(&f[5..]) }
        }
        0x83 => Frame::MessagesWaiting,
        0x8A => Frame::NewAdvert(contact(f)?),
        0x90 => Frame::ContactsFull,
        c => Frame::Other(c),
    })
}

pub fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

pub fn unhex(s: &str) -> Option<Vec<u8>> {
    if s.len() % 2 != 0 || !s.is_ascii() {
        return None;
    }
    (0..s.len()).step_by(2).map(|i| u8::from_str_radix(&s[i..i + 2], 16).ok()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_v3_text_and_direct_marker() {
        let mut f = vec![16, 0xF0, 0, 0];
        f.extend([1, 2, 3, 4, 5, 6, 0xFF, 0]);
        f.extend(1000u32.to_le_bytes());
        f.extend(b"cze\xc5\x9b\xc4\x87\0\0");
        let Some(Frame::Text(t)) = parse(&f) else { panic!() };
        assert_eq!((t.from, t.hops, t.snr4), ([1, 2, 3, 4, 5, 6], None, Some(-16)));
        assert_eq!((t.sent_at, t.text.as_str()), (1000, "cześć"));
    }

    #[test]
    fn short_frames_are_rejected_not_panicking() {
        for code in 0..=255u8 {
            for len in 0..40 {
                let mut f = vec![code];
                f.resize(1 + len, 1);
                let _ = parse(&f);
            }
        }
        assert_eq!(parse(&[]), None);
        assert_eq!(parse(&[6, 0, 0]), None);
    }

    #[test]
    fn names_lose_control_characters() {
        let mut f = vec![3u8; 1];
        f.resize(148, 0);
        f[100..112].copy_from_slice(b"Eve\x1b[2J\nroot");
        let Some(Frame::Contact(c)) = parse(&f) else { panic!() };
        assert_eq!(c.name, "Eve[2Jroot");
    }
}
