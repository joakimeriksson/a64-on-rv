/* The cryptographic extension through compiler intrinsics: AES-128 (FIPS-197 appendix C.1)
 * encryption and decryption with AESE/AESMC/AESD/AESIMC, AES-GCM test case 2 of the GCM
 * specification (GHASH with PMULL), SHA-256 of "abc" with SHA256H/H2/SU0/SU1, and the
 * SHA-3 helpers. With the argument "bench": the time per AESE+AESMC and per PMULL. */
#include <arm_neon.h>
#include <stdint.h>
#include <stdio.h>
#include <string.h>
#include <time.h>

static const uint8_t SBOX[256] = {
    0x63, 0x7c, 0x77, 0x7b, 0xf2, 0x6b, 0x6f, 0xc5, 0x30, 0x01, 0x67, 0x2b, 0xfe, 0xd7, 0xab, 0x76, 0xca, 0x82, 0xc9, 0x7d, 0xfa, 0x59, 0x47, 0xf0, 0xad, 0xd4, 0xa2, 0xaf, 0x9c, 0xa4, 0x72, 0xc0,
    0xb7, 0xfd, 0x93, 0x26, 0x36, 0x3f, 0xf7, 0xcc, 0x34, 0xa5, 0xe5, 0xf1, 0x71, 0xd8, 0x31, 0x15, 0x04, 0xc7, 0x23, 0xc3, 0x18, 0x96, 0x05, 0x9a, 0x07, 0x12, 0x80, 0xe2, 0xeb, 0x27, 0xb2, 0x75,
    0x09, 0x83, 0x2c, 0x1a, 0x1b, 0x6e, 0x5a, 0xa0, 0x52, 0x3b, 0xd6, 0xb3, 0x29, 0xe3, 0x2f, 0x84, 0x53, 0xd1, 0x00, 0xed, 0x20, 0xfc, 0xb1, 0x5b, 0x6a, 0xcb, 0xbe, 0x39, 0x4a, 0x4c, 0x58, 0xcf,
    0xd0, 0xef, 0xaa, 0xfb, 0x43, 0x4d, 0x33, 0x85, 0x45, 0xf9, 0x02, 0x7f, 0x50, 0x3c, 0x9f, 0xa8, 0x51, 0xa3, 0x40, 0x8f, 0x92, 0x9d, 0x38, 0xf5, 0xbc, 0xb6, 0xda, 0x21, 0x10, 0xff, 0xf3, 0xd2,
    0xcd, 0x0c, 0x13, 0xec, 0x5f, 0x97, 0x44, 0x17, 0xc4, 0xa7, 0x7e, 0x3d, 0x64, 0x5d, 0x19, 0x73, 0x60, 0x81, 0x4f, 0xdc, 0x22, 0x2a, 0x90, 0x88, 0x46, 0xee, 0xb8, 0x14, 0xde, 0x5e, 0x0b, 0xdb,
    0xe0, 0x32, 0x3a, 0x0a, 0x49, 0x06, 0x24, 0x5c, 0xc2, 0xd3, 0xac, 0x62, 0x91, 0x95, 0xe4, 0x79, 0xe7, 0xc8, 0x37, 0x6d, 0x8d, 0xd5, 0x4e, 0xa9, 0x6c, 0x56, 0xf4, 0xea, 0x65, 0x7a, 0xae, 0x08,
    0xba, 0x78, 0x25, 0x2e, 0x1c, 0xa6, 0xb4, 0xc6, 0xe8, 0xdd, 0x74, 0x1f, 0x4b, 0xbd, 0x8b, 0x8a, 0x70, 0x3e, 0xb5, 0x66, 0x48, 0x03, 0xf6, 0x0e, 0x61, 0x35, 0x57, 0xb9, 0x86, 0xc1, 0x1d, 0x9e,
    0xe1, 0xf8, 0x98, 0x11, 0x69, 0xd9, 0x8e, 0x94, 0x9b, 0x1e, 0x87, 0xe9, 0xce, 0x55, 0x28, 0xdf, 0x8c, 0xa1, 0x89, 0x0d, 0xbf, 0xe6, 0x42, 0x68, 0x41, 0x99, 0x2d, 0x0f, 0xb0, 0x54, 0xbb, 0x16,
};

static void expand(const uint8_t key[16], uint8x16_t rk[11]) {
    uint8_t w[176];
    memcpy(w, key, 16);
    uint8_t rcon = 1;
    for (int i = 16; i < 176; i += 4) {
        uint8_t t[4] = { w[i - 4], w[i - 3], w[i - 2], w[i - 1] };
        if (i % 16 == 0) {
            uint8_t t0 = t[0];
            t[0] = SBOX[t[1]] ^ rcon;
            t[1] = SBOX[t[2]];
            t[2] = SBOX[t[3]];
            t[3] = SBOX[t0];
            rcon = (uint8_t)((rcon << 1) ^ ((rcon & 0x80) ? 0x1b : 0));
        }
        for (int k = 0; k < 4; k++) w[i + k] = w[i - 16 + k] ^ t[k];
    }
    for (int r = 0; r < 11; r++) rk[r] = vld1q_u8(w + 16 * r);
}

static uint8x16_t encrypt(uint8x16_t s, const uint8x16_t rk[11]) {
    for (int r = 0; r < 9; r++) s = vaesmcq_u8(vaeseq_u8(s, rk[r]));
    return veorq_u8(vaeseq_u8(s, rk[9]), rk[10]);
}

static uint8x16_t decrypt(uint8x16_t s, const uint8x16_t rk[11]) {
    uint8x16_t z = vdupq_n_u8(0);
    s = veorq_u8(s, rk[10]);
    for (int r = 9; r >= 1; r--) s = vaesimcq_u8(veorq_u8(vaesdq_u8(s, z), rk[r]));
    return veorq_u8(vaesdq_u8(s, z), rk[0]);
}

static void print_hex(const char *name, const uint8_t *b, int n) {
    printf("%s ", name);
    for (int i = 0; i < n; i++) printf("%02x", b[i]);
    printf("\n");
}

/* GHASH multiplication with PMULL (bit-reflected domain): x and y as big-endian 128-bit
 * numbers in two 64-bit halves (hi, lo). */
static uint64_t rev64(uint64_t x) {
    uint64_t r = 0;
    for (int i = 0; i < 64; i++) r |= ((x >> i) & 1) << (63 - i);
    return r;
}
static void gmul(uint64_t *xh, uint64_t *xl, uint64_t yh, uint64_t yl) {
    /* reversing 128 bits: the low half of the result is the reversed high half */
    uint64_t a0 = rev64(*xh), a1 = rev64(*xl), b0 = rev64(yh), b1 = rev64(yl);
    poly128_t lo = vmull_p64(a0, b0), hi = vmull_p64(a1, b1), m1 = vmull_p64(a0, b1), m2 = vmull_p64(a1, b0);
    uint64_t l0 = (uint64_t)lo, l1 = (uint64_t)(lo >> 64), h0 = (uint64_t)hi, h1 = (uint64_t)(hi >> 64);
    poly128_t m = m1 ^ m2;
    l1 ^= (uint64_t)m;
    h0 ^= (uint64_t)(m >> 64);
    /* reduce (h1:h0:l1:l0) mod x^128 + x^7 + x^2 + x + 1 */
    for (int k = 0; k < 2; k++) {
        uint64_t t0 = h0, t1 = h1;
        h0 = h1 = 0;
        uint64_t s0 = t0 ^ (t0 << 1) ^ (t0 << 2) ^ (t0 << 7);
        uint64_t s1 = t1 ^ (t1 << 1) ^ (t1 << 2) ^ (t1 << 7) ^ (t0 >> 63) ^ (t0 >> 62) ^ (t0 >> 57);
        h0 = (t1 >> 63) ^ (t1 >> 62) ^ (t1 >> 57);
        l0 ^= s0;
        l1 ^= s1;
    }
    *xh = rev64(l0);
    *xl = rev64(l1);
}

static const uint32_t K256[64] = {
    0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
    0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
    0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
    0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3, 0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
};

static void sha256_abc(uint8_t out[32]) {
    uint8_t block[64] = { 'a', 'b', 'c', 0x80 };
    block[63] = 24;
    uint32_t init[8] = { 0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab, 0x5be0cd19 };
    uint32x4_t s0 = vld1q_u32(init), s1 = vld1q_u32(init + 4), a = s0, e = s1;
    uint32x4_t m[4];
    for (int i = 0; i < 4; i++) m[i] = vreinterpretq_u32_u8(vrev32q_u8(vld1q_u8(block + 16 * i)));
    for (int i = 0; i < 16; i++) {
        uint32x4_t t = vaddq_u32(m[i % 4], vld1q_u32(K256 + 4 * i)), old = s0;
        s0 = vsha256hq_u32(s0, s1, t);
        s1 = vsha256h2q_u32(s1, old, t);
        if (i < 12) m[i % 4] = vsha256su1q_u32(vsha256su0q_u32(m[i % 4], m[(i + 1) % 4]), m[(i + 2) % 4], m[(i + 3) % 4]);
    }
    s0 = vaddq_u32(s0, a);
    s1 = vaddq_u32(s1, e);
    vst1q_u8(out, vrev32q_u8(vreinterpretq_u8_u32(s0)));
    vst1q_u8(out + 16, vrev32q_u8(vreinterpretq_u8_u32(s1)));
}

static double now(void) {
    struct timespec t;
    clock_gettime(CLOCK_MONOTONIC, &t);
    return t.tv_sec + t.tv_nsec * 1e-9;
}

int main(int argc, char **argv) {
    uint8_t key[16], pt[16], out[32];
    for (int i = 0; i < 16; i++) key[i] = (uint8_t)i, pt[i] = (uint8_t)(i * 0x11);
    uint8x16_t rk[11];
    expand(key, rk);
    uint8x16_t c = encrypt(vld1q_u8(pt), rk);
    vst1q_u8(out, c);
    print_hex("aes-128", out, 16);
    vst1q_u8(out, decrypt(c, rk));
    print_hex("aes-128 decrypted", out, 16);

    /* GCM test case 2: K = 0, IV = 0, P = 0^128 */
    uint8_t zero[16] = { 0 };
    expand(zero, rk);
    uint8_t hb[16], ctr[16] = { 0 }, cb[16], ek[16];
    vst1q_u8(hb, encrypt(vdupq_n_u8(0), rk));
    ctr[15] = 2;
    vst1q_u8(cb, encrypt(vld1q_u8(ctr), rk));
    print_hex("gcm ciphertext", cb, 16);
    uint64_t hh = 0, hl = 0, ch = 0, cl = 0, yh = 0, yl = 0;
    for (int i = 0; i < 8; i++) {
        hh = hh << 8 | hb[i], hl = hl << 8 | hb[8 + i];
        ch = ch << 8 | cb[i], cl = cl << 8 | cb[8 + i];
    }
    yh ^= ch, yl ^= cl;
    gmul(&yh, &yl, hh, hl);
    yl ^= 128;
    gmul(&yh, &yl, hh, hl);
    ctr[15] = 1;
    vst1q_u8(ek, encrypt(vld1q_u8(ctr), rk));
    for (int i = 0; i < 8; i++) out[i] = (uint8_t)(yh >> (56 - 8 * i)) ^ ek[i], out[8 + i] = (uint8_t)(yl >> (56 - 8 * i)) ^ ek[8 + i];
    print_hex("gcm tag", out, 16);

    sha256_abc(out);
    print_hex("sha-256 abc", out, 32);

    uint64x2_t x = { 0x0123456789abcdefULL, 0xfedcba9876543210ULL }, y = { 0x1111111122222222ULL, 0x8000000000000001ULL }, z = { 0xff00ff00ff00ff00ULL, 0x0f0f0f0f0f0f0f0fULL };
    uint64x2_t e3 = veor3q_u64(x, y, z), bc = vbcaxq_u64(x, y, z), r1 = vrax1q_u64(x, y), xr = vxarq_u64(x, y, 13);
    printf("eor3 %016llx %016llx\n", (unsigned long long)e3[0], (unsigned long long)e3[1]);
    printf("bcax %016llx %016llx\n", (unsigned long long)bc[0], (unsigned long long)bc[1]);
    printf("rax1 %016llx %016llx\n", (unsigned long long)r1[0], (unsigned long long)r1[1]);
    printf("xar %016llx %016llx\n", (unsigned long long)xr[0], (unsigned long long)xr[1]);

    if (argc > 1 && !strcmp(argv[1], "bench")) {
        int n = 200000;
        uint8x16_t s = c, k = rk[3];
        double t0 = now();
        for (int i = 0; i < n; i++) s = vaesmcq_u8(vaeseq_u8(s, k));
        double t1 = now();
        poly64_t p = 0x123456789abcdefULL;
        poly128_t acc = 0;
        for (int i = 0; i < n; i++) acc ^= vmull_p64(p + (poly64_t)acc, 0x87654321fedcba9ULL);
        double t2 = now();
        vst1q_u8(out, s);
        fprintf(stderr, "AESE+AESMC %.0f ns, PMULL %.0f ns (%02x %llx)\n", (t1 - t0) / n * 1e9, (t2 - t1) / n * 1e9, out[0], (unsigned long long)acc);
    }
    return 0;
}
