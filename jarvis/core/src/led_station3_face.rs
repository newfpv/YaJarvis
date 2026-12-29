//! Мимика Orion. Геометрия в точках матрицы, время в секундах от смены выражения.
use super::{H, Pixels, W};
use crate::led::Mode;
use crate::led_face::{Expression, Mood};

pub(super) fn ease(x: f64) -> f64 {
    let x = x.clamp(0., 1.);
    x * x * (3. - 2. * x)
}

pub(super) fn render(e: Expression, t: f64, opening: f64, level: u8) -> Pixels {
    use Expression::{Mode as M, Mood as E};
    use Mode::*;
    use Mood::*;
    let speech = (0.5 + 0.5 * (14. * t + (7. * t).sin()).sin()) * (0.6 + 0.4 * (4. * t).cos());
    let mut blink = 1. - ease((((t + 1.1) % 3.7 - 2.9).abs() - 0.014) / 0.10);
    let mut dx = 0.55 * (5. * (t * 1.7).sin()).tanh() + 0.13 * (3. * t).sin();
    let mut dy = 0.16 * (3. * t).sin();
    let (mut w, mut h, mut tilt, mut curve) = (2.28, 3.55, 0., 0.);
    match e {
        M(Thinking) => {
            dx = 1.35 * (4. * (2.5 * t).cos()).tanh();
            dy = 1.25;
            w = 1.85;
            h = 2.35
        }
        M(Listening) => {
            dx *= 0.5;
            h += speech * 0.44;
            w += speech * 0.22
        }
        M(Speaking) => {
            dy += 0.25 * (speech - 0.5);
            h = 2.7 + 0.3 * speech
        }
        M(Bluetooth) => {
            dx = 1.45 * (3. * t).sin();
            h = 2.5
        }
        M(Alarm) | E(Surprised) => {
            h = 3.8 + 0.45 * (t * 6.).cos();
            w = 3.;
            dx = 0.;
            dy = -0.3;
            blink = 0.
        }
        E(Kind) => {
            curve = 1.4;
            w = 3.;
            dy += 0.3
        }
        E(Happy | Laugh) => {
            w = 3.25;
            if e == E(Laugh) {
                curve = 2.9;
                dy -= 0.95 * (t * 11.).sin().abs()
            } else {
                curve = 2.4;
                dy += (t * 4.).sin() * 0.36
            }
        }
        E(Angry | Sad) | M(Error) => {
            let angry = e == E(Angry);
            tilt = if angry { 1.45 } else { -1.45 };
            h = 1.65;
            w = 3.;
            dy += if angry { -0.25 } else { 1. };
            dx *= 0.3
        }
        E(Sleepy) => {
            h = 1.15 + 0.68 * (t * 2.).sin();
            dy += 1. + (t * 2.).sin();
            w = 2.85
        }
        E(Meh) => {
            h = 0.86;
            w = 2.85
        }
        E(Love) | M(Off) => {}
    }
    blink = blink.max(1. - opening);
    let pulse = 1. + 0.09 * (t * 7.).sin().max(0.).powi(5);
    let mut pixels = [0; W * H * 3];
    for (i, rgb) in pixels.chunks_exact_mut(3).enumerate() {
        let col = (i % W) as f64 - 10.;
        let row = (i / W) as f64;
        let side = if col < 0. { -1. } else { 1. };
        let x = col - side * 4.85 - dx;
        let y = row - 5.5 - dy;
        let u = x / w;
        let mut z = if curve != 0. {
            (1.38 - (y - curve * (u * u - 0.46)).abs() * 0.95).clamp(0., 1.)
                * (w + 0.4 - x.abs()).clamp(0., 1.)
        } else if e == E(Love) {
            let a = x.abs() / (3.4 * pulse);
            let b = y / (3.35 * pulse);
            0.5 + 3. * (1. - a.hypot(b + 0.84 * a.sqrt() - 0.48))
        } else {
            // Скруглённые прямоугольники с полутоновым краем и наклоном век.
            let r = if e == E(Meh) && side > 0. { h * 1.8 } else { h };
            let hh = 0.48 + (r - 0.48) * (1. - blink);
            let a = (x.abs() - w * 0.25).max(0.) / (w * 0.75);
            let b = ((y + tilt * side * u).abs() - hh * 0.38).max(0.) / (hh * 0.62);
            (0.5 + (1. - a.hypot(b)) * w.min(hh) * 0.8).clamp(0., 1.)
        };
        // При моргании полутень тонкого века не должна растягиваться к переносице.
        if matches!(e, M(Thinking | Speaking)) {
            z *= (w + 0.6 - x.abs()).clamp(0., 1.);
        }
        match e {
            E(Laugh) => z = z.max(2.1 - (col * 0.75).hypot(row - 9. + dy * 0.5)),
            M(Thinking) if i / W == 1 && matches!(i % W, 7 | 10 | 13) => {
                z = 0.12 + 0.88 * (t * 6. - (col + 3.) * 0.7).cos().max(0.).powi(2)
            }
            M(Alarm) => z *= 0.72 + 0.28 * (t * 8.).cos(),
            M(Error) if i / W == 10 && col.abs() < 2. => z = 0.8,
            _ => {}
        }
        rgb.fill((z.clamp(0., 1.) * f64::from(level)).round() as u8);
    }
    pixels
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn thinking_dots_above_smaller_eyes() {
        for n in 0..400 {
            let f = render(Expression::Mode(Mode::Thinking), n as f64 / 50., 1., 255);
            let lit = |row: usize| {
                (0..W)
                    .filter(|x| f[(row * W + x) * 3] > 0)
                    .collect::<Vec<_>>()
            };
            assert_eq!(lit(1), [7, 10, 13]);
            assert!(lit(2).is_empty() && lit(3).is_empty());
            assert!(lit(7).len() <= 10);
            assert_eq!(f[(10 * W + 10) * 3], 0);
        }
    }

    #[test]
    fn speaking_has_only_eyes() {
        for n in 0..400 {
            let f = render(Expression::Mode(Mode::Speaking), n as f64 / 50., 1., 255);
            assert!(
                f.chunks_exact(3)
                    .enumerate()
                    .all(|(i, rgb)| !(9..=11).contains(&(i % W)) || rgb == [0; 3])
            );
            assert!(f.iter().any(|&v| v > 0));
        }
    }
}
