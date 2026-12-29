//! Conservative residual-echo evidence on local voice-interrupt candidates.
//! Only transient bounded 110 ms capture and at most 400 ms render lag.
//! Four-sample average (4k); waveform correlation for short coherent echoes,
//! an independent phase-insensitive spectral trajectory for weak cancellation.
//! Called only on a candidate barge; no new buffering latency.
use std::{collections::VecDeque, sync::OnceLock};
const WINDOW: usize = 160;
// Live AEC delay can reach 164 ms + ~14 ms DSP delay + 100 ms path
// uncertainty. The old 250 ms ring truncated that very search interval.
const MAX_LAG: usize = 400 * 4;
const FP_FRAME: usize = 80; // 20ms at 4 kHz
const FP_HOP: usize = 40; // 10ms
const FP_FRAMES: usize = 10;
const FP_HISTORY: usize = FP_FRAME + FP_HOP * (FP_FRAMES - 1);
const CAP: usize = FP_HISTORY + MAX_LAG;
const BANDS: usize = 12;
const BINS: usize = 34; // 100–1750 Hz, retaining fundamental/harmonics
const FP_RENDER_WINDOWS: usize = 56; // 175ms lag search at 5ms + 9 frames at 10ms
const THRESHOLD: f32 = 0.72;

// Use the strongest coherent peak, and only veto if it falls in a plausible
// acoustic-path interval relative to the AEC delay estimate. A distant peak
// can be coincidental periodic similarity (two people with similar pitch).
fn plausible_peak(score: f32, lag_ms: f32, aec_delay_ms: i32, dsp_delay_ms: f32) -> bool {
    if aec_delay_ms < 0 || aec_delay_ms > 250 {
        return false;
    }
    let modeled = aec_delay_ms as f32 + dsp_delay_ms;
    score >= THRESHOLD && lag_ms >= modeled - 20.0 && lag_ms <= modeled + 100.0
}

pub(crate) struct RenderCoherence {
    capture: VecDeque<f32>,
    render: VecDeque<f32>,
}
impl Default for RenderCoherence {
    fn default() -> Self {
        // Warm the fixed coefficient tables when the optional probe is
        // created, not on the first speech-onset decision.
        let _ = fingerprint_tables();
        Self {
            capture: VecDeque::with_capacity(FP_HISTORY),
            render: VecDeque::with_capacity(CAP),
        }
    }
}
impl RenderCoherence {
    pub(crate) fn clear(&mut self) {
        self.capture.clear();
        self.render.clear();
    }
    pub(crate) fn push(&mut self, render: &[f32], clean: &[f32]) {
        for x in clean.chunks_exact(4) {
            if self.capture.len() == FP_HISTORY {
                self.capture.pop_front();
            }
            self.capture.push_back(x.iter().sum::<f32>() * 0.25);
        }
        for x in render.chunks_exact(4) {
            if self.render.len() == CAP {
                self.render.pop_front();
            }
            self.render.push_back(x.iter().sum::<f32>() * 0.25);
        }
    }
    pub(crate) fn likely_echo(&mut self, aec_delay_ms: i32, dsp_delay_ms: f32) -> bool {
        self.score().is_some_and(|(score, lag_4k)| {
            plausible_peak(score, lag_4k as f32 / 4.0, aec_delay_ms, dsp_delay_ms)
        })
    }

    /// The VQE/NS/AEC stack can rotate or distort waveform phase without
    /// removing the voice's evolving harmonic magnitudes. Use a stronger time-
    /// frequency match only in the weak-cancellation path. This is supplementary
    /// *positive* echo evidence, not proof of near-end speech when absent.
    pub(crate) fn likely_distorted_echo(&mut self, aec_delay_ms: i32, dsp_delay_ms: f32) -> bool {
        if self.capture.len() != FP_HISTORY || self.render.len() < FP_HISTORY
            || !(0..=250).contains(&aec_delay_ms) {
            return false;
        }
        let capture=self.capture.make_contiguous();
        let render=self.render.make_contiguous();
        let modeled=aec_delay_ms as f32+dsp_delay_ms;
        let start=(((modeled-35.).max(0.)*4.) as usize/20)*20;
        let end=(((modeled+140.)*4.) as usize).min(MAX_LAG).min(render.len()-FP_HISTORY);
        if start>end { return false; }
        let cf=std::array::from_fn(|i| fingerprint(&capture[i*FP_HOP..i*FP_HOP+FP_FRAME]));
        // Precompute overlapping render windows at 5ms steps; compare ten
        // consecutive windows at each stable delay with two distinct metrics.
        let base=render.len()-FP_HISTORY-end;
        let span=(end-start)/20+1;
        let n=span+2*(FP_FRAMES-1);
        if n>FP_RENDER_WINDOWS {return false;}
        // Fixed-size candidate workspace. Per-frame ring writes never
        // allocate; candidate evaluation also needs no heap allocation.
        let mut rf=[Fingerprint::default();FP_RENDER_WINDOWS];
        for (i,dst) in rf[..n].iter_mut().enumerate() {
            let pos=base+i*20;
            *dst=fingerprint(&render[pos..pos+FP_FRAME]);
        }
        (0..span).any(|i| {
            let r=std::array::from_fn(|j| rf[i+2*j]);
            trajectory_match(&cf,&r)
        })
    }

    fn score(&mut self) -> Option<(f32, usize)> {
        if self.capture.len() < WINDOW || self.render.len() < WINDOW {
            return None;
        }
        let mut capture = [0.; WINDOW];
        for (x, y) in capture.iter_mut().zip(self.capture.iter().skip(self.capture.len()-WINDOW)) {
            *x = *y;
        }
        let render = self.render.make_contiguous();
        let mut overall = (0.0f32, 0usize);
        // Score the 20, 30 and 40ms trailing windows. A vowel crossing a brief
        // transition can change the best multipath lag inside 40ms.
        for n in [80, 120, 160] {
            let mut c = [0.; WINDOW];
            c[..n].copy_from_slice(&capture[WINDOW - n..]);
            let mean = c[..n].iter().sum::<f32>() / n as f32;
            for x in &mut c[..n] {
                *x -= mean;
            }
            let cp = c[..n].iter().map(|x| x * x).sum::<f32>();
            if cp < 1. {
                continue;
            }
            let max_start = render.len() - n;
            let min_start = max_start.saturating_sub(MAX_LAG);
            let corr = |start: usize| {
                let rr = &render[start..start + n];
                let (mut sum, mut sq, mut dot) = (0., 0., 0.);
                for (&a, &b) in c[..n].iter().zip(rr) {
                    sum += b;
                    sq += b * b;
                    dot += a * b;
                }
                let rp = (sq - sum * sum / n as f32).max(0.);
                if rp < 35. * 35. * n as f32 {
                    0.
                } else {
                    (dot.abs() / (cp * rp).sqrt()).min(1.)
                }
            };
            let mut best = (0., max_start);
            for start in (min_start..=max_start)
                .step_by(4)
                .chain(std::iter::once(max_start))
            {
                let v = corr(start);
                if v > best.0 {
                    best = (v, start);
                }
            }
            for start in best.1.saturating_sub(3).max(min_start)..=(best.1 + 3).min(max_start) {
                let v = corr(start);
                if v > best.0 {
                    best = (v, start);
                }
            }
            if best.0 > overall.0 {
                overall = (best.0, max_start - best.1);
            }
        }
        Some(overall)
    }
}
#[derive(Clone,Copy,Default)]
struct Fingerprint {
    logs: [f32;BANDS],
    shape: [f32;BANDS],
    rms: f32,
}

// Fixed Hann-windowed DFT tables: initialized once; no recorded voice,
// persistent user state, network data or per-capture allocations.
type Tables=[[[f32;FP_FRAME];2];BINS];
fn fingerprint_tables() -> &'static Tables {
    static TABLES:OnceLock<Tables>=OnceLock::new();
    TABLES.get_or_init(|| std::array::from_fn(|bin| std::array::from_fn(|part|
        std::array::from_fn(|i| {
            let phase=std::f32::consts::TAU*(bin+2) as f32*i as f32/FP_FRAME as f32;
            let hann=0.5-0.5*(std::f32::consts::TAU*i as f32/(FP_FRAME-1) as f32).cos();
            hann*if part==0 {phase.cos()} else {phase.sin()}
        })
    )))
}
fn fingerprint(frame: &[f32]) -> Fingerprint {
    let t=fingerprint_tables();
    let mut power=[0.;BANDS];
    for (bin,basis) in t.iter().enumerate() {
        let re=frame.iter().zip(&basis[0]).map(|(x,b)|x*b).sum::<f32>();
        let im=frame.iter().zip(&basis[1]).map(|(x,b)|x*b).sum::<f32>();
        power[bin*BANDS/BINS]+=(re*re+im*im)/(FP_FRAME*FP_FRAME) as f32;
    }
    let rms=(frame.iter().map(|x|x*x).sum::<f32>()/FP_FRAME as f32).sqrt();
    let total=power.iter().sum::<f32>().max(1.);
    Fingerprint {logs:power.map(|x|(1.+x/16.).ln()),shape:power.map(|x|(x/total).sqrt()),rms}
}

fn trajectory_match(c:&[Fingerprint;FP_FRAMES],r:&[Fingerprint;FP_FRAMES])->bool {
    // A single vowel/constant tone or silence is never enough for a new
    // positive echo verdict. Require *evolving* band-energy patterns across
    // 110ms, robust to fixed room EQ and per-frame phase changes.
    let active=(0..FP_FRAMES).filter(|&i|c[i].rms>45.&&r[i].rms>60.).count();
    if active<8 {return false;}
    let shape=(0..FP_FRAMES).map(|i|c[i].shape.iter().zip(r[i].shape).map(|(a,b)|a*b).sum::<f32>()).sum::<f32>()/FP_FRAMES as f32;
    if shape<0.86 {return false;}
    let (mut aa,mut bb,mut ab)=(0.,0.,0.);
    let (mut spectral_c,mut spectral_r)=(0.,0.);
    for band in 0..BANDS {
        let cm=c.iter().map(|f|f.logs[band]).sum::<f32>()/FP_FRAMES as f32;
        let rm=r.iter().map(|f|f.logs[band]).sum::<f32>()/FP_FRAMES as f32;
        for i in 0..FP_FRAMES {
            let a=c[i].logs[band]-cm;let b=r[i].logs[band]-rm;
            aa+=a*a;bb+=b*b;ab+=a*b;
        }
        // Demand diversity of spectral shape as well as loudness: two
        // unrelated speakers with one stable pitch can both swell and fade.
        let cs=c.iter().map(|f|f.shape[band]).sum::<f32>()/FP_FRAMES as f32;
        let rs=r.iter().map(|f|f.shape[band]).sum::<f32>()/FP_FRAMES as f32;
        for i in 0..FP_FRAMES {
            spectral_c+=(c[i].shape[band]-cs).powi(2);
            spectral_r+=(r[i].shape[band]-rs).powi(2);
        }
    }
    let corr=ab/(aa*bb).sqrt().max(1.);
    spectral_c>0.14&&spectral_r>0.14&&aa>18.&&bb>18.&&corr>0.88
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn shifted_echo_vs_independent_near() {
        let mut r = vec![0f32; 8000];
        let mut seed = 12u32;
        for x in &mut r {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            *x = (seed >> 16) as i16 as f32 / 4.0;
        }
        let mut echo = vec![0f32; r.len()];
        for i in 752..r.len() {
            echo[i] = r[i - 752] * 0.22;
        }
        let mut co = RenderCoherence::default();
        for (a, b) in r.chunks(160).zip(echo.chunks(160)) {
            co.push(a, b);
        }
        assert!(co.score().unwrap().0 >= 0.95);
        co.clear();
        for (i, x) in echo.iter_mut().enumerate() {
            *x = 400. * (i as f32 * std::f32::consts::TAU * 135. / 16000.).sin();
        }
        for (a, b) in r.chunks(160).zip(echo.chunks(160)) {
            co.push(a, b);
        }
        assert!(co.score().unwrap().0 < 0.5);
    }

    #[test]
    fn loud_delayed_residual_is_vetoed_at_observed_aec_delay() {
        let modeled_delay_samples = 158 * 16; // AEC 144ms + ~14ms DSP
        let mut render=vec![0f32;8000];
        let mut seed=17u32;
        for r in &mut render {
            seed=seed.wrapping_mul(1664525).wrapping_add(1013904223);
            *r=(seed >> 16) as i16 as f32 / 4.;
        }
        for scale in [0.12,0.22,0.50] {
            let mut echo=vec![0f32;render.len()];
            for i in modeled_delay_samples..render.len() {
                echo[i]=render[i-modeled_delay_samples]*scale;
            }
            let mut c=RenderCoherence::default();
            for (r, e) in render.chunks(160).zip(echo.chunks(160)) { c.push(r,e); }
            assert!(c.likely_echo(144,14.),"strong delayed render residual scale={scale} must veto even if the core onset threshold is crossed");
            // Replace echo with independent voiced near-end signal. Strong echo
            // history alone must not veto an actual new speaker.
            for (i,e) in echo.iter_mut().enumerate() {
                *e=400.*(i as f32*std::f32::consts::TAU*135./16000.).sin();
            }
            c.clear();
            for (r,e) in render.chunks(160).zip(echo.chunks(160)) { c.push(r,e); }
            assert!(!c.likely_echo(144,14.));
        }
    }

    fn sounding_pair(frames:usize, pitch_seed:f32, shape_seed:f32, phase_distortion:bool)->Vec<f32> {
        let mut phase=0.;let mut out=Vec::with_capacity(frames);
        for i in 0..frames {
            let t=i as f32/16000.;
            // Vary pitch, formant balance and envelope on natural syllabic
            // timescales; no recorded voice is used in this fixture.
            let f=160.+32.*((t*std::f32::consts::TAU*7.1)+pitch_seed).sin()+15.*((t*std::f32::consts::TAU*12.7)+pitch_seed*0.7).sin();
            phase+=std::f32::consts::TAU*f/16000.;
            let env=(0.68+0.29*((t*std::f32::consts::TAU*9.3)+shape_seed).sin()).max(0.1);
            let formant=4.0+2.6*((t*std::f32::consts::TAU*8.4)+shape_seed).sin();
            let mut sample=0.;
            for k in 1..=8 {
                let a=0.15+(-0.15*(k as f32-formant).powi(2)).exp();
                let ph=if phase_distortion { [0.,-1.0566,-1.657,1.1802,0.4566,1.6937,0.7346,-1.3853,2.5831][k] } else {0.};
                sample+=a*(phase*k as f32+ph).sin();
            }
            out.push(sample*env*1000.);
        }
        out
    }

    #[test]
    fn weak_aec_spectral_trajectory_rejects_phase_distorted_echo_at_realistic_delays() {
        let n=16000;
        let render=sounding_pair(n,0.4,0.4,false);
        let changed=sounding_pair(n,0.4,0.4,true);
        let near=sounding_pair(n,3.8,3.8,true);
        let same_pitch_near=sounding_pair(n,0.4,3.8,true);
        // 164ms AEC + 14ms postfilter; 268ms is plausible with buffered
        // delivery but could not be represented in the prior 250ms ring.
        for delay in [168,178,218,268] {
            let lag=delay*16;
            let mut capture=vec![0.;n];
            let mut seed=39u32;
            for i in lag..n {
                seed=seed.wrapping_mul(1664525).wrapping_add(1013904223);
                capture[i]=changed[i-lag]*0.26+((seed>>25) as f32-64.)*0.7;
            }
            let mut c=RenderCoherence::default();
            for (r,e) in render.chunks(160).zip(capture.chunks(160)) {c.push(r,e);}
            assert!(c.likely_distorted_echo(164,14.),"distorted echo delay={delay}, waveform={:?}",c.score());
            // At the actual modeled 178ms as well as beyond the old 250ms
            // ring, phase distortion defeats the waveform-only threshold.
            // This is a separate positive echo signal, not a higher RMS gate.
            assert!(!c.likely_echo(164,14.),"fixture must defeat waveform-only check at delay={delay}");
            // Independent words against same far-end, including partially
            // mixed residual. Rejecting that near-end utterance is forbidden.
            for user in [&near,&same_pitch_near] {
                for mix in [0.,0.08] {
                    c.clear();
                    for i in lag..n {capture[i]=user[i]*0.18+changed[i-lag]*mix;}
                    for (r,e) in render.chunks(160).zip(capture.chunks(160)) {c.push(r,e);}
                    assert!(!c.likely_echo(164,14.)&&!c.likely_distorted_echo(164,14.),"distinct near-end rejected delay={delay} mix={mix}");
                }
            }
        }
    }

    #[test]
    fn weak_aec_spectral_trajectory_tolerates_small_delay_drift_and_reference_gap() {
        let n=16000;
        let render=sounding_pair(n,0.4,0.4,false);
        let changed=sounding_pair(n,0.4,0.4,true);
        let mut capture=vec![0.;n];
        for i in 3000..n {
            // Clock/processing uncertainty varies slowly by ±3ms.
            let drift=(48.*((i as f32/16000.)*std::f32::consts::TAU*1.1).sin()) as isize;
            let j=(i as isize-178*16-drift) as usize;
            capture[i]=changed[j]*0.26;
        }
        let mut c=RenderCoherence::default();
        for (r,e) in render.chunks(160).zip(capture.chunks(160)) {c.push(r,e);}
        assert!(c.likely_distorted_echo(164,14.));
        let zero=[0.;160];
        // Missing/paused render ticks still occupy time. The delayed echo of
        // earlier render remains identifiable rather than erasing history.
        for i in 0..5 {
            let start=n-178*16+i*160;
            let e=changed[start..start+160].iter().map(|x|x*0.26).collect::<Vec<_>>();
            c.push(&zero,&e);
        }
        assert!(c.likely_distorted_echo(164,14.));
        c.clear();
        for _ in 0..40 {c.push(&zero,&zero);}
        assert!(!c.likely_distorted_echo(164,14.));
    }

    #[test]
    fn distant_periodic_similarity_is_not_evidence_of_echo() {
        // Observed synthetic echo events: AEC delay 24, coherent peaks 47 and 131 ms.
        assert!(plausible_peak(0.858, 47., 24, 14.));
        assert!(plausible_peak(0.815, 131., 24, 14.));
        // Independent same-pitch talker: high correlation only at distant lag.
        assert!(!plausible_peak(0.839, 163., 28, 14.));
        assert!(!plausible_peak(0.830, 169.75, 28, 14.));
        assert!(!plausible_peak(0.47, 47., 24, 14.));
        assert!(!plausible_peak(0.9, 47., -1, 14.));
        let mut no_reference = RenderCoherence::default();
        assert!(!no_reference.likely_echo(24, 14.));
    }
}
