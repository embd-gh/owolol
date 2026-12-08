use super::{
    analysis::{is_clipped, preview_known, screen_points, screen_points_of, settings_differ},
    measure::Quantity,
    LowerView, OscilloscopeUiState, OwowonApp, CH1_COLOR, CH2_COLOR, WHOLE_WAVEFORM_MAX_AGE,
};
use egui::{pos2, Color32, RichText, Ui, Vec2};
use egui_plot::{
    GridInput, GridMark, HLine, Line, LineStyle, Plot, PlotBounds, PlotPoint, PlotPoints, Text,
    VLine,
};
use owowon::{
    consts::GRID_DIV_SIZE,
    data::{
        head::Channel,
        units::{Frequency, Voltage},
    },
};
use std::ops::Deref;

/// Returns whether the pointer is over the waveform plot.
pub(crate) fn ui(app: &mut OwowonApp, ui: &mut Ui) -> bool {
    let hovered = waveform_ui(app, ui);
    match app.persistent_state.view {
        LowerView::None => {}
        LowerView::Fft => fft_ui(app, ui),
        LowerView::Xy => xy_ui(app, ui),
        LowerView::Trend => trend_ui(app, ui),
        LowerView::Sweep => app.sweep.plot(ui),
        LowerView::Decode => {
            if let Some(saved) = app.decode.ui(ui) {
                app.last_export = Some(saved);
            }
        }
    }
    hovered
}

fn waveform_ui(app: &mut OwowonApp, ui: &mut Ui) -> bool {
    let OscilloscopeUiState {
        head,
        captured_head,
        whole_waveform,
        ch1_data,
        ch2_data,
        ..
    } = &app.osc_ui_state;

    let ch1_data = (!ch1_data.is_empty()).then_some(ch1_data.deref());
    let ch2_data = (!ch2_data.is_empty()).then_some(ch2_data.deref());

    // While a change of scale or position is on its way to the oscilloscope, the last waveform
    // is drawn where the new settings will put it, a little dimmer, until the real one arrives.
    let tools = &app.tools;
    let line = |data: &[u8], channel, color: Color32| {
        let mut data = data;
        let mut captured = &captured_head[channel as usize];
        let previewing = settings_differ(channel, captured, head);
        // the average over the last frames, unless a preview is shown: that is of one frame
        let averaged = (!previewing && tools.average > 1)
            .then(|| screen_points_of(&tools.values(channel as usize, &app.osc_ui_state)));
        // A waveform that is cut off at the edge of the screen cannot show what a zoom out will
        // look like. If there is a recent one that fit on the screen, preview that instead.
        if previewing && is_clipped(data) {
            if let Some((settings, samples, at)) = &whole_waveform[channel as usize] {
                if at.elapsed() < WHOLE_WAVEFORM_MAX_AGE {
                    (data, captured) = (samples, settings);
                }
            }
        }
        let color = if previewing {
            color.gamma_multiply(0.55)
        } else {
            color
        };
        let place = |point| preview_known(point, channel, captured, head);
        prep_channel_data(averaged.unwrap_or_else(|| screen_points(data)), place)
            .into_iter()
            .map(move |points| Line::new(points).color(color))
    };
    let lines1 = ch1_data.map(|data| line(data, Channel::Ch1, CH1_COLOR).map(|l| l.name("CH1")));
    let lines2 = ch2_data.map(|data| line(data, Channel::Ch2, CH2_COLOR).map(|l| l.name("CH2")));

    let head = *head;
    let height = ui.available_height();
    let plot = Plot::new("osc")
        .height(if app.persistent_state.view == LowerView::None {
            height
        } else {
            height / 2.0
        })
        .include_y(-128.25)
        .include_y(127.25)
        .include_x(-150.0f32)
        .include_x(150.0f32)
        .set_margin_fraction(Vec2::ZERO)
        .x_grid_spacer(const_grid_lines)
        .y_grid_spacer(const_grid_lines)
        .allow_boxed_zoom(false)
        .allow_drag(false)
        .allow_scroll(false)
        .allow_zoom(false)
        .allow_double_click_reset(false)
        .show_axes(false)
        .show_x(true)
        .show_y(true)
        .label_formatter(move |name, point| {
            let channel = match name {
                "CH1" => Channel::Ch1,
                "CH2" => Channel::Ch2,
                _ => return String::new(),
            };

            let channel = head.channel(channel);
            let vscale_per_unit = channel.scale_per_unit();
            let offset_scaled = channel.offset as f64 * vscale_per_unit;
            format!(
                "{}: {}",
                channel.channel,
                Voltage(point.y * vscale_per_unit - offset_scaled)
            )
        })
        .show(ui, |plot_ui| {
            // fixed, or a previewed waveform that reaches beyond the screen would rescale the plot
            plot_ui.set_plot_bounds(PlotBounds::from_min_max([-150.0, -128.25], [150.0, 127.25]));
            tools.draw(plot_ui, &app.osc_ui_state);
            if let Some(arrival) = app.pulse.marker {
                plot_ui.vline(VLine::new(arrival).color(Color32::from_rgb(120, 220, 140)));
            }
            for line in lines1
                .into_iter()
                .flatten()
                .chain(lines2.into_iter().flatten())
            {
                plot_ui.line(line);
            }

            let trigger_channel = head.channel(head.trigger.items.channel);
            let voltage_per_unit = trigger_channel.scale_per_unit();
            let offset = trigger_channel.offset;

            // The oscilloscope keeps the trigger level within 4 divisions of the center of the
            // screen: zooming in on a channel lowers the level it reports (seen on a HDS272S, where
            // 16.2 V became 14.3 V at 2 V/div and 7.16 V at 1 V/div), and zooming out restores it.
            // Drawn the same way, the line does not jump when the oscilloscope reports that.
            let trigger_level = (head.trigger.items.level.0 / voltage_per_unit + offset as f64)
                .clamp(-4.0 * GRID_DIV_SIZE, 4.0 * GRID_DIV_SIZE);

            plot_ui.hline(
                HLine::new(trigger_level)
                    .width(2.0)
                    .color(Color32::from_rgb(160, 80, 80))
                    .style(LineStyle::Dotted { spacing: 20.0 }),
            );

            let hoffset = -head.time_base.h_offset as f64;
            plot_ui.vline(
                VLine::new(hoffset)
                    .color(Color32::from_rgb(160, 80, 80))
                    .style(LineStyle::Solid),
            );
        });
    let hovered = plot.response.hovered();

    // cursor and tool readouts in the corner, clear of the position markers
    let readout = app.tools.readout(&app.osc_ui_state);
    for (row, (text, color)) in readout.into_iter().enumerate() {
        ui.painter().with_clip_rect(plot.response.rect).text(
            plot.response.rect.left_top() + egui::vec2(34.0, 6.0 + 17.0 * row as f32),
            egui::Align2::LEFT_TOP,
            text,
            egui::FontId::monospace(13.0),
            color,
        );
    }
    app.tools.drag(&plot.response, &plot.transform);

    // position markers at the left edge: where 0 V of each displayed channel is
    let rect = plot.response.rect;
    let painter = ui.painter().with_clip_rect(rect);
    let mut previous_y: Option<f32> = None;
    for (name, color, channel) in [
        ("1", CH1_COLOR, Channel::Ch1),
        ("2", CH2_COLOR, Channel::Ch2),
    ] {
        if !head.channel_enabled(channel) {
            continue;
        }
        let zero = PlotPoint::new(0.0, head.channel(channel).offset as f64);
        // a position beyond the screen keeps its marker at the edge
        let y = plot
            .transform
            .position_from_point(&zero)
            .y
            .clamp(rect.top() + 8.0, rect.bottom() - 8.0);
        // markers at (nearly) the same height go side by side instead of hiding each other
        let overlaps = previous_y.is_some_and(|previous| (previous - y).abs() < 16.0);
        let x = rect.left() + if overlaps { 20.0 } else { 0.0 };
        previous_y = Some(y);
        painter.add(egui::Shape::convex_polygon(
            vec![
                pos2(x, y - 8.0),
                pos2(x + 14.0, y - 8.0),
                pos2(x + 22.0, y),
                pos2(x + 14.0, y + 8.0),
                pos2(x, y + 8.0),
            ],
            color,
            egui::Stroke::NONE,
        ));
        painter.text(
            pos2(x + 8.0, y),
            egui::Align2::CENTER_CENTER,
            name,
            egui::FontId::proportional(13.0),
            Color32::BLACK,
        );
    }

    hovered
}

/// CH2 against CH1, in volts: phase and frequency ratio show as the shape of the figure.
fn xy_ui(app: &OwowonApp, ui: &mut Ui) {
    let state = &app.osc_ui_state;
    let (x, y) = (app.tools.volts(0, state), app.tools.volts(1, state));
    if x.is_empty() || x.len() != y.len() {
        ui.label(RichText::new("XY needs both channels switched on.").weak());
        return;
    }
    let points: PlotPoints = x.iter().zip(&y).map(|(&x, &y)| [x, y]).collect();
    Plot::new("xy")
        .allow_scroll(false)
        .x_axis_formatter(|x, _, _| Voltage(x.value).to_string())
        .y_axis_formatter(|y, _, _| Voltage(y.value).to_string())
        .label_formatter(|_, point| format!("CH1 {}\nCH2 {}", Voltage(point.x), Voltage(point.y)))
        .show(ui, |plot_ui| {
            plot_ui.line(Line::new(points).color(super::tools::MATH_COLOR));
        });
}

/// The measurement that was clicked in the bar at the bottom, over time.
fn trend_ui(app: &mut OwowonApp, ui: &mut Ui) {
    let Some((ch, quantity)) = app.trend_of else {
        ui.label(
            RichText::new(
                "No trend yet: switch on Measure, then click a value in the bar at the bottom.",
            )
            .weak(),
        );
        return;
    };
    ui.horizontal(|ui| {
        ui.label(format!("CH{} {} over time", ch + 1, quantity.name()));
        if ui.button("Clear").clicked() {
            app.trend.clear();
        }
        if ui.button("Save CSV").clicked() {
            app.last_export = Some(save_trend(&app.trend, ch, quantity));
        }
    });
    let points: PlotPoints = app.trend.clone().into();
    // a value that does not change at all leaves the plot no height to fit: give it some
    let level = app.trend.first().map_or(0.0, |point| point[1]);
    let margin = level.abs() * 0.01 + 1e-9;
    Plot::new("trend")
        .include_y(level - margin)
        .include_y(level + margin)
        .allow_scroll(false)
        .x_axis_formatter(|x, _, _| format!("{:.0} s", x.value))
        .y_axis_formatter(move |y, _, _| quantity.text(y.value))
        .label_formatter(move |_, point| format!("{:.1} s\n{}", point.x, quantity.text(point.y)))
        .show(ui, |plot_ui| {
            let color = [CH1_COLOR, CH2_COLOR][ch];
            plot_ui.line(Line::new(points).color(color));
        });
}

/// Returns a message for the user.
fn save_trend(trend: &[[f64; 2]], ch: usize, quantity: Quantity) -> String {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let path = std::env::current_dir()
        .unwrap_or_default()
        .join(format!("owolol-trend-{secs}.csv"));
    let rows = trend
        .iter()
        .map(|[time, value]| format!("{time:.3},{value:e}\n"));
    let text: String = std::iter::once(format!("time_s,ch{}_{}\n", ch + 1, quantity.name()))
        .chain(rows)
        .collect();
    match std::fs::write(&path, text) {
        Ok(()) => format!("saved {}", path.display()),
        Err(e) => format!("could not save {}: {e}", path.display()),
    }
}

/// The stretches of the waveform to draw; `place` is `None` for a sample whose place on the screen
/// is not known, which leaves a gap.
fn prep_channel_data(
    points: Vec<[f64; 2]>,
    place: impl Fn([f64; 2]) -> Option<[f64; 2]>,
) -> Vec<PlotPoints> {
    let mut stretches = vec![Vec::new()];
    for point in points {
        match place(point) {
            Some(point) => stretches.last_mut().unwrap().push(point),
            None => stretches.push(Vec::new()),
        }
    }
    stretches
        .into_iter()
        .filter(|points| !points.is_empty())
        .map(PlotPoints::from)
        .collect()
}

const FFT_MIN_DBV: f64 = -120.0;
const FFT_MAX_DBV: f64 = 40.0;

fn fft_ui(app: &OwowonApp, ui: &mut Ui) {
    let spectra = app.osc_ui_state.spectra.each_ref().map(|s| s.points());
    // the three highest peaks of each channel get a label, and the distortion a line of text
    let peaks = app.osc_ui_state.spectra.each_ref().map(|s| s.peaks(3));
    let distortion = app.osc_ui_state.spectra.each_ref().map(|s| s.distortion());
    let spectra_shown = spectra.each_ref().map(|points| !points.is_empty());
    let max_hz = spectra
        .iter()
        .filter_map(|points| points.last())
        .fold(1.0, |max, point| point[0].max(max));

    Plot::new("fft")
        .allow_scroll(false)
        .allow_zoom(false)
        .allow_drag(false)
        .allow_boxed_zoom(false)
        .allow_double_click_reset(false)
        .x_axis_formatter(|x, _, _| Frequency(x.value).to_string())
        .y_axis_formatter(|y, _, _| format!("{} dBV", y.value))
        .label_formatter(|name, point| {
            format!("{name}\n{}\n{:.1} dBV", Frequency(point.x), point.y)
        })
        .show(ui, |plot_ui| {
            // fixed axes: fitting them to the data every frame makes the whole plot bounce
            plot_ui.set_plot_bounds(PlotBounds::from_min_max(
                [0.0, FFT_MIN_DBV],
                [max_hz, FFT_MAX_DBV],
            ));

            for (name, color, points) in [("CH1", CH1_COLOR), ("CH2", CH2_COLOR)]
                .into_iter()
                .zip(spectra)
                .map(|((name, color), points)| (name, color, points))
            {
                if !points.is_empty() {
                    plot_ui.line(Line::new(PlotPoints::from(points)).name(name).color(color));
                }
            }
            for (ch, color) in [CH1_COLOR, CH2_COLOR].into_iter().enumerate() {
                if spectra_shown[ch] {
                    // only what stands out: not the tops of the noise
                    let highest = peaks[ch].first().map_or(0.0, |peak| peak[1]);
                    for [hz, dbv] in peaks[ch].iter().filter(|peak| peak[1] > highest - 40.0) {
                        let label = format!("{}\n{dbv:.1} dBV", Frequency(*hz));
                        plot_ui.text(
                            Text::new(
                                PlotPoint::new(*hz, dbv + 7.0),
                                RichText::new(label).size(11.0),
                            )
                            .color(color),
                        );
                    }
                }
                if let Some((hz, distortion)) = distortion[ch].filter(|_| spectra_shown[ch]) {
                    let label = format!(
                        "CH{}: {} with {:.2} % distortion (THD)",
                        ch + 1,
                        Frequency(hz),
                        distortion * 100.0
                    );
                    let at = PlotPoint::new(max_hz * 0.98, FFT_MAX_DBV - 8.0 - 9.0 * ch as f64);
                    plot_ui.text(
                        Text::new(at, RichText::new(label).size(12.0))
                            .color(color)
                            .anchor(egui::Align2::RIGHT_CENTER),
                    );
                }
            }
        });
}

fn const_grid_lines(grid_input: GridInput) -> Vec<GridMark> {
    #[allow(clippy::neg_multiply)]
    const GRID_LINES: [f64; 11] = [
        GRID_DIV_SIZE * -5.0,
        GRID_DIV_SIZE * -4.0,
        GRID_DIV_SIZE * -3.0,
        GRID_DIV_SIZE * -2.0,
        GRID_DIV_SIZE * -1.0,
        GRID_DIV_SIZE * 0.0,
        GRID_DIV_SIZE * 1.0,
        GRID_DIV_SIZE * 2.0,
        GRID_DIV_SIZE * 3.0,
        GRID_DIV_SIZE * 4.0,
        GRID_DIV_SIZE * 5.0,
    ];

    let step_size = grid_input.base_step_size * GRID_DIV_SIZE;

    GRID_LINES
        .into_iter()
        .filter(|&p| grid_input.bounds.0 <= p && p <= grid_input.bounds.1)
        .map(|p| GridMark {
            value: p,
            step_size,
        })
        .collect()
}
