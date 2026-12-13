use crate::error::{MoshyError, Result};

/// MPEG-4 Part 2 (ISO/IEC 14496-2) VOP coding types.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VopType {
    /// Intra-coded VOP (keyframe, `vop_coding_type == 0b00`).
    I,
    /// Predictive-coded VOP (`vop_coding_type == 0b01`).
    P,
    /// Bidirectionally predictive-coded VOP (`vop_coding_type == 0b10`).
    B,
    /// Sprite VOP (`vop_coding_type == 0b11`).
    S,
}

/// Parsed MPEG-4 Part 2 frame extracted from an AVI `movi` chunk or `.m4v` stream.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Mpeg4Frame {
    pub index: usize,
    pub vop_type: VopType,
    /// Raw frame bytes (may include leading VOS/VO/VOL headers on keyframes, plus VOP).
    pub data: Vec<u8>,
    /// Byte offset of the `0x00 0x00 0x01 0xB6` VOP start code inside `data`.
    pub vop_offset: usize,
    /// Whether AVI `idx1` or VOP coding type marks this frame as a keyframe.
    pub is_keyframe: bool,
}

/// Parsed MPEG-4 Part 2 stream ready for `mosh_vm`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Mpeg4Stream {
    /// Leading VOS/VO/VOL configuration headers required to initialize an `.m4v` decoder.
    pub vos_vo_vol_header: Vec<u8>,
    /// Ordered sequence of VOP frames.
    pub frames: Vec<Mpeg4Frame>,
}

impl Mpeg4Stream {
    pub fn i_frame_count(&self) -> usize {
        self.frames.iter().filter(|f| f.vop_type == VopType::I).count()
    }

    pub fn p_frame_count(&self) -> usize {
        self.frames.iter().filter(|f| f.vop_type == VopType::P).count()
    }
}

/// Start code prefix `0x00 0x00 0x01` in ISO/IEC 14496-2.
pub const START_CODE_PREFIX: [u8; 3] = [0x00, 0x00, 0x01];
pub const START_CODE_VOS: u8 = 0xB0;
pub const START_CODE_VO: u8 = 0xB5;
pub const START_CODE_GOV: u8 = 0xB3;
pub const START_CODE_VOP: u8 = 0xB6;

/// Finds all start code positions `(offset_of_00_00_01, code_byte)` in an MPEG-4 Part 2 buffer.
pub fn find_start_codes(data: &[u8]) -> Vec<(usize, u8)> {
    let mut out = Vec::new();
    if data.len() < 4 {
        return out;
    }
    let mut i = 0;
    while i + 3 < data.len() {
        if data[i] == 0x00 && data[i + 1] == 0x00 && data[i + 2] == 0x01 {
            out.push((i, data[i + 3]));
            i += 4;
        } else {
            i += 1;
        }
    }
    out
}

/// Detects the first VOP (`0x00 0x00 0x01 0xB6`) and its coding type in `chunk`.
pub fn detect_vop_type(chunk: &[u8]) -> Option<(usize, VopType)> {
    if chunk.len() < 5 {
        return None;
    }
    for (offset, code) in find_start_codes(chunk) {
        if code == START_CODE_VOP && offset + 4 < chunk.len() {
            let coding_bits = (chunk[offset + 4] >> 6) & 0b11;
            let vop_type = match coding_bits {
                0 => VopType::I,
                1 => VopType::P,
                2 => VopType::B,
                3 => VopType::S,
                _ => unreachable!(),
            };
            return Some((offset, vop_type));
        }
    }
    None
}

/// Extracts leading VOS/VO/VOL configuration headers (everything before the first GOV or VOP).
pub fn extract_config_headers(chunk: &[u8]) -> Vec<u8> {
    for (offset, code) in find_start_codes(chunk) {
        if code == START_CODE_VOP || code == START_CODE_GOV {
            return chunk[..offset].to_vec();
        }
    }
    Vec::new()
}

/// Returns true if `code` is a VOS, VO, Video Object, or VOL header start code.
fn is_config_start_code(code: u8) -> bool {
    code == START_CODE_VOS || code == START_CODE_VO || (0x00..=0x2F).contains(&code)
}

/// Parses an AVI (`RIFF....AVI `) container containing MPEG-4 Part 2 video chunks (`00dc`/`00db`).
pub fn parse_avi_mpeg4(bytes: &[u8]) -> Result<Mpeg4Stream> {
    if bytes.len() < 12 || &bytes[0..4] != b"RIFF" || &bytes[8..12] != b"AVI " {
        return Err(MoshyError::InvalidAvi(
            "Missing RIFF/AVI header".to_string(),
        ));
    }

    let riff_size = u32::from_le_bytes(bytes[4..8].try_into().unwrap()) as usize;
    let riff_end = (8usize.saturating_add(riff_size)).min(bytes.len());

    let mut raw_chunks: Vec<(usize, Vec<u8>)> = Vec::new();
    let mut idx1_keyframes: Vec<bool> = Vec::new();

    let mut pos = 12usize;
    while pos + 8 <= riff_end {
        let fourcc = &bytes[pos..pos + 4];
        let size = u32::from_le_bytes(bytes[pos + 4..pos + 8].try_into().unwrap()) as usize;
        let payload_start = pos + 8;
        let payload_end = payload_start.saturating_add(size).min(riff_end);

        if fourcc == b"LIST" && payload_start + 4 <= payload_end {
            let list_type = &bytes[payload_start..payload_start + 4];
            if list_type == b"movi" {
                collect_movi_chunks(&bytes[payload_start + 4..payload_end], payload_start + 4, &mut raw_chunks);
            }
        } else if fourcc == b"idx1" {
            parse_idx1_keyframes(&bytes[payload_start..payload_end], &mut idx1_keyframes);
        }

        let padded_size = size + (size & 1);
        pos = payload_start.saturating_add(padded_size);
    }

    if raw_chunks.is_empty() {
        return Err(MoshyError::InvalidAvi(
            "No video frames (00dc/00db) found in AVI movi".to_string(),
        ));
    }

    let mut vos_vo_vol_header = Vec::new();
    let mut frames = Vec::with_capacity(raw_chunks.len());

    for (i, (_offset, data)) in raw_chunks.into_iter().enumerate() {
        if vos_vo_vol_header.is_empty() {
            let hdr = extract_config_headers(&data);
            if !hdr.is_empty() && find_start_codes(&hdr).iter().any(|(_, c)| is_config_start_code(*c)) {
                vos_vo_vol_header = hdr;
            }
        }

        let (vop_offset, vop_type) = detect_vop_type(&data).ok_or_else(|| {
            MoshyError::InvalidMpeg4(format!("Frame {} in AVI lacks MPEG-4 VOP start code", i))
        })?;

        let idx_kf = idx1_keyframes.get(i).copied().unwrap_or(false);
        let is_keyframe = idx_kf || vop_type == VopType::I;

        frames.push(Mpeg4Frame {
            index: i,
            vop_type,
            data,
            vop_offset,
            is_keyframe,
        });
    }

    Ok(Mpeg4Stream {
        vos_vo_vol_header,
        frames,
    })
}

fn collect_movi_chunks(movi: &[u8], _base_offset: usize, out: &mut Vec<(usize, Vec<u8>)>) {
    let mut pos = 0usize;
    while pos + 8 <= movi.len() {
        let fourcc = &movi[pos..pos + 4];
        let size = u32::from_le_bytes(movi[pos + 4..pos + 8].try_into().unwrap()) as usize;
        let payload_start = pos + 8;
        let payload_end = payload_start.saturating_add(size).min(movi.len());

        if fourcc == b"LIST" && payload_start + 4 <= payload_end {
            let list_type = &movi[payload_start..payload_start + 4];
            if list_type == b"rec " {
                collect_movi_chunks(&movi[payload_start + 4..payload_end], 0, out);
            }
        } else if (fourcc == b"00dc" || fourcc == b"00db") && payload_end > payload_start {
            out.push((payload_start, movi[payload_start..payload_end].to_vec()));
        }

        let padded_size = size + (size & 1);
        pos = payload_start.saturating_add(padded_size);
    }
}

fn parse_idx1_keyframes(idx1: &[u8], out: &mut Vec<bool>) {
    const AVIIF_KEYFRAME: u32 = 0x0000_0010;
    let mut pos = 0usize;
    while pos + 16 <= idx1.len() {
        let chunk_id = &idx1[pos..pos + 4];
        let flags = u32::from_le_bytes(idx1[pos + 4..pos + 8].try_into().unwrap());
        if chunk_id == b"00dc" || chunk_id == b"00db" {
            out.push((flags & AVIIF_KEYFRAME) != 0);
        }
        pos += 16;
    }
}

/// Parses a raw MPEG-4 Part 2 elementary stream (`.m4v`) into `Mpeg4Stream`.
pub fn parse_m4v_stream(bytes: &[u8]) -> Result<Mpeg4Stream> {
    let codes = find_start_codes(bytes);
    if codes.is_empty() {
        return Err(MoshyError::InvalidMpeg4(
            "No MPEG-4 start codes found in stream".to_string(),
        ));
    }

    let vop_offsets: Vec<usize> = codes
        .iter()
        .filter(|(_, c)| *c == START_CODE_VOP)
        .map(|(off, _)| *off)
        .collect();

    if vop_offsets.is_empty() {
        return Err(MoshyError::InvalidMpeg4(
            "No VOP frames found in .m4v stream".to_string(),
        ));
    }

    let vos_vo_vol_header = bytes[..vop_offsets[0]].to_vec();
    let mut frames = Vec::with_capacity(vop_offsets.len());

    for (idx, &start) in vop_offsets.iter().enumerate() {
        let end = vop_offsets.get(idx + 1).copied().unwrap_or(bytes.len());
        let slice = &bytes[start..end];
        let (_, vop_type) = detect_vop_type(slice).ok_or_else(|| {
            MoshyError::InvalidMpeg4(format!("Invalid VOP at offset {}", start))
        })?;
        frames.push(Mpeg4Frame {
            index: idx,
            vop_type,
            data: slice.to_vec(),
            vop_offset: 0,
            is_keyframe: vop_type == VopType::I,
        });
    }

    Ok(Mpeg4Stream {
        vos_vo_vol_header,
        frames,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_vop(vop_type: VopType, payload: &[u8]) -> Vec<u8> {
        let type_bits = match vop_type {
            VopType::I => 0b00 << 6,
            VopType::P => 0b01 << 6,
            VopType::B => 0b10 << 6,
            VopType::S => 0b11 << 6,
        };
        let mut v = vec![0x00, 0x00, 0x01, START_CODE_VOP, type_bits | 0x05];
        v.extend_from_slice(payload);
        v
    }

    fn build_synthetic_avi(chunks: &[Vec<u8>], keyframes: &[bool]) -> Vec<u8> {
        let mut movi_body = Vec::new();
        movi_body.extend_from_slice(b"movi");
        for chunk in chunks {
            movi_body.extend_from_slice(b"00dc");
            movi_body.extend_from_slice(&(chunk.len() as u32).to_le_bytes());
            movi_body.extend_from_slice(chunk);
            if chunk.len() % 2 == 1 {
                movi_body.push(0);
            }
        }

        let mut idx1_body = Vec::new();
        for (i, chunk) in chunks.iter().enumerate() {
            idx1_body.extend_from_slice(b"00dc");
            let flag: u32 = if keyframes.get(i).copied().unwrap_or(false) {
                0x10
            } else {
                0x00
            };
            idx1_body.extend_from_slice(&flag.to_le_bytes());
            idx1_body.extend_from_slice(&0u32.to_le_bytes());
            idx1_body.extend_from_slice(&(chunk.len() as u32).to_le_bytes());
        }

        let mut avi_body = Vec::new();
        avi_body.extend_from_slice(b"AVI ");
        avi_body.extend_from_slice(b"LIST");
        avi_body.extend_from_slice(&(movi_body.len() as u32).to_le_bytes());
        avi_body.extend_from_slice(&movi_body);
        avi_body.extend_from_slice(b"idx1");
        avi_body.extend_from_slice(&(idx1_body.len() as u32).to_le_bytes());
        avi_body.extend_from_slice(&idx1_body);

        let mut riff = Vec::new();
        riff.extend_from_slice(b"RIFF");
        riff.extend_from_slice(&(avi_body.len() as u32).to_le_bytes());
        riff.extend_from_slice(&avi_body);
        riff
    }

    #[test]
    fn parses_synthetic_avi_and_vop_types() {
        let mut f0 = vec![
            0x00, 0x00, 0x01, 0xB0, 0x01, // VOS
            0x00, 0x00, 0x01, 0xB5, 0x09, // VO
            0x00, 0x00, 0x01, 0x20, 0x00, // VOL
        ];
        f0.extend_from_slice(&make_vop(VopType::I, &[0xAA, 0xBB, 0xCC]));
        let f1 = make_vop(VopType::P, &[0x11, 0x22, 0x33]);
        let f2 = make_vop(VopType::P, &[0x44, 0x55]);

        let avi = build_synthetic_avi(&[f0, f1, f2], &[true, false, false]);
        let stream = parse_avi_mpeg4(&avi).unwrap();

        assert_eq!(stream.vos_vo_vol_header.len(), 15);
        assert_eq!(stream.frames.len(), 3);
        assert_eq!(stream.i_frame_count(), 1);
        assert_eq!(stream.p_frame_count(), 2);
        assert!(stream.frames[0].is_keyframe);
        assert!(!stream.frames[1].is_keyframe);
        assert_eq!(stream.frames[0].vop_type, VopType::I);
        assert_eq!(stream.frames[1].vop_type, VopType::P);
    }

    #[test]
    fn parses_m4v_elementary_stream() {
        let mut m4v = vec![0x00, 0x00, 0x01, 0xB0, 0x01, 0x00, 0x00, 0x01, 0x20, 0x00];
        m4v.extend_from_slice(&make_vop(VopType::I, &[0x10]));
        m4v.extend_from_slice(&make_vop(VopType::P, &[0x20]));

        let parsed = parse_m4v_stream(&m4v).unwrap();
        assert_eq!(parsed.vos_vo_vol_header.len(), 10);
        assert_eq!(parsed.frames.len(), 2);
        assert_eq!(parsed.frames[0].vop_type, VopType::I);
        assert_eq!(parsed.frames[1].vop_type, VopType::P);
    }
}
