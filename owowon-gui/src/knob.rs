//! Rotary knob, turned with the mouse wheel (while hovering it) or by dragging up/down.

use egui::{
    vec2, Align2, Color32, CursorIcon, Event, FontId, InputState, MouseWheelUnit, Sense, Stroke,
    Ui, Vec2, WidgetInfo, WidgetType,
};
use std::f32::consts::{PI, TAU};

/// Scroll distance per step, in points. This is one notch of a regular mouse wheel.
const SCROLL_PER_STEP: f32 = 50.0;
/// Drag distance per step, in points.
const DRAG_PER_STEP: f32 = 8.0;
/// Angle between the first and the last position of a selector knob.
const SWEEP: f32 = 1.5 * PI;

const LABEL_HEIGHT: f32 = 18.0;
const TICK_SPACE: f32 = 9.0;

pub struct Knob<'a> {
    label: &'a str,
    /// Pointer angle in radians, clockwise from straight up
    angle: f32,
    /// Number of positions marked around a selector knob
    ticks: usize,
    accent: Color32,
    diameter: f32,
}

impl<'a> Knob<'a> {
    /// A knob that selects one of `count` positions; turning clockwise increases `position`.
    pub fn selector(label: &'a str, position: usize, count: usize, accent: Color32) -> Self {
        let fraction = position as f32 / (count.max(2) - 1) as f32;
        Self {
            label,
            angle: SWEEP * (fraction - 0.5),
            ticks: count,
            accent,
            diameter: 60.0,
        }
    }

    /// A knob without end stops, drawn rotated by `turns` full turns.
    pub fn endless(label: &'a str, turns: f32, accent: Color32) -> Self {
        Self {
            label,
            angle: turns * TAU,
            ticks: 0,
            accent,
            diameter: 60.0,
        }
    }

    /// Returns the number of steps the knob was turned this frame; positive is clockwise.
    pub fn show(self, ui: &mut Ui) -> i32 {
        let size = vec2(
            ui.available_width(),
            LABEL_HEIGHT + self.diameter + 2.0 * TICK_SPACE,
        );
        let (rect, response) = ui.allocate_exact_size(size, Sense::click_and_drag());
        let response = response.on_hover_cursor(CursorIcon::ResizeVertical);
        response.widget_info(|| WidgetInfo::labeled(WidgetType::Slider, self.label));

        let active = response.hovered() || response.dragged();
        let mut turned = -response.drag_delta().y / DRAG_PER_STEP * SCROLL_PER_STEP;
        if response.hovered() {
            turned += ui.input_mut(|input| {
                // the wheel turns the knob: don't also scroll the panel
                input.raw_scroll_delta = Vec2::ZERO;
                input.smooth_scroll_delta = Vec2::ZERO;
                wheel_points(input)
            });
        }
        let steps = ui.data_mut(|data| {
            let pending = data.get_temp_mut_or_default::<f32>(response.id);
            if !active {
                *pending = 0.0;
            }
            take_steps(pending, turned)
        });

        if ui.is_rect_visible(rect) {
            let painter = ui.painter();
            let radius = self.diameter / 2.0;
            let center = rect.center_top() + vec2(0.0, LABEL_HEIGHT + TICK_SPACE + radius);
            let direction = |angle: f32| vec2(angle.sin(), -angle.cos());

            painter.text(
                rect.center_top(),
                Align2::CENTER_TOP,
                self.label,
                FontId::proportional(12.0),
                Color32::from_gray(if active { 220 } else { 150 }),
            );

            for i in 0..self.ticks {
                let fraction = i as f32 / (self.ticks.max(2) - 1) as f32;
                let dir = direction(SWEEP * (fraction - 0.5));
                painter.line_segment(
                    [center + dir * (radius + 3.0), center + dir * (radius + 6.5)],
                    Stroke::new(1.0, Color32::from_gray(95)),
                );
            }

            // drop shadow, body, grip notches (which make the rotation visible), cap, pointer
            painter.circle_filled(
                center + vec2(0.0, 2.5),
                radius,
                Color32::from_black_alpha(110),
            );
            let rim = if active {
                self.accent
            } else {
                Color32::from_gray(96)
            };
            painter.circle(
                center,
                radius,
                Color32::from_gray(62),
                Stroke::new(1.5, rim),
            );
            for i in 0..16 {
                let dir = direction(self.angle + TAU * i as f32 / 16.0);
                painter.line_segment(
                    [center + dir * radius * 0.82, center + dir * radius * 0.95],
                    Stroke::new(1.5, Color32::from_gray(36)),
                );
            }
            painter.circle(
                center,
                radius * 0.76,
                Color32::from_gray(if active { 48 } else { 40 }),
                Stroke::new(1.0, Color32::from_gray(78)),
            );
            let dir = direction(self.angle);
            painter.line_segment(
                [center + dir * radius * 0.26, center + dir * radius * 0.7],
                Stroke::new(3.0, self.accent),
            );
        }

        steps
    }
}

/// How far the mouse wheel was turned this frame, in scroll points; positive is up.
///
/// Unlike `raw_scroll_delta`, this also works while Ctrl (which egui turns into zooming) or Shift
/// (which turns it into horizontal scrolling, hence the sum of both axes) is held.
pub fn wheel_points(input: &InputState) -> f32 {
    input
        .events
        .iter()
        .map(|event| match event {
            Event::MouseWheel { unit, delta, .. } => {
                (delta.x + delta.y)
                    * match unit {
                        MouseWheelUnit::Point => 1.0,
                        MouseWheelUnit::Line => SCROLL_PER_STEP,
                        MouseWheelUnit::Page => 8.0 * SCROLL_PER_STEP,
                    }
            }
            _ => 0.0,
        })
        .sum()
}

/// Adds `turned` (in scroll points) to what is `pending` and takes the whole steps out of it.
fn take_steps(pending: &mut f32, turned: f32) -> i32 {
    *pending += turned;
    let steps = (*pending / SCROLL_PER_STEP).trunc();
    *pending -= steps * SCROLL_PER_STEP;
    steps as i32
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn small_scroll_movements_add_up_to_steps() {
        let mut pending = 0.0;
        assert_eq!(take_steps(&mut pending, 30.0), 0);
        assert_eq!(take_steps(&mut pending, 30.0), 1);
        assert_eq!(take_steps(&mut pending, -120.0), -2);
        assert_eq!(pending, -10.0);
    }

    #[test]
    fn scrolling_over_the_knob_turns_it_and_uses_up_the_scroll() {
        use egui::{pos2, Modifiers, RawInput, Rect};

        // the events egui-winit sends for wheel notches
        let wheel = |lines: f32| {
            vec![
                Event::MouseWheel {
                    unit: MouseWheelUnit::Line,
                    delta: vec2(0.0, lines),
                    modifiers: Modifiers::NONE,
                },
                Event::Scroll(vec2(0.0, lines * 50.0)),
            ]
        };
        let wheel_with_ctrl = |lines: f32| {
            vec![
                Event::MouseWheel {
                    unit: MouseWheelUnit::Line,
                    delta: vec2(0.0, lines),
                    modifiers: Modifiers::CTRL,
                },
                Event::Zoom((lines * 50.0 / 200.0).exp()),
            ]
        };

        let ctx = egui::Context::default();
        let frame = |events: Vec<Event>| {
            let mut result = (0, Vec2::ZERO);
            let input = RawInput {
                events,
                screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), vec2(200.0, 200.0))),
                ..Default::default()
            };
            let _ = ctx.run(input, |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    let steps = Knob::endless("knob", 0.0, Color32::WHITE).show(ui);
                    result = (steps, ui.input(|input| input.raw_scroll_delta));
                });
            });
            result
        };

        frame(vec![]);
        frame(vec![Event::PointerMoved(pos2(100.0, 60.0))]);
        frame(vec![]);
        assert_eq!(frame(wheel(1.0)), (1, Vec2::ZERO));
        assert_eq!(frame(wheel(-2.0)).0, -2);
        assert_eq!(frame(wheel_with_ctrl(1.0)).0, 1);

        // away from the knob, the scroll is left for the rest of the UI
        frame(vec![Event::PointerMoved(pos2(100.0, 190.0))]);
        frame(vec![]);
        assert_eq!(frame(wheel(1.0)), (0, vec2(0.0, 50.0)));
    }
}
