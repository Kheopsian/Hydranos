/// From this many bytes, `process` works on a table of 32-bit entries and eight
/// bytes at a time: about twice as fast on a 16 KiB block. Below, building the
/// table costs more than it saves.
const WIDE_MIN: usize = 1024;

/// Minimal RC4 stream cipher implementation.
pub struct Rc4 {
    s: [u8; 256],
    i: u8,
    j: u8,
}

impl Rc4 {
    pub fn new(key: &[u8]) -> Self {
        let mut s = [0u8; 256];
        for (i, v) in s.iter_mut().enumerate() {
            *v = i as u8;
        }
        let mut j: u8 = 0;
        for i in 0..256 {
            j = j.wrapping_add(s[i]).wrapping_add(key[i % key.len()]);
            s.swap(i, j as usize);
        }
        Rc4 { s, i: 0, j: 0 }
    }

    /// Discard the first `n` bytes of the keystream (required by MSE: discard 1024).
    pub fn discard(&mut self, n: usize) {
        for _ in 0..n {
            self.next_byte();
        }
    }

    fn next_byte(&mut self) -> u8 {
        self.i = self.i.wrapping_add(1);
        self.j = self.j.wrapping_add(self.s[self.i as usize]);
        self.s.swap(self.i as usize, self.j as usize);
        self.s[(self.s[self.i as usize].wrapping_add(self.s[self.j as usize])) as usize]
    }

    /// Encrypt/decrypt in place (XOR with keystream).
    pub fn process(&mut self, data: &mut [u8]) {
        if data.len() < WIDE_MIN {
            for b in data.iter_mut() {
                *b ^= self.next_byte();
            }
            return;
        }
        // Widened for the length of the call only: kept wide, the two states
        // would add 1.5 KiB to every encrypted connection.
        let mut s: [u32; 256] = std::array::from_fn(|n| self.s[n] as u32);
        let (mut i, mut j) = (self.i, self.j);
        let mut step = || {
            i = i.wrapping_add(1);
            let a = s[i as usize];
            j = j.wrapping_add(a as u8);
            let b = s[j as usize];
            s[i as usize] = b;
            s[j as usize] = a;
            s[(a.wrapping_add(b) as u8) as usize] as u8
        };
        let (words, rest) = data.as_chunks_mut::<8>();
        for w in words {
            for (b, k) in w
                .iter_mut()
                .zip(std::array::from_fn::<u8, 8, _>(|_| step()))
            {
                *b ^= k;
            }
        }
        for b in rest {
            *b ^= step();
        }
        self.i = i;
        self.j = j;
        for (n, w) in self.s.iter_mut().zip(s) {
            *n = w as u8;
        }
    }

    /// Encrypt/decrypt, returning new buffer.
    pub fn process_bytes(&mut self, data: &[u8]) -> Vec<u8> {
        let mut out = data.to_vec();
        self.process(&mut out);
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// RFC 6229, 40-bit key 0x0102030405: the keystream at offsets 0 and 4096,
    /// the second one reached through the wide path.
    #[test]
    fn keystream_matches_rfc_6229() {
        let mut out = vec![0u8; 4112];
        Rc4::new(&[1, 2, 3, 4, 5]).process(&mut out);
        assert_eq!(
            out[..16],
            [
                0xb2, 0x39, 0x63, 0x05, 0xf0, 0x3d, 0xc0, 0x27, 0xcc, 0xc3, 0x52, 0x4a, 0x0a, 0x11,
                0x18, 0xa8
            ]
        );
        assert_eq!(
            out[4096..],
            [
                0xff, 0x25, 0xb5, 0x89, 0x95, 0x99, 0x67, 0x07, 0xe5, 0x1f, 0xbd, 0xf0, 0x8b, 0x34,
                0xd8, 0x75
            ]
        );
    }

    /// The two paths are one cipher: whatever the cuts, short or long, aligned
    /// on eight bytes or not, the stream is the one made byte by byte.
    #[test]
    fn any_cut_gives_the_same_stream() {
        let key = b"0123456789abcdefghij";
        let mut one = Rc4::new(key);
        let mut cut = Rc4::new(key);
        for len in [
            1,
            WIDE_MIN - 1,
            WIDE_MIN,
            13,
            WIDE_MIN + 1,
            16397,
            0,
            7,
            WIDE_MIN + 7,
            65536,
            3,
        ] {
            let plain: Vec<u8> = (0..len).map(|n| (n * 31) as u8).collect();
            let want: Vec<u8> = plain.iter().map(|b| b ^ one.next_byte()).collect();
            assert_eq!(cut.process_bytes(&plain), want, "cut of {len} bytes");
        }
    }
}
