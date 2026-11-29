use super::{
    analysis::{raw_samples, WEIRD_OFFSET},
    OscilloscopeUiState, OwowonApp,
};
use egui::{Color32, Ui, Vec2};
use egui_plot::{GridInput, GridMark, HLine, Line, LineStyle, Plot, PlotPoints, VLine};
use owowon::{
    consts::GRID_DIV_SIZE,
    data::{
        head::Channel,
        units::{Frequency, Voltage},
    },
};
use std::ops::Deref;

pub(crate) fn ui(app: &OwowonApp, ui: &mut Ui) {
    let OscilloscopeUiState {
        head,
        ch1_data,
        ch2_data,
        ..
    } = &app.osc_ui_state;

    let ch1_data = (!ch1_data.is_empty()).then_some(ch1_data.deref());
    let ch2_data = (!ch2_data.is_empty()).then_some(ch2_data.deref());

    let (line1, line2) = {
        let line1 = ch1_data.map(prep_channel_data);
        let line2 = ch2_data.map(prep_channel_data);
        (line1, line2)
    };

    let head = *head;
    let show_fft = app.persistent_state.show_fft;
    let height = ui.available_height();
    Plot::new("osc")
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
            if let Some(line) = line1 {
                plot_ui.line(Line::new(line).name("CH1").color(Color32::YELLOW));
            }
            if let Some(line) = line2 {
                plot_ui.line(Line::new(line).name("CH2").color(Color32::LIGHT_BLUE));
            }

            let trigger_channel = head.channel(head.trigger.items.channel);
            let voltage_per_unit = trigger_channel.scale_per_unit();
            let offset = trigger_channel.offset;

            let trigger_level = head.trigger.items.level.0 / voltage_per_unit + offset as f64;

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

    if show_fft {
        fft_ui(app, ui);
    }
}

fn prep_channel_data(data: &[u8]) -> PlotPoints {
    PlotPoints::Owned(
        raw_samples(data)
            .into_iter()
            .enumerate()
            .map(|(i, y)| [i as f64 - WEIRD_OFFSET, y].into())
            .collect(),
    )
}

fn fft_ui(app: &OwowonApp, ui: &mut Ui) {
    Plot::new("fft")
        .include_y(-80.0)
        .include_y(20.0)
        .allow_scroll(false)
        .x_axis_formatter(|x, _, _| Frequency(x.value).to_string())
        .y_axis_formatter(|y, _, _| format!("{} dBV", y.value))
        .label_formatter(|name, point| {
            format!("{name}\n{}\n{:.1} dBV", Frequency(point.x), point.y)
        })
        .show(ui, |plot_ui| {
            for (name, color, spectrum) in [
                ("CH1", Color32::YELLOW, &app.osc_ui_state.spectra[0]),
                ("CH2", Color32::LIGHT_BLUE, &app.osc_ui_state.spectra[1]),
            ] {
                let points = spectrum.points();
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
