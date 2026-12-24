//! Random linear coding of one generation.
//!
//! A generation is up to [`MAX_SOURCES`] datagrams. Each becomes a *symbol*:
//! its length as a big-endian `u16`, the bytes, and zeros up to the symbol
//! length of the generation. A repair symbol is a linear combination of all
//! of them; any `k` independent sources and repairs give back all `k`.

use super::wire::{LENGTH_PREFIX, MAX_SOURCES};
use crate::gf256;

pub(super) type Coefficients = [u8; MAX_SOURCES];

/// Write `datagram` as a symbol. `symbol` is `LENGTH_PREFIX + datagram.len()`
/// bytes or longer.
pub(super) fn write_symbol(datagram: &[u8], symbol: &mut [u8]) {
    let (length, rest) = symbol.split_at_mut(LENGTH_PREFIX);
    length.copy_from_slice(&(datagram.len() as u16).to_be_bytes());
    let (body, zeros) = rest.split_at_mut(datagram.len());
    body.copy_from_slice(datagram);
    zeros.fill(0);
}

/// The datagram inside a rebuilt symbol, if the symbol is well formed.
pub(super) fn read_symbol(symbol: &[u8]) -> Option<&[u8]> {
    let (length, rest) = symbol.split_at_checked(LENGTH_PREFIX)?;
    let length = usize::from(u16::from_be_bytes([length[0], length[1]]));
    let (body, zeros) = rest.split_at_checked(length)?;
    zeros.iter().all(|b| *b == 0).then_some(body)
}

/// `sum(coefficients[i] * symbol(datagrams[i]))`, appended to `out`.
pub(super) fn combine(
    coefficients: &Coefficients,
    datagrams: &[Vec<u8>],
    symbol_len: usize,
    out: &mut Vec<u8>,
) {
    let start = out.len();
    out.resize(start + symbol_len, 0);
    let sum = &mut out[start..];
    for (c, d) in coefficients.iter().zip(datagrams) {
        // Two pieces instead of a padded copy: adding zeros changes nothing.
        let (length, body) = sum.split_at_mut(LENGTH_PREFIX);
        gf256::add_scaled(length, &(d.len() as u16).to_be_bytes(), *c);
        gf256::add_scaled(body, d, *c);
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Step {
    /// Linearly dependent on what was known already.
    Useless,
    Useful,
    /// Every source is now known.
    Solved,
}

#[derive(Debug)]
struct Row {
    coefficients: Coefficients,
    symbol: Vec<u8>,
}

/// Incremental Gauss-Jordan elimination over one generation.
///
/// Row `p`, when present, has a one in column `p` and a zero in the pivot
/// column of every other row.
#[derive(Debug)]
pub(super) struct Solver {
    sources: usize,
    rows: [Option<Row>; MAX_SOURCES],
    rank: usize,
}

impl Solver {
    pub(super) fn new(sources: usize) -> Self {
        debug_assert!((1..=MAX_SOURCES).contains(&sources));
        Self {
            sources,
            rows: Default::default(),
            rank: 0,
        }
    }

    pub(super) fn is_solved(&self) -> bool {
        self.rank == self.sources
    }

    pub(super) fn add_source(&mut self, index: usize, symbol: Vec<u8>) -> Step {
        let mut coefficients = [0; MAX_SOURCES];
        coefficients[index] = 1;
        self.add(coefficients, symbol)
    }

    /// Add one equation. Every symbol of a generation has the same length.
    pub(super) fn add(&mut self, mut coefficients: Coefficients, mut symbol: Vec<u8>) -> Step {
        if self.is_solved() {
            return Step::Useless;
        }
        for (pivot, row) in self.rows.iter().enumerate() {
            let c = coefficients[pivot];
            if let (Some(row), true) = (row, c != 0) {
                gf256::add_scaled(&mut coefficients, &row.coefficients, c);
                gf256::add_scaled(&mut symbol, &row.symbol, c);
            }
        }
        let Some(pivot) = coefficients[..self.sources].iter().position(|c| *c != 0) else {
            return Step::Useless;
        };
        let normal = gf256::inv(coefficients[pivot]);
        gf256::scale(&mut coefficients, normal);
        gf256::scale(&mut symbol, normal);
        for row in self.rows.iter_mut().flatten() {
            let c = row.coefficients[pivot];
            gf256::add_scaled(&mut row.coefficients, &coefficients, c);
            gf256::add_scaled(&mut row.symbol, &symbol, c);
        }
        self.rows[pivot] = Some(Row {
            coefficients,
            symbol,
        });
        self.rank += 1;
        if self.is_solved() {
            Step::Solved
        } else {
            Step::Useful
        }
    }

    /// The symbol of source `index`. Meaningful once solved.
    pub(super) fn symbol(&self, index: usize) -> Option<&[u8]> {
        self.rows
            .get(index)?
            .as_ref()
            .map(|row| row.symbol.as_slice())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A small deterministic byte generator (xorshift), for tests only.
    pub(crate) fn entropy(mut seed: u64) -> impl FnMut() -> u8 {
        move || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed >> 24) as u8
        }
    }

    fn datagrams(k: usize, next: &mut impl FnMut() -> u8) -> Vec<Vec<u8>> {
        (0..k)
            .map(|i| (0..40 + i * 7).map(|_| next()).collect())
            .collect()
    }

    #[test]
    fn symbols_round_trip_and_reject_damage() {
        let mut symbol = vec![0xee; 10];
        write_symbol(b"abc", &mut symbol);
        assert_eq!(symbol, b"\0\x03abc\0\0\0\0\0");
        assert_eq!(read_symbol(&symbol), Some(&b"abc"[..]));
        symbol[9] = 1;
        assert_eq!(read_symbol(&symbol), None, "padding must be zero");
        assert_eq!(read_symbol(b"\0\x09abc"), None, "length past the end");
        assert_eq!(read_symbol(b"\0"), None);
    }

    /// Whatever subset of sources is lost, as many random repairs as losses
    /// (plus the rare extra for a dependent draw) bring them all back.
    #[test]
    fn every_loss_pattern_is_solved() {
        let mut next = entropy(0x9e37_79b9_7f4a_7c15);
        for k in 1..=MAX_SOURCES {
            let sources = datagrams(k, &mut next);
            let symbol_len = LENGTH_PREFIX + sources.iter().map(Vec::len).max().unwrap();
            for lost in 1u32..1 << k {
                let mut solver = Solver::new(k);
                for (i, d) in sources.iter().enumerate() {
                    if lost & (1 << i) == 0 {
                        let mut symbol = vec![0; symbol_len];
                        write_symbol(d, &mut symbol);
                        assert_eq!(solver.add_source(i, symbol), Step::Useful);
                    }
                }
                let mut repairs = 0;
                while !solver.is_solved() {
                    let mut c = [0; MAX_SOURCES];
                    c[..k].fill_with(&mut next);
                    let mut symbol = Vec::new();
                    combine(&c, &sources, symbol_len, &mut symbol);
                    solver.add(c, symbol);
                    repairs += 1;
                    assert!(repairs <= lost.count_ones() + 4);
                }
                for (i, d) in sources.iter().enumerate() {
                    let symbol = solver.symbol(i).unwrap();
                    assert_eq!(read_symbol(symbol), Some(d.as_slice()));
                }
            }
        }
    }

    #[test]
    fn dependent_equations_are_reported() {
        let sources = [b"first".to_vec(), b"second".to_vec()];
        let mut solver = Solver::new(2);
        let mut c = [0; MAX_SOURCES];
        c[..2].copy_from_slice(&[3, 7]);
        let mut symbol = Vec::new();
        combine(&c, &sources, 8, &mut symbol);
        assert_eq!(solver.add(c, symbol.clone()), Step::Useful);
        assert_eq!(solver.add(c, symbol), Step::Useless);
        assert_eq!(solver.add([0; MAX_SOURCES], vec![0; 8]), Step::Useless);
        assert_eq!(solver.bytes(), 8);
    }
}
