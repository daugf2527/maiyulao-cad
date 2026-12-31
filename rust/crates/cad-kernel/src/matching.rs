//! Minimum-cost one-to-one assignment. Rows are sources, columns are targets.
use bnum::{cast::As, Int};
use pathfinding::{kuhn_munkres::kuhn_munkres, matrix::Matrix};
use serde::Serialize;
use std::fmt;

/// At most 256^2 entries and 256 augmentations on a square input. Also bound
/// empty rows so a zero-width matrix cannot bypass the allocation budget.
pub const MAX_MATCH_CELLS: usize = 65_536;

#[derive(Debug, PartialEq, Serialize)]
pub struct Pair {
    pub source_index: usize,
    pub target_index: usize,
    pub cost: f64,
}

#[derive(Debug, Default, PartialEq, Serialize)]
pub struct Matching {
    pub pairs: Vec<Pair>,
    pub total_cost: f64,
}

#[derive(Debug, PartialEq, Eq)]
pub enum MatchError {
    Ragged,
    InvalidCost,
    TooLarge,
    TotalOverflow,
}

impl fmt::Display for MatchError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Ragged => f.write_str("costMatrix must be rectangular"),
            Self::InvalidCost => f.write_str("each cost must be a finite non-negative number"),
            Self::TooLarge => write!(
                f,
                "costMatrix exceeds the limit of {MAX_MATCH_CELLS} cells or rows"
            ),
            Self::TotalOverflow => f.write_str("total_cost exceeds the finite number range"),
        }
    }
}

impl std::error::Error for MatchError {}

// A finite binary64 cost is an integer times 2^-1074. It takes at most
// 2098 bits in those units. 2176 bits leave 77 more magnitude bits for
// labels, slack and sums. Using integer weights avoids rounding away a
// deciding edge and keeps even the largest cost below the solver's sentinel.
// bnum sizes `Int<N>` in bytes (it used u64 limbs before 0.14), so state the
// width in bits and check it at compile time.
const EXACT_BITS: u32 = 2176;
type Exact = Int<{ EXACT_BITS as usize / 8 }>;
const _: () = assert!(Exact::BITS == EXACT_BITS);
const FRACTION: u32 = f64::MANTISSA_DIGITS - 1;
const HIDDEN: u64 = 1 << FRACTION;

fn parts(cost: f64) -> (u64, u32) {
    let bits = cost.abs().to_bits();
    let exponent = (bits >> FRACTION) as u32;
    let mantissa = (bits & (HIDDEN - 1)) | if exponent == 0 { 0 } else { HIDDEN };
    (mantissa, exponent.saturating_sub(1))
}

fn exact(cost: f64) -> Exact {
    let (mantissa, shift) = parts(cost);
    mantissa.as_::<Exact>() << shift
}

// Round the sum once to binary64 (nearest, ties to even). The leading bit
// supplies the low exponent bit for normals; subnormals need no shift.
fn rounded_total(total: Exact) -> Result<f64, MatchError> {
    // Reject mathematical overflow even if rounding could hide it.
    if total > exact(f64::MAX) {
        return Err(MatchError::TotalOverflow);
    }
    // A sum of non-negative costs: its magnitude is the value itself.
    let total = total.unsigned_abs();
    let shift = total.bit_width().saturating_sub(f64::MANTISSA_DIGITS);
    // At most 53 significant bits remain, so the cast to u64 is exact.
    let mut leading: u64 = (total >> shift).as_();
    if shift > 0 && total.bit(shift - 1) && (leading & 1 != 0 || total.trailing_zeros() < shift - 1)
    {
        leading += 1;
    }
    Ok(f64::from_bits((u64::from(shift) << FRACTION) + leading))
}

/// Return min(rows, columns) pairs in source order. Ties follow the solver's
/// stable row/column traversal. No row or column is used more than once.
pub fn minimum_cost_matching(costs: &[Vec<f64>]) -> Result<Matching, MatchError> {
    let rows = costs.len();
    let cols = costs.first().map_or(0, Vec::len);
    if rows.saturating_mul(cols.max(1)) > MAX_MATCH_CELLS {
        return Err(MatchError::TooLarge);
    }
    let (mut low, mut high) = (u32::MAX, 0);
    for row in costs {
        if row.len() != cols {
            return Err(MatchError::Ragged);
        }
        for &cost in row {
            if !cost.is_finite() || cost < 0.0 {
                return Err(MatchError::InvalidCost);
            }
            if cost != 0.0 {
                let (_, shift) = parts(cost);
                low = low.min(shift);
                high = high.max(shift);
            }
        }
    }
    if cols == 0 {
        return Ok(Matching::default());
    }

    // Kuhn-Munkres assigns every row, so transpose tall matrices. Maximize
    // negated costs to avoid cloning a second matrix in kuhn_munkres_min.
    let (small, large) = (rows.min(cols), rows.max(cols));
    let original = |(i, j): (usize, usize)| if rows > cols { (j, i) } else { (i, j) };
    let cost_at = |ij| {
        let (i, j) = original(ij);
        costs[i][j]
    };
    // Common case: a common power of two leaves <= 101 significant bits,
    // with room in i128 for all intermediate sums. Zero has no scale.
    let assignment = if small == 1 {
        // A single source or target needs no matrix of wide integer weights.
        let mut best = 0;
        for j in 1..large {
            if cost_at((0, j)) < cost_at((0, best)) {
                best = j;
            }
        }
        vec![best]
    } else if high.saturating_sub(low) <= 48 {
        let weights = Matrix::from_fn(small, large, |ij| {
            let (m, shift) = parts(cost_at(ij));
            -(i128::from(m) << shift.saturating_sub(low))
        });
        kuhn_munkres(&weights).1
    } else {
        let weights = Matrix::from_fn(small, large, |ij| -exact(cost_at(ij)));
        kuhn_munkres(&weights).1
    };
    let mut pairs = Vec::with_capacity(small);
    let mut total = Exact::default();
    for ij in assignment.into_iter().enumerate() {
        let (source_index, target_index) = original(ij);
        let cost = costs[source_index][target_index];
        total += exact(cost);
        pairs.push(Pair {
            source_index,
            target_index,
            cost,
        });
    }
    pairs.sort_unstable_by_key(|pair| pair.source_index);
    Ok(Matching {
        pairs,
        total_cost: rounded_total(total)?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn minimizes_the_sum_not_the_first_edge() {
        let result = minimum_cost_matching(&[vec![1., 2., 9.], vec![1., 8., 6.]]).unwrap();
        assert_eq!(result.total_cost, 3.);
        assert_eq!(
            result.pairs[0],
            Pair {
                source_index: 0,
                target_index: 1,
                cost: 2.
            }
        );
        assert_eq!(
            result.pairs[1],
            Pair {
                source_index: 1,
                target_index: 0,
                cost: 1.
            }
        );
        let tall = minimum_cost_matching(&[vec![9., 9.], vec![1., 2.], vec![1., 8.]]).unwrap();
        assert_eq!(tall.total_cost, 3.);
        assert_eq!(
            tall.pairs[0],
            Pair {
                source_index: 1,
                target_index: 1,
                cost: 2.
            }
        );
        assert_eq!(
            tall.pairs[1],
            Pair {
                source_index: 2,
                target_index: 0,
                cost: 1.
            }
        );
    }

    #[test]
    fn exhaustive_two_by_three_matches_independent_enumeration() {
        for mut code in 0..3_usize.pow(6) {
            let mut rows = vec![vec![0.; 3]; 2];
            for cell in rows.iter_mut().flatten() {
                *cell = (code % 3) as f64;
                code /= 3;
            }
            let mut best = f64::INFINITY;
            for i in 0..3 {
                for j in 0..3 {
                    if i != j {
                        best = best.min(rows[0][i] + rows[1][j]);
                    }
                }
            }
            let columns = (0..3)
                .map(|i| vec![rows[0][i], rows[1][i]])
                .collect::<Vec<_>>();
            for m in [&rows, &columns] {
                let got = minimum_cost_matching(m).unwrap();
                assert_eq!(got.total_cost, best);
                assert_eq!(got.pairs.len(), 2);
                assert!(got.pairs[0].source_index < got.pairs[1].source_index);
                assert_ne!(got.pairs[0].target_index, got.pairs[1].target_index);
                assert_eq!(got, minimum_cost_matching(m).unwrap());
                for p in got.pairs {
                    assert_eq!(p.cost, m[p.source_index][p.target_index]);
                }
            }
        }
    }

    #[test]
    fn one_pair_needs_only_a_linear_scan() {
        let mut row = vec![f64::MAX; MAX_MATCH_CELLS];
        row[10] = f64::from_bits(1);
        row[11] = row[10];
        let wide = minimum_cost_matching(&[row]).unwrap();
        assert_eq!(wide.pairs[0].target_index, 10);
        let tall = minimum_cost_matching(&[vec![9.], vec![2.], vec![2.]]).unwrap();
        assert_eq!(tall.pairs[0].source_index, 1);
        assert_eq!(tall.total_cost, 2.);
    }

    #[test]
    fn invalid_and_empty_inputs() {
        for m in [vec![], vec![vec![], vec![]]] {
            assert_eq!(minimum_cost_matching(&m), Ok(Matching::default()));
        }
        assert_eq!(
            minimum_cost_matching(&[vec![], vec![0.]]),
            Err(MatchError::Ragged)
        );
        for value in [-1., f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            assert_eq!(
                minimum_cost_matching(&[vec![value]]),
                Err(MatchError::InvalidCost)
            );
        }
        assert_eq!(
            minimum_cost_matching(&[vec![0.; MAX_MATCH_CELLS + 1]]),
            Err(MatchError::TooLarge)
        );
        assert_eq!(
            minimum_cost_matching(&vec![vec![]; MAX_MATCH_CELLS + 1]),
            Err(MatchError::TooLarge)
        );
    }

    #[test]
    fn preserves_the_deciding_bit_and_rejects_only_unrepresentable_totals() {
        let tiny = f64::from_bits(1);
        let big = f64::MAX;
        for value in [0., tiny, f64::MIN_POSITIVE, 0.1, 1., big] {
            assert_eq!(rounded_total(exact(value)), Ok(value));
        }
        let got = minimum_cost_matching(&[vec![tiny, 0.], vec![tiny, big]]).unwrap();
        assert_eq!(got.total_cost, tiny);
        assert_eq!(got.pairs[0].target_index, 1);
        let got = minimum_cost_matching(&[vec![0., big], vec![0., big]]).unwrap();
        assert_eq!(got.total_cost, big);
        assert_eq!(
            minimum_cost_matching(&[vec![big, big], vec![big, big]]),
            Err(MatchError::TotalOverflow)
        );
        assert_eq!(
            rounded_total(exact(big) + exact(1.)),
            Err(MatchError::TotalOverflow)
        );
        let next = 1. + f64::EPSILON;
        let half = exact(f64::EPSILON / 2.);
        assert_eq!(rounded_total(exact(1.) + half), Ok(1.));
        assert_eq!(rounded_total(exact(next) + half), Ok(next + f64::EPSILON));
        assert_eq!(rounded_total(exact(1.) + half + exact(tiny)), Ok(next));
        // In binary64 both candidate sums round to 1, but only one has cost exactly 1.
        let got = minimum_cost_matching(&[vec![1., 1.], vec![0., tiny]]).unwrap();
        assert_eq!(got.pairs[0].target_index, 1);
        assert_eq!(got.total_cost, 1.);
    }

    #[test]
    fn exact_width_is_counted_in_bits_and_keeps_headroom() {
        // bnum 0.14 sizes Int<N> in bytes; reading N as u64 limbs would leave
        // only 272 bits and silently wrap the largest costs.
        assert_eq!(Exact::BITS, 34 * u64::BITS);
        let big = exact(f64::MAX);
        assert_eq!(big.unsigned_abs().bit_width(), 2098);
        assert_eq!(exact(f64::from_bits(1)).unsigned_abs().bit_width(), 1);
        // A full 256-row assignment of maximal costs still fits, with sign room
        // for the solver's negated weights.
        let mut sum = Exact::default();
        for _ in 0..256 {
            sum += big;
        }
        assert_eq!(sum, big << 8_u32);
        assert!(-sum < -big);
        assert!(sum.unsigned_abs().bit_width() < Exact::BITS - 1);
        assert_eq!(rounded_total(sum), Err(MatchError::TotalOverflow));
    }
}
