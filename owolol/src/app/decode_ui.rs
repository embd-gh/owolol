//! The memory of the oscilloscope, and a serial protocol decoded from it.

use super::{sweep_ui::number, CH1_COLOR, CH2_COLOR};
use egui::{Color32, ComboBox, RichText, Stroke, TextEdit, Ui};
use egui_plot::{Line, Plot, PlotPoint, PlotPoints, Polygon, Text};
use owowon::{
    capture::Capture,
    decode::{self, Clocked, Item, Parity, Uart},
    scaled_number::ScaledNumber,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Protocol {
    #[default]
    Uart,
    I2c,
    Spi,
    Can,
    OneWire,
    Ps2,
    Nec,
    Ws2812,
    Dht,
}

impl Protocol {
    const ALL: [Self; 9] = [
        Self::Uart,
        Self::I2c,
        Self::Spi,
        Self::Can,
        Self::OneWire,
        Self::Ps2,
        Self::Nec,
        Self::Ws2812,
        Self::Dht,
    ];

    fn name(self) -> &'static str {
        match self {
            Self::Uart => "UART",
            Self::I2c => "I2C",
            Self::Spi => "SPI",
            Self::Can => "CAN",
            Self::OneWire => "1-Wire",
            Self::Ps2 => "PS/2",
            Self::Nec => "Infrared (NEC)",
            Self::Ws2812 => "WS2812 LEDs",
            Self::Dht => "DHT11/22",
        }
    }

    fn hint(self) -> &'static str {
        match self {
            Self::Uart => {
                "Serial port: RS-232, TTL, RS-485, and what runs on them (Modbus, MIDI, DMX, \
                 GPS). One channel on the line."
            }
            Self::I2c => "One channel on SDA (data), the other on SCL (clock).",
            Self::Spi => {
                "One channel on the clock, the other on one data line. There is no channel \
                 left for chip select: a pause in the clock separates the transfers."
            }
            Self::Can => "One channel on CAN-H, or on the receive pin of a transceiver.",
            Self::OneWire => "One channel on the data line (DS18B20 and the like).",
            Self::Ps2 => "One channel on the data line, the other on the clock.",
            Self::Nec => "One channel on the output of the infrared receiver.",
            Self::Ws2812 => "One channel on the data input of the strip.",
            Self::Dht => "One channel on the data line of the sensor.",
        }
    }

    /// clock and data, on the two channels
    fn two_lines(self) -> bool {
        matches!(self, Self::I2c | Self::Spi | Self::Ps2)
    }

    fn has_rate(self) -> bool {
        matches!(self, Self::Uart | Self::Can)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Settings {
    pub protocol: Protocol,
    /// the channel on the line, or on the data line of two (the clock is on the other)
    pub line: usize,
    /// bits per second; empty to measure it
    pub rate: String,
    pub parity: Parity,
    /// UART: idle low. CAN: the line is high for a dominant bit (CAN-H).
    pub inverted: bool,
    pub clocked: Clocked,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            protocol: Protocol::default(),
            line: 0,
            rate: String::new(),
            parity: Parity::None,
            inverted: false,
            clocked: Clocked::default(),
        }
    }
}

#[derive(Debug, Default, PartialEq)]
pub struct Decoded {
    pub items: Vec<Item>,
    /// the bit rate that was used, or why there is nothing
    pub note: String,
}

pub fn decode(capture: &Capture, settings: &Settings) -> Decoded {
    let dt = capture.seconds_per_sample;
    let data = &capture.channels[settings.line];
    let other = &capture.channels[1 - settings.line];
    let note = |text: String| Decoded {
        items: Vec::new(),
        note: text,
    };
    if data.is_empty() {
        return note(format!("CH{} was off in this capture", settings.line + 1));
    }
    let protocol = settings.protocol;
    if protocol.two_lines() && other.is_empty() {
        return note(format!("{} needs both channels", protocol.name()));
    }
    let line = decode::logic(data);
    let clock = decode::logic(other);

    // the length of a bit in samples, for the protocols without a clock
    let mut rate_note = String::new();
    let mut bit = 0.0;
    if protocol.has_rate() {
        let rate = match number(&settings.rate, "") {
            Some(rate) if rate > 0.0 => rate,
            _ => match decode::bit_rate(&line, dt) {
                Some(rate) => rate,
                None => {
                    return note(
                        "No bit rate found: no edges, or less than two samples per bit \
                         (capture at a faster time base)"
                            .to_owned(),
                    )
                }
            },
        };
        bit = 1.0 / (rate * dt);
        rate_note = format!("{rate:.0} bit/s, {bit:.1} samples per bit");
        if bit < 3.0 {
            return note(format!(
                "{rate_note}: too few, capture at a faster time base"
            ));
        }
    }

    let items = match protocol {
        Protocol::Uart => {
            let uart = Uart {
                parity: settings.parity,
                inverted: settings.inverted,
                ..Default::default()
            };
            decode::uart(&line, bit, &uart)
        }
        Protocol::I2c => decode::i2c(&clock, &line),
        Protocol::Spi => decode::spi(&clock, &line, &settings.clocked),
        Protocol::Can => decode::can(&line, bit, settings.inverted),
        Protocol::OneWire => decode::one_wire(&line, dt),
        Protocol::Ps2 => decode::ps2(&clock, &line),
        Protocol::Nec => decode::nec(&line, dt),
        Protocol::Ws2812 => decode::ws2812(&line, dt),
        Protocol::Dht => decode::dht(&line, dt),
    };
    Decoded {
        items,
        note: rate_note,
    }
}

/// What was decoded as text: every item, and the bytes as characters where that makes sense.
pub fn summary(decoded: &Decoded, protocol: Protocol) -> String {
    let mut text = String::new();
    for item in &decoded.items {
        text += &item.text;
        text += if item.error { "! " } else { " " };
    }
    if matches!(protocol, Protocol::Uart | Protocol::Spi) && !decoded.items.is_empty() {
        text += "\n";
        for byte in decoded.items.iter().filter_map(|item| item.byte) {
            text.push(match byte {
                b' '..=b'~' => byte as char,
                _ => '·',
            });
        }
    }
    text
}

#[derive(Default)]
pub struct DecodeUi {
    /// set by the Capture button; the app passes it on to the oscilloscope
    pub request: bool,
    busy: bool,
    capture: Option<Capture>,
    error: Option<String>,
    settings: Settings,
}

impl DecodeUi {
    pub fn on_capture(&mut self, result: Result<Capture, String>) {
        self.busy = false;
        match result {
            Ok(capture) => {
                self.capture = Some(capture);
                self.error = None;
            }
            Err(error) => self.error = Some(error),
        }
    }

    /// Returns a message about a file that was saved.
    pub fn ui(&mut self, ui: &mut Ui) -> Option<String> {
        let mut saved = None;
        let settings = &mut self.settings;
        ui.horizontal_wrapped(|ui| {
            if ui
                .button("Capture")
                .on_hover_text(
                    "Reads the whole memory of the oscilloscope: about 8000 samples per \
                     channel, 16 divisions of the time base it is at. The oscilloscope stops \
                     for some seconds while it is read.",
                )
                .clicked()
            {
                self.request = true;
                self.busy = true;
                self.error = None;
            }
            if self.busy {
                ui.spinner();
            }
            ui.separator();
            ComboBox::from_id_source("protocol")
                .selected_text(settings.protocol.name())
                .show_ui(ui, |ui| {
                    for protocol in Protocol::ALL {
                        ui.selectable_value(&mut settings.protocol, protocol, protocol.name())
                            .on_hover_text(protocol.hint());
                    }
                })
                .response
                .on_hover_text(settings.protocol.hint());
            let protocol = settings.protocol;
            ui.label(if protocol.two_lines() {
                "Data on"
            } else {
                "on"
            });
            for (ch, name) in ["CH1", "CH2"].into_iter().enumerate() {
                ui.selectable_value(&mut settings.line, ch, name);
            }
            if protocol.two_lines() {
                ui.label(format!("clock on CH{}", 2 - settings.line));
            }
            if protocol.has_rate() {
                ui.add(
                    TextEdit::singleline(&mut settings.rate)
                        .desired_width(60.0)
                        .hint_text("auto"),
                )
                .on_hover_text("Bits per second, like 9600 or 115.2k. Empty: measured.");
            }
            match protocol {
                Protocol::Uart => {
                    ComboBox::from_id_source("parity")
                        .selected_text(format!("parity {:?}", settings.parity).to_lowercase())
                        .show_ui(ui, |ui| {
                            for parity in [Parity::None, Parity::Even, Parity::Odd] {
                                let name = format!("{parity:?}").to_lowercase();
                                ui.selectable_value(&mut settings.parity, parity, name);
                            }
                        });
                    ui.checkbox(&mut settings.inverted, "inverted")
                        .on_hover_text("The line is low when idle, as on the RS-232 side");
                }
                Protocol::Can => {
                    ui.checkbox(&mut settings.inverted, "CAN-H").on_hover_text(
                        "On: the line is high for a dominant bit (CAN-H against ground). \
                             Off: low, as the receive pin of a transceiver is.",
                    );
                }
                Protocol::Spi => {
                    ui.checkbox(&mut settings.clocked.rising, "rising edge")
                        .on_hover_text("Read the data as the clock rises (modes 0 and 3)");
                    ui.checkbox(&mut settings.clocked.msb_first, "MSB first");
                }
                _ => {}
            }
            if let Some(capture) = &self.capture {
                ui.separator();
                if ui.button("Save CSV").clicked() {
                    saved = Some(save(capture, &decode(capture, settings)));
                }
            }
        });

        if let Some(error) = &self.error {
            ui.colored_label(Color32::LIGHT_RED, error);
        }
        let Some(capture) = &self.capture else {
            ui.label(
                RichText::new(
                    "Nothing captured yet. Set the time base so that one bit is at least a \
                     fiftieth of a division, trigger on the message, then press Capture. \
                     Without a device, Demo has a serial message to try.",
                )
                .weak(),
            );
            return saved;
        };

        let decoded = decode(capture, settings);
        let dt = capture.seconds_per_sample;
        let samples = capture.channels.iter().map(Vec::len).max().unwrap_or(0);
        ui.label(
            RichText::new(format!(
                "{samples} samples at {}Sa/s ({}s).  {}",
                ScaledNumber(1.0 / dt),
                ScaledNumber(samples as f64 * dt),
                decoded.note
            ))
            .weak(),
        );
        let mut text = summary(&decoded, settings.protocol);
        if decoded.items.is_empty() && decoded.note.is_empty() {
            text = format!("No {} found in this capture.", settings.protocol.name());
        }
        egui::ScrollArea::vertical()
            .max_height(56.0)
            .show(ui, |ui| {
                // a text box, so that the result can be selected and copied
                ui.add(
                    TextEdit::multiline(&mut text.as_str())
                        .desired_width(f32::INFINITY)
                        .desired_rows(2)
                        .font(egui::TextStyle::Monospace),
                );
            });
        plot(ui, capture, &decoded.items);
        saved
    }
}

/// Each channel in a lane of its own, like a logic analyser, with the decoded items above.
fn plot(ui: &mut Ui, capture: &Capture, items: &[Item]) {
    let dt = capture.seconds_per_sample;
    let time = |sample: usize| capture.start + sample as f64 * dt;
    let lanes: Vec<(usize, PlotPoints)> = capture
        .channels
        .iter()
        .enumerate()
        .filter(|(_, volts)| !volts.is_empty())
        .map(|(ch, volts)| {
            let low = volts.iter().copied().fold(f64::INFINITY, f64::min);
            let high = volts.iter().copied().fold(f64::NEG_INFINITY, f64::max);
            let span = (high - low).max(1e-9);
            // CH1 above CH2
            let bottom = if ch == 0 { 1.3 } else { 0.0 };
            let points = volts
                .iter()
                .enumerate()
                .map(|(i, v)| [time(i), bottom + (v - low) / span])
                .collect();
            (ch, points)
        })
        .collect();

    Plot::new("capture")
        .include_y(-0.1)
        .include_y(3.0)
        .allow_zoom([true, false])
        .allow_drag([true, false])
        .allow_scroll(false)
        .show_axes([true, false])
        .x_axis_formatter(|x, _, _| format!("{}s", ScaledNumber(x.value)))
        .label_formatter(|_, point| format!("{}s", ScaledNumber(point.x)))
        .show(ui, |plot_ui| {
            for (ch, points) in lanes {
                plot_ui.line(Line::new(points).color([CH1_COLOR, CH2_COLOR][ch]));
            }
            let bounds = plot_ui.plot_bounds();
            let pixels_per_second = plot_ui.transform().dpos_dvalue_x();
            for item in items {
                let (from, to) = (time(item.start), time(item.end));
                if to < bounds.min()[0] || from > bounds.max()[0] {
                    continue;
                }
                let color = if item.error {
                    Color32::from_rgb(230, 90, 90)
                } else {
                    Color32::from_rgb(110, 170, 240)
                };
                let corners = vec![[from, 2.45], [to, 2.45], [to, 2.85], [from, 2.85]];
                plot_ui.polygon(
                    Polygon::new(PlotPoints::from(corners))
                        .fill_color(color.gamma_multiply(0.25))
                        .stroke(Stroke::new(1.0, color)),
                );
                // the text only where it fits, in the part of the box that is in view
                let (from, to) = (from.max(bounds.min()[0]), to.min(bounds.max()[0]));
                let width = (to - from) * pixels_per_second;
                if width > item.text.chars().count() as f64 * 7.5 + 4.0 {
                    let middle = PlotPoint::new((from + to) / 2.0, 2.65);
                    plot_ui.text(Text::new(middle, item.text.as_str()).color(Color32::WHITE));
                }
            }
        });
}

/// Writes the samples and what was decoded to two files. Returns a message for the user.
fn save(capture: &Capture, decoded: &Decoded) -> String {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let folder = std::env::current_dir().unwrap_or_default();
    let path = folder.join(format!("owolol-capture-{secs}.csv"));
    let dt = capture.seconds_per_sample;
    let mut items = String::from("time_s,duration_s,text,error\n");
    for item in &decoded.items {
        items += &format!(
            "{:e},{:e},{},{}\n",
            capture.start + item.start as f64 * dt,
            (item.end - item.start) as f64 * dt,
            item.text,
            item.error
        );
    }
    let written = std::fs::write(&path, capture.csv())
        .and_then(|()| std::fs::write(folder.join(format!("owolol-decoded-{secs}.csv")), items));
    match written {
        Ok(()) => format!("saved {} and what was decoded", path.display()),
        Err(e) => format!("could not save {}: {e}", path.display()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::device_run::demo_capture;

    #[test]
    fn the_demo_capture_decodes_to_its_text() {
        let capture = demo_capture(1e-6);
        let mut settings = Settings::default();
        let decoded = decode(&capture, &settings);
        assert!(decoded.note.starts_with("100000 bit/s"), "{}", decoded.note);
        let text = summary(&decoded, Protocol::Uart);
        assert!(text.ends_with("Hello from owolol!··"), "{text}");
        assert!(text.starts_with("48 65 6C "), "{text}");

        // the answer on the other channel
        settings.line = 1;
        assert!(summary(&decode(&capture, &settings), Protocol::Uart).ends_with("OK··"));

        // a rate that is given is used: at half the rate the text is not there
        settings.rate = "50k".to_owned();
        let wrong = decode(&capture, &settings);
        assert!(wrong.note.starts_with("50000 bit/s"));
        assert!(!summary(&wrong, Protocol::Uart).contains("OK"));
    }

    #[test]
    fn problems_are_said_instead_of_decoded() {
        let mut capture = demo_capture(1e-6);
        capture.channels[1].clear();
        let mut settings = Settings {
            protocol: Protocol::I2c,
            ..Default::default()
        };
        assert_eq!(decode(&capture, &settings).note, "I2C needs both channels");
        settings.line = 1;
        assert_eq!(
            decode(&capture, &settings).note,
            "CH2 was off in this capture"
        );

        // a flat line has no bit rate
        capture.channels[0] = vec![3.3; 500];
        settings = Settings::default();
        assert!(decode(&capture, &settings).note.starts_with("No bit rate"));
    }
}
