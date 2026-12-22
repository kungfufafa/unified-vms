//! H.264 and H.265 parameter sets and slice headers, parsed far enough to tell a correctly
//! decrypted NAL unit from noise. A random byte string almost never passes these checks.

use std::collections::BTreeMap;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Codec {
    H264,
    H265,
}

/// What a NAL unit is, from its (plain) header.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Kind {
    Vps,
    Sps,
    Pps,
    Slice { irap: bool },
    Other,
}

impl Codec {
    pub(super) fn header_len(self) -> usize {
        match self {
            Self::H264 => 1,
            Self::H265 => 2,
        }
    }

    pub(super) fn name(self) -> &'static str {
        match self {
            Self::H264 => "h264",
            Self::H265 => "h265",
        }
    }

    pub(super) fn kind(self, nal: &[u8]) -> Kind {
        let Some(&b) = nal.first() else {
            return Kind::Other;
        };
        if b & 0x80 != 0 {
            return Kind::Other;
        }
        match self {
            Self::H264 => match b & 0x1F {
                1 => Kind::Slice { irap: false },
                5 => Kind::Slice { irap: true },
                7 => Kind::Sps,
                8 => Kind::Pps,
                _ => Kind::Other,
            },
            Self::H265 => match (b >> 1) & 0x3F {
                0..=9 => Kind::Slice { irap: false },
                16..=21 => Kind::Slice { irap: true },
                32 => Kind::Vps,
                33 => Kind::Sps,
                34 => Kind::Pps,
                _ => Kind::Other,
            },
        }
    }
}

/// Reads bits of an RBSP (emulation prevention bytes already removed).
struct Bits<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> Bits<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self { data, pos: 0 }
    }

    fn left(&self) -> usize {
        (self.data.len() * 8).saturating_sub(self.pos)
    }

    fn bit(&mut self) -> Option<u32> {
        let byte = self.data.get(self.pos / 8)?;
        let bit = (byte >> (7 - self.pos % 8)) & 1;
        self.pos += 1;
        Some(u32::from(bit))
    }

    fn flag(&mut self) -> Option<bool> {
        self.bit().map(|b| b == 1)
    }

    fn bits(&mut self, n: u32) -> Option<u32> {
        (0..n).try_fold(0u32, |v, _| Some(v << 1 | self.bit()?))
    }

    fn skip(&mut self, n: usize) -> Option<()> {
        (self.left() >= n).then(|| self.pos += n)
    }

    fn ue(&mut self) -> Option<u32> {
        let mut zeros = 0;
        while self.bit()? == 0 {
            zeros += 1;
            if zeros > 31 {
                return None;
            }
        }
        Some(((1u64 << zeros) - 1 + u64::from(self.bits(zeros)?)) as u32)
    }

    fn ue_max(&mut self, max: u32) -> Option<u32> {
        self.ue().filter(|v| *v <= max)
    }

    fn se(&mut self) -> Option<i32> {
        let v = i64::from(self.ue()?);
        Some(if v % 2 == 1 { (v + 1) / 2 } else { -(v / 2) } as i32)
    }

    fn se_in(&mut self, min: i32, max: i32) -> Option<i32> {
        self.se().filter(|v| (min..=max).contains(v))
    }

    /// Only `rbsp_trailing_bits` remain: a one and then zeros.
    fn trailing(&mut self) -> Option<()> {
        (self.bit()? == 1).then_some(())?;
        (0..self.left())
            .all(|_| self.bit() == Some(0))
            .then_some(())
    }
}

/// The NAL payload without emulation prevention bytes.
pub(super) fn rbsp(payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(payload.len());
    let mut zeros = 0;
    for &b in payload {
        if zeros >= 2 && b == 3 {
            zeros = 0;
            continue;
        }
        zeros = if b == 0 { zeros + 1 } else { 0 };
        out.push(b);
    }
    out
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Sps {
    /// Picture size in macroblocks (H.264) or coding tree blocks (H.265).
    blocks: u32,
    separate_planes: bool,
    frame_num_bits: u32,
    frame_mbs_only: bool,
    poc_type: u32,
    poc_lsb_bits: u32,
    delta_poc_always_zero: bool,
    qp_offset: i32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Pps {
    sps: u32,
    cabac: bool,
    bottom_field_poc: bool,
    redundant_pic_cnt: bool,
    weighted_pred: bool,
    weighted_bipred: u32,
    init_qp: i32,
    deblocking_control: bool,
    dependent_slices: bool,
    output_flag: bool,
    extra_slice_bits: u32,
}

/// A slice header that parsed against the known parameter sets.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Slice {
    pub first_in_picture: bool,
    pub irap: bool,
}

const H264_PROFILES: [u32; 15] = [
    66, 77, 88, 100, 110, 122, 244, 44, 83, 86, 118, 128, 138, 139, 134,
];
const H264_LEVELS: [u32; 20] = [
    9, 10, 11, 12, 13, 20, 21, 22, 30, 31, 32, 40, 41, 42, 50, 51, 52, 60, 61, 62,
];

/// Longest parameter set kept, and the most bytes of them. Cameras send a few of under 1 KiB.
/// Every key picture carries all of them.
const SET_LIMIT: usize = 4 * 1024;
const SETS_LIMIT: usize = 64 * 1024;

/// The parameter sets of one stream: parsed for checking slices, raw for the decoder.
#[derive(Default)]
pub(super) struct Sets {
    vps: BTreeMap<u32, Vec<u8>>,
    sps: BTreeMap<u32, (Sps, Vec<u8>)>,
    pps: BTreeMap<u32, (Pps, Vec<u8>)>,
}

impl Sets {
    /// Parses a parameter set and keeps it. False when it doesn't parse or there is no room.
    pub(super) fn add(&mut self, codec: Codec, kind: Kind, nal: &[u8]) -> bool {
        if nal.len() > SET_LIMIT || self.size() + nal.len() > SETS_LIMIT {
            return false;
        }
        let body = rbsp(&nal[codec.header_len().min(nal.len())..]);
        let mut bits = Bits::new(&body);
        let raw = nal.to_vec();
        match (codec, kind) {
            (Codec::H265, Kind::Vps) => h265_vps(&mut bits).map(|id| {
                self.vps.insert(id, raw);
            }),
            (Codec::H264, Kind::Sps) => h264_sps(&mut bits).map(|(id, sps)| {
                self.sps.insert(id, (sps, raw));
            }),
            (Codec::H265, Kind::Sps) => h265_sps(&mut bits).map(|(id, sps)| {
                self.sps.insert(id, (sps, raw));
            }),
            (Codec::H264, Kind::Pps) => self.h264_pps(&mut bits).map(|(id, pps)| {
                self.pps.insert(id, (pps, raw));
            }),
            (Codec::H265, Kind::Pps) => self.h265_pps(&mut bits).map(|(id, pps)| {
                self.pps.insert(id, (pps, raw));
            }),
            _ => None,
        }
        .is_some()
    }

    fn size(&self) -> usize {
        let vps = self.vps.values().map(Vec::len);
        let sps = self.sps.values().map(|(_, raw)| raw.len());
        vps.chain(sps)
            .chain(self.pps.values().map(|(_, raw)| raw.len()))
            .sum()
    }

    /// Every parameter set, in decoder order (VPS, SPS, PPS).
    pub(super) fn raw(&self) -> Vec<Vec<u8>> {
        let vps = self.vps.values().cloned();
        let sps = self.sps.values().map(|(_, raw)| raw.clone());
        vps.chain(sps)
            .chain(self.pps.values().map(|(_, raw)| raw.clone()))
            .collect()
    }

    fn pps_with_sps(&self, id: u32) -> Option<(&Pps, &Sps)> {
        let (pps, _) = self.pps.get(&id)?;
        Some((pps, &self.sps.get(&pps.sps)?.0))
    }

    /// Parses a slice header against the known parameter sets.
    pub(super) fn slice(&self, codec: Codec, nal: &[u8]) -> Option<Slice> {
        let kind = codec.kind(nal);
        let Kind::Slice { irap } = kind else {
            return None;
        };
        if nal.len() <= codec.header_len() {
            return None;
        }
        // Slice headers are short; the bytes after them don't matter here.
        let head = &nal[codec.header_len()..nal.len().min(codec.header_len() + 96)];
        let body = rbsp(head);
        let mut bits = Bits::new(&body);
        let first = match codec {
            Codec::H264 => self.h264_slice(&mut bits, nal[0], irap),
            Codec::H265 => self.h265_slice(&mut bits, nal[0] >> 1 & 0x3F, irap),
        }?;
        Some(Slice {
            first_in_picture: first,
            irap,
        })
    }

    fn h264_pps(&self, b: &mut Bits) -> Option<(u32, Pps)> {
        let id = b.ue_max(255)?;
        let sps_id = b.ue_max(31)?;
        let sps = &self.sps.get(&sps_id)?.0;
        let cabac = b.flag()?;
        let bottom_field_poc = b.flag()?;
        b.ue_max(0)?; // slice groups (FMO) are not used by cameras
        b.ue_max(31)?;
        b.ue_max(31)?;
        let weighted_pred = b.flag()?;
        let weighted_bipred = b.bits(2).filter(|v| *v <= 2)?;
        let init_qp = 26 + b.se_in(-26 - sps.qp_offset, 25)?;
        b.se_in(-26, 25)?;
        b.se_in(-12, 12)?;
        let deblocking_control = b.flag()?;
        b.flag()?;
        let redundant_pic_cnt = b.flag()?;
        Some((
            id,
            Pps {
                sps: sps_id,
                cabac,
                bottom_field_poc,
                redundant_pic_cnt,
                weighted_pred,
                weighted_bipred,
                init_qp,
                deblocking_control,
                dependent_slices: false,
                output_flag: false,
                extra_slice_bits: 0,
            },
        ))
    }

    /// The H.264 slice header up to the deblocking parameters. Returns whether the slice
    /// starts a picture.
    fn h264_slice(&self, b: &mut Bits, header: u8, idr: bool) -> Option<bool> {
        let first_mb = b.ue()?;
        let slice_type = b.ue_max(9)? % 5;
        let (pps, sps) = self.pps_with_sps(b.ue_max(255)?)?;
        if first_mb >= sps.blocks || (idr && !matches!(slice_type, 2 | 4)) {
            return None;
        }
        if sps.separate_planes {
            b.bits(2).filter(|v| *v <= 2)?;
        }
        let frame_num = b.bits(sps.frame_num_bits)?;
        if idr && frame_num != 0 {
            return None;
        }
        let mut field = false;
        if !sps.frame_mbs_only {
            field = b.flag()?;
            if field {
                b.flag()?;
            }
        }
        if idr {
            b.ue_max(65535)?;
        }
        if sps.poc_type == 0 {
            b.bits(sps.poc_lsb_bits)?;
            if pps.bottom_field_poc && !field {
                b.se()?;
            }
        }
        if sps.poc_type == 1 && !sps.delta_poc_always_zero {
            b.se()?;
            if pps.bottom_field_poc && !field {
                b.se()?;
            }
        }
        if pps.redundant_pic_cnt {
            b.ue_max(127)?;
        }
        let (p, bi, intra) = (
            matches!(slice_type, 0 | 3),
            slice_type == 1,
            slice_type >= 2,
        );
        if bi {
            b.flag()?;
        }
        if (p || bi) && b.flag()? {
            b.ue_max(31)?;
            if bi {
                b.ue_max(31)?;
            }
        }
        if !intra {
            for _ in 0..if bi { 2 } else { 1 } {
                if b.flag()? {
                    reordering(b)?;
                }
            }
        }
        if (pps.weighted_pred && p) || (pps.weighted_bipred == 1 && bi) {
            // The prediction weight table follows; what was read is enough.
            return Some(first_mb == 0);
        }
        if header & 0x60 != 0 {
            if idr {
                b.bits(2)?;
            } else if b.flag()? {
                marking(b)?;
            }
        }
        if pps.cabac && !intra {
            b.ue_max(2)?;
        }
        b.se_in(-pps.init_qp - sps.qp_offset, 51 - pps.init_qp)?;
        if slice_type >= 3 {
            if slice_type == 3 {
                b.flag()?;
            }
            b.se_in(-51, 51)?;
        }
        if pps.deblocking_control && b.ue_max(2)? != 1 {
            b.se_in(-6, 6)?;
            b.se_in(-6, 6)?;
        }
        Some(first_mb == 0)
    }

    fn h265_pps(&self, b: &mut Bits) -> Option<(u32, Pps)> {
        let id = b.ue_max(63)?;
        let sps_id = b.ue_max(15)?;
        let sps = &self.sps.get(&sps_id)?.0;
        let dependent_slices = b.flag()?;
        let output_flag = b.flag()?;
        let extra_slice_bits = b.bits(3)?;
        b.skip(2)?;
        b.ue_max(14)?;
        b.ue_max(14)?;
        let init_qp = 26 + b.se_in(-26 - sps.qp_offset, 25)?;
        b.skip(2)?;
        if b.flag()? {
            b.ue_max(3)?;
        }
        b.se_in(-12, 12)?;
        b.se_in(-12, 12)?;
        Some((
            id,
            Pps {
                sps: sps_id,
                cabac: true,
                bottom_field_poc: false,
                redundant_pic_cnt: false,
                weighted_pred: false,
                weighted_bipred: 0,
                init_qp,
                deblocking_control: false,
                dependent_slices,
                output_flag,
                extra_slice_bits,
            },
        ))
    }

    /// The H.265 slice segment header up to the picture order count.
    fn h265_slice(&self, b: &mut Bits, nal_type: u8, irap: bool) -> Option<bool> {
        let first = b.flag()?;
        if irap {
            b.flag()?;
        }
        let (pps, sps) = self.pps_with_sps(b.ue_max(63)?)?;
        let mut dependent = false;
        if !first {
            if pps.dependent_slices {
                dependent = b.flag()?;
            }
            let bits = u32::BITS - (sps.blocks - 1).leading_zeros();
            b.bits(bits).filter(|a| *a < sps.blocks && *a > 0)?;
        }
        if !dependent {
            b.bits(pps.extra_slice_bits)?;
            let slice_type = b.ue_max(2)?;
            if irap && slice_type != 2 {
                return None;
            }
            if pps.output_flag {
                b.flag()?;
            }
            if sps.separate_planes {
                b.bits(2).filter(|v| *v <= 2)?;
            }
            if !matches!(nal_type, 19 | 20) {
                b.bits(sps.poc_lsb_bits)?;
            }
        }
        Some(first)
    }
}

fn reordering(b: &mut Bits) -> Option<()> {
    for _ in 0..33 {
        match b.ue_max(5)? {
            3 => return Some(()),
            0..=2 | 4 | 5 => {
                b.ue()?;
            }
            _ => return None,
        }
    }
    None
}

fn marking(b: &mut Bits) -> Option<()> {
    for _ in 0..67 {
        match b.ue_max(6)? {
            0 => return Some(()),
            3 => {
                b.ue()?;
                b.ue()?;
            }
            5 => {}
            _ => {
                b.ue()?;
            }
        }
    }
    None
}

fn h264_sps(b: &mut Bits) -> Option<(u32, Sps)> {
    let profile = b.bits(8).filter(|p| H264_PROFILES.contains(p))?;
    b.bits(8).filter(|c| c & 0x03 == 0)?;
    b.bits(8).filter(|l| H264_LEVELS.contains(l))?;
    let id = b.ue_max(31)?;
    let mut separate_planes = false;
    let mut qp_offset = 0;
    if ![66, 77, 88].contains(&profile) {
        let chroma = b.ue_max(3)?;
        if chroma == 3 {
            separate_planes = b.flag()?;
        }
        qp_offset = 6 * b.ue_max(6)? as i32;
        b.ue_max(6)?;
        b.flag()?;
        if b.flag()? {
            for i in 0..if chroma == 3 { 12 } else { 8 } {
                if b.flag()? {
                    scaling_list(b, if i < 6 { 16 } else { 64 })?;
                }
            }
        }
    }
    let frame_num_bits = b.ue_max(12)? + 4;
    let poc_type = b.ue_max(2)?;
    let mut poc_lsb_bits = 0;
    let mut delta_poc_always_zero = false;
    if poc_type == 0 {
        poc_lsb_bits = b.ue_max(12)? + 4;
    } else if poc_type == 1 {
        delta_poc_always_zero = b.flag()?;
        b.se()?;
        b.se()?;
        for _ in 0..b.ue_max(255)? {
            b.se()?;
        }
    }
    b.ue_max(16)?;
    b.flag()?;
    let width = b.ue_max(1023)? + 1;
    let map_units = b.ue_max(1023)? + 1;
    let frame_mbs_only = b.flag()?;
    if !frame_mbs_only {
        b.flag()?;
    }
    b.flag()?;
    let height = map_units * if frame_mbs_only { 1 } else { 2 };
    if b.flag()? {
        let (l, r, t, bt) = (b.ue()?, b.ue()?, b.ue()?, b.ue()?);
        let crop = |a: u32, b: u32, size: u32| u64::from(a) + u64::from(b) >= u64::from(size) * 8;
        if crop(l, r, width) || crop(t, bt, height) {
            return None;
        }
    }
    if !b.flag()? {
        b.trailing()?;
    }
    Some((
        id,
        Sps {
            blocks: width * height,
            separate_planes,
            frame_num_bits,
            frame_mbs_only,
            poc_type,
            poc_lsb_bits,
            delta_poc_always_zero,
            qp_offset,
        },
    ))
}

fn scaling_list(b: &mut Bits, size: usize) -> Option<()> {
    let (mut last, mut next) = (8i32, 8i32);
    for _ in 0..size {
        if next != 0 {
            next = (last + b.se_in(-128, 127)? + 256) % 256;
        }
        if next != 0 {
            last = next;
        }
    }
    Some(())
}

/// `profile_tier_level` with the general profile present.
fn profile_tier_level(b: &mut Bits, sub_layers: u32) -> Option<()> {
    b.bits(2).filter(|space| *space == 0)?;
    b.skip(1)?;
    b.bits(5).filter(|p| *p <= 11)?;
    b.skip(32 + 4 + 43 + 1)?;
    b.bits(8).filter(|level| *level > 0)?;
    let mut present = Vec::new();
    for _ in 0..sub_layers {
        present.push((b.flag()?, b.flag()?));
    }
    if sub_layers > 0 {
        b.skip(2 * (8 - sub_layers as usize))?;
    }
    for (profile, level) in present {
        b.skip(if profile { 88 } else { 0 } + if level { 8 } else { 0 })?;
    }
    Some(())
}

fn h265_vps(b: &mut Bits) -> Option<u32> {
    let id = b.bits(4)?;
    b.skip(2 + 6)?;
    let sub_layers = b.bits(3).filter(|s| *s <= 6)?;
    b.skip(1)?;
    b.bits(16).filter(|r| *r == 0xFFFF)?;
    profile_tier_level(b, sub_layers)?;
    Some(id)
}

fn h265_sps(b: &mut Bits) -> Option<(u32, Sps)> {
    b.skip(4)?;
    let sub_layers = b.bits(3).filter(|s| *s <= 6)?;
    b.skip(1)?;
    profile_tier_level(b, sub_layers)?;
    let id = b.ue_max(15)?;
    let chroma = b.ue_max(3)?;
    let separate_planes = chroma == 3 && b.flag()?;
    let width = b.ue().filter(|w| (8..=16888).contains(w))?;
    let height = b.ue().filter(|h| (8..=16888).contains(h))?;
    if b.flag()? {
        for _ in 0..4 {
            b.ue_max(8448)?;
        }
    }
    let qp_offset = 6 * b.ue_max(8)? as i32;
    b.ue_max(8)?;
    let poc_lsb_bits = b.ue_max(12)? + 4;
    let all = b.flag()?;
    for _ in if all { 0 } else { sub_layers }..=sub_layers {
        b.ue_max(15)?;
        b.ue_max(15)?;
        b.ue()?;
    }
    let min_cb = b.ue_max(3)? + 3;
    let ctb = min_cb + b.ue_max(3)?;
    b.ue_max(3)?;
    b.ue_max(3)?;
    b.ue_max(4)?;
    b.ue_max(4)?;
    if !(4..=6).contains(&ctb) || width % (1 << min_cb) != 0 || height % (1 << min_cb) != 0 {
        return None;
    }
    let ctbs = |n: u32| n.div_ceil(1 << ctb);
    Some((
        id,
        Sps {
            blocks: ctbs(width) * ctbs(height),
            separate_planes,
            frame_num_bits: 0,
            frame_mbs_only: true,
            poc_type: 0,
            poc_lsb_bits,
            delta_poc_always_zero: false,
            qp_offset,
        },
    ))
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use crate::relay::fixtures::*;

    #[test]
    fn exp_golomb_and_emulation_prevention_read_back() {
        let mut w = BitWriter::default();
        for v in [0, 1, 2, 7, 254, 65535] {
            w.ue(v);
        }
        for v in [0, 1, -1, 25, -26] {
            w.se(v);
        }
        let bytes = w.finish();
        let mut b = Bits::new(&bytes);
        for v in [0, 1, 2, 7, 254, 65535] {
            assert_eq!(b.ue(), Some(v));
        }
        for v in [0, 1, -1, 25, -26] {
            assert_eq!(b.se(), Some(v));
        }
        assert_eq!(b.trailing(), Some(()));
        assert_eq!(rbsp(&[0, 0, 3, 1, 0, 0, 3, 0, 0, 3]), [0, 0, 1, 0, 0, 0, 0]);
        assert_eq!(
            rbsp(&ebsp(&[0, 0, 0, 0, 1, 0, 0, 2])),
            [0, 0, 0, 0, 1, 0, 0, 2]
        );
    }

    #[test]
    fn real_parameter_sets_and_slices_parse() {
        for codec in [Codec::H264, Codec::H265] {
            let gop = Gop::new(codec, 4);
            let mut sets = Sets::default();
            for p in &gop.params {
                assert!(sets.add(codec, codec.kind(p), p), "{codec:?} {p:02x?}");
            }
            let slices: Vec<_> = gop.slices.iter().map(|s| sets.slice(codec, s)).collect();
            assert_eq!(
                slices[0],
                Some(Slice {
                    first_in_picture: true,
                    irap: true
                })
            );
            assert!(
                slices[1..].iter().all(|s| s.is_some_and(|s| !s.irap)),
                "{codec:?}"
            );
        }
    }

    #[test]
    fn padded_parameter_sets_cannot_fill_the_memory() {
        for codec in [Codec::H264, Codec::H265] {
            let gop = Gop::new(codec, 1);
            let mut sets = Sets::default();
            for p in &gop.params {
                let padded = |len: usize| [p.as_slice(), &vec![0x55; len - p.len()]].concat();
                assert!(!sets.add(codec, codec.kind(p), &padded(SET_LIMIT + 1)));
                assert!(sets.add(codec, codec.kind(p), p), "{codec:?}");
            }
            // A stream repeats its sets all the time: the same ones take no more room.
            let size = sets.size();
            for p in gop.params.iter().cycle().take(1000) {
                assert!(sets.add(codec, codec.kind(p), p));
            }
            assert_eq!(sets.size(), size);
            sets.vps.insert(63, vec![0; SETS_LIMIT]);
            assert!(!sets.add(codec, codec.kind(&gop.params[0]), &gop.params[0]));
        }
    }

    #[test]
    fn a_slice_needs_its_parameter_sets() {
        let gop = Gop::new(Codec::H264, 2);
        let sets = Sets::default();
        assert_eq!(sets.slice(Codec::H264, &gop.slices[0]), None);
    }

    #[test]
    fn noise_does_not_pass_for_a_parameter_set_or_a_key_slice() {
        let mut rng = Lcg(7);
        for codec in [Codec::H264, Codec::H265] {
            let gop = Gop::new(codec, 1);
            let mut sets = Sets::default();
            for p in &gop.params {
                sets.add(codec, codec.kind(p), p);
            }
            let (mut params, mut keys) = (0, 0);
            for _ in 0..20_000 {
                let mut noise = rng.bytes(40);
                noise[..codec.header_len()].copy_from_slice(&gop.params[0][..codec.header_len()]);
                params += usize::from(Sets::default().add(codec, codec.kind(&noise), &noise));
                noise[..codec.header_len()].copy_from_slice(&gop.slices[0][..codec.header_len()]);
                keys += usize::from(sets.slice(codec, &noise).is_some());
            }
            // A layout counts only when both parse. Parameter sets hold enough constraints to
            // almost never pass by chance; slice headers hold fewer, H.265 ones the fewest.
            let limit = match codec {
                Codec::H264 => 100,
                Codec::H265 => 1400,
            };
            assert!(params <= 2, "{codec:?} parameter sets passed {params}");
            assert!(keys <= limit, "{codec:?} key slices passed {keys}");
        }
    }

    #[test]
    fn malformed_input_never_panics() {
        let mut rng = Lcg(11);
        for codec in [Codec::H264, Codec::H265] {
            let gop = Gop::new(codec, 2);
            let mut sets = Sets::default();
            for p in &gop.params {
                sets.add(codec, codec.kind(p), p);
            }
            for len in 0..80 {
                for _ in 0..200 {
                    let nal = rng.bytes(len);
                    let _ = sets.slice(codec, &nal);
                    let _ = Sets::default().add(codec, codec.kind(&nal), &nal);
                }
            }
            for p in gop.params.iter().chain(&gop.slices) {
                for cut in 0..p.len() {
                    let _ = sets.slice(codec, &p[..cut]);
                    let _ = Sets::default().add(codec, codec.kind(p), &p[..cut]);
                }
            }
        }
    }
}
