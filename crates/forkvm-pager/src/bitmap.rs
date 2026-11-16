//! Fixed-size bitmap over guest page frame numbers.

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Bitmap {
    words: Vec<u64>,
    len: u64,
}

impl Bitmap {
    pub fn new(len: u64) -> Self {
        Bitmap { words: vec![0; len.div_ceil(64) as usize], len }
    }

    pub fn len(&self) -> u64 {
        self.len
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    #[inline]
    pub fn get(&self, i: u64) -> bool {
        debug_assert!(i < self.len);
        self.words[(i / 64) as usize] >> (i % 64) & 1 == 1
    }

    #[inline]
    pub fn set(&mut self, i: u64) {
        assert!(i < self.len, "bit {i} out of range {}", self.len);
        self.words[(i / 64) as usize] |= 1 << (i % 64);
    }

    pub fn set_range(&mut self, start: u64, end: u64) {
        for i in start..end {
            self.set(i);
        }
    }

    pub fn count_ones(&self) -> u64 {
        self.words.iter().map(|w| w.count_ones() as u64).sum()
    }

    /// Indices of set bits in ascending order.
    pub fn iter_ones(&self) -> impl Iterator<Item = u64> + '_ {
        self.words.iter().enumerate().flat_map(|(wi, &w)| {
            let mut w = w;
            std::iter::from_fn(move || {
                if w == 0 {
                    return None;
                }
                let b = w.trailing_zeros() as u64;
                w &= w - 1;
                Some(wi as u64 * 64 + b)
            })
        })
    }

    /// Little-endian byte serialisation, `ceil(len/64)*8` bytes.
    pub fn to_bytes(&self) -> Vec<u8> {
        self.words.iter().flat_map(|w| w.to_le_bytes()).collect()
    }

    pub fn from_bytes(len: u64, bytes: &[u8]) -> Option<Self> {
        let nwords = len.div_ceil(64) as usize;
        if bytes.len() != nwords * 8 {
            return None;
        }
        let words: Vec<u64> = bytes.chunks_exact(8).map(|c| u64::from_le_bytes(c.try_into().unwrap())).collect();
        // Bits beyond `len` must be clear so count_ones() is exact.
        if !len.is_multiple_of(64) {
            if let Some(last) = words.last() {
                if last >> (len % 64) != 0 {
                    return None;
                }
            }
        }
        Some(Bitmap { words, len })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn set_get_iter_roundtrip() {
        let mut b = Bitmap::new(200);
        for i in [0u64, 1, 63, 64, 65, 127, 199] {
            b.set(i);
        }
        assert_eq!(b.count_ones(), 7);
        assert_eq!(b.iter_ones().collect::<Vec<_>>(), vec![0, 1, 63, 64, 65, 127, 199]);
        assert!(!b.get(2) && b.get(199));
        let back = Bitmap::from_bytes(200, &b.to_bytes()).unwrap();
        assert_eq!(b, back);
    }

    #[test]
    fn from_bytes_rejects_bad_input() {
        assert!(Bitmap::from_bytes(65, &[0u8; 8]).is_none()); // wrong length
        let mut bytes = vec![0u8; 8];
        bytes[7] = 0x80; // bit 63 set, but len is 10
        assert!(Bitmap::from_bytes(10, &bytes).is_none());
    }
}
