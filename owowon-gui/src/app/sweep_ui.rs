//! Frequency sweep for testing piezo elements: settings and results in the side panel, and the
//! plots of magnitude and phase.

use crate::optional_sender::OptionalSender;
use egui::{Color32, RichText, TextEdit, Ui};
use egui_plot::{Line, Plot, PlotPoints, Points};
use owowon::{
    data::{head::Channel, units::Frequency},
    scaled_number::ScaledNumber,
    sweep::{self, SweepConfig, SweepEvent, SweepPoint},
    OscilloscopeRunCommand, OscilloscopeRunSetting,
};
use std::time::Duration;

const CURVE_COLOR: Color32 = Color32::from_rgb(120, 220, 140);
const REFERENCE_COLOR: Color32 = Color32::from_gray(130);
const UNCERTAIN_COLOR: Color32 = Color32::from_rgb(255, 90, 90);

pub struct SweepUi {
    start: String,
    stop: String,
    points: String,
    amplitude: String,
    settle_ms: String,
    resistor: String,
    logarithmic: bool,
    /// the channel on the generator's signal
    reference: Channel,
    /// show the impedance (set-up with a series resistor) instead of the gain
    impedance: bool,

    /// show the sweep plots below the waveform
    pub show: bool,
    running: bool,
    total: usize,
    /// whether the frequency axis of `measured` is logarithmic
    measured_logarithmic: bool,
    measured: Vec<SweepPoint>,
    /// an earlier sweep to compare with, for example the same piezo before mounting it
    kept: Vec<SweepPoint>,
    /// about the settings, or about saving
    message: Option<String>,
}

impl Default for SweepUi {
    fn default() -> Self {
        Self {
            start: "30k".into(),
            stop: "50k".into(),
            points: "201".into(),
            amplitude: "2".into(),
            settle_ms: "100".into(),
            resistor: "1k".into(),
            logarithmic: false,
            reference: Channel::Ch1,
            impedance: false,
            show: false,
            running: false,
            total: 0,
            measured_logarithmic: false,
            measured: Vec::new(),
            kept: Vec::new(),
            message: None,
        }
    }
}

/// "30k", "30kHz", "1.5" -> the number, with `unit` optional.
fn number(text: &str, unit: &str) -> Option<f64> {
    let text = text.trim();
    let text = text
        .strip_suffix(unit)
        .or_else(|| text.strip_suffix(&unit.to_lowercase()))
        .unwrap_or(text)
        .trim();
    text.parse::<ScaledNumber>()
        .ok()
        .map(|n| n.0)
        .filter(|n| n.is_finite())
}

fn ohms(value: f64) -> String {
    format!("{}Ω", ScaledNumber(value))
}

impl SweepUi {
    pub fn on_event(&mut self, event: SweepEvent) {
        match event {
            SweepEvent::Point(point) => self.measured.push(point),
            SweepEvent::Finished => self.running = false,
        }
    }

    /// The connection is gone, and a sweep with it.
    pub fn stopped(&mut self) {
        self.running = false;
    }

    fn series_resistor(&self) -> Option<f64> {
        self.impedance
            .then(|| number(&self.resistor, "Ω"))
            .flatten()
            .filter(|&r| r > 0.0)
    }

    fn config(&self) -> Result<SweepConfig, String> {
        let field = |text: &str, unit: &str, what: &str| {
            number(text, unit).ok_or(format!("the {what} is not a number"))
        };
        let config = SweepConfig {
            start: field(&self.start, "Hz", "start frequency")?,
            stop: field(&self.stop, "Hz", "stop frequency")?,
            points: self
                .points
                .trim()
                .parse()
                .map_err(|_| "the number of points is not a whole number")?,
            logarithmic: self.logarithmic,
            amplitude: field(&self.amplitude, "V", "amplitude")?,
            settle: Duration::from_secs_f64(
                field(&self.settle_ms, "ms", "settle time")?.clamp(0.0, 10_000.0) / 1000.0,
            ),
            reference: self.reference,
        };
        config.frequencies()?;
        if self.impedance && self.series_resistor().is_none() {
            return Err("the series resistor is not a number above 0".into());
        }
        Ok(config)
    }

    pub fn panel(&mut self, ui: &mut Ui, command_tx: &OptionalSender<OscilloscopeRunCommand>) {
        let field = |ui: &mut Ui, label: &str, text: &mut String, hint: &str| {
            ui.horizontal(|ui| {
                ui.add_sized([86.0, 20.0], egui::Label::new(label));
                ui.add(TextEdit::singleline(text).desired_width(f32::INFINITY))
                    .on_hover_text(hint);
            });
        };
        ui.add_enabled_ui(!self.running, |ui| {
            field(ui, "Start", &mut self.start, "Lowest frequency, like 30k");
            field(ui, "Stop", &mut self.stop, "Highest frequency, like 50k");
            field(
                ui,
                "Points",
                &mut self.points,
                "Number of frequencies to measure",
            );
            field(
                ui,
                "Amplitude",
                &mut self.amplitude,
                "Amplitude of the generator's sine, in volts",
            );
            field(
                ui,
                "Settle (ms)",
                &mut self.settle_ms,
                "Wait after each change of frequency, for the piezo to ring up",
            );
            ui.horizontal(|ui| {
                ui.checkbox(&mut self.logarithmic, "Log spacing");
                ui.label("Drive on");
                ui.selectable_value(&mut self.reference, Channel::Ch1, "CH1");
                ui.selectable_value(&mut self.reference, Channel::Ch2, "CH2");
            });
        });
        ui.horizontal(|ui| {
            ui.selectable_value(&mut self.impedance, false, "Transfer");
            ui.selectable_value(&mut self.impedance, true, "Impedance");
        });
        let (drive, other) = match self.reference {
            Channel::Ch1 => ("CH1", "CH2"),
            Channel::Ch2 => ("CH2", "CH1"),
        };
        if self.impedance {
            field(
                ui,
                "Resistor",
                &mut self.resistor,
                "The resistor between generator and piezo, in ohms, like 1k",
            );
            ui.small(format!(
                "Generator → resistor → piezo → ground. {drive} on the generator, {other} across the piezo."
            ));
        } else {
            ui.small(format!(
                "Generator to the driven piezo and {drive}. {other} on the receiving piezo."
            ));
        }

        ui.horizontal(|ui| {
            if self.running {
                if ui.button("Stop").clicked() {
                    command_tx.send(OscilloscopeRunSetting::StopSweep);
                }
                ui.label(format!("{} / {}", self.measured.len(), self.total));
            } else if ui.button("Start sweep").clicked() {
                self.start(command_tx);
            }
        });
        if let Some(message) = &self.message {
            ui.small(message);
        }

        for line in self.summary() {
            ui.label(line);
        }

        if !self.measured.is_empty() && !self.running {
            ui.horizontal(|ui| {
                if ui.button("Save CSV").clicked() {
                    self.message = Some(self.save());
                }
                if ui
                    .button("Keep")
                    .on_hover_text(
                        "Keep this curve in gray, to compare the next sweep with it: \
                         for example before and after mounting the piezo",
                    )
                    .clicked()
                {
                    self.kept = self.measured.clone();
                }
                if !self.kept.is_empty() && ui.button("Forget").clicked() {
                    self.kept.clear();
                }
            });
        }
    }

    /// Starts a sweep with the settings in the panel, or says what is wrong with them.
    pub fn start(&mut self, command_tx: &OptionalSender<OscilloscopeRunCommand>) {
        match self.config() {
            Ok(config) => {
                command_tx.send(OscilloscopeRunSetting::StartSweep(config));
                self.measured.clear();
                self.measured_logarithmic = config.logarithmic;
                self.total = config.points;
                self.running = true;
                self.show = true;
                self.message = None;
            }
            Err(problem) => self.message = Some(problem),
        }
    }

    /// The key figures of the sweep so far.
    fn summary(&self) -> Vec<String> {
        let uncertain = self.measured.iter().filter(|p| p.uncertain).count();
        let mut lines = Vec::new();
        if let Some(resistor) = self.series_resistor() {
            if let Some(found) = sweep::impedance_summary(&self.measured, resistor) {
                lines.push(format!(
                    "Resonance {} ({})",
                    Frequency(found.resonance.0),
                    ohms(found.resonance.1)
                ));
                lines.push(format!(
                    "Anti-resonance {} ({})",
                    Frequency(found.antiresonance.0),
                    ohms(found.antiresonance.1)
                ));
                if let Some(coupling) = found.coupling {
                    lines.push(format!("Coupling k = {coupling:.3}"));
                }
                match sweep::equivalent_circuit(&self.measured, resistor) {
                    Some(circuit) => {
                        lines.push(format!(
                            "C0 = {}F  ‖  R1 = {}",
                            ScaledNumber(circuit.c0),
                            ohms(circuit.r1)
                        ));
                        lines.push(format!(
                            "L1 = {}H, C1 = {}F",
                            ScaledNumber(circuit.l1),
                            ScaledNumber(circuit.c1)
                        ));
                        lines.push(format!("Q = {:.0}", circuit.q));
                    }
                    None if !self.running => lines.push(
                        "Equivalent circuit: needs a sweep from below the resonance to above \
                         the anti-resonance"
                            .into(),
                    ),
                    None => {}
                }
            }
        } else if let Some(found) = sweep::resonance(&self.measured) {
            lines.push(format!(
                "Peak {} at {:.1} dB",
                Frequency(found.frequency),
                found.gain_db
            ));
            lines.push(match found.q {
                Some(q) => format!("Q = {q:.1}"),
                None => "Q: the sweep does not reach 3 dB below the peak on both sides".into(),
            });
        }
        if uncertain > 0 {
            lines.push(format!(
                "{uncertain} uncertain points (red): signal cut off or too small"
            ));
        }
        lines
    }

    /// Returns a message for the user.
    fn save(&self) -> String {
        // shortcut: fixed name in the working directory, like the waveform CSV
        let secs = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());
        let path = std::env::current_dir()
            .unwrap_or_default()
            .join(format!("owowon-sweep-{secs}.csv"));
        match std::fs::write(&path, sweep::csv(&self.measured, self.series_resistor())) {
            Ok(()) => format!("saved {}", path.display()),
            Err(e) => format!("could not save {}: {e}", path.display()),
        }
    }

    /// Magnitude (gain in dB, or impedance) above, phase below, both over the frequency.
    pub fn plot(&self, ui: &mut Ui) {
        if self.measured.is_empty() && self.kept.is_empty() {
            ui.label(
                RichText::new("No sweep yet: set it up under \"Piezo sweep\" in the side panel.")
                    .weak(),
            );
            return;
        }

        let resistor = self.series_resistor();
        let height = ui.available_height();
        let spacing = ui.spacing().item_spacing.y;
        self.curve_plot(
            ui,
            "sweep_magnitude",
            height * 0.6 - spacing,
            // the impedance spans orders of magnitude: plotted as its logarithm
            move |point| match resistor {
                Some(resistor) => point.impedance(resistor).0.log10(),
                None => point.gain_db(),
            },
            move |y| match resistor {
                Some(_) => ohms(10f64.powf(y)),
                None => format!("{y:.1} dB"),
            },
        );
        self.curve_plot(
            ui,
            "sweep_phase",
            height * 0.4,
            move |point| match resistor {
                Some(resistor) => point.impedance(resistor).1,
                None => point.phase_deg(),
            },
            |y| format!("{y:.0}°"),
        );
    }

    /// One plot over the frequency: `y` is the value of a point, `text` how to write it.
    fn curve_plot(
        &self,
        ui: &mut Ui,
        id: &str,
        height: f32,
        y: impl Fn(&SweepPoint) -> f64,
        text: impl Fn(f64) -> String + Copy + 'static,
    ) {
        let logarithmic = self.measured_logarithmic;
        let hertz =
            move |x: f64| Frequency(if logarithmic { 10f64.powf(x) } else { x }).to_string();
        let curve = |points: &[SweepPoint], uncertain: bool| {
            points
                .iter()
                .filter(|p| p.uncertain == uncertain)
                .map(|p| {
                    let x = if logarithmic {
                        p.frequency.log10()
                    } else {
                        p.frequency
                    };
                    [x, y(p)]
                })
                .filter(|[_, y]| y.is_finite())
                .collect::<PlotPoints>()
        };

        Plot::new(id)
            .height(height)
            .allow_scroll(false)
            .link_axis("sweep", true, false)
            .x_axis_formatter(move |mark, _, _| hertz(mark.value))
            .y_axis_formatter(move |mark, _, _| text(mark.value))
            .label_formatter(move |_, point| format!("{}\n{}", hertz(point.x), text(point.y)))
            .show(ui, |plot_ui| {
                if !self.kept.is_empty() {
                    plot_ui.line(Line::new(curve(&self.kept, false)).color(REFERENCE_COLOR));
                }
                plot_ui.line(Line::new(curve(&self.measured, false)).color(CURVE_COLOR));
                plot_ui.points(
                    Points::new(curve(&self.measured, true))
                        .color(UNCERTAIN_COLOR)
                        .radius(2.5),
                );
            });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers_with_prefixes_and_optional_units() {
        assert_eq!(number("30k", "Hz"), Some(30e3));
        assert_eq!(number(" 1.5 kHz ", "Hz"), Some(1500.0));
        assert_eq!(number("2", "V"), Some(2.0));
        assert_eq!(number("100ms", "ms"), Some(100.0));
        assert_eq!(number("fast", "Hz"), None);
    }

    #[test]
    fn settings_are_checked_before_a_sweep_starts() {
        let mut ui = SweepUi::default();
        let config = ui.config().unwrap();
        assert_eq!(
            (config.start, config.stop, config.points),
            (30e3, 50e3, 201)
        );
        assert_eq!(config.settle, Duration::from_millis(100));

        ui.stop = "10k".into();
        assert!(ui.config().unwrap_err().contains("stop frequency"));
        ui.stop = "50k".into();
        ui.points = "many".into();
        assert!(ui.config().unwrap_err().contains("points"));
        ui.points = "50".into();
        ui.impedance = true;
        ui.resistor = "0".into();
        assert!(ui.config().unwrap_err().contains("resistor"));
        ui.resistor = "1k".into();
        assert_eq!(ui.series_resistor(), Some(1000.0));
        assert!(ui.config().is_ok());
    }
}
