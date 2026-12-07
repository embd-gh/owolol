//! Tools on the waveform: cursors, averaging, persistence, a math trace, reference waveforms and
//! a mask test. All of it works on the samples the oscilloscope sends for its screen.

use super::{
    analysis::{
        column_middles, preview_known, screen_points_of, screen_values, seconds_per_sample,
        settings_differ,
    },
    OscilloscopeUiState, CH1_COLOR, CH2_COLOR,
};
use egui::{Color32, ComboBox, DragValue, Response, Ui};
use egui_plot::{HLine, Line, LineStyle, PlotPoint, PlotPoints, PlotTransform, PlotUi, VLine};
use owowon::{
    consts::{GRID_DIV_SIZE, SAMPLES, SCREEN_BOTTOM, SCREEN_TOP},
    data::{
        head::{Channel, DataHeader},
        units::{Frequency, Time, Voltage},
    },
    scaled_number::ScaledNumber,
};
use std::collections::VecDeque;

const CHANNELS: [(Channel, Color32); 2] = [(Channel::Ch1, CH1_COLOR), (Channel::Ch2, CH2_COLOR)];
const CURSOR_COLOR: Color32 = Color32::from_rgb(235, 235, 235);
pub const MATH_COLOR: Color32 = Color32::from_rgb(200, 120, 255);
const MASK_COLOR: Color32 = Color32::from_rgb(110, 110, 125);
/// The mask allows the waveform to be this many screen columns early or late.
const MASK_COLUMNS: usize = 2;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CursorMode {
    #[default]
    Off,
    Time,
    Voltage,
    Both,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum MathOp {
    #[default]
    Off,
    Add,
    Subtract,
    Multiply,
    Integral,
    Derivative,
}

impl MathOp {
    const ALL: [(MathOp, &'static str); 6] = [
        (MathOp::Off, "Off"),
        (MathOp::Add, "CH1 + CH2"),
        (MathOp::Subtract, "CH1 − CH2"),
        (MathOp::Multiply, "CH1 × CH2"),
        (MathOp::Integral, "∫ CH1 dt"),
        (MathOp::Derivative, "d CH1 / dt"),
    ];

    fn name(self) -> &'static str {
        Self::ALL
            .iter()
            .find(|(op, _)| *op == self)
            .map_or("", |(_, name)| name)
    }

    /// The trace in its own unit, from the volts of the two channels.
    pub fn apply(
        self,
        ch1: &[f64],
        ch2: &[f64],
        seconds_per_sample: f64,
    ) -> Option<(Vec<f64>, &'static str)> {
        let both = |f: fn(f64, f64) -> f64| -> Option<Vec<f64>> {
            (!ch1.is_empty() && ch1.len() == ch2.len())
                .then(|| ch1.iter().zip(ch2).map(|(&a, &b)| f(a, b)).collect())
        };
        match self {
            MathOp::Off => None,
            MathOp::Add => Some((both(|a, b| a + b)?, "V")),
            MathOp::Subtract => Some((both(|a, b| a - b)?, "V")),
            MathOp::Multiply => Some((both(|a, b| a * b)?, "V²")),
            MathOp::Integral if !ch1.is_empty() => {
                // without the mean, or any offset would make it a ramp
                let mean = ch1.iter().sum::<f64>() / ch1.len() as f64;
                let mut sum = 0.0;
                let trace = ch1.iter().map(|v| {
                    sum += (v - mean) * seconds_per_sample;
                    sum
                });
                Some((trace.collect(), "Vs"))
            }
            MathOp::Derivative if ch1.len() > 2 => {
                let last = ch1.len() - 1;
                let trace = (0..=last).map(|i| {
                    let (a, b) = (i.saturating_sub(1), (i + 1).min(last));
                    (ch1[b] - ch1[a]) / ((b - a) as f64 * seconds_per_sample)
                });
                Some((trace.collect(), "V/s"))
            }
            _ => None,
        }
    }
}

/// The smallest scale per division, in steps of 1, 2 and 5, at which `largest` stays within 3
/// divisions of the center.
fn scale_for(largest: f64) -> f64 {
    if !(largest > 0.0 && largest.is_finite()) {
        return 1.0;
    }
    let decade = 10f64.powf((largest / 3.0).log10().floor());
    [1.0, 2.0, 5.0, 10.0]
        .into_iter()
        .map(|step| step * decade)
        .find(|scale| largest <= 3.0 * scale * (1.0 + 1e-9))
        .unwrap_or(10.0 * decade)
}

/// Lowest and highest value allowed in each screen column, from a reference waveform as
/// [`screen_values`]: its own extremes in the columns nearby, widened by `tolerance` screen units.
fn mask_band(reference: &[f64], tolerance: f64) -> Vec<(f64, f64)> {
    let per_column = if reference.len() != SAMPLES { 2 } else { 1 };
    let columns: Vec<&[f64]> = reference.chunks(per_column).collect();
    (0..columns.len())
        .map(|i| {
            let near =
                &columns[i.saturating_sub(MASK_COLUMNS)..(i + MASK_COLUMNS + 1).min(columns.len())];
            let (low, high) = near
                .iter()
                .flat_map(|column| column.iter())
                .fold((f64::MAX, f64::MIN), |(low, high), &v| {
                    (low.min(v), high.max(v))
                });
            (low - tolerance, high + tolerance)
        })
        .collect()
}

fn within_mask(values: &[f64], band: &[(f64, f64)]) -> bool {
    let per_column = if values.len() != SAMPLES { 2 } else { 1 };
    values
        .chunks(per_column)
        .zip(band)
        .all(|(column, (low, high))| column.iter().all(|v| (*low..=*high).contains(v)))
}

struct Averaged {
    values: Vec<f64>,
    frames: u32,
    settings: DataHeader,
}

struct Reference {
    settings: DataHeader,
    values: Vec<f64>,
}

pub struct Tools {
    pub cursors: CursorMode,
    /// the channel the voltage cursors are read in
    cursor_channel: Channel,
    /// screen units, `x` from the center
    cursor_x: [f64; 2],
    cursor_y: [f64; 2],
    /// the cursor that follows the pointer: (is a time cursor, which of the two)
    dragged: Option<(bool, usize)>,

    /// number of frames the waveform is averaged over; 1 is off
    pub average: u32,
    averaged: [Option<Averaged>; 2],
    /// number of earlier frames that stay visible
    pub persistence: u32,
    trails: [VecDeque<Vec<[f64; 2]>>; 2],

    pub math: MathOp,
    reference: [Option<Reference>; 2],
    mask: bool,
    /// in divisions
    mask_tolerance: f64,
    stop_on_fail: bool,
    passed: u32,
    failed: u32,
}

impl Default for Tools {
    fn default() -> Self {
        Self {
            cursors: CursorMode::Off,
            cursor_channel: Channel::Ch1,
            cursor_x: [-2.0 * GRID_DIV_SIZE, 2.0 * GRID_DIV_SIZE],
            cursor_y: [-GRID_DIV_SIZE, GRID_DIV_SIZE],
            dragged: None,
            average: 1,
            averaged: [None, None],
            persistence: 0,
            trails: Default::default(),
            math: MathOp::Off,
            reference: [None, None],
            mask: false,
            mask_tolerance: 0.4,
            stop_on_fail: false,
            passed: 0,
            failed: 0,
        }
    }
}

impl Tools {
    /// Takes a new frame in. Returns whether the acquisition is to be stopped: the mask test
    /// failed and was set to stop on that.
    pub fn on_frame(&mut self, state: &OscilloscopeUiState) -> bool {
        let (mut checked, mut failed) = (false, false);
        for (ch, (channel, _)) in CHANNELS.into_iter().enumerate() {
            let values = screen_values([&state.ch1_data, &state.ch2_data][ch]);
            let settings = state.captured_head[ch];

            // other settings are another picture: start over
            let stale = self.averaged[ch].as_ref().is_none_or(|averaged| {
                averaged.values.len() != values.len()
                    || settings_differ(channel, &averaged.settings, &settings)
            });
            if stale {
                self.trails[ch].clear();
                self.averaged[ch] = Some(Averaged {
                    values: vec![0.0; values.len()],
                    frames: 0,
                    settings,
                });
            }
            let averaged = self.averaged[ch].as_mut().expect("just set");
            averaged.frames = (averaged.frames + 1).min(self.average.max(1));
            for (average, value) in averaged.values.iter_mut().zip(&values) {
                *average += (value - *average) / averaged.frames as f64;
            }

            if self.persistence > 0 && !values.is_empty() {
                self.trails[ch].push_back(screen_points_of(&values));
            }
            // the newest one is the waveform itself
            while self.trails[ch].len() > self.persistence as usize + 1 {
                self.trails[ch].pop_front();
            }
            if self.persistence == 0 {
                self.trails[ch].clear();
            }

            if let Some(reference) = self.reference[ch].as_ref().filter(|_| self.mask) {
                if !values.is_empty()
                    && values.len() == reference.values.len()
                    && !settings_differ(channel, &reference.settings, &settings)
                {
                    let band = mask_band(&reference.values, self.mask_tolerance * GRID_DIV_SIZE);
                    checked = true;
                    failed |= !within_mask(&values, &band);
                }
            }
        }
        if checked {
            *(if failed {
                &mut self.failed
            } else {
                &mut self.passed
            }) += 1;
        }
        failed && self.stop_on_fail
    }

    /// The waveform of a channel in screen units as [`screen_values`], averaged if that is on.
    pub fn values(&self, ch: usize, state: &OscilloscopeUiState) -> Vec<f64> {
        match &self.averaged[ch] {
            Some(averaged) if self.average > 1 && averaged.frames > 0 => averaged.values.clone(),
            _ => screen_values([&state.ch1_data, &state.ch2_data][ch]),
        }
    }

    /// One voltage per screen column of a channel, empty if it is off.
    pub fn volts(&self, ch: usize, state: &OscilloscopeUiState) -> Vec<f64> {
        let info = &state.captured_head[ch].channels[ch];
        column_middles(&self.values(ch, state))
            .into_iter()
            .map(|y| (y - info.offset as f64) * info.scale_per_unit())
            .collect()
    }

    /// The math trace as points on the screen, and what a division of it is.
    fn math_trace(&self, state: &OscilloscopeUiState) -> Option<(Vec<[f64; 2]>, String)> {
        let dt = seconds_per_sample(&state.captured_head[0]);
        let (trace, unit) = self
            .math
            .apply(&self.volts(0, state), &self.volts(1, state), dt)?;
        let scale = scale_for(
            trace
                .iter()
                .fold(0.0, |largest: f64, v| largest.max(v.abs())),
        );
        let points = trace
            .iter()
            .enumerate()
            .map(|(i, v)| {
                [
                    i as f64 - owowon::export::WEIRD_OFFSET,
                    v / scale * GRID_DIV_SIZE,
                ]
            })
            .collect();
        Some((
            points,
            format!("{}: {}{unit}/div", self.math.name(), ScaledNumber(scale)),
        ))
    }

    /// Everything that goes behind and beside the live waveforms.
    pub fn draw(&self, plot_ui: &mut PlotUi, state: &OscilloscopeUiState) {
        for (ch, (channel, color)) in CHANNELS.into_iter().enumerate() {
            if let Some(reference) = &self.reference[ch] {
                let place = |point| preview_known(point, channel, &reference.settings, &state.head);
                if self.mask {
                    let band = mask_band(&reference.values, self.mask_tolerance * GRID_DIV_SIZE);
                    for edge in [|b: &(f64, f64)| b.0, |b: &(f64, f64)| b.1] {
                        let points: PlotPoints = band
                            .iter()
                            .enumerate()
                            .map(|(i, b)| {
                                let y = edge(b).clamp(SCREEN_BOTTOM, SCREEN_TOP);
                                [i as f64 - owowon::export::WEIRD_OFFSET, y]
                            })
                            .filter_map(place)
                            .collect();
                        plot_ui.line(Line::new(points).color(MASK_COLOR));
                    }
                }
                let points: PlotPoints = screen_points_of(&reference.values)
                    .into_iter()
                    .filter_map(place)
                    .collect();
                plot_ui.line(
                    Line::new(points)
                        .color(color.gamma_multiply(0.5))
                        .style(LineStyle::dashed_dense())
                        .name(format!("{channel} reference")),
                );
            }

            let trails = &self.trails[ch];
            for trail in trails.iter().take(trails.len().saturating_sub(1)) {
                plot_ui.line(Line::new(trail.clone()).color(color.gamma_multiply(0.22)));
            }
        }

        if let Some((points, _)) = self.math_trace(state) {
            plot_ui.line(Line::new(points).color(MATH_COLOR).name("Math"));
        }

        let (time, voltage) = self.shown_cursors();
        for x in self.cursor_x.into_iter().filter(|_| time) {
            plot_ui.vline(
                VLine::new(x)
                    .color(CURSOR_COLOR)
                    .style(LineStyle::dashed_loose()),
            );
        }
        for y in self.cursor_y.into_iter().filter(|_| voltage) {
            plot_ui.hline(
                HLine::new(y)
                    .color(CURSOR_COLOR)
                    .style(LineStyle::dashed_loose()),
            );
        }
    }

    fn shown_cursors(&self) -> (bool, bool) {
        (
            matches!(self.cursors, CursorMode::Time | CursorMode::Both),
            matches!(self.cursors, CursorMode::Voltage | CursorMode::Both),
        )
    }

    /// Dragging in the plot moves the cursor that was nearest when the drag started.
    pub fn drag(&mut self, response: &Response, transform: &PlotTransform) {
        let (time, voltage) = self.shown_cursors();
        let Some(pointer) = response.interact_pointer_pos().filter(|_| time || voltage) else {
            self.dragged = None;
            return;
        };
        if response.drag_started() {
            let distance = |is_time: bool, value: f64| {
                let at = transform.position_from_point(&PlotPoint::new(value, value));
                if is_time {
                    (at.x - pointer.x).abs()
                } else {
                    (at.y - pointer.y).abs()
                }
            };
            let times = self.cursor_x.iter().enumerate().filter(|_| time);
            let voltages = self.cursor_y.iter().enumerate().filter(|_| voltage);
            self.dragged = times
                .map(|(i, &x)| (distance(true, x), (true, i)))
                .chain(voltages.map(|(i, &y)| (distance(false, y), (false, i))))
                .min_by(|a, b| a.0.total_cmp(&b.0))
                .map(|(_, cursor)| cursor);
        }
        if let Some((is_time, i)) = self.dragged.filter(|_| response.dragged()) {
            let point = transform.value_from_position(pointer);
            if is_time {
                self.cursor_x[i] = point.x.clamp(-150.0, 150.0);
            } else {
                self.cursor_y[i] = point.y.clamp(-125.0, 125.0);
            }
        }
        if response.drag_stopped() {
            self.dragged = None;
        }
    }

    /// The lines of text shown in the corner of the plot.
    pub fn readout(&self, state: &OscilloscopeUiState) -> Vec<(String, Color32)> {
        let mut lines = Vec::new();
        let head = &state.head;
        let (time, voltage) = self.shown_cursors();
        if time {
            let dt = seconds_per_sample(head);
            let [a, b] = self
                .cursor_x
                .map(|x| (x + head.time_base.h_offset as f64) * dt);
            let mut line = format!("t1 {}   t2 {}   Δt {}", Time(a), Time(b), Time(b - a));
            if a != b {
                line += &format!("   1/Δt {}", Frequency(1.0 / (b - a).abs()));
            }
            lines.push((line, CURSOR_COLOR));
        }
        if voltage {
            let info = head.channel(self.cursor_channel);
            let [a, b] = self
                .cursor_y
                .map(|y| (y - info.offset as f64) * info.scale_per_unit());
            lines.push((
                format!(
                    "{}: V1 {}   V2 {}   ΔV {}",
                    self.cursor_channel,
                    Voltage(a),
                    Voltage(b),
                    Voltage(b - a)
                ),
                CURSOR_COLOR,
            ));
        }
        if let Some((_, text)) = self.math_trace(state) {
            lines.push((text, MATH_COLOR));
        }
        if self.mask {
            let text = if self.reference.iter().all(Option::is_none) {
                "Mask: store a reference first".to_owned()
            } else {
                format!("Mask: {} passed, {} failed", self.passed, self.failed)
            };
            let color = if self.failed > 0 {
                Color32::from_rgb(255, 90, 90)
            } else {
                Color32::from_rgb(120, 220, 140)
            };
            lines.push((text, color));
        }
        lines
    }

    /// The controls in the side panel.
    pub fn panel(&mut self, ui: &mut Ui, state: &OscilloscopeUiState) {
        ui.horizontal(|ui| {
            ui.label("Cursors");
            for (mode, text) in [
                (CursorMode::Off, "Off"),
                (CursorMode::Time, "Time"),
                (CursorMode::Voltage, "Volt"),
                (CursorMode::Both, "Both"),
            ] {
                ui.selectable_value(&mut self.cursors, mode, text);
            }
        });
        if self.shown_cursors().1 {
            ui.horizontal(|ui| {
                ui.label("Voltage of");
                ui.selectable_value(&mut self.cursor_channel, Channel::Ch1, "CH1");
                ui.selectable_value(&mut self.cursor_channel, Channel::Ch2, "CH2");
            });
        }
        if self.cursors != CursorMode::Off {
            ui.small("Drag in the waveform to move the nearest cursor.");
        }

        ui.horizontal(|ui| {
            ui.label("Average");
            ui.add(DragValue::new(&mut self.average).clamp_range(1..=256))
                .on_hover_text(
                    "Number of frames the waveform is averaged over, to see a repeating signal \
                     through the noise. 1 is off. Needs a stable trigger.",
                );
            ui.label("Persist");
            ui.add(DragValue::new(&mut self.persistence).clamp_range(0..=50))
                .on_hover_text("Number of earlier frames that stay visible, dimmed. 0 is off.");
        });

        ui.horizontal(|ui| {
            ui.label("Math");
            ComboBox::from_id_source("math")
                .selected_text(self.math.name())
                .show_ui(ui, |ui| {
                    for (op, name) in MathOp::ALL {
                        ui.selectable_value(&mut self.math, op, name);
                    }
                });
        });

        ui.horizontal(|ui| {
            ui.label("Reference");
            if ui
                .button("Store")
                .on_hover_text(
                    "Keep the waveforms as they are now, dashed, to compare what comes after \
                     with them",
                )
                .clicked()
            {
                for ch in 0..2 {
                    let values = self.values(ch, state);
                    self.reference[ch] = (!values.is_empty()).then(|| Reference {
                        settings: state.captured_head[ch],
                        values,
                    });
                }
                (self.passed, self.failed) = (0, 0);
            }
            if self.reference.iter().any(Option::is_some) && ui.button("Clear").clicked() {
                self.reference = [None, None];
            }
        });

        ui.horizontal(|ui| {
            if ui
                .checkbox(&mut self.mask, "Mask ±")
                .on_hover_text(
                    "Count the frames that stay within this distance of the reference (passed) \
                     and the ones that do not (failed). The scales have to stay as they were \
                     when the reference was stored.",
                )
                .changed()
            {
                (self.passed, self.failed) = (0, 0);
            }
            ui.add(
                DragValue::new(&mut self.mask_tolerance)
                    .clamp_range(0.05..=4.0)
                    .speed(0.05)
                    .suffix(" div"),
            );
            ui.checkbox(&mut self.stop_on_fail, "stop on fail")
                .on_hover_text("Stop the acquisition at the first frame that fails, to look at it");
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn math_traces() {
        let (ch1, ch2) = ([1.0, 2.0, 4.0], [1.0, 1.0, 1.0]);
        assert_eq!(
            MathOp::Add.apply(&ch1, &ch2, 1.0).unwrap().0,
            [2.0, 3.0, 5.0]
        );
        assert_eq!(
            MathOp::Subtract.apply(&ch1, &ch2, 1.0).unwrap().0,
            [0.0, 1.0, 3.0]
        );
        assert_eq!(
            MathOp::Multiply.apply(&ch1, &ch2, 1.0),
            Some((ch1.to_vec(), "V²"))
        );
        // slope of 1 V and 2 V per sample of 0.5 s; at the ends between the last two samples
        assert_eq!(
            MathOp::Derivative.apply(&ch1, &[], 0.5).unwrap().0,
            [2.0, 3.0, 4.0]
        );
        // the integral of a signal without its mean ends where it started
        let integral = MathOp::Integral
            .apply(&[1.0, 3.0, 1.0, 3.0], &[], 0.5)
            .unwrap()
            .0;
        assert_eq!(integral, [-0.5, 0.0, -0.5, 0.0]);
        // two channels are needed, and both with data
        assert_eq!(MathOp::Add.apply(&ch1, &[], 1.0), None);
        assert_eq!(MathOp::Off.apply(&ch1, &ch2, 1.0), None);
    }

    #[test]
    fn math_scale_keeps_the_trace_on_the_screen() {
        assert_eq!(scale_for(2.9), 1.0);
        assert_eq!(scale_for(3.1), 2.0);
        assert_eq!(scale_for(14.0), 5.0);
        assert!((scale_for(0.16) - 0.1).abs() < 1e-12);
        assert_eq!(scale_for(0.0), 1.0);
    }

    #[test]
    fn mask_allows_the_tolerance_and_a_little_shift() {
        // a step from 0 to 50 at column 150
        let reference: Vec<f64> = (0..SAMPLES)
            .map(|i| if i < 150 { 0.0 } else { 50.0 })
            .collect();
        let band = mask_band(&reference, 5.0);
        assert_eq!(band[0], (-5.0, 5.0));
        assert_eq!(band[149], (-5.0, 55.0));

        let shifted = |by: usize, extra: f64| -> Vec<f64> {
            (0..SAMPLES)
                .map(|i| if i < 150 + by { extra } else { 50.0 + extra })
                .collect()
        };
        assert!(within_mask(&reference, &band));
        assert!(within_mask(&shifted(2, 4.0), &band));
        // too far off in height, or too late
        assert!(!within_mask(&shifted(0, 6.0), &band));
        assert!(!within_mask(&shifted(4, 0.0), &band));
    }

    #[test]
    fn frames_are_averaged_until_the_settings_change() {
        let mut state = OscilloscopeUiState::default();
        for head in &mut state.captured_head {
            head.time_base.scale.0 = 1e-3;
            head.channels[0].scale.0 = 1.0;
        }
        let mut tools = Tools {
            average: 4,
            ..Default::default()
        };
        for value in [10u8, 20, 30, 40] {
            state.ch1_data = vec![value; SAMPLES];
            tools.on_frame(&state);
        }
        assert_eq!(tools.values(0, &state)[0], 25.0);
        assert!(tools.values(1, &state).is_empty());

        // a different scale: the average starts again with the new frame
        state.captured_head[0].channels[0].scale.0 = 2.0;
        tools.on_frame(&state);
        assert_eq!(tools.values(0, &state)[0], 40.0);

        // without averaging it is the frame itself
        tools.average = 1;
        state.ch1_data = vec![7; SAMPLES];
        assert_eq!(tools.values(0, &state)[0], 7.0);
    }
}
