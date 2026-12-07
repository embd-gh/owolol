use super::{
    utils::{
        calc_new_horizontal_offset, calc_new_trigger_level, calc_new_vertical_offset,
        selected_time_base, selected_voltage,
    },
    AwgState, OwowonApp, CH1_COLOR, CH2_COLOR,
};
use crate::{knob::Knob, optional_sender::OptionalSender};
use egui::{
    vec2, Align, Button, Color32, ComboBox, Frame, Layout, Margin, Modifiers, Response, RichText,
    Rounding, Sense, Stroke, TextEdit, TextStyle, Ui,
};
use owowon::{
    consts::{PROBE_ATTENUATIONS, TIME_BASES, VERTICAL_SCALES},
    data::{
        awg::AWG_MODES,
        head::{
            Channel, ChannelCoupling, ChannelInfo, DataHeader, MemoryDepth, SampleType,
            TriggerCoupling, TriggerEdge, TriggerSweep,
        },
        units::{Frequency, Time, Voltage},
    },
    scaled_number::ScaledNumber,
    OscilloscopeCommand, OscilloscopeRunCommand,
};
use std::fmt::Write;

const HORIZONTAL_COLOR: Color32 = Color32::from_rgb(205, 210, 220);
const TRIGGER_COLOR: Color32 = Color32::from_rgb(255, 140, 60);
const GENERAL_COLOR: Color32 = Color32::from_rgb(150, 155, 165);

/// How far a position knob is drawn rotated per grid division of offset
const POSITION_TURNS_PER_DIV: f32 = 0.25;
/// One trigger level step is only 1/25 division, so this knob turns faster to show it
const LEVEL_TURNS_PER_DIV: f32 = 1.0;

/// How far the trigger level knob is drawn turned. The level is a voltage, but its steps are a
/// fraction of a division, so the rotation cannot simply follow the value: changing the scale of
/// the channel would spin the knob while the level stays the same.
#[derive(Default)]
pub struct TriggerKnob {
    turns: f32,
    /// level and volts per division when last looked at
    seen: Option<(f64, f64)>,
}

impl TriggerKnob {
    /// Turns the knob by as much as the level changed, unless the scale changed as well.
    fn follow(&mut self, level: f64, volts_per_div: f64) {
        if let Some((seen_level, seen_scale)) = self.seen {
            if seen_scale == volts_per_div && volts_per_div > 0.0 {
                self.turns += ((level - seen_level) / volts_per_div) as f32 * LEVEL_TURNS_PER_DIV;
            }
        }
        self.seen = Some((level, volts_per_div));
    }
}

type Commands = OptionalSender<OscilloscopeRunCommand>;

pub(crate) fn ui(app: &mut OwowonApp, ui: &mut Ui, command_tx: &Commands) {
    let head = &app.osc_ui_state.head;
    let modifiers = ui.input(|input| input.modifiers);

    ui.add_space(ui.style().spacing.item_spacing.y);
    // Two pages, so that the knobs stay in reach without scrolling past everything else.
    ui.columns(2, |cols| {
        for (col, (tab, text, hint)) in cols.iter_mut().zip([
            (
                SideTab::Scope,
                "Scope",
                "Scales, positions, trigger and acquisition",
            ),
            (
                SideTab::Tools,
                "Tools",
                "Cursors and other display tools, generator, piezo tests, saved set-ups",
            ),
        ]) {
            col.vertical_centered_justified(|ui| {
                ui.selectable_value(&mut app.side_tab, tab, text)
                    .on_hover_text(hint);
            });
        }
    });
    if app.side_tab == SideTab::Tools {
        tools_page(app, ui, command_tx);
        return;
    }

    // big and first on the page: the way out of any setting that shows nothing
    let auto = Button::new(
        RichText::new("AUTO")
            .size(18.0)
            .strong()
            .color(Color32::from_rgb(150, 225, 165)),
    )
    // muted: easy to find without shouting
    .fill(Color32::from_rgb(34, 58, 42))
    .stroke(Stroke::new(1.0, Color32::from_rgb(70, 130, 85)))
    .min_size(vec2(0.0, 40.0));
    ui.vertical_centered_justified(|ui| {
        if ui
            .add(auto)
            .on_hover_text("Let the oscilloscope pick the scales and the trigger for the signal")
            .clicked()
        {
            command_tx.run_auto();
        }
    });

    section(
        ui,
        "HORIZONTAL",
        HORIZONTAL_COLOR,
        |_| {},
        |ui| {
            horizontal_ui(
                ui,
                head,
                &mut app.horizontal_offset_string,
                modifiers,
                command_tx,
            )
        },
    );

    for (channel, color, offset_string) in [
        (Channel::Ch1, CH1_COLOR, &mut app.ch1_offset_string),
        (Channel::Ch2, CH2_COLOR, &mut app.ch2_offset_string),
    ] {
        let ch = head.channel(channel);
        let displayed: bool = ch.display.into();
        section(
            ui,
            &channel.to_string(),
            color,
            |ui| {
                let text = if displayed { "ON" } else { "OFF" };
                if ui.add(Button::new(text).selected(displayed)).clicked() {
                    command_tx.set_channel_display(channel, !displayed);
                }
                probe_ui(ui, ch, command_tx);
            },
            |ui| channel_ui(ui, ch, color, offset_string, modifiers, command_tx),
        );
    }

    section(
        ui,
        "TRIGGER",
        TRIGGER_COLOR,
        |_| {},
        |ui| {
            trigger_ui(
                ui,
                head,
                &mut app.trigger_level_string,
                &mut app.trigger_knob,
                modifiers,
                command_tx,
            )
        },
    );

    section(
        ui,
        "ACQUIRE",
        GENERAL_COLOR,
        |_| {},
        |ui| {
            ui.columns(2, |cols| {
                caption(&mut cols[0], "Mode");
                choice(
                    &mut cols[0],
                    head.sample.sample_type,
                    &[(SampleType::Sample, "Sample"), (SampleType::Peak, "Peak")],
                    |mode| command_tx.set_acquisition_mode(mode),
                );
                caption(&mut cols[1], "Memory depth");
                choice(
                    &mut cols[1],
                    head.sample.depmem,
                    &[(MemoryDepth::FourK, "4K"), (MemoryDepth::EightK, "8K")],
                    |depth| command_tx.set_acquisition_depth(depth),
                );
            });
        },
    );

    caption(
        ui,
        "Turn a knob by scrolling over it or dragging it up/down.\n\
         Position knobs: Ctrl = fine, Shift = coarse.",
    );
}

/// Which page of the side panel is shown.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum SideTab {
    #[default]
    Scope,
    Tools,
}

fn tools_page(app: &mut OwowonApp, ui: &mut Ui, command_tx: &Commands) {
    section(
        ui,
        "DISPLAY",
        GENERAL_COLOR,
        |_| {},
        |ui| app.tools.panel(ui, &app.osc_ui_state),
    );

    section(
        ui,
        "GENERATOR",
        GENERAL_COLOR,
        |_| {},
        |ui| {
            ui.collapsing("Waveform generator", |ui| {
                awg(ui, &mut app.awg_state, command_tx)
            });
        },
    );

    section(
        ui,
        "PIEZO",
        GENERAL_COLOR,
        |_| {},
        |ui| {
            ui.collapsing("Frequency sweep", |ui| app.sweep.panel(ui, command_tx));
            // only shown while its panel is open
            app.pulse.marker = None;
            ui.collapsing("Pulse test", |ui| {
                app.pulse
                    .panel(ui, &app.osc_ui_state, &app.tools, command_tx)
            });
        },
    );

    section(
        ui,
        "SET-UPS",
        GENERAL_COLOR,
        |_| {},
        |ui| setups_ui(app, ui, command_tx),
    );
}

/// Scales, positions and trigger settings under a name, kept between sessions.
fn setups_ui(app: &mut OwowonApp, ui: &mut Ui, command_tx: &Commands) {
    ui.horizontal(|ui| {
        let save = ui
            .button("Save as")
            .on_hover_text("Keep the scales, positions and trigger settings as they are now")
            .clicked();
        ui.add(
            TextEdit::singleline(&mut app.setup_name)
                .hint_text("name")
                .desired_width(f32::INFINITY),
        );
        let name = app.setup_name.trim();
        if save && !name.is_empty() {
            let setup = super::setups::Setup::of(name.to_owned(), &app.osc_ui_state.head);
            let setups = &mut app.persistent_state.setups;
            // the same name again replaces the earlier one
            setups.retain(|existing| existing.name != setup.name);
            setups.push(setup);
            app.setup_name.clear();
        }
    });
    let mut forget = None;
    for (index, setup) in app.persistent_state.setups.iter().enumerate() {
        ui.horizontal(|ui| {
            if ui
                .button(&setup.name)
                .on_hover_text("Bring this set-up back")
                .clicked()
            {
                for command in setup.commands() {
                    command_tx.send(command);
                }
            }
            if ui.small_button("×").on_hover_text("Forget it").clicked() {
                forget = Some(index);
            }
        });
    }
    if let Some(index) = forget {
        app.persistent_state.setups.remove(index);
    }
}

/// A framed block of controls with a colored title, like the areas of a front panel.
fn section(
    ui: &mut Ui,
    title: &str,
    accent: Color32,
    title_bar: impl FnOnce(&mut Ui),
    body: impl FnOnce(&mut Ui),
) {
    Frame::none()
        .fill(Color32::from_gray(29))
        .stroke(Stroke::new(1.0, Color32::from_gray(50)))
        .rounding(Rounding::same(8.0))
        .inner_margin(Margin::same(8.0))
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label(RichText::new(title).color(accent).strong().size(13.0));
                ui.with_layout(Layout::right_to_left(Align::Center), title_bar);
            });
            let (line, _) = ui.allocate_exact_size(vec2(ui.available_width(), 2.0), Sense::hover());
            ui.painter()
                .rect_filled(line, 1.0, accent.gamma_multiply(0.55));

            body(ui);
        });
}

fn caption(ui: &mut Ui, text: &str) -> Response {
    ui.label(
        RichText::new(text)
            .size(12.0)
            .color(Color32::from_gray(145)),
    )
}

/// A row of buttons of which one is selected.
fn choice<T: PartialEq + Copy>(
    ui: &mut Ui,
    current: T,
    options: &[(T, &str)],
    mut select: impl FnMut(T),
) {
    ui.columns(options.len(), |cols| {
        for (col, &(value, text)) in cols.iter_mut().zip(options) {
            col.vertical_centered_justified(|ui| {
                if ui
                    .add(Button::new(text).selected(current == value))
                    .clicked()
                {
                    select(value);
                }
            });
        }
    });
}

/// Applies the knob `steps` to the index of a scale table. Clockwise zooms in, like on the device.
fn turned_index(selected: usize, steps: i32, len: usize) -> usize {
    (selected as i32 - steps).clamp(0, len as i32 - 1) as usize
}

fn horizontal_ui(
    ui: &mut Ui,
    head: &DataHeader,
    horizontal_offset_string: &mut String,
    modifiers: Modifiers,
    command_tx: &Commands,
) {
    let (selected, selected_timebase, _, _) = selected_time_base(head);
    let count = TIME_BASES.len();

    ui.columns(2, |cols| {
        let ui = &mut cols[0];
        let steps = Knob::selector("Scale", count - 1 - selected, count, HORIZONTAL_COLOR).show(ui);
        let mut index = turned_index(selected, steps, count);
        ComboBox::from_id_source("time_base")
            .width(ui.available_width())
            .show_index(ui, &mut index, count, |i| format!("{} /div", TIME_BASES[i]));
        if index != selected {
            command_tx.set_time_scale(TIME_BASES[index]);
        }

        let ui = &mut cols[1];
        let turns = -head.time_base.h_offset_grid_divs() as f32 * POSITION_TURNS_PER_DIV;
        let steps = Knob::endless("Position", turns, HORIZONTAL_COLOR).show(ui);
        if steps != 0 {
            // clockwise moves the waveform to the right, which is a smaller offset
            command_tx.set_horizontal_offset(calc_new_horizontal_offset(
                head,
                modifiers,
                -steps as i64,
            ));
        }
        value_box(
            ui,
            horizontal_offset_string,
            |horizontal_offset_string| {
                let trimmed = horizontal_offset_string.trim();
                if let Some(o) = trimmed
                    .parse::<Time>()
                    .map(|time| time.0 / selected_timebase.0)
                    .ok()
                    .or_else(|| trimmed.parse::<f64>().ok())
                {
                    command_tx.set_horizontal_offset(o);
                }
            },
            |horizontal_offset_string| {
                horizontal_offset_string.clear();
                let _ = write!(
                    horizontal_offset_string,
                    "{}s",
                    ScaledNumber(head.time_base.h_offset_grid_divs() * selected_timebase.0)
                );
            },
        );
    });
}

fn channel_ui(
    ui: &mut Ui,
    ch: &ChannelInfo,
    color: Color32,
    offset_string: &mut String,
    modifiers: Modifiers,
    command_tx: &Commands,
) {
    let channel = ch.channel;
    let attenuation = ch.probe;
    let (selected, _, _, _) = selected_voltage(ch);
    let count = VERTICAL_SCALES.len();

    ui.columns(2, |cols| {
        let ui = &mut cols[0];
        let steps = Knob::selector("Scale", count - 1 - selected, count, color).show(ui);
        let mut index = turned_index(selected, steps, count);
        ComboBox::from_id_source(format!("combobox_{channel}_vscale"))
            .width(ui.available_width())
            .show_index(ui, &mut index, count, |i| {
                format!(
                    "{:.2} /div",
                    Voltage(VERTICAL_SCALES[i].0 * (attenuation.0 as f64))
                )
            });
        if index != selected {
            command_tx.set_vertical_scale(channel, VERTICAL_SCALES[index], attenuation);
        }

        let ui = &mut cols[1];
        let turns = ch.offset_grid_divs() as f32 * POSITION_TURNS_PER_DIV;
        let steps = Knob::endless("Position", turns, color).show(ui);
        if steps != 0 {
            command_tx.set_vertical_offset(
                channel,
                calc_new_vertical_offset(ch, modifiers, steps as i64),
            );
        }
        value_box(
            ui,
            offset_string,
            |offset_string| {
                let trimmed = offset_string.trim();
                if let Some(vertical_offset) = trimmed
                    .parse::<Voltage>()
                    .map(|voltage| voltage.0 / ch.scale_attenuated().0)
                    .ok()
                    .or_else(|| trimmed.parse::<f64>().ok())
                {
                    command_tx.set_vertical_offset(channel, vertical_offset);
                }
            },
            |offset_string| {
                offset_string.clear();
                let _ = write!(
                    offset_string,
                    "{}",
                    Voltage(ch.offset_grid_divs() * ch.scale_attenuated().0)
                );
            },
        );
    });

    choice(
        ui,
        ch.coupling,
        &[
            (ChannelCoupling::Dc, "DC"),
            (ChannelCoupling::Ac, "AC"),
            (ChannelCoupling::Gnd, "GND"),
        ],
        |coupling| command_tx.set_channel_coupling(channel, coupling),
    );
}

/// Probe attenuation selector, for the title bar of a channel.
fn probe_ui(ui: &mut Ui, ch: &ChannelInfo, command_tx: &Commands) {
    let selected = PROBE_ATTENUATIONS
        .iter()
        .position(|&v| v == ch.probe)
        .unwrap_or(0);
    let mut index = selected;
    ComboBox::from_id_source(format!("combobox_{}_attenuation", ch.channel))
        .width(76.0)
        .show_index(ui, &mut index, PROBE_ATTENUATIONS.len(), |i| {
            PROBE_ATTENUATIONS[i].to_string()
        })
        .on_hover_text("Probe attenuation");
    if index != selected {
        command_tx.send(OscilloscopeCommand::SetChannelAttenuation(
            ch.channel,
            PROBE_ATTENUATIONS[index],
        ));
    }
}

fn trigger_ui(
    ui: &mut Ui,
    head: &DataHeader,
    trigger_level_string: &mut String,
    knob: &mut TriggerKnob,
    modifiers: Modifiers,
    command_tx: &Commands,
) {
    let trigger = &head.trigger.items;
    knob.follow(
        trigger.level.0,
        head.channel(trigger.channel).scale_attenuated().0,
    );

    ui.columns(2, |cols| {
        let ui = &mut cols[0];
        let steps = Knob::endless("Level", knob.turns, TRIGGER_COLOR).show(ui);
        if steps != 0 {
            command_tx.set_trigger_level(calc_new_trigger_level(head, modifiers, steps as i64));
        }
        value_box(
            ui,
            trigger_level_string,
            |trigger_level_string| {
                let s = trigger_level_string.trim();
                if let Some(voltage) = s
                    .parse::<Voltage>()
                    .ok()
                    .or_else(|| s.parse::<ScaledNumber>().map(|f| Voltage(f.0)).ok())
                    .or_else(|| s.parse::<f64>().map(Voltage).ok())
                {
                    command_tx.set_trigger_level(voltage);
                }
            },
            |trigger_level_string| {
                trigger_level_string.clear();
                let _ = write!(trigger_level_string, "{}", trigger.level);
            },
        );

        let ui = &mut cols[1];
        caption(ui, "Source");
        choice(
            ui,
            trigger.channel,
            &[(Channel::Ch1, "CH1"), (Channel::Ch2, "CH2")],
            |channel| command_tx.set_trigger_source(channel),
        );
        caption(ui, "Edge");
        choice(
            ui,
            trigger.edge,
            &[
                (TriggerEdge::Rising, "Rising"),
                (TriggerEdge::Falling, "Falling"),
            ],
            |edge| command_tx.set_trigger_edge(edge),
        );
        caption(ui, "Coupling");
        choice(
            ui,
            trigger.coupling,
            &[(TriggerCoupling::Dc, "DC"), (TriggerCoupling::Ac, "AC")],
            |coupling| command_tx.set_trigger_coupling(coupling),
        );
    });

    caption(ui, "Sweep (see tooltip)").on_hover_text(
        "\
'Normal' mode is broken with USB transfer.

There is no way to restart the acquisition in 'Single' trigger mode.
You'll have to press the play/pause button on the device itself.",
    );
    choice(
        ui,
        trigger.sweep,
        &[
            (TriggerSweep::Auto, "Auto"),
            (TriggerSweep::Single, "Single"),
        ],
        |sweep| command_tx.set_trigger_sweep(sweep),
    );
}

/// Text box showing a value; typing a new one and leaving the box applies it.
fn value_box(
    ui: &mut Ui,
    string: &mut String,
    on_lost_focus: impl FnOnce(&mut String),
    update_without_focus: impl FnOnce(&mut String),
) {
    let textbox = ui.add(
        TextEdit::singleline(string)
            .horizontal_align(Align::Center)
            .desired_width(f32::INFINITY),
    );
    if textbox.lost_focus() {
        on_lost_focus(string);
    } else if !textbox.has_focus() {
        update_without_focus(string);
    }
}

fn awg(ui: &mut Ui, awg_state: &mut AwgState, command_tx: &OptionalSender<OscilloscopeRunCommand>) {
    ui.horizontal(|ui| {
        if ui.button("Read config").clicked() {
            command_tx.read_awg_config();
        }
        if ui.button("Set config").clicked() {
            // parse here to work around egui not having an easy way for regular focus loss update
            // (only works on enter/tab with textboxes for some reason)
            parse_awg_freq(awg_state);
            parse_awg_voltage(
                &mut awg_state.config.amplitude,
                &mut awg_state.amplitude,
                Voltage(1.0),
            );
            parse_awg_voltage(
                &mut awg_state.config.offset,
                &mut awg_state.offset,
                Voltage(0.0),
            );
            command_tx.set_awg_config(awg_state.config);
        }
    });

    ui.checkbox(&mut awg_state.config.enabled, "Enabled");

    ui.label("Function");
    if ComboBox::from_id_source("awg_mode")
        .width(200.0)
        .show_index(ui, &mut awg_state.mode_index, AWG_MODES.len(), |i| {
            AWG_MODES[i].to_string()
        })
        .changed()
    {
        awg_state.config.mode = AWG_MODES[awg_state.mode_index];
    }

    ui.label("Frequency");
    if TextEdit::singleline(&mut awg_state.frequency)
        .font(TextStyle::Button)
        .desired_width(f32::INFINITY)
        .show(ui)
        .response
        .lost_focus()
    {
        parse_awg_freq(awg_state);
    };

    ui.label("Amplitude");
    if TextEdit::singleline(&mut awg_state.amplitude)
        .font(TextStyle::Button)
        .desired_width(f32::INFINITY)
        .show(ui)
        .response
        .lost_focus()
    {
        parse_awg_voltage(
            &mut awg_state.config.amplitude,
            &mut awg_state.amplitude,
            Voltage(1.0),
        );
    };

    ui.label("Offset");
    if TextEdit::singleline(&mut awg_state.offset)
        .font(TextStyle::Button)
        .desired_width(f32::INFINITY)
        .show(ui)
        .response
        .lost_focus()
    {
        parse_awg_voltage(
            &mut awg_state.config.offset,
            &mut awg_state.offset,
            Voltage(0.0),
        );
    };
}

fn parse_awg_freq(awg_state: &mut AwgState) {
    let s = awg_state.frequency.trim();
    let freq = if let Some(freq) = s
        .parse::<Frequency>()
        .ok()
        .or_else(|| s.parse::<ScaledNumber>().map(|f| Frequency(f.0)).ok())
        .or_else(|| s.parse::<f64>().map(Frequency).ok())
    {
        awg_state.config.frequency = freq;
        freq
    } else {
        Frequency(1_000_000.0)
    };
    awg_state.frequency.clear();
    let _ = write!(&mut awg_state.frequency, "{freq}");
}

fn parse_awg_voltage(config: &mut Voltage, string: &mut String, default: Voltage) {
    let s = string.trim();
    let val = if let Some(voltage) = s
        .parse::<Voltage>()
        .ok()
        .or_else(|| s.parse::<ScaledNumber>().map(|f| Voltage(f.0)).ok())
        .or_else(|| s.parse::<f64>().map(Voltage).ok())
    {
        *config = voltage;
        voltage
    } else {
        *config = default;
        default
    };
    string.clear();
    let _ = write!(string, "{val}");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn trigger_knob_turns_with_the_level_but_not_with_the_scale() {
        let mut knob = TriggerKnob::default();
        knob.follow(1.0, 2.0);
        assert_eq!(knob.turns, 0.0);
        // the level goes up by half a division
        knob.follow(2.0, 2.0);
        assert_eq!(knob.turns, 0.5 * LEVEL_TURNS_PER_DIV);
        // zooming in on the channel leaves the knob alone, even if the oscilloscope lowers the level
        knob.follow(2.0, 1.0);
        knob.follow(1.5, 0.5);
        assert_eq!(knob.turns, 0.5 * LEVEL_TURNS_PER_DIV);
        // and it turns again from there
        knob.follow(1.0, 0.5);
        assert_eq!(knob.turns, -0.5 * LEVEL_TURNS_PER_DIV);
    }
}
