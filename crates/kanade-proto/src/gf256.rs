//! Arithmetic in GF(2^8) with the reducing polynomial x^8+x^4+x^3+x^2+1.

const POLY: u16 = 0x11d;

/// `EXP[i] = 2^i`, written twice so that a sum of two logarithms needs no
/// reduction.
const EXP: [u8; 510] = {
    let mut t = [0u8; 510];
    let mut x = 1u16;
    let mut i = 0;
    while i < 255 {
        t[i] = x as u8;
        t[i + 255] = x as u8;
        x <<= 1;
        if x & 0x100 != 0 {
            x ^= POLY;
        }
        i += 1;
    }
    t
};

const LOG: [u8; 256] = {
    let mut t = [0u8; 256];
    let mut i = 0;
    while i < 255 {
        t[EXP[i] as usize] = i as u8;
        i += 1;
    }
    t
};

pub(crate) const fn mul(a: u8, b: u8) -> u8 {
    if a == 0 || b == 0 {
        return 0;
    }
    EXP[LOG[a as usize] as usize + LOG[b as usize] as usize]
}

/// The multiplicative inverse. Zero has none and maps to zero.
pub(crate) const fn inv(a: u8) -> u8 {
    if a == 0 {
        return 0;
    }
    EXP[255 - LOG[a as usize] as usize]
}

/// `dst[i] += c * src[i]` over the common length.
pub(crate) fn add_scaled(dst: &mut [u8], src: &[u8], c: u8) {
    match c {
        0 => {}
        1 => {
            for (d, s) in dst.iter_mut().zip(src) {
                *d ^= s;
            }
        }
        _ => {
            let (low, high) = nibble_products(c);
            for (d, s) in dst.iter_mut().zip(src) {
                *d ^= low[usize::from(s & 15)] ^ high[usize::from(s >> 4)];
            }
        }
    }
}

/// `row[i] *= c`.
pub(crate) fn scale(row: &mut [u8], c: u8) {
    if c == 1 {
        return;
    }
    let (low, high) = nibble_products(c);
    for x in row {
        *x = low[usize::from(*x & 15)] ^ high[usize::from(*x >> 4)];
    }
}

/// `c * n` and `c * (n << 4)` for every nibble `n`.
fn nibble_products(c: u8) -> ([u8; 16], [u8; 16]) {
    let mut low = [0; 16];
    let mut high = [0; 16];
    for n in 0..16u8 {
        low[usize::from(n)] = mul(c, n);
        high[usize::from(n)] = mul(c, n << 4);
    }
    (low, high)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Schoolbook multiplication, the definition the tables must agree with.
    fn slow_mul(mut a: u8, mut b: u8) -> u8 {
        let mut out = 0;
        while b != 0 {
            if b & 1 != 0 {
                out ^= a;
            }
            let carry = a & 0x80 != 0;
            a <<= 1;
            if carry {
                a ^= POLY as u8;
            }
            b >>= 1;
        }
        out
    }

    #[test]
    fn tables_match_the_definition() {
        for a in 0..=255 {
            for b in 0..=255 {
                assert_eq!(mul(a, b), slow_mul(a, b), "{a} * {b}");
            }
            if a != 0 {
                assert_eq!(mul(a, inv(a)), 1, "inverse of {a}");
            }
        }
        assert_eq!(inv(0), 0);
    }

    #[test]
    fn row_operations_match_the_scalar_ones() {
        let src: Vec<u8> = (0..=255).collect();
        for c in [0, 1, 2, 0x1d, 0x80, 0xff] {
            let mut sum = vec![0x5a; 256];
            add_scaled(&mut sum, &src, c);
            let mut product = src.clone();
            if c != 0 {
                scale(&mut product, c);
                assert!(product.iter().zip(&src).all(|(p, s)| *p == mul(c, *s)));
            }
            assert!(sum.iter().zip(&src).all(|(x, s)| *x == 0x5a ^ mul(c, *s)));
        }
    }
}
