//! Frequency sweep for testing piezo elements: settings and results in the side panel, and the
//! plots of magnitude and phase.

use crate::optional_sender::OptionalSender;
use egui::{Color32, RichText, TextEdit, Ui};
use egui_plot::{Legend, Line, LineStyle, MarkerShape, Plot, PlotPoints, Points};
use owowon::{
    data::{head::Channel, units::Frequency},
    scaled_number::ScaledNumber,
    sweep::{self, Peak, Resonances, ScriptStep, SweepConfig, SweepEvent, SweepPoint},
    OscilloscopeRunCommand, OscilloscopeRunSetting,
};
use std::{
    collections::VecDeque,
    time::{Duration, Instant},
};

const CURVE_COLOR: Color32 = Color32::from_rgb(120, 220, 140);
const KEPT_COLORS: [Color32; 4] = [
    Color32::from_gray(140),
    Color32::from_rgb(230, 150, 90),
    Color32::from_rgb(170, 130, 230),
    Color32::from_rgb(110, 190, 220),
];
const UNCERTAIN_COLOR: Color32 = Color32::from_rgb(255, 90, 90);
const BASELINE_COLOR: Color32 = Color32::from_gray(95);
const FIT_COLOR: Color32 = Color32::from_rgb(255, 170, 60);
const MARKER_COLOR: Color32 = Color32::from_gray(235);

/// How many resonances the table lists: the largest ones.
const LISTED_PEAKS: usize = 8;
/// Points of the fine sweep around a resonance.
const REFINE_POINTS: usize = 61;

/// An earlier sweep to compare with, for example the same piezo before mounting it.
struct Kept {
    name: String,
    points: Vec<SweepPoint>,
    visible: bool,
}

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
    /// by frequency
    measured: Vec<SweepPoint>,
    /// points of the sweep that is running
    received: usize,
    /// the resonances in `measured`
    found: Resonances,
    kept: Vec<Kept>,
    keep_name: String,
    /// about the settings, or about saving
    message: Option<String>,

    /// the settings of the sweep that was started last
    last_config: Option<SweepConfig>,
    /// frequency ranges that are still to be swept finely, see [`REFINE_POINTS`]
    refine: Vec<(f64, f64)>,
    /// "Stop" was clicked: nothing follows the sweep that is running
    user_stopped: bool,
    /// sweep again and again, following the largest resonance
    track: bool,
    /// `[seconds since the first one, Hz, Q (NaN if unknown), size]` of the largest resonance
    /// after each sweep
    tracked: Vec<[f64; 4]>,
    track_start: Option<Instant>,
    /// resistance of the source to match the piezo to, in ohms
    source: String,

    /// path of the script to run, see [`sweep::parse_script`]
    script_path: String,
    /// the steps of the script that are still to come
    script: VecDeque<ScriptStep>,
    /// the script waits for the user, who is shown this
    waiting: Option<String>,
    /// name of the sweep of the script that is running
    step_name: Option<String>,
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
            received: 0,
            found: Resonances::default(),
            kept: Vec::new(),
            keep_name: String::new(),
            message: None,
            last_config: None,
            refine: Vec::new(),
            user_stopped: false,
            track: false,
            tracked: Vec::new(),
            track_start: None,
            source: "50".into(),
            script_path: "local.sweeps".into(),
            script: VecDeque::new(),
            waiting: None,
            step_name: None,
        }
    }
}

/// "30k", "30kHz", "1.5" -> the number, with `unit` optional.
pub(crate) fn number(text: &str, unit: &str) -> Option<f64> {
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
    /// Returns the next sweep to start, if one follows: a fine one around a resonance, or the
    /// same one again when tracking.
    pub fn on_event(&mut self, event: SweepEvent) -> Option<SweepConfig> {
        match event {
            SweepEvent::Point(point) => {
                let at = self
                    .measured
                    .partition_point(|p| p.frequency < point.frequency);
                self.measured.insert(at, point);
                self.received += 1;
                if self.received.is_multiple_of(10) {
                    self.found = sweep::resonances(&self.measured, self.series_resistor());
                }
                None
            }
            SweepEvent::Finished => {
                self.running = false;
                self.found = sweep::resonances(&self.measured, self.series_resistor());
                if self.user_stopped {
                    self.refine.clear();
                    self.script.clear();
                    self.step_name = None;
                    return None;
                }
                let mut config = self.last_config?;
                if let Some((start, stop)) = self.refine.pop() {
                    (config.start, config.stop) = (start, stop);
                    config.points = REFINE_POINTS;
                    config.logarithmic = false;
                    return Some(self.begin(config, true));
                }
                if let Some(name) = self.step_name.take() {
                    // (a sweep without points was not measured: nothing to save)
                    if !self.measured.is_empty() {
                        self.kept.push(Kept {
                            name: name.clone(),
                            points: self.measured.clone(),
                            visible: true,
                        });
                        // hours of sweeps may follow: do not go on without the file
                        if let Err(problem) = self.save(Some(&name)) {
                            self.script.clear();
                            self.message = Some(problem);
                            return None;
                        }
                    }
                    return self.next_step();
                }
                if !self.track {
                    return None;
                }
                if let Some(peak) = self.largest_peak() {
                    let start = *self.track_start.get_or_insert_with(Instant::now);
                    self.tracked.push([
                        start.elapsed().as_secs_f64(),
                        peak.frequency,
                        peak.q.unwrap_or(f64::NAN),
                        peak.size,
                    ]);
                    // keep the resonance in the middle of the sweep as it drifts
                    let shift = peak.frequency - (config.start + config.stop) / 2.0;
                    if config.start + shift > 0.0 {
                        config.start += shift;
                        config.stop += shift;
                        self.start = format!("{:.0}", config.start);
                        self.stop = format!("{:.0}", config.stop);
                    }
                }
                self.last_config = Some(config);
                Some(self.begin(config, false))
            }
        }
    }

    fn largest_peak(&self) -> Option<Peak> {
        self.found
            .peaks
            .iter()
            .copied()
            .max_by(|a, b| a.size.total_cmp(&b.size))
    }

    /// The largest resonances, by frequency.
    fn listed_peaks(&self) -> Vec<Peak> {
        let mut peaks = self.found.peaks.clone();
        peaks.sort_by(|a, b| b.size.total_cmp(&a.size));
        peaks.truncate(LISTED_PEAKS);
        peaks.sort_by(|a, b| a.frequency.total_cmp(&b.frequency));
        peaks
    }

    /// The range for a fine sweep around a resonance: a few widths of it, or a few steps of the
    /// sweep that found it if that was too coarse to show the width.
    fn refine_range(&self, peak: &Peak) -> (f64, f64) {
        let step = match self.measured.as_slice() {
            [first, .., last] => {
                (last.frequency - first.frequency) / (self.measured.len() - 1) as f64
            }
            _ => 0.0,
        };
        let half = match peak.q {
            Some(q) => 4.0 * peak.frequency / q,
            None => 3.0 * step,
        };
        ((peak.frequency - half).max(1.0), peak.frequency + half)
    }

    /// Queues fine sweeps around `peaks` and starts the first.
    fn refine_peaks(
        &mut self,
        peaks: &[Peak],
        command_tx: &OptionalSender<OscilloscopeRunCommand>,
    ) {
        let Some(mut config) = self.last_config else {
            return;
        };
        self.refine = peaks.iter().map(|peak| self.refine_range(peak)).collect();
        if let Some((start, stop)) = self.refine.pop() {
            (config.start, config.stop) = (start, stop);
            config.points = REFINE_POINTS;
            config.logarithmic = false;
            self.user_stopped = false;
            command_tx.send(OscilloscopeRunSetting::StartSweep(self.begin(config, true)));
        }
    }

    /// Book-keeping for a sweep that is about to start. With `merge`, its points replace the
    /// ones in its range instead of all of them.
    fn begin(&mut self, config: SweepConfig, merge: bool) -> SweepConfig {
        if merge {
            self.measured
                .retain(|p| p.frequency < config.start || p.frequency > config.stop);
        } else {
            self.measured.clear();
            self.measured_logarithmic = config.logarithmic;
        }
        self.total = config.points;
        self.received = 0;
        self.running = true;
        self.show = true;
        self.message = None;
        config
    }

    /// The connection is gone, and a sweep with it.
    pub fn stopped(&mut self) {
        self.running = false;
        self.script.clear();
        self.step_name = None;
        self.waiting = None;
    }

    /// Takes the next step of the script: a sweep to start, or nothing where the script waits
    /// for the user or is done.
    fn next_step(&mut self) -> Option<SweepConfig> {
        let Some(step) = self.script.pop_front() else {
            self.message = Some("script done".into());
            return None;
        };
        match step {
            ScriptStep::Pause(text) => {
                self.waiting = Some(text);
                None
            }
            ScriptStep::Sweep {
                name,
                config,
                resistor,
            } => {
                // the panel says which channel goes where: show what the script uses
                self.reference = config.reference;
                self.impedance = resistor.is_some();
                if let Some(ohms) = resistor {
                    self.resistor = ohms.to_string();
                }
                self.step_name = Some(name);
                self.last_config = Some(config);
                self.user_stopped = false;
                self.found = Resonances::default();
                Some(self.begin(config, false))
            }
        }
    }

    /// Goes on with the script, at its start or after it waited.
    fn proceed(&mut self, command_tx: &OptionalSender<OscilloscopeRunCommand>) {
        self.waiting = None;
        if let Some(config) = self.next_step() {
            command_tx.send(OscilloscopeRunSetting::StartSweep(config));
        }
    }

    /// Loads the script and starts it, or says what is wrong with it.
    fn run_script(&mut self, command_tx: &OptionalSender<OscilloscopeRunCommand>) {
        let steps = std::fs::read_to_string(&self.script_path)
            .map_err(|e| e.to_string())
            .and_then(|text| sweep::parse_script(&text));
        match steps {
            Ok(steps) => {
                self.script = steps.into();
                self.refine.clear();
                self.tracked.clear();
                self.track_start = None;
                self.proceed(command_tx);
            }
            Err(problem) => self.message = Some(format!("{}: {problem}", self.script_path)),
        }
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
                "Generator, resistor, piezo and ground in a row. {drive} on the generator, {other} across the piezo."
            ));
            field(
                ui,
                "Source Ω",
                &mut self.source,
                "Output resistance of the driver you design for: the matching parts below are for it",
            );
        } else {
            ui.small(format!(
                "Generator to the driven piezo and {drive}. {other} on the receiving piezo."
            ));
        }

        ui.checkbox(&mut self.track, "Repeat, tracking the largest resonance")
            .on_hover_text(
                "Sweep again and again, each time centered on the largest resonance, and plot \
                 how its frequency moves: while glue cures, with temperature, under load",
            );
        ui.horizontal(|ui| {
            if self.running {
                if ui.button("Stop").clicked() {
                    self.user_stopped = true;
                    command_tx.send(OscilloscopeRunSetting::StopSweep);
                }
                ui.label(format!("{} / {}", self.received, self.total));
                if let Some(name) = &self.step_name {
                    ui.label(format!("{name}, {} steps follow", self.script.len()));
                }
                if !self.refine.is_empty() {
                    ui.label(format!("+ {} ranges", self.refine.len()));
                }
            } else if ui.button("Start sweep").clicked() {
                self.start(command_tx);
            }
        });
        ui.horizontal(|ui| {
            let idle = !self.running && self.waiting.is_none();
            if ui
                .add_enabled(idle, egui::Button::new("Run script"))
                .on_hover_text(
                    "Run the sweeps listed in this text file one after the other, saving each \
                     as CSV under its name and keeping its curve. A line \"> text\" in the file stops \
                     and shows the text until you click Continue. The README has the format.",
                )
                .clicked()
            {
                self.run_script(command_tx);
            }
            ui.add(TextEdit::singleline(&mut self.script_path).desired_width(f32::INFINITY));
        });
        if let Some(text) = self.waiting.clone() {
            ui.label(RichText::new(text).strong());
            ui.horizontal(|ui| {
                if ui.button("Continue").clicked() {
                    self.proceed(command_tx);
                }
                if ui.button("Abort script").clicked() {
                    self.waiting = None;
                    self.script.clear();
                }
            });
        }
        if let Some(message) = &self.message {
            ui.small(message);
        }

        for line in self.summary() {
            ui.label(line);
        }
        self.resonance_table(ui, command_tx);

        if !self.measured.is_empty() && !self.running {
            if ui.button("Save CSV").clicked() {
                self.message = Some(self.save(None).unwrap_or_else(|problem| problem));
            }
            ui.horizontal(|ui| {
                let keep = ui
                    .button("Keep as")
                    .on_hover_text(
                        "Keep this curve under a name, to compare later sweeps with it: \
                         for example before and after mounting the piezo",
                    )
                    .clicked();
                ui.add(
                    TextEdit::singleline(&mut self.keep_name)
                        .hint_text("name")
                        .desired_width(f32::INFINITY),
                );
                if keep {
                    let name = match self.keep_name.trim() {
                        "" => format!("sweep {}", self.kept.len() + 1),
                        name => name.to_owned(),
                    };
                    self.kept.push(Kept {
                        name,
                        points: self.measured.clone(),
                        visible: true,
                    });
                    self.keep_name.clear();
                }
            });
        }
        let mut forget = None;
        for (index, kept) in self.kept.iter_mut().enumerate() {
            ui.horizontal(|ui| {
                let color = KEPT_COLORS[index % KEPT_COLORS.len()];
                ui.checkbox(&mut kept.visible, RichText::new(&kept.name).color(color));
                if ui
                    .small_button("×")
                    .on_hover_text("Forget this curve")
                    .clicked()
                {
                    forget = Some(index);
                }
            });
        }
        if let Some(index) = forget {
            self.kept.remove(index);
        }
    }

    /// The resonances that were found, each with a button for a fine sweep around it.
    fn resonance_table(
        &mut self,
        ui: &mut Ui,
        command_tx: &OptionalSender<OscilloscopeRunCommand>,
    ) {
        let peaks = self.listed_peaks();
        if peaks.is_empty() {
            return;
        }
        let impedance = self.series_resistor().is_some();
        ui.separator();
        ui.horizontal(|ui| {
            ui.strong("Resonances");
            if self.found.peaks.len() > peaks.len() {
                ui.small(format!(
                    "largest {} of {}",
                    peaks.len(),
                    self.found.peaks.len()
                ));
            }
        });
        let mut refine: Option<Vec<Peak>> = None;
        egui::Grid::new("resonances").num_columns(4).show(ui, |ui| {
            for peak in &peaks {
                ui.label(Frequency(peak.frequency).to_string());
                match peak.q {
                    Some(q) => ui.label(format!("Q {q:.0}")),
                    None => ui.label("Q ?").on_hover_text(
                        "The sweep is too coarse, or too short, to show how wide this resonance \
                         is: zoom in on it",
                    ),
                };
                if impedance {
                    ui.label(ohms(1.0 / peak.size))
                        .on_hover_text("The resistance this resonance adds in parallel at its top");
                } else {
                    ui.label(format!("{:.1} %", peak.size * 100.0))
                        .on_hover_text(
                            "How much the resonance adds at its top, as a part of the drive signal",
                        );
                }
                if ui
                    .add_enabled(!self.running, egui::Button::new("zoom").small())
                    .on_hover_text(
                        "Sweep finely around this resonance and put the result into the curve",
                    )
                    .clicked()
                {
                    refine = Some(vec![*peak]);
                }
                ui.end_row();
            }
        });
        if ui
            .add_enabled(!self.running, egui::Button::new("Zoom in on all of them"))
            .on_hover_text("One fine sweep after another around each resonance in this list")
            .clicked()
        {
            refine = Some(peaks);
        }
        if let Some(peaks) = refine {
            self.refine_peaks(&peaks, command_tx);
        }
    }

    /// Starts a sweep with the settings in the panel, or says what is wrong with them.
    pub fn start(&mut self, command_tx: &OptionalSender<OscilloscopeRunCommand>) {
        match self.config() {
            Ok(config) => {
                self.refine.clear();
                self.user_stopped = false;
                self.last_config = Some(config);
                self.tracked.clear();
                self.track_start = None;
                self.found = Resonances::default();
                command_tx.send(OscilloscopeRunSetting::StartSweep(
                    self.begin(config, false),
                ));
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
                            "C0 = {}F, R1 = {}",
                            ScaledNumber(circuit.c0),
                            ohms(circuit.r1)
                        ));
                        lines.push(format!(
                            "L1 = {}H, C1 = {}F",
                            ScaledNumber(circuit.l1),
                            ScaledNumber(circuit.c1)
                        ));
                        lines.push(format!("Q = {:.0}", circuit.q));
                        if let Some(source) = number(&self.source, "Ω").filter(|r| *r > 0.0) {
                            let matching = sweep::matching(&circuit, source);
                            lines.push(format!(
                                "Tune out C0: {}H across the piezo",
                                ScaledNumber(matching.tuning_inductor)
                            ));
                            if let Some((inductor, capacitor)) = matching.network {
                                let (series, across) = if matching.capacitor_at_piezo {
                                    ("source", "piezo")
                                } else {
                                    ("piezo", "source")
                                };
                                lines.push(format!(
                                    "Match to {}: {}H in series with the {series}, {}F across the {across}",
                                    ohms(source),
                                    ScaledNumber(inductor),
                                    ScaledNumber(capacitor)
                                ));
                            }
                        }
                    }
                    None if !self.running => lines.push(
                        "Equivalent circuit: needs a sweep from below the resonance to above \
                         the anti-resonance"
                            .into(),
                    ),
                    None => {}
                }
            }
        }
        if uncertain > 0 {
            lines.push(format!(
                "{uncertain} uncertain points (red): signal cut off or too small"
            ));
        }
        lines
    }

    /// Writes the sweep to a CSV file, with `name` in the file name if there is one. Returns a
    /// message for the user either way.
    fn save(&self, name: Option<&str>) -> Result<String, String> {
        // shortcut: fixed name in the working directory, like the waveform CSV
        let secs = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());
        let path = std::env::current_dir()
            .unwrap_or_default()
            .join(match name {
                Some(name) => format!("owolol-sweep-{name}-{secs}.csv"),
                None => format!("owolol-sweep-{secs}.csv"),
            });
        if !self.tracked.is_empty() {
            // shortcut: an error with this second file is not reported, the first one's is
            let rows = self
                .tracked
                .iter()
                .map(|[time, frequency, q, size]| format!("{time:.1},{frequency},{q},{size:e}\n"));
            let text: String = std::iter::once("time_s,frequency_hz,q,size\n".to_owned())
                .chain(rows)
                .collect();
            let _ = std::fs::write(
                path.with_file_name(format!("owolol-track-{secs}.csv")),
                text,
            );
        }
        match std::fs::write(&path, sweep::csv(&self.measured, self.series_resistor())) {
            Ok(()) => Ok(format!("saved {}", path.display())),
            Err(e) => Err(format!("could not save {}: {e}", path.display())),
        }
    }

    /// Magnitude (gain in dB, or impedance) above, phase below, both over the frequency; below
    /// that how the tracked resonance moved, if any.
    pub fn plot(&self, ui: &mut Ui) {
        if self.measured.is_empty() && self.kept.is_empty() {
            ui.label(
                RichText::new("No sweep yet: set it up on the Tools page of the side panel, under \"Frequency sweep\".")
                    .weak(),
            );
            return;
        }

        let resistor = self.series_resistor();
        let tracking = self.tracked.len() >= 2;
        let height = ui.available_height() - 2.0 * ui.spacing().item_spacing.y;
        let heights = if tracking {
            [0.45, 0.28, 0.27]
        } else {
            [0.6, 0.4, 0.0]
        };

        // what the curve would be without the resonances, and the resonances as markers
        let magnitude = move |size: f64| match resistor {
            Some(_) => (1.0 / size).log10(),
            None => 20.0 * size.log10(),
        };
        // (for an impedance sweep it is the plain capacitor, which the equivalent circuit shows)
        let baseline: Vec<[f64; 2]> = self
            .found
            .baseline
            .iter()
            .filter(|_| resistor.is_none())
            .map(|&(frequency, size)| [frequency, magnitude(size)])
            .collect();
        let value = move |point: &SweepPoint| match resistor {
            Some(resistor) => point.impedance(resistor).0.log10(),
            None => point.gain_db(),
        };
        let markers: Vec<[f64; 2]> = self
            .listed_peaks()
            .iter()
            .filter_map(|peak| {
                let at = self
                    .measured
                    .iter()
                    .find(|p| p.frequency >= peak.frequency && !p.uncertain)?;
                Some([at.frequency, value(at)])
            })
            .collect();
        // the equivalent circuit, to see how well it describes the piezo
        let circuit =
            resistor.and_then(|resistor| sweep::equivalent_circuit(&self.measured, resistor));
        let fit = |part: fn((f64, f64)) -> f64| -> Vec<[f64; 2]> {
            let Some(circuit) = circuit else {
                return Vec::new();
            };
            self.measured
                .iter()
                .map(|p| [p.frequency, part(circuit.impedance(p.frequency))])
                .collect()
        };

        self.curve_plot(
            ui,
            "sweep_magnitude",
            height * heights[0],
            // the impedance spans orders of magnitude: plotted as its logarithm
            value,
            move |y| match resistor {
                Some(_) => ohms(10f64.powf(y)),
                None => format!("{y:.1} dB"),
            },
            vec![
                (baseline, BASELINE_COLOR, "baseline"),
                (
                    fit(|(re, im)| re.hypot(im).log10()),
                    FIT_COLOR,
                    "equivalent circuit",
                ),
            ],
            markers,
        );
        self.curve_plot(
            ui,
            "sweep_phase",
            height * heights[1],
            move |point| match resistor {
                Some(resistor) => point.impedance(resistor).1,
                None => point.phase_deg(),
            },
            |y| format!("{y:.0}°"),
            vec![(
                fit(|(re, im)| im.atan2(re).to_degrees()),
                FIT_COLOR,
                "equivalent circuit",
            )],
            Vec::new(),
        );

        if tracking {
            let points: PlotPoints = self.tracked.iter().map(|row| [row[0], row[1]]).collect();
            Plot::new("sweep_track")
                .height(height * heights[2])
                .allow_scroll(false)
                .x_axis_formatter(|mark, _, _| format!("{:.0} s", mark.value))
                .y_axis_formatter(|mark, _, _| Frequency(mark.value).to_string())
                .label_formatter(|_, point| format!("{:.0} s\n{}", point.x, Frequency(point.y)))
                .show(ui, |plot_ui| {
                    plot_ui.line(Line::new(points).color(CURVE_COLOR).name("resonance"));
                });
        }
    }

    /// One plot over the frequency: `y` is the value of a point, `text` how to write it.
    /// `lines` are extra curves as `[Hz, y]`, `markers` points to mark.
    #[allow(clippy::too_many_arguments)]
    fn curve_plot(
        &self,
        ui: &mut Ui,
        id: &str,
        height: f32,
        y: impl Fn(&SweepPoint) -> f64,
        text: impl Fn(f64) -> String + Copy + 'static,
        lines: Vec<(Vec<[f64; 2]>, Color32, &str)>,
        markers: Vec<[f64; 2]>,
    ) {
        let logarithmic = self.measured_logarithmic;
        let hertz =
            move |x: f64| Frequency(if logarithmic { 10f64.powf(x) } else { x }).to_string();
        let x = move |frequency: f64| {
            if logarithmic {
                frequency.log10()
            } else {
                frequency
            }
        };
        let curve = |points: &[SweepPoint], uncertain: bool| {
            points
                .iter()
                .filter(|p| p.uncertain == uncertain)
                .map(|p| [x(p.frequency), y(p)])
                .filter(|[_, y]| y.is_finite())
                .collect::<PlotPoints>()
        };
        let placed = |points: Vec<[f64; 2]>| {
            points
                .into_iter()
                .map(|[frequency, y]| [x(frequency), y])
                .filter(|[_, y]| y.is_finite())
                .collect::<PlotPoints>()
        };

        let mut plot = Plot::new(id)
            .height(height)
            .allow_scroll(false)
            .link_axis("sweep", true, false)
            .x_axis_formatter(move |mark, _, _| hertz(mark.value))
            .y_axis_formatter(move |mark, _, _| text(mark.value))
            .label_formatter(move |_, point| format!("{}\n{}", hertz(point.x), text(point.y)));
        if self.kept.iter().any(|kept| kept.visible) {
            plot = plot.legend(Legend::default());
        }
        plot.show(ui, |plot_ui| {
            for (index, kept) in self
                .kept
                .iter()
                .enumerate()
                .filter(|(_, kept)| kept.visible)
            {
                plot_ui.line(
                    Line::new(curve(&kept.points, false))
                        .color(KEPT_COLORS[index % KEPT_COLORS.len()])
                        .name(&kept.name),
                );
            }
            for (points, color, name) in lines {
                if !points.is_empty() {
                    plot_ui.line(
                        Line::new(placed(points))
                            .color(color)
                            .style(LineStyle::dashed_dense())
                            .name(name),
                    );
                }
            }
            plot_ui.line(
                Line::new(curve(&self.measured, false))
                    .color(CURVE_COLOR)
                    .name("now"),
            );
            plot_ui.points(
                Points::new(curve(&self.measured, true))
                    .color(UNCERTAIN_COLOR)
                    .radius(2.5)
                    .name("uncertain"),
            );
            plot_ui.points(
                Points::new(placed(markers))
                    .shape(MarkerShape::Down)
                    .color(MARKER_COLOR)
                    .radius(5.0)
                    .name("resonances"),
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

    fn point(frequency: f64, amplitude: f64) -> SweepPoint {
        let phasor = |amplitude| sweep::Phasor {
            amplitude,
            phase: 0.0,
        };
        SweepPoint {
            frequency,
            reference: phasor(1.0),
            response: phasor(amplitude),
            uncertain: false,
        }
    }

    #[test]
    fn a_fine_sweep_follows_and_replaces_the_points_in_its_range() {
        let mut ui = SweepUi::default();
        let config = ui.config().unwrap();
        ui.last_config = Some(config);
        ui.begin(config, false);
        for i in 0..5 {
            assert_eq!(
                ui.on_event(SweepEvent::Point(point(30e3 + 5e3 * i as f64, 0.1))),
                None
            );
        }
        ui.refine = vec![(39e3, 41e3)];
        let next = ui.on_event(SweepEvent::Finished).unwrap();
        assert_eq!(
            (next.start, next.stop, next.points),
            (39e3, 41e3, REFINE_POINTS)
        );
        // the coarse point at 40 kHz made room; the new ones go where they belong
        assert_eq!(ui.measured.len(), 4);
        ui.on_event(SweepEvent::Point(point(40.5e3, 0.2)));
        ui.on_event(SweepEvent::Point(point(39.5e3, 0.2)));
        let frequencies: Vec<f64> = ui.measured.iter().map(|p| p.frequency).collect();
        assert_eq!(frequencies, [30e3, 35e3, 39.5e3, 40.5e3, 45e3, 50e3]);
        // nothing left to do, and a stop by the user ends a queue
        assert_eq!(ui.on_event(SweepEvent::Finished), None);
        ui.refine = vec![(1.0, 2.0)];
        ui.user_stopped = true;
        assert_eq!(ui.on_event(SweepEvent::Finished), None);
        assert!(ui.refine.is_empty());
    }

    #[test]
    fn a_script_runs_its_sweeps_in_order_and_waits_where_it_says() {
        let script = "> swap the part\nwide: 1k 100k 50 log\nfine: 200k 400k 11 resistor=3.3k";
        let mut ui = SweepUi {
            script: sweep::parse_script(script).unwrap().into(),
            ..Default::default()
        };
        assert_eq!(ui.next_step(), None);
        assert_eq!(ui.waiting.as_deref(), Some("swap the part"));
        // what "Continue" does
        let first = ui.next_step().unwrap();
        assert!(first.logarithmic && ui.series_resistor().is_none());
        assert_eq!(ui.step_name.as_deref(), Some("wide"));

        // the next one follows by itself, with its own set-up
        let second = ui.on_event(SweepEvent::Finished).unwrap();
        assert_eq!((second.start, second.points), (200e3, 11));
        assert_eq!(ui.series_resistor(), Some(3300.0));
        assert_eq!(ui.on_event(SweepEvent::Finished), None);
        assert_eq!(ui.message.as_deref(), Some("script done"));

        // a stop by the user ends the script
        ui.script = sweep::parse_script(script).unwrap().into();
        ui.next_step();
        ui.next_step().unwrap();
        ui.user_stopped = true;
        assert_eq!(ui.on_event(SweepEvent::Finished), None);
        assert!(ui.script.is_empty() && ui.step_name.is_none());
    }
}
