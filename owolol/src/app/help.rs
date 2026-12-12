//! The help window: what the controls do, in the program itself.

use egui::{Grid, RichText, Ui};

/// What the mouse wheel does over the waveform, by the keys held down.
const WHEEL: [(&str, &str); 7] = [
    ("Wheel", "Time base (zoom in time)"),
    ("Shift + wheel", "Horizontal position"),
    ("Ctrl + wheel", "CH1 scale (CH2 if CH1 is off)"),
    ("Ctrl + Shift + wheel", "CH1 position"),
    ("Ctrl + Alt + wheel", "CH2 scale"),
    ("Ctrl + Alt + Shift + wheel", "CH2 position"),
    ("Alt + wheel", "Trigger level (with Shift: bigger steps)"),
];

const KEYS: [(&str, &str); 5] = [
    (
        "PageUp / PageDown",
        "Like the wheel, with Ctrl and Alt as above",
    ),
    ("Left / Right", "Horizontal position"),
    ("Up / Down", "CH1 position (with Alt: CH2)"),
    ("Shift / Ctrl with arrows", "Bigger / smaller steps"),
    ("M", "Measurements on or off"),
];

/// Title and text of the other sections.
const SECTIONS: [(&str, &str); 8] = [
    (
        "Knobs",
        "Turn a knob by scrolling the mouse wheel over it, or by dragging it up or down. \
         Clockwise zooms in or moves up or to the right. On the position knobs, Ctrl gives finer \
         and Shift coarser steps. The boxes below the knobs take an exact value.\n\
         A change shows at once, with the waveform dimmed as a preview, until the oscilloscope \
         has caught up.",
    ),
    (
        "Side panel",
        "Scope: Auto (lets the oscilloscope pick scales and trigger), the knobs, trigger and \
         acquisition settings.\n\
         Tools: cursors and the other display tools, the generator, the piezo tests and saved \
         set-ups.",
    ),
    (
        "Top bar",
        "Running / Stopped: stops the acquisition to look at a waveform, and starts it again.\n\
         FFT, XY, Trend, Sweep, Decode: what the lower half of the window shows. Click the active one \
         again to close it.\n\
         Measure: the bar with measurements at the bottom.\n\
         save CSV: the waveforms as a table. save PNG: a picture of the window. Both go to the \
         folder the program was started in.\n\
         DMM: the multimeter reading; switch the oscilloscope to its multimeter first.",
    ),
    (
        "Measurements",
        "Worked out from each waveform as it is on the screen. Frequency, period, duty cycle \
         and rise time need two rising edges on the screen and a signal of at least a fifth of \
         a division. Phase is CH2 relative to CH1.\n\
         Hover over a value for its lowest, mean and highest so far. Click it to plot it over \
         time in the Trend view.",
    ),
    (
        "Display tools",
        "Cursors: drag in the waveform to move the nearest one; the readout is in the corner \
         of the plot.\n\
         Average: the mean of the last so many frames, for a repeating signal in noise.\n\
         Persist: earlier frames stay visible, dimmed.\n\
         Math: a third trace made from the channels, with its own scale.\n\
         Reference: Store keeps the waveforms as they are now, dashed, to compare with.\n\
         Mask: counts the frames that stay near the reference and the ones that do not.",
    ),
    (
        "Decode: serial protocols",
        "Capture reads the whole memory of the oscilloscope instead of one screen: about 8000 \
         samples per channel, 16 divisions of the time base. The oscilloscope stops for some \
         seconds meanwhile. Set the time base so that a bit is at least a fiftieth of a \
         division, and trigger on the start of the message.\n\
         Then pick the protocol and the channel: UART (serial ports, RS-485, Modbus, MIDI, \
         DMX, GPS), I2C, SPI (clock and one data line), CAN, 1-Wire, PS/2, infrared remote \
         controls (NEC), WS2812 LED strips, DHT11/22 sensors. The bit rate is measured unless \
         you type one. What was decoded is above the plot as text that can be copied, and in \
         the plot as boxes; red ones failed a check (framing, parity, checksum).\n\
         In the plot: drag to move, Ctrl + wheel to zoom, double click for all of it.",
    ),
    (
        "Piezo: frequency sweep",
        "The generator steps through the frequencies and both channels measure.\n\
         Transfer: generator to the driven piezo and the drive channel, the other channel on \
         the receiving piezo. Shows gain and phase.\n\
         Impedance: generator, resistor, piezo and ground in a row; the drive channel on the \
         generator, the other across the piezo. Shows the impedance, the equivalent circuit \
         and matching parts.\n\
         The resonances are listed with frequency, Q and size. \"Q ?\" means the steps are too \
         coarse: use zoom. \"Keep as\" holds a curve to compare later sweeps with.\n\
         \"Run script\" runs the sweeps listed in a text file one after the other, saves each \
         under its name and stops where the file says to wait for you.",
    ),
    (
        "Piezo: pulse test",
        "Set up puts a slow square wave on the generator; every edge makes the piezo ring. \
         Ring-down gives the Q from how long the ringing lasts: slow time base for the decay, \
         a fast one once for the frequency. Time of flight gives when the pulse arrives on the \
         other channel.",
    ),
];

pub fn ui(ui: &mut Ui) {
    let table = |ui: &mut Ui, id: &str, rows: &[(&str, &str)]| {
        Grid::new(id).num_columns(2).striped(true).show(ui, |ui| {
            for (keys, what) in rows {
                ui.label(RichText::new(*keys).strong());
                ui.label(*what);
                ui.end_row();
            }
        });
    };
    ui.heading("Mouse wheel over the waveform");
    ui.label("Scrolling up zooms in, or moves up or to the right.");
    table(ui, "help_wheel", &WHEEL);
    ui.add_space(8.0);
    ui.heading("Keyboard");
    table(ui, "help_keys", &KEYS);
    for (title, text) in SECTIONS {
        ui.add_space(8.0);
        ui.heading(title);
        ui.label(text);
    }
}

pub fn about(ui: &mut Ui) {
    ui.heading("owolol");
    ui.label(format!("Version {}", env!("CARGO_PKG_VERSION")));
    ui.add_space(6.0);
    ui.label(
        "An oscilloscope program and command line tool for the Owon HDS200 series of handheld \
         oscilloscopes with waveform generator.",
    );
    ui.add_space(6.0);
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing.x = 0.0;
        ui.label("A fork of ");
        ui.hyperlink_to("owowon", "https://github.com/seritools/owowon");
        ui.label(
            " by seritools, extended with Linux support, the newer firmware of the HDS272S, \
                  a redesigned interface, analysis tools and piezo tests.",
        );
    });
    ui.add_space(6.0);
    ui.hyperlink_to("Source code", "https://github.com/embd-gh/owolol");
    ui.label(format!("Licence: {}", env!("CARGO_PKG_LICENSE")));
    ui.small("Not affiliated with Owon.");
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::{wheel_knob, WheelKnob};
    use egui::Modifiers;

    /// The help text must say what the program does.
    #[test]
    fn wheel_table_matches_the_wheel() {
        let expected = [
            WheelKnob::TimeBase,
            WheelKnob::HorizontalPosition,
            WheelKnob::VerticalScale,
            WheelKnob::VerticalPosition,
            WheelKnob::VerticalScale,
            WheelKnob::VerticalPosition,
            WheelKnob::TriggerLevel,
        ];
        for ((keys, _), knob) in WHEEL.into_iter().zip(expected) {
            let ctrl = keys.contains("Ctrl");
            let modifiers = Modifiers {
                command: ctrl,
                ctrl,
                alt: keys.contains("Alt"),
                shift: keys.contains("Shift"),
                mac_cmd: false,
            };
            assert_eq!(wheel_knob(modifiers, true), knob, "{keys}");
        }
    }
}
