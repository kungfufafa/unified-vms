//! From relay NAL units to decodable pictures. Finds how the camera encrypted its video with
//! the one verification code given, decrypts it and groups the slices into pictures.
//!
//! A layout counts only once its parameter sets parse and a key slice header parses against
//! them, so a wrong code is told apart from video that hasn't arrived yet.

use super::Failure;
use super::codec::{Codec, Kind, Sets, Slice};
use aes::Aes128;
use aes::cipher::{BlockDecrypt, KeyInit, generic_array::GenericArray};
use vms_security::SecretString;

/// Only the first 4096 bytes of the encrypted part of a NAL unit are encrypted, in whole
/// AES blocks.
const ENCRYPTED_PREFIX: usize = 4096;
const BLOCK: usize = 16;
const UNDECIDED_NALS: usize = 400;
const UNDECIDED_BYTES: usize = 8 << 20;
/// Inter slices that read both ways before they count as not encrypted.
const UNCLEAR_SAMPLES: u32 = 8;
const PICTURE_BYTES: usize = 8 << 20;

#[derive(Debug)]
pub(super) enum Piece {
    Codec(Codec),
    Nal { data: Vec<u8>, ts: u32 },
    Gap,
}

/// How a camera encrypts NAL units with its verification code (AES-128-ECB).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Layout {
    Clear,
    /// The header stays clear. Parameter sets and key slices have their body encrypted,
    /// inter slices only on some cameras.
    HeaderClear,
    /// A clear copy of the header precedes the encrypted unit. A short unit carries the copy
    /// in the clear, an inter slice usually nothing.
    TypeHint,
    /// The whole unit is encrypted, header included.
    Whole,
}

impl Layout {
    pub(super) fn name(self) -> &'static str {
        match self {
            Self::Clear => "clear",
            Self::HeaderClear => "header_clear",
            Self::TypeHint => "type_hint",
            Self::Whole => "whole",
        }
    }
}

/// One picture: its slices, and for a key picture the parameter sets the decoder needs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Unit {
    pub ts: u32,
    pub key: bool,
    pub params: Vec<Vec<u8>>,
    pub slices: Vec<Vec<u8>>,
}

impl Unit {
    pub(super) fn bytes(&self) -> usize {
        self.params.iter().chain(&self.slices).map(Vec::len).sum()
    }
}

pub(super) struct Cipher(Aes128);

impl Cipher {
    /// The code's bytes, zero padded to 16.
    pub(super) fn new(code: &SecretString) -> Self {
        let mut key = [0u8; BLOCK];
        let code = code.expose().as_bytes();
        let n = code.len().min(BLOCK);
        key[..n].copy_from_slice(&code[..n]);
        Self(Aes128::new(&GenericArray::from(key)))
    }

    fn decrypt(&self, data: &mut [u8]) {
        let n = data.len().min(ENCRYPTED_PREFIX) / BLOCK * BLOCK;
        for block in data[..n].as_chunks_mut::<BLOCK>().0 {
            self.0.decrypt_block(GenericArray::from_mut_slice(block));
        }
    }

    fn decrypted(&self, data: &[u8]) -> Vec<u8> {
        let mut out = data.to_vec();
        self.decrypt(&mut out);
        out
    }
}

enum Opened {
    Param,
    Slice(Vec<u8>, Slice),
    Skip,
    Bad,
}

#[derive(Default)]
struct Votes {
    clear: u32,
    encrypted: u32,
    unclear: u32,
}

/// Opens the NAL units of a stream with one codec and layout.
struct Decoder {
    codec: Codec,
    layout: Layout,
    sets: Sets,
    votes: Votes,
    key_pictures: u32,
    after_key: u32,
}

impl Decoder {
    fn new(codec: Codec, layout: Layout) -> Self {
        Self {
            codec,
            layout,
            sets: Sets::default(),
            votes: Votes::default(),
            key_pictures: 0,
            after_key: 0,
        }
    }

    /// Enough of the stream opened to commit to this layout.
    fn ready(&self) -> bool {
        let votes = &self.votes;
        self.key_pictures > 0
            && self.after_key > 0
            && (self.layout != Layout::HeaderClear
                || votes.clear + votes.encrypted > 0
                || votes.unclear >= UNCLEAR_SAMPLES
                || self.key_pictures > 1)
    }

    fn open(&mut self, cipher: Option<&Cipher>, nal: &[u8]) -> Opened {
        let hdr = self.codec.header_len();
        match (self.layout, cipher) {
            (Layout::Clear, _) => self.accept(nal.to_vec()),
            (_, None) => Opened::Bad,
            _ if nal.len() <= hdr => self.accept(nal.to_vec()),
            (Layout::Whole, Some(cipher)) => self.accept(cipher.decrypted(nal)),
            (Layout::HeaderClear, Some(cipher)) => match self.codec.kind(nal) {
                Kind::Slice { irap: false } => self.inter(cipher, nal),
                Kind::Other => Opened::Skip,
                _ => self.accept(body_decrypted(cipher, nal, hdr)),
            },
            (Layout::TypeHint, Some(cipher)) => {
                let mut readings = Vec::with_capacity(3);
                if nal.len() >= hdr + BLOCK {
                    let inner = cipher.decrypted(&nal[hdr..]);
                    if inner[..hdr] == nal[..hdr] {
                        readings.push(inner);
                    }
                }
                if nal.len() > 2 * hdr && nal[hdr..2 * hdr] == nal[..hdr] {
                    readings.push(nal[hdr..].to_vec());
                }
                readings.push(nal.to_vec());
                let mut last = Opened::Skip;
                for reading in readings {
                    last = self.accept(reading);
                    if matches!(last, Opened::Param | Opened::Slice(..)) {
                        break;
                    }
                }
                last
            }
        }
    }

    /// An inter slice in [`Layout::HeaderClear`]: whichever reading parses, the majority
    /// so far when both do.
    fn inter(&mut self, cipher: &Cipher, nal: &[u8]) -> Opened {
        let hdr = self.codec.header_len();
        if nal.len() < hdr + BLOCK {
            return self.accept(nal.to_vec());
        }
        let decrypted = body_decrypted(cipher, nal, hdr);
        let read = (
            self.sets.slice(self.codec, nal),
            self.sets.slice(self.codec, &decrypted),
        );
        let votes = &mut self.votes;
        let (plain, slice) = match read {
            (Some(s), None) => {
                votes.clear += 1;
                (nal.to_vec(), s)
            }
            (None, Some(s)) => {
                votes.encrypted += 1;
                (decrypted, s)
            }
            (Some(clear), Some(dec)) => {
                votes.unclear += 1;
                if votes.encrypted > votes.clear {
                    (decrypted, dec)
                } else {
                    (nal.to_vec(), clear)
                }
            }
            (None, None) => return Opened::Bad,
        };
        self.count(slice);
        Opened::Slice(plain, slice)
    }

    fn accept(&mut self, plain: Vec<u8>) -> Opened {
        match self.codec.kind(&plain) {
            Kind::Slice { .. } => match self.sets.slice(self.codec, &plain) {
                Some(slice) => {
                    self.count(slice);
                    Opened::Slice(plain, slice)
                }
                None => Opened::Bad,
            },
            Kind::Other => Opened::Skip,
            kind if self.sets.add(self.codec, kind, &plain) => Opened::Param,
            _ => Opened::Skip,
        }
    }

    fn count(&mut self, slice: Slice) {
        if self.key_pictures > 0 {
            self.after_key += 1;
        }
        if slice.irap && slice.first_in_picture {
            self.key_pictures += 1;
        }
    }
}

fn body_decrypted(cipher: &Cipher, nal: &[u8], hdr: usize) -> Vec<u8> {
    let mut out = nal.to_vec();
    cipher.decrypt(&mut out[hdr..]);
    out
}

/// NAL headers that a clear header of `codec` can have, as streams start mid-picture.
fn plausible(codec: Codec, nal: &[u8]) -> bool {
    match (codec, nal) {
        (Codec::H264, [b, ..]) => b & 0x80 == 0 && matches!(b & 0x1F, 1 | 5..=9),
        (Codec::H265, [b0, b1, ..]) => {
            b0 & 0x81 == 0
                && b1 & 0xF8 == 0
                && b1 & 7 != 0
                && matches!(b0 >> 1, 0..=2 | 4 | 19..=21 | 32..=35 | 39 | 40)
        }
        _ => false,
    }
}

/// What clear NAL headers showed while no layout opened the stream.
#[derive(Default)]
struct Evidence {
    nals: u32,
    plausible: [u32; 2],
    params: [bool; 2],
    keys_after_params: [u32; 2],
}

const CODECS: [Codec; 2] = [Codec::H264, Codec::H265];

impl Evidence {
    fn see(&mut self, nal: &[u8]) {
        self.nals += 1;
        for (i, codec) in CODECS.into_iter().enumerate() {
            if !plausible(codec, nal) {
                continue;
            }
            self.plausible[i] += 1;
            match (codec, codec.kind(nal)) {
                (Codec::H264, Kind::Sps) | (Codec::H265, Kind::Vps) => self.params[i] = true,
                (_, Kind::Slice { irap: true }) if self.params[i] => self.keys_after_params[i] += 1,
                _ => {}
            }
        }
    }

    fn headers_clear(&self, i: usize) -> bool {
        self.plausible[i] * 2 >= self.nals
    }

    /// Clear headers show parameter sets and key slices, yet no layout opens them.
    fn code_fails(&self) -> bool {
        (0..2).any(|i| self.headers_clear(i) && self.params[i] && self.keys_after_params[i] >= 2)
    }

    /// The stream looks clear and simply hasn't reached a key picture.
    fn waiting_for_key(&self) -> bool {
        (0..2).any(|i| self.headers_clear(i) && !self.params[i])
    }
}

enum Stage {
    Undecided {
        pieces: Vec<Piece>,
        bytes: usize,
        candidates: Vec<Decoder>,
        evidence: Evidence,
    },
    Decided(Decoder),
}

/// Slices into pictures. A picture is complete when the next one starts.
struct Assembler {
    slices: Vec<Vec<u8>>,
    bytes: usize,
    ts: u32,
    key: bool,
    waiting: bool,
}

impl Assembler {
    fn slice(&mut self, nal: Vec<u8>, ts: u32, slice: Slice) -> Option<(u32, bool, Vec<Vec<u8>>)> {
        let done = if slice.first_in_picture && !self.slices.is_empty() {
            self.take()
        } else {
            None
        };
        if self.slices.is_empty() {
            if !slice.first_in_picture {
                return done;
            }
            (self.ts, self.key) = (ts, slice.irap);
        }
        self.bytes += nal.len();
        self.slices.push(nal);
        if self.bytes > PICTURE_BYTES {
            self.gap();
        }
        done
    }

    fn take(&mut self) -> Option<(u32, bool, Vec<Vec<u8>>)> {
        let slices = std::mem::take(&mut self.slices);
        self.bytes = 0;
        if self.key {
            self.waiting = false;
        }
        (!self.waiting).then_some((self.ts, self.key, slices))
    }

    fn gap(&mut self) {
        self.slices.clear();
        self.bytes = 0;
        self.waiting = true;
    }
}

pub(super) struct Video {
    cipher: Option<Cipher>,
    stage: Stage,
    pictures: Assembler,
    /// Slices dropped because they didn't open, and pictures lost with them.
    pub(super) damaged: u64,
}

impl Video {
    pub(super) fn new(code: Option<&SecretString>) -> Self {
        let cipher = code.filter(|c| !c.is_empty()).map(Cipher::new);
        let layouts: &[Layout] = if cipher.is_some() {
            &[
                Layout::Clear,
                Layout::HeaderClear,
                Layout::TypeHint,
                Layout::Whole,
            ]
        } else {
            &[Layout::Clear]
        };
        let candidates = CODECS
            .into_iter()
            .flat_map(|c| layouts.iter().map(move |l| Decoder::new(c, *l)))
            .collect();
        Self {
            cipher,
            stage: Stage::Undecided {
                pieces: Vec::new(),
                bytes: 0,
                candidates,
                evidence: Evidence::default(),
            },
            pictures: Assembler {
                slices: Vec::new(),
                bytes: 0,
                ts: 0,
                key: false,
                waiting: true,
            },
            damaged: 0,
        }
    }

    pub(super) fn scheme(&self) -> Option<(Codec, Layout)> {
        match &self.stage {
            Stage::Decided(d) => Some((d.codec, d.layout)),
            Stage::Undecided { .. } => None,
        }
    }

    pub(super) fn push(&mut self, piece: Piece) -> Result<Vec<Unit>, Failure> {
        let mut out = Vec::new();
        let Stage::Undecided {
            pieces,
            bytes,
            candidates,
            evidence,
        } = &mut self.stage
        else {
            self.decided(piece, &mut out);
            return Ok(out);
        };
        match &piece {
            Piece::Codec(codec) => {
                candidates.retain(|d| d.codec == *codec);
                return Ok(out);
            }
            Piece::Nal { data, .. } => {
                for d in candidates.iter_mut() {
                    d.open(self.cipher.as_ref(), data);
                }
                evidence.see(data);
                *bytes += data.len();
            }
            Piece::Gap => {}
        }
        pieces.push(piece);
        if let Some(i) = candidates.iter().position(Decoder::ready) {
            self.decide(i, &mut out);
            return Ok(out);
        }
        if pieces.len() > UNDECIDED_NALS || *bytes > UNDECIDED_BYTES {
            if let Some(i) = candidates.iter().position(|d| d.key_pictures > 0) {
                self.decide(i, &mut out);
                return Ok(out);
            }
            while pieces.len() > UNDECIDED_NALS / 2 || *bytes > UNDECIDED_BYTES / 2 {
                if let Piece::Nal { data, .. } = pieces.remove(0) {
                    *bytes -= data.len();
                }
            }
        }
        if evidence.code_fails() && candidates.iter().all(|d| d.key_pictures == 0) {
            return Err(self.verdict());
        }
        Ok(out)
    }

    /// Why no picture came out in time.
    pub(super) fn verdict(&self) -> Failure {
        match &self.stage {
            Stage::Undecided {
                candidates,
                evidence,
                ..
            } if evidence.nals > 0
                && candidates.iter().all(|d| d.key_pictures == 0)
                && !evidence.waiting_for_key() =>
            {
                if self.cipher.is_some() {
                    Failure::CodeRejected
                } else {
                    Failure::CodeMissing
                }
            }
            _ => Failure::NoPicture,
        }
    }

    fn decide(&mut self, i: usize, out: &mut Vec<Unit>) {
        let Stage::Undecided {
            pieces, candidates, ..
        } = &mut self.stage
        else {
            return;
        };
        let decoder = candidates.swap_remove(i);
        let pieces = std::mem::take(pieces);
        self.stage = Stage::Decided(decoder);
        for piece in pieces {
            self.decided(piece, out);
        }
    }

    fn decided(&mut self, piece: Piece, out: &mut Vec<Unit>) {
        let Stage::Decided(decoder) = &mut self.stage else {
            return;
        };
        let done = match piece {
            Piece::Codec(_) => None,
            Piece::Gap => {
                self.pictures.gap();
                None
            }
            Piece::Nal { data, ts } => match decoder.open(self.cipher.as_ref(), &data) {
                Opened::Slice(plain, slice) => self.pictures.slice(plain, ts, slice),
                Opened::Bad => {
                    self.damaged += 1;
                    self.pictures.gap();
                    None
                }
                Opened::Param | Opened::Skip => None,
            },
        };
        if let Some((ts, key, slices)) = done {
            out.push(Unit {
                ts,
                key,
                params: if key { decoder.sets.raw() } else { Vec::new() },
                slices,
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::relay::fixtures::*;

    fn run(video: &mut Video, nals: &[Vec<u8>]) -> Result<Vec<Unit>, Failure> {
        let mut units = Vec::new();
        for (i, nal) in nals.iter().enumerate() {
            units.extend(video.push(Piece::Nal {
                data: nal.clone(),
                ts: 3000 * i as u32,
            })?);
        }
        Ok(units)
    }

    fn stream(gop: &Gop, encrypt: impl Fn(&[u8]) -> Vec<u8>) -> Vec<Vec<u8>> {
        gop.params
            .iter()
            .chain(&gop.slices)
            .map(|n| encrypt(n))
            .collect()
    }

    fn pictures(gop: &Gop, units: &[Unit]) {
        assert!(!units.is_empty());
        assert!(units[0].key);
        assert_eq!(units[0].params, gop.params);
        let slices: Vec<_> = units.iter().flat_map(|u| u.slices.clone()).collect();
        assert_eq!(slices, gop.slices[..slices.len()]);
        assert_eq!(
            slices.len(),
            gop.slices.len() - 1,
            "the last picture is still open"
        );
    }

    #[test]
    fn each_known_layout_opens_with_the_right_code() {
        for codec in [Codec::H264, Codec::H265] {
            let gop = Gop::new(codec, 12);
            let hdr = codec.header_len();
            type Seal<'a> = Box<dyn Fn(&[u8]) -> Vec<u8> + 'a>;
            let cases: Vec<(&str, Seal, Layout)> = vec![
                ("clear", Box::new(|n: &[u8]| n.to_vec()), Layout::Clear),
                (
                    "header clear, inter clear",
                    Box::new(|n: &[u8]| header_clear(codec, n, CODE, false)),
                    Layout::HeaderClear,
                ),
                (
                    "header clear, inter encrypted",
                    Box::new(|n: &[u8]| header_clear(codec, n, CODE, true)),
                    Layout::HeaderClear,
                ),
                (
                    "type hint",
                    Box::new(move |n: &[u8]| type_hint(codec, n, CODE, hdr)),
                    Layout::TypeHint,
                ),
                ("whole", Box::new(|n: &[u8]| whole(n, CODE)), Layout::Whole),
            ];
            for (name, encrypt, layout) in cases {
                let mut video = Video::new(Some(&SecretString::new(CODE)));
                let units = run(&mut video, &stream(&gop, encrypt)).unwrap();
                pictures(&gop, &units);
                assert_eq!(video.scheme(), Some((codec, layout)), "{codec:?} {name}");
            }
        }
    }

    #[test]
    fn a_clear_stream_needs_no_code() {
        let gop = Gop::new(Codec::H264, 6);
        let mut video = Video::new(None);
        pictures(
            &gop,
            &run(&mut video, &stream(&gop, |n| n.to_vec())).unwrap(),
        );
    }

    #[test]
    fn a_wrong_code_is_told_apart_from_missing_video() {
        for codec in [Codec::H264, Codec::H265] {
            let gop = Gop::new(codec, 6);
            let twice: Vec<_> = (0..2)
                .flat_map(|_| stream(&gop, |n| header_clear(codec, n, CODE, false)))
                .collect();
            let mut wrong = Video::new(Some(&SecretString::new("ABCDEG")));
            assert_eq!(run(&mut wrong, &twice).err(), Some(Failure::CodeRejected));
            let mut missing = Video::new(None);
            assert_eq!(run(&mut missing, &twice).err(), Some(Failure::CodeMissing));

            let mut empty = Video::new(Some(&SecretString::new(CODE)));
            assert_eq!(empty.verdict(), Failure::NoPicture);
            let mid_gop: Vec<_> = gop.slices[1..].to_vec();
            assert!(run(&mut empty, &mid_gop).unwrap().is_empty());
            assert_eq!(empty.verdict(), Failure::NoPicture, "{codec:?}");
        }
    }

    #[test]
    fn a_wrong_code_on_whole_units_is_reported_when_time_runs_out() {
        let gop = Gop::new(Codec::H264, 6);
        let mut video = Video::new(Some(&SecretString::new("WRONG1")));
        let units = run(&mut video, &stream(&gop, |n| whole(n, CODE))).unwrap();
        assert!(units.is_empty());
        assert_eq!(video.verdict(), Failure::CodeRejected);
    }

    #[test]
    fn a_damaged_slice_drops_pictures_until_the_next_key() {
        let gop = Gop::new(Codec::H264, 6);
        let mut nals = stream(&gop, |n| n.to_vec());
        let next = Gop::new(Codec::H264, 3);
        nals.extend(stream(&next, |n| n.to_vec()));
        nals[gop.params.len() + 3].truncate(2);
        nals[gop.params.len() + 3][1] = 0;
        let mut video = Video::new(None);
        let units = run(&mut video, &nals).unwrap();
        let keys: Vec<bool> = units.iter().map(|u| u.key).collect();
        assert_eq!(keys, [true, false, true, false]);
        assert_eq!(video.damaged, 1);
    }

    #[test]
    fn a_gap_waits_for_a_key_picture() {
        let gop = Gop::new(Codec::H265, 5);
        let mut video = Video::new(None);
        let nals = stream(&gop, |n| n.to_vec());
        let mut units = run(&mut video, &nals[..gop.params.len() + 3]).unwrap();
        units.extend(video.push(Piece::Gap).unwrap());
        units.extend(run(&mut video, &nals[gop.params.len() + 3..]).unwrap());
        units.extend(run(&mut video, &stream(&gop, |n| n.to_vec())).unwrap());
        let keys: Vec<bool> = units.iter().map(|u| u.key).collect();
        assert_eq!(keys, [true, false, true, false, false, false]);
    }

    #[test]
    fn noise_never_panics_and_never_makes_a_picture() {
        let mut rng = Lcg(5);
        for code in [None, Some(SecretString::new(CODE))] {
            let mut video = Video::new(code.as_ref());
            for _ in 0..3000 {
                let len = (rng.next() % 300) as usize;
                let piece = Piece::Nal {
                    data: rng.bytes(len),
                    ts: 0,
                };
                assert!(video.push(piece).unwrap_or_default().is_empty());
            }
        }
    }
}
