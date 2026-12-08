//! The A64 cryptographic extension, interpreted: AES (AESE, AESD, AESMC, AESIMC), SHA-1
//! (SHA1C/P/M/H/SU0/SU1), SHA-256 (SHA256H/H2/SU0/SU1), SHA-512 (SHA512H/H2/SU0/SU1) and
//! the SHA-3 helpers (EOR3, BCAX, RAX1, XAR). PMULL (64 -> 128) is in `simd` with the other
//! three-different instructions, written branch-free like everything here.
//!
//! **Constant time.** The hardware instructions take the same time whatever the data, and
//! programs rely on that (TLS keys go through AESE). So nothing here indexes a table or
//! branches on data: SubBytes computes the S-box as the GF(2^8) inverse (x^254, by bitsliced
//! multiplications: the 16 bytes of the state in 8 words of 16 bits, one word per bit
//! position) followed by the affine map; InvSubBytes is the inverse affine map followed by
//! the inverse; MixColumns multiplies by 2 with masks (xtime). Loop counts are fixed.

use crate::state::CpuState;

fn bits(x: u32, hi: u32, lo: u32) -> u32 {
    (x >> lo) & ((1u32 << (hi - lo + 1)) - 1)
}
fn vget(st: &CpuState, n: u32) -> u128 {
    let v = st.vreg[n as usize];
    (v[0] as u128) | ((v[1] as u128) << 64)
}
fn vset(st: &mut CpuState, n: u32, v: u128) {
    st.vreg[n as usize] = [v as u64, (v >> 64) as u64];
}
fn e32(v: u128, i: u32) -> u32 {
    (v >> (32 * i)) as u32
}
fn e64(v: u128, i: u32) -> u64 {
    (v >> (64 * i)) as u64
}
fn from32(e: [u32; 4]) -> u128 {
    e.iter().enumerate().fold(0u128, |a, (i, &x)| a | ((x as u128) << (32 * i)))
}
fn from64(lo: u64, hi: u64) -> u128 {
    lo as u128 | ((hi as u128) << 64)
}

// ---- AES ----

type Bs = [u16; 8];

/// Bit j of byte j of x (bits 0, 8, ..., 56) gathered into bits 0..7, by one multiplication
/// (the partial products land on distinct bits: no carries).
fn gather(x: u64) -> u64 {
    ((x & 0x0101_0101_0101_0101).wrapping_mul(0x0102_0408_1020_4080)) >> 56
}

/// The 16 bytes as 8 bit planes: plane i, bit j = bit i of byte j.
fn bitslice(v: u128) -> Bs {
    let (lo, hi) = (v as u64, (v >> 64) as u64);
    let mut s = [0u16; 8];
    for (i, p) in s.iter_mut().enumerate() {
        *p = (gather(lo >> i) | (gather(hi >> i) << 8)) as u16;
    }
    s
}

fn unbitslice(s: &Bs) -> u128 {
    // the planes' low and high bytes, plane i in byte i; byte j is then bit j of each
    let (mut lo, mut hi) = (0u64, 0u64);
    for (i, &p) in s.iter().enumerate() {
        lo |= ((p & 0xff) as u64) << (8 * i);
        hi |= ((p >> 8) as u64) << (8 * i);
    }
    let (mut a, mut b) = (0u64, 0u64);
    for j in 0..8 {
        a |= gather(lo >> j) << (8 * j);
        b |= gather(hi >> j) << (8 * j);
    }
    a as u128 | ((b as u128) << 64)
}

/// Multiplication in GF(2^8) mod x^8 + x^4 + x^3 + x + 1, 16 lanes at once.
fn gmul(a: &Bs, b: &Bs) -> Bs {
    let mut p = [0u16; 15];
    for i in 0..8 {
        for j in 0..8 {
            p[i + j] ^= a[i] & b[j];
        }
    }
    for k in (8..15).rev() {
        let t = p[k];
        p[k - 8] ^= t;
        p[k - 7] ^= t;
        p[k - 5] ^= t;
        p[k - 4] ^= t;
    }
    [p[0], p[1], p[2], p[3], p[4], p[5], p[6], p[7]]
}

/// Squaring, which is linear in GF(2^8): a_i x^i -> a_i x^2i, reduced.
fn gsq(a: &Bs) -> Bs {
    let mut p = [0u16; 15];
    for i in 0..8 {
        p[2 * i] = a[i];
    }
    for k in (8..15).rev() {
        let t = p[k];
        p[k - 8] ^= t;
        p[k - 7] ^= t;
        p[k - 5] ^= t;
        p[k - 4] ^= t;
    }
    [p[0], p[1], p[2], p[3], p[4], p[5], p[6], p[7]]
}

/// x^254: the inverse (0 for 0), by the addition chain 2, 3, 6, 12, 15, 30, 60, 120, 240,
/// 252, 254 (4 multiplications, 7 squarings).
fn ginv(x: &Bs) -> Bs {
    let x2 = gsq(x);
    let x3 = gmul(&x2, x);
    let x12 = gsq(&gsq(&x3));
    let x15 = gmul(&x12, &x3);
    let x240 = gsq(&gsq(&gsq(&gsq(&x15))));
    let x252 = gmul(&x240, &x12);
    gmul(&x252, &x2)
}

fn sub_bytes(v: u128) -> u128 {
    let b = ginv(&bitslice(v));
    // affine map: b'_i = b_i ^ b_i+4 ^ b_i+5 ^ b_i+6 ^ b_i+7 ^ (0x63 bit i)
    let mut o = [0u16; 8];
    for i in 0..8 {
        let c = if (0x63 >> i) & 1 == 1 { 0xffff } else { 0 };
        o[i] = b[i] ^ b[(i + 4) % 8] ^ b[(i + 5) % 8] ^ b[(i + 6) % 8] ^ b[(i + 7) % 8] ^ c;
    }
    unbitslice(&o)
}

fn inv_sub_bytes(v: u128) -> u128 {
    let b = bitslice(v);
    // inverse affine map: b'_i = b_i+2 ^ b_i+5 ^ b_i+7 ^ (0x05 bit i)
    let mut o = [0u16; 8];
    for i in 0..8 {
        let c = if (0x05 >> i) & 1 == 1 { 0xffff } else { 0 };
        o[i] = b[(i + 2) % 8] ^ b[(i + 5) % 8] ^ b[(i + 7) % 8] ^ c;
    }
    unbitslice(&ginv(&o))
}

fn byte(v: u128, i: usize) -> u8 {
    (v >> (8 * i)) as u8
}

/// The state is column-major: byte r + 4c is row r of column c.
fn shift_rows(v: u128, inv: bool) -> u128 {
    let mut o = 0u128;
    for c in 0..4 {
        for r in 0..4 {
            let src = if inv { (c + 4 - r) % 4 } else { (c + r) % 4 };
            o |= (byte(v, r + 4 * src) as u128) << (8 * (r + 4 * c));
        }
    }
    o
}

fn xtime(a: u8) -> u8 {
    (a << 1) ^ (0x1b & 0u8.wrapping_sub(a >> 7))
}

fn mix_columns(v: u128, inv: bool) -> u128 {
    let mut o = 0u128;
    for c in 0..4 {
        let a: [u8; 4] = [byte(v, 4 * c), byte(v, 4 * c + 1), byte(v, 4 * c + 2), byte(v, 4 * c + 3)];
        let (x2, x4, x8): (Vec<u8>, Vec<u8>, Vec<u8>) = {
            let x2: Vec<u8> = a.iter().map(|&b| xtime(b)).collect();
            let x4: Vec<u8> = x2.iter().map(|&b| xtime(b)).collect();
            let x8: Vec<u8> = x4.iter().map(|&b| xtime(b)).collect();
            (x2, x4, x8)
        };
        for r in 0..4 {
            let (i0, i1, i2, i3) = (r, (r + 1) % 4, (r + 2) % 4, (r + 3) % 4);
            let y = if inv {
                // 0e, 0b, 0d, 09
                (x8[i0] ^ x4[i0] ^ x2[i0]) ^ (x8[i1] ^ x2[i1] ^ a[i1]) ^ (x8[i2] ^ x4[i2] ^ a[i2]) ^ (x8[i3] ^ a[i3])
            } else {
                // 02, 03, 01, 01
                x2[i0] ^ (x2[i1] ^ a[i1]) ^ a[i2] ^ a[i3]
            };
            o |= (y as u128) << (8 * (r + 4 * c));
        }
    }
    o
}

/// AESE: SubBytes(ShiftRows(Vd ^ Vn)).
pub fn aese(d: u128, n: u128) -> u128 {
    sub_bytes(shift_rows(d ^ n, false))
}
/// AESD: InvSubBytes(InvShiftRows(Vd ^ Vn)).
pub fn aesd(d: u128, n: u128) -> u128 {
    inv_sub_bytes(shift_rows(d ^ n, true))
}
pub fn aesmc(n: u128) -> u128 {
    mix_columns(n, false)
}
pub fn aesimc(n: u128) -> u128 {
    mix_columns(n, true)
}

/// Carry-less 64 x 64 -> 128 multiplication, branch-free.
pub fn clmul64(a: u64, b: u64) -> u128 {
    let mut p = 0u128;
    for k in 0..64 {
        let m = 0u128.wrapping_sub(((b >> k) & 1) as u128);
        p ^= ((a as u128) << k) & m;
    }
    p
}

// ---- SHA ----

fn choose(x: u32, y: u32, z: u32) -> u32 {
    ((y ^ z) & x) ^ z
}
fn majority(x: u32, y: u32, z: u32) -> u32 {
    (x & y) | ((x | y) & z)
}
fn parity(x: u32, y: u32, z: u32) -> u32 {
    x ^ y ^ z
}

/// SHA1C/SHA1P/SHA1M: four rounds on the hash state X (Qd), E (Sn) and W (Vm).
fn sha1_rounds(f: fn(u32, u32, u32) -> u32, x: u128, e: u32, w: u128) -> u128 {
    let mut x = x;
    let mut y = e;
    for i in 0..4 {
        let t = f(e32(x, 1), e32(x, 2), e32(x, 3));
        y = y.wrapping_add(e32(x, 0).rotate_left(5)).wrapping_add(t).wrapping_add(e32(w, i));
        let x1 = e32(x, 1).rotate_left(30);
        x = (x & !(0xffff_ffffu128 << 32)) | ((x1 as u128) << 32);
        // <Y, X> = ROL(Y:X, 32)
        let top = e32(x, 3);
        x = (x << 32) | y as u128;
        y = top;
    }
    x
}

fn sha256_hash(x: u128, y: u128, w: u128, part1: bool) -> u128 {
    let (mut x, mut y) = (x, y);
    for i in 0..4 {
        let chs = choose(e32(y, 0), e32(y, 1), e32(y, 2));
        let maj = majority(e32(x, 0), e32(x, 1), e32(x, 2));
        let y0 = e32(y, 0);
        let s1 = y0.rotate_right(6) ^ y0.rotate_right(11) ^ y0.rotate_right(25);
        let t = e32(y, 3).wrapping_add(s1).wrapping_add(chs).wrapping_add(e32(w, i));
        let x3 = t.wrapping_add(e32(x, 3));
        let x0 = e32(x, 0);
        let s0 = x0.rotate_right(2) ^ x0.rotate_right(13) ^ x0.rotate_right(22);
        let y3 = t.wrapping_add(s0).wrapping_add(maj);
        x = (x & !(0xffff_ffffu128 << 96)) | ((x3 as u128) << 96);
        y = (y & !(0xffff_ffffu128 << 96)) | ((y3 as u128) << 96);
        // <Y, X> = ROL(Y:X, 32)
        let (xt, yt) = (e32(x, 3), e32(y, 3));
        x = (x << 32) | yt as u128;
        y = (y << 32) | xt as u128;
    }
    if part1 {
        x
    } else {
        y
    }
}

fn sigma64(x: u64, a: u32, b: u32, c: u32) -> u64 {
    x.rotate_right(a) ^ x.rotate_right(b) ^ x.rotate_right(c)
}

/// Execute (run) or recognize one crypto instruction.
pub fn exec(st: &mut CpuState, w: u32, run: bool) -> bool {
    let (rd, rn, rm) = (bits(w, 4, 0), bits(w, 9, 5), bits(w, 20, 16));
    // AES: 0100 1110 0010 1000 0 opcode(5) 10 Rn Rd
    if w & 0xffff_cc00 == 0x4e28_4800 {
        if run {
            let (d, n) = (vget(st, rd), vget(st, rn));
            let r = match bits(w, 13, 12) {
                0 => aese(d, n),
                1 => aesd(d, n),
                2 => aesmc(n),
                _ => aesimc(n),
            };
            vset(st, rd, r);
        }
        return true;
    }
    // SHA, three registers: 0101 1110 000 Rm 0 opcode(3) 00 Rn Rd
    if w & 0xffe0_8c00 == 0x5e00_0000 {
        let opc = bits(w, 14, 12);
        if opc == 7 {
            return false;
        }
        if run {
            let (d, n, m) = (vget(st, rd), vget(st, rn), vget(st, rm));
            let r = match opc {
                0 => sha1_rounds(choose, d, e32(n, 0), m),
                1 => sha1_rounds(parity, d, e32(n, 0), m),
                2 => sha1_rounds(majority, d, e32(n, 0), m),
                3 => {
                    // SHA1SU0
                    let t = (e64(n, 0) as u128) << 64 | e64(d, 1) as u128;
                    t ^ d ^ m
                }
                4 => sha256_hash(d, n, m, true),
                5 => sha256_hash(n, d, m, false),
                _ => {
                    // SHA256SU1
                    let t0 = from32([e32(n, 1), e32(n, 2), e32(n, 3), e32(m, 0)]);
                    let s1 = |x: u32| x.rotate_right(17) ^ x.rotate_right(19) ^ (x >> 10);
                    let mut r = [0u32; 4];
                    for e in 0..2 {
                        r[e] = s1(e32(m, 2 + e as u32)).wrapping_add(e32(d, e as u32)).wrapping_add(e32(t0, e as u32));
                    }
                    for e in 2..4 {
                        r[e] = s1(r[e - 2]).wrapping_add(e32(d, e as u32)).wrapping_add(e32(t0, e as u32));
                    }
                    from32(r)
                }
            };
            vset(st, rd, r);
        }
        return true;
    }
    // SHA, two registers: 0101 1110 0010 1000 opcode(5) 10 Rn Rd
    if w & 0xfffe_0c00 == 0x5e28_0800 {
        let opc = bits(w, 16, 12);
        if opc > 2 {
            return false;
        }
        if run {
            let (d, n) = (vget(st, rd), vget(st, rn));
            let r = match opc {
                0 => e32(n, 0).rotate_left(30) as u128, // SHA1H
                1 => {
                    // SHA1SU1
                    let t = d ^ (n >> 32);
                    let mut r = [0u32; 4];
                    for e in 0..4 {
                        r[e] = e32(t, e as u32).rotate_left(1);
                    }
                    r[3] ^= e32(t, 0).rotate_left(2);
                    from32(r)
                }
                _ => {
                    // SHA256SU0
                    let t = from32([e32(d, 1), e32(d, 2), e32(d, 3), e32(n, 0)]);
                    let mut r = [0u32; 4];
                    for e in 0..4 {
                        let x = e32(t, e as u32);
                        r[e] = (x.rotate_right(7) ^ x.rotate_right(18) ^ (x >> 3)).wrapping_add(e32(d, e as u32));
                    }
                    from32(r)
                }
            };
            vset(st, rd, r);
        }
        return true;
    }
    // SHA-512 and SHA-3: 1100 1110 ...
    if w & 0xff00_0000 == 0xce00_0000 {
        let ra = bits(w, 14, 10);
        let kind = if w & 0xffe0_8000 == 0xce00_0000 {
            1 // EOR3
        } else if w & 0xffe0_8000 == 0xce20_0000 {
            2 // BCAX
        } else if w & 0xffe0_fc00 == 0xce60_8c00 {
            3 // RAX1
        } else if w & 0xffe0_0000 == 0xce80_0000 {
            4 // XAR
        } else if w & 0xffe0_fc00 == 0xce60_8000 {
            5 // SHA512H
        } else if w & 0xffe0_fc00 == 0xce60_8400 {
            6 // SHA512H2
        } else if w & 0xffe0_fc00 == 0xce60_8800 {
            7 // SHA512SU1
        } else if w & 0xffff_fc00 == 0xcec0_8000 {
            8 // SHA512SU0
        } else {
            return false;
        };
        if run {
            let (d, n, m) = (vget(st, rd), vget(st, rn), vget(st, rm));
            let r = match kind {
                1 => n ^ m ^ vget(st, ra),
                2 => n ^ (m & !vget(st, ra)),
                3 => from64(e64(n, 0) ^ e64(m, 0).rotate_left(1), e64(n, 1) ^ e64(m, 1).rotate_left(1)),
                4 => {
                    let sh = bits(w, 15, 10);
                    let x = n ^ m;
                    from64(e64(x, 0).rotate_right(sh), e64(x, 1).rotate_right(sh))
                }
                5 => {
                    // SHA512H Qd, Qn, Vm.2D: X = Vn, Y = Vm, W = Vd
                    let (x, y, wv) = (n, m, d);
                    let y1 = e64(y, 1);
                    let s1 = sigma64(y1, 14, 18, 41);
                    let hi = ((y1 & e64(x, 0)) ^ (!y1 & e64(x, 1))).wrapping_add(s1).wrapping_add(e64(wv, 1));
                    let tmp = hi.wrapping_add(e64(y, 0));
                    let s1 = sigma64(tmp, 14, 18, 41);
                    let lo = ((tmp & y1) ^ (!tmp & e64(x, 0))).wrapping_add(s1).wrapping_add(e64(wv, 0));
                    from64(lo, hi)
                }
                6 => {
                    // SHA512H2 Qd, Qn, Vm.2D: X = Vn, Y = Vm, W = Vd
                    let (x, y, wv) = (n, m, d);
                    let (x0, y0, y1) = (e64(x, 0), e64(y, 0), e64(y, 1));
                    let s0 = sigma64(y0, 28, 34, 39);
                    let hi = ((x0 & y1) ^ (x0 & y0) ^ (y1 & y0)).wrapping_add(s0).wrapping_add(e64(wv, 1));
                    let s0 = sigma64(hi, 28, 34, 39);
                    let lo = ((hi & y0) ^ (hi & y1) ^ (y1 & y0)).wrapping_add(s0).wrapping_add(e64(wv, 0));
                    from64(lo, hi)
                }
                7 => {
                    // SHA512SU1 Vd.2D, Vn.2D, Vm.2D
                    let s1 = |x: u64| x.rotate_right(19) ^ x.rotate_right(61) ^ (x >> 6);
                    let hi = e64(d, 1).wrapping_add(s1(e64(n, 1))).wrapping_add(e64(m, 1));
                    let lo = e64(d, 0).wrapping_add(s1(e64(n, 0))).wrapping_add(e64(m, 0));
                    from64(lo, hi)
                }
                _ => {
                    // SHA512SU0 Vd.2D, Vn.2D
                    let s0 = |x: u64| x.rotate_right(1) ^ x.rotate_right(8) ^ (x >> 7);
                    let lo = e64(d, 0).wrapping_add(s0(e64(d, 1)));
                    let hi = e64(d, 1).wrapping_add(s0(e64(n, 0)));
                    from64(lo, hi)
                }
            };
            vset(st, rd, r);
        }
        return true;
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hex(s: &str) -> Vec<u8> {
        (0..s.len()).step_by(2).map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap()).collect()
    }
    fn v(b: &[u8]) -> u128 {
        u128::from_le_bytes(b.try_into().unwrap())
    }

    /// The S-box from its definition, slowly (reference for the bitsliced one).
    fn sbox_ref(x: u8) -> u8 {
        let mul = |mut a: u8, mut b: u8| {
            let mut p = 0u8;
            for _ in 0..8 {
                if b & 1 != 0 {
                    p ^= a;
                }
                let hi = a & 0x80;
                a <<= 1;
                if hi != 0 {
                    a ^= 0x1b;
                }
                b >>= 1;
            }
            p
        };
        let inv = if x == 0 { 0 } else { (1..=255u8).find(|&y| mul(x, y) == 1).unwrap() };
        let mut s = inv;
        for k in 1..5 {
            s ^= inv.rotate_left(k);
        }
        s ^ 0x63
    }

    #[test]
    fn sbox_matches_definition() {
        for base in (0..256).step_by(16) {
            let bytes: Vec<u8> = (0..16).map(|i| (base + i) as u8).collect();
            let s = sub_bytes(v(&bytes)).to_le_bytes();
            for i in 0..16 {
                assert_eq!(s[i], sbox_ref(bytes[i]), "S({:#x})", bytes[i]);
            }
            assert_eq!(inv_sub_bytes(sub_bytes(v(&bytes))), v(&bytes));
        }
        assert_eq!(aesimc(aesmc(0x0123_4567_89ab_cdef_fedc_ba98_7654_3210)), 0x0123_4567_89ab_cdef_fedc_ba98_7654_3210);
    }

    /// AES-128 key expansion with the S-box above.
    fn expand(key: &[u8]) -> Vec<u128> {
        let mut w: Vec<[u8; 4]> = key.chunks(4).map(|c| c.try_into().unwrap()).collect();
        let mut rcon = 1u8;
        for i in 4..44 {
            let mut t = w[i - 1];
            if i % 4 == 0 {
                t = [sbox_ref(t[1]) ^ rcon, sbox_ref(t[2]), sbox_ref(t[3]), sbox_ref(t[0])];
                rcon = xtime(rcon);
            }
            let p = w[i - 4];
            w.push([p[0] ^ t[0], p[1] ^ t[1], p[2] ^ t[2], p[3] ^ t[3]]);
        }
        w.chunks(4).map(|c| v(&c.concat())).collect()
    }

    /// FIPS-197 appendix C.1, with the instruction sequence compilers use.
    #[test]
    fn fips197_aes128() {
        let rk = expand(&hex("000102030405060708090a0b0c0d0e0f"));
        let mut s = v(&hex("00112233445566778899aabbccddeeff"));
        for r in 0..9 {
            s = aesmc(aese(s, rk[r]));
        }
        s = aese(s, rk[9]) ^ rk[10];
        assert_eq!(s.to_le_bytes().to_vec(), hex("69c4e0d86a7b0430d8cdb78070b4c55a"));
        // decryption (the inverse cipher): AESD(x, 0) is InvSubBytes(InvShiftRows(x))
        let mut x = s ^ rk[10];
        for r in (1..10).rev() {
            x = aesd(x, 0) ^ rk[r];
            x = aesimc(x);
        }
        x = aesd(x, 0) ^ rk[0];
        assert_eq!(x.to_le_bytes().to_vec(), hex("00112233445566778899aabbccddeeff"));
    }

    /// GF(2^128) multiplication as SP 800-38D defines it (bit-serial).
    fn gmul128_ref(x: u128, y: u128) -> u128 {
        // bit 0 of the spec is the most significant bit of these big-endian numbers
        let r = 0xe1u128 << 120;
        let (mut z, mut v) = (0u128, y);
        for i in 0..128 {
            if (x >> (127 - i)) & 1 == 1 {
                z ^= v;
            }
            v = if v & 1 == 1 { (v >> 1) ^ r } else { v >> 1 };
        }
        z
    }

    /// The same product with carry-less multiplications (bit-reflected, as GHASH code with
    /// PMULL computes it).
    fn gmul128_clmul(x: u128, y: u128) -> u128 {
        let (x, y) = (x.reverse_bits(), y.reverse_bits());
        let (a0, a1, b0, b1) = (x as u64, (x >> 64) as u64, y as u64, (y >> 64) as u64);
        let lo = clmul64(a0, b0);
        let hi = clmul64(a1, b1);
        let mid = clmul64(a0, b1) ^ clmul64(a1, b0);
        let (mut l, mut h) = (lo ^ (mid << 64), hi ^ (mid >> 64));
        // reduce the 256-bit product (h:l) modulo x^128 + x^7 + x^2 + x + 1
        for _ in 0..2 {
            let t = h;
            h = 0;
            let (p1, p2, p7) = (t << 1, t << 2, t << 7);
            let carry = (t >> 127) ^ (t >> 126) ^ (t >> 121);
            l ^= t ^ p1 ^ p2 ^ p7;
            h ^= carry;
        }
        l.reverse_bits()
    }

    /// SP 800-38D (GCM spec test case 2): K = 0, P = 0^128, IV = 0^96.
    #[test]
    fn gcm_test_case_2() {
        let rk = expand(&[0u8; 16]);
        let enc = |p: u128| {
            let mut s = p;
            for r in 0..9 {
                s = aesmc(aese(s, rk[r]));
            }
            aese(s, rk[9]) ^ rk[10]
        };
        let be = |b: &[u8]| u128::from_be_bytes(b.try_into().unwrap());
        let h = be(&enc(0).to_le_bytes());
        let mut j0 = [0u8; 16];
        j0[15] = 1;
        let mut ctr = j0;
        ctr[15] = 2;
        let c = enc(v(&ctr)).to_le_bytes(); // P = 0
        assert_eq!(c.to_vec(), hex("0388dace60b6a392f328c2b971b2fe78"));
        // GHASH over C and the length block (0 bits of AAD, 128 bits of C)
        for f in [gmul128_ref as fn(u128, u128) -> u128, gmul128_clmul] {
            let mut y = 0u128;
            y = f(y ^ be(&c), h);
            y = f(y ^ 128u128, h);
            let t = y ^ be(&enc(v(&j0)).to_le_bytes());
            assert_eq!(t.to_be_bytes().to_vec(), hex("ab6e47d42cec13bdf53a67b21257bddf"));
        }
    }

    /// FIPS 180 SHA-256 of "abc" with the SHA256H/H2/SU0/SU1 instructions.
    #[test]
    fn sha256_abc() {
        const K: [u32; 64] = [
            0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7,
            0xc19bf174, 0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147,
            0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819,
            0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3, 0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208,
            0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
        ];
        let mut st = CpuState::new();
        let mut block = [0u8; 64];
        block[..3].copy_from_slice(b"abc");
        block[3] = 0x80;
        block[63] = 24;
        let mut msg = [0u128; 4];
        for (i, m) in msg.iter_mut().enumerate() {
            let w: Vec<u32> = (0..4).map(|k| u32::from_be_bytes(block[16 * i + 4 * k..16 * i + 4 * k + 4].try_into().unwrap())).collect();
            *m = from32([w[0], w[1], w[2], w[3]]);
        }
        let mut abcd = from32([0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a]);
        let mut efgh = from32([0x510e527f, 0x9b05688c, 0x1f83d9ab, 0x5be0cd19]);
        let (abcd0, efgh0) = (abcd, efgh);
        let run = |st: &mut CpuState, w: u32| assert!(exec(st, w, true));
        for r in 0..16 {
            let k = from32([K[4 * r], K[4 * r + 1], K[4 * r + 2], K[4 * r + 3]]);
            let wk = from32([0, 1, 2, 3].map(|i| e32(msg[r % 4], i).wrapping_add(e32(k, i))));
            // v0 = abcd, v1 = efgh, v2 = wk: SHA256H q0, q1, v2.4s; SHA256H2 q1, q3(old abcd), v2.4s
            vset(&mut st, 0, abcd);
            vset(&mut st, 1, efgh);
            vset(&mut st, 2, wk);
            vset(&mut st, 3, abcd);
            run(&mut st, 0x5e02_4020); // sha256h q0, q1, v2.4s
            run(&mut st, 0x5e02_5061); // sha256h2 q1, q3, v2.4s
            abcd = vget(&st, 0);
            efgh = vget(&st, 1);
            if r < 12 {
                // schedule: msg[r%4] = SU1(SU0(msg[r%4], msg[r%4+1]), msg[r%4+2], msg[r%4+3])
                vset(&mut st, 4, msg[r % 4]);
                vset(&mut st, 5, msg[(r + 1) % 4]);
                vset(&mut st, 6, msg[(r + 2) % 4]);
                vset(&mut st, 7, msg[(r + 3) % 4]);
                run(&mut st, 0x5e28_28a4); // sha256su0 v4.4s, v5.4s
                run(&mut st, 0x5e07_60c4); // sha256su1 v4.4s, v6.4s, v7.4s
                msg[r % 4] = vget(&st, 4);
            }
        }
        let a = from32([0, 1, 2, 3].map(|i| e32(abcd, i).wrapping_add(e32(abcd0, i))));
        let e = from32([0, 1, 2, 3].map(|i| e32(efgh, i).wrapping_add(e32(efgh0, i))));
        let out: Vec<u8> = (0..4).map(|i| e32(a, i)).chain((0..4).map(|i| e32(e, i))).flat_map(|x| x.to_be_bytes()).collect();
        assert_eq!(out, hex("ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"));
    }
}
