use eframe::egui::{self, Color32 as Color, Stroke};

// Warm vintage 1980s cassette deck palettes (Light putty chassis & Dark black deck).
#[derive(Clone, Copy)]
pub struct Studio {
    pub canvas: Color,
    pub panel: Color,
    pub raised: Color,
    pub sunken: Color,
    pub border: Color,
    pub ink: Color,
    pub muted: Color,
    pub primary: Color,
    pub on_solid: Color,
    pub accent: Color,
    pub danger: Color,
    pub warning: Color,
    pub wave: Color,
    pub clip: Color,
    pub selection: Color,
    pub transport: Color,
    // Cassette deck hardware tones
    pub deck: Color,
    pub deck_panel: Color,
    pub deck_border: Color,
    pub deck_ink: Color,
    pub deck_muted: Color,
    pub amber: Color,
    pub amber_dim: Color,
    pub led_green: Color,
    pub led_amber: Color,
    pub led_red: Color,
    pub jcard_rule: Color,
}

impl Studio {
    pub fn palette(owl: bool) -> Self {
        let rgb = Color::from_rgb;
        if owl {
            Self {
                canvas: rgb(25, 27, 32),
                panel: rgb(34, 36, 43),
                raised: rgb(44, 46, 54),
                sunken: rgb(20, 22, 27),
                border: rgb(62, 64, 73),
                ink: rgb(245, 233, 216),
                muted: rgb(176, 166, 154),
                primary: rgb(232, 164, 96),
                on_solid: rgb(28, 22, 18),
                accent: rgb(238, 152, 82),
                danger: rgb(242, 108, 98),
                warning: rgb(242, 184, 102),
                wave: rgb(156, 204, 218),
                clip: rgb(28, 31, 38),
                selection: rgb(42, 58, 68),
                transport: rgb(21, 23, 28),
                deck: rgb(20, 22, 27),
                deck_panel: rgb(13, 15, 19),
                deck_border: rgb(56, 59, 68),
                deck_ink: rgb(242, 232, 218),
                deck_muted: rgb(158, 150, 140),
                amber: rgb(252, 174, 78),
                amber_dim: rgb(32, 27, 22),
                led_green: rgb(74, 204, 110),
                led_amber: rgb(242, 172, 62),
                led_red: rgb(235, 86, 76),
                jcard_rule: rgb(82, 68, 54),
            }
        } else {
            Self {
                canvas: rgb(238, 232, 220),
                panel: rgb(250, 246, 238),
                raised: rgb(244, 239, 229),
                sunken: rgb(228, 221, 208),
                border: rgb(208, 199, 184),
                ink: rgb(40, 35, 30),
                muted: rgb(116, 106, 94),
                primary: rgb(46, 43, 40),
                on_solid: rgb(252, 248, 242),
                accent: rgb(216, 104, 38),
                danger: rgb(198, 58, 48),
                warning: rgb(184, 104, 28),
                wave: rgb(118, 184, 204),
                clip: rgb(26, 29, 35),
                selection: rgb(42, 58, 68),
                transport: rgb(33, 36, 42),
                deck: rgb(34, 37, 43),
                deck_panel: rgb(21, 23, 28),
                deck_border: rgb(66, 70, 79),
                deck_ink: rgb(242, 234, 222),
                deck_muted: rgb(162, 156, 146),
                amber: rgb(252, 174, 78),
                amber_dim: rgb(34, 29, 24),
                led_green: rgb(76, 204, 112),
                led_amber: rgb(242, 172, 62),
                led_red: rgb(235, 86, 76),
                jcard_rule: rgb(226, 202, 178),
            }
        }
    }

    pub fn get(ui: &egui::Ui) -> Self {
        Self::palette(ui.visuals().dark_mode)
    }

    pub fn apply(ctx: &egui::Context, owl: bool) {
        let t = Self::palette(owl);
        ctx.set_theme(if owl {
            egui::Theme::Dark
        } else {
            egui::Theme::Light
        });
        let mut v = if owl {
            egui::Visuals::dark()
        } else {
            egui::Visuals::light()
        };
        v.panel_fill = t.canvas;
        v.window_fill = t.canvas;
        v.window_stroke = Stroke::new(1.0_f32, t.border);
        v.window_corner_radius = 12.into();
        v.window_highlight_topmost = false;
        v.faint_bg_color = t.raised;
        v.extreme_bg_color = t.sunken;
        v.selection.bg_fill = if owl {
            Color::from_rgb(86, 60, 42)
        } else {
            Color::from_rgb(236, 218, 198)
        };
        v.selection.stroke = Stroke::new(1.2_f32, t.accent);
        v.widgets.noninteractive.fg_stroke = Stroke::new(1.0_f32, t.ink);
        v.widgets.noninteractive.bg_stroke = Stroke::new(1.0_f32, t.border);
        let soft = if owl {
            Color::from_rgb(66, 52, 42)
        } else {
            Color::from_rgb(235, 227, 214)
        };
        for (widget, fill, edge) in [
            (&mut v.widgets.inactive, t.raised, t.border),
            (&mut v.widgets.hovered, soft, t.accent),
            (&mut v.widgets.active, v.selection.bg_fill, t.accent),
            (&mut v.widgets.open, soft, t.accent),
        ] {
            widget.bg_fill = fill;
            widget.weak_bg_fill = fill;
            widget.fg_stroke = Stroke::new(1.3_f32, t.ink);
            widget.bg_stroke = Stroke::new(1.0_f32, edge);
            widget.corner_radius = 6.into();
            widget.expansion = 0.;
        }
        ctx.set_visuals(v);
    }
}
