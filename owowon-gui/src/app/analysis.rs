//! CSV export and FFT of the on-screen samples.

use owowon::{
    consts::{GRID_DIV_COUNT_HORIZONTAL, GRID_DIV_SIZE, SAMPLES},
    data::head::{ChannelInfo, DataHeader},
};
use rustfft::{num_complex::Complex, FftPlanner};
use std::{f64::consts::PI, fmt::Write};

/// Sample index that sits at the horizontal center of the screen.
pub const WEIRD_OFFSET: f64 = GRID_DIV_SIZE * GRID_DIV_COUNT_HORIZONTAL / 2.0 - 1.0;

/// On-screen samples in screen units (25 per grid division).
pub fn raw_samples(data: &[u8]) -> Vec<f64> {
    if data.len() != SAMPLES {
        // two values per sample
        data.as_chunks::<2>()
            .0
            .iter()
            .map(|&[a, b]| (a as i8 as f64 + b as i8 as f64) / 2.0)
            .collect()
    } else {
        data.iter().map(|&v| v as i8 as f64).collect()
    }
}

pub fn volts(data: &[u8], channel: &ChannelInfo) -> Vec<f64> {
    let per_unit = channel.scale_per_unit();
    raw_samples(data)
        .into_iter()
        .map(|y| (y - channel.offset as f64) * per_unit)
        .collect()
}

pub fn seconds_per_sample(head: &DataHeader) -> f64 {
    head.time_base.scale.0 / GRID_DIV_SIZE
}

/// Columns: time relative to the trigger point, then one voltage column per channel with data.
pub fn csv(head: &DataHeader, ch1_data: &[u8], ch2_data: &[u8]) -> String {
    let dt = seconds_per_sample(head);
    let ch1 = volts(ch1_data, &head.channels[0]);
    let ch2 = volts(ch2_data, &head.channels[1]);

    let mut out = String::from("time_s");
    for (name, ch) in [("ch1_v", &ch1), ("ch2_v", &ch2)] {
        if !ch.is_empty() {
            let _ = write!(out, ",{name}");
        }
    }
    out.push('\n');

    for i in 0..ch1.len().max(ch2.len()) {
        let t = (i as f64 - WEIRD_OFFSET + head.time_base.h_offset as f64) * dt;
        let _ = write!(out, "{t:e}");
        for v in [&ch1, &ch2].into_iter().filter_map(|ch| ch.get(i)) {
            let _ = write!(out, ",{v}");
        }
        out.push('\n');
    }

    out
}

/// Hann-windowed power spectrum (V² RMS per bin), without the DC bin.
fn power_spectrum(volts: &[f64]) -> Vec<f64> {
    let n = volts.len();
    if n < 2 {
        return Vec::new();
    }

    let mut buf: Vec<Complex<f64>> = volts
        .iter()
        .enumerate()
        .map(|(i, v)| {
            Complex::new(
                v * (0.5 - 0.5 * (2.0 * PI * i as f64 / n as f64).cos()),
                0.0,
            )
        })
        .collect();
    FftPlanner::new().plan_fft_forward(n).process(&mut buf);

    // the Hann window sums to n/2; x2 for the mirrored half; /sqrt(2) for peak -> RMS
    let to_rms = 2.0 / (n as f64 / 2.0) / 2f64.sqrt();
    buf[1..n / 2]
        .iter()
        .map(|c| (c.norm() * to_rms).powi(2))
        .collect()
}

/// Spectrum of one channel, averaged (in power) over the last frames to lower the noise floor.
#[derive(Default)]
pub struct Spectrum {
    power: Vec<f64>,
    seconds_per_sample: f64,
    frames: u32,
}

impl Spectrum {
    /// Mean of the first `average` frames, exponential moving average after that.
    pub fn add_frame(&mut self, volts: &[f64], seconds_per_sample: f64, average: u32) {
        let new = power_spectrum(volts);
        // a different time base means different frequencies: start over
        if new.len() != self.power.len() || seconds_per_sample != self.seconds_per_sample {
            *self = Self {
                power: vec![0.0; new.len()],
                seconds_per_sample,
                frames: 0,
            };
        }

        self.frames = (self.frames + 1).min(average.max(1));
        for (avg, new) in self.power.iter_mut().zip(new) {
            *avg += (new - *avg) / self.frames as f64;
        }
    }

    /// `[frequency in Hz, level in dBV (RMS)]`
    pub fn points(&self) -> Vec<[f64; 2]> {
        // bin k of n samples is k / (n * dt); DC is dropped, so there are n/2 - 1 bins
        let bin_hz = 1.0 / ((self.power.len() + 1) as f64 * 2.0 * self.seconds_per_sample);
        self.power
            .iter()
            .zip(1..)
            .map(|(p, k)| [k as f64 * bin_hz, 10.0 * p.max(1e-18).log10()])
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sine(amplitude: f64) -> Vec<f64> {
        // 30 cycles in 300 samples
        (0..300)
            .map(|i| amplitude * (2.0 * PI * 30.0 * i as f64 / 300.0).sin())
            .collect()
    }

    fn peak(spectrum: &Spectrum) -> [f64; 2] {
        let points = spectrum.points();
        *points.iter().max_by(|a, b| a[1].total_cmp(&b[1])).unwrap()
    }

    #[test]
    fn spectrum_peaks_at_the_sine_frequency_with_its_rms_level() {
        // 1 V peak at 1 ms per sample -> 100 Hz, 0.707 V RMS = -3.01 dBV
        let mut spectrum = Spectrum::default();
        spectrum.add_frame(&sine(1.0), 1e-3, 1);
        let peak = peak(&spectrum);
        assert!((peak[0] - 100.0).abs() < 1e-6, "{peak:?}");
        assert!((peak[1] + 3.01).abs() < 0.01, "{peak:?}");
    }

    #[test]
    fn spectrum_averages_power_and_restarts_on_a_new_time_base() {
        let mut spectrum = Spectrum::default();
        // powers 0.5 V² and 0 V² average to 0.25 V² = -6.02 dBV
        spectrum.add_frame(&sine(1.0), 1e-3, 2);
        spectrum.add_frame(&[0.0; 300], 1e-3, 2);
        assert!((peak(&spectrum)[1] + 6.02).abs() < 0.01);

        // without averaging, only the last frame counts
        spectrum.add_frame(&sine(1.0), 1e-3, 1);
        assert!((peak(&spectrum)[1] + 3.01).abs() < 0.01);

        spectrum.add_frame(&sine(1.0), 1e-6, 100);
        let peak = peak(&spectrum);
        assert!((peak[0] - 100e3).abs() < 1e-3, "{peak:?}");
        assert!((peak[1] + 3.01).abs() < 0.01, "{peak:?}");
    }

    #[test]
    fn csv_has_trigger_relative_time_and_volts_for_enabled_channels() {
        let mut head = DataHeader::default();
        head.time_base.scale.0 = 25e-3; // 1 ms per sample
        head.channels[0].scale.0 = 2.5; // 0.1 V per unit at 1x
        head.channels[0].probe.0 = 1;
        let mut ch1 = [0u8; SAMPLES];
        ch1[149] = 10;

        let csv = csv(&head, &ch1, &[]);
        let lines: Vec<&str> = csv.lines().collect();
        assert_eq!(lines.len(), SAMPLES + 1);
        assert_eq!(lines[0], "time_s,ch1_v");
        assert_eq!(lines[1], "-1.49e-1,0");
        assert_eq!(lines[150], "0e0,1");
    }
}
