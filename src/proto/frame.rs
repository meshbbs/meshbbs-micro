//! Serial framing used by MeshCore companion radios over USB and TCP.
//!
//! Host to radio: `<`, length (u16 LE), payload. Radio to host: the same with `>`.

/// Largest payload the firmware will send or accept.
pub const MAX_FRAME: usize = 176;

pub const TO_RADIO: u8 = b'<';
pub const FROM_RADIO: u8 = b'>';

pub fn encode(marker: u8, payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(payload.len() + 3);
    out.push(marker);
    out.extend_from_slice(&(payload.len() as u16).to_le_bytes());
    out.extend_from_slice(payload);
    out
}

enum State {
    Idle,
    Len1,
    Len2,
    Body,
}

/// Incremental frame decoder. Tolerates console text mixed into the stream.
pub struct Decoder {
    marker: u8,
    state: State,
    len: usize,
    buf: Vec<u8>,
}

impl Decoder {
    pub fn new(marker: u8) -> Self {
        Decoder { marker, state: State::Idle, len: 0, buf: Vec::with_capacity(MAX_FRAME) }
    }

    pub fn push(&mut self, data: &[u8], mut on_frame: impl FnMut(&[u8])) {
        for &b in data {
            match self.state {
                State::Idle => {
                    if b == self.marker {
                        self.state = State::Len1;
                    }
                }
                State::Len1 => {
                    self.len = b as usize;
                    self.state = State::Len2;
                }
                State::Len2 => {
                    self.len |= (b as usize) << 8;
                    self.buf.clear();
                    // An impossible length means the marker was stray text.
                    self.state = if self.len == 0 || self.len > MAX_FRAME {
                        State::Idle
                    } else {
                        State::Body
                    };
                }
                State::Body => {
                    self.buf.push(b);
                    if self.buf.len() == self.len {
                        on_frame(&self.buf);
                        self.state = State::Idle;
                    }
                }
            }
        }
    }

    /// Drop a half-received frame. Called when the line goes quiet mid-frame,
    /// so stray text that looked like a header can't swallow the next frame.
    pub fn reset(&mut self) {
        self.state = State::Idle;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn collect(d: &mut Decoder, data: &[u8]) -> Vec<Vec<u8>> {
        let mut v = Vec::new();
        d.push(data, |f| v.push(f.to_vec()));
        v
    }

    #[test]
    fn round_trip_split_across_reads() {
        let bytes = encode(FROM_RADIO, &[1, 2, 3, b'>', 5]);
        let mut d = Decoder::new(FROM_RADIO);
        let mut got = Vec::new();
        for b in bytes {
            got.extend(collect(&mut d, &[b]));
        }
        assert_eq!(got, vec![vec![1, 2, 3, b'>', 5]]);
    }

    #[test]
    fn skips_console_text_and_impossible_lengths() {
        let mut d = Decoder::new(FROM_RADIO);
        let mut data = b"boot ok\r\n>\xff\xff".to_vec();
        data.extend(encode(FROM_RADIO, &[9]));
        assert_eq!(collect(&mut d, &data), vec![vec![9]]);
    }

    #[test]
    fn reset_recovers_from_a_fake_header() {
        let mut d = Decoder::new(FROM_RADIO);
        assert!(collect(&mut d, &[b'>', 50, 0, 1, 2]).is_empty());
        d.reset();
        assert_eq!(collect(&mut d, &encode(FROM_RADIO, &[7])), vec![vec![7]]);
    }
}
