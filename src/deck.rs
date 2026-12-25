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
    Frame::new()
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
    painter.rect_filled(
        rect.expand(3.0).translate(Vec2::Y),
        5,
        Color32::from_white_alpha(190),
    );
    painter.rect_filled(rect.expand(3.0), 5, Color32::from_rgb(52, 47, 40));
    if active {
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

pub fn faceplate(ui: &egui::Ui, metal: &mut Option<egui::TextureHandle>) {
    let texture = metal.get_or_insert_with(|| {
        let pixels = image::load_from_memory(include_bytes!("../assets/faceplate.png"))
            .expect("bundled faceplate PNG")
            .into_rgba8();
        let size = [pixels.width() as usize, pixels.height() as usize];
        ui.ctx().load_texture(
            "faceplate",
            egui::ColorImage::from_rgba_unmultiplied(size, &pixels),
            egui::TextureOptions::LINEAR,
        )
    });
    let p = ui.painter();
    let origin = ui.cursor().min;
    let plate = Rect::from_min_size(origin, Vec2::new(ui.available_width(), 131.0))
        .expand2(Vec2::new(13.0, 11.0));
    p.rect_filled(
        plate.translate(Vec2::new(0.0, 3.0)),
        8,
        Color32::from_rgb(94, 87, 76),
    );
    let uv = Rect::from_min_max(Pos2::ZERO, pos2(1.0, 1.0));
    p.add(egui::epaint::RectShape::filled(plate, 7, Color32::WHITE).with_texture(texture.id(), uv));
    p.rect_stroke(
        plate,
        7,
        Stroke::new(1.0_f32, Color32::from_white_alpha(180)),
        egui::StrokeKind::Inside,
    );
    let steel = Color32::from_rgb(62, 58, 52);
    for corner in [
        plate.left_top(),
        plate.left_bottom(),
        plate.right_top(),
        plate.right_bottom(),
    ] {
        let delta = plate.center() - corner;
        let c = corner + Vec2::new(delta.x.signum(), delta.y.signum()) * 7.0;
        p.circle_filled(c + Vec2::Y, 3.3, Color32::from_white_alpha(190));
        p.circle_filled(c, 3.2, steel);
        p.circle_filled(c, 2.5, Color32::from_rgb(169, 161, 146));
        let slash = Vec2::new(1.7, -1.7);
        p.line_segment([c - slash, c + slash], Stroke::new(1.1_f32, steel));
    }
}

pub fn cassette_texture(ctx: &egui::Context) -> egui::TextureHandle {
    let pixels = image::load_from_memory(include_bytes!("../assets/cassette.png"))
        .expect("bundled cassette PNG")
        .into_rgba8();
    let size = [pixels.width() as usize, pixels.height() as usize];
    ctx.load_texture(
        "cassette",
        egui::ColorImage::from_rgba_unmultiplied(size, &pixels),
        egui::TextureOptions::LINEAR,
    )
}

pub fn cassette_window(ui: &mut egui::Ui, texture: egui::TextureId, angle: f32, recording: bool) {
    let size = Vec2::new(204.0, 131.0);
    let (rect, _) = ui.allocate_exact_size(size, egui::Sense::hover());
    let painter = ui.painter();
    painter.rect_filled(
        rect.expand(8.0).translate(Vec2::Y),
        7,
        Color32::from_white_alpha(210),
    );
    painter.rect_filled(rect.expand(8.0), 7, Color32::from_rgb(46, 43, 39));
    painter.rect_filled(rect.expand(6.0), 6, Color32::from_rgb(12, 12, 12));
    let uv = Rect::from_min_max(Pos2::ZERO, pos2(1.0, 1.0));
    painter.image(texture, rect, uv, Color32::WHITE);
    if !recording {
        return;
    }
    // Rotate the two circular inserts independently of the printed shell.
    for x in [453.0, 1057.0] {
        let center = pos2(x / 1512.0, 434.0 / 968.0);
        let mut mesh = egui::Mesh::with_texture(texture);
        mesh.vertices.push(egui::epaint::Vertex {
            pos: rect.lerp_inside(center.to_vec2()),
            uv: center,
            color: Color32::WHITE,
        });
        for i in 0..=48 {
            let theta = std::f32::consts::TAU * i as f32 / 48.0;
            let offset = |a: f32| Vec2::angled(a) * Vec2::new(99.0 / 1512.0, 99.0 / 968.0);
            mesh.vertices.push(egui::epaint::Vertex {
                pos: rect.lerp_inside(center.to_vec2() + offset(theta + angle)),
                uv: center + offset(theta),
                color: Color32::WHITE,
            });
            if i > 0 {
                mesh.add_triangle(0, i, i + 1);
            }
        }
        painter.add(mesh);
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

    let bezel = rect.expand(4.0_f32);
    painter.rect_stroke(
        bezel.translate(Vec2::Y),
        8,
        Stroke::new(2.0_f32, Color32::from_white_alpha(195)),
        egui::StrokeKind::Outside,
    );
    painter.rect_stroke(
        rect,
        5,
        Stroke::new(4.0_f32, Color32::from_rgb(45, 43, 40)),
        egui::StrokeKind::Outside,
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
    painter.circle_filled(
        center + Vec2::Y * 2.0,
        radius + 4.0,
        Color32::from_black_alpha(110),
    );
    painter.circle_filled(center, radius + 4.0, Color32::from_rgb(54, 50, 45));
    painter.circle_filled(center, radius + 3.0, Color32::from_rgb(246, 239, 222));
    painter.circle_filled(
        center + Vec2::Y,
        radius + 2.0,
        Color32::from_rgb(139, 131, 117),
    );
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

/// Stereo peak meter in the right-hand glass window.
pub fn led_vu_meter(ui: &mut egui::Ui, label: &str, peaks: [f32; 2]) {
    let t = Studio::get(ui);
    let (rect, response) = ui.allocate_exact_size(Vec2::new(72.0, 119.0), egui::Sense::hover());
    let p = ui.painter();
    p.rect_filled(rect.translate(Vec2::Y), 6, Color32::WHITE);
    p.rect_filled(rect, 6, Color32::from_rgb(48, 45, 41));
    p.rect_filled(rect.shrink(3.0), 4, t.deck_panel);
    p.text(
        rect.center_top() + Vec2::Y * 11.0,
        Align2::CENTER_CENTER,
        label,
        FontId::proportional(10.5),
        t.deck_ink,
    );
    let top = rect.top() + 23.0;
    let bottom = rect.bottom() - 21.0;
    let step = (bottom - top) / 30.0;
    for mark in [0, 6, 12, 20, 40, 60] {
        let y = top + mark as f32 * step / 2.0;
        p.text(
            pos2(rect.right() - 7.0, y),
            Align2::RIGHT_CENTER,
            if mark == 0 {
                "0".to_owned()
            } else {
                format!("-{mark}")
            },
            FontId::monospace(9.0),
            t.deck_muted,
        );
    }
    for (i, peak) in peaks.into_iter().enumerate() {
        let x = rect.left() + 15.0 + i as f32 * 17.0;
        let active = ((peak.log10() * 20.0 + 60.0) / 2.0).ceil().clamp(0.0, 30.0) as usize;
        for n in 0..30 {
            let color = match n {
                0..=23 => t.led_green,
                24..=26 => t.led_amber,
                _ => t.led_red,
            };
            let y = bottom - (n as f32 + 0.5) * step;
            let segment = Rect::from_center_size(pos2(x, y), Vec2::new(13.0, step - 0.85));
            p.rect_filled(
                segment,
                0.6,
                if n < active {
                    color
                } else {
                    color.gamma_multiply(0.24)
                },
            );
        }
        p.text(
            pos2(x, bottom + 9.0),
            Align2::CENTER_CENTER,
            ["L", "R"][i],
            FontId::monospace(11.0),
            t.deck_ink,
        );
    }
    p.text(
        pos2(rect.right() - 7.0, bottom + 9.0),
        Align2::RIGHT_CENTER,
        "dB",
        FontId::monospace(9.0),
        t.deck_muted,
    );
    let reading = |peak: f32| {
        if peak > 0.001 {
            format!("{:.1}", 20.0 * peak.log10())
        } else {
            "−∞".to_owned()
        }
    };
    response.on_hover_text(format!(
        "L  {} dBFS    R  {} dBFS",
        reading(peaks[0]),
        reading(peaks[1])
    ));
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
    fn cassette_asset_loads() {
        let texture = cassette_texture(&egui::Context::default());
        assert_eq!(texture.size(), [756, 484]);
    }
}
