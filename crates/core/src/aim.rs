// SPDX-License-Identifier: GPL-3.0-only
//! Changing the viewing direction during a video. `follow` in view.js does the
//! same for the preview.

use crate::geom::{Mat3, Projection};

/// Where to look at one moment. The view glides from one to the next.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Keyframe {
    /// Counted from the start of the recording.
    pub frame: u64,
    pub yaw: f64,
    pub pitch: f64,
    pub roll: f64,
    /// Horizontal field of view; only matters for flat video.
    pub fov: f64,
}

impl Keyframe {
    pub fn rotation(&self) -> Mat3 {
        Mat3::from_view(self.yaw, self.pitch, self.roll)
    }

    pub fn projection(&self, current: Projection) -> Projection {
        match current {
            Projection::Flat { .. } => Projection::Flat { hfov_deg: self.fov },
            other => other,
        }
    }
}

/// The direction at a frame. `keys` have to be in order; `None` without any.
pub fn aim_at(keys: &[Keyframe], frame: u64) -> Option<Keyframe> {
    let next = keys.partition_point(|k| k.frame <= frame);
    let (Some(a), Some(b)) = (next.checked_sub(1).map(|i| keys[i]), keys.get(next)) else {
        // Before the first or after the last one, the view stays put.
        return keys.get(next).or(keys.last()).map(|k| Keyframe { frame, ..*k });
    };
    let t = (frame - a.frame) as f64 / (b.frame - a.frame) as f64;
    let t = t * t * (3. - 2. * t);
    let glide = |from: f64, to: f64| from + (to - from) * t;
    // Turn the short way round.
    let turn = (b.yaw - a.yaw + 180.).rem_euclid(360.) - 180.;
    Some(Keyframe {
        frame,
        yaw: a.yaw + turn * t,
        pitch: glide(a.pitch, b.pitch),
        roll: glide(a.roll, b.roll),
        fov: glide(a.fov, b.fov),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn glides_the_short_way() {
        let key = |frame, yaw, fov| Keyframe { frame, yaw, pitch: 0., roll: 0., fov };
        let keys = [key(10, 170., 90.), key(20, -170., 110.)];
        let at = |f| aim_at(&keys, f).unwrap();
        assert_eq!((at(0).yaw, at(10).yaw, at(99).yaw), (170., 170., -170.));
        assert!((at(15).yaw - 180.).abs() < 1e-9 && (at(15).fov - 100.).abs() < 1e-9);
        assert_eq!(aim_at(&[], 5), None);
    }
}
