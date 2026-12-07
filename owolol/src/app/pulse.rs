//! Pulse test of a piezo with the generator's square wave: every edge is a step that makes the
//! piezo ring. From the other channel: how the resonance dies out (its Q without a sweep), and
//! how long the pulse takes to arrive at a second piezo.

use super::{measure, sweep_ui::number, tools::Tools, OscilloscopeUiState};
use crate::optional_sender::OptionalSender;
use egui::{TextEdit, Ui};
use owowon::{
    data::{
        awg::{AwgConfig, AwgMode},
        head::{Channel, TriggerEdge},
        units::{Frequency, Time, Voltage},
    },
    export::{seconds_per_sample, WEIRD_OFFSET},
    OscilloscopeRunCommand,
};
use std::f64::consts::PI;

pub struct PulseUi {
    /// the channel on the generator's signal
    drive: Channel,
    rate: String,
    amplitude: String,
    /// of the resonance, for when the time base is too slow to show it
    frequency: String,
    /// time after the pulse in which nothing counts as its arrival: electrical crosstalk
    skip_us: String,
    distance_mm: String,
    /// the last frequency that was read from the waveform
    seen_frequency: Option<f64>,
    message: Option<String>,
    /// where the pulse arrives, in screen units from the center, for a line in the plot
    pub marker: Option<f64>,
}

impl Default for PulseUi {
    fn default() -> Self {
        Self {
            drive: Channel::Ch1,
            rate: "20".into(),
            amplitude: "2".into(),
            frequency: String::new(),
            skip_us: "0".into(),
            distance_mm: String::new(),
            seen_frequency: None,
            message: None,
            marker: None,
        }
    }
}

/// Q of a resonance from how long it rings: the amplitude falls to 1/e in Q / (pi f).
pub fn q_factor(frequency: f64, tau: f64) -> f64 {
    PI * frequency * tau
}

impl PulseUi {
    pub fn panel(
        &mut self,
        ui: &mut Ui,
        state: &OscilloscopeUiState,
        tools: &Tools,
        command_tx: &OptionalSender<OscilloscopeRunCommand>,
    ) {
        let field = |ui: &mut Ui, label: &str, text: &mut String, hint: &str| {
            ui.horizontal(|ui| {
                ui.add_sized([86.0, 20.0], egui::Label::new(label));
                ui.add(TextEdit::singleline(text).desired_width(f32::INFINITY))
                    .on_hover_text(hint);
            });
        };
        ui.horizontal(|ui| {
            ui.label("Drive on");
            ui.selectable_value(&mut self.drive, Channel::Ch1, "CH1");
            ui.selectable_value(&mut self.drive, Channel::Ch2, "CH2");
        });
        field(
            ui,
            "Rate (Hz)",
            &mut self.rate,
            "Steps per second: slow enough for the ringing to die out in between",
        );
        field(
            ui,
            "Amplitude",
            &mut self.amplitude,
            "Amplitude of the square wave, in volts",
        );
        if ui
            .button("Set up")
            .on_hover_text(
                "Sets the generator to this square wave and the trigger to the rising edge on \
                 the drive channel. Then pick the scales with the knobs.",
            )
            .clicked()
        {
            match (number(&self.rate, "Hz"), number(&self.amplitude, "V")) {
                (Some(rate), Some(amplitude)) if rate > 0.0 && amplitude > 0.0 => {
                    command_tx.set_awg_config(AwgConfig {
                        enabled: true,
                        mode: AwgMode::Square,
                        frequency: Frequency(rate),
                        amplitude: Voltage(amplitude),
                        offset: Voltage(0.0),
                    });
                    for channel in [Channel::Ch1, Channel::Ch2] {
                        command_tx.set_channel_display(channel, true);
                    }
                    command_tx.set_trigger_source(self.drive);
                    command_tx.set_trigger_edge(TriggerEdge::Rising);
                    command_tx.set_trigger_level(Voltage(0.0));
                    self.message = None;
                }
                _ => self.message = Some("rate and amplitude have to be numbers above 0".into()),
            }
        }
        if let Some(message) = &self.message {
            ui.small(message);
        }

        let response = match self.drive {
            Channel::Ch1 => 1,
            Channel::Ch2 => 0,
        };
        let dt = seconds_per_sample(&state.captured_head[response]);
        // the trigger point, as a screen column
        let trigger = (WEIRD_OFFSET - state.captured_head[response].time_base.h_offset as f64)
            .clamp(0.0, 299.0) as usize;
        let values = tools.values(response, state);
        let per_column = if values.len() == 300 { 1 } else { 2 };
        let columns: Vec<(f64, f64)> = values
            .chunks(per_column)
            .map(|column| {
                (
                    column[0].max(column[column.len() - 1]),
                    column[0].min(column[column.len() - 1]),
                )
            })
            .collect();

        ui.separator();
        ui.strong("Ring-down");
        field(ui, "Resonance", &mut self.frequency, "Frequency of the resonance, like 150k. Only needed while the time base is too slow to show the single periods.");
        match measure::ring_down(&columns, dt, trigger) {
            Some(ring) => {
                if ring.frequency.is_some() {
                    self.seen_frequency = ring.frequency;
                }
                ui.label(format!("Decay to 1/e in {}", Time(ring.tau)));
                let entered = number(&self.frequency, "Hz").filter(|f| *f > 0.0);
                let frequency = [
                    (ring.frequency, "read from the waveform"),
                    (entered, "as entered"),
                    (self.seen_frequency, "read earlier"),
                ]
                .into_iter()
                .find_map(|(frequency, how)| Some((frequency?, how)));
                match frequency {
                    Some((frequency, how)) => {
                        ui.label(format!("Frequency {} ({how})", Frequency(frequency)));
                        ui.label(format!("Q = {:.0}", q_factor(frequency, ring.tau)));
                    }
                    None => {
                        ui.small("For Q: enter the resonance, or show a few periods with a faster time base once.");
                    }
                }
            }
            None => {
                ui.small("No decaying oscillation after the trigger point on the other channel.");
            }
        }

        ui.separator();
        ui.strong("Time of flight");
        field(
            ui,
            "Skip (µs)",
            &mut self.skip_us,
            "Ignore this long after the pulse: what couples over electrically arrives at once",
        );
        field(
            ui,
            "Distance (mm)",
            &mut self.distance_mm,
            "Between the two piezos, for the speed of sound",
        );
        let skip = number(&self.skip_us, "µs").unwrap_or(0.0).max(0.0) * 1e-6;
        let volts = tools.volts(response, state);
        let from = trigger + (skip / dt).round() as usize;
        self.marker = None;
        match measure::arrival(&volts, trigger, from) {
            Some(index) => {
                let time = (index - trigger) as f64 * dt;
                self.marker = Some(index as f64 - WEIRD_OFFSET);
                ui.label(format!("Arrives after {}", Time(time)));
                if let Some(distance) =
                    number(&self.distance_mm, "mm").filter(|d| *d > 0.0 && time > 0.0)
                {
                    ui.label(format!("Speed {:.0} m/s", distance * 1e-3 / time));
                }
            }
            None => {
                ui.small("Nothing arrives: needs a quiet stretch before the trigger point and a signal after it.");
            }
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn q_from_ring_down_time() {
        // 150 kHz that takes 3.18 ms to fall to 1/e
        assert!((super::q_factor(150e3, 3.183e-3) - 1500.0).abs() < 1.0);
    }
}
