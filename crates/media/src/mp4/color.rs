//! Color declarations carried in an AVC sample entry.

/// H.273 color primaries, transfer function, matrix coefficients and range.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ColorDescription {
    pub primaries: u16,
    pub transfer: u16,
    pub matrix: u16,
    pub full_range: bool,
}

impl ColorDescription {
    pub const BT709_LIMITED: Self = Self { primaries: 1, transfer: 1, matrix: 1, full_range: false };
    pub const EDITOR_SD: Self = Self { matrix: 5, ..Self::BT709_LIMITED };

    /// Windows' SDR composition keeps its BT.709 working primaries and transfer,
    /// and uses BT.601 YUV coefficients at standard-definition output heights.
    pub fn windows_editor_sdr(height: u32) -> Self {
        if height <= 576 { Self::EDITOR_SD } else { Self::BT709_LIMITED }
    }
}

/// A recognized MP4 color box, including legacy declarations and ICC profiles.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VideoColor(Vec<u8>);

impl VideoColor {
    pub fn nclx(color: ColorDescription) -> Self {
        let mut payload = b"nclx".to_vec();
        payload.extend(color.primaries.to_be_bytes());
        payload.extend(color.transfer.to_be_bytes());
        payload.extend(color.matrix.to_be_bytes());
        payload.push(u8::from(color.full_range) << 7);
        Self(payload)
    }

    pub fn description(&self) -> Option<ColorDescription> {
        if self.0.get(..4)? != b"nclx" {
            return None;
        }
        Some(ColorDescription {
            primaries: u16::from_be_bytes([self.0[4], self.0[5]]),
            transfer: u16::from_be_bytes([self.0[6], self.0[7]]),
            matrix: u16::from_be_bytes([self.0[8], self.0[9]]),
            full_range: self.0[10] & 0x80 != 0,
        })
    }

    pub(crate) fn from_payload(payload: &[u8]) -> Option<Self> {
        let valid = match payload {
            [b'n', b'c', b'l', b'x', _, _, _, _, _, _, range] => range & 0x7f == 0,
            [b'n', b'c', b'l', b'c', _, _, _, _, _, _] => true,
            [b'r', b'I', b'C', b'C', _, ..] | [b'p', b'r', b'o', b'f', _, ..] => true,
            _ => false,
        };
        valid.then(|| Self(payload.to_vec()))
    }

    pub(crate) fn payload(&self) -> &[u8] {
        &self.0
    }
}
