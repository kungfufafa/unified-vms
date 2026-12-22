//! Byte fixtures for relay tests: hand-built H.264 and H.265 streams, the camera-side
//! encryption layouts and the three containers. Written from the specifications, apart
//! from the code under test.

use super::codec::Codec;
use aes::Aes128;
use aes::cipher::{BlockEncrypt, KeyInit, generic_array::GenericArray};

pub(crate) const CODE: &str = "ABCDEF";

/// A deterministic byte source.
pub(crate) struct Lcg(pub u64);

impl Lcg {
    pub(crate) fn next(&mut self) -> u32 {
        self.0 = self
            .0
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        (self.0 >> 33) as u32
    }

    pub(crate) fn bytes(&mut self, n: usize) -> Vec<u8> {
        (0..n).map(|_| self.next() as u8).collect()
    }
}

#[derive(Default)]
pub(crate) struct BitWriter {
    bytes: Vec<u8>,
    bits: u32,
}

impl BitWriter {
    pub(crate) fn bits(&mut self, n: u32, v: u64) -> &mut Self {
        for i in (0..n).rev() {
            if self.bits.is_multiple_of(8) {
                self.bytes.push(0);
            }
            if v >> i & 1 == 1 {
                *self.bytes.last_mut().unwrap() |= 0x80 >> (self.bits % 8);
            }
            self.bits += 1;
        }
        self
    }

    pub(crate) fn ue(&mut self, v: u32) -> &mut Self {
        let v = u64::from(v) + 1;
        let len = 64 - v.leading_zeros();
        self.bits(len - 1, 0).bits(len, v)
    }

    pub(crate) fn se(&mut self, v: i32) -> &mut Self {
        self.ue(if v > 0 {
            2 * v as u32 - 1
        } else {
            (-2 * v) as u32
        })
    }

    /// `rbsp_trailing_bits` and the bytes.
    pub(crate) fn finish(&mut self) -> Vec<u8> {
        self.bits(1, 1);
        self.bits = 0;
        std::mem::take(&mut self.bytes)
    }

    /// Ones up to the next byte boundary, then `data` as slice data.
    fn data(&mut self, data: &[u8]) -> Vec<u8> {
        while !self.bits.is_multiple_of(8) {
            self.bits(1, 1);
        }
        let mut out = std::mem::take(&mut self.bytes);
        self.bits = 0;
        out.extend_from_slice(data);
        if let Some(last) = out.last_mut() {
            *last |= 1;
        }
        out
    }
}

/// Adds emulation prevention bytes.
pub(crate) fn ebsp(rbsp: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut zeros = 0;
    for &b in rbsp {
        if zeros >= 2 && b <= 3 {
            out.push(3);
            zeros = 0;
        }
        zeros = if b == 0 { zeros + 1 } else { 0 };
        out.push(b);
    }
    out
}

fn nal(header: &[u8], rbsp: &[u8]) -> Vec<u8> {
    let mut out = header.to_vec();
    out.extend(ebsp(rbsp));
    out
}

/// One group of pictures: a key picture and inter pictures, one slice each.
pub(crate) struct Gop {
    pub params: Vec<Vec<u8>>,
    pub slices: Vec<Vec<u8>>,
}

impl Gop {
    pub(crate) fn new(codec: Codec, pictures: usize) -> Self {
        let mut rng = Lcg(pictures as u64 + 99);
        match codec {
            Codec::H264 => Self::h264(pictures, &mut rng),
            Codec::H265 => Self::h265(pictures, &mut rng),
        }
    }

    fn h264(pictures: usize, rng: &mut Lcg) -> Self {
        let mut w = BitWriter::default();
        w.bits(8, 100).bits(8, 0).bits(8, 30).ue(0);
        w.ue(1).ue(0).ue(0).bits(1, 0).bits(1, 0);
        w.ue(0).ue(0).ue(2).ue(1).bits(1, 0).ue(39).ue(22);
        w.bits(1, 1).bits(1, 1).bits(1, 1).ue(0).ue(0).ue(0).ue(4);
        w.bits(1, 1)
            .bits(4, 0)
            .bits(1, 1)
            .bits(32, 1)
            .bits(32, 50)
            .bits(1, 1);
        w.bits(4, 0);
        let sps = nal(&[0x67], &w.finish());
        w.ue(0).ue(0).bits(1, 1).bits(1, 0).ue(0).ue(0).ue(0);
        w.bits(1, 0)
            .bits(2, 0)
            .se(0)
            .se(0)
            .se(0)
            .bits(1, 1)
            .bits(1, 0)
            .bits(1, 0);
        let pps = nal(&[0x68], &w.finish());
        let mut slices = Vec::new();
        for k in 0..pictures as u32 {
            let key = k == 0;
            w.ue(0)
                .ue(if key { 7 } else { 5 })
                .ue(0)
                .bits(4, u64::from(k % 16));
            if key {
                w.ue(0);
            }
            w.bits(6, u64::from(2 * k % 64));
            if key {
                w.bits(2, 0);
            } else {
                w.bits(1, 0).bits(1, 0).bits(1, 0).ue(0);
            }
            w.se(k as i32 % 5 - 2).ue(0).se(0).se(0);
            let size = if key {
                3000
            } else {
                80 + 97 * k as usize % 900
            };
            let rbsp = w.data(&rng.bytes(size));
            slices.push(nal(&[if key { 0x65 } else { 0x41 }], &rbsp));
        }
        Self {
            params: vec![sps, pps],
            slices,
        }
    }

    fn h265(pictures: usize, rng: &mut Lcg) -> Self {
        let ptl = |w: &mut BitWriter| {
            w.bits(2, 0).bits(1, 0).bits(5, 1).bits(32, 0x6000_0000);
            w.bits(4, 0b1001).bits(43, 0).bits(1, 0).bits(8, 93);
        };
        let mut w = BitWriter::default();
        w.bits(4, 0)
            .bits(1, 1)
            .bits(1, 1)
            .bits(6, 0)
            .bits(3, 0)
            .bits(1, 1);
        w.bits(16, 0xFFFF);
        ptl(&mut w);
        w.bits(1, 1)
            .ue(1)
            .ue(0)
            .ue(0)
            .bits(6, 0)
            .ue(0)
            .bits(1, 0)
            .bits(1, 0);
        let vps = nal(&[0x40, 0x01], &w.finish());
        w.bits(4, 0).bits(3, 0).bits(1, 1);
        ptl(&mut w);
        w.ue(0).ue(1).ue(640).ue(360).bits(1, 0).ue(0).ue(0).ue(4);
        w.bits(1, 1).ue(1).ue(0).ue(0);
        w.ue(0).ue(2).ue(0).ue(3).ue(0).ue(0);
        w.bits(1, 0)
            .bits(1, 1)
            .bits(1, 1)
            .bits(1, 0)
            .ue(0)
            .bits(1, 0);
        w.bits(1, 1).bits(1, 1).bits(1, 0).bits(1, 0);
        let sps = nal(&[0x42, 0x01], &w.finish());
        w.ue(0)
            .ue(0)
            .bits(1, 0)
            .bits(1, 0)
            .bits(3, 0)
            .bits(1, 0)
            .bits(1, 0);
        w.ue(0)
            .ue(0)
            .se(0)
            .bits(1, 0)
            .bits(1, 0)
            .bits(1, 0)
            .se(0)
            .se(0);
        w.bits(6, 0)
            .bits(1, 1)
            .bits(1, 0)
            .bits(1, 0)
            .bits(1, 0)
            .ue(0)
            .bits(1, 0)
            .bits(1, 0);
        let pps = nal(&[0x44, 0x01], &w.finish());
        let mut slices = Vec::new();
        for k in 0..pictures as u32 {
            let key = k == 0;
            w.bits(1, 1);
            if key {
                w.bits(1, 0);
            }
            w.ue(0).ue(if key { 2 } else { 1 });
            if !key {
                w.bits(8, u64::from(k));
            }
            let size = if key {
                2500
            } else {
                60 + 89 * k as usize % 700
            };
            let rbsp = w.data(&rng.bytes(size));
            slices.push(nal(if key { &[0x26, 0x01] } else { &[0x02, 0x01] }, &rbsp));
        }
        Self {
            params: vec![vps, sps, pps],
            slices,
        }
    }
}

fn aes(code: &str) -> Aes128 {
    let mut key = [0u8; 16];
    key[..code.len()].copy_from_slice(code.as_bytes());
    Aes128::new(&GenericArray::from(key))
}

fn encrypt(code: &str, data: &mut [u8]) {
    let n = data.len().min(4096) / 16 * 16;
    let cipher = aes(code);
    for block in data[..n].as_chunks_mut::<16>().0 {
        cipher.encrypt_block(GenericArray::from_mut_slice(block));
    }
}

fn nal_type(codec: Codec, nal: &[u8]) -> u8 {
    match codec {
        Codec::H264 => nal[0] & 0x1F,
        Codec::H265 => nal[0] >> 1 & 0x3F,
    }
}

/// Parameter sets and key slices; for H.264 types 5, 7, 8 and H.265 16-21 and 32-34.
fn keyish(codec: Codec, nal: &[u8]) -> bool {
    match (codec, nal_type(codec, nal)) {
        (Codec::H264, t) => matches!(t, 5 | 7 | 8),
        (Codec::H265, t) => matches!(t, 16..=21 | 32..=34),
    }
}

/// Clear header, encrypted body; inter slices only when `inter`.
pub(crate) fn header_clear(codec: Codec, nal: &[u8], code: &str, inter: bool) -> Vec<u8> {
    let mut out = nal.to_vec();
    let hdr = codec.header_len();
    if keyish(codec, nal) || inter {
        encrypt(code, &mut out[hdr..]);
    }
    out
}

/// A clear copy of the header before the encrypted unit; short units carry the copy in
/// the clear and inter slices travel unchanged.
pub(crate) fn type_hint(codec: Codec, nal: &[u8], code: &str, hdr: usize) -> Vec<u8> {
    if !keyish(codec, nal) {
        return nal.to_vec();
    }
    let mut out = nal[..hdr].to_vec();
    let mut body = nal.to_vec();
    if nal.len() >= 16 {
        encrypt(code, &mut body);
    }
    out.extend(body);
    out
}

pub(crate) fn whole(nal: &[u8], code: &str) -> Vec<u8> {
    let mut out = nal.to_vec();
    encrypt(code, &mut out);
    out
}

fn rtp(seq: u16, ts: u32, marker: bool, payload: &[u8]) -> Vec<u8> {
    let mut p = vec![0x80, 96 | if marker { 0x80 } else { 0 }];
    p.extend_from_slice(&seq.to_be_bytes());
    p.extend_from_slice(&ts.to_be_bytes());
    p.extend_from_slice(&0x1234_5678u32.to_be_bytes());
    p.extend_from_slice(payload);
    p
}

/// RTP packets of pictures, fragmenting units above `mtu` and, with `aggregate`, putting
/// small neighbours into one packet.
pub(crate) fn rtp_packets(
    codec: Codec,
    pictures: &[Vec<Vec<u8>>],
    mtu: usize,
    aggregate: bool,
) -> Vec<Vec<u8>> {
    let hdr = codec.header_len();
    let mut out = Vec::new();
    let mut seq = 65530u16;
    for (i, pic) in pictures.iter().enumerate() {
        let ts = 3600 * i as u32;
        let mut payloads: Vec<Vec<u8>> = Vec::new();
        let mut batch: Vec<&Vec<u8>> = Vec::new();
        let flush = |batch: &mut Vec<&Vec<u8>>, payloads: &mut Vec<Vec<u8>>| {
            match batch.len() {
                0 => {}
                1 => payloads.push(batch[0].clone()),
                _ => {
                    let mut p = match codec {
                        Codec::H264 => vec![0x18],
                        Codec::H265 => vec![48 << 1, 1],
                    };
                    for n in batch.iter() {
                        p.extend_from_slice(&(n.len() as u16).to_be_bytes());
                        p.extend_from_slice(n);
                    }
                    payloads.push(p);
                }
            }
            batch.clear();
        };
        for n in pic {
            if aggregate && n.len() < mtu / 4 {
                batch.push(n);
                continue;
            }
            flush(&mut batch, &mut payloads);
            if n.len() <= mtu {
                payloads.push(n.clone());
                continue;
            }
            let chunks: Vec<_> = n[hdr..].chunks(mtu).collect();
            for (j, chunk) in chunks.iter().enumerate() {
                let edge = (if j == 0 { 0x80 } else { 0 })
                    | (if j + 1 == chunks.len() { 0x40 } else { 0 });
                let mut p = match codec {
                    Codec::H264 => vec![n[0] & 0xE0 | 28, edge | n[0] & 0x1F],
                    Codec::H265 => vec![n[0] & 0x81 | 49 << 1, n[1], edge | nal_type(codec, n)],
                };
                p.extend_from_slice(chunk);
                payloads.push(p);
            }
        }
        flush(&mut batch, &mut payloads);
        let last = payloads.len() - 1;
        for (j, p) in payloads.iter().enumerate() {
            out.push(rtp(seq, ts, j == last, p));
            seq = seq.wrapping_add(1);
        }
    }
    out
}

fn annex_b(pic: &[Vec<u8>]) -> Vec<u8> {
    pic.iter()
        .flat_map(|n| [&[0, 0, 0, 1][..], n].concat())
        .collect()
}

fn stream_type(codec: Codec) -> u8 {
    match codec {
        Codec::H264 => 0x1B,
        Codec::H265 => 0x24,
    }
}

fn pts_bytes(pts: u64) -> [u8; 5] {
    [
        0x21 | ((pts >> 29) & 0x0E) as u8,
        (pts >> 22) as u8,
        0x01 | ((pts >> 14) & 0xFE) as u8,
        (pts >> 7) as u8,
        0x01 | ((pts << 1) & 0xFE) as u8,
    ]
}

/// An MPEG-PS stream of pictures with PES payloads of at most `pes` bytes, and where each
/// pack and packet starts.
pub(crate) fn ps_stream(
    codec: Codec,
    pictures: &[Vec<Vec<u8>>],
    pes: usize,
) -> (Vec<u8>, Vec<usize>) {
    let mut out = Vec::new();
    let mut starts = Vec::new();
    for (i, pic) in pictures.iter().enumerate() {
        let pts = 9000 + 3600 * i as u64;
        starts.push(out.len());
        out.extend_from_slice(&[0, 0, 1, 0xBA, 0x44, 0, 4, 0, 4, 1, 0, 0, 3, 0xF8]);
        if i == 0 {
            starts.push(out.len());
            let map = [stream_type(codec), 0xE0, 0, 0];
            out.extend_from_slice(&[0, 0, 1, 0xBC, 0, 10 + map.len() as u8, 0x80, 0x01, 0, 0, 0]);
            out.extend_from_slice(&[map.len() as u8]);
            out.extend_from_slice(&map);
            out.extend_from_slice(&[0, 0, 0, 0]);
        }
        for (j, chunk) in annex_b(pic).chunks(pes).enumerate() {
            starts.push(out.len());
            let header: Vec<u8> = if j == 0 {
                [&[0x80, 0x80, 5][..], &pts_bytes(pts)].concat()
            } else {
                vec![0x80, 0, 0]
            };
            out.extend_from_slice(&[0, 0, 1, 0xE0]);
            out.extend_from_slice(&((header.len() + chunk.len()) as u16).to_be_bytes());
            out.extend(header);
            out.extend_from_slice(chunk);
        }
    }
    starts.push(out.len());
    out.extend_from_slice(&[0, 0, 1, 0xB9]);
    (out, starts)
}

fn ts_packet(pid: u16, start: bool, counter: u8, payload: &[u8]) -> Vec<u8> {
    let mut p = vec![
        0x47,
        (pid >> 8) as u8 | if start { 0x40 } else { 0 },
        pid as u8,
    ];
    let stuffing = 184 - payload.len();
    if stuffing == 0 {
        p.push(0x10 | counter);
    } else {
        p.push(0x30 | counter);
        p.push((stuffing - 1) as u8);
        if stuffing > 1 {
            p.push(0);
            p.extend(std::iter::repeat_n(0xFF, stuffing - 2));
        }
    }
    p.extend_from_slice(payload);
    p
}

/// MPEG-TS packets: PAT, PMT, then one PES per picture on PID 0x100.
pub(crate) fn ts_packets(codec: Codec, pictures: &[Vec<Vec<u8>>]) -> Vec<Vec<u8>> {
    let pat = [
        0, 0x00, 0xB0, 13, 0, 1, 0xC1, 0, 0, 0, 1, 0xF0, 0x00, 0, 0, 0, 0,
    ];
    let pmt = [
        0,
        0x02,
        0xB0,
        18,
        0,
        1,
        0xC1,
        0,
        0,
        0xE1,
        0x00,
        0xF0,
        0x00,
        stream_type(codec),
        0xE1,
        0x00,
        0xF0,
        0x00,
        0,
        0,
        0,
        0,
    ];
    let mut out = vec![
        ts_packet(0, true, 0, &pat),
        ts_packet(0x1000, true, 0, &pmt),
    ];
    let mut counter = 0u8;
    for (i, pic) in pictures.iter().enumerate() {
        let mut pes = vec![0, 0, 1, 0xE0, 0, 0, 0x80, 0x80, 5];
        pes.extend_from_slice(&pts_bytes(9000 + 3600 * i as u64));
        pes.extend(annex_b(pic));
        for (j, chunk) in pes.chunks(184).enumerate() {
            out.push(ts_packet(0x100, j == 0, counter, chunk));
            counter = (counter + 1) & 0x0F;
        }
    }
    out
}
