use eframe::egui::{self, Color32 as Color, Stroke};

// Match the Fox and Owl palettes of Radio Cut's StudioTheme.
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
}
impl Studio {
    pub fn palette(owl: bool) -> Self {
        let rgb = Color::from_rgb;
        let gray = Color::from_gray;
        if owl {
            Self {
                canvas: rgb(29, 31, 37),
                panel: rgb(35, 37, 44),
                raised: rgb(45, 46, 54),
                sunken: rgb(25, 27, 32),
                border: rgb(62, 62, 70),
                ink: rgb(248, 232, 211),
                muted: rgb(193, 180, 168),
                primary: rgb(228, 177, 133),
                on_solid: rgb(29, 24, 22),
                accent: rgb(237, 156, 96),
                danger: rgb(245, 146, 137),
                warning: rgb(242, 187, 119),
                wave: rgb(163, 200, 218),
                clip: rgb(43, 49, 58),
                selection: rgb(44, 61, 71),
                transport: rgb(37, 38, 45),
            }
        } else {
            Self {
                canvas: gray(245),
                panel: Color::WHITE,
                raised: gray(250),
                sunken: gray(238),
                border: gray(219),
                ink: gray(33),
                muted: gray(92),
                primary: gray(56),
                on_solid: Color::WHITE,
                accent: rgb(224, 110, 40),
                danger: rgb(167, 52, 46),
                warning: rgb(161, 78, 22),
                wave: rgb(59, 101, 141),
                clip: gray(242),
                selection: rgb(230, 238, 245),
                transport: gray(241),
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
        v.window_fill = t.panel;
        v.window_stroke = Stroke::new(1.0_f32, t.border);
        v.window_corner_radius = 12.into();
        v.window_highlight_topmost = false;
        v.faint_bg_color = t.raised;
        v.extreme_bg_color = t.sunken;
        v.selection.bg_fill = if owl {
            Color::from_rgb(83, 57, 44)
        } else {
            Color::from_rgb(225, 234, 244)
        };
        v.selection.stroke = Stroke::new(1.2_f32, t.primary);
        v.widgets.noninteractive.fg_stroke = Stroke::new(1.0_f32, t.ink);
        v.widgets.noninteractive.bg_stroke = Stroke::new(1.0_f32, t.border);
        let soft = if owl {
            Color::from_rgb(70, 51, 42)
        } else {
            Color::from_gray(233)
        };
        for (widget, fill, edge) in [
            (&mut v.widgets.inactive, t.raised, t.border),
            (&mut v.widgets.hovered, soft, t.primary),
            (&mut v.widgets.active, v.selection.bg_fill, t.primary),
            (&mut v.widgets.open, soft, t.primary),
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
