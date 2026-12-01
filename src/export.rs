//! Conversion of the on-screen samples to volts and CSV.

use crate::{
    consts::{GRID_DIV_COUNT_HORIZONTAL, GRID_DIV_SIZE, SAMPLES},
    data::head::{ChannelInfo, DataHeader},
};
use std::fmt::Write;

/// Sample index that sits at the horizontal center of the screen.
pub const WEIRD_OFFSET: f64 = GRID_DIV_SIZE * GRID_DIV_COUNT_HORIZONTAL / 2.0 - 1.0;

/// On-screen samples in screen units (25 per grid division).
pub fn raw_samples(data: &[u8]) -> Vec<f64> {
    if data.len() != SAMPLES {
        // two values per screen column, its maximum and minimum (seen on a HDS272S)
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

#[cfg(test)]
mod tests {
    use super::*;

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
