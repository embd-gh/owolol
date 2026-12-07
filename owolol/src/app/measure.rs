//! Measurements worked out from the on-screen samples: quicker than asking the oscilloscope,
//! which takes one query per value, and with a few it does not have (RMS, duty cycle, phase).
//! Also the two piezo pulse measurements: how a resonance rings down, and when a pulse arrives.

use owowon::data::units::{Frequency, Time, Voltage};

/// Where `values` rise through `level`, in samples (with fractions). A crossing only counts
/// after the signal was `hysteresis` below the level, so noise around it is not counted.
pub fn rising_crossings(values: &[f64], level: f64, hysteresis: f64) -> Vec<f64> {
    let mut crossings = Vec::new();
    let mut armed = false;
    for (i, pair) in values.windows(2).enumerate() {
        let (a, b) = (pair[0], pair[1]);
        armed |= a < level - hysteresis;
        if armed && a < level && b >= level {
            crossings.push(i as f64 + (level - a) / (b - a));
            armed = false;
        }
    }
    crossings
}

/// What can be said about one channel's waveform. Times are in seconds, levels in volts.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Reading {
    pub max: f64,
    pub min: f64,
    pub mean: f64,
    pub rms: f64,
    /// `None` without two rising edges on the screen
    pub frequency: Option<f64>,
    /// fraction of a period that the signal is above the middle
    pub duty: Option<f64>,
    /// 10 % to 90 % of the first rising edge
    pub rise_time: Option<f64>,
    /// the first rising edge, in seconds from the left of the screen
    pub first_edge: Option<f64>,
}

/// `volts`: one value per screen column; `extremes`: the highest and lowest voltage in the
/// columns (a HDS272S sends both per column). Mean and RMS are taken over whole periods where
/// there are any, so that they do not depend on what part of a period is cut off at the edges.
/// A signal that swings less than `smallest_swing` volts is taken for noise: no timing.
pub fn measure(
    volts: &[f64],
    (max, min): (f64, f64),
    seconds_per_sample: f64,
    smallest_swing: f64,
) -> Option<Reading> {
    if volts.len() < 2 {
        return None;
    }
    let (low, high) = volts.iter().fold((f64::MAX, f64::MIN), |(low, high), &v| {
        (low.min(v), high.max(v))
    });
    let (middle, swing) = ((low + high) / 2.0, high - low);
    let edges = if swing >= smallest_swing {
        rising_crossings(volts, middle, swing * 0.1)
    } else {
        Vec::new()
    };

    let whole_periods = match (edges.first(), edges.last()) {
        (Some(&first), Some(&last)) if last > first => {
            Some((first.ceil() as usize, last.floor() as usize, last - first))
        }
        _ => None,
    };
    let span = match whole_periods {
        Some((from, to, _)) if to > from => &volts[from..to],
        _ => volts,
    };
    let mean = span.iter().sum::<f64>() / span.len() as f64;
    let rms = (span.iter().map(|v| v * v).sum::<f64>() / span.len() as f64).sqrt();

    let rise_time = edges.first().and_then(|&edge| {
        let edge = edge as usize;
        let (ten, ninety) = (low + 0.1 * swing, low + 0.9 * swing);
        // outward from the middle of the edge to where it leaves the 10 % and 90 % levels
        let start = (0..=edge).rev().find(|&i| volts[i] <= ten)?;
        let end = (edge..volts.len()).find(|&i| volts[i] >= ninety)?;
        let at = |i: usize, level: f64| {
            // between sample i and the next one towards the edge
            let (a, b) = (volts[i], volts[i + 1]);
            i as f64 + if b == a { 0.0 } else { (level - a) / (b - a) }
        };
        (end > start).then(|| (at(end - 1, ninety) - at(start, ten)) * seconds_per_sample)
    });

    Some(Reading {
        max,
        min,
        mean,
        rms,
        frequency: whole_periods
            .map(|(_, _, samples)| (edges.len() - 1) as f64 / (samples * seconds_per_sample)),
        duty: whole_periods
            .filter(|_| span.len() < volts.len())
            .map(|_| span.iter().filter(|&&v| v >= middle).count() as f64 / span.len() as f64),
        rise_time,
        first_edge: edges.first().map(|edge| edge * seconds_per_sample),
    })
}

/// By how many degrees `b` lags behind `a` (-180 to 180), from the first rising edge of each.
pub fn phase(a: &Reading, b: &Reading) -> Option<f64> {
    let periods = (b.first_edge? - a.first_edge?) * a.frequency?;
    Some((periods * 360.0 + 180.0).rem_euclid(360.0) - 180.0)
}

/// The values shown per channel, in this order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Quantity {
    PeakToPeak,
    Max,
    Min,
    Mean,
    Rms,
    Frequency,
    Period,
    Duty,
    RiseTime,
    /// of CH2 relative to CH1; only shown in the row of CH2
    Phase,
}

impl Quantity {
    pub const ALL: [Quantity; 10] = [
        Quantity::PeakToPeak,
        Quantity::Max,
        Quantity::Min,
        Quantity::Mean,
        Quantity::Rms,
        Quantity::Frequency,
        Quantity::Period,
        Quantity::Duty,
        Quantity::RiseTime,
        Quantity::Phase,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Quantity::PeakToPeak => "Vpp",
            Quantity::Max => "Max",
            Quantity::Min => "Min",
            Quantity::Mean => "Mean",
            Quantity::Rms => "RMS",
            Quantity::Frequency => "F",
            Quantity::Period => "T",
            Quantity::Duty => "Duty",
            Quantity::RiseTime => "Rise",
            Quantity::Phase => "Phase",
        }
    }

    /// `phase`: see [`phase`].
    pub fn of(self, reading: &Reading, phase: Option<f64>) -> Option<f64> {
        match self {
            Quantity::PeakToPeak => Some(reading.max - reading.min),
            Quantity::Max => Some(reading.max),
            Quantity::Min => Some(reading.min),
            Quantity::Mean => Some(reading.mean),
            Quantity::Rms => Some(reading.rms),
            Quantity::Frequency => reading.frequency,
            Quantity::Period => reading.frequency.map(|f| 1.0 / f),
            Quantity::Duty => reading.duty.map(|duty| duty * 100.0),
            Quantity::RiseTime => reading.rise_time,
            Quantity::Phase => phase,
        }
    }

    pub fn text(self, value: f64) -> String {
        match self {
            Quantity::Frequency => Frequency(value).to_string(),
            Quantity::Period | Quantity::RiseTime => Time(value).to_string(),
            Quantity::Duty => format!("{value:.1}%"),
            Quantity::Phase => format!("{value:.1}°"),
            _ => Voltage(value).to_string(),
        }
    }
}

/// Lowest, highest and mean of a value over the frames so far.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Statistics {
    pub min: f64,
    pub max: f64,
    sum: f64,
    pub count: u32,
}

impl Statistics {
    pub fn add(&mut self, value: f64) {
        if self.count == 0 {
            (self.min, self.max) = (value, value);
        }
        self.min = self.min.min(value);
        self.max = self.max.max(value);
        self.sum += value;
        self.count += 1;
    }

    pub fn mean(&self) -> f64 {
        self.sum / self.count.max(1) as f64
    }
}

/// How a resonance dies out after the drive stops or steps.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RingDown {
    /// seconds in which the amplitude falls to 1/e; Q = pi * frequency * tau
    pub tau: f64,
    /// Hz, if the time base shows the single periods (at least 6 samples each)
    pub frequency: Option<f64>,
}

/// Fits an exponential decay to the oscillation in `columns` (highest and lowest value of each
/// screen column, any linear unit) from column `from` on. At a slow time base the columns show
/// the envelope, at a fast one the periods; the fit goes through the envelope of either.
/// What is below a twentieth of the largest is left out: that is where the noise takes over.
pub fn ring_down(columns: &[(f64, f64)], seconds_per_sample: f64, from: usize) -> Option<RingDown> {
    let columns = columns.get(from..)?;
    let n = columns.len();
    if n < 20 {
        return None;
    }
    // what it settles to: the last tenth of the screen
    let tail = &columns[n - n / 10..];
    let rest = tail.iter().map(|(max, min)| (max + min) / 2.0).sum::<f64>() / tail.len() as f64;
    let size: Vec<f64> = columns
        .iter()
        .map(|(max, min)| (max - rest).abs().max((min - rest).abs()))
        .collect();
    let start = (0..n).max_by(|&a, &b| size[a].total_cmp(&size[b]))?;
    let floor = size[start] / 20.0;

    // Least squares line through (time, ln size) of the envelope: the points that nothing
    // after them is higher than. Those are the tops of the periods if the periods show, and
    // every column if the columns are the envelope already.
    let mut highest_after = 0.0f64;
    let mut tops: Vec<(f64, f64)> = Vec::new();
    for i in (start..n).rev() {
        if size[i] >= highest_after && size[i] > floor {
            tops.push(((i - start) as f64 * seconds_per_sample, size[i].ln()));
        }
        highest_after = highest_after.max(size[i]);
    }
    if tops.len() < 5 {
        return None;
    }
    let count = tops.len() as f64;
    let (sum_t, sum_y) = tops.iter().fold((0.0, 0.0), |(t, y), p| (t + p.0, y + p.1));
    let (mean_t, mean_y) = (sum_t / count, sum_y / count);
    let slope = tops
        .iter()
        .map(|(t, y)| (t - mean_t) * (y - mean_y))
        .sum::<f64>()
        / tops.iter().map(|(t, _)| (t - mean_t).powi(2)).sum::<f64>();
    // It has to fall to half or less over the stretch that was fitted, or it is not a decay
    // but a steady signal with a little noise. (Not a number: all points at the same time.)
    let stretch = tops.iter().map(|(t, _)| *t).fold(0.0, f64::max);
    if slope.is_nan() || -slope * stretch < std::f64::consts::LN_2 {
        return None;
    }

    // the periods, as long as the oscillation is well above the noise
    let loud = (start..n).take_while(|&i| size[i..(i + 8).min(n)].iter().any(|&s| s > 4.0 * floor));
    let middles: Vec<f64> = loud
        .map(|i| (columns[i].0 + columns[i].1) / 2.0 - rest)
        .collect();
    let edges = rising_crossings(&middles, 0.0, floor);
    let frequency = match (edges.first(), edges.last()) {
        (Some(first), Some(last)) if edges.len() >= 4 => {
            let samples_per_period = (last - first) / (edges.len() - 1) as f64;
            (samples_per_period >= 6.0).then(|| 1.0 / (samples_per_period * seconds_per_sample))
        }
        _ => None,
    };

    Some(RingDown {
        tau: -1.0 / slope,
        frequency,
    })
}

/// The first sample at or after `from` where the signal clearly leaves what it was doing before
/// the pulse (the samples before `quiet_until`): by 4 times the noise there, and by at least a
/// tenth of the largest swing after it. For the time a pulse takes from one piezo to another.
pub fn arrival(volts: &[f64], quiet_until: usize, from: usize) -> Option<usize> {
    let quiet = volts.get(..quiet_until).filter(|quiet| quiet.len() >= 10)?;
    let rest = quiet.iter().sum::<f64>() / quiet.len() as f64;
    let noise = quiet.iter().map(|v| (v - rest).abs()).fold(0.0, f64::max);
    let after = volts.get(from..)?;
    let largest = after.iter().map(|v| (v - rest).abs()).fold(0.0, f64::max);
    let threshold = (4.0 * noise).max(largest / 10.0);
    if largest <= 4.0 * noise || largest == 0.0 {
        return None;
    }
    after
        .iter()
        .position(|v| (v - rest).abs() >= threshold)
        .map(|i| i + from)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::f64::consts::TAU;

    #[test]
    fn readings_of_a_sine_and_a_pulse_train() {
        // 1 kHz sine of 2 V amplitude around 0.5 V, 20 us per sample: 6 periods on 300 samples
        let dt = 20e-6;
        let sine: Vec<f64> = (0..300)
            .map(|i| 0.5 + 2.0 * (TAU * 1e3 * i as f64 * dt + 1.0).sin())
            .collect();
        let reading = measure(&sine, (2.5, -1.5), dt, 0.1).unwrap();
        assert!(
            (reading.frequency.unwrap() - 1e3).abs() < 1.0,
            "{reading:?}"
        );
        assert!((reading.mean - 0.5).abs() < 0.01, "{reading:?}");
        // RMS of offset and sine together
        assert!(
            (reading.rms - (0.25f64 + 2.0).sqrt()).abs() < 0.01,
            "{reading:?}"
        );
        assert!((reading.duty.unwrap() - 0.5).abs() < 0.02, "{reading:?}");
        // 10 % to 90 % of a sine: 0.295 periods
        assert!(
            (reading.rise_time.unwrap() - 295e-6).abs() < 5e-6,
            "{reading:?}"
        );
        assert_eq!(Quantity::PeakToPeak.of(&reading, None), Some(4.0));
        assert_eq!(Quantity::Phase.of(&reading, Some(12.0)), Some(12.0));

        // the same sine a quarter period later lags by 90 degrees
        let late: Vec<f64> = (0..300)
            .map(|i| 0.5 + 2.0 * (TAU * 1e3 * (i as f64 * dt - 250e-6) + 1.0).sin())
            .collect();
        let late = measure(&late, (2.5, -1.5), dt, 0.1).unwrap();
        assert!((phase(&reading, &late).unwrap() - 90.0).abs() < 1.0);
        assert!((phase(&late, &reading).unwrap() + 90.0).abs() < 1.0);

        // pulses that are high for a quarter of the time
        let pulses: Vec<f64> = (0..300)
            .map(|i| if i % 40 < 10 { 3.0 } else { 0.0 })
            .collect();
        let reading = measure(&pulses, (3.0, 0.0), dt, 0.1).unwrap();
        assert!(
            (reading.frequency.unwrap() - 1250.0).abs() < 1.0,
            "{reading:?}"
        );
        assert!((reading.duty.unwrap() - 0.25).abs() < 0.01, "{reading:?}");

        // the same pulses, but too small to be told from noise: levels only
        let noise = measure(&pulses, (3.0, 0.0), dt, 5.0).unwrap();
        assert_eq!(
            (noise.frequency, noise.duty, noise.rise_time),
            (None, None, None)
        );

        // a flat line has levels but no timing
        let flat = measure(&[1.0; 300], (1.0, 1.0), dt, 0.1).unwrap();
        assert_eq!(
            (flat.mean, flat.frequency, flat.rise_time),
            (1.0, None, None)
        );
        assert_eq!(measure(&[], (0.0, 0.0), dt, 0.1), None);
        assert_eq!(Quantity::Duty.text(25.0), "25.0%");
    }

    #[test]
    fn statistics_keep_the_extremes_and_the_mean() {
        let mut statistics = Statistics::default();
        for value in [3.0, 1.0, 5.0] {
            statistics.add(value);
        }
        assert_eq!(
            (
                statistics.min,
                statistics.max,
                statistics.mean(),
                statistics.count
            ),
            (1.0, 5.0, 3.0, 3)
        );
    }

    /// A resonance that starts ringing at sample `start`: (max, min) per column.
    fn ringing(frequency: f64, tau: f64, dt: f64, start: usize) -> Vec<(f64, f64)> {
        (0..300)
            .map(|i| {
                // what the oscilloscope saw within the column, 20 points of it
                let values = (0..20).map(|k| {
                    let t = (i as f64 - start as f64 + k as f64 / 20.0) * dt;
                    if t < 0.0 {
                        0.1
                    } else {
                        0.1 + (-t / tau).exp() * (TAU * frequency * t).sin()
                    }
                });
                values.fold((f64::MIN, f64::MAX), |(max, min), v| {
                    (max.max(v), min.min(v))
                })
            })
            .collect()
    }

    #[test]
    fn ring_down_gives_the_decay_time_and_the_frequency_when_it_shows() {
        // 150 kHz with Q = 1500: tau = Q / (pi f) = 3.18 ms
        let tau = 1500.0 / (std::f64::consts::PI * 150e3);
        // slow time base (40 us per column, 6 periods in each): only the envelope shows
        let found = ring_down(&ringing(150e3, tau, 40e-6, 150), 40e-6, 150).unwrap();
        assert!((found.tau / tau - 1.0).abs() < 0.05, "{found:?}");
        assert_eq!(found.frequency, None);

        // fast time base (10 samples per period) on a resonance that dies out quickly
        let found = ring_down(&ringing(150e3, 100e-6, 0.667e-6, 30), 0.667e-6, 30).unwrap();
        assert!((found.tau / 100e-6 - 1.0).abs() < 0.1, "{found:?}");
        assert!(
            (found.frequency.unwrap() / 150e3 - 1.0).abs() < 0.02,
            "{found:?}"
        );

        // nothing that decays: a flat line, a steady square wave
        assert_eq!(ring_down(&[(1.0, 1.0); 300], 1e-6, 0), None);
        let square: Vec<(f64, f64)> = (0..300)
            .map(|i| {
                if i / 10 % 2 == 0 {
                    (1.0, 1.0)
                } else {
                    (-1.0, -1.0)
                }
            })
            .collect();
        assert_eq!(ring_down(&square, 1e-6, 0), None);
        assert_eq!(ring_down(&[(1.0, -1.0); 10], 1e-6, 0), None);
    }

    #[test]
    fn arrival_is_where_the_signal_leaves_the_noise() {
        let noise = |i: usize| 0.01 * ((i * 7 % 5) as f64 - 2.0);
        let volts: Vec<f64> = (0..300)
            .map(|i| {
                noise(i)
                    + if i >= 200 {
                        (0.3 * (i - 200) as f64).sin()
                    } else {
                        0.0
                    }
            })
            .collect();
        // the pulse leaves at sample 150; the first swing is past the threshold a sample later
        let found = arrival(&volts, 150, 150).unwrap();
        assert!((200..=202).contains(&found), "{found}");
        // only noise, or no quiet part to compare with
        assert_eq!(arrival(&volts[..190], 150, 150), None);
        assert_eq!(arrival(&volts, 5, 150), None);
    }
}
