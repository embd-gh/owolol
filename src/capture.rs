//! The whole memory of the oscilloscope instead of the 300 columns of a screen.
//!
//! The firmware has no download of its memory (on a HDS272S with V11.1.2 the documented queries
//! do not answer). But once stopped, it shows any part of the stored capture at any zoom, so the
//! capture can be read screen by screen: about 8000 samples for each channel.

use crate::{
    consts::{GRID_DIV_SIZE, SAMPLES},
    data::head::DataHeader,
    export::WEIRD_OFFSET,
};

/// Samples in one screen column while reading the memory: the two values of a column are then
/// the two samples in it.
pub const SAMPLES_PER_COLUMN: usize = 2;

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Capture {
    pub seconds_per_sample: f64,
    /// time of the first sample, relative to the trigger
    pub start: f64,
    /// volts; empty for a channel that is off
    pub channels: [Vec<f64>; 2],
}

/// Puts the screens of a stopped capture together.
pub struct Assembly {
    /// the two sample values of each column, in screen units
    columns: [Vec<Option<[i8; 2]>>; 2],
    /// column number (relative to the trigger) of the first one
    first: i64,
    /// columns that two screens both showed, and how many of those differed
    pub overlapping: usize,
    pub differing: usize,
}

impl Assembly {
    pub fn new(first: i64, count: usize) -> Self {
        Self {
            columns: [vec![None; count], vec![None; count]],
            first,
            overlapping: 0,
            differing: 0,
        }
    }

    /// Adds the screen of one channel, read at horizontal position `h_offset` (in columns).
    pub fn add(&mut self, channel: usize, h_offset: i64, data: &[u8]) {
        for (i, pair) in data.chunks_exact(2).take(SAMPLES).enumerate() {
            let column = h_offset + i as i64 - WEIRD_OFFSET as i64 - self.first;
            let Some(slot) = usize::try_from(column)
                .ok()
                .and_then(|column| self.columns[channel].get_mut(column))
            else {
                continue;
            };
            let pair = [pair[0] as i8, pair[1] as i8];
            if let Some(known) = slot {
                self.overlapping += 1;
                self.differing += usize::from(*known != pair);
            }
            *slot = Some(pair);
        }
    }

    pub fn finish(self, head: &DataHeader) -> Capture {
        let column_time = head.time_base.scale.0 / GRID_DIV_SIZE;
        let channels = [0, 1].map(|ch| {
            let info = &head.channels[ch];
            let mut samples = Vec::new();
            if self.columns[ch].iter().all(Option::is_none) {
                return samples;
            }
            let mut last = 0i8;
            for column in &self.columns[ch] {
                // a column that was not read repeats the value before it
                let [a, b] = column.unwrap_or([last; 2]);
                // The firmware sorts the two (highest first), which loses their order: take the
                // one nearer to the sample before as the first, so that an edge stays an edge.
                let near = |v: i8| (v as i16 - last as i16).abs();
                let pair = if near(a) <= near(b) { [a, b] } else { [b, a] };
                for value in pair {
                    samples.push((value as f64 - info.offset as f64) * info.scale_per_unit());
                }
                last = pair[1];
            }
            samples
        });
        Capture {
            seconds_per_sample: column_time / SAMPLES_PER_COLUMN as f64,
            start: self.first as f64 * column_time,
            channels,
        }
    }
}

/// The horizontal positions (in divisions, at the zoomed time base) to read a capture at:
/// screens of 12 divisions that overlap by one, from `-limit` to `limit`.
pub fn positions(limit: f64) -> Vec<f64> {
    let mut positions = Vec::new();
    let mut position = -limit + 6.0;
    while position < limit - 6.0 {
        positions.push(position);
        position += 11.0;
    }
    positions.push(limit - 6.0);
    positions
}

impl Capture {
    /// Columns: time relative to the trigger, then one voltage column per channel with data.
    pub fn csv(&self) -> String {
        use std::fmt::Write;
        let mut out = String::from("time_s");
        let channels: Vec<_> = self.channels.iter().filter(|ch| !ch.is_empty()).collect();
        for (name, ch) in ["ch1_v", "ch2_v"].iter().zip(&self.channels) {
            if !ch.is_empty() {
                let _ = write!(out, ",{name}");
            }
        }
        out.push('\n');
        for i in 0..channels.iter().map(|ch| ch.len()).max().unwrap_or(0) {
            let _ = write!(out, "{:e}", self.start + i as f64 * self.seconds_per_sample);
            for ch in &channels {
                let _ = write!(out, ",{}", ch[i]);
            }
            out.push('\n');
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::data::units::{Time, Voltage};

    /// What the oscilloscope shows of a stored ramp at a position: the two samples of each
    /// column, the higher one first.
    fn screen(memory: &[i8], h_offset: i64) -> Vec<u8> {
        (0..SAMPLES as i64)
            .flat_map(|i| {
                let column = h_offset + i - WEIRD_OFFSET as i64 + memory.len() as i64 / 4;
                let a = memory[(2 * column) as usize];
                let b = memory[(2 * column + 1) as usize];
                [a.max(b) as u8, a.min(b) as u8]
            })
            .collect()
    }

    #[test]
    fn screens_are_put_back_together_in_order() {
        // 1600 samples: a triangle, so there are rising and falling parts
        let memory: Vec<i8> = (0..1600)
            .map(|i: i32| ((i % 200) - 100).abs() as i8 - 50)
            .collect();
        let limit = 10.0;
        let mut assembly = Assembly::new(-249, 500);
        let positions = positions(limit);
        assert_eq!(positions, [-4.0, 4.0]);
        for position in positions {
            let h_offset = (position * GRID_DIV_SIZE) as i64;
            assembly.add(0, h_offset, &screen(&memory, h_offset));
        }
        // the screens overlap by four divisions here, and agree
        assert_eq!((assembly.overlapping, assembly.differing), (100, 0));

        let mut head = DataHeader::default();
        head.time_base.scale = Time(25e-6);
        head.channels[0].scale = Voltage(25.0);
        head.channels[0].offset = 10;
        let capture = assembly.finish(&head);
        assert_eq!(capture.seconds_per_sample, 0.5e-6);
        assert!((capture.start + 249e-6).abs() < 1e-12);
        assert!(capture.channels[1].is_empty());
        // the columns -249..=250 are the samples 302..1302 of the memory
        let per_unit = head.channels[0].scale_per_unit();
        let expected: Vec<f64> = memory[302..1302]
            .iter()
            .map(|&v| (v as f64 - 10.0) * per_unit)
            .collect();
        let found = &capture.channels[0];
        assert_eq!(found.len(), expected.len());
        // on a slope the samples come out in their order
        assert_eq!(found[10..90], expected[10..90]);
        assert_eq!(found[110..190], expected[110..190]);
        // everywhere, each column has its own two values (at a turn their order is a guess)
        for (found, expected) in found.chunks(2).zip(expected.chunks(2)) {
            let sorted = |pair: &[f64]| (pair[0].min(pair[1]), pair[0].max(pair[1]));
            assert_eq!(sorted(found), sorted(expected));
        }
        assert!(
            capture.csv().starts_with("time_s,ch1_v\n-2.49e-4,"),
            "{}",
            &capture.csv()[..40]
        );
    }

    #[test]
    fn positions_cover_the_whole_range() {
        let positions = positions(80.0);
        assert_eq!(
            (positions[0], positions[positions.len() - 1]),
            (-74.0, 74.0)
        );
        assert!(positions.windows(2).all(|pair| pair[1] - pair[0] <= 11.0));
    }
}
