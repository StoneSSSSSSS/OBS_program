//! H.264 bitstream helpers: Annex B <-> length-prefixed (MP4) conversion,
//! parameter-set handling and SPS parsing.

/// Split an Annex B stream into NAL units (without start codes).
pub fn split_annexb(data: &[u8]) -> Vec<&[u8]> {
    let mut out = Vec::new();
    let mut i = 0;
    let n = data.len();
    // Find the first start code.
    let mut start = None;
    while i + 3 <= n {
        if data[i] == 0 && data[i + 1] == 0 && data[i + 2] == 1 {
            start = Some(i + 3);
            i += 3;
            break;
        }
        i += 1;
    }
    let Some(mut s) = start else {
        if !data.is_empty() {
            out.push(data);
        }
        return out;
    };
    while i + 3 <= n {
        if data[i] == 0 && data[i + 1] == 0 && data[i + 2] == 1 {
            // A 4-byte start code's leading zero belongs to it, not the NAL.
            let mut end = i;
            while end > s && data[end - 1] == 0 {
                end -= 1;
            }
            if end > s {
                out.push(&data[s..end]);
            }
            s = i + 3;
            i += 3;
        } else {
            i += 1;
        }
    }
    if s < n {
        out.push(&data[s..]);
    }
    out
}

pub const NAL_IDR: u8 = 5;
pub const NAL_SEI: u8 = 6;
pub const NAL_SPS: u8 = 7;
pub const NAL_PPS: u8 = 8;
pub const NAL_AUD: u8 = 9;

pub fn nal_type(nal: &[u8]) -> u8 {
    nal.first().map(|b| b & 0x1F).unwrap_or(0)
}

/// An access unit converted for MP4.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct Converted {
    /// 4-byte length-prefixed NAL units (access unit delimiters dropped).
    pub data: Vec<u8>,
    pub sps: Option<Vec<u8>>,
    pub pps: Option<Vec<u8>>,
    pub idr: bool,
}

/// Annex B access unit -> MP4 sample.
pub fn annexb_to_avcc(au: &[u8]) -> Converted {
    let mut c = Converted::default();
    for nal in split_annexb(au) {
        match nal_type(nal) {
            NAL_AUD => continue,
            NAL_SPS => c.sps = Some(nal.to_vec()),
            NAL_PPS => c.pps = Some(nal.to_vec()),
            NAL_IDR => c.idr = true,
            _ => {}
        }
        c.data.extend_from_slice(&(nal.len() as u32).to_be_bytes());
        c.data.extend_from_slice(nal);
    }
    c
}

/// MP4 sample -> Annex B, optionally prefixed with parameter sets (decoders
/// need them before the first IDR; harmless elsewhere).
pub fn avcc_to_annexb(sample: &[u8], len_size: usize, params: Option<(&[Vec<u8>], &[Vec<u8>])>) -> Vec<u8> {
    let mut out = Vec::with_capacity(sample.len() + 64);
    let mut has_sps = false;
    let mut nals: Vec<&[u8]> = Vec::new();
    let mut p = 0usize;
    let ls = len_size.clamp(1, 4);
    while p + ls <= sample.len() {
        let mut len = 0usize;
        for k in 0..ls {
            len = (len << 8) | sample[p + k] as usize;
        }
        p += ls;
        if len == 0 || p + len > sample.len() {
            break;
        }
        let nal = &sample[p..p + len];
        p += len;
        // The MP4 sample already delimits the access unit. An AUD after
        // injected SPS/PPS can skew the Media Foundation output timestamp.
        match nal_type(nal) {
            NAL_AUD => continue,
            NAL_SPS => has_sps = true,
            _ => {}
        }
        nals.push(nal);
    }
    if let (Some((sps, pps)), false) = (params, has_sps) {
        if nals.iter().any(|n| nal_type(n) == NAL_IDR) {
            for s in sps.iter().chain(pps.iter()) {
                out.extend_from_slice(&[0, 0, 0, 1]);
                out.extend_from_slice(s);
            }
        }
    }
    for nal in nals {
        out.extend_from_slice(&[0, 0, 0, 1]);
        out.extend_from_slice(nal);
    }
    out
}

/// AVCDecoderConfigurationRecord for one SPS/PPS pair.
pub fn build_avcc(sps: &[u8], pps: &[u8]) -> Vec<u8> {
    let mut v = vec![1, sps.get(1).copied().unwrap_or(100), sps.get(2).copied().unwrap_or(0), sps.get(3).copied().unwrap_or(40), 0xFF, 0xE1];
    v.extend_from_slice(&(sps.len() as u16).to_be_bytes());
    v.extend_from_slice(sps);
    v.push(1);
    v.extend_from_slice(&(pps.len() as u16).to_be_bytes());
    v.extend_from_slice(pps);
    v
}

/// (NAL length size, SPS list, PPS list) from an avcC record.
pub fn parse_avcc(avcc: &[u8]) -> Option<(usize, Vec<Vec<u8>>, Vec<Vec<u8>>)> {
    if avcc.len() < 7 || avcc[0] != 1 {
        return None;
    }
    let len_size = (avcc[4] & 3) as usize + 1;
    let mut p = 5;
    let nsps = (avcc[p] & 0x1F) as usize;
    p += 1;
    let mut sps = Vec::new();
    for _ in 0..nsps {
        let l = u16::from_be_bytes([*avcc.get(p)?, *avcc.get(p + 1)?]) as usize;
        p += 2;
        sps.push(avcc.get(p..p + l)?.to_vec());
        p += l;
    }
    let npps = *avcc.get(p)? as usize;
    p += 1;
    let mut pps = Vec::new();
    for _ in 0..npps {
        let l = u16::from_be_bytes([*avcc.get(p)?, *avcc.get(p + 1)?]) as usize;
        p += 2;
        pps.push(avcc.get(p..p + l)?.to_vec());
        p += l;
    }
    Some((len_size, sps, pps))
}

// ------------------------------------------------------------ SPS parsing

use crate::mp4::ColorDescription;

struct Bits<'a> {
    d: &'a [u8],
    pos: usize,
}

impl<'a> Bits<'a> {
    fn bit(&mut self) -> Option<u32> {
        let byte = *self.d.get(self.pos / 8)?;
        let b = (byte >> (7 - (self.pos % 8))) & 1;
        self.pos += 1;
        Some(b as u32)
    }
    fn bits(&mut self, n: u32) -> Option<u32> {
        let mut v = 0;
        for _ in 0..n {
            v = (v << 1) | self.bit()?;
        }
        Some(v)
    }
    fn ue(&mut self) -> Option<u32> {
        let mut zeros = 0;
        while self.bit()? == 0 {
            zeros += 1;
            if zeros > 31 {
                return None;
            }
        }
        Some((1u32 << zeros) - 1 + self.bits(zeros)?)
    }
    fn se(&mut self) -> Option<i32> {
        let v = self.ue()?;
        Some(if v & 1 == 1 { (v as i32 + 1) / 2 } else { -(v as i32 / 2) })
    }
}

/// Remove emulation-prevention bytes (00 00 03 -> 00 00).
fn unescape(nal: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(nal.len());
    let mut zeros = 0;
    for &b in nal {
        if zeros >= 2 && b == 3 {
            zeros = 0;
            continue;
        }
        zeros = if b == 0 { zeros + 1 } else { 0 };
        out.push(b);
    }
    out
}

/// Coded picture size (after cropping) from an SPS NAL unit.
pub fn sps_dimensions(sps: &[u8]) -> Option<(u32, u32)> {
    let raw = unescape(sps);
    let mut bits = Bits { d: &raw, pos: 8 };
    let picture = sps_picture(&mut bits)?;
    Some((picture.width, picture.height))
}

/// Return an explicit color/range declaration when the stored SPSs agree.
pub(crate) fn avcc_color(avcc: &[u8]) -> Option<ColorDescription> {
    let (_, sps, _) = parse_avcc(avcc)?;
    let (_, Some(color)) = sps_color(sps.first()?)? else { return None };
    if color.full_range || [color.primaries, color.transfer, color.matrix].iter().any(|&value| value != 2) {
        sps.iter().all(|sps| sps_color(sps).is_some_and(|(_, declared)| declared == Some(color)))
            .then_some(color)
    } else {
        None
    }
}

/// Limit composition color normalization to supported progressive SDR
/// input and refuse an SPS that contradicts the MP4 declaration.
pub(crate) fn avcc_matches_color(avcc: &[u8], color: ColorDescription) -> bool {
    let Some((_, units, _)) = parse_avcc(avcc) else { return false };
    !units.is_empty() && units.iter().all(|sps| {
        matches!(sps.get(1), Some(66 | 77 | 88 | 100)) && sps_color(sps).is_some_and(|(simple, signal)| {
            simple && signal.is_none_or(|signal| {
                signal.full_range == color.full_range
                    && [signal.primaries, signal.transfer, signal.matrix].into_iter()
                        .zip([color.primaries, color.transfer, color.matrix])
                        .all(|(signal, declared)| signal == 2 || signal == declared)
            })
        })
    })
}

fn sps_color(sps: &[u8]) -> Option<(bool, Option<ColorDescription>)> {
    let raw = unescape(sps);
    let mut bits = Bits { d: &raw, pos: 8 };
    let picture = sps_picture(&mut bits)?;
    let color = if bits.bit()? != 0 {
        if bits.bit()? != 0 && bits.bits(8)? == 255 {
            bits.bits(32)?; // extended sample aspect ratio
        }
        if bits.bit()? != 0 {
            bits.bit()?; // overscan suitability
        }
        if bits.bit()? != 0 {
            bits.bits(3)?; // video format
            let full_range = bits.bit()? != 0;
            let (primaries, transfer, matrix) = if bits.bit()? != 0 {
                (bits.bits(8)? as u16, bits.bits(8)? as u16, bits.bits(8)? as u16)
            } else {
                (2, 2, 2) // Unspecified by H.273
            };
            Some(ColorDescription { primaries, transfer, matrix, full_range })
        } else {
            None
        }
    } else {
        None
    };
    Some((picture.simple_layout, color))
}

struct SpsPicture {
    width: u32,
    height: u32,
    simple_layout: bool,
}

// The editor only bypasses WinRT for progressive 8-bit 4:2:0 material
// whose bitstream agrees with a square-pixel BT.709 limited MP4 entry.
pub(crate) fn editor_preview_dimensions(sps: &[u8]) -> Option<(u32, u32)> {
    let raw = unescape(sps);
    if !matches!(raw.get(1), Some(66 | 77 | 88 | 100)) {
        return None;
    }
    let mut bits = Bits { d: &raw, pos: 8 };
    let picture = sps_picture(&mut bits)?;
    (picture.simple_layout && compatible_preview_vui(&mut bits)?)
        .then_some((picture.width, picture.height))
}

/// Whether a supported access unit is a true IDR. Unfamiliar in-band
/// parameter sets or SEI may change presentation outside the MP4 metadata.
pub(crate) fn editor_preview_packet(sample: &[u8], length: usize, sps: &[u8], pps: &[u8]) -> Option<bool> {
    if !(1..=4).contains(&length) || sample.is_empty() {
        return None;
    }
    let mut bytes = sample;
    let mut idr = false;
    while !bytes.is_empty() {
        let size = bytes.get(..length)?.iter().fold(0usize, |n, byte| (n << 8) | usize::from(*byte));
        bytes = bytes.get(length..)?;
        let nal = bytes.get(..size)?;
        if nal.is_empty() {
            return None;
        }
        match nal_type(nal) {
            1 | 9 | 12 => {},
            5 => idr = true,
            7 if nal == sps => {},
            8 if nal == pps => {},
            6 if unregistered_user_data(nal) => {},
            _ => return None,
        }
        bytes = bytes.get(size..)?;
    }
    Some(idr)
}

fn unregistered_user_data(nal: &[u8]) -> bool {
    let unescaped = unescape(nal);
    let mut data = &unescaped[1..];
    while let Some((&kind, rest)) = data.split_first() {
        if kind == 0x80 {
            return rest.iter().all(|byte| *byte == 0);
        }
        if kind != 5 {
            return false;
        }
        data = rest;
        let mut size = 0usize;
        loop {
            let Some((&part, rest)) = data.split_first() else { return false; };
            data = rest;
            size += usize::from(part);
            if part != 255 {
                break;
            }
        }
        let Some(rest) = data.get(size..) else { return false; };
        data = rest;
    }
    false
}

fn compatible_preview_vui(bits: &mut Bits<'_>) -> Option<bool> {
    if bits.bit()? == 0 {
        return Some(true);
    }
    if bits.bit()? != 0 {
        match bits.bits(8)? {
            1 => {}
            255 => {
                let width = bits.bits(16)?;
                if width == 0 || width != bits.bits(16)? {
                    return Some(false);
                }
            }
            _ => return Some(false),
        }
    }
    if bits.bit()? != 0 && bits.bit()? != 0 {
        return Some(false);
    }
    if bits.bit()? != 0 {
        bits.bits(3)?; // video format
        if bits.bit()? != 0 {
            return Some(false);
        }
        if bits.bit()? != 0 && bits.bits(24)? != 0x01_01_01 {
            return Some(false);
        }
    }
    if bits.bit()? != 0 && (bits.ue()? != 0 || bits.ue()? != 0) {
        return Some(false);
    }
    Some(true)
}

fn sps_picture(b: &mut Bits<'_>) -> Option<SpsPicture> {
    let profile = b.bits(8)?;
    b.bits(16)?; // constraints + level
    b.ue()?; // sps id
    let mut chroma = 1;
    let mut eight_bits = true;
    if [100, 110, 122, 244, 44, 83, 86, 118, 128, 138, 139, 134, 135].contains(&profile) {
        chroma = b.ue()?;
        if chroma == 3 {
            b.bit()?;
        }
        let luma_depth = b.ue()?;
        let chroma_depth = b.ue()?;
        eight_bits = luma_depth == 0 && chroma_depth == 0;
        b.bit()?;
        if b.bit()? == 1 {
            let lists = if chroma == 3 { 12 } else { 8 };
            for i in 0..lists {
                if b.bit()? == 1 {
                    let size = if i < 6 { 16 } else { 64 };
                    let (mut last, mut next) = (8i32, 8i32);
                    for _ in 0..size {
                        if next != 0 {
                            next = (last + b.se()? + 256) % 256;
                        }
                        last = if next == 0 { last } else { next };
                    }
                }
            }
        }
    }
    b.ue()?; // log2_max_frame_num
    let poc_type = b.ue()?;
    if poc_type == 0 {
        b.ue()?;
    } else if poc_type == 1 {
        b.bit()?;
        b.se()?;
        b.se()?;
        let n = b.ue()?;
        for _ in 0..n {
            b.se()?;
        }
    }
    b.ue()?; // max refs
    b.bit()?;
    let w_mbs = b.ue()?.checked_add(1)?;
    let h_units = b.ue()?.checked_add(1)?;
    let frame_mbs_only = b.bit()?;
    if frame_mbs_only == 0 {
        b.bit()?;
    }
    b.bit()?;
    let mut w = w_mbs.checked_mul(16)?;
    let mut h = h_units.checked_mul(16)?.checked_mul(2 - frame_mbs_only)?;
    let mut origin_zero = true;
    if b.bit()? == 1 {
        let (l, r, t, bo) = (b.ue()?, b.ue()?, b.ue()?, b.ue()?);
        origin_zero = l == 0 && t == 0;
        let (cx, cy) = match chroma {
            0 => (1, 2 - frame_mbs_only),
            1 => (2, 2 * (2 - frame_mbs_only)),
            2 => (2, 2 - frame_mbs_only),
            _ => (1, 2 - frame_mbs_only),
        };
        w = w.saturating_sub(l.checked_add(r)?.checked_mul(cx)?);
        h = h.saturating_sub(t.checked_add(bo)?.checked_mul(cy)?);
    }
    Some(SpsPicture { width: w, height: h, simple_layout: frame_mbs_only == 1 && chroma == 1 && eight_bits && origin_zero })
}

#[cfg(test)]
mod tests {
    use super::*;

    // A real 1920x1080 High-profile SPS (with cropping 1088 -> 1080).
    // (Extracted from x264 output.)
    const SPS_1080: [u8; 27] = [0x67, 0x64, 0x00, 0x28, 0xAC, 0xD9, 0x40, 0x78, 0x02, 0x27, 0xE5, 0xC0, 0x44, 0x00, 0x00, 0x03, 0x00, 0x04, 0x00, 0x00, 0x03, 0x00, 0xF0, 0x3C, 0x60, 0xC6, 0x58];

    #[test]
    fn annexb_roundtrip() {
        let au = [0, 0, 0, 1, 9, 0xF0, 0, 0, 0, 1, 0x67, 1, 2, 0, 0, 1, 0x68, 3, 0, 0, 1, 0x65, 0xAA, 0xBB, 0];
        let c = annexb_to_avcc(&au);
        assert!(c.idr);
        assert_eq!(c.sps.as_deref(), Some(&[0x67, 1, 2][..]));
        assert_eq!(c.pps.as_deref(), Some(&[0x68, 3][..]));
        // AUD dropped; 3 NALs remain.
        assert_eq!(&c.data[..4], &[0, 0, 0, 3]);
        let back = avcc_to_annexb(&c.data, 4, None);
        assert_eq!(split_annexb(&back), vec![&[0x67, 1, 2][..], &[0x68, 3], &[0x65, 0xAA, 0xBB, 0]]);
    }

    #[test]
    fn params_prepended_only_before_idr_without_sps() {
        let idr = [0, 0, 0, 2, 0x65, 1];
        let sps = vec![vec![0x67, 9]];
        let pps = vec![vec![0x68, 8]];
        let out = avcc_to_annexb(&idr, 4, Some((&sps, &pps)));
        assert_eq!(split_annexb(&out), vec![&[0x67, 9][..], &[0x68, 8], &[0x65, 1]]);
        let p = [0, 0, 0, 2, 0x41, 1];
        let out = avcc_to_annexb(&p, 4, Some((&sps, &pps)));
        assert_eq!(split_annexb(&out), vec![&[0x41, 1][..]]);
    }

    #[test]
    fn access_unit_delimiters_are_unneeded_for_a_single_decoder_sample() {
        let sample = [0, 0, 0, 2, 9, 0xF0, 0, 0, 0, 2, 0x65, 1];
        let sps = vec![vec![0x67, 9]];
        let pps = vec![vec![0x68, 8]];
        let out = avcc_to_annexb(&sample, 4, Some((&sps, &pps)));
        assert_eq!(split_annexb(&out), vec![&[0x67, 9][..], &[0x68, 8], &[0x65, 1]]);
    }

    #[test]
    fn avcc_record() {
        let a = build_avcc(&SPS_1080, &[0x68, 0xEB, 0xE3, 0xCB, 0x22, 0xC0]);
        let (ls, s, p) = parse_avcc(&a).unwrap();
        assert_eq!(ls, 4);
        assert_eq!(s[0], SPS_1080.to_vec());
        assert_eq!(p[0].len(), 6);
        assert_eq!(a[1], 0x64);
    }

    #[test]
    fn sps_size() {
        assert_eq!(sps_dimensions(&SPS_1080), Some((1920, 1080)));
    }
}
