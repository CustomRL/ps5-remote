//! Reed-Solomon erasure recovery for video frames, matching chiaki-ng fec.c,
//! which uses Jerasure's Cauchy code over GF(2^8) (polynomial 0x11d). Units
//! 0..k are data, k..k+m parity; parity row i, column j is 1 / (i ^ (m + j)).
//! Any k surviving units determine the data, so we solve for the missing ones.

use std::sync::OnceLock;

struct Gf {
    exp: [u8; 512],
    log: [u8; 256],
}

fn gf() -> &'static Gf {
    static GF: OnceLock<Gf> = OnceLock::new();
    GF.get_or_init(|| {
        let (mut exp, mut log) = ([0u8; 512], [0u8; 256]);
        let mut x: u16 = 1;
        for i in 0..255 {
            exp[i] = x as u8;
            log[x as usize] = i as u8;
            x <<= 1;
            if x & 0x100 != 0 {
                x ^= 0x11d;
            }
        }
        for i in 255..512 {
            exp[i] = exp[i - 255];
        }
        Gf { exp, log }
    })
}

fn mul(a: u8, b: u8) -> u8 {
    if a == 0 || b == 0 {
        return 0;
    }
    let g = gf();
    g.exp[g.log[a as usize] as usize + g.log[b as usize] as usize]
}

fn inv(a: u8) -> u8 {
    let g = gf();
    g.exp[255 - g.log[a as usize] as usize]
}

/// Row of the generator: how unit `unit` is made from the k data units.
fn generator_row(unit: usize, k: usize, m: usize) -> Vec<u8> {
    if unit < k {
        (0..k).map(|j| (j == unit) as u8).collect()
    } else {
        (0..k).map(|j| inv(((unit - k) ^ (m + j)) as u8)).collect()
    }
}

/// Gauss-Jordan inversion over GF(2^8). None if singular.
fn invert(mut a: Vec<Vec<u8>>) -> Option<Vec<Vec<u8>>> {
    let n = a.len();
    let mut b: Vec<Vec<u8>> = (0..n).map(|i| (0..n).map(|j| (i == j) as u8).collect()).collect();
    for col in 0..n {
        let pivot = (col..n).find(|&r| a[r][col] != 0)?;
        a.swap(col, pivot);
        b.swap(col, pivot);
        let scale = inv(a[col][col]);
        for j in 0..n {
            a[col][j] = mul(a[col][j], scale);
            b[col][j] = mul(b[col][j], scale);
        }
        for r in 0..n {
            let f = a[r][col];
            if r != col && f != 0 {
                for j in 0..n {
                    a[r][j] ^= mul(f, a[col][j]);
                    b[r][j] ^= mul(f, b[col][j]);
                }
            }
        }
    }
    Some(b)
}

/// Fills in missing data units (`None` among the first k) from any k present
/// units. Present units must all be the same length. False if too few survived.
pub fn recover(units: &mut [Option<Vec<u8>>], k: usize) -> bool {
    let m = units.len() - k;
    let missing: Vec<usize> = (0..k).filter(|&i| units[i].is_none()).collect();
    if missing.is_empty() {
        return true;
    }
    let survivors: Vec<usize> = (0..units.len()).filter(|&i| units[i].is_some()).take(k).collect();
    if survivors.len() < k || k + m > 256 {
        return false;
    }
    let Some(decode) = invert(survivors.iter().map(|&s| generator_row(s, k, m)).collect()) else { return false };
    let size = units[survivors[0]].as_ref().unwrap().len();
    for d in missing {
        let mut out = vec![0u8; size];
        for (j, &s) in survivors.iter().enumerate() {
            let c = decode[d][j];
            if c != 0 {
                for (o, &x) in out.iter_mut().zip(units[s].as_ref().unwrap()) {
                    *o ^= mul(c, x);
                }
            }
        }
        units[d] = Some(out);
    }
    true
}

/// Parity units for `data`, as the PS5 makes them. Only tests need it.
#[cfg(test)]
pub fn encode(data: &[Vec<u8>], m: usize) -> Vec<Vec<u8>> {
    let k = data.len();
    (0..m)
        .map(|i| {
            let row = generator_row(k + i, k, m);
            let mut out = vec![0u8; data[0].len()];
            for (c, unit) in row.iter().zip(data) {
                for (o, &x) in out.iter_mut().zip(unit) {
                    *o ^= mul(*c, x);
                }
            }
            out
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use base64::Engine;
    use base64::engine::general_purpose::STANDARD as B64;

    // Real frames from chiaki-ng's FEC tests: erase the listed units, then recover.
    #[test]
    fn recovers_chiaki_test_cases() {
        let cases = include_str!("fec_test_cases.txt").lines().filter(|l| !l.starts_with('#'));
        let mut count = 0;
        for line in cases {
            let f: Vec<&str> = line.split(' ').collect();
            let (k, m, size): (usize, usize, usize) = (f[0].parse().unwrap(), f[1].parse().unwrap(), f[3].parse().unwrap());
            let all = B64.decode(f[4]).unwrap();
            let original: Vec<Vec<u8>> = all.chunks(size).map(<[u8]>::to_vec).collect();
            let mut units: Vec<Option<Vec<u8>>> = original.iter().cloned().map(Some).collect();
            for e in f[2].split(',') {
                units[e.parse::<usize>().unwrap()] = None;
            }
            assert!(recover(&mut units, k), "case {line:.20}");
            for i in 0..k {
                assert_eq!(units[i].as_ref().unwrap(), &original[i], "case k={k} m={m}, unit {i}");
            }
            count += 1;
        }
        assert_eq!(count, 6);
    }

    #[test]
    fn encode_matches_the_recorded_parity() {
        let line = include_str!("fec_test_cases.txt").lines().nth(1).unwrap();
        let f: Vec<&str> = line.split(' ').collect();
        let (k, m, size): (usize, usize, usize) = (f[0].parse().unwrap(), f[1].parse().unwrap(), f[3].parse().unwrap());
        let units: Vec<Vec<u8>> = B64.decode(f[4]).unwrap().chunks(size).map(<[u8]>::to_vec).collect();
        assert_eq!(encode(&units[..k], m), units[k..]);
    }

    #[test]
    fn fails_with_too_few_units() {
        let mut units = vec![None, None, Some(vec![1]), None];
        assert!(!recover(&mut units, 3));
    }
}
