//! Визуализация общего спектра на монохромной матрице Orion.
use super::{H, Pixels, W};
use crate::music_meter::{BANDS, Sound};
use crate::settings::MusicDisplayStyle;
use std::f64::consts::PI;

pub(super) fn render(style: MusicDisplayStyle, sound: &Sound, t: f64, level: u8) -> Pixels {
    use MusicDisplayStyle::*;
    let mut pixels = [0; W * H * 3];
    let strength = (sound.bands.iter().copied().fold(0., f64::max) * 3.2).min(1.);
    for x in 0..W {
        if style == OrionColumns && x % 2 == 1 {
            continue;
        }
        let pos = if style == OrionMirror {
            x.abs_diff(W / 2) as f64 / (W / 2) as f64
        } else {
            x as f64 / (W - 1) as f64
        };
        let q = pos * (BANDS - 1) as f64;
        let i = q as usize;
        let sample =
            |a: &[f64; BANDS]| a[i] * (1. - q.fract()) + a[(i + 1).min(BANDS - 1)] * q.fract();
        let band = sample(&sound.bands);
        let peak = sample(&sound.peaks);
        let energy = (0.82 * band + 0.18 * peak).min(1.);
        let mut dot = |y: usize, z: f64| {
            let n = 3 * (y * W + x);
            pixels[n..n + 3].fill((z.clamp(0., 1.) * f64::from(level)).round() as u8)
        };
        match style {
            OrionSpectrum | OrionColumns | OrionMirror => {
                let h = band * H as f64;
                let p = peak * H as f64;
                for y in 0..H {
                    let z = if p > h + 1. && y == (p as usize).min(H - 1) {
                        1.
                    } else {
                        (h - y as f64).clamp(0., 1.) * (0.85 - 0.30 * y as f64 / (H - 1) as f64)
                    };
                    dot(H - 1 - y, z);
                }
            }
            OrionPulse => {
                let energy = energy / 1.5;
                let width = 0.48 + 5.8 * energy.powf(0.72);
                let light = strength
                    * (0.42 + 0.58 * (energy * 2.7).min(1.))
                    * (0.86 + 0.14 * (x as f64 * 2.33 + t * PI).sin());
                for d in 0..H / 2 {
                    let z = light * (1. - d as f64 / width).max(0.).powf(0.78);
                    dot(H / 2 + d, z);
                    dot(H / 2 - 1 - d, z);
                }
            }
            OrionWave => {
                // Четыре группы по три полосы, светлая волна и приглушённое отражение.
                let start = (x / 5).min(3) * 3;
                let group = sound.bands[start..start + 3]
                    .iter()
                    .copied()
                    .fold(0., f64::max);
                let lobe = [2.3, 7.3, 12.4, 17.7]
                    .into_iter()
                    .enumerate()
                    .map(|(j, c)| {
                        let offset = x as f64 - c - 0.42 * (t * PI + j as f64 * 1.6).sin();
                        (-(offset / 1.48).powi(2)).exp()
                    })
                    .fold(0., f64::max);
                let height = 0.3 + lobe * (1.25 + 4.35 * (group * 1.35).min(1.));
                let lift = if (4..=16).contains(&x) { 0.6 * (1. - lobe) } else { 0. };
                let axis = 6.1 - 0.19 * height - lift;
                let phase = x as f64 * 0.8 - t * PI;
                let contours = [-1.0_f64, 0., 1.].map(|j| {
                    (
                        (1. + energy) * (phase + j * 0.4).sin() + j * 0.26,
                        1. - 0.19 * j.abs(),
                    )
                });
                for y in 0..H {
                    let dy = y as f64 - axis;
                    let (scale, light) = if dy > 0. { (0.84, 0.48) } else { (1., 0.86) };
                    let bar = (1. - dy.abs() / (height * scale + 0.35)).max(0.).powf(0.7)
                        * light
                        * (0.65 + 0.35 * (group * 2.).min(1.));
                    let line = contours
                        .iter()
                        .map(|&(pos, k)| k * (1. - (dy - pos).abs() / 0.99).max(0.))
                        .fold(0., f64::max);
                    dot(y, strength * (bar + 0.76 * line).min(1.));
                }
            }
            _ => return pixels,
        }
    }
    pixels
}

#[cfg(test)]
mod tests {
    use super::*;
    use MusicDisplayStyle::*;
    #[test]
    fn orion_tuning_preserves_headroom() {
        let sound = Sound { bands: [1.; BANDS], peaks: [1.; BANDS], ..Default::default() };
        for style in [OrionSpectrum, OrionColumns, OrionMirror] {
            let f = render(style, &sound, 0., 255);
            assert!(f[0] < f[3 * W * (H - 1)] && f[0] > 0);
        }
        let pulse = render(OrionPulse, &sound, 0., 255);
        assert_eq!(pulse[0], 0);
        assert!(pulse[3 * W * 4] > 0);
    }

    #[test]
    fn five_monochrome_modes_follow_sound_and_dim() {
        let mut sound = Sound::default();
        for i in 0..BANDS {
            sound.bands[i] = (i + 1) as f64 / 13.;
            sound.peaks[i] = sound.bands[i];
        }
        let mut frames = std::collections::HashSet::new();
        for style in [
            OrionSpectrum,
            OrionColumns,
            OrionMirror,
            OrionPulse,
            OrionWave,
        ] {
            let key = serde_json::to_string(&style).unwrap();
            assert_eq!(
                serde_json::from_str::<MusicDisplayStyle>(&key).unwrap(),
                style
            );
            assert!(style.orion_eq());
            assert_eq!(render(style, &Sound::default(), 0., 255), [0; W * H * 3]);
            let frame = render(style, &sound, 0.5, 120);
            assert!(frames.insert(frame));
            assert!(frame.iter().any(|&v| v > 0));
            for (i, p) in frame.chunks_exact(3).enumerate() {
                assert!(p[0] <= 120 && p[0] == p[1] && p[1] == p[2]);
                let (x, y) = (i % W, i / W);
                match style {
                    OrionColumns if x % 2 == 1 => assert_eq!(p[0], 0),
                    OrionMirror => assert_eq!(p[0], frame[3 * (y * W + W - 1 - x)]),
                    OrionPulse => assert_eq!(p[0], frame[3 * ((H - 1 - y) * W + x)]),
                    _ => {}
                }
            }
        }
        assert!(!Bars.orion_eq());
        assert!(!Off.orion_eq());
    }
}
