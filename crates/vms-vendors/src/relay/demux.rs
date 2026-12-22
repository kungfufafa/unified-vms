//! Relay media payloads to NAL units. The relay carries RTP (RFC 6184, RFC 7798), MPEG-PS
//! or MPEG-TS. Lost or reordered data becomes a [`Piece::Gap`], never a glued NAL unit.

use super::Failure;
use super::codec::Codec;
use super::video::Piece;

const NAL_BYTES: usize = 4 << 20;
const BUFFER_BYTES: usize = 4 << 20;
const RTP_VIDEO: u8 = 96;
/// RTP packets held while no packet has shown the codec.
const UNDETECTED_PACKETS: usize = 400;
const TS_PACKET: usize = 188;

pub(super) enum Demux {
    Rtp(Rtp),
    Ps(Ps),
    Ts(Ts),
}

impl Demux {
    /// The container, from the first media payload.
    pub(super) fn detect(payload: &[u8]) -> Result<Self, Failure> {
        match payload {
            [b, ..] if payload.len() >= 12 && b >> 6 == 2 => Ok(Self::Rtp(Rtp::default())),
            [0x47, ..] if payload.len().is_multiple_of(TS_PACKET) => Ok(Self::Ts(Ts::default())),
            [0, 0, 1, 0xBA, ..] => Ok(Self::Ps(Ps::default())),
            _ => Err(Failure::UnknownPayload),
        }
    }

    pub(super) fn name(&self) -> &'static str {
        match self {
            Self::Rtp(_) => "rtp",
            Self::Ps(_) => "mpeg_ps",
            Self::Ts(_) => "mpeg_ts",
        }
    }

    pub(super) fn feed(&mut self, payload: &[u8], out: &mut Vec<Piece>) -> Result<(), Failure> {
        match self {
            Self::Rtp(rtp) => rtp.feed(payload, out),
            Self::Ps(ps) => {
                ps.feed(payload, out);
                Ok(())
            }
            Self::Ts(ts) => {
                ts.feed(payload, out);
                Ok(())
            }
        }
    }
}

fn be16(b: &[u8], at: usize) -> usize {
    usize::from(b[at]) << 8 | usize::from(b[at + 1])
}

fn find(hay: &[u8], needle: &[u8]) -> Option<usize> {
    hay.windows(needle.len()).position(|w| w == needle)
}

#[derive(Default)]
pub(super) struct Rtp {
    codec: Option<Codec>,
    /// Packets (or gaps) held until the codec is known.
    held: Vec<Option<(u32, Vec<u8>)>>,
    next_seq: Option<u16>,
    fragment: Option<Vec<u8>>,
}

impl Rtp {
    fn feed(&mut self, packet: &[u8], out: &mut Vec<Piece>) -> Result<(), Failure> {
        let Some((pt, seq, ts, payload)) = rtp_payload(packet) else {
            self.gap(out);
            return Ok(());
        };
        if pt != RTP_VIDEO {
            return Ok(());
        }
        if let Some(next) = self.next_seq {
            match seq.wrapping_sub(next) {
                0 => {}
                ahead if ahead < 0x8000 => self.gap(out),
                _ => return Ok(()),
            }
        }
        self.next_seq = Some(seq.wrapping_add(1));
        let Some(codec) = self.codec else {
            self.held.push(Some((ts, payload.to_vec())));
            let Some(codec) = payload.first().and_then(|b| detect(*b, payload.get(1))) else {
                return if self.held.len() > UNDETECTED_PACKETS {
                    Err(Failure::UnknownPayload)
                } else {
                    Ok(())
                };
            };
            self.codec = Some(codec);
            out.push(Piece::Codec(codec));
            for held in std::mem::take(&mut self.held) {
                match held {
                    Some((ts, payload)) => self.depacketize(codec, &payload, ts, out),
                    None => self.gap(out),
                }
            }
            return Ok(());
        };
        self.depacketize(codec, payload, ts, out);
        Ok(())
    }

    fn gap(&mut self, out: &mut Vec<Piece>) {
        self.fragment = None;
        if self.codec.is_some() {
            out.push(Piece::Gap);
        } else {
            self.held.push(None);
        }
    }

    fn depacketize(&mut self, codec: Codec, payload: &[u8], ts: u32, out: &mut Vec<Piece>) {
        let hdr = codec.header_len();
        if payload.len() <= hdr {
            return;
        }
        let kind = match codec {
            Codec::H264 => payload[0] & 0x1F,
            Codec::H265 => payload[0] >> 1 & 0x3F,
        };
        let nal = |data: &[u8]| Piece::Nal {
            data: data.to_vec(),
            ts,
        };
        match (codec, kind) {
            (Codec::H264, 28) | (Codec::H265, 49) => {
                let fu = payload[hdr];
                if fu & 0x80 != 0 {
                    let mut header = match codec {
                        Codec::H264 => vec![payload[0] & 0xE0 | fu & 0x1F],
                        Codec::H265 => vec![payload[0] & 0x81 | (fu & 0x3F) << 1, payload[1]],
                    };
                    header.extend_from_slice(&payload[hdr + 1..]);
                    self.fragment = Some(header);
                } else if let Some(fragment) = &mut self.fragment {
                    fragment.extend_from_slice(&payload[hdr + 1..]);
                    if fragment.len() > NAL_BYTES {
                        self.gap(out);
                        return;
                    }
                }
                if fu & 0x40 != 0
                    && let Some(fragment) = self.fragment.take()
                {
                    out.push(Piece::Nal { data: fragment, ts });
                }
            }
            (Codec::H264, 24) | (Codec::H265, 48) => {
                let mut at = hdr;
                while at + 2 <= payload.len() {
                    let size = be16(payload, at);
                    at += 2;
                    let Some(unit) = payload.get(at..at + size).filter(|u| !u.is_empty()) else {
                        break;
                    };
                    out.push(nal(unit));
                    at += size;
                }
            }
            (Codec::H264, 1..=23) | (Codec::H265, 0..=47) => out.push(nal(payload)),
            _ => {}
        }
    }
}

/// Payload type, sequence number, timestamp and payload of an RTP packet.
fn rtp_payload(p: &[u8]) -> Option<(u8, u16, u32, &[u8])> {
    if p.len() < 12 || p[0] >> 6 != 2 {
        return None;
    }
    let mut start = 12 + usize::from(p[0] & 0x0F) * 4;
    if p[0] & 0x10 != 0 {
        start = start.checked_add(4 + 4 * be16(p.get(start..start + 4)?, 2))?;
    }
    let mut end = p.len();
    if p[0] & 0x20 != 0 {
        end = end.checked_sub(usize::from(*p.last()?))?;
    }
    let payload = p.get(start..end)?;
    let ts = u32::from_be_bytes([p[4], p[5], p[6], p[7]]);
    Some((p[1] & 0x7F, u16::from_be_bytes([p[2], p[3]]), ts, payload))
}

/// The codec, from packet types and parameter sets only one of them uses.
fn detect(b0: u8, b1: Option<&u8>) -> Option<Codec> {
    let h265_header = b1.is_some_and(|b1| b0 & 0x81 == 0 && *b1 == 1);
    match (b0 & 0x1F, b0 >> 1 & 0x3F) {
        _ if matches!(b0, 0x67 | 0x68 | 0x65) => Some(Codec::H264),
        (24 | 28, _) if b0 & 0x80 == 0 => Some(Codec::H264),
        (_, 32..=34 | 48 | 49) if h265_header => Some(Codec::H265),
        _ => None,
    }
}

/// An elementary stream cut into NAL units at start codes. A unit is complete at the next
/// start code, or when the next picture's PES packet begins.
#[derive(Default)]
struct Es {
    data: Vec<u8>,
    scanned: usize,
    ts: u32,
}

impl Es {
    fn pes(&mut self, pts: Option<u32>, payload: &[u8], out: &mut Vec<Piece>) {
        if let Some(pts) = pts
            && pts != self.ts
        {
            self.flush(out);
            self.ts = pts;
        }
        self.data.extend_from_slice(payload);
        if self.data.len() > NAL_BYTES {
            self.gap(out);
            return;
        }
        let mut starts = Vec::new();
        let mut at = self.scanned;
        while let Some(i) = find(&self.data[at..], &[0, 0, 1]) {
            starts.push(at + i);
            at += i + 3;
        }
        self.scanned = self.data.len().saturating_sub(2).max(at);
        let Some(&last) = starts.last() else {
            return;
        };
        let first = find(&self.data, &[0, 0, 1]).unwrap_or(last);
        let mut bounds = vec![first];
        bounds.extend(starts.into_iter().filter(|s| *s > first));
        for pair in bounds.windows(2) {
            self.emit(pair[0], pair[1], out);
        }
        self.data.drain(..last);
        self.scanned -= last;
    }

    fn emit(&self, start: usize, end: usize, out: &mut Vec<Piece>) {
        let mut nal = &self.data[start + 3..end];
        while let [rest @ .., 0] = nal {
            nal = rest;
        }
        if !nal.is_empty() {
            out.push(Piece::Nal {
                data: nal.to_vec(),
                ts: self.ts,
            });
        }
    }

    fn flush(&mut self, out: &mut Vec<Piece>) {
        if let Some(start) = find(&self.data, &[0, 0, 1]) {
            self.emit(start, self.data.len(), out);
        }
        self.data.clear();
        self.scanned = 0;
    }

    fn gap(&mut self, out: &mut Vec<Piece>) {
        self.data.clear();
        self.scanned = 0;
        out.push(Piece::Gap);
    }
}

fn pts(header: &[u8]) -> Option<u32> {
    let h = header.get(9..14)?;
    let v = u64::from(h[0] >> 1 & 7) << 30
        | u64::from(h[1]) << 22
        | u64::from(h[2] >> 1) << 15
        | u64::from(h[3]) << 7
        | u64::from(h[4] >> 1);
    Some(v as u32)
}

/// PTS and payload of an MPEG-2 PES packet; `None` when the header is malformed.
fn pes(packet: &[u8]) -> Option<(Option<u32>, &[u8])> {
    if packet.len() < 9 || packet[6] & 0xC0 != 0x80 {
        return None;
    }
    let payload = packet.get(9 + usize::from(packet[8])..)?;
    Some((
        (packet[7] & 0x80 != 0).then(|| pts(packet)).flatten(),
        payload,
    ))
}

fn stream_codec(stream_type: u8) -> Option<Codec> {
    match stream_type {
        0x1B => Some(Codec::H264),
        0x24 => Some(Codec::H265),
        _ => None,
    }
}

#[derive(Default)]
pub(super) struct Ps {
    buf: Vec<u8>,
    synced: bool,
    codec: Option<Codec>,
    es: Es,
}

enum Next {
    Wait,
    Lost,
    Skip(usize),
    Video(usize),
    Map(usize),
}

impl Ps {
    fn feed(&mut self, data: &[u8], out: &mut Vec<Piece>) {
        self.buf.extend_from_slice(data);
        let mut at = 0;
        loop {
            let rest = &self.buf[at..];
            if !self.synced {
                match find(rest, &[0, 0, 1, 0xBA]) {
                    Some(i) => {
                        at += i;
                        self.synced = true;
                    }
                    None => {
                        at = self.buf.len().saturating_sub(3);
                        break;
                    }
                }
                continue;
            }
            match next(rest) {
                Next::Wait if rest.len() <= BUFFER_BYTES => break,
                Next::Wait | Next::Lost => {
                    self.lost(out);
                    at += 1;
                }
                Next::Skip(n) => at += n,
                Next::Map(n) => {
                    if let Some(codec) = psm_codec(&rest[..n])
                        && self.codec != Some(codec)
                    {
                        self.codec = Some(codec);
                        out.push(Piece::Codec(codec));
                    }
                    at += n;
                }
                Next::Video(n) => {
                    match pes(&rest[..n]) {
                        Some((pts, payload)) => self.es.pes(pts, payload, out),
                        None => self.lost(out),
                    }
                    at += n;
                }
            }
        }
        self.buf.drain(..at.min(self.buf.len()));
    }

    fn lost(&mut self, out: &mut Vec<Piece>) {
        self.synced = false;
        self.es.gap(out);
    }
}

fn starts_packet(b: &[u8]) -> bool {
    b.len() >= 4 && b[..3] == [0, 0, 1] && b[3] >= 0xB9
}

/// What starts at `b`, where a pack, system header or PES packet must start. A packet
/// counts only once the next one is seen to start right after it, so data lost inside a
/// packet is noticed before any of it reaches a NAL unit.
fn next(b: &[u8]) -> Next {
    if b.len() < 6 {
        return Next::Wait;
    }
    if b[..3] != [0, 0, 1] {
        return Next::Lost;
    }
    let id = b[3];
    let size = match id {
        0xBA if b.len() < 14 => return Next::Wait,
        0xBA if b[4] >> 6 == 1 => 14 + usize::from(b[13] & 7),
        0xBA if b[4] >> 4 == 2 => 12,
        0xB9 => 4,
        0xE0..=0xEF if be16(b, 4) == 0 => {
            match (6..b.len().saturating_sub(3)).find(|&i| starts_packet(&b[i..])) {
                Some(end) => end,
                None => return Next::Wait,
            }
        }
        0xBB..=0xFF => 6 + be16(b, 4),
        _ => return Next::Lost,
    };
    match b.get(size..size + 4) {
        None => Next::Wait,
        Some(after) if !starts_packet(after) => Next::Lost,
        Some(_) if id == 0xBC => Next::Map(size),
        Some(_) if (0xE0..=0xEF).contains(&id) => Next::Video(size),
        Some(_) => Next::Skip(size),
    }
}

/// The video codec a program stream map announces.
fn psm_codec(psm: &[u8]) -> Option<Codec> {
    let info = be16(psm.get(..10)?, 8);
    let map_at = 10 + info;
    let map_len = be16(psm.get(..map_at + 2)?, map_at);
    let mut at = map_at + 2;
    let end = (map_at + 2 + map_len).min(psm.len());
    while at + 4 <= end {
        let (stream_type, id) = (psm[at], psm[at + 1]);
        if (0xE0..=0xEF).contains(&id)
            && let Some(codec) = stream_codec(stream_type)
        {
            return Some(codec);
        }
        at += 4 + be16(psm, at + 2);
    }
    None
}

#[derive(Default)]
pub(super) struct Ts {
    buf: Vec<u8>,
    pmt: Option<u16>,
    video: Option<u16>,
    counter: Option<u8>,
    es: Es,
}

impl Ts {
    fn feed(&mut self, data: &[u8], out: &mut Vec<Piece>) {
        self.buf.extend_from_slice(data);
        let mut at = 0;
        while self.buf.len() - at >= TS_PACKET {
            if self.buf[at] != 0x47 {
                at += 1;
                if self.counter.take().is_some() {
                    self.es.gap(out);
                }
                continue;
            }
            let packet: [u8; TS_PACKET] = self.buf[at..at + TS_PACKET]
                .try_into()
                .unwrap_or([0; TS_PACKET]);
            self.packet(&packet, out);
            at += TS_PACKET;
        }
        self.buf.drain(..at);
    }

    fn packet(&mut self, p: &[u8; TS_PACKET], out: &mut Vec<Piece>) {
        let pid = u16::from(p[1] & 0x1F) << 8 | u16::from(p[2]);
        let start = p[1] & 0x40 != 0;
        let control = p[3] >> 4 & 3;
        if control & 1 == 0 {
            return;
        }
        let offset = if control & 2 != 0 {
            5 + usize::from(p[4])
        } else {
            4
        };
        let Some(payload) = p.get(offset..) else {
            return;
        };
        if pid == 0 && start {
            self.pmt = section(payload, 0).and_then(|s| {
                s.as_chunks::<4>()
                    .0
                    .iter()
                    .find(|e| e[0] != 0 || e[1] != 0)
                    .map(|e| u16::from(e[2] & 0x1F) << 8 | u16::from(e[3]))
            });
        } else if Some(pid) == self.pmt && start {
            if let Some((video, codec)) = section(payload, 2).and_then(pmt_video) {
                if self.video != Some(video) {
                    out.push(Piece::Codec(codec));
                }
                self.video = Some(video);
            }
        } else if Some(pid) == self.video {
            let counter = p[3] & 0x0F;
            if self.counter.is_some_and(|c| (c + 1) & 0x0F != counter) {
                self.es.gap(out);
            }
            self.counter = Some(counter);
            if start {
                match pes(payload) {
                    Some((pts, data)) => self.es.pes(pts, data, out),
                    None => self.es.gap(out),
                }
            } else {
                self.es.pes(None, payload, out);
            }
        }
    }
}

/// The body of a PSI section with `table`, without header and CRC. PAT bodies start at the
/// program loop, PMT bodies at the program info length.
fn section(payload: &[u8], table: u8) -> Option<&[u8]> {
    let s = payload.get(1 + usize::from(*payload.first()?)..)?;
    if *s.first()? != table {
        return None;
    }
    let len = be16(s.get(..3)?, 1) & 0x0FFF;
    s.get(8..(3 + len).checked_sub(4)?)
}

fn pmt_video(body: &[u8]) -> Option<(u16, Codec)> {
    let mut at = 4 + (be16(body.get(..4)?, 2) & 0x0FFF);
    while at + 5 <= body.len() {
        let pid = u16::from(body[at + 1] & 0x1F) << 8 | u16::from(body[at + 2]);
        if let Some(codec) = stream_codec(body[at]) {
            return Some((pid, codec));
        }
        at += 5 + (be16(body, at + 3) & 0x0FFF);
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::relay::fixtures::*;

    fn nals(pieces: &[Piece]) -> Vec<Vec<u8>> {
        pieces
            .iter()
            .filter_map(|p| match p {
                Piece::Nal { data, .. } => Some(data.clone()),
                _ => None,
            })
            .collect()
    }

    fn gaps(pieces: &[Piece]) -> usize {
        pieces.iter().filter(|p| matches!(p, Piece::Gap)).count()
    }

    fn feed_all(chunks: &[Vec<u8>]) -> Vec<Piece> {
        let mut demux = Demux::detect(&chunks.concat()).unwrap();
        let mut out = Vec::new();
        for c in chunks {
            demux.feed(c, &mut out).unwrap();
        }
        out
    }

    fn pictures(codec: Codec) -> Vec<Vec<Vec<u8>>> {
        let gop = Gop::new(codec, 4);
        let mut first = gop.params.clone();
        first.push(gop.slices[0].clone());
        std::iter::once(first)
            .chain(gop.slices[1..].iter().map(|s| vec![s.clone()]))
            .collect()
    }

    #[test]
    fn rtp_single_fragmented_and_aggregated_units_come_back_whole() {
        for codec in [Codec::H264, Codec::H265] {
            let pics = pictures(codec);
            let all: Vec<_> = pics.iter().flatten().cloned().collect();
            let out = feed_all(&rtp_packets(codec, &pics, 300, true));
            assert!(matches!(out[0], Piece::Codec(c) if c == codec));
            assert_eq!(nals(&out), all, "{codec:?}");
            assert_eq!(gaps(&out), 0);
        }
    }

    #[test]
    fn rtp_loss_and_reordering_never_glue_fragments() {
        let pics = pictures(Codec::H264);
        let all: Vec<_> = pics.iter().flatten().cloned().collect();
        let packets = rtp_packets(Codec::H264, &pics, 200, false);
        for lost in 1..packets.len() - 1 {
            let mut cut = packets.clone();
            cut.remove(lost);
            let out = feed_all(&cut);
            assert_eq!(gaps(&out), 1, "lost {lost}");
            assert!(nals(&out).iter().all(|n| all.contains(n)), "lost {lost}");
        }
        for swap in 1..packets.len() - 1 {
            let mut swapped = packets.clone();
            swapped.swap(swap, swap + 1);
            let out = feed_all(&swapped);
            assert!(gaps(&out) >= 1, "swap {swap}");
            assert!(nals(&out).iter().all(|n| all.contains(n)), "swap {swap}");
        }
        let mut doubled = packets.clone();
        doubled.insert(3, packets[2].clone());
        let out = feed_all(&doubled);
        assert_eq!((nals(&out), gaps(&out)), (all, 0));
    }

    #[test]
    fn ps_survives_any_read_boundary_and_reports_loss() {
        for codec in [Codec::H264, Codec::H265] {
            let pics = pictures(codec);
            let all: Vec<_> = pics.iter().flatten().cloned().collect();
            let (stream, starts) = ps_stream(codec, &pics, 700);
            for size in [1, 7, 188, 1000, stream.len()] {
                let chunks: Vec<_> = stream.chunks(size).map(<[u8]>::to_vec).collect();
                let out = feed_all(&chunks);
                assert!(matches!(out[0], Piece::Codec(c) if c == codec));
                let mut got = nals(&out);
                assert_eq!(
                    got.len(),
                    all.len() - 1,
                    "{codec:?} {size}: last unit stays open"
                );
                got.push(all[all.len() - 1].clone());
                assert_eq!(got, all, "{codec:?} {size}");
            }
            // PS has no sequence numbers. A loss shows only when a packet's length no longer
            // lands on the next packet, so the losses checked lie inside one packet and do not
            // happen to move its end onto another packet start or past the end of the test stream.
            // TCP never reorders.
            let size = 300;
            let visible = |from: usize| {
                starts.iter().find(|&&s| s > from).is_some_and(|&end| {
                    !starts.contains(&from)
                        && end >= from + size
                        && end + size + 4 <= stream.len()
                        && !starts.contains(&(end + size))
                })
            };
            let mut checked = 0;
            for from in (1..stream.len() - size).step_by(41) {
                if !visible(from) {
                    continue;
                }
                let cut = [&stream[..from], &stream[from + size..]].concat();
                let out = feed_all(&cut.chunks(188).map(<[u8]>::to_vec).collect::<Vec<_>>());
                assert!(gaps(&out) >= 1, "{codec:?} lost {from}");
                assert!(
                    nals(&out).iter().all(|n| all.contains(n)),
                    "{codec:?} lost {from}"
                );
                checked += 1;
            }
            assert!(checked >= 20, "{codec:?} checked {checked}");
        }
    }

    #[test]
    fn ts_carries_the_same_units_and_counts_lost_packets() {
        let pics = pictures(Codec::H265);
        let all: Vec<_> = pics.iter().flatten().cloned().collect();
        let packets = ts_packets(Codec::H265, &pics);
        let out = feed_all(&[packets.concat()]);
        assert!(matches!(out[0], Piece::Codec(Codec::H265)));
        assert_eq!(nals(&out), all[..all.len() - 1]);
        let mut cut = packets.clone();
        cut.remove(cut.len() / 2);
        let out = feed_all(&[cut.concat()]);
        assert!(gaps(&out) >= 1);
        assert!(nals(&out).iter().all(|n| all.contains(n)));
    }

    #[test]
    fn unknown_payloads_are_refused() {
        for payload in [
            &b"IMKH0000"[..],
            &[0x47; 100],
            &[0x00, 0x00, 0x01, 0xE0, 0, 0],
        ] {
            assert!(matches!(
                Demux::detect(payload),
                Err(Failure::UnknownPayload)
            ));
        }
        let mut rtp = Demux::detect(&[0x80; 20]).unwrap();
        let mut out = Vec::new();
        let mut result = Ok(());
        for seq in 0..=UNDETECTED_PACKETS as u16 {
            let mut p = vec![0x80, 96, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1, 0x3F, 0x3F];
            p[2..4].copy_from_slice(&seq.to_be_bytes());
            result = rtp.feed(&p, &mut out);
        }
        assert_eq!(result, Err(Failure::UnknownPayload));
    }

    #[test]
    fn malformed_payloads_never_panic() {
        let mut rng = Lcg(3);
        let pics = pictures(Codec::H264);
        let seeds = [
            ps_stream(Codec::H264, &pics, 300).0,
            ts_packets(Codec::H264, &pics).concat(),
            rtp_packets(Codec::H264, &pics, 100, true).concat(),
        ];
        for seed in &seeds {
            for _ in 0..300 {
                let mut data = seed.clone();
                for _ in 0..1 + rng.next() % 20 {
                    let at = (rng.next() as usize) % data.len();
                    data[at] = rng.next() as u8;
                }
                let cut = (rng.next() as usize) % data.len();
                let mut out = Vec::new();
                if let Ok(mut demux) = Demux::detect(&data) {
                    for chunk in [&data[..cut], &data[cut..]] {
                        let _ = demux.feed(chunk, &mut out);
                    }
                }
                let mut rtp = Rtp::default();
                for chunk in data.chunks(1 + (rng.next() as usize) % 64) {
                    let _ = rtp.feed(chunk, &mut out);
                }
            }
        }
    }
}
