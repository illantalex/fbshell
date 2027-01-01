//! The flash LED as a steady light while the camera focuses for a photo with flash, and what
//! that tells about the flash: things close by get much brighter from it than things far away.

use fbshell_sdk::device::Led;

/// The steady light's current on the P1i, at its highest level
const STEADY_MA: f32 = 114.0;
/// How bright the flash should make the middle of the photo, 1 is white (120 of 255)
const WANTED: f32 = 0.19;
/// The photo gets this much of the light that the viewfinder shows (measured on the P1i)
const IN_PHOTO: f32 = 0.64;
/// From this change on the automatic exposure follows the light
const FOLLOWED: f32 = 0.03;

/// What to light a photo with.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Source {
    /// Too close for the weakest flash: the steady light, with the exposure measured in it
    Steady,
    /// The flash with this current in mA
    Flash(i32),
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Measured {
    pub source: Source,
    /// the exposure has changed with the light on
    pub followed: bool,
}

/// The steady light. Switched off with the last value it had before, also when dropped.
pub struct Light {
    led: Option<Led>,
    before: Option<u32>,
}

impl Light {
    pub fn new() -> Light {
        Light { led: Led::led(&["torch"]), before: None }
    }

    pub fn exists(&self) -> bool {
        self.led.is_some()
    }

    pub fn is_on(&self) -> bool {
        self.before.is_some()
    }

    /// False if there is none, or it does not work.
    pub fn on(&mut self) -> bool {
        let Some(l) = &self.led else { return false };
        if self.before.is_none() {
            let before = l.get();
            if l.set(l.max).is_err() {
                let _ = l.set(before);
                return false;
            }
            self.before = Some(before);
        }
        true
    }

    pub fn off(&mut self) {
        if let (Some(l), Some(before)) = (&self.led, self.before.take()) {
            let _ = l.set(before);
        }
    }
}

impl Drop for Light {
    fn drop(&mut self) {
        self.off();
    }
}

/// The average brightness, 0 to 255, of the middle of an NV12 frame.
pub fn centre(nv12: &[u8], (w, h): (usize, usize)) -> f32 {
    let (mut sum, mut n) = (0u32, 0u32);
    for row in nv12.chunks_exact(w).take(h * 3 / 4).skip(h / 4).step_by(2) {
        for &v in row[w / 4..w * 3 / 4].iter().step_by(2) {
            sum += v as u32;
            n += 1;
        }
    }
    sum as f32 / n.max(1) as f32
}

/// `before` and `peak`: [`centre`] without the steady light, and the highest after it was
/// switched on, before the automatic exposure takes it back. `range`: the flash's currents.
pub fn measured(before: f32, peak: f32, range: (i32, i32)) -> Measured {
    // the brightness values are not in step with the light
    let light = |v: f32| (v / 255.0).powf(2.2);
    let more = (light(peak) - light(before)).max(1e-4);
    let ma = (STEADY_MA * WANTED / (IN_PHOTO * more)) as i32;
    let source = if ma < range.0 { Source::Steady } else { Source::Flash(ma.min(range.1)) };
    Measured { source, followed: more > FOLLOWED }
}

#[cfg(test)]
mod tests {
    use super::*;

    const P1I: (i32, i32) = (97, 471);

    #[test]
    fn near_and_far() {
        // measured on the P1i: very close, and 1 to 2 m away
        assert_eq!(measured(41.0, 173.0, P1I), Measured { source: Source::Steady, followed: true });
        assert_eq!(measured(44.0, 55.0, P1I), Measured { source: Source::Flash(471), followed: false });
        // white all over, and nothing to see
        assert_eq!(measured(41.0, 255.0, P1I).source, Source::Steady);
        assert_eq!(measured(3.0, 3.0, P1I).source, Source::Flash(471));
        assert_eq!(measured(60.0, 40.0, P1I).source, Source::Flash(471));
    }

    #[test]
    fn nearer_is_weaker() {
        let ma: Vec<i32> = (50..180)
            .map(|p| match measured(44.0, p as f32, P1I).source {
                Source::Steady => 0,
                Source::Flash(ma) => ma,
            })
            .collect();
        assert!(ma.windows(2).all(|w| w[1] <= w[0]));
        assert!(ma.iter().any(|m| (150..350).contains(m)) && ma.iter().all(|&m| m == 0 || (97..=471).contains(&m)));
    }

    #[test]
    fn middle() {
        let (w, h) = (16, 8);
        let mut f = vec![10u8; w * h * 3 / 2];
        for y in 2..6 {
            f[y * w + 4..y * w + 12].fill(200);
        }
        assert_eq!(centre(&f, (w, h)), 200.0);
        assert_eq!(centre(&[], (w, h)), 0.0);
    }
}
