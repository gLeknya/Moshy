/// Formats a frame index into `HH:MM:SS:FF` timecode at the given FPS.
pub fn format_timecode(frame: u64, fps: f64) -> String {
    let fps_int = fps.round().max(1.0) as u64;
    let ff = frame % fps_int;
    let total_secs = frame / fps_int;
    let ss = total_secs % 60;
    let mm = (total_secs / 60) % 60;
    let hh = total_secs / 3600;
    format!("{hh:02}:{mm:02}:{ss:02}:{ff:02}")
}

/// J-K-L shuttle playback controller.
#[derive(Debug, Clone)]
pub struct PlaybackController {
    pub is_playing: bool,
    pub speed: f32,
    pub loop_enabled: bool,
    accum_frames: f64,
}

impl Default for PlaybackController {
    fn default() -> Self {
        Self {
            is_playing: false,
            speed: 1.0,
            loop_enabled: true,
            accum_frames: 0.0,
        }
    }
}

impl PlaybackController {
    pub fn toggle_play_pause(&mut self) {
        if self.is_playing {
            self.is_playing = false;
            self.accum_frames = 0.0;
        } else {
            if self.speed.abs() < f32::EPSILON {
                self.speed = 1.0;
            }
            self.is_playing = true;
        }
    }

    /// J key: reverse shuttle (`-1x -> -2x -> -4x`).
    pub fn shuttle_j(&mut self) {
        if !self.is_playing || self.speed > 0.0 {
            self.speed = -1.0;
            self.is_playing = true;
        } else if self.speed > -1.5 {
            self.speed = -2.0;
        } else {
            self.speed = -4.0;
        }
        self.accum_frames = 0.0;
    }

    /// K key: pause shuttle.
    pub fn shuttle_k(&mut self) {
        self.is_playing = false;
        self.speed = 1.0;
        self.accum_frames = 0.0;
    }

    /// L key: forward shuttle (`1x -> 2x -> 4x`).
    pub fn shuttle_l(&mut self) {
        if !self.is_playing || self.speed < 0.0 {
            self.speed = 1.0;
            self.is_playing = true;
        } else if self.speed < 1.5 {
            self.speed = 2.0;
        } else {
            self.speed = 4.0;
        }
        self.accum_frames = 0.0;
    }

    #[allow(dead_code)]
    pub fn speed_label(&self) -> String {
        if !self.is_playing {
            "PAUSED".to_string()
        } else if (self.speed - self.speed.round()).abs() < 0.01 {
            format!("{}x", self.speed.round() as i32)
        } else {
            format!("{:.1}x", self.speed)
        }
    }

    /// Advances playback by `dt_secs` and returns `Some(new_frame)` if the playhead moved.
    pub fn tick(
        &mut self,
        dt_secs: f64,
        fps: f64,
        current_frame: u64,
        total_frames: u64,
    ) -> Option<u64> {
        if !self.is_playing || total_frames == 0 || fps <= 0.0 {
            return None;
        }

        self.accum_frames += dt_secs * (self.speed as f64) * fps;
        let step = self.accum_frames.trunc() as i64;
        if step == 0 {
            return None;
        }
        self.accum_frames -= step as f64;

        let max_frame = total_frames.saturating_sub(1) as i64;
        let raw_next = current_frame as i64 + step;

        if raw_next > max_frame {
            if self.loop_enabled {
                Some(0)
            } else {
                self.is_playing = false;
                Some(max_frame.max(0) as u64)
            }
        } else if raw_next < 0 {
            if self.loop_enabled {
                Some(max_frame.max(0) as u64)
            } else {
                self.is_playing = false;
                Some(0)
            }
        } else {
            Some(raw_next as u64)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn timecode_formats_hh_mm_ss_ff() {
        assert_eq!(format_timecode(0, 30.0), "00:00:00:00");
        assert_eq!(format_timecode(45, 30.0), "00:00:01:15");
        assert_eq!(format_timecode(3661 * 30 + 7, 30.0), "01:01:01:07");
    }

    #[test]
    fn jkl_shuttle_cycles_speeds_and_pauses() {
        let mut pb = PlaybackController::default();
        assert!(!pb.is_playing);

        pb.shuttle_l();
        assert!(pb.is_playing);
        assert_eq!(pb.speed, 1.0);

        pb.shuttle_l();
        assert_eq!(pb.speed, 2.0);

        pb.shuttle_l();
        assert_eq!(pb.speed, 4.0);

        pb.shuttle_k();
        assert!(!pb.is_playing);

        pb.shuttle_j();
        assert!(pb.is_playing);
        assert_eq!(pb.speed, -1.0);

        pb.shuttle_j();
        assert_eq!(pb.speed, -2.0);

        pb.shuttle_j();
        assert_eq!(pb.speed, -4.0);
    }

    #[test]
    fn tick_advances_frames_and_loops() {
        let mut pb = PlaybackController {
            is_playing: true,
            speed: 1.0,
            loop_enabled: true,
            accum_frames: 0.0,
        };
        // At 30 fps, 1/30s = 1 frame
        assert_eq!(pb.tick(1.0 / 30.0, 30.0, 0, 10), Some(1));
        assert_eq!(pb.tick(1.0 / 30.0, 30.0, 9, 10), Some(0));

        pb.loop_enabled = false;
        assert_eq!(pb.tick(1.0 / 30.0, 30.0, 9, 10), Some(9));
        assert!(!pb.is_playing);
    }
}
