//! FFT of the on-screen samples (and the CSV export, which lives in the library).

pub use owowon::export::{csv, seconds_per_sample, volts, WEIRD_OFFSET};
use owowon::{
    consts::{SAMPLES, SCREEN_BOTTOM, SCREEN_TOP},
    data::head::{Channel, DataHeader},
};
use rustfft::{num_complex::Complex, FftPlanner};
use std::f64::consts::PI;

/// Maximum and minimum of a screen column that are no further apart than this (in screen units)
/// are drawn as one point in the middle: that is noise or the slope within the column.
const THIN_LINE: f64 = 3.0;

/// The points to draw a waveform through, as `[x from the center of the screen, y]` in screen
/// units.
///
/// A HDS272S sends two values per screen column, its maximum and minimum, which it draws as a
/// bar one pixel wide. Here a column is:
/// - one point in the middle if the two are close ([`THIN_LINE`]). Drawing both would turn a
///   slope into a zigzag, most visibly at fast time bases, where every column has a little of it.
/// - both values otherwise, so that a signal too fast for the time base shows as a band and an
///   edge as a stroke. The one nearer to where the line comes from goes first; always maximum
///   first, the line would go up, down and up again at a rising edge.
pub fn screen_points(data: &[u8]) -> Vec<[f64; 2]> {
    screen_points_of(&screen_values(data))
}

/// What the oscilloscope sent, as numbers in screen units.
pub fn screen_values(data: &[u8]) -> Vec<f64> {
    data.iter().map(|&v| v as i8 as f64).collect()
}

/// One value per screen column from [`screen_values`]: the middle of its maximum and minimum.
pub fn column_middles(values: &[f64]) -> Vec<f64> {
    let per_column = if values.len() != SAMPLES { 2 } else { 1 };
    values
        .chunks(per_column)
        .map(|column| column.iter().sum::<f64>() / column.len() as f64)
        .collect()
}

/// [`screen_points`] for values that are not whole numbers, like an average over frames.
pub fn screen_points_of(data: &[f64]) -> Vec<[f64; 2]> {
    let per_column = if data.len() != SAMPLES { 2 } else { 1 };
    let mut points = Vec::with_capacity(data.len());
    let mut previous: Option<f64> = None;
    for (column, values) in data.chunks(per_column).enumerate() {
        let x = column as f64 - WEIRD_OFFSET;
        let mut ys: Vec<f64> = values.to_vec();
        if let &[first, second] = ys.as_slice() {
            if (first - second).abs() <= THIN_LINE {
                ys = vec![(first + second) / 2.0];
            } else if previous.is_some_and(|from| (second - from).abs() < (first - from).abs()) {
                ys.swap(0, 1);
            }
        }
        previous = ys.last().copied();
        points.extend(ys.into_iter().map(|y| [x, y]));
    }
    points
}

/// Whether part of the waveform was beyond the screen and got cut off. Such samples say nothing
/// about how high the signal really goes, so they cannot predict what a zoom out will show.
pub fn is_clipped(samples: &[u8]) -> bool {
    samples
        .iter()
        .any(|&v| v as i8 as f64 >= SCREEN_TOP || v as i8 as f64 <= SCREEN_BOTTOM)
}

/// Where a point of a waveform that was captured with the settings `captured` will be on the
/// screen (in screen units, `x` from the center) once the settings are `target`: a preview of a
/// change of scale or position while the oscilloscope still has to deliver the result.
pub fn preview(
    [x, y]: [f64; 2],
    channel: Channel,
    captured: &DataHeader,
    target: &DataHeader,
) -> [f64; 2] {
    let (from, to) = (captured.channel(channel), target.channel(channel));
    let moved = [
        // the trigger point is `h_offset` to the left of the center
        (x + captured.time_base.h_offset as f64) * captured.time_base.scale.0
            / target.time_base.scale.0
            - target.time_base.h_offset as f64,
        (y - from.offset as f64) * from.scale_per_unit() / to.scale_per_unit() + to.offset as f64,
    ];
    // settings that are not known yet (a scale of 0) give no meaningful place
    if moved == [x, y] || !moved.iter().all(|v| v.is_finite()) {
        return [x, y];
    }
    // the oscilloscope cuts the waveform off at the edge of its screen, so the preview does too
    [moved[0], moved[1].clamp(SCREEN_BOTTOM, SCREEN_TOP)]
}

/// Like [`preview`], but `None` where the result is not known. A sample that was cut off at the
/// edge of the screen only says that the signal is beyond the edge there. As long as the new
/// settings keep it beyond the edge, that is where it is drawn; if they bring the edge into view,
/// what the waveform does there is anyone's guess, and a gap is better than a wrong picture.
pub fn preview_known(
    [x, y]: [f64; 2],
    channel: Channel,
    captured: &DataHeader,
    target: &DataHeader,
) -> Option<[f64; 2]> {
    let moved = preview([x, y], channel, captured, target);
    let was_cut_off = y >= SCREEN_TOP || y <= SCREEN_BOTTOM;
    let still_beyond = moved[1] >= SCREEN_TOP || moved[1] <= SCREEN_BOTTOM;
    (!was_cut_off || still_beyond).then_some(moved)
}

/// Whether a waveform of `channel` looks different on the screen with the settings `b` than
/// with `a`: another scale or position, vertically or horizontally.
pub fn settings_differ(channel: Channel, a: &DataHeader, b: &DataHeader) -> bool {
    [[0.0, 0.0], [1.0, 1.0]]
        .into_iter()
        .any(|point| preview(point, channel, a, b) != point)
}

/// Average difference, in screen units per sample, up to which samples count as the waveform
/// that was expected: enough for noise, less than a step of scale or position.
const EXPLAINED_DIFFERENCE: f64 = 3.0;

/// Which of `candidates` are the settings that the samples `new` were most likely taken with.
///
/// Right after a change the oscilloscope may report the new settings with a waveform from before,
/// or a new waveform with the settings from before; drawn with the wrong ones, that is a frame of
/// the old picture or one that is scaled twice. So each candidate is judged by how well it
/// explains `new` as the `previous` samples (taken with `previous_settings`) redrawn. If none
/// does, as with a signal that changes anyway, it is the first candidate: what was reported.
pub fn likely_settings<'a>(
    channel: Channel,
    new: &[u8],
    previous: &[u8],
    previous_settings: &DataHeader,
    candidates: &[&'a DataHeader],
) -> &'a DataHeader {
    let mut best = (EXPLAINED_DIFFERENCE, candidates[0]);
    if new.is_empty() || new.len() != previous.len() {
        return best.1;
    }
    for candidate in candidates {
        // only a vertical change can be predicted sample by sample
        if candidate.time_base.scale != previous_settings.time_base.scale
            || candidate.time_base.h_offset != previous_settings.time_base.h_offset
        {
            continue;
        }
        let difference = new
            .iter()
            .zip(previous)
            .map(|(&new, &previous)| {
                let [_, expected] = preview(
                    [0.0, previous as i8 as f64],
                    channel,
                    previous_settings,
                    candidate,
                );
                (new as i8 as f64 - expected).abs()
            })
            .sum::<f64>()
            / new.len() as f64;
        if difference < best.0 {
            best = (difference, candidate);
        }
    }
    best.1
}

/// What the samples are multiplied with before the FFT, so that the ends of the screen do not
/// count as a jump in the signal.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
pub enum Window {
    /// the usual compromise
    #[default]
    Hann,
    /// widest peaks, but their height is right whatever the frequency: for reading levels
    FlatTop,
    /// no window: the narrowest peaks, for signals that fit the screen in whole periods
    Rectangular,
}

impl Window {
    pub const ALL: [(Window, &'static str); 3] = [
        (Window::Hann, "Hann"),
        (Window::FlatTop, "Flat top"),
        (Window::Rectangular, "None"),
    ];

    fn at(self, phase: f64) -> f64 {
        match self {
            Window::Hann => 0.5 - 0.5 * phase.cos(),
            Window::FlatTop => {
                0.21557895 - 0.41663158 * phase.cos() + 0.277263158 * (2.0 * phase).cos()
                    - 0.083578947 * (3.0 * phase).cos()
                    + 0.006947368 * (4.0 * phase).cos()
            }
            Window::Rectangular => 1.0,
        }
    }
}

/// Windowed power spectrum (V² RMS per bin), without the DC bin.
fn power_spectrum(volts: &[f64], window: Window) -> Vec<f64> {
    let n = volts.len();
    if n < 2 {
        return Vec::new();
    }

    let weights: Vec<f64> = (0..n)
        .map(|i| window.at(2.0 * PI * i as f64 / n as f64))
        .collect();
    let mut buf: Vec<Complex<f64>> = volts
        .iter()
        .zip(&weights)
        .map(|(v, weight)| Complex::new(v * weight, 0.0))
        .collect();
    FftPlanner::new().plan_fft_forward(n).process(&mut buf);

    // divided by the sum of the window; x2 for the mirrored half; /sqrt(2) for peak -> RMS
    let to_rms = 2.0 / weights.iter().sum::<f64>() / 2f64.sqrt();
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
    window: Window,
}

impl Spectrum {
    /// Mean of the first `average` frames, exponential moving average after that.
    pub fn add_frame(
        &mut self,
        volts: &[f64],
        seconds_per_sample: f64,
        average: u32,
        window: Window,
    ) {
        let new = power_spectrum(volts, window);
        // a different time base means different frequencies: start over
        if new.len() != self.power.len()
            || seconds_per_sample != self.seconds_per_sample
            || window != self.window
        {
            *self = Self {
                power: vec![0.0; new.len()],
                seconds_per_sample,
                frames: 0,
                window,
            };
        }

        self.frames = (self.frames + 1).min(average.max(1));
        for (avg, new) in self.power.iter_mut().zip(new) {
            *avg += (new - *avg) / self.frames as f64;
        }
    }

    /// The `count` highest peaks, highest first, as [`Spectrum::points`].
    pub fn peaks(&self, count: usize) -> Vec<[f64; 2]> {
        let points = self.points();
        let mut tops: Vec<[f64; 2]> = (1..points.len().saturating_sub(1))
            .filter(|&i| points[i][1] > points[i - 1][1] && points[i][1] >= points[i + 1][1])
            .map(|i| points[i])
            .collect();
        tops.sort_by(|a, b| b[1].total_cmp(&a[1]));
        tops.truncate(count);
        tops
    }

    /// Frequency of the strongest component and the total harmonic distortion relative to it
    /// (1.0 = 100 %), from the harmonics that fit in the spectrum. `None` without any.
    pub fn distortion(&self) -> Option<(f64, f64)> {
        let fundamental =
            (0..self.power.len()).max_by(|&a, &b| self.power[a].total_cmp(&self.power[b]))?;
        // bin k of the FFT is index k - 1 here; a harmonic may land a bin to either side
        let k = fundamental + 1;
        let harmonics: Vec<f64> = (2..)
            .map(|harmonic| harmonic * k - 1)
            .take_while(|&index| index + 1 < self.power.len())
            .map(|index| {
                self.power[index - 1..=index + 1]
                    .iter()
                    .fold(0.0, |a: f64, &b| a.max(b))
            })
            .collect();
        if harmonics.is_empty() || self.power[fundamental] <= 0.0 {
            return None;
        }
        let frequency = self.points()[fundamental][0];
        Some((
            frequency,
            (harmonics.iter().sum::<f64>() / self.power[fundamental]).sqrt(),
        ))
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

    #[test]
    fn preview_moves_points_to_where_the_new_settings_put_them() {
        let mut captured = DataHeader::default();
        captured.time_base.scale.0 = 1e-3;
        captured.channels[0].scale.0 = 1.0;
        captured.channels[0].probe.0 = 1;
        let ch = Channel::Ch1;

        // unchanged settings: unchanged points
        assert_eq!(
            preview([10.0, 20.0], ch, &captured, &captured),
            [10.0, 20.0]
        );

        // zooming in 2x horizontally and 2x vertically doubles the distances from the center
        let mut target = captured;
        target.time_base.scale.0 = 0.5e-3;
        target.channels[0].scale.0 = 0.5;
        assert_eq!(preview([10.0, 20.0], ch, &captured, &target), [20.0, 40.0]);

        // moving the channel up by 25 units and the trigger point 50 units to the left
        let mut target = captured;
        target.channels[0].offset = 25;
        target.time_base.h_offset = 50;
        assert_eq!(preview([10.0, 20.0], ch, &captured, &target), [-40.0, 45.0]);

        // a zoom keeps the trigger point and the 0 V level where they are
        captured.time_base.h_offset = 50;
        captured.channels[0].offset = 25;
        let mut target = captured;
        target.time_base.scale.0 = 0.1e-3;
        target.channels[0].scale.0 = 0.2;
        assert_eq!(
            preview([-50.0, 25.0], ch, &captured, &target),
            [-50.0, 25.0]
        );

        // what would end up beyond the screen is cut off at its edge, like the oscilloscope does
        let mut target = captured;
        target.channels[0].scale.0 = 0.01;
        assert_eq!(
            preview([0.0, 125.0], ch, &captured, &target),
            [0.0, SCREEN_TOP]
        );
        assert_eq!(
            preview([0.0, -125.0], ch, &captured, &target),
            [0.0, SCREEN_BOTTOM]
        );

        // a sample that was cut off: known while it stays beyond the edge (unchanged settings,
        // zooming in), unknown when zooming out brings the edge into view
        let mut zoomed_in = captured;
        zoomed_in.channels[0].scale.0 = 0.5;
        let mut zoomed_out = captured;
        zoomed_out.channels[0].scale.0 = 2.0;
        let cut_off = [0.0, SCREEN_TOP];
        assert_eq!(
            preview_known(cut_off, ch, &captured, &captured),
            Some(cut_off)
        );
        assert_eq!(
            preview_known(cut_off, ch, &captured, &zoomed_in),
            Some(cut_off)
        );
        assert_eq!(preview_known(cut_off, ch, &captured, &zoomed_out), None);
        // a sample inside the screen is always known
        assert_eq!(
            preview_known([0.0, 100.0], ch, &captured, &zoomed_out),
            Some([0.0, 62.5])
        );

        assert!(is_clipped(&[0, 116, 0]));
        assert!(is_clipped(&[0, (-117i8) as u8]));
        assert!(!is_clipped(&[115, 0, (-116i8) as u8]));

        // before the first settings arrive there is nothing to preview
        let unknown = DataHeader::default();
        assert_eq!(preview([10.0, 20.0], ch, &unknown, &unknown), [10.0, 20.0]);
    }

    #[test]
    fn an_edge_is_one_stroke_and_a_slope_a_thin_line() {
        // (maximum, minimum) per column, as sent on the edges of a square wave:
        // low, low, the rising edge, high, high, the falling edge, low
        let low = (-36i8) as u8;
        let high = 116u8;
        let data = [
            low, low, low, low, high, low, high, high, high, high, high, low, low, low,
        ];
        let points = screen_points(&data);
        let (l, h) = (-36.0, 116.0);
        // up once and down once: no going back and forth at the edges
        let ys: Vec<f64> = points.iter().map(|p| p[1]).collect();
        assert_eq!(ys, [l, l, l, h, h, h, h, l, l]);
        // the rising edge is the two points of the third column
        assert_eq!(points[2][0], points[3][0]);
        assert_eq!(points[3][0], 2.0 - WEIRD_OFFSET);

        // a slope at a fast time base, as sent at 1 us/div: each column a little of it.
        // Drawn through both values it would go down again in every column.
        let slope: Vec<u8> = [
            (-41i8, -43i8),
            (-40, -42),
            (-38, -40),
            (-37, -39),
            (-36, -38),
        ]
        .into_iter()
        .flat_map(|(max, min)| [max as u8, min as u8])
        .collect();
        let ys: Vec<f64> = screen_points(&slope).iter().map(|p| p[1]).collect();
        assert_eq!(ys, [-42.0, -41.0, -39.0, -38.0, -37.0]);

        // one value per column: as it comes
        let single = [7u8; SAMPLES];
        assert_eq!(screen_points(&single).len(), SAMPLES);
        assert_eq!(screen_points(&single)[1], [1.0 - WEIRD_OFFSET, 7.0]);
    }

    #[test]
    fn samples_are_matched_to_the_settings_they_were_taken_with() {
        let ch = Channel::Ch1;
        let mut old = DataHeader::default();
        old.time_base.scale.0 = 1e-3;
        old.channels[0].scale.0 = 1.0;
        old.channels[0].probe.0 = 1;
        let mut new = old;
        new.channels[0].scale.0 = 0.5;
        assert!(settings_differ(ch, &old, &new));
        assert!(!settings_differ(Channel::Ch2, &old, &new));

        // a square wave between 0 and 40 units, with a little noise the second time
        let before: Vec<u8> = (0..300)
            .map(|i| if i / 25 % 2 == 0 { 40 } else { 0 })
            .collect();
        let same: Vec<u8> = before
            .iter()
            .enumerate()
            .map(|(i, &v)| v + (i % 3) as u8)
            .collect();
        // what it looks like at half the volts per division
        let zoomed: Vec<u8> = before.iter().map(|&v| v * 2).collect();
        let is = |settings: &DataHeader, expected: &DataHeader| {
            settings.channels[0].scale == expected.channels[0].scale
        };

        // nothing changed
        assert!(is(
            likely_settings(ch, &same, &before, &old, &[&old, &old, &old]),
            &old
        ));
        // new settings reported, but the waveform is still the one from before
        assert!(is(
            likely_settings(ch, &same, &before, &old, &[&new, &old, &new]),
            &old
        ));
        // new waveform, but still the settings from before reported: the ones that were sent fit
        assert!(is(
            likely_settings(ch, &zoomed, &before, &old, &[&old, &old, &new]),
            &new
        ));
        // new settings and new waveform
        assert!(is(
            likely_settings(ch, &zoomed, &before, &old, &[&new, &old, &new]),
            &new
        ));
        // a waveform that nothing explains, or the first one: what was reported
        let other = vec![7u8; 300];
        assert!(is(
            likely_settings(ch, &other, &before, &old, &[&new, &old, &old]),
            &new
        ));
        assert!(is(
            likely_settings(ch, &zoomed, &[], &old, &[&old, &new, &new]),
            &old
        ));

        // a new time base cannot be predicted: unchanged samples are from before, others are new
        let mut slower = old;
        slower.time_base.scale.0 = 2e-3;
        let is_slow = |settings: &DataHeader| settings.time_base.scale == slower.time_base.scale;
        assert!(!is_slow(likely_settings(
            ch,
            &same,
            &before,
            &old,
            &[&slower, &old, &slower]
        )));
        assert!(is_slow(likely_settings(
            ch,
            &other,
            &before,
            &old,
            &[&slower, &old, &slower]
        )));
    }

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
        spectrum.add_frame(&sine(1.0), 1e-3, 1, Window::Hann);
        let peak = peak(&spectrum);
        assert!((peak[0] - 100.0).abs() < 1e-6, "{peak:?}");
        assert!((peak[1] + 3.01).abs() < 0.01, "{peak:?}");
    }

    #[test]
    fn windows_agree_on_the_level_and_distortion_is_found() {
        for (window, _) in Window::ALL {
            let mut spectrum = Spectrum::default();
            spectrum.add_frame(&sine(1.0), 1e-3, 1, window);
            let peak = peak(&spectrum);
            assert!((peak[0] - 100.0).abs() < 1e-6, "{window:?}: {peak:?}");
            assert!((peak[1] + 3.01).abs() < 0.01, "{window:?}: {peak:?}");
        }

        // a sine with 10 % of third harmonic
        let distorted: Vec<f64> = sine(1.0)
            .iter()
            .zip(0..)
            .map(|(v, i)| v + 0.1 * (2.0 * PI * 0.3 * i as f64).sin())
            .collect();
        let mut spectrum = Spectrum::default();
        spectrum.add_frame(&distorted, 1e-3, 1, Window::Hann);
        let (frequency, distortion) = spectrum.distortion().unwrap();
        assert!((frequency - 100.0).abs() < 1e-6);
        assert!((distortion - 0.1).abs() < 0.005, "{distortion}");
        let peaks = spectrum.peaks(2);
        assert!((peaks[0][0] - 100.0).abs() < 1e-6 && (peaks[1][0] - 300.0).abs() < 1e-6);
        assert_eq!(Spectrum::default().distortion(), None);

        // averaged values draw like whole ones, and columns of two values have a middle
        assert_eq!(screen_points_of(&[1.5; SAMPLES])[0][1], 1.5);
        assert_eq!(column_middles(&[4.0, 2.0, 1.0, 1.0]), [3.0, 1.0]);
    }

    #[test]
    fn spectrum_averages_power_and_restarts_on_a_new_time_base() {
        let mut spectrum = Spectrum::default();
        // powers 0.5 V² and 0 V² average to 0.25 V² = -6.02 dBV
        spectrum.add_frame(&sine(1.0), 1e-3, 2, Window::Hann);
        spectrum.add_frame(&[0.0; 300], 1e-3, 2, Window::Hann);
        assert!((peak(&spectrum)[1] + 6.02).abs() < 0.01);

        // without averaging, only the last frame counts
        spectrum.add_frame(&sine(1.0), 1e-3, 1, Window::Hann);
        assert!((peak(&spectrum)[1] + 3.01).abs() < 0.01);

        spectrum.add_frame(&sine(1.0), 1e-6, 100, Window::Hann);
        let peak = peak(&spectrum);
        assert!((peak[0] - 100e3).abs() < 1e-3, "{peak:?}");
        assert!((peak[1] + 3.01).abs() < 0.01, "{peak:?}");
    }
}
