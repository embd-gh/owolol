//! Frequency sweeps with the built-in waveform generator, for testing piezo elements and how they
//! are mounted: the generator drives the piezo, both channels measure, and for each frequency the
//! amplitude and phase of the two signals are worked out from the waveforms.
//!
//! Two set-ups:
//! - Transfer: the reference channel on the generator output (the driven piezo), the other channel
//!   on a receiving piezo. The gain peaks where the assembly resonates.
//! - Impedance: a resistor between generator and piezo, the reference channel before the resistor
//!   and the other channel across the piezo. See [`SweepPoint::impedance`].

use crate::{
    consts::{GRID_DIV_SIZE, SAMPLES, SCREEN_BOTTOM, SCREEN_TOP, TIME_BASES, VERTICAL_SCALES},
    data::{
        head::{
            Channel, ChannelCoupling, ChannelDisplay, DataHeader, RunStatus, TriggerEdge,
            TriggerSweep,
        },
        units::{SamplingRate, Time, Voltage},
    },
    export::{raw_samples, seconds_per_sample, WEIRD_OFFSET},
    OscilloscopeCommand, SignalData,
};
use arrayvec::ArrayVec;
use std::{f64::consts::TAU, fmt::Write, time::Duration};

/// How many periods of the signal the time base is chosen for (it ends up between 2.5 and 6.5):
/// enough for a good fit, with plenty of screen columns per period.
const PERIODS_ON_SCREEN: f64 = 4.0;
/// Peak-to-peak size in grid divisions that auto-ranging aims for at most, and below which it zooms in.
const LARGEST_DIVS: f64 = 6.0;
const SMALLEST_DIVS: f64 = 1.6;
/// Below this peak-to-peak size the measurement is marked as uncertain.
/// The fit over 300 samples is good far below what the eye makes out: a tenth of a division.
const UNCERTAIN_DIVS: f64 = 0.1;
/// How often a point that came out uncertain is measured again.
const RETRIES: usize = 2;
const MAX_RANGING_ROUNDS: usize = 6;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SweepConfig {
    /// Hz
    pub start: f64,
    pub stop: f64,
    pub points: usize,
    /// logarithmic instead of linear spacing of the frequencies
    pub logarithmic: bool,
    /// amplitude of the sine, in volts as the generator takes it
    pub amplitude: f64,
    /// wait after setting each frequency, for the piezo to ring up
    pub settle: Duration,
    /// The channel on the generator's signal; the oscilloscope triggers on it. The other channel
    /// is the response.
    pub reference: Channel,
}

impl SweepConfig {
    /// The frequencies to measure, or what is wrong with the settings.
    pub fn frequencies(&self) -> Result<Vec<f64>, &'static str> {
        if !(self.start.is_finite() && self.stop.is_finite() && self.start > 0.0) {
            return Err("the start frequency must be above 0 Hz");
        }
        if self.stop <= self.start {
            return Err("the stop frequency must be above the start frequency");
        }
        if !(2..=2000).contains(&self.points) {
            return Err("the number of points must be between 2 and 2000");
        }
        if !(self.amplitude.is_finite() && self.amplitude > 0.0) {
            return Err("the amplitude must be above 0 V");
        }
        let last = (self.points - 1) as f64;
        Ok((0..self.points)
            .map(|i| {
                let fraction = i as f64 / last;
                if self.logarithmic {
                    self.start * (self.stop / self.start).powf(fraction)
                } else {
                    self.start + (self.stop - self.start) * fraction
                }
            })
            .collect())
    }

    pub fn response(&self) -> Channel {
        match self.reference {
            Channel::Ch1 => Channel::Ch2,
            Channel::Ch2 => Channel::Ch1,
        }
    }
}

/// Amplitude (volts, peak) and phase (radians) of a sine.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Phasor {
    pub amplitude: f64,
    pub phase: f64,
}

type Complex = (f64, f64);

fn divide((a, b): Complex, (c, d): Complex) -> Complex {
    let norm = c * c + d * d;
    ((a * c + b * d) / norm, (b * c - a * d) / norm)
}

impl Phasor {
    fn complex(self) -> Complex {
        (
            self.amplitude * self.phase.cos(),
            self.amplitude * self.phase.sin(),
        )
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SweepPoint {
    /// Hz
    pub frequency: f64,
    pub reference: Phasor,
    pub response: Phasor,
    /// A channel was still cut off at the screen edge, or very small, after auto-ranging: the
    /// values of this point are not to be trusted.
    pub uncertain: bool,
}

impl SweepPoint {
    /// Response amplitude relative to the reference.
    pub fn gain(&self) -> f64 {
        self.response.amplitude / self.reference.amplitude
    }

    pub fn gain_db(&self) -> f64 {
        20.0 * self.gain().log10()
    }

    /// Phase of the response relative to the reference, in degrees from -180 to 180.
    pub fn phase_deg(&self) -> f64 {
        let degrees = (self.response.phase - self.reference.phase).to_degrees();
        (degrees + 180.0).rem_euclid(360.0) - 180.0
    }

    /// Impedance of the piezo as `(ohms, degrees)`, for the set-up with a resistor of
    /// `series_resistor` ohms between generator and piezo, the reference channel before the
    /// resistor and the response channel across the piezo: Z = R * Vpiezo / (Vgenerator - Vpiezo).
    pub fn impedance(&self, series_resistor: f64) -> (f64, f64) {
        let (generator, piezo) = (self.reference.complex(), self.response.complex());
        let (re, im) = divide(piezo, (generator.0 - piezo.0, generator.1 - piezo.1));
        (series_resistor * re.hypot(im), im.atan2(re).to_degrees())
    }
}

/// Least-squares fit of `a*sin(wt) + b*cos(wt) + c` to samples taken `seconds_per_sample` apart,
/// for a known frequency: unlike a peak-to-peak measurement it ignores noise, offset and
/// harmonics, and it gives the phase.
pub fn fit_sine(samples: &[f64], seconds_per_sample: f64, frequency: f64) -> Phasor {
    let w = TAU * frequency * seconds_per_sample;
    // sums for the normal equations
    let (mut ss, mut cc, mut sc, mut s1, mut c1) = (0.0, 0.0, 0.0, 0.0, 0.0);
    let (mut ys, mut yc, mut y1) = (0.0, 0.0, 0.0);
    for (i, &y) in samples.iter().enumerate() {
        let (s, c) = (w * i as f64).sin_cos();
        ss += s * s;
        cc += c * c;
        sc += s * c;
        s1 += s;
        c1 += c;
        ys += y * s;
        yc += y * c;
        y1 += y;
    }
    let n = samples.len() as f64;
    // Cramer's rule for [[ss sc s1] [sc cc c1] [s1 c1 n]] * [a b c] = [ys yc y1]
    let determinant = ss * (cc * n - c1 * c1) - sc * (sc * n - c1 * s1) + s1 * (sc * c1 - cc * s1);
    if samples.is_empty() || determinant.abs() < 1e-9 {
        return Phasor::default();
    }
    let a = (ys * (cc * n - c1 * c1) - sc * (yc * n - c1 * y1) + s1 * (yc * c1 - cc * y1))
        / determinant;
    let b = (ss * (yc * n - c1 * y1) - ys * (sc * n - c1 * s1) + s1 * (sc * y1 - yc * s1))
        / determinant;
    Phasor {
        amplitude: a.hypot(b),
        // a*sin + b*cos = A*sin(wt + phase)
        phase: b.atan2(a),
    }
}

/// The time base that shows about [`PERIODS_ON_SCREEN`] periods of `frequency`.
pub fn time_base_for(frequency: f64) -> Time {
    let ideal = PERIODS_ON_SCREEN / (12.0 * frequency);
    *TIME_BASES
        .iter()
        .min_by(|a, b| {
            let distance = |t: &Time| (t.0 / ideal).ln().abs();
            distance(a).total_cmp(&distance(b))
        })
        .expect("there are time bases")
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum GeneratorSetting {
    /// a sine without offset, of this amplitude
    Sine {
        amplitude: f64,
    },
    /// Hz
    Frequency(f64),
    Output(bool),
}

/// What a sweep needs from an oscilloscope with generator: the real device, or a simulation.
#[allow(async_fn_in_trait)]
pub trait SweepDevice {
    type Error;

    async fn command(&mut self, cmd: OscilloscopeCommand) -> Result<(), Self::Error>;
    async fn generator(&mut self, setting: GeneratorSetting) -> Result<(), Self::Error>;
    /// whether the generator output is on
    async fn generator_output(&mut self) -> Result<bool, Self::Error>;
    /// the settings and the on-screen samples of both channels
    async fn acquire(&mut self) -> Result<SignalData, Self::Error>;
    async fn wait(&mut self, duration: Duration);
}

/// What the device thread reports about a sweep.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum SweepEvent {
    Point(SweepPoint),
    /// all points are measured, or the sweep was stopped
    Finished,
}

/// Runs a future that never has to wait, like everything on a [`SimulatedPiezo`], without an
/// async runtime.
pub fn run_now<T>(future: impl std::future::Future<Output = T>) -> T {
    let mut future = std::pin::pin!(future);
    let mut context = std::task::Context::from_waker(std::task::Waker::noop());
    match future.as_mut().poll(&mut context) {
        std::task::Poll::Ready(value) => value,
        std::task::Poll::Pending => panic!("this future was not supposed to wait"),
    }
}

/// A sweep in progress: [`Sweep::start`], then [`Sweep::step`] until it returns `None`, then
/// [`Sweep::finish`] (also to stop early).
pub struct Sweep {
    config: SweepConfig,
    frequencies: Vec<f64>,
    next: usize,
    time_base: Option<Time>,
    output_was_on: bool,
    /// per channel, the indexes into [`VERTICAL_SCALES`] that the device accepts, as far as known
    scale_limits: [(usize, usize); 2],
    /// per channel, the scale index that was asked for last
    requested_scale: [Option<usize>; 2],
}

impl Sweep {
    /// Sets generator, channels and trigger up. Invalid settings (see
    /// [`SweepConfig::frequencies`]) give a sweep without points.
    pub async fn start<D: SweepDevice>(
        device: &mut D,
        config: SweepConfig,
    ) -> Result<Self, D::Error> {
        use OscilloscopeCommand::*;

        let frequencies = config.frequencies().unwrap_or_default();
        let output_was_on = device.generator_output().await?;
        device
            .generator(GeneratorSetting::Sine {
                amplitude: config.amplitude,
            })
            .await?;
        if let Some(&first) = frequencies.first() {
            device.generator(GeneratorSetting::Frequency(first)).await?;
        }
        device.generator(GeneratorSetting::Output(true)).await?;

        for channel in [Channel::Ch1, Channel::Ch2] {
            device
                .command(SetChannelDisplay(channel, ChannelDisplay::On))
                .await?;
            // centered, so that the trigger level of 0 V stays on the screen at every scale
            device.command(SetChannelVOffset(channel, 0.0)).await?;
            // Without the DC part of a signal: with it, the signal leaves the screen at the
            // small scales it needs, and the trigger at 0 V may never see a crossing.
            device
                .command(SetChannelCoupling(channel, ChannelCoupling::Ac))
                .await?;
        }
        // Every acquisition starts at a rising zero crossing of the reference. That makes the
        // phases of the two channels comparable although they are read one after the other.
        device.command(SetTriggerSource(config.reference)).await?;
        device.command(SetTriggerEdge(TriggerEdge::Rising)).await?;
        device.command(SetTriggerSweep(TriggerSweep::Auto)).await?;
        device.command(SetTriggerLevel(Voltage(0.0))).await?;
        device.command(SetHorizontalOffset(0.0)).await?;
        // After these changes the oscilloscope sends blank or old waveforms for a second or two
        // (seen on a HDS272S: the first two points of every sweep were lost).
        device.wait(Duration::from_secs(2)).await;

        Ok(Self {
            config,
            frequencies,
            next: 0,
            time_base: None,
            output_was_on,
            scale_limits: [(0, VERTICAL_SCALES.len() - 1); 2],
            requested_scale: [None; 2],
        })
    }

    /// `(points measured, points in total)`
    pub fn progress(&self) -> (usize, usize) {
        (self.next, self.frequencies.len())
    }

    /// Measures the next frequency. Also returns the waveforms it was measured from, to show.
    pub async fn step<D: SweepDevice>(
        &mut self,
        device: &mut D,
    ) -> Result<Option<(SweepPoint, SignalData)>, D::Error> {
        let Some(&frequency) = self.frequencies.get(self.next) else {
            return Ok(None);
        };
        device
            .generator(GeneratorSetting::Frequency(frequency))
            .await?;
        let time_base = time_base_for(frequency);
        if self.time_base != Some(time_base) {
            device
                .command(OscilloscopeCommand::SetTimeScale(time_base))
                .await?;
            self.time_base = Some(time_base);
        }
        device.wait(self.config.settle).await;

        let uncertain = |measured: &[Option<Measured>; 2]| {
            measured
                .iter()
                .any(|m| m.is_none_or(|m| m.clipped || m.divisions < UNCERTAIN_DIVS))
        };
        let mut round = 0;
        let mut retries = 0;
        // per channel, the smallest scale that did not cut the signal off at this frequency
        let mut fits_from = [0; 2];
        let (signal, measured) = loop {
            round += 1;
            let signal = device.acquire().await?;
            let measured = [Channel::Ch1, Channel::Ch2].map(|ch| measure(&signal, ch, frequency));

            let mut changed = false;
            for (ch, channel) in [Channel::Ch1, Channel::Ch2].into_iter().enumerate() {
                let Some(measured) = &measured[ch] else {
                    continue;
                };
                self.note_refusal(ch, measured.scale_index);
                let (lowest, highest) = self.scale_limits[ch];
                if measured.clipped {
                    // Don't come back to this scale. Otherwise a signal that is small as a sine
                    // but cut off anyway (a DC part, spikes) is zoomed in and out for ever.
                    fits_from[ch] = (measured.scale_index + 1).min(highest);
                }
                let wanted = measured
                    .wanted_scale()
                    .clamp(lowest.max(fits_from[ch]), highest);
                if wanted != measured.scale_index && round < MAX_RANGING_ROUNDS {
                    let volts = VERTICAL_SCALES[wanted].0 * measured.probe;
                    device
                        .command(OscilloscopeCommand::SetChannelVScale(
                            channel,
                            Voltage(volts),
                        ))
                        .await?;
                    self.requested_scale[ch] = Some(wanted);
                    changed = true;
                }
            }
            if !changed {
                // a waveform from before a change, or one taken while the trigger lost its grip:
                // look again before giving up on the point
                if uncertain(&measured) && retries < RETRIES {
                    retries += 1;
                    device.wait(Duration::from_millis(300)).await;
                    continue;
                }
                break (signal, measured);
            }
            // The first waveform after a change of range is still one from before it (seen on a
            // HDS272S: new scale reported, old samples), which would be judged at the wrong scale.
            device.wait(Duration::from_millis(150)).await;
            device.acquire().await?;
        };

        let phasor = |channel: Channel| measured[channel as usize].map(|m| m.phasor);
        let point = SweepPoint {
            frequency,
            reference: phasor(self.config.reference).unwrap_or_default(),
            response: phasor(self.config.response()).unwrap_or_default(),
            uncertain: uncertain(&measured),
        };
        self.next += 1;
        Ok(Some((point, signal)))
    }

    /// The device may not have all scales (a HDS272S stops one short of the largest). When a
    /// requested scale did not take effect, don't ask for it again.
    fn note_refusal(&mut self, ch: usize, actual: usize) {
        if let Some(requested) = self.requested_scale[ch].take() {
            let (lowest, highest) = &mut self.scale_limits[ch];
            if requested > actual {
                *highest = actual;
            } else if requested < actual {
                *lowest = actual;
            }
        }
    }

    /// Puts the generator output back to how it was. Also for stopping before the last point.
    pub async fn finish<D: SweepDevice>(self, device: &mut D) -> Result<(), D::Error> {
        device
            .generator(GeneratorSetting::Output(self.output_was_on))
            .await
    }
}

/// One channel of one acquisition.
#[derive(Clone, Copy)]
struct Measured {
    phasor: Phasor,
    /// peak-to-peak size on the screen, in grid divisions
    divisions: f64,
    clipped: bool,
    /// index into [`VERTICAL_SCALES`]
    scale_index: usize,
    probe: f64,
}

impl Measured {
    /// The scale that shows the signal as large as possible without cutting it off.
    fn wanted_scale(&self) -> usize {
        let last = VERTICAL_SCALES.len() - 1;
        if self.clipped {
            // how large the signal really is cannot be told: take a big step
            (self.scale_index + 2).min(last)
        } else if self.divisions < SMALLEST_DIVS {
            // the smallest scale on which it still fits
            let volts_per_div = VERTICAL_SCALES[self.scale_index].0 * self.divisions / LARGEST_DIVS;
            VERTICAL_SCALES
                .iter()
                .position(|scale| scale.0 >= volts_per_div)
                .unwrap_or(last)
        } else {
            self.scale_index
        }
    }
}

fn measure(signal: &SignalData, channel: Channel, frequency: f64) -> Option<Measured> {
    let data = match channel {
        Channel::Ch1 => signal.ch0_data.as_ref(),
        Channel::Ch2 => signal.ch1_data.as_ref(),
    }?;
    let info = signal.header.channel(channel);
    let volts_per_unit = info.scale_per_unit();
    let volts: Vec<f64> = raw_samples(data)
        .into_iter()
        .map(|y| (y - info.offset as f64) * volts_per_unit)
        .collect();
    // two values per screen column are averaged, so the samples are a column apart either way
    let phasor = fit_sine(&volts, seconds_per_sample(&signal.header), frequency);
    let scale_index = VERTICAL_SCALES
        .iter()
        .enumerate()
        .min_by(|(_, a), (_, b)| {
            let distance = |scale: &Voltage| (scale.0 / info.scale.0).ln().abs();
            distance(a).total_cmp(&distance(b))
        })
        .map_or(0, |(index, _)| index);
    Some(Measured {
        phasor,
        divisions: 2.0 * phasor.amplitude / volts_per_unit / GRID_DIV_SIZE,
        clipped: data
            .iter()
            .any(|&v| v as i8 as f64 >= SCREEN_TOP || v as i8 as f64 <= SCREEN_BOTTOM),
        scale_index,
        probe: info.probe.0 as f64,
    })
}

// --- results -----------------------------------------------------------------------------------

/// The frequency with the highest gain.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Resonance {
    pub frequency: f64,
    pub gain_db: f64,
    /// Quality factor: the frequency over the width of the peak 3 dB below its top. `None` if
    /// the sweep does not reach 3 dB down on both sides.
    pub q: Option<f64>,
}

/// The highest point of the gain curve and how sharp it is. Uncertain points are left out.
pub fn resonance(points: &[SweepPoint]) -> Option<Resonance> {
    let points: Vec<&SweepPoint> = points
        .iter()
        .filter(|p| !p.uncertain && p.gain().is_finite() && p.gain() > 0.0)
        .collect();
    let peak = (0..points.len()).max_by(|&a, &b| points[a].gain().total_cmp(&points[b].gain()))?;
    let top = points[peak].gain_db();

    // where the curve crosses 3 dB below the top, going outward from the peak
    let crossing = |outward: &mut dyn Iterator<Item = usize>| {
        let mut inner = peak;
        for outer in outward {
            let (a, b) = (points[inner], points[outer]);
            if b.gain_db() <= top - 3.0 {
                let fraction = (a.gain_db() - (top - 3.0)) / (a.gain_db() - b.gain_db());
                return Some(a.frequency + (b.frequency - a.frequency) * fraction);
            }
            inner = outer;
        }
        None
    };
    let below = crossing(&mut (0..peak).rev());
    let above = crossing(&mut (peak + 1..points.len()));
    Some(Resonance {
        frequency: points[peak].frequency,
        gain_db: top,
        q: below
            .zip(above)
            .map(|(below, above)| points[peak].frequency / (above - below)),
    })
}

/// Resonance and anti-resonance of a piezo from an impedance sweep.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ImpedanceSummary {
    /// `(Hz, ohms)` where the impedance is lowest: the series resonance
    pub resonance: (f64, f64),
    /// `(Hz, ohms)` where it is highest: the parallel (anti-) resonance
    pub antiresonance: (f64, f64),
    /// Effective electromechanical coupling factor, `sqrt(1 - (fr/fa)^2)`. It drops when a
    /// piezo is clamped or badly bonded. `None` if the anti-resonance is not above the resonance.
    pub coupling: Option<f64>,
}

/// See [`SweepPoint::impedance`] for the set-up. Uncertain points are left out.
pub fn impedance_summary(points: &[SweepPoint], series_resistor: f64) -> Option<ImpedanceSummary> {
    let impedances: Vec<(f64, f64)> = points
        .iter()
        .filter(|p| !p.uncertain)
        .map(|p| (p.frequency, p.impedance(series_resistor).0))
        .filter(|(_, ohms)| ohms.is_finite())
        .collect();
    let resonance = *impedances.iter().min_by(|a, b| a.1.total_cmp(&b.1))?;
    let antiresonance = *impedances.iter().max_by(|a, b| a.1.total_cmp(&b.1))?;
    Some(ImpedanceSummary {
        resonance,
        antiresonance,
        coupling: (antiresonance.0 > resonance.0)
            .then(|| (1.0 - (resonance.0 / antiresonance.0).powi(2)).sqrt()),
    })
}

/// The usual electrical model of a piezo around one resonance (Butterworth-Van Dyke): the
/// capacitance of the element, `c0`, in parallel with a series branch `r1`, `l1`, `c1` that
/// stands for the mechanical resonance. This is what a driver, a matching network or a receiver
/// has to be designed for.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct EquivalentCircuit {
    /// farads
    pub c0: f64,
    /// ohms: the impedance left at resonance, where the losses (and the load on the piezo) show
    pub r1: f64,
    /// henries
    pub l1: f64,
    /// farads
    pub c1: f64,
    /// mechanical quality factor
    pub q: f64,
}

/// Works the equivalent circuit out from an impedance sweep that covers the resonance and the
/// anti-resonance and starts at least a little below the resonance. It is as good as the sweep is
/// fine: the two frequencies are taken from its points.
pub fn equivalent_circuit(
    points: &[SweepPoint],
    series_resistor: f64,
) -> Option<EquivalentCircuit> {
    let summary = impedance_summary(points, series_resistor)?;
    let ((fr, r1), (fa, _)) = (summary.resonance, summary.antiresonance);
    // the lowest frequency of the sweep, where the piezo is closest to a plain capacitor
    let lowest = points
        .iter()
        .filter(|p| !p.uncertain)
        .min_by(|a, b| a.frequency.total_cmp(&b.frequency))?;
    let f = lowest.frequency;
    if !(fa > fr && f < 0.95 * fr) {
        return None;
    }
    // Without losses, |Z| = 1 / (w * (C0 + C1)) * (1 - f²/fr²) / (1 - f²/fa²): the capacitance at
    // low frequencies, corrected for how close the resonance already is.
    let (ohms, _) = lowest.impedance(series_resistor);
    let total = (1.0 - (f / fr).powi(2)) / (1.0 - (f / fa).powi(2)) / (TAU * f * ohms);
    // fa²/fr² = 1 + C1/C0
    let c0 = total / (fa / fr).powi(2);
    let c1 = total - c0;
    let l1 = 1.0 / ((TAU * fr).powi(2) * c1);
    let circuit = EquivalentCircuit {
        c0,
        r1,
        l1,
        c1,
        q: TAU * fr * l1 / r1,
    };
    [c0, r1, l1, c1, circuit.q]
        .iter()
        .all(|v| v.is_finite() && *v > 0.0)
        .then_some(circuit)
}

/// One row per point. With a series resistor the impedance columns are added.
pub fn csv(points: &[SweepPoint], series_resistor: Option<f64>) -> String {
    let mut out = String::from("frequency_hz,reference_v,response_v,gain_db,phase_deg");
    if series_resistor.is_some() {
        out.push_str(",impedance_ohm,impedance_phase_deg");
    }
    out.push_str(",uncertain\n");
    for point in points {
        let _ = write!(
            out,
            "{},{:e},{:e},{:.3},{:.2}",
            point.frequency,
            point.reference.amplitude,
            point.response.amplitude,
            point.gain_db(),
            point.phase_deg()
        );
        if let Some(resistor) = series_resistor {
            let (ohms, degrees) = point.impedance(resistor);
            let _ = write!(out, ",{ohms:e},{degrees:.2}");
        }
        let _ = writeln!(out, ",{}", point.uncertain as u8);
    }
    out
}

// --- simulation --------------------------------------------------------------------------------

/// A simulated oscilloscope with a piezo on it, for the demo mode and the tests: the generator
/// drives the piezo through a 1 kOhm resistor, the reference channel is on the generator and the
/// other one across the piezo. The piezo is the usual equivalent circuit, a capacitor in parallel
/// with a series resonant branch, with its resonance at 40 kHz and its anti-resonance near 42 kHz.
pub struct SimulatedPiezo {
    pub head: DataHeader,
    reference: Channel,
    frequency: f64,
    amplitude: f64,
    output: bool,
    noise: u32,
    /// volts of DC on each channel, seen with DC coupling only
    pub dc: [f64; 2],
}

impl SimulatedPiezo {
    pub const SERIES_RESISTOR: f64 = 1000.0;
    pub const RESONANCE: f64 = 40e3;
    const C0: f64 = 2e-9;
    const C1: f64 = 0.2e-9;
    const R1: f64 = 50.0;

    pub fn new(reference: Channel) -> Self {
        let mut head = DataHeader::default();
        head.time_base.scale = Time(1e-3);
        for channel in &mut head.channels {
            channel.scale = Voltage(0.1);
        }
        head.run_status = RunStatus::Triggering;
        Self {
            head,
            reference,
            frequency: 1e3,
            amplitude: 1.0,
            output: false,
            noise: 1,
            dc: [0.0; 2],
        }
    }

    /// Impedance of the piezo at `frequency`, as a complex number in ohms.
    pub fn impedance(frequency: f64) -> (f64, f64) {
        let w = TAU * frequency;
        let l1 = 1.0 / ((TAU * Self::RESONANCE).powi(2) * Self::C1);
        let branch = (Self::R1, w * l1 - 1.0 / (w * Self::C1));
        let capacitor = (0.0, -1.0 / (w * Self::C0));
        // the two in parallel: product over sum
        let product = (
            branch.0 * capacitor.0 - branch.1 * capacitor.1,
            branch.0 * capacitor.1 + branch.1 * capacitor.0,
        );
        divide(product, (branch.0 + capacitor.0, branch.1 + capacitor.1))
    }

    fn samples(&mut self, channel: Channel) -> ArrayVec<u8, 1024> {
        let info = *self.head.channel(channel);
        // the voltage across the piezo relative to the generator: Z / (R + Z)
        let (gain, phase) = if channel == self.reference {
            (1.0, 0.0)
        } else {
            let z = Self::impedance(self.frequency);
            let (re, im) = divide(z, (Self::SERIES_RESISTOR + z.0, z.1));
            (re.hypot(im), im.atan2(re))
        };
        let amplitude = if self.output {
            self.amplitude * gain
        } else {
            0.0
        };
        let dt = seconds_per_sample(&self.head);
        (0..SAMPLES)
            .map(|i| {
                self.noise = self.noise.wrapping_mul(1664525).wrapping_add(1013904223);
                let noise = (self.noise >> 8) as f64 / (1 << 24) as f64 - 0.5;
                // triggered: the reference crosses zero, rising, where the trigger point is
                let t = (i as f64 - WEIRD_OFFSET + self.head.time_base.h_offset as f64) * dt;
                let dc = match info.coupling {
                    ChannelCoupling::Dc => self.dc[channel as usize],
                    _ => 0.0,
                };
                let volts = dc + amplitude * (TAU * self.frequency * t + phase).sin();
                let units = volts / info.scale_per_unit() + info.offset as f64 + noise;
                units.round().clamp(SCREEN_BOTTOM, SCREEN_TOP) as i8 as u8
            })
            .collect()
    }
}

impl SweepDevice for SimulatedPiezo {
    type Error = std::convert::Infallible;

    async fn command(&mut self, cmd: OscilloscopeCommand) -> Result<(), Self::Error> {
        // like a HDS272S, it does not have the largest scale
        let largest = VERTICAL_SCALES[VERTICAL_SCALES.len() - 2].0;
        match cmd {
            OscilloscopeCommand::SetChannelVScale(channel, volts)
                if volts.0 / self.head.channel(channel).probe.0 as f64 > largest * 1.01 => {}
            _ => cmd.apply_to(&mut self.head),
        }
        Ok(())
    }

    async fn generator(&mut self, setting: GeneratorSetting) -> Result<(), Self::Error> {
        match setting {
            GeneratorSetting::Sine { amplitude } => self.amplitude = amplitude,
            GeneratorSetting::Frequency(frequency) => self.frequency = frequency,
            GeneratorSetting::Output(on) => self.output = on,
        }
        Ok(())
    }

    async fn generator_output(&mut self) -> Result<bool, Self::Error> {
        Ok(self.output)
    }

    async fn acquire(&mut self) -> Result<SignalData, Self::Error> {
        self.head.sample.sampling_rate = SamplingRate(GRID_DIV_SIZE / self.head.time_base.scale.0);
        Ok(SignalData {
            header: self.head,
            ch0_data: Some(self.samples(Channel::Ch1)),
            ch1_data: Some(self.samples(Channel::Ch2)),
        })
    }

    async fn wait(&mut self, _: Duration) {}
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config() -> SweepConfig {
        SweepConfig {
            start: 30e3,
            stop: 50e3,
            points: 201,
            logarithmic: false,
            amplitude: 2.0,
            settle: Duration::from_millis(100),
            reference: Channel::Ch1,
        }
    }

    #[test]
    fn frequencies_are_spaced_as_asked_and_bad_settings_are_named() {
        let mut config = SweepConfig {
            start: 100.0,
            stop: 10_000.0,
            points: 3,
            ..config()
        };
        assert_eq!(config.frequencies().unwrap(), [100.0, 5050.0, 10_000.0]);
        config.logarithmic = true;
        let log = config.frequencies().unwrap();
        assert!((log[1] - 1000.0).abs() < 1e-6 && log[2] == 10_000.0);

        assert!(SweepConfig {
            stop: 50.0,
            ..config
        }
        .frequencies()
        .is_err());
        assert!(SweepConfig {
            start: 0.0,
            ..config
        }
        .frequencies()
        .is_err());
        assert!(SweepConfig {
            points: 1,
            ..config
        }
        .frequencies()
        .is_err());
        assert!(SweepConfig {
            amplitude: f64::NAN,
            ..config
        }
        .frequencies()
        .is_err());
    }

    #[test]
    fn sine_fit_finds_amplitude_and_phase_despite_offset_and_noise() {
        let (frequency, dt) = (40e3, 1e-6);
        let samples: Vec<f64> = (0..300)
            .map(|i| {
                let noise = ((i * 37) % 11) as f64 / 11.0 - 0.5;
                0.25 + 1.5 * (TAU * frequency * dt * i as f64 + 0.7).sin() + 0.05 * noise
            })
            .collect();
        let fit = fit_sine(&samples, dt, frequency);
        assert!((fit.amplitude - 1.5).abs() < 0.01, "{fit:?}");
        assert!((fit.phase - 0.7).abs() < 0.01, "{fit:?}");
        assert_eq!(fit_sine(&[], dt, frequency), Phasor::default());
    }

    #[test]
    fn time_base_shows_a_few_periods() {
        for frequency in [10.0, 1e3, 40e3, 1e6, 20e6] {
            let periods = time_base_for(frequency).0 * 12.0 * frequency;
            assert!(
                (2.5..=6.5).contains(&periods),
                "{frequency} Hz: {periods} periods"
            );
        }
    }

    #[test]
    fn gain_phase_and_impedance_of_a_point() {
        // across the piezo half the generator voltage, in phase: the piezo equals the resistor
        let point = SweepPoint {
            frequency: 1e3,
            reference: Phasor {
                amplitude: 2.0,
                phase: 0.3,
            },
            response: Phasor {
                amplitude: 1.0,
                phase: 0.3,
            },
            uncertain: false,
        };
        assert!((point.gain_db() + 6.02).abs() < 0.01);
        assert!(point.phase_deg().abs() < 1e-9);
        let (ohms, degrees) = point.impedance(1000.0);
        assert!((ohms - 1000.0).abs() < 1e-6 && degrees.abs() < 1e-6);

        // phases wrap around
        let point = SweepPoint {
            reference: Phasor {
                amplitude: 1.0,
                phase: 3.0,
            },
            response: Phasor {
                amplitude: 1.0,
                phase: -3.0,
            },
            ..point
        };
        assert!((point.phase_deg() - (-6.0f64).to_degrees() - 360.0).abs() < 1e-9);
    }

    /// The impedance of a point against the model of the simulated piezo. Far above the series
    /// resistor the two voltages are nearly equal and their small difference decides, so the
    /// tolerance grows with the impedance: 3% plus 0.4% for each multiple of the resistor.
    fn assert_impedance_fits(point: &SweepPoint) {
        let z = SimulatedPiezo::impedance(point.frequency);
        let expected = z.0.hypot(z.1);
        let (ohms, _) = point.impedance(SimulatedPiezo::SERIES_RESISTOR);
        let tolerance = 0.03 + 0.004 * expected / SimulatedPiezo::SERIES_RESISTOR;
        assert!(
            (ohms / expected - 1.0).abs() < tolerance,
            "{} Hz: {ohms} ohms, expected {expected} within {tolerance}",
            point.frequency
        );
    }

    /// Runs a whole sweep on the simulated piezo.
    fn run(config: SweepConfig) -> (Vec<SweepPoint>, SimulatedPiezo) {
        let mut device = SimulatedPiezo::new(config.reference);
        let mut points = Vec::new();
        run_now(async {
            let mut sweep = Sweep::start(&mut device, config).await.unwrap();
            while let Some((point, _)) = sweep.step(&mut device).await.unwrap() {
                points.push(point);
            }
            assert_eq!(sweep.progress(), (points.len(), points.len()));
            sweep.finish(&mut device).await.unwrap();
        });
        (points, device)
    }

    #[test]
    fn sweep_finds_resonance_and_antiresonance_of_the_simulated_piezo() {
        let (points, device) = run(config());
        assert_eq!(points.len(), 201);
        assert!(!device.output, "the generator output is back off");
        let uncertain = points.iter().filter(|p| p.uncertain).count();
        assert_eq!(uncertain, 0, "auto-ranging keeps every point measurable");

        // each point is close to what the model says
        for point in &points {
            assert_impedance_fits(point);
        }

        let summary = impedance_summary(&points, SimulatedPiezo::SERIES_RESISTOR).unwrap();
        assert!((summary.resonance.0 - 40e3).abs() <= 200.0, "{summary:?}");
        // fa = fr * sqrt(1 + C1/C0) = 41.95 kHz, so k = sqrt(1 - (fr/fa)^2) = 0.30
        assert!(
            (summary.antiresonance.0 - 41.95e3).abs() <= 200.0,
            "{summary:?}"
        );
        assert!(
            (summary.coupling.unwrap() - 0.30).abs() < 0.02,
            "{summary:?}"
        );
        // at resonance the piezo is its 50 ohm loss resistance
        assert!((summary.resonance.1 - 50.0).abs() < 10.0, "{summary:?}");

        // the model behind the simulation: C0 = 2 nF, C1 = 0.2 nF, R1 = 50 ohms,
        // L1 = 1 / ((2 pi 40 kHz)² C1) = 79 mH, Q = 398
        let circuit = equivalent_circuit(&points, SimulatedPiezo::SERIES_RESISTOR).unwrap();
        let close = |value: f64, expected: f64, tolerance: f64| {
            assert!((value / expected - 1.0).abs() < tolerance, "{circuit:?}");
        };
        close(circuit.c0, 2e-9, 0.1);
        close(circuit.c1, 0.2e-9, 0.15);
        close(circuit.l1, 79.2e-3, 0.15);
        close(circuit.r1, 50.0, 0.2);
        close(circuit.q, 398.0, 0.3);

        // a sweep that starts at the resonance cannot tell the capacitance
        let late: Vec<SweepPoint> = points
            .iter()
            .filter(|p| p.frequency >= 39e3)
            .copied()
            .collect();
        assert_eq!(
            equivalent_circuit(&late, SimulatedPiezo::SERIES_RESISTOR),
            None
        );
    }

    /// A device that, like the real one, sends a blank waveform now and then.
    struct Flaky {
        piezo: SimulatedPiezo,
        acquisitions: usize,
        /// whether it sends blank waveforms
        blanks: bool,
        /// whether it stays DC coupled whatever is asked
        ignores_coupling: bool,
    }

    impl SweepDevice for Flaky {
        type Error = std::convert::Infallible;

        async fn command(&mut self, cmd: OscilloscopeCommand) -> Result<(), Self::Error> {
            match cmd {
                OscilloscopeCommand::SetChannelCoupling(..) if self.ignores_coupling => Ok(()),
                _ => self.piezo.command(cmd).await,
            }
        }
        async fn generator(&mut self, setting: GeneratorSetting) -> Result<(), Self::Error> {
            self.piezo.generator(setting).await
        }
        async fn generator_output(&mut self) -> Result<bool, Self::Error> {
            self.piezo.generator_output().await
        }
        async fn acquire(&mut self) -> Result<SignalData, Self::Error> {
            let mut signal = self.piezo.acquire().await?;
            self.acquisitions += 1;
            if self.blanks && self.acquisitions % 7 < 2 {
                for data in [&mut signal.ch0_data, &mut signal.ch1_data] {
                    data.as_mut().unwrap().fill(0);
                }
            }
            Ok(signal)
        }
        async fn wait(&mut self, _: Duration) {}
    }

    #[test]
    fn a_blank_waveform_is_measured_again_instead_of_spoiling_the_point() {
        let config = SweepConfig {
            points: 41,
            ..config()
        };
        let mut device = Flaky {
            piezo: SimulatedPiezo::new(config.reference),
            acquisitions: 0,
            blanks: true,
            ignores_coupling: false,
        };
        let points = run_now(async {
            let mut points = Vec::new();
            let mut sweep = Sweep::start(&mut device, config).await.unwrap();
            while let Some((point, _)) = sweep.step(&mut device).await.unwrap() {
                points.push(point);
            }
            points
        });
        assert_eq!(points.len(), 41);
        assert_eq!(points.iter().filter(|p| p.uncertain).count(), 0);
        let summary = impedance_summary(&points, SimulatedPiezo::SERIES_RESISTOR).unwrap();
        assert!((summary.resonance.0 - 40e3).abs() <= 500.0, "{summary:?}");
    }

    #[test]
    fn a_dc_part_does_not_keep_the_ranging_hunting() {
        let config = SweepConfig {
            points: 21,
            amplitude: 0.3,
            ..config()
        };
        // 150 mV of DC under a sine of 150 mV and less: cut off at the scales the sine alone
        // would get, as seen on the real device with a piezo on the generator
        for ignores_coupling in [false, true] {
            let mut piezo = SimulatedPiezo::new(config.reference);
            piezo.dc = [0.15, 0.15];
            let mut device = Flaky {
                piezo,
                acquisitions: 0,
                blanks: false,
                ignores_coupling,
            };
            let points = run_now(async {
                let mut points = Vec::new();
                let mut sweep = Sweep::start(&mut device, config).await.unwrap();
                while let Some((point, _)) = sweep.step(&mut device).await.unwrap() {
                    points.push(point);
                }
                points
            });
            let uncertain = points.iter().filter(|p| p.uncertain).count();
            assert_eq!(uncertain, 0, "ignores coupling: {ignores_coupling}");
            // it settles on a scale instead of trying until the rounds run out
            assert!(
                device.acquisitions <= 4 * points.len(),
                "{} acquisitions for {} points, ignores coupling: {ignores_coupling}",
                device.acquisitions,
                points.len()
            );
            for point in &points {
                assert_impedance_fits(point);
            }
        }
    }

    #[test]
    fn sweep_works_with_the_channels_swapped_and_logarithmic_spacing() {
        let (points, _) = run(SweepConfig {
            reference: Channel::Ch2,
            logarithmic: true,
            points: 101,
            ..config()
        });
        let summary = impedance_summary(&points, SimulatedPiezo::SERIES_RESISTOR).unwrap();
        assert!((summary.resonance.0 - 40e3).abs() <= 400.0, "{summary:?}");
    }

    #[test]
    fn resonance_and_q_of_a_gain_curve() {
        // a resonator with Q = 20 at 1 kHz
        let points: Vec<SweepPoint> = (0..401)
            .map(|i| {
                let frequency = 800.0 + i as f64;
                let detuning: f64 = 20.0 * (frequency / 1000.0 - 1000.0 / frequency);
                SweepPoint {
                    frequency,
                    reference: Phasor {
                        amplitude: 1.0,
                        phase: 0.0,
                    },
                    response: Phasor {
                        amplitude: 1.0 / (1.0 + detuning * detuning).sqrt(),
                        phase: 0.0,
                    },
                    uncertain: false,
                }
            })
            .collect();
        let found = resonance(&points).unwrap();
        assert_eq!(found.frequency, 1000.0);
        assert!(found.gain_db.abs() < 1e-9);
        assert!((found.q.unwrap() - 20.0).abs() < 0.3, "{found:?}");

        // a sweep that does not reach 3 dB down on both sides has no Q
        assert_eq!(resonance(&points[190..211]).unwrap().q, None);
        assert_eq!(resonance(&[]), None);
    }

    #[test]
    fn csv_has_impedance_columns_only_with_a_series_resistor() {
        let point = SweepPoint {
            frequency: 40e3,
            reference: Phasor {
                amplitude: 2.0,
                phase: 0.0,
            },
            response: Phasor {
                amplitude: 1.0,
                phase: 0.0,
            },
            uncertain: true,
        };
        let plain = csv(&[point], None);
        assert_eq!(
            plain,
            "frequency_hz,reference_v,response_v,gain_db,phase_deg,uncertain\n40000,2e0,1e0,-6.021,0.00,1\n"
        );
        let with_resistor = csv(&[point], Some(1000.0));
        assert!(with_resistor.starts_with("frequency_hz,reference_v,response_v,gain_db,phase_deg,impedance_ohm,impedance_phase_deg,uncertain\n"));
        assert!(with_resistor.ends_with(",1e3,0.00,1\n"), "{with_resistor}");
    }
}
