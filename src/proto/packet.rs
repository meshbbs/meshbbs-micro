//! Over-the-air packet header parsing, for the receive log.

pub const ADVERT: u8 = 4;
pub const GROUP_TEXT: u8 = 5;
pub const GROUP_DATA: u8 = 6;

pub const MAX_PATH: usize = 64;
pub const MAX_PAYLOAD: usize = 184;

/// The radio can't log packets longer than this: they don't fit in a frame.
pub const MAX_LOGGED: usize = super::frame::MAX_FRAME - 3;

#[derive(Debug, PartialEq)]
pub struct Packet<'a> {
    pub flood: bool,
    pub kind: u8,
    pub version: u8,
    /// Bytes per repeater hash: 1, 2 or 3.
    pub width: u8,
    pub hops: u8,
    pub path: &'a [u8],
    pub payload: &'a [u8],
}

#[derive(Debug, PartialEq, Clone, Copy)]
pub enum Malformed {
    Truncated,
    HashSize,
    PathTooLong,
    PayloadSize,
}

pub fn parse(raw: &[u8]) -> Result<Packet<'_>, Malformed> {
    let header = *raw.first().ok_or(Malformed::Truncated)?;
    let route = header & 3;
    // Route types 0 and 3 carry four bytes of region codes.
    let at = if route == 0 || route == 3 { 5 } else { 1 };
    let len = *raw.get(at).ok_or(Malformed::Truncated)?;
    let width = (len >> 6) + 1;
    let hops = len & 0x3F;
    if width == 4 {
        return Err(Malformed::HashSize);
    }
    let bytes = width as usize * hops as usize;
    if bytes > MAX_PATH {
        return Err(Malformed::PathTooLong);
    }
    let path = raw.get(at + 1..at + 1 + bytes).ok_or(Malformed::Truncated)?;
    let payload = &raw[at + 1 + bytes..];
    if payload.is_empty() || payload.len() > MAX_PAYLOAD {
        return Err(Malformed::PayloadSize);
    }
    Ok(Packet {
        flood: route < 2,
        kind: (header >> 2) & 0x0F,
        version: header >> 6,
        width,
        hops,
        path,
        payload,
    })
}

/// Node type from an advert payload: key (32), time (4), signature (64), flags.
pub fn advert_type(payload: &[u8]) -> Option<u8> {
    payload.get(100).map(|f| f & 0x0F)
}

/// Estimated time on air in milliseconds (Semtech LoRa formula, explicit
/// header, CRC on, and MeshCore's preamble: 32 symbols up to SF8, then 16).
pub fn airtime_ms(len: usize, sf: u8, bw_hz: u32, cr: u8) -> u32 {
    if bw_hz == 0 || !(5..=12).contains(&sf) {
        return 0;
    }
    let sym = (1u32 << sf) as f64 * 1000.0 / bw_hz as f64;
    let sf = sf as f64;
    let low_rate = if sym > 16.0 { 2.0 } else { 0.0 };
    let bits = 8.0 * len as f64 - 4.0 * sf + 28.0 + 16.0;
    let blocks = (bits / (4.0 * (sf - low_rate))).ceil().max(0.0);
    let preamble = if sf <= 8.0 { 32.0 } else { 16.0 };
    ((preamble + 4.25 + 8.0 + blocks * cr.clamp(5, 8) as f64) * sym).ceil() as u32
}

#[cfg(test)]
mod tests {
    use super::*;

    fn raw(header: u8, codes: &[u8], len: u8, path: &[u8], payload: &[u8]) -> Vec<u8> {
        [&[header], codes, &[len], path, payload].concat()
    }

    #[test]
    fn zero_hop_flood() {
        let r = raw(0b0001_0101, &[], 0, &[], &[1, 2]);
        let p = parse(&r).unwrap();
        assert_eq!((p.flood, p.kind, p.hops, p.width), (true, GROUP_TEXT, 0, 1));
        assert_eq!(p.payload, [1, 2]);
    }

    #[test]
    fn hash_widths_and_region_codes() {
        for w in 1..=3u8 {
            let path = vec![7; 2 * w as usize];
            let r = raw(0b0001_0000, &[9; 4], ((w - 1) << 6) | 2, &path, &[1]);
            let p = parse(&r).unwrap();
            assert_eq!((p.flood, p.kind, p.width, p.hops), (true, ADVERT, w, 2));
            assert_eq!(p.path, path);
        }
        let r = raw(0b0000_1011, &[9; 4], 0, &[], &[1]);
        assert!(!parse(&r).unwrap().flood);
    }

    #[test]
    fn malformed_packets() {
        assert_eq!(parse(&[]), Err(Malformed::Truncated));
        assert_eq!(parse(&[0b01]), Err(Malformed::Truncated));
        assert_eq!(parse(&[0b00, 1, 2, 3, 4]), Err(Malformed::Truncated));
        assert_eq!(parse(&[0b01, 5, 1, 2]), Err(Malformed::Truncated));
        assert_eq!(parse(&[0b01, 0xC1, 1, 2, 3, 4, 5]), Err(Malformed::HashSize));
        assert_eq!(parse(&[&[0b01, 0xBF][..], &[0; 200]].concat()), Err(Malformed::PathTooLong));
        assert_eq!(parse(&[0b01, 1, 7]), Err(Malformed::PayloadSize));
        assert_eq!(parse(&[&[0b01, 0][..], &[0; 185]].concat()), Err(Malformed::PayloadSize));
    }

    #[test]
    fn airtime_is_plausible() {
        // A full DM on a narrow 62.5 kHz SF8 CR8 preset takes about 1.5 s.
        let t = airtime_ms(170, 8, 62_500, 8);
        assert!((1300..1700).contains(&t), "{t}");
        assert!(airtime_ms(20, 8, 62_500, 8) < t / 4);
        assert_eq!(airtime_ms(20, 8, 0, 8), 0);
    }
}
