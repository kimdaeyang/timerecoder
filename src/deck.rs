use eframe::egui::{self, Align2, Color32, FontId, Frame, Pos2, Rect, Shadow, Stroke, Vec2, pos2};

use crate::theme::Studio;

/// Cassette J-card styled panel with soft physical shadow and classic warm top rule.
pub fn jcard(ui: &mut egui::Ui, add_contents: impl FnOnce(&mut egui::Ui)) {
    let t = Studio::get(ui);
    let shadow = if ui.visuals().dark_mode {
        Shadow {
            offset: [0, 2],
            blur: 6,
            spread: 0,
            color: Color32::from_black_alpha(70),
        }
    } else {
        Shadow {
            offset: [0, 2],
            blur: 8,
            spread: 0,
            color: Color32::from_rgba_unmultiplied(92, 74, 52, 26),
        }
    };
    let resp = Frame::new()
        .fill(t.panel)
        .stroke(Stroke::new(1.0_f32, t.border))
        .corner_radius(9)
        .shadow(shadow)
        .inner_margin(egui::Margin {
            left: 16,
            right: 16,
            top: 15,
            bottom: 13,
        })
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            add_contents(ui);
        });
    let r = resp.response.rect;
    let painter = ui.painter();
    let y = r.top() + 6.0;
    painter.hline(
        (r.left() + 10.0)..=(r.right() - 10.0),
        y,
        Stroke::new(1.0_f32, t.jcard_rule),
    );
}

/// Recessed dark vintage cassette deck chassis frame with subtle metallic bevel and grounded shadow.
pub fn deck_frame(t: Studio) -> Frame {
    Frame::new()
        .fill(t.deck)
        .stroke(Stroke::new(2.0_f32, t.deck_border))
        .corner_radius(13)
        .shadow(Shadow {
            offset: [0, 4],
            blur: 14,
            spread: 0,
            color: Color32::from_black_alpha(72),
        })
        .inner_margin(egui::Margin::symmetric(18, 15))
}

/// Compact glowing channel pill inside the dark cassette deck (never stretches vertically).
pub fn deck_badge(ui: &mut egui::Ui, text: &str, active: bool) {
    let t = Studio::get(ui);
    let font = FontId::proportional(12.5);
    let galley = ui
        .painter()
        .layout_no_wrap(text.to_owned(), font, Color32::WHITE);
    let size = Vec2::new((galley.size().x + 16.0).max(34.0), 22.0);
    let (rect, _) = ui.allocate_exact_size(size, egui::Sense::hover());
    let painter = ui.painter();
    if active {
        painter.rect_filled(rect.expand(2.0), 6.0, t.amber.gamma_multiply(0.22));
        painter.rect_filled(rect, 4.5, t.amber);
        painter.text(
            rect.center(),
            Align2::CENTER_CENTER,
            text,
            FontId::proportional(12.5),
            Color32::from_rgb(28, 22, 18),
        );
    } else {
        painter.rect(
            rect,
            4.5,
            t.deck_panel,
            Stroke::new(1.0_f32, t.deck_border),
            egui::StrokeKind::Inside,
        );
        painter.text(
            rect.center(),
            Align2::CENTER_CENTER,
            text,
            FontId::proportional(12.0),
            t.deck_muted,
        );
    }
}

/// Compact inline channel badge next to section headings.
pub fn inline_badge(ui: &mut egui::Ui, text: &str) {
    let t = Studio::get(ui);
    let font = FontId::proportional(12.0);
    let galley = ui
        .painter()
        .layout_no_wrap(text.to_owned(), font, Color32::WHITE);
    let size = Vec2::new((galley.size().x + 14.0).max(30.0), 20.0);
    let (rect, _) = ui.allocate_exact_size(size, egui::Sense::hover());
    let painter = ui.painter();
    painter.rect_filled(rect, 4.5, t.accent);
    painter.text(
        rect.center(),
        Align2::CENTER_CENTER,
        text,
        FontId::proportional(12.0),
        Color32::WHITE,
    );
}

/// Vector-drawn vintage cassette tape window with asymmetrical spools and exact tangent tape ribbons.
pub fn cassette_window(ui: &mut egui::Ui, angle: f32, recording: bool) {
    let t = Studio::get(ui);
    let size = Vec2::new(244.0, 114.0);
    let (rect, _) = ui.allocate_exact_size(size, egui::Sense::hover());
    let painter = ui.painter_at(rect);

    // Outer recessed smoked-glass bezel
    painter.rect(
        rect,
        9.0,
        t.deck_panel,
        Stroke::new(1.5_f32, t.deck_border),
        egui::StrokeKind::Inside,
    );

    // Warm cream interior tape bay with soft depth shading
    let inner = rect.shrink(4.5);
    let bay_bg = Color32::from_rgb(233, 224, 206);
    let bay_top_shade = Color32::from_rgb(184, 173, 154);
    let bay_side_shade = Color32::from_rgb(206, 196, 178);
    painter.rect_filled(inner, 6.0, bay_bg);
    painter.rect_filled(
        Rect::from_min_max(inner.left_top(), pos2(inner.right(), inner.top() + 9.0)),
        6.0,
        bay_top_shade.gamma_multiply(0.55),
    );
    painter.rect_filled(
        Rect::from_min_max(pos2(inner.left(), inner.bottom() - 8.0), inner.right_bottom()),
        6.0,
        bay_side_shade.gamma_multiply(0.45),
    );

    let left_center = pos2(inner.left() + inner.width() * 0.265, inner.center().y - 1.0);
    let right_center = pos2(inner.left() + inner.width() * 0.735, inner.center().y - 1.0);
    let left_tape_r = 42.0_f32;
    let right_tape_r = 32.0_f32;

    // Exact mathematical tangents from each spool to the bottom-corner tape guides
    let tape_dark = Color32::from_rgb(54, 34, 21);
    let left_exit = pos2(inner.left() + 8.0, inner.bottom());
    let right_exit = pos2(inner.right() - 8.0, inner.bottom());
    let left_tangent = outer_tangent(left_center, left_tape_r - 0.8, left_exit, true);
    let right_tangent = outer_tangent(right_center, right_tape_r - 0.8, right_exit, false);
    painter.line_segment([left_tangent, left_exit], Stroke::new(2.0_f32, tape_dark));
    painter.line_segment([right_tangent, right_exit], Stroke::new(2.0_f32, tape_dark));

    draw_reel(&painter, left_center, left_tape_r, angle);
    draw_reel(&painter, right_center, right_tape_r, angle * 1.25);

    // Subtle classic cassette shell bottom contour bridge (no text)
    let bridge_top = inner.bottom() - 14.0;
    let bridge_w_top = 68.0_f32;
    let bridge_w_bot = 86.0_f32;
    let mid_x = inner.center().x;
    painter.add(egui::Shape::convex_polygon(
        vec![
            pos2(mid_x - bridge_w_top * 0.5, bridge_top),
            pos2(mid_x + bridge_w_top * 0.5, bridge_top),
            pos2(mid_x + bridge_w_bot * 0.5, inner.bottom()),
            pos2(mid_x - bridge_w_bot * 0.5, inner.bottom()),
        ],
        Color32::from_rgb(218, 209, 192),
        Stroke::new(1.0_f32, Color32::from_rgb(186, 176, 158)),
    ));

    // Center tape-scale ticks cleanly spaced between the two spools
    let mid_y = inner.center().y - 2.0;
    for dx in [-6.0_f32, 0.0, 6.0] {
        let half = if dx == 0.0 { 7.0 } else { 3.5 };
        painter.vline(
            mid_x + dx,
            (mid_y - half)..=(mid_y + half),
            Stroke::new(1.0_f32, Color32::from_rgb(142, 132, 118)),
        );
    }

    // Subtle glass sheen across top
    painter.hline(
        (inner.left() + 10.0)..=(inner.right() - 10.0),
        inner.top() + 2.0,
        Stroke::new(1.0_f32, Color32::from_white_alpha(105)),
    );

    // Subtle dark inner border around the acrylic window
    painter.rect_stroke(
        inner,
        6.0,
        Stroke::new(1.0_f32, Color32::from_rgba_unmultiplied(40, 35, 30, 55)),
        egui::StrokeKind::Inside,
    );

    // Subtle glowing red REC bar inside the bottom bridge when recording
    if recording {
        let pill = Rect::from_center_size(pos2(mid_x, inner.bottom() - 7.0), Vec2::new(34.0, 4.0));
        painter.rect_filled(pill, 2.0, t.led_red);
    }
}

fn outer_tangent(center: Pos2, radius: f32, target: Pos2, left_side: bool) -> Pos2 {
    let delta = target - center;
    let dist = delta.length().max(radius + 0.01);
    let base = delta.y.atan2(delta.x);
    let offset = (radius / dist).clamp(-1.0, 1.0).acos();
    let a1 = base + offset;
    let a2 = base - offset;
    let p1 = center + Vec2::new(a1.cos() * radius, a1.sin() * radius);
    let p2 = center + Vec2::new(a2.cos() * radius, a2.sin() * radius);
    if left_side {
        if p1.x <= p2.x { p1 } else { p2 }
    } else if p1.x >= p2.x {
        p1
    } else {
        p2
    }
}

fn draw_reel(painter: &egui::Painter, center: Pos2, tape_radius: f32, angle: f32) {
    let tape_outer = Color32::from_rgb(76, 48, 30);
    let tape_mid = Color32::from_rgb(102, 66, 40);
    let tape_sheen = Color32::from_rgb(128, 86, 54);
    let tape_ring = Color32::from_rgb(58, 36, 22);
    let hub_outer = Color32::from_rgb(242, 237, 226);
    let hub_border = Color32::from_rgb(168, 158, 144);
    let hub_inner = Color32::from_rgb(34, 37, 44);

    // Soft drop shadow behind tape spool
    painter.circle_filled(
        center + Vec2::new(0.0, 1.5),
        tape_radius + 0.8,
        Color32::from_rgba_unmultiplied(40, 30, 20, 36),
    );

    // Layered magnetic tape pack (rings adapt to smaller or larger spool radius)
    painter.circle_filled(center, tape_radius, tape_outer);
    painter.circle_stroke(center, tape_radius - 1.2, Stroke::new(1.4_f32, tape_ring));
    let hub_r = 18.5_f32;
    for (step, color) in [
        (5.5_f32, tape_mid),
        (10.5, tape_ring),
        (15.5, tape_sheen),
        (20.0, tape_ring),
    ] {
        let r = tape_radius - step;
        if r > hub_r + 1.5 {
            painter.circle_stroke(center, r, Stroke::new(1.1_f32, color));
        }
    }

    // White spoked hub
    painter.circle_filled(center, hub_r, hub_outer);
    painter.circle_stroke(center, hub_r, Stroke::new(1.1_f32, hub_border));
    painter.circle_stroke(
        center,
        hub_r - 3.2,
        Stroke::new(0.8_f32, Color32::from_rgb(206, 198, 186)),
    );

    // Dark spindle hole
    let hole_r = 8.8_f32;
    painter.circle_filled(center, hole_r, hub_inner);

    // 6 rotating sprocket teeth + 3 cutaway hub windows
    for i in 0..6 {
        let a = angle + i as f32 * std::f32::consts::TAU / 6.0;
        let dir = Vec2::new(a.cos(), a.sin());
        painter.line_segment(
            [center + dir * (hole_r - 2.8), center + dir * (hole_r + 1.4)],
            Stroke::new(2.2_f32, hub_outer),
        );
        if i % 2 == 0 {
            let perp = Vec2::new(-dir.y, dir.x);
            let p1 = center + dir * (hole_r + 3.0) - perp * 2.2;
            let p2 = center + dir * (hub_r - 2.6) - perp * 2.9;
            let p3 = center + dir * (hub_r - 2.6) + perp * 2.9;
            let p4 = center + dir * (hole_r + 3.0) + perp * 2.2;
            painter.add(egui::Shape::convex_polygon(
                vec![p1, p2, p3, p4],
                Color32::from_rgb(112, 105, 96),
                Stroke::NONE,
            ));
        }
    }
}

/// Crisp, high-legibility 7-segment VFD digital readout.
pub fn vfd_display(ui: &mut egui::Ui, text: &str, digit_height: f32) {
    let t = Studio::get(ui);
    let digit_w = digit_height * 0.56;
    let colon_w = digit_height * 0.24;
    let gap = digit_height * 0.19;
    let pad_x = digit_height * 0.36;
    let pad_y = digit_height * 0.28;

    let mut content_w = 0.0_f32;
    for (idx, ch) in text.chars().enumerate() {
        if idx > 0 {
            content_w += gap;
        }
        content_w += if matches!(ch, ':' | '.') {
            colon_w
        } else {
            digit_w
        };
    }

    let size = Vec2::new(content_w + pad_x * 2.0, digit_height + pad_y * 2.0);
    let (rect, _) = ui.allocate_exact_size(size, egui::Sense::hover());
    let painter = ui.painter();

    painter.rect(
        rect,
        6.0,
        t.deck_panel,
        Stroke::new(1.0_f32, t.deck_border),
        egui::StrokeKind::Inside,
    );

    let mut x = rect.left() + pad_x;
    let top = rect.top() + pad_y;
    let thickness = (digit_height * 0.115).max(2.0);

    for (idx, ch) in text.chars().enumerate() {
        if idx > 0 {
            x += gap;
        }
        match ch {
            ':' => {
                let cx = x + colon_w * 0.5;
                let r = (thickness * 0.52).max(1.4);
                for cy in [top + digit_height * 0.30, top + digit_height * 0.70] {
                    painter.circle_filled(pos2(cx, cy), r + 1.2, t.amber.gamma_multiply(0.18));
                    painter.circle_filled(pos2(cx, cy), r, t.amber);
                }
                x += colon_w;
            }
            '.' => {
                let cx = x + colon_w * 0.5;
                let r = (thickness * 0.52).max(1.4);
                painter.circle_filled(pos2(cx, top + digit_height - r), r, t.amber);
                x += colon_w;
            }
            _ => {
                let box_rect = Rect::from_min_size(pos2(x, top), Vec2::new(digit_w, digit_height));
                let mask = segment_mask(ch);
                draw_seven_segment(painter, box_rect, thickness, mask, t.amber, t.amber_dim);
                x += digit_w;
            }
        }
    }
}

pub fn segment_mask(ch: char) -> u8 {
    match ch {
        '0' => 0b011_1111,
        '1' => 0b000_0110,
        '2' => 0b101_1011,
        '3' => 0b100_1111,
        '4' => 0b110_0110,
        '5' => 0b110_1101,
        '6' => 0b111_1101,
        '7' => 0b000_0111,
        '8' => 0b111_1111,
        '9' => 0b110_1111,
        '-' | '—' => 0b100_0000,
        _ => 0,
    }
}

fn draw_seven_segment(
    painter: &egui::Painter,
    r: Rect,
    t: f32,
    mask: u8,
    lit: Color32,
    dim: Color32,
) {
    let half = t * 0.5;
    let mid_y = r.center().y;
    let g = (t * 0.18).clamp(0.5, 1.0);
    let bevel = half * 0.9;

    let h_bar = |y: f32| {
        let x0 = r.left() + half + g;
        let x1 = r.right() - half - g;
        vec![
            pos2(x0, y),
            pos2(x0 + bevel, y - half),
            pos2(x1 - bevel, y - half),
            pos2(x1, y),
            pos2(x1 - bevel, y + half),
            pos2(x0 + bevel, y + half),
        ]
    };
    let v_bar = |x: f32, y0: f32, y1: f32| {
        let top = y0 + g;
        let bot = y1 - g;
        vec![
            pos2(x, top),
            pos2(x + half, top + bevel),
            pos2(x + half, bot - bevel),
            pos2(x, bot),
            pos2(x - half, bot - bevel),
            pos2(x - half, top + bevel),
        ]
    };

    let segs = [
        h_bar(r.top() + half),
        v_bar(r.right() - half, r.top() + half, mid_y),
        v_bar(r.right() - half, mid_y, r.bottom() - half),
        h_bar(r.bottom() - half),
        v_bar(r.left() + half, mid_y, r.bottom() - half),
        v_bar(r.left() + half, r.top() + half, mid_y),
        h_bar(mid_y),
    ];

    for (bit, pts) in segs.into_iter().enumerate() {
        let on = (mask & (1 << bit)) != 0;
        let color = if on { lit } else { dim };
        if on {
            painter.add(egui::Shape::convex_polygon(
                pts.clone(),
                lit.gamma_multiply(0.14),
                Stroke::new(1.5_f32, lit.gamma_multiply(0.14)),
            ));
        }
        painter.add(egui::Shape::convex_polygon(pts, color, Stroke::NONE));
    }
}

/// Circular dark hardware refresh button inside the cassette deck module.
pub fn deck_refresh_button(ui: &mut egui::Ui, enabled: bool) -> egui::Response {
    let t = Studio::get(ui);
    let sense = if enabled {
        egui::Sense::click()
    } else {
        egui::Sense::hover()
    };
    let (rect, response) = ui.allocate_exact_size(Vec2::splat(36.0), sense);
    let painter = ui.painter();
    let center = rect.center();
    let radius = rect.width() * 0.5 - 1.0;

    let fill = if enabled && response.hovered() {
        Color32::from_rgb(52, 56, 66)
    } else {
        t.deck_panel
    };
    let edge = if enabled && response.hovered() {
        t.amber
    } else {
        t.deck_border
    };
    painter.circle_filled(center, radius, fill);
    painter.circle_stroke(center, radius, Stroke::new(1.3_f32, edge));

    // Clock-sync icon: clockwise 295° arc with filled triangular arrowhead + miniature clock hands
    let icon_r = 8.4_f32;
    let color = if enabled { t.deck_ink } else { t.deck_muted };
    let stroke = Stroke::new(1.6_f32, color);
    let steps = 24;
    let start = 28.0_f32.to_radians();
    let end = 320.0_f32.to_radians();
    let points: Vec<Pos2> = (0..=steps)
        .map(|i| {
            let angle = start + (end - start) * (i as f32 / steps as f32);
            center + Vec2::new(angle.cos() * icon_r, angle.sin() * icon_r)
        })
        .collect();
    painter.add(egui::Shape::line(points, stroke));

    // Filled clockwise triangular arrowhead at the end of the arc (1:30 o'clock)
    let rad = Vec2::new(end.cos(), end.sin());
    let tan = Vec2::new(-end.sin(), end.cos());
    let tip = center + rad * icon_r;
    painter.add(egui::Shape::convex_polygon(
        vec![
            tip + tan * 3.8,
            tip - tan * 1.8 + rad * 3.1,
            tip - tan * 1.8 - rad * 3.1,
        ],
        color,
        Stroke::NONE,
    ));

    // Miniature clock hands inside the sync ring (12 o'clock + 4 o'clock)
    let hand_stroke = Stroke::new(1.5_f32, if enabled { t.amber } else { t.deck_muted });
    painter.line_segment([center, center + Vec2::new(0.0, -4.5)], hand_stroke);
    painter.line_segment([center, center + Vec2::new(3.2, 1.8)], hand_stroke);
    painter.circle_filled(center, 1.1, if enabled { t.amber } else { t.deck_muted });
    response
}

/// Retro segmented green -> amber -> red LED VU meter with crisp dB scale.
pub fn led_vu_meter(ui: &mut egui::Ui, label: &str, peak: f32) {
    let t = Studio::get(ui);
    let db = 20.0 * peak.log10();
    let normalized = ((db + 60.0) / 60.0).clamp(0.0, 1.0);
    let total_w = ui.available_width();
    let (full_rect, _) = ui.allocate_exact_size(Vec2::new(total_w, 30.0), egui::Sense::hover());
    let painter = ui.painter();

    let label_w = 64.0_f32;
    let readout_w = 66.0_f32;
    let bar_left = full_rect.left() + label_w;
    let bar_right = (full_rect.right() - readout_w).max(bar_left + 120.0);
    let bar_rect = Rect::from_min_max(
        pos2(bar_left, full_rect.top() + 1.0),
        pos2(bar_right, full_rect.top() + 15.0),
    );

    painter.text(
        pos2(full_rect.left(), bar_rect.center().y),
        Align2::LEFT_CENTER,
        label,
        FontId::proportional(13.0),
        t.deck_muted,
    );

    let segments = 50_usize;
    let active = (normalized * segments as f32).round() as usize;
    let step = bar_rect.width() / segments as f32;

    for idx in 0..segments {
        let ratio = idx as f32 / segments as f32;
        let lit_color = if ratio < 0.68 {
            t.led_green
        } else if ratio < 0.88 {
            t.led_amber
        } else {
            t.led_red
        };
        let pos = pos2(bar_rect.left() + idx as f32 * step, bar_rect.top());
        let seg_w = (step - 2.2).max(2.0);
        let seg_rect = Rect::from_min_size(pos, Vec2::new(seg_w, bar_rect.height()));
        if idx < active {
            painter.rect_filled(seg_rect.expand(0.6), 2.0, lit_color.gamma_multiply(0.24));
            painter.rect_filled(seg_rect, 1.8, lit_color);
        } else {
            painter.rect_filled(seg_rect, 1.8, lit_color.gamma_multiply(0.20));
        }
    }

    for (db_mark, mark_label) in [
        (-60.0_f32, "-60"),
        (-40.0, "-40"),
        (-20.0, "-20"),
        (-12.0, "-12"),
        (-6.0, "-6"),
        (0.0, "0"),
    ] {
        let frac = (db_mark + 60.0) / 60.0;
        let x = bar_rect.left() + bar_rect.width() * frac;
        let align = if db_mark <= -60.0 {
            Align2::LEFT_TOP
        } else if db_mark >= 0.0 {
            Align2::RIGHT_TOP
        } else {
            Align2::CENTER_TOP
        };
        painter.text(
            pos2(x, bar_rect.bottom() + 2.5),
            align,
            mark_label,
            FontId::monospace(10.0),
            t.deck_muted,
        );
    }

    let readout = if peak > 0.001 && db.is_finite() {
        format!("{db:.1} dBFS")
    } else {
        "—∞ dBFS".to_owned()
    };
    painter.text(
        pos2(full_rect.right(), bar_rect.center().y),
        Align2::RIGHT_CENTER,
        readout,
        FontId::monospace(12.0),
        t.deck_muted,
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn seven_segment_masks_cover_digits_and_dash() {
        assert_eq!(segment_mask('8'), 0b111_1111);
        assert_eq!(segment_mask('0'), 0b011_1111);
        assert_eq!(segment_mask('1'), 0b000_0110);
        assert_eq!(segment_mask('—'), 0b100_0000);
        assert_eq!(segment_mask(' '), 0);
    }

    #[test]
    fn outer_tangent_is_exact_and_perpendicular_to_radius() {
        let center = pos2(60.0, 50.0);
        let radius = 40.0_f32;
        let exit = pos2(8.0, 105.0);
        let t = outer_tangent(center, radius, exit, true);
        let rad = t - center;
        let seg = exit - t;
        assert!((rad.length() - radius).abs() < 1e-3);
        assert!(rad.dot(seg).abs() < 1e-2);
        assert!(t.x < center.x);
    }
}
