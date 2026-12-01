use super::{
    analysis::{is_clipped, preview_known, settings_differ, WEIRD_OFFSET},
    OscilloscopeUiState, OwowonApp, CH1_COLOR, CH2_COLOR, WHOLE_WAVEFORM_MAX_AGE,
};
use egui::{pos2, Color32, Ui, Vec2};
use egui_plot::{
    GridInput, GridMark, HLine, Line, LineStyle, Plot, PlotBounds, PlotPoint, PlotPoints, VLine,
};
use owowon::{
    consts::{GRID_DIV_SIZE, SAMPLES},
    data::{
        head::Channel,
        units::{Frequency, Voltage},
    },
};
use std::ops::Deref;

/// Returns whether the pointer is over the waveform plot.
pub(crate) fn ui(app: &OwowonApp, ui: &mut Ui) -> bool {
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
    let line = |data: &[u8], channel, color: Color32| {
        let mut data = data;
        let mut captured = &captured_head[channel as usize];
        let previewing = settings_differ(channel, captured, head);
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
        prep_channel_data(data, place)
            .into_iter()
            .map(move |points| Line::new(points).color(color))
    };
    let lines1 = ch1_data.map(|data| line(data, Channel::Ch1, CH1_COLOR).map(|l| l.name("CH1")));
    let lines2 = ch2_data.map(|data| line(data, Channel::Ch2, CH2_COLOR).map(|l| l.name("CH2")));

    let head = *head;
    let show_fft = app.persistent_state.show_fft;
    let height = ui.available_height();
    let plot = Plot::new("osc")
        .height(if show_fft { height / 2.0 } else { height })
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

    if show_fft {
        fft_ui(app, ui);
    }

    hovered
}

/// The stretches of the waveform to draw; `place` is `None` for a sample whose place on the screen
/// is not known, which leaves a gap.
fn prep_channel_data(data: &[u8], place: impl Fn([f64; 2]) -> Option<[f64; 2]>) -> Vec<PlotPoints> {
    // With two values per screen column (its maximum and minimum), draw both: a signal too fast
    // for the time base then shows as a band, where the average would be a flat line.
    let per_column = if data.len() != SAMPLES { 2 } else { 1 };
    let mut stretches = vec![Vec::new()];
    for (i, &value) in data.iter().enumerate() {
        match place([(i / per_column) as f64 - WEIRD_OFFSET, value as i8 as f64]) {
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
