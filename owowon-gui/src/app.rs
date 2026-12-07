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
    vec2, Align, Color32, Context, Direction, FontFamily, FontId, Label, Layout, Modifiers,
    RichText, Rounding, ScrollArea, Stroke, TextStyle, Ui,
};
use owowon::{
    data::{
        awg::{AwgConfig, AWG_MODES},
        head::{Channel, DataHeader, RunStatus},
        measurement::Measurements,
    },
    device::Device,
    InitialDeviceRunConfig, OscilloscopeCommand, OscilloscopeMessage, OscilloscopeRunCommand,
};
use std::{
    fmt::Write,
    time::{Duration, Instant},
};

mod analysis;
mod cmds;
mod plot;
mod shortcuts;
mod side_panel;
mod sweep_ui;
mod utils;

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
    measurements: Option<[Measurements; 2]>,
    acquisition_duration: Duration,
}

#[derive(Default, serde::Deserialize, serde::Serialize)]
#[serde(default)]
pub struct PersistentState {
    selected_device: Option<String>,
    measurements_enabled: bool,
    show_fft: bool,
    /// number of frames the FFT is averaged over
    fft_average: u32,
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

    osc_ui_state: OscilloscopeUiState,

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
        self.persistent_state.measurements_enabled = self.osc_ui_state.measurements.is_some();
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

        egui::TopBottomPanel::top("top_bar").show(ctx, |ui| self.top_panel_ui(ui));

        if let Some(measurements) = &self.osc_ui_state.measurements {
            egui::TopBottomPanel::bottom("bottom_bar").show(ctx, |ui| {
                ui.set_enabled(self.device_run.is_running());
                bottom_panel_ui(ui, &self.osc_ui_state.head, measurements);
            });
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
                    let devices = match owowon::device::list_device_ids() {
                        Ok(devices) => devices,
                        Err(e) => {
                            ui.label(snafu::Report::from_error(e).to_string());
                            return;
                        }
                    };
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
                cmd.toggle_measurements(&self.osc_ui_state);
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
        match Device::blocking_from_device_id(device_id).map(|d| {
            DeviceRun::new(
                d,
                ctx,
                InitialDeviceRunConfig {
                    measurements_enabled: self.persistent_state.measurements_enabled,
                },
            )
        }) {
            Ok(run) => {
                self.last_device_error = None;
                self.device_run = DeviceRunState::Running(run)
            }
            Err(e) => {
                self.last_device_error = Some(snafu::Report::from_error(e).to_string());
                self.device_run = DeviceRunState::Stopped;
            }
        }
    }

    fn update_device_run(&mut self) {
        self.device_run.update();

        match &mut self.device_run {
            DeviceRunState::Stopped => self.sweep.stopped(),
            DeviceRunState::Error(e) => {
                self.last_device_error = Some(snafu::Report::from_error(&*e).to_string());
                self.device_run = DeviceRunState::Stopped;
            }
            DeviceRunState::Running(run) => {
                let channel = run.message_channel();

                // everything that arrived: one frame can come with several messages
                while let Ok(message) = channel.try_recv() {
                    match message {
                        OscilloscopeMessage::Data(data) => {
                            let mut target = data.signal_data.header;
                            hold_sent_settings(
                                &mut target,
                                &mut self.sent_settings,
                                Instant::now(),
                            );
                            let state = &mut self.osc_ui_state;
                            let average = self.persistent_state.fft_average;
                            update_osc_ui_state(state, data, target, average);
                        }
                        OscilloscopeMessage::Awg(awg_config) => {
                            update_awg_state(&mut self.awg_state, awg_config)
                        }
                        OscilloscopeMessage::Sweep(event) => self.sweep.on_event(event),
                    }
                }
            }
        }
    }

    fn top_panel_ui(&mut self, ui: &mut Ui) {
        if !self.device_run.is_running() {
            return;
        }

        let head = &self.osc_ui_state.head;

        ui.columns(3, |columns| {
            columns[0].with_layout(Layout::left_to_right(Align::Center), |ui| {
                if ui.button("disconnect").clicked() {
                    self.device_run.stop();
                }
                ui.toggle_value(&mut self.sweep.show, "Sweep")
                    .on_hover_text("Show the results of the piezo sweep below the waveform");
                ui.toggle_value(&mut self.persistent_state.show_fft, "FFT");
                if self.persistent_state.show_fft {
                    ui.add(
                        egui::DragValue::new(&mut self.persistent_state.fft_average)
                            .clamp_range(1..=1000)
                            .prefix("avg "),
                    )
                    .on_hover_text("Number of frames the FFT is averaged over");
                }
                if ui.button("save CSV").clicked() {
                    self.last_export = Some(save_csv(&self.osc_ui_state));
                }
                if let Some(last_export) = &self.last_export {
                    ui.small(last_export);
                }
            });

            columns[1].with_layout(Layout::centered_and_justified(Direction::TopDown), |ui| {
                ui.label({
                    let rt = RichText::new(head.run_status.to_string());
                    match head.run_status {
                        RunStatus::Stopped => rt.color(Color32::RED),
                        RunStatus::Triggering => rt.color(Color32::GREEN),
                        _ => rt,
                    }
                })
            });

            columns[2].columns(2, |columns| {
                columns[0].with_layout(Layout::right_to_left(Align::Center), |ui| {
                    ui.label(self.osc_ui_state.head.sample.sampling_rate.to_string());
                });
                columns[1].with_layout(Layout::right_to_left(Align::Center), |ui| {
                    ui.label(format!(
                        "Acq: {}ms",
                        self.osc_ui_state.acquisition_duration.as_millis()
                    ));
                });
            });
        });
    }
}

/// What the mouse wheel (or `PageUp`/`PageDown`) over the waveform adjusts.
#[derive(Debug, PartialEq)]
enum WheelKnob {
    TimeBase,
    HorizontalPosition,
    /// of CH1, or of CH2 with Alt
    VerticalScale,
    VerticalPosition,
    TriggerLevel,
}

/// Ctrl selects a channel and Alt alone the trigger; with `shift_selects_position`, Shift switches
/// from the scale knob of a section to its position knob.
fn wheel_knob(modifiers: Modifiers, shift_selects_position: bool) -> WheelKnob {
    let position = shift_selects_position && modifiers.shift;
    match (modifiers.command, modifiers.alt, position) {
        (true, _, false) => WheelKnob::VerticalScale,
        (true, _, true) => WheelKnob::VerticalPosition,
        (false, true, _) => WheelKnob::TriggerLevel,
        (false, false, false) => WheelKnob::TimeBase,
        (false, false, true) => WheelKnob::HorizontalPosition,
    }
}

fn bottom_panel_ui(ui: &mut Ui, head: &DataHeader, measurements: &[Measurements; 2]) {
    if head.channel_enabled(Channel::Ch1) {
        ui.columns(Measurements::MEASUREMENT_COUNT, |cols| {
            for (index, measurement) in measurements[0].for_display().into_iter().enumerate() {
                cols[index].add(Label::new(measurement).wrap(false));
            }
        });
    }
    if head.channel_enabled(Channel::Ch2) {
        ui.columns(Measurements::MEASUREMENT_COUNT, |cols| {
            for (index, measurement) in measurements[1].for_display().into_iter().enumerate() {
                cols[index].add(Label::new(measurement).wrap(false));
            }
        });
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
        .join(format!("owowon-{secs}.csv"));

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
    fft_average: u32,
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
        );
    }

    state.measurements = data.measurements;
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
