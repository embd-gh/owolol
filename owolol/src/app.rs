use self::{
    shortcuts::*,
    utils::{
        calc_new_horizontal_offset, calc_new_trigger_level, calc_new_vertical_offset,
        selected_time_base, selected_voltage,
    },
};
use crate::{
    device_run::{hold_sent_settings, DeviceRun, DeviceRunState},
    optional_sender::OptionalSender,
    selectable_label_full_width::SelectableLabelFullWidth,
};
use egui::{
    vec2, Align, Button, Color32, ComboBox, Context, FontFamily, FontId, Layout, Modifiers,
    RichText, Rounding, ScrollArea, Stroke, TextStyle, Ui,
};
use owowon::{
    data::{
        awg::{AwgConfig, AWG_MODES},
        head::{Channel, DataHeader, RunStatus},
    },
    device::Device,
    scaled_number::ScaledNumber,
    InitialDeviceRunConfig, OscilloscopeCommand, OscilloscopeMessage, OscilloscopeRunCommand,
    OscilloscopeRunSetting,
};
use std::{
    fmt::Write,
    time::{Duration, Instant},
};

mod analysis;
mod cmds;
mod decode_ui;
mod help;
mod measure;
mod plot;
mod pulse;
mod setups;
mod shortcuts;
mod side_panel;
mod sweep_ui;
mod tools;
mod utils;

/// Peak-to-peak size in screen units below which a waveform is noise as far as frequency, duty
/// cycle and rise time go.
const MEASURABLE_SWING: f64 = 5.0;

/// A trend holds this many values at most; then the older half goes.
const TREND_LENGTH: usize = 100_000;

/// How long a waveform that fit on the screen is good for previews of one that does not: the
/// signal may have changed since.
pub(crate) const WHOLE_WAVEFORM_MAX_AGE: Duration = Duration::from_secs(30);

/// Settings and waveform normally belong together again within a frame or two after a change.
/// The limit is for the case that the guess keeps being wrong.
const MAX_STALE_FRAMES: u8 = 4;

pub(crate) const CH1_COLOR: Color32 = Color32::from_rgb(255, 214, 10);
pub(crate) const CH2_COLOR: Color32 = Color32::from_rgb(90, 200, 250);

fn apply_theme(ctx: &Context) {
    let mut style = (*ctx.style()).clone();
    style.text_styles = [
        (
            TextStyle::Small,
            FontId::new(11.0, FontFamily::Proportional),
        ),
        (TextStyle::Body, FontId::new(14.0, FontFamily::Proportional)),
        (
            TextStyle::Heading,
            FontId::new(22.0, FontFamily::Proportional),
        ),
        (
            TextStyle::Button,
            FontId::new(14.0, FontFamily::Proportional),
        ),
        (
            TextStyle::Monospace,
            FontId::new(14.0, FontFamily::Monospace),
        ),
    ]
    .into();
    style.spacing.item_spacing = vec2(6.0, 6.0);
    style.spacing.button_padding = vec2(8.0, 4.0);

    let visuals = &mut style.visuals;
    *visuals = egui::Visuals::dark();
    visuals.panel_fill = Color32::from_gray(20);
    visuals.window_fill = Color32::from_gray(26);
    // background of the plots and text boxes
    visuals.extreme_bg_color = Color32::from_gray(8);
    visuals.selection.bg_fill = Color32::from_rgb(38, 92, 150);
    visuals.selection.stroke = Stroke::new(1.0, Color32::from_rgb(190, 220, 255));
    visuals.widgets.inactive.weak_bg_fill = Color32::from_gray(46);
    visuals.widgets.hovered.weak_bg_fill = Color32::from_gray(64);
    let widgets = &mut visuals.widgets;
    for widget in [
        &mut widgets.noninteractive,
        &mut widgets.inactive,
        &mut widgets.hovered,
        &mut widgets.active,
        &mut widgets.open,
    ] {
        widget.rounding = Rounding::same(6.0);
    }

    ctx.set_style(style);
}

#[derive(Default)]
pub struct OscilloscopeUiState {
    /// the settings as shown: what the oscilloscope reported, with what was just sent on top
    head: DataHeader,
    /// the settings the samples of each channel were taken with
    captured_head: [DataHeader; 2],
    /// how many frames in a row the settings of a channel's samples were not the reported ones
    stale_frames: [u8; 2],
    /// The last waveform of each channel that fit on the screen, with its settings and when it
    /// was taken. A preview is made from it when the current waveform is cut off.
    whole_waveform: [Option<(DataHeader, Vec<u8>, Instant)>; 2],
    ch1_data: Vec<u8>,
    ch2_data: Vec<u8>,
    spectra: [analysis::Spectrum; 2],
    acquisition_duration: Duration,
}

/// What the lower half of the window shows.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
pub enum LowerView {
    #[default]
    None,
    Fft,
    /// CH2 against CH1
    Xy,
    /// a measurement over time
    Trend,
    Sweep,
    /// the memory of the oscilloscope and a serial protocol decoded from it
    Decode,
}

#[derive(Default, serde::Deserialize, serde::Serialize)]
#[serde(default)]
pub struct PersistentState {
    selected_device: Option<String>,
    measurements_enabled: bool,
    view: LowerView,
    /// number of frames the FFT is averaged over
    fft_average: u32,
    fft_window: analysis::Window,
    setups: Vec<setups::Setup>,
}

#[derive(Default)]
pub struct AwgState {
    pub mode_index: usize,
    pub frequency: String,
    pub amplitude: String,
    pub offset: String,

    pub config: AwgConfig,
}

#[derive(Default)]
pub struct OwowonApp {
    persistent_state: PersistentState,

    ch1_offset_string: String,
    ch2_offset_string: String,
    horizontal_offset_string: String,
    trigger_level_string: String,
    trigger_knob: side_panel::TriggerKnob,
    sweep: sweep_ui::SweepUi,
    pulse: pulse::PulseUi,
    tools: tools::Tools,
    setup_name: String,
    side_tab: side_panel::SideTab,

    osc_ui_state: OscilloscopeUiState,
    /// per channel, what was measured in the last frame
    readings: [Option<measure::Reading>; 2],
    /// of CH2 relative to CH1, in degrees
    phase: Option<f64>,
    /// per channel and [`measure::Quantity`], over the frames since "Measure" was switched on
    statistics: [[measure::Statistics; measure::Quantity::ALL.len()]; 2],
    /// the measurement that is plotted over time, and its values as `[seconds, value]`
    trend_of: Option<(usize, measure::Quantity)>,
    trend: Vec<[f64; 2]>,
    trend_start: Option<Instant>,
    /// the multimeter reading, while that is switched on
    dmm: Option<f64>,
    dmm_enabled: bool,
    decode: decode_ui::DecodeUi,
    show_help: bool,
    show_about: bool,

    last_device_error: Option<String>,
    /// result of the last CSV export, shown in the top bar
    last_export: Option<String>,
    /// the mouse wheel only zooms while the pointer is over the waveform
    plot_hovered: bool,
    /// Settings sent to the oscilloscope a moment ago. They are shown at once, so that knobs
    /// respond (and several steps add up) while the oscilloscope still has to catch up.
    sent_settings: Vec<(Instant, OscilloscopeCommand)>,
    device_run: DeviceRunState,

    awg_state: AwgState,
}

impl OwowonApp {
    /// Called once before the first frame.
    pub fn new(cc: &eframe::CreationContext<'_>) -> Self {
        apply_theme(&cc.egui_ctx);

        // Load previous app state (if any).
        // Note that you must enable the `persistence` feature for this to work.
        let persistent_state: PersistentState = cc
            .storage
            .and_then(|storage| eframe::get_value(storage, eframe::APP_KEY))
            .unwrap_or_default();

        let app = OwowonApp {
            persistent_state,
            ..Default::default()
        };

        let mut app = app;

        if std::env::args().any(|arg| arg == "--demo") {
            app.device_run = DeviceRunState::Running(DeviceRun::demo(&cc.egui_ctx));
        } else if let Some(selected_device_id) = app.persistent_state.selected_device.clone() {
            app.try_select_device(&selected_device_id, &cc.egui_ctx);
        }

        app
    }
}

impl eframe::App for OwowonApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.update_device_run();
        // the reply to "save PNG"
        let screenshot = ctx.input(|input| {
            input.events.iter().find_map(|event| match event {
                egui::Event::Screenshot { image, .. } => Some(image.clone()),
                _ => None,
            })
        });
        if let Some(image) = screenshot {
            self.last_export = Some(save_png(&image));
        }
        let command_tx = match &mut self.device_run {
            DeviceRunState::Running(run) => Some(run.command_channel().clone()),
            _ => None,
        };

        let command_tx = OptionalSender::new(command_tx);

        egui::SidePanel::right("side_panel")
            .resizable(true)
            .min_width(290.0)
            .default_width(300.0)
            .show(ctx, |ui| {
                ui.set_enabled(self.device_run.is_running());
                ScrollArea::vertical().show(ui, |ui| side_panel::ui(self, ui, &command_tx));
            });

        egui::Window::new("Help")
            .open(&mut self.show_help)
            .default_pos([40.0, 70.0])
            .default_width(460.0)
            .default_height(560.0)
            .vscroll(true)
            .show(ctx, help::ui);
        egui::Window::new("About")
            .open(&mut self.show_about)
            .default_pos([40.0, 70.0])
            .resizable(false)
            .show(ctx, help::about);

        // starting a sweep brings its plots up
        if std::mem::take(&mut self.sweep.show) {
            self.persistent_state.view = LowerView::Sweep;
        }

        if std::mem::take(&mut self.decode.request) {
            command_tx.send(OscilloscopeRunSetting::Capture);
        }

        egui::TopBottomPanel::top("top_bar").show(ctx, |ui| self.top_panel_ui(ui, &command_tx));

        if self.persistent_state.measurements_enabled && self.device_run.is_running() {
            egui::TopBottomPanel::bottom("bottom_bar").show(ctx, |ui| self.bottom_panel_ui(ui));
        }

        egui::CentralPanel::default().show(ctx, |ui| {
            if !self.device_run.is_running() {
                if let Some(error) = &self.last_device_error {
                    ui.heading("Last error");
                    ui.label(error);
                }
                ui.heading("Select device");
                // no hotplug watcher: just re-list the devices once a second
                ctx.request_repaint_after(Duration::from_secs(1));
                ui.group(|ui| {
                    let mut devices = match owowon::device::list_device_ids() {
                        Ok(devices) => devices,
                        Err(e) => {
                            ui.label(snafu::Report::from_error(e).to_string());
                            return;
                        }
                    };
                    devices.extend(owowon::scopefun::list_device_ids().unwrap_or_default());
                    if devices.is_empty() {
                        ui.label("No devices found");
                        return;
                    }

                    for device_id in devices {
                        if ui
                            .add(SelectableLabelFullWidth::new(false, device_id.clone()))
                            .clicked()
                        {
                            self.try_select_device(&device_id, ctx);
                            self.persistent_state.selected_device = Some(device_id);
                        }
                    }
                });

                if ui
                    .button("Demo")
                    .on_hover_text("Try the program with simulated signals instead of a device")
                    .clicked()
                {
                    self.last_device_error = None;
                    self.device_run = DeviceRunState::Running(DeviceRun::demo(ctx));
                }
                if ui.button("Quit").clicked() {
                    ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                }

                self.plot_hovered = false;
                return;
            }

            self.plot_hovered = plot::ui(self, ui);
        });

        if self.device_run.is_running() && !ctx.wants_keyboard_input() {
            self.handle_shortcuts(ctx, &command_tx);
        }

        for cmd in command_tx.take_sent() {
            if let OscilloscopeRunCommand::Command(cmd) = cmd {
                cmd.apply_to(&mut self.osc_ui_state.head);
                self.sent_settings.push((Instant::now(), cmd));
            }
        }
    }

    fn persist_egui_memory(&self) -> bool {
        false
    }

    fn save(&mut self, storage: &mut dyn eframe::Storage) {
        eframe::set_value(storage, eframe::APP_KEY, &self.persistent_state);
    }

    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        self.device_run.stop();
    }
}

impl OwowonApp {
    fn handle_shortcuts(
        &mut self,
        ctx: &egui::Context,
        cmd: &OptionalSender<OscilloscopeRunCommand>,
    ) {
        let head = &self.osc_ui_state.head;
        let plot_hovered = self.plot_hovered;
        ctx.input_mut(|input| {
            if input.consume_shortcut(&TOGGLE_MEASUREMENT) {
                self.persistent_state.measurements_enabled ^= true;
                self.statistics = Default::default();
            }

            let ch = if !head.channel_enabled(Channel::Ch2) {
                Channel::Ch1
            } else if !head.channel_enabled(Channel::Ch1) || input.modifiers.alt {
                Channel::Ch2
            } else {
                Channel::Ch1
            };

            let channel_info = head.channel(ch);

            let try_zoom_out_vertical = || {
                if let (_, _, Some(smaller), _) = selected_voltage(channel_info) {
                    cmd.set_vertical_scale(ch, smaller, channel_info.probe)
                }
            };
            let try_zoom_in_vertical = || {
                if let (_, _, _, Some(larger)) = selected_voltage(channel_info) {
                    cmd.set_vertical_scale(ch, larger, channel_info.probe)
                }
            };

            let wheel = if plot_hovered {
                crate::knob::wheel_points(input)
            } else {
                0.0
            };
            // +1 is "clockwise": zoom in, or move up/right
            let direction = if input.key_pressed(ZOOM_IN) || wheel > 0.0 {
                1
            } else if input.key_pressed(ZOOM_OUT) || wheel < 0.0 {
                -1
            } else {
                0
            };

            if direction != 0 {
                // with the keyboard, the arrow keys move the positions instead
                match wheel_knob(input.modifiers, wheel != 0.0) {
                    WheelKnob::TimeBase => {
                        let (_, _, smaller, larger) = selected_time_base(head);
                        if let Some(time) = if direction > 0 { smaller } else { larger } {
                            cmd.set_time_scale(time);
                        }
                    }
                    WheelKnob::HorizontalPosition => cmd.set_horizontal_offset(
                        // moving the waveform to the right is a smaller offset
                        calc_new_horizontal_offset(head, Modifiers::NONE, -direction),
                    ),
                    WheelKnob::VerticalScale if direction > 0 => try_zoom_out_vertical(),
                    WheelKnob::VerticalScale => try_zoom_in_vertical(),
                    WheelKnob::VerticalPosition => cmd.set_vertical_offset(
                        ch,
                        calc_new_vertical_offset(channel_info, Modifiers::NONE, direction),
                    ),
                    WheelKnob::TriggerLevel => cmd.set_trigger_level(calc_new_trigger_level(
                        head,
                        input.modifiers,
                        direction,
                    )),
                }
            }

            // pinch gesture; Ctrl + wheel also arrives as zoom, but is handled above
            let pinch = if input.modifiers.command {
                1.0
            } else {
                input.zoom_delta()
            };
            if pinch > 1.0 {
                try_zoom_out_vertical();
            }
            if pinch < 1.0 {
                try_zoom_in_vertical();
            }

            if input.key_pressed(HORIZONTAL_OFFSET_LEFT) {
                cmd.set_horizontal_offset(calc_new_horizontal_offset(head, input.modifiers, 1))
            }
            if input.key_pressed(HORIZONTAL_OFFSET_RIGHT) {
                cmd.set_horizontal_offset(calc_new_horizontal_offset(head, input.modifiers, -1))
            }

            if input.key_pressed(VERTICAL_OFFSET_UP) {
                cmd.set_vertical_offset(
                    ch,
                    calc_new_vertical_offset(head.channel(ch), input.modifiers, 1),
                )
            }
            if input.key_pressed(VERTICAL_OFFSET_DOWN) {
                cmd.set_vertical_offset(
                    ch,
                    calc_new_vertical_offset(head.channel(ch), input.modifiers, -1),
                )
            }
        });
    }

    fn try_select_device(&mut self, device_id: &str, ctx: &Context) {
        let report = |e| snafu::Report::from_error(e).to_string();
        let run = if owowon::scopefun::is_device_id(device_id) {
            owowon::scopefun::ScopeFun::open(device_id)
                .map(|scope| DeviceRun::scopefun(scope, ctx))
                .map_err(|e| snafu::Report::from_error(e).to_string())
        } else {
            Device::blocking_from_device_id(device_id)
                .map(|d| {
                    DeviceRun::new(
                        d,
                        ctx,
                        // the measurements are worked out here, see `measure`
                        InitialDeviceRunConfig {
                            measurements_enabled: false,
                        },
                    )
                })
                .map_err(report)
        };
        match run {
            Ok(run) => {
                self.last_device_error = None;
                self.device_run = DeviceRunState::Running(run)
            }
            Err(e) => {
                self.last_device_error = Some(e);
                self.device_run = DeviceRunState::Stopped;
            }
        }
    }

    fn update_device_run(&mut self) {
        self.device_run.update();

        let mut new_frame = false;
        match &mut self.device_run {
            DeviceRunState::Stopped => self.sweep.stopped(),
            DeviceRunState::Error(e) => {
                self.last_device_error = Some(snafu::Report::from_error(&*e).to_string());
                self.device_run = DeviceRunState::Stopped;
            }
            DeviceRunState::Running(run) => {
                // everything that arrived: one frame can come with several messages
                while let Ok(message) = run.message_channel().try_recv() {
                    match message {
                        OscilloscopeMessage::Data(data) => {
                            let mut target = data.signal_data.header;
                            hold_sent_settings(
                                &mut target,
                                &mut self.sent_settings,
                                Instant::now(),
                            );
                            let state = &mut self.osc_ui_state;
                            let persistent = &self.persistent_state;
                            let fft = (persistent.fft_average, persistent.fft_window);
                            update_osc_ui_state(state, data, target, fft);
                            if self.tools.on_frame(&self.osc_ui_state) {
                                let stop = OscilloscopeRunSetting::SetRunning(false);
                                let _ = run.command_channel().send(stop.into());
                            }
                            new_frame = true;
                        }
                        OscilloscopeMessage::Awg(awg_config) => {
                            update_awg_state(&mut self.awg_state, awg_config)
                        }
                        OscilloscopeMessage::Sweep(event) => {
                            if let Some(next) = self.sweep.on_event(event) {
                                let start = OscilloscopeRunSetting::StartSweep(next);
                                let _ = run.command_channel().send(start.into());
                            }
                        }
                        OscilloscopeMessage::Dmm(value) => self.dmm = Some(value),
                        OscilloscopeMessage::Capture(result) => self.decode.on_capture(result),
                    }
                }
            }
        }
        if new_frame {
            self.update_readings();
        }
    }

    /// Measures the waveforms that just arrived.
    fn update_readings(&mut self) {
        let state = &self.osc_ui_state;
        for ch in 0..2 {
            let values = self.tools.values(ch, state);
            let info = state.captured_head[ch].channels[ch];
            let volts = |y: f64| (y - info.offset as f64) * info.scale_per_unit();
            let (max, min) = values.iter().fold((f64::MIN, f64::MAX), |(max, min), &v| {
                (max.max(v), min.min(v))
            });
            self.readings[ch] = measure::measure(
                &self.tools.volts(ch, state),
                (volts(max), volts(min)),
                analysis::seconds_per_sample(&state.captured_head[ch]),
                // a fifth of a division
                MEASURABLE_SWING * info.scale_per_unit(),
            );
        }
        self.phase = match &self.readings {
            [Some(ch1), Some(ch2)] => measure::phase(ch1, ch2),
            _ => None,
        };

        if !self.persistent_state.measurements_enabled {
            return;
        }
        let seconds = self
            .trend_start
            .get_or_insert_with(Instant::now)
            .elapsed()
            .as_secs_f64();
        for (ch, reading) in self.readings.iter().enumerate() {
            let Some(reading) = reading else { continue };
            for (index, quantity) in measure::Quantity::ALL.into_iter().enumerate() {
                let Some(value) = quantity.of(reading, self.phase.filter(|_| ch == 1)) else {
                    continue;
                };
                self.statistics[ch][index].add(value);
                if self.trend_of == Some((ch, quantity)) {
                    if self.trend.len() >= TREND_LENGTH {
                        self.trend.drain(..TREND_LENGTH / 2);
                    }
                    self.trend.push([seconds, value]);
                }
            }
        }
    }

    /// The measurements of each displayed channel. A click on one plots it over time.
    fn bottom_panel_ui(&mut self, ui: &mut Ui) {
        for (ch, (name, color)) in [("CH1", CH1_COLOR), ("CH2", CH2_COLOR)]
            .into_iter()
            .enumerate()
        {
            let Some(reading) = self.readings[ch] else {
                continue;
            };
            ui.horizontal_wrapped(|ui| {
                ui.label(RichText::new(name).color(color).strong());
                for (index, quantity) in measure::Quantity::ALL.into_iter().enumerate() {
                    if quantity == measure::Quantity::Phase && ch == 0 {
                        continue;
                    }
                    let text = match quantity.of(&reading, self.phase.filter(|_| ch == 1)) {
                        Some(value) => format!("{} {}", quantity.name(), quantity.text(value)),
                        None => format!("{} —", quantity.name()),
                    };
                    let selected = self.trend_of == Some((ch, quantity));
                    let statistics = self.statistics[ch][index];
                    let response = ui.selectable_label(selected, text).on_hover_text(format!(
                        "lowest {}\nmean {}\nhighest {}\nover {} frames\n\nClick to plot it over time.",
                        quantity.text(statistics.min),
                        quantity.text(statistics.mean()),
                        quantity.text(statistics.max),
                        statistics.count
                    ));
                    if response.clicked() {
                        self.trend.clear();
                        self.trend_of = (!selected).then_some((ch, quantity));
                        if !selected {
                            self.persistent_state.view = LowerView::Trend;
                        }
                    }
                }
            });
        }
    }

    fn top_panel_ui(&mut self, ui: &mut Ui, command_tx: &OptionalSender<OscilloscopeRunCommand>) {
        let head = self.osc_ui_state.head;
        ui.horizontal(|ui| {
            // first in the bar, and there before a device is connected as well
            ui.toggle_value(&mut self.show_help, "Help")
                .on_hover_text("What the controls do, the mouse wheel and the keys");
            ui.toggle_value(&mut self.show_about, "About")
                .on_hover_text("Version, origin and licence of this program");
            if !self.device_run.is_running() {
                return;
            }
            ui.separator();

            if ui.button("disconnect").clicked() {
                self.device_run.stop();
            }

            // green while it runs, red when stopped, like the key on an oscilloscope
            let stopped = head.run_status == RunStatus::Stopped;
            let (text, fill) = if stopped {
                ("Stopped", Color32::from_rgb(150, 45, 45))
            } else {
                ("Running", Color32::from_rgb(35, 120, 60))
            };
            if ui
                .add(Button::new(RichText::new(text).color(Color32::WHITE)).fill(fill))
                .on_hover_text("Stop the acquisition to look at a waveform, or start it again")
                .clicked()
            {
                command_tx.send(OscilloscopeRunSetting::SetRunning(stopped));
            }

            ui.separator();
            let view = &mut self.persistent_state.view;
            for (this, text, hint) in [
                (LowerView::Fft, "FFT", "The spectrum of the waveforms"),
                (LowerView::Xy, "XY", "CH2 against CH1"),
                (
                    LowerView::Trend,
                    "Trend",
                    "A measurement over time: switch on Measure and click a value in the bar \
                     at the bottom",
                ),
                (LowerView::Sweep, "Sweep", "The results of the piezo sweep"),
                (
                    LowerView::Decode,
                    "Decode",
                    "The whole memory of the oscilloscope, and serial protocols decoded from it",
                ),
            ] {
                if ui
                    .selectable_label(*view == this, text)
                    .on_hover_text(hint)
                    .clicked()
                {
                    *view = if *view == this { LowerView::None } else { this };
                }
            }
            if *view == LowerView::Fft {
                ui.add(
                    egui::DragValue::new(&mut self.persistent_state.fft_average)
                        .clamp_range(1..=1000)
                        .prefix("avg "),
                )
                .on_hover_text("Number of frames the FFT is averaged over");
                let window = &mut self.persistent_state.fft_window;
                ComboBox::from_id_source("fft_window")
                    .width(70.0)
                    .selected_text(
                        analysis::Window::ALL
                            .iter()
                            .find(|(this, _)| this == window)
                            .map_or("", |(_, name)| name),
                    )
                    .show_ui(ui, |ui| {
                        for (this, name) in analysis::Window::ALL {
                            ui.selectable_value(window, this, name);
                        }
                    })
                    .response
                    .on_hover_text(
                        "Window: Hann for general use, flat top to read levels, none for \
                         signals that fit the screen in whole periods",
                    );
            }

            let measure = &mut self.persistent_state.measurements_enabled;
            if ui
                .toggle_value(measure, "Measure")
                .on_hover_text("Measurements of the waveforms in a bar at the bottom (M)")
                .changed()
            {
                self.statistics = Default::default();
            }

            ui.separator();
            if ui.button("save CSV").clicked() {
                self.last_export = Some(save_csv(&self.osc_ui_state));
            }
            if ui
                .button("save PNG")
                .on_hover_text("A picture of this window")
                .clicked()
            {
                ui.ctx()
                    .send_viewport_cmd(egui::ViewportCommand::Screenshot);
            }
            if ui
                .toggle_value(&mut self.dmm_enabled, "DMM")
                .on_hover_text(
                    "Read the multimeter along with each waveform. Switch the oscilloscope to \
                     its multimeter first; the unit is that of the mode it is in.",
                )
                .changed()
            {
                command_tx.send(OscilloscopeRunSetting::SetDmmEnabled(self.dmm_enabled));
                self.dmm = None;
            }
            if let Some(value) = self.dmm.filter(|_| self.dmm_enabled) {
                ui.label(
                    RichText::new(ScaledNumber(value).to_string())
                        .strong()
                        .monospace(),
                );
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.label(format!(
                    "Acq: {}ms",
                    self.osc_ui_state.acquisition_duration.as_millis()
                ));
                ui.label(head.sample.sampling_rate.to_string());
                ui.label({
                    let rt = RichText::new(head.run_status.to_string());
                    match head.run_status {
                        RunStatus::Stopped => rt.color(Color32::RED),
                        RunStatus::Triggering => rt.color(Color32::GREEN),
                        _ => rt,
                    }
                });
                // in the room that is left; the whole text shows on hover
                if let Some(last_export) = &self.last_export {
                    ui.add(egui::Label::new(RichText::new(last_export).small()).truncate(true))
                        .on_hover_text(last_export);
                }
            });
        });
    }
}

/// What the mouse wheel (or `PageUp`/`PageDown`) over the waveform adjusts.
#[derive(Debug, PartialEq)]
pub(crate) enum WheelKnob {
    TimeBase,
    HorizontalPosition,
    /// of CH1, or of CH2 with Alt
    VerticalScale,
    VerticalPosition,
    TriggerLevel,
}

/// Ctrl selects a channel and Alt alone the trigger; with `shift_selects_position`, Shift switches
/// from the scale knob of a section to its position knob.
pub(crate) fn wheel_knob(modifiers: Modifiers, shift_selects_position: bool) -> WheelKnob {
    let position = shift_selects_position && modifiers.shift;
    match (modifiers.command, modifiers.alt, position) {
        (true, _, false) => WheelKnob::VerticalScale,
        (true, _, true) => WheelKnob::VerticalPosition,
        (false, true, _) => WheelKnob::TriggerLevel,
        (false, false, false) => WheelKnob::TimeBase,
        (false, false, true) => WheelKnob::HorizontalPosition,
    }
}

/// Returns a message for the user.
fn save_png(image: &egui::ColorImage) -> String {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let path = std::env::current_dir()
        .unwrap_or_default()
        .join(format!("owolol-{secs}.png"));
    let [width, height] = image.size.map(|size| size as u32);
    match image::save_buffer(
        &path,
        image.as_raw(),
        width,
        height,
        image::ColorType::Rgba8,
    ) {
        Ok(()) => format!("saved {}", path.display()),
        Err(e) => format!("could not save {}: {e}", path.display()),
    }
}

/// Returns a message for the user.
fn save_csv(state: &OscilloscopeUiState) -> String {
    // shortcut: fixed name in the working directory, add a file dialog (`rfd`) if that annoys
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let path = std::env::current_dir()
        .unwrap_or_default()
        .join(format!("owolol-{secs}.csv"));

    // each channel with the settings its samples were taken with
    let mut captured = state.captured_head[0];
    captured.channels[1] = state.captured_head[1].channels[1];

    match std::fs::write(
        &path,
        analysis::csv(&captured, &state.ch1_data, &state.ch2_data),
    ) {
        Ok(()) => format!("saved {}", path.display()),
        Err(e) => format!("could not save {}: {e}", path.display()),
    }
}

/// `target`: the reported settings with what the UI sent a moment ago on top.
fn update_osc_ui_state(
    state: &mut OscilloscopeUiState,
    data: owowon::OscilloscopeData,
    target: DataHeader,
    (fft_average, fft_window): (u32, analysis::Window),
) {
    let header = data.signal_data.header;
    state.head = target;

    let new_data = [data.signal_data.ch0_data, data.signal_data.ch1_data];
    let channels = [
        (Channel::Ch1, &mut state.ch1_data),
        (Channel::Ch2, &mut state.ch2_data),
    ];
    for ((channel, samples), new) in channels.into_iter().zip(new_data) {
        let ch = channel as usize;
        let new = new.as_deref().unwrap_or(&[]);

        // Right after a change, the settings and the waveform the oscilloscope sends do not
        // always belong together yet, see `likely_settings`.
        let previous_settings = state.captured_head[ch];
        let mut likely = *analysis::likely_settings(
            channel,
            new,
            samples,
            &previous_settings,
            &[&header, &previous_settings, &target],
        );
        if analysis::settings_differ(channel, &likely, &header) {
            state.stale_frames[ch] += 1;
            if state.stale_frames[ch] > MAX_STALE_FRAMES {
                likely = header;
            }
        } else {
            state.stale_frames[ch] = 0;
        }
        state.captured_head[ch] = likely;

        samples.clear();
        samples.extend_from_slice(new);
        if !samples.is_empty() && !analysis::is_clipped(samples) {
            state.whole_waveform[ch] = Some((likely, samples.clone(), Instant::now()));
        }
        let captured = &state.captured_head[ch];
        state.spectra[ch].add_frame(
            &analysis::volts(samples, &captured.channels[ch]),
            analysis::seconds_per_sample(captured),
            fft_average,
            fft_window,
        );
    }

    state.acquisition_duration = data.acquisition_duration
}

fn update_awg_state(state: &mut AwgState, config: AwgConfig) {
    state.config = config;
    state.frequency.clear();
    let _ = write!(&mut state.frequency, "{}", config.frequency);
    state.amplitude.clear();
    let _ = write!(&mut state.amplitude, "{}", config.amplitude);
    state.offset.clear();
    let _ = write!(&mut state.offset, "{}", config.offset);

    state.mode_index = AWG_MODES
        .into_iter()
        .position(|m| m == config.mode)
        .unwrap();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn modifiers_select_the_knob_the_wheel_turns() {
        let m = |command, alt, shift| Modifiers {
            command,
            ctrl: command,
            alt,
            shift,
            mac_cmd: false,
        };

        assert_eq!(
            wheel_knob(m(false, false, false), true),
            WheelKnob::TimeBase
        );
        assert_eq!(
            wheel_knob(m(true, false, false), true),
            WheelKnob::VerticalScale
        );
        assert_eq!(
            wheel_knob(m(true, true, false), true),
            WheelKnob::VerticalScale
        );
        assert_eq!(
            wheel_knob(m(false, true, false), true),
            WheelKnob::TriggerLevel
        );

        // Shift: the position knob of the same section
        assert_eq!(
            wheel_knob(m(false, false, true), true),
            WheelKnob::HorizontalPosition
        );
        assert_eq!(
            wheel_knob(m(true, false, true), true),
            WheelKnob::VerticalPosition
        );
        assert_eq!(
            wheel_knob(m(true, true, true), true),
            WheelKnob::VerticalPosition
        );
        // the trigger has no position knob, and the keyboard keeps Shift for bigger steps
        assert_eq!(
            wheel_knob(m(false, true, true), true),
            WheelKnob::TriggerLevel
        );
        assert_eq!(
            wheel_knob(m(false, false, true), false),
            WheelKnob::TimeBase
        );
    }
}
