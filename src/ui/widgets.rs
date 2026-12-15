//! Small hand-painted widgets. Everything is drawn with the painter so the
//! look is identical on every platform and doesn't depend on icon fonts.

use std::f32::consts::TAU;

use egui::epaint::PathShape;
use egui::{
    Button, Color32, CornerRadius, CursorIcon, Painter, Pos2, Rect, Response, RichText, Sense,
    Shape, Stroke, Ui, pos2, vec2,
};

use crate::theme::{Theme, mix};

/// Progress ring. `progress` is the visible fraction, starting at 12 o'clock.
#[allow(clippy::too_many_arguments)]
pub fn ring(
    painter: &Painter,
    center: Pos2,
    radius: f32,
    thickness: f32,
    progress: f32,
    track: Color32,
    color: Color32,
    glow: bool,
) {
    painter.circle_stroke(center, radius, Stroke::new(thickness, track));

    let p = progress.clamp(0.0, 1.0);
    if p <= 0.001 {
        return;
    }
    let segments = ((p * 128.0).ceil() as usize).max(2);
    let start = -TAU / 4.0;
    let points: Vec<Pos2> = (0..=segments)
        .map(|i| {
            let a = start + TAU * p * i as f32 / segments as f32;
            center + radius * vec2(a.cos(), a.sin())
        })
        .collect();

    if glow {
        // No round caps here: overlapping translucent caps would show as blobs.
        for (scale, alpha) in [(2.6, 0.05), (1.8, 0.10)] {
            let stroke = Stroke::new(thickness * scale, color.gamma_multiply(alpha));
            if p >= 0.999 {
                // Closed path so the two ends don't leave a seam at 12 o'clock.
                let closed = points[..points.len() - 1].to_vec();
                painter.add(PathShape::closed_line(closed, stroke));
            } else {
                painter.add(PathShape::line(points.clone(), stroke));
            }
        }
    }
    arc(painter, &points, thickness, color);
}

/// Polyline with round caps.
fn arc(painter: &Painter, points: &[Pos2], width: f32, color: Color32) {
    painter.add(PathShape::line(points.to_vec(), Stroke::new(width, color)));
    for p in [points[0], points[points.len() - 1]] {
        painter.circle_filled(p, width / 2.0, color);
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Icon {
    Play,
    Pause,
    Reset,
    Skip,
    Settings,
    /// Floating timer (picture-in-picture).
    Mini,
    /// Open the main window (arrow out of a box).
    Expand,
    Close,
}

/// Round icon button painted inside `rect`.
pub fn icon_button(ui: &mut Ui, rect: Rect, icon: Icon, fg: Color32, bg: Color32) -> Response {
    let id = ui.make_persistent_id(("icon_button", icon, rect.center().x as i32));
    let response = ui.interact(rect, id, Sense::click());
    let hover = ui.ctx().animate_bool(id, response.hovered());
    let pressed = response.is_pointer_button_down_on();

    let painter = ui.painter();
    let c = rect.center();
    let r = rect.width().min(rect.height()) / 2.0;
    let grow = if pressed { 0.96 } else { 1.0 + 0.05 * hover };
    if bg != Color32::TRANSPARENT {
        painter.circle_filled(c, r * grow, bg);
    } else if hover > 0.0 {
        painter.circle_filled(c, r * grow, fg.gamma_multiply(0.08 * hover));
    }
    paint_icon(painter, icon, c, r * 0.42, fg);

    response.on_hover_cursor(CursorIcon::PointingHand)
}

pub fn paint_icon(painter: &Painter, icon: Icon, c: Pos2, s: f32, color: Color32) {
    let stroke = Stroke::new((s * 0.2).max(1.5), color);
    match icon {
        Icon::Play => {
            let x = c.x - s * 0.4;
            let tri = vec![
                pos2(x, c.y - s * 0.7),
                pos2(x + s * 1.15, c.y),
                pos2(x, c.y + s * 0.7),
            ];
            painter.add(Shape::convex_polygon(
                tri,
                color,
                Stroke::new(s * 0.12, color),
            ));
        }
        Icon::Pause => {
            let size = vec2(s * 0.36, s * 1.3);
            for dx in [-s * 0.32, s * 0.32] {
                let rect = Rect::from_center_size(c + vec2(dx, 0.0), size);
                painter.rect_filled(rect, CornerRadius::same((s * 0.12) as u8), color);
            }
        }
        Icon::Skip => {
            let x = c.x - s * 0.6;
            let tri = vec![
                pos2(x, c.y - s * 0.6),
                pos2(x + s * 0.95, c.y),
                pos2(x, c.y + s * 0.6),
            ];
            painter.add(Shape::convex_polygon(
                tri,
                color,
                Stroke::new(s * 0.1, color),
            ));
            let bar = Rect::from_center_size(pos2(c.x + s * 0.55, c.y), vec2(s * 0.24, s * 1.25));
            painter.rect_filled(bar, CornerRadius::same((s * 0.1) as u8), color);
        }
        Icon::Reset => {
            let r = s * 0.72;
            let (a0, a1) = (-TAU * 0.20, TAU * 0.62);
            let points: Vec<Pos2> = (0..=32)
                .map(|i| {
                    let a = a0 + (a1 - a0) * i as f32 / 32.0;
                    c + r * vec2(a.cos(), a.sin())
                })
                .collect();
            painter.add(PathShape::line(points, stroke));
            // Arrow head at the start of the arc, pointing "backwards".
            let tip = c + r * vec2(a0.cos(), a0.sin());
            let h = s * 0.42;
            let head = vec![
                tip + vec2(-h * 0.2, -h),
                tip + vec2(h * 0.95, h * 0.05),
                tip + vec2(-h * 0.35, h * 0.6),
            ];
            painter.add(Shape::convex_polygon(head, color, Stroke::NONE));
        }
        Icon::Settings => {
            let w = s * 0.95;
            for (i, knob) in [(-1.0, 0.35), (0.0, -0.4), (1.0, 0.1)] {
                let y = c.y + i * s * 0.6;
                painter.line_segment(
                    [pos2(c.x - w, y), pos2(c.x + w, y)],
                    Stroke::new(stroke.width * 0.75, color),
                );
                painter.circle_filled(pos2(c.x + knob * w, y), s * 0.22, color);
            }
        }
        Icon::Mini => {
            let outer = Rect::from_center_size(c, vec2(s * 2.0, s * 1.5));
            painter.rect_stroke(
                outer,
                CornerRadius::same((s * 0.25) as u8),
                Stroke::new(stroke.width * 0.8, color),
                egui::StrokeKind::Middle,
            );
            let inner = Rect::from_min_max(
                pos2(c.x + s * 0.05, c.y + s * 0.05),
                pos2(outer.right() - s * 0.3, outer.bottom() - s * 0.3),
            );
            painter.rect_filled(inner, CornerRadius::same((s * 0.12) as u8), color);
        }
        Icon::Expand => {
            let w = Stroke::new(stroke.width * 0.8, color);
            let box_pts = vec![
                pos2(c.x - s * 0.1, c.y - s * 0.8),
                pos2(c.x - s * 0.8, c.y - s * 0.8),
                pos2(c.x - s * 0.8, c.y + s * 0.8),
                pos2(c.x + s * 0.8, c.y + s * 0.8),
                pos2(c.x + s * 0.8, c.y + s * 0.1),
            ];
            painter.add(PathShape::line(box_pts, w));
            let tip = pos2(c.x + s * 0.9, c.y - s * 0.9);
            painter.line_segment([pos2(c.x - s * 0.05, c.y + s * 0.05), tip], w);
            painter.add(PathShape::line(
                vec![tip + vec2(-s * 0.6, 0.0), tip, tip + vec2(0.0, s * 0.6)],
                w,
            ));
        }
        Icon::Close => {
            let d = s * 0.65;
            for (a, b) in [(vec2(-d, -d), vec2(d, d)), (vec2(-d, d), vec2(d, -d))] {
                painter.line_segment([c + a, c + b], stroke);
            }
        }
    }
}

/// Rounded tab-like toggle.
pub fn pill(ui: &mut Ui, text: &str, selected: bool, accent: Color32, theme: &Theme) -> Response {
    let (fill, color) = if selected {
        (mix(theme.background, accent, 0.18), accent)
    } else {
        (Color32::TRANSPARENT, theme.muted)
    };
    ui.add(
        Button::new(RichText::new(text).size(13.0).color(color))
            .fill(fill)
            .stroke(Stroke::NONE)
            .corner_radius(CornerRadius::same(255)),
    )
    .on_hover_cursor(CursorIcon::PointingHand)
}

/// Subtle pill showing the active session label with truncation and a clear `×` button.
/// Returns `true` when the clear button is clicked.
pub fn context_pill(ui: &mut Ui, area: Rect, label: &str, theme: &Theme, clear_hint: &str) -> bool {
    let font = egui::FontId::proportional(11.5);
    let pad_l = 10.0;
    let close_size = 16.0;
    let pad_r = 4.0;
    let gap = 4.0;
    let max_pill_w = area.width().min(320.0);
    let max_text_w = (max_pill_w - pad_l - gap - close_size - pad_r).max(20.0);

    let (display, text_w) = truncate_to_width(ui, label, &font, max_text_w);
    let pill_w = (pad_l + text_w + gap + close_size + pad_r).min(max_pill_w);
    let pill_h = 22.0_f32.min(area.height());
    let pill_rect = Rect::from_center_size(area.center(), vec2(pill_w, pill_h));

    let bg = mix(theme.background, theme.surface, 0.85);
    let border = mix(theme.background, theme.text, 0.16);
    let painter = ui.painter();
    painter.rect(
        pill_rect,
        CornerRadius::same(255),
        bg,
        Stroke::new(1.0, border),
        egui::StrokeKind::Inside,
    );
    painter.text(
        pos2(pill_rect.left() + pad_l, pill_rect.center().y),
        egui::Align2::LEFT_CENTER,
        &display,
        font,
        theme.muted,
    );
    if display != label {
        ui.interact(
            Rect::from_min_max(
                pill_rect.min,
                pos2(pill_rect.right() - close_size - pad_r, pill_rect.bottom()),
            ),
            ui.make_persistent_id("context_pill_label"),
            Sense::hover(),
        )
        .on_hover_text(label);
    }

    let close_rect = Rect::from_center_size(
        pos2(
            pill_rect.right() - pad_r - close_size / 2.0,
            pill_rect.center().y,
        ),
        vec2(close_size, close_size),
    );
    icon_button(
        ui,
        close_rect,
        Icon::Close,
        theme.muted,
        Color32::TRANSPARENT,
    )
    .on_hover_text(clear_hint)
    .clicked()
}

pub fn truncate_to_width(
    ui: &mut Ui,
    text: &str,
    font: &egui::FontId,
    max_w: f32,
) -> (String, f32) {
    let measure = |s: &str| -> f32 {
        ui.fonts_mut(|f| f.layout_no_wrap(s.to_owned(), font.clone(), Color32::WHITE))
            .size()
            .x
    };
    let full_w = measure(text);
    if full_w <= max_w {
        return (text.to_owned(), full_w);
    }
    let mut chars: Vec<char> = text.chars().collect();
    while !chars.is_empty() {
        chars.pop();
        let candidate = format!("{}…", chars.iter().collect::<String>().trim_end());
        let w = measure(&candidate);
        if w <= max_w {
            return (candidate, w);
        }
    }
    ("…".to_owned(), measure("…"))
}
