use std::collections::{HashMap, HashSet};

use crate::error::{MoshyError, Result};
use crate::mpeg4::{detect_vop_type, Mpeg4Frame, Mpeg4Stream, VopType};
use crate::project::{MoshEffectClip, MoshEffectKind, MoshyProject};

/// Visual frame classification badge produced by `mosh_vm` for each compiled output frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FrameBadge {
    IFrame,
    DroppedI,
    HeldP,
    MvBoost,
    MotionTransfer,
    Glitch,
    BakedI,
    PFrame,
    Black,
}

impl FrameBadge {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::IFrame => "I-FRAME",
            Self::DroppedI => "DROPPED I",
            Self::HeldP => "HELD P",
            Self::MvBoost => "MV BOOST",
            Self::MotionTransfer => "MV TRANSFER",
            Self::Glitch => "GLITCH",
            Self::BakedI => "BAKED I",
            Self::PFrame => "P-FRAME",
            Self::Black => "BLACK",
        }
    }
}

/// Pre-encoded black MPEG-4 Part 2 packets for filling empty timeline gaps.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BlackFramePackets {
    pub header: Vec<u8>,
    pub i_vop: Vec<u8>,
    pub p_vop: Vec<u8>,
}

/// Compiled non-destructive `.m4v` elementary stream ready for `ffmpeg -f m4v -i pipe:0`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompiledM4v {
    pub header: Vec<u8>,
    pub frames: Vec<Vec<u8>>,
    pub frame_badges: Vec<FrameBadge>,
}

impl CompiledM4v {
    pub fn frame_count(&self) -> usize {
        self.frames.len()
    }

    /// Serializes the header and all VOP frames into a single `.m4v` byte buffer.
    pub fn to_bytes(&self) -> Vec<u8> {
        let total_len =
            self.header.len() + self.frames.iter().map(Vec::len).sum::<usize>();
        let mut out = Vec::with_capacity(total_len);
        out.extend_from_slice(&self.header);
        for f in &self.frames {
            out.extend_from_slice(f);
        }
        out
    }
}

/// Strips any leading VOS/VO/VOL configuration headers before `00 00 01 B6`, returning a pure VOP.
fn strip_config_headers(frame_bytes: &[u8]) -> Vec<u8> {
    if let Some((vop_offset, _)) = detect_vop_type(frame_bytes) {
        frame_bytes[vop_offset..].to_vec()
    } else {
        frame_bytes.to_vec()
    }
}

/// Assembles a `MoshyProject` timeline from parsed `Mpeg4Stream`s and applies all enabled `MoshEffectClip`s.
pub fn compile_project(
    project: &MoshyProject,
    streams: &HashMap<u64, &Mpeg4Stream>,
) -> Result<CompiledM4v> {
    compile_project_with_black(project, streams, None)
}

/// Assembles a `MoshyProject` timeline, filling any empty gaps between clips with `black` packets.
pub fn compile_project_with_black(
    project: &MoshyProject,
    streams: &HashMap<u64, &Mpeg4Stream>,
    black: Option<&BlackFramePackets>,
) -> Result<CompiledM4v> {
    compile_project_internal(project, streams, black, false)
}

/// Assembles a `MoshyProject` timeline for full-resolution export, preferring `fullres_ivop_path`
/// on baked keyframes when available.
pub fn compile_project_for_export(
    project: &MoshyProject,
    streams: &HashMap<u64, &Mpeg4Stream>,
    black: Option<&BlackFramePackets>,
) -> Result<CompiledM4v> {
    compile_project_internal(project, streams, black, true)
}

fn compile_project_internal(
    project: &MoshyProject,
    streams: &HashMap<u64, &Mpeg4Stream>,
    black: Option<&BlackFramePackets>,
    prefer_fullres_baked: bool,
) -> Result<CompiledM4v> {
    if project.clips.is_empty() {
        return Err(MoshyError::InvalidProject(
            "Project has no video clips to compile".to_string(),
        ));
    }

    let mut sorted_clips: Vec<_> = project
        .clips
        .iter()
        .filter(|c| !c.hidden && !project.is_layer_hidden(c.layer))
        .cloned()
        .collect();
    if sorted_clips.is_empty() && black.is_none() {
        return Err(MoshyError::InvalidProject(
            "All video clips are hidden".to_string(),
        ));
    }
    sorted_clips.sort_by_key(|c| (c.timeline_start_frame, c.layer));

    let total_clip_end = if sorted_clips.is_empty() {
        project.total_duration_frames()
    } else {
        sorted_clips
            .iter()
            .map(|c| c.timeline_end_frame())
            .max()
            .unwrap_or(0)
    };

    let mut header = Vec::new();
    for clip in &sorted_clips {
        if let Some(stream) = streams.get(&clip.id) {
            if !stream.vos_vo_vol_header.is_empty() {
                header = stream.vos_vo_vol_header.clone();
                break;
            }
        }
    }
    if header.is_empty() {
        if let Some(b) = black {
            header = b.header.clone();
        }
    }
    if header.is_empty() {
        return Err(MoshyError::InvalidMpeg4(
            "No VOS/VO/VOL header found across timeline clips".to_string(),
        ));
    }

    let mut baked_map: HashMap<u64, Vec<u8>> = HashMap::new();
    for baked in &project.baked_frames {
        let path = if prefer_fullres_baked {
            baked
                .fullres_ivop_path
                .as_ref()
                .filter(|p| p.exists())
                .unwrap_or(&baked.proxy_ivop_path)
        } else {
            &baked.proxy_ivop_path
        };
        if let Ok(raw) = std::fs::read(path) {
            let pure = strip_config_headers(&raw);
            if !pure.is_empty() {
                baked_map.insert(baked.timeline_frame, pure);
            }
        }
    }

    let mut timeline_frames: Vec<Mpeg4Frame> = Vec::with_capacity(total_clip_end as usize);
    let mut drop_leading_frames: HashSet<u64> = HashSet::new();
    let mut black_frame_indices: HashSet<u64> = HashSet::new();
    let mut protected_baked_frames: HashSet<u64> = HashSet::new();
    let mut active_clip_ids: Vec<Option<u64>> = Vec::with_capacity(total_clip_end as usize);
    let mut in_gap = false;

    let timeline_start = sorted_clips
        .iter()
        .map(|c| c.timeline_start_frame)
        .min()
        .unwrap_or(0);

    for frame_idx in timeline_start..total_clip_end {
        let active_clip = sorted_clips
            .iter()
            .find(|c| frame_idx >= c.timeline_start_frame && frame_idx < c.timeline_end_frame());

        if let Some(baked_pkt) = baked_map.get(&frame_idx) {
            in_gap = false;
            protected_baked_frames.insert(frame_idx);
            active_clip_ids.push(active_clip.map(|c| c.id));
            timeline_frames.push(Mpeg4Frame {
                index: timeline_frames.len(),
                vop_type: VopType::I,
                data: baked_pkt.clone(),
                vop_offset: 0,
                is_keyframe: true,
            });
            continue;
        }

        if let Some(clip) = active_clip {
            in_gap = false;
            active_clip_ids.push(Some(clip.id));
            let stream = streams.get(&clip.id).ok_or_else(|| {
                MoshyError::InvalidProject(format!(
                    "Missing parsed Mpeg4Stream for clip id {}",
                    clip.id
                ))
            })?;

            if clip.drop_leading_iframe && frame_idx == clip.timeline_start_frame && frame_idx > 0 {
                drop_leading_frames.insert(frame_idx);
            }

            let offset_in_clip = (frame_idx - clip.timeline_start_frame) as usize;
            let src_idx = (clip.source_in_frame as usize + offset_in_clip)
                .min(stream.frames.len().saturating_sub(1));
            let src_frame = &stream.frames[src_idx];
            let pure_vop = strip_config_headers(&src_frame.data[src_frame.vop_offset..]);
            timeline_frames.push(Mpeg4Frame {
                index: timeline_frames.len(),
                vop_type: src_frame.vop_type,
                data: pure_vop,
                vop_offset: 0,
                is_keyframe: src_frame.is_keyframe,
            });
        } else if let Some(b) = black {
            active_clip_ids.push(None);
            let pkt = if !in_gap {
                in_gap = true;
                strip_config_headers(&b.i_vop)
            } else {
                strip_config_headers(&b.p_vop)
            };
            let vop_type = detect_vop_type(&pkt).map(|(_, t)| t).unwrap_or(VopType::P);
            black_frame_indices.insert(frame_idx);
            timeline_frames.push(Mpeg4Frame {
                index: timeline_frames.len(),
                vop_type,
                data: pkt,
                vop_offset: 0,
                is_keyframe: vop_type == VopType::I,
            });
        }
    }

    let combined = Mpeg4Stream {
        vos_vo_vol_header: header,
        frames: timeline_frames,
    };

    let visible_effects: Vec<MoshEffectClip> = project
        .effects
        .iter()
        .filter(|e| e.enabled && !project.is_layer_hidden(e.layer))
        .cloned()
        .collect();

    let mut compiled = compile_stream_internal(
        &combined,
        &visible_effects,
        &drop_leading_frames,
        &protected_baked_frames,
        Some((project, streams, &active_clip_ids)),
    )?;
    for &idx in &black_frame_indices {
        if let Some(rel) = idx.checked_sub(timeline_start) {
            if let Some(badge) = compiled.frame_badges.get_mut(rel as usize) {
                *badge = FrameBadge::Black;
            }
        }
    }
    for &idx in &protected_baked_frames {
        if let Some(rel) = idx.checked_sub(timeline_start) {
            if let Some(badge) = compiled.frame_badges.get_mut(rel as usize) {
                if *badge == FrameBadge::IFrame {
                    *badge = FrameBadge::BakedI;
                }
            }
        }
    }
    Ok(compiled)
}

/// Applies non-destructive datamosh effects to a single `Mpeg4Stream`.
pub fn compile_stream(
    stream: &Mpeg4Stream,
    effects: &[MoshEffectClip],
) -> Result<CompiledM4v> {
    compile_stream_internal(
        stream,
        effects,
        &HashSet::new(),
        &HashSet::new(),
        None,
    )
}

type DonorContext<'a> = (
    &'a MoshyProject,
    &'a HashMap<u64, &'a Mpeg4Stream>,
    &'a [Option<u64>],
);

fn compile_stream_internal(
    stream: &Mpeg4Stream,
    effects: &[MoshEffectClip],
    drop_leading_frames: &HashSet<u64>,
    protected_baked_frames: &HashSet<u64>,
    donor_ctx: Option<DonorContext<'_>>,
) -> Result<CompiledM4v> {
    if stream.frames.is_empty() {
        return Err(MoshyError::InvalidMpeg4(
            "Cannot compile empty Mpeg4Stream".to_string(),
        ));
    }

    // Sort enabled effects deterministically by (layer, start_frame), independent of clip layer.
    let mut sorted_effects: Vec<MoshEffectClip> =
        effects.iter().filter(|e| e.enabled).cloned().collect();
    sorted_effects.sort_by_key(|e| (e.layer, e.start_frame));

    let mut working: Vec<Vec<u8>> = stream
        .frames
        .iter()
        .map(|f| strip_config_headers(&f.data[f.vop_offset..]))
        .collect();
    let mut badges: Vec<FrameBadge> = working
        .iter()
        .map(|f| match detect_vop_type(f).map(|(_, t)| t) {
            Some(VopType::I) => FrameBadge::IFrame,
            _ => FrameBadge::PFrame,
        })
        .collect();

    // 1. Structural pass: DropIFrame (replaces I-VOP with last valid P-VOP, preserving frame index; frame 0 & baked I untouched)
    (working, badges) = apply_drop_i_frames(
        working,
        badges,
        &sorted_effects,
        drop_leading_frames,
        protected_baked_frames,
    );

    // 2. Structural pass: HoldPFrame (picks max-size P-VOP in window and repeats across zone)
    (working, badges) = apply_hold_p_frames(working, badges, &sorted_effects);

    // 3. Payload pass: MotionTransfer, MotionVectorBoost & ByteGlitch (frame 0 invariant: never touch frame 0)
    let snapshot_p_frames: Vec<Option<Vec<u8>>> = working
        .iter()
        .map(|f| {
            if detect_vop_type(f).map(|(_, t)| t) == Some(VopType::P) {
                Some(f.clone())
            } else {
                None
            }
        })
        .collect();

    for idx in 1..working.len() {
        let frame_u64 = idx as u64;

        for eff in sorted_effects.iter().filter(|e| e.contains_frame(frame_u64)) {
            let w = eff.envelope_weight(frame_u64);
            if w <= 0.001 {
                continue;
            }
            let vop_type = detect_vop_type(&working[idx])
                .map(|(_, t)| t)
                .unwrap_or(VopType::P);
            match &eff.kind {
                MoshEffectKind::MotionTransfer {
                    donor_clip_id,
                    intensity,
                } => {
                    let should_apply = if w >= 0.999 {
                        true
                    } else {
                        let prev = (((idx - 1) as f32) * w).floor() as u64;
                        let cur = ((idx as f32) * w).floor() as u64;
                        cur > prev
                    };
                    if should_apply {
                        if let Some((proj, streams_map, active_ids)) = donor_ctx {
                            let target_id = active_ids.get(idx).copied().flatten();
                            if let Some(mut donor_p) = resolve_donor_p_vop(
                                proj,
                                streams_map,
                                target_id,
                                frame_u64,
                                donor_clip_id.as_deref(),
                            ) {
                                let eff_intensity = 1.0 + (*intensity - 1.0) * w;
                                if eff_intensity > 1.01 {
                                    apply_mv_boost(&mut donor_p, eff_intensity, 0);
                                }
                                working[idx] = donor_p;
                                badges[idx] = FrameBadge::MotionTransfer;
                            }
                        }
                    }
                }
                MoshEffectKind::MotionVectorBoost { gain, threshold } => {
                    if vop_type == VopType::P {
                        let eff_gain = 1.0 + (*gain - 1.0) * w;
                        let repeat = eff_gain.round().clamp(2.0, 8.0) as usize;
                        let win_start = idx.saturating_sub(repeat);
                        if let Some(best_p) = snapshot_p_frames[win_start..=idx]
                            .iter()
                            .flatten()
                            .max_by_key(|p| p.len())
                        {
                            working[idx] = best_p.clone();
                        }
                        apply_mv_boost(&mut working[idx], eff_gain, *threshold);
                        badges[idx] = FrameBadge::MvBoost;
                    }
                }
                MoshEffectKind::ByteGlitch {
                    seed,
                    intensity,
                    preserve_headers: _,
                } => {
                    if vop_type == VopType::P {
                        let eff_intensity = *intensity * w;
                        apply_byte_glitch(
                            &mut working[idx],
                            *seed ^ frame_u64,
                            eff_intensity,
                        );
                        badges[idx] = FrameBadge::Glitch;
                    }
                }
                MoshEffectKind::DropIFrame { .. } | MoshEffectKind::HoldPFrame { .. } => {}
            }
        }
    }

    Ok(CompiledM4v {
        header: stream.vos_vo_vol_header.clone(),
        frames: working,
        frame_badges: badges,
    })
}

fn resolve_donor_p_vop(
    project: &MoshyProject,
    streams: &HashMap<u64, &Mpeg4Stream>,
    target_clip_id: Option<u64>,
    frame_u64: u64,
    donor_clip_id: Option<&str>,
) -> Option<Vec<u8>> {
    let donor = if let Some(id_str) = donor_clip_id {
        project
            .clips
            .iter()
            .find(|c| !c.hidden && !project.is_layer_hidden(c.layer) && c.id.to_string() == id_str)
    } else {
        project
            .clips
            .iter()
            .find(|c| {
                !c.hidden
                    && !project.is_layer_hidden(c.layer)
                    && Some(c.id) != target_clip_id
                    && frame_u64 >= c.timeline_start_frame
                    && frame_u64 < c.timeline_end_frame()
            })
            .or_else(|| {
                project
                    .clips
                    .iter()
                    .find(|c| !c.hidden && !project.is_layer_hidden(c.layer) && Some(c.id) != target_clip_id)
            })
    }?;

    let stream = streams.get(&donor.id)?;
    if stream.frames.is_empty() {
        return None;
    }

    let local_idx = if frame_u64 >= donor.timeline_start_frame
        && frame_u64 < donor.timeline_end_frame()
    {
        (donor.source_in_frame + (frame_u64 - donor.timeline_start_frame)) as usize
    } else {
        (frame_u64 as usize) % stream.frames.len()
    }
    .min(stream.frames.len() - 1);

    let chosen = if stream.frames[local_idx].vop_type == VopType::P {
        &stream.frames[local_idx]
    } else {
        stream
            .frames
            .iter()
            .enumerate()
            .filter(|(_, f)| f.vop_type == VopType::P)
            .min_by_key(|(i, _)| i.abs_diff(local_idx))
            .map(|(_, f)| f)?
    };

    Some(strip_config_headers(&chosen.data[chosen.vop_offset..]))
}

fn apply_drop_i_frames(
    frames: Vec<Vec<u8>>,
    badges: Vec<FrameBadge>,
    effects: &[MoshEffectClip],
    drop_leading_frames: &HashSet<u64>,
    protected_baked_frames: &HashSet<u64>,
) -> (Vec<Vec<u8>>, Vec<FrameBadge>) {
    let mut out = Vec::with_capacity(frames.len());
    let mut out_badges = Vec::with_capacity(badges.len());
    let mut last_p_frame: Option<Vec<u8>> = None;

    for (idx, (frame, badge)) in frames.into_iter().zip(badges).enumerate() {
        let frame_u64 = idx as u64;
        let vop_type = detect_vop_type(&frame)
            .map(|(_, t)| t)
            .unwrap_or(VopType::P);

        if vop_type == VopType::I {
            if protected_baked_frames.contains(&frame_u64) {
                out.push(frame);
                out_badges.push(badge);
                continue;
            }
            let is_leading_drop = idx > 0 && drop_leading_frames.contains(&frame_u64);
            let active_drop = effects.iter().find_map(|e| {
                if e.contains_frame(frame_u64) && e.envelope_weight(frame_u64) >= 0.5 {
                    if let MoshEffectKind::DropIFrame {
                        include_first_in_stream,
                        preserve_frame_count,
                    } = e.kind
                    {
                        return Some((include_first_in_stream, preserve_frame_count));
                    }
                }
                None
            });

            let should_drop = is_leading_drop
                || active_drop
                    .map(|(include_first, _)| idx > 0 || include_first)
                    .unwrap_or(false);

            if should_drop && idx > 0 {
                if let Some(ref p) = last_p_frame {
                    // Replace I-VOP with last valid P-VOP so frame index is preserved and vectors smear immediately.
                    out.push(p.clone());
                    out_badges.push(FrameBadge::DroppedI);
                    continue;
                } else if active_drop.map(|(_, preserve)| !preserve).unwrap_or(false) {
                    continue;
                }
            }
        } else if vop_type == VopType::P {
            last_p_frame = Some(frame.clone());
        }

        out.push(frame);
        out_badges.push(badge);
    }

    (out, out_badges)
}

fn apply_hold_p_frames(
    mut frames: Vec<Vec<u8>>,
    mut badges: Vec<FrameBadge>,
    effects: &[MoshEffectClip],
) -> (Vec<Vec<u8>>, Vec<FrameBadge>) {
    let holds: Vec<&MoshEffectClip> = effects
        .iter()
        .filter(|e| e.enabled && matches!(e.kind, MoshEffectKind::HoldPFrame { .. }))
        .collect();

    for eff in holds {
        let MoshEffectKind::HoldPFrame {
            source_frame_offset: _,
            repeat_count,
        } = eff.kind
        else {
            continue;
        };

        if frames.len() <= 1 {
            continue;
        }

        let start = (eff.start_frame as usize).max(1).min(frames.len());
        let end = (eff.end_frame() as usize).min(frames.len());
        if start >= end {
            continue;
        }

        let hold_interval = repeat_count.max(1) as usize;
        let pick_max_p_in_window = |from: usize, to: usize, all: &[Vec<u8>]| -> Option<Vec<u8>> {
            let win_end = to.min(all.len());
            let mut best = (from..win_end)
                .filter(|&i| detect_vop_type(&all[i]).map(|(_, t)| t) == Some(VopType::P))
                .max_by_key(|&i| all[i].len())
                .map(|i| all[i].clone());
            if best.is_none() {
                best = (1..=from.min(all.len() - 1))
                    .rev()
                    .find(|&i| detect_vop_type(&all[i]).map(|(_, t)| t) == Some(VopType::P))
                    .map(|i| all[i].clone());
            }
            best
        };

        let mut frozen_p_vop = pick_max_p_in_window(start, (start + hold_interval).min(end), &frames);

        for idx in start..end {
            let w = eff.envelope_weight(idx as u64);
            if w <= 0.001 {
                continue;
            }
            let eff_interval = ((hold_interval as f32) * w).round().max(1.0) as usize;
            let rel = idx - start;
            if eff_interval > 1 && rel > 0 && rel.is_multiple_of(eff_interval) {
                if let Some(next_best) =
                    pick_max_p_in_window(idx, (idx + eff_interval).min(end), &frames)
                {
                    frozen_p_vop = Some(next_best);
                }
            }
            if let Some(ref frozen) = frozen_p_vop {
                frames[idx] = frozen.clone();
                badges[idx] = FrameBadge::HeldP;
            }
        }
    }

    (frames, badges)
}

fn apply_mv_boost(frame_bytes: &mut [u8], gain: f32, threshold: u8) {
    let start = 16.min(frame_bytes.len());
    let end = frame_bytes.len().saturating_sub(4);
    if start >= end {
        return;
    }

    let ratio = (0.05 + ((gain.clamp(1.0, 10.0) - 1.0) / 9.0) * 0.25).clamp(0.05, 0.30);
    let step = ((1.0 / ratio).round() as usize).max(1);

    for i in (start..end).step_by(step) {
        let b = frame_bytes[i];
        if b >= threshold {
            let shifted = b ^ 0xC0;
            if shifted <= 0x01 && i >= 2 && frame_bytes[i - 1] == 0x00 && frame_bytes[i - 2] == 0x00
            {
                frame_bytes[i] = 0x02;
            } else {
                frame_bytes[i] = shifted;
            }
        }
    }
}

fn apply_byte_glitch(frame_bytes: &mut [u8], seed: u64, intensity: f32) {
    let start = 16.min(frame_bytes.len());
    let end = frame_bytes.len().saturating_sub(4);
    if start >= end {
        return;
    }

    let mid_len = end - start;
    let count = ((mid_len as f32 * intensity.clamp(0.01, 1.0) * 0.25) as usize).max(1);
    let mut state = seed ^ 0xA076_1D64_78BD_642F;

    for _ in 0..count {
        state = xorshift64(state);
        let idx = start + ((state as usize) % mid_len);
        state = xorshift64(state);
        let mut val = ((state >> 8) as u8).max(2);
        if val <= 0x01
            && idx >= 2
            && frame_bytes[idx - 1] == 0x00
            && frame_bytes[idx - 2] == 0x00
        {
            val = 0x03;
        }
        frame_bytes[idx] = val;
    }
}

#[inline]
fn xorshift64(mut x: u64) -> u64 {
    if x == 0 {
        x = 0x9E37_79B9_7F4A_7C15;
    }
    x ^= x << 13;
    x ^= x >> 7;
    x ^= x << 17;
    x
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mpeg4::{parse_m4v_stream, START_CODE_VOP};

    fn make_frame(idx: usize, vop_type: VopType, payload: &[u8]) -> Mpeg4Frame {
        let bits = match vop_type {
            VopType::I => 0b00 << 6,
            VopType::P => 0b01 << 6,
            VopType::B => 0b10 << 6,
            VopType::S => 0b11 << 6,
        };
        let mut data = vec![0x00, 0x00, 0x01, START_CODE_VOP, bits | 0x01, 0x10, 0x20, 0x30, 0x40, 0x50];
        data.extend_from_slice(payload);
        Mpeg4Frame {
            index: idx,
            vop_type,
            data,
            vop_offset: 0,
            is_keyframe: vop_type == VopType::I,
        }
    }

    fn sample_stream() -> Mpeg4Stream {
        Mpeg4Stream {
            vos_vo_vol_header: vec![0x00, 0x00, 0x01, 0xB0, 0x01, 0x00, 0x00, 0x01, 0x20, 0x00],
            frames: vec![
                make_frame(0, VopType::I, &[0xAA; 24]),
                make_frame(1, VopType::P, &[0x40; 24]),
                make_frame(2, VopType::I, &[0xBB; 24]),
                make_frame(3, VopType::P, &[0x50; 24]),
                make_frame(4, VopType::P, &[0x60; 24]),
            ],
        }
    }

    #[test]
    fn drop_i_frame_preserves_frame0_and_replaces_second_i_frame_with_last_p() {
        let stream = sample_stream();
        let effects = vec![MoshEffectClip {
            id: 1,
            name: "drop".into(),
            start_frame: 0,
            duration_frames: 5,
            enabled: true,
            fade_in_frames: 0,
            fade_out_frames: 0,
            layer: 1,
            kind: MoshEffectKind::DropIFrame {
                include_first_in_stream: false,
                preserve_frame_count: true,
            },
        }];

        let compiled = compile_stream(&stream, &effects).unwrap();
        let reparsed = parse_m4v_stream(&compiled.to_bytes()).unwrap();
        assert_eq!(reparsed.frames.len(), 5);
        assert_eq!(compiled.frame_badges[0], FrameBadge::IFrame);
        assert_eq!(compiled.frame_badges[2], FrameBadge::DroppedI);
        assert_eq!(reparsed.frames[2].vop_type, VopType::P);
    }

    #[test]
    fn hold_p_frame_freezes_p_vop_across_effect_zone() {
        let stream = sample_stream();
        let effects = vec![MoshEffectClip {
            id: 1,
            name: "hold".into(),
            start_frame: 1,
            duration_frames: 4,
            enabled: true,
            fade_in_frames: 0,
            fade_out_frames: 0,
            layer: 1,
            kind: MoshEffectKind::HoldPFrame {
                source_frame_offset: 0,
                repeat_count: 8,
            },
        }];

        let compiled = compile_stream(&stream, &effects).unwrap();
        assert_eq!(compiled.frame_count(), 5);
        assert_eq!(compiled.frame_badges[1], FrameBadge::HeldP);
        assert_eq!(compiled.frame_badges[2], FrameBadge::HeldP);
        assert_eq!(compiled.frame_badges[3], FrameBadge::HeldP);
        assert_eq!(compiled.frame_badges[4], FrameBadge::HeldP);
        assert_eq!(compiled.frames[2], compiled.frames[1]);
    }

    #[test]
    fn byte_glitch_and_mv_boost_are_deterministic_and_keep_valid_vop_headers() {
        let stream = sample_stream();
        let effects = vec![
            MoshEffectClip {
                id: 1,
                name: "mv".into(),
                start_frame: 1,
                duration_frames: 3,
                enabled: true,
            fade_in_frames: 0,
            fade_out_frames: 0,
                layer: 1,
                kind: MoshEffectKind::MotionVectorBoost {
                    gain: 2.0,
                    threshold: 32,
                },
            },
            MoshEffectClip {
                id: 2,
                name: "glitch".into(),
                start_frame: 0,
                duration_frames: 5,
                enabled: true,
            fade_in_frames: 0,
            fade_out_frames: 0,
                layer: 2,
                kind: MoshEffectKind::ByteGlitch {
                    seed: 42,
                    intensity: 0.5,
                    preserve_headers: true,
                },
            },
        ];

        let c1 = compile_stream(&stream, &effects).unwrap().to_bytes();
        let c2 = compile_stream(&stream, &effects).unwrap().to_bytes();
        assert_eq!(c1, c2);

        let reparsed = parse_m4v_stream(&c1).unwrap();
        assert_eq!(reparsed.frames.len(), 5);
    }

    #[test]
    fn hidden_layer_excluded_and_muted_layer_remains_visible_in_compile_project() {
        use crate::project::{LayerState, TargetFormat, VideoClip};
        use std::path::PathBuf;

        let stream = sample_stream();
        let mut proj = MoshyProject::new("layers_vm", Some(TargetFormat::new(64, 64, 30, 1)));
        let cid = proj.add_clip(VideoClip {
            id: 0,
            name: "c1".into(),
            source_path: PathBuf::from("c1.mp4"),
            proxy_avi_path: None,
            full_avi_path: None,
            timeline_start_frame: 0,
            source_in_frame: 0,
            duration_frames: 5,
            width: 64,
            height: 64,
            fps_num: 30,
            fps_den: 1,
            proxy_width: 64,
            proxy_height: 64,
            layer: 0,
            drop_leading_iframe: false,
            audio_wav_path: None,
            hidden: false,
            reversed: false,
            speed: 1.0,
            retimed_proxy_avi_path: None,
        });
        let fid = proj.add_effect(MoshEffectClip {
            id: 0,
            name: "fx".into(),
            start_frame: 0,
            duration_frames: 5,
            enabled: true,
            fade_in_frames: 0,
            fade_out_frames: 0,
            layer: 1,
            kind: MoshEffectKind::ByteGlitch {
                seed: 7,
                intensity: 0.5,
                preserve_headers: true,
            },
        });
        let _ = fid;

        let mut streams = HashMap::new();
        streams.insert(cid, &stream);

        // Visible layer 0 + visible FX layer 1 -> Glitch badge on frame 1
        let c_vis = compile_project(&proj, &streams).unwrap();
        assert_eq!(c_vis.frame_badges[1], FrameBadge::Glitch);

        // Hide FX layer 1 -> Glitch skipped, frame 1 is plain PFrame
        proj.layers.insert(
            1,
            LayerState {
                hidden: true,
                ..Default::default()
            },
        );
        let c_fx_hidden = compile_project(&proj, &streams).unwrap();
        assert_eq!(c_fx_hidden.frame_badges[1], FrameBadge::PFrame);

        // Mute video layer 0 -> still visible in compile_project
        proj.layers.insert(
            0,
            LayerState {
                muted: true,
                ..Default::default()
            },
        );
        assert_eq!(compile_project(&proj, &streams).unwrap().frame_count(), 5);

        // Hide video layer 0 -> excluded from compile_project
        proj.layers.insert(
            0,
            LayerState {
                hidden: true,
                ..Default::default()
            },
        );
        assert!(compile_project(&proj, &streams).is_err());
    }
}
