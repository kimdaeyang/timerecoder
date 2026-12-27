use crate::{deck, playback::Playback, theme::Studio, trim::Waveform};
use eframe::egui::{self, Align2, FontId, Key, Pos2, Rect, RichText, Sense, Stroke, Vec2, pos2};
use std::{
    collections::BTreeSet,
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

#[derive(Debug, Clone, Copy)]
struct View {
    start: f64,
    span: f64,
}
impl View {
    fn time(self, fraction: f64) -> f64 {
        self.start + self.span * fraction.clamp(0., 1.)
    }
    fn zoom(&mut self, anchor: f64, factor: f64, total: f64) {
        let time = self.time(anchor);
        self.span = (self.span / factor).clamp(total.min(1.0), total);
        self.start = (time - anchor * self.span).clamp(0., total - self.span);
    }
    fn scroll(&mut self, delta: f64, total: f64) {
        self.start = (self.start + delta).clamp(0., total - self.span);
    }
}

#[derive(Clone, Copy)]
enum Drag {
    In,
    Out,
    Guide(usize),
    Cursor,
}
pub struct Editor {
    pub path: PathBuf,
    wave: Waveform,
    initial_guides: Vec<f64>,
    pub first: f64,
    pub last: f64,
    cursor: f64,
    view: View,
    drag: Option<Drag>,
    history: Vec<(f64, f64, Vec<f64>)>,
    redo_stack: Vec<(f64, f64, Vec<f64>)>,
    player: Option<Playback>,
    gate: Arc<AtomicBool>,
    error: Option<String>,
    guides_enabled: bool,
    selected_clips: BTreeSet<usize>,
    // One min/max per display column. Recompute only when the viewport changes.
    columns: Vec<(f32, f32)>,
    cached: Option<(f64, f64, usize)>,
}

impl Editor {
    pub fn new(path: PathBuf, wave: Waveform, gate: Arc<AtomicBool>) -> Self {
        let total = f64::from(wave.frames) / f64::from(wave.rate);
        let initial_guides = wave.guides.clone();
        Self {
            path,
            wave,
            initial_guides,
            first: 0.,
            last: total,
            cursor: 0.,
            view: View {
                start: 0.,
                span: total,
            },
            drag: None,
            history: vec![],
            redo_stack: vec![],
            player: None,
            gate,
            error: None,
            guides_enabled: true,
            selected_clips: BTreeSet::new(),
            columns: vec![],
            cached: None,
        }
    }
    fn duration(&self) -> f64 {
        f64::from(self.wave.frames) / f64::from(self.wave.rate)
    }
    pub fn selection(&self) -> (u32, u32) {
        let frame = |s: f64| ((s * f64::from(self.wave.rate)).round() as u32).min(self.wave.frames);
        (frame(self.first), frame(self.last))
    }
    fn clips(&self) -> Vec<(f64, f64)> {
        if !self.guides_enabled || self.wave.guides.is_empty() {
            return Vec::new();
        }
        let total = self.duration();
        let mut out = Vec::with_capacity(self.wave.guides.len() + 1);
        let mut prev = 0.0;
        for &g in &self.wave.guides {
            out.push((prev, g));
            prev = g;
        }
        out.push((prev, total));
        out
    }
    pub fn selected_clip_count(&self) -> usize {
        if !self.guides_enabled || self.wave.guides.is_empty() {
            0
        } else {
            self.selected_clips.len()
        }
    }
    pub fn export_segments(&self) -> Vec<(u32, u32)> {
        let frame = |s: f64| ((s * f64::from(self.wave.rate)).round() as u32).min(self.wave.frames);
        let clips = self.clips();
        if !clips.is_empty() && !self.selected_clips.is_empty() {
            return self
                .selected_clips
                .iter()
                .filter_map(|&idx| clips.get(idx).copied())
                .map(|(a, b)| (frame(a), frame(b)))
                .filter(|&(a, b)| a < b)
                .collect();
        }
        let (a, b) = self.selection();
        if a < b { vec![(a, b)] } else { Vec::new() }
    }
    fn toggle_clip(&mut self, index: usize) {
        let clips = self.clips();
        let Some(&(start, _)) = clips.get(index) else {
            return;
        };
        self.stop();
        if !self.selected_clips.remove(&index) {
            self.selected_clips.insert(index);
            self.cursor = start;
        }
    }
    fn playback_range(&self) -> (f64, f64) {
        let clips = self.clips();
        if !clips.is_empty() && !self.selected_clips.is_empty() {
            if let Some(&(a, b)) = self
                .selected_clips
                .iter()
                .filter_map(|&i| clips.get(i))
                .find(|&&(a, b)| self.cursor >= a && self.cursor < b)
            {
                return (a, b);
            }
            if let Some(&first_idx) = self.selected_clips.iter().next()
                && let Some(&(a, b)) = clips.get(first_idx)
            {
                return (a, b);
            }
        }
        (self.first, self.last)
    }
    pub fn stop(&mut self) {
        if let Some(job) = self.player.take() {
            let (_, end) = self.playback_range();
            self.cursor = job.position().min(end);
        }
    }
    fn listen(&mut self) {
        self.error = None;
        let (start, end) = self.playback_range();
        if self.cursor < start || self.cursor >= end {
            self.cursor = start;
        }
        match Playback::start(&self.path, self.cursor, end, self.gate.clone()) {
            Ok(job) => self.player = Some(job),
            Err(error) => self.error = Some(format!("{error:#}")),
        }
    }
    fn seek(&mut self, time: f64, resume: bool) {
        self.stop();
        self.cursor = time.clamp(0., self.duration());
        if resume && self.cursor >= self.first && self.cursor < self.last {
            self.listen();
        }
    }
    fn poll(&mut self, ctx: &egui::Context) {
        if self.gate.load(Ordering::Acquire) && self.player.is_some() {
            self.stop();
            self.error = Some("예약 녹음을 위해 미리듣기를 중지했습니다.".into());
        }
        if let Some(job) = &self.player {
            self.cursor = job.position().min(self.last);
            if let Some(done) = job.result() {
                self.player = None;
                match done {
                    Ok(()) => self.cursor = self.last,
                    Err(err) => self.error = Some(format!("{err:#}")),
                }
            } else {
                ctx.request_repaint_after(Duration::from_millis(16));
                if self.cursor > self.view.start + self.view.span || self.cursor < self.view.start {
                    self.view.start = (self.cursor - self.view.span * 0.1)
                        .clamp(0., self.duration() - self.view.span);
                }
            }
        }
    }
    fn remember(&mut self) {
        let old = (self.first, self.last, self.wave.guides.clone());
        if self.history.last() != Some(&old) {
            if self.history.len() == 100 {
                self.history.remove(0);
            }
            self.history.push(old);
            self.redo_stack.clear();
        }
    }
    fn cut(&mut self, left: bool) {
        self.stop();
        self.selected_clips.clear();
        let edge = (self.cursor * f64::from(self.wave.rate)).round() / f64::from(self.wave.rate);
        let (first, last) = if left {
            (edge, self.last)
        } else {
            (self.first, edge)
        };
        if last - first < 0.5 / f64::from(self.wave.rate) {
            self.error = Some("시작점은 끝점보다 앞에 있어야 합니다.".into());
            return;
        }
        self.error = None;
        if (first, last) != (self.first, self.last) {
            self.remember();
            self.first = first;
            self.last = last;
        }
        self.cursor = edge;
    }
    fn reset(&mut self) {
        self.stop();
        self.remember();
        self.first = 0.;
        self.last = self.duration();
        self.wave.guides = self.initial_guides.clone();
        self.selected_clips.clear();
        self.view = View {
            start: 0.,
            span: self.duration(),
        };
        self.error = None;
    }
    fn undo(&mut self) {
        if let Some((a, b, guides)) = self.history.pop() {
            self.stop();
            self.redo_stack
                .push((self.first, self.last, self.wave.guides.clone()));
            self.first = a;
            self.last = b;
            self.wave.guides = guides;
            self.error = None;
        }
    }
    fn redo(&mut self) {
        if let Some((a, b, guides)) = self.redo_stack.pop() {
            self.stop();
            self.history
                .push((self.first, self.last, self.wave.guides.clone()));
            self.first = a;
            self.last = b;
            self.wave.guides = guides;
            self.error = None;
        }
    }

    pub fn show(&mut self, ui: &mut egui::Ui) {
        self.poll(ui.ctx());
        let t = Studio::get(ui);
        let total = self.duration();
        let blocked = self.gate.load(Ordering::Acquire);
        let focus = !ui.is_enabled() || ui.ctx().wants_keyboard_input() || !ui.input(|i| i.focused);
        let key = |k: Key| !focus && ui.input_mut(|i| i.consume_key(egui::Modifiers::NONE, k));
        let hotkey = if key(Key::A) {
            Some(Key::A)
        } else if key(Key::S) {
            Some(Key::S)
        } else if key(Key::Space) {
            Some(Key::Space)
        } else {
            None
        };
        if !focus {
            let redo_pressed = ui.input_mut(|i| {
                i.consume_key(egui::Modifiers::SHIFT, Key::Z)
                    || i.consume_key(egui::Modifiers::COMMAND | egui::Modifiers::SHIFT, Key::Z)
            });
            if redo_pressed {
                self.redo();
            } else if ui.input_mut(|i| {
                i.consume_key(egui::Modifiers::NONE, Key::Z)
                    || i.consume_key(egui::Modifiers::COMMAND, Key::Z)
            }) {
                self.undo();
            }
        }
        deck::deck_frame(t)
            .inner_margin(egui::Margin::symmetric(12, 8))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal_wrapped(|ui| {
                    let button = if self.player.is_some() {
                        "일시정지"
                    } else {
                        "재생"
                    };
                    if ui
                        .add_enabled(
                            !blocked,
                            egui::Button::new(
                                RichText::new(button)
                                    .strong()
                                    .color(egui::Color32::from_rgb(28, 22, 18)),
                            )
                            .fill(t.amber)
                            .min_size(Vec2::new(80., 31.)),
                        )
                        .on_hover_text("Space · 재생 / 일시정지")
                        .clicked()
                        || (!blocked && hotkey == Some(Key::Space))
                    {
                        if self.player.is_some() {
                            self.stop()
                        } else {
                            self.listen()
                        }
                    }
                    if ui
                        .button("처음으로")
                        .on_hover_text("남긴 구간의 첫 위치로 이동")
                        .clicked()
                    {
                        self.seek(self.first, false);
                        self.view.start = self.first.min(total - self.view.span);
                    }
                    deck::vfd_display(ui, &timestamp(self.cursor), 16.0);
                    ui.label(
                        RichText::new(format!("/ {}", timestamp(total)))
                            .monospace()
                            .color(t.deck_muted),
                    );
                    ui.separator();
                    if ui.button("−").on_hover_text("축소").clicked() {
                        self.view.zoom(0.5, 0.67, total);
                    }
                    ui.label(
                        RichText::new(format!("{:.1}×", total / self.view.span)).color(t.deck_ink),
                    );
                    if ui.button("＋").on_hover_text("확대").clicked() {
                        self.view.zoom(0.5, 1.5, total);
                    }
                    if ui.button("전체 보기").clicked() {
                        self.view = View {
                            start: 0.,
                            span: total,
                        };
                    }
                });
            });
        ui.add_space(6.0);
        if blocked {
            ui.colored_label(t.warning, "녹음이 끝나면 미리들을 수 있습니다.");
        }
        self.timeline(ui, t);
        ui.horizontal_wrapped(|ui| {
            if ui.button("A  앞 자르기").clicked() || hotkey == Some(Key::A) {
                self.cut(true);
            }
            if ui.button("S  뒤 자르기").clicked() || hotkey == Some(Key::S) {
                self.cut(false);
            }
            if ui
                .add_enabled(!self.history.is_empty(), egui::Button::new("실행 취소"))
                .on_hover_text("Z / Ctrl+Z")
                .clicked()
            {
                self.undo();
            }
            if ui
                .add_enabled(!self.redo_stack.is_empty(), egui::Button::new("다시 실행"))
                .on_hover_text("Shift+Z")
                .clicked()
            {
                self.redo();
            }
            if ui.button("자르기 초기화").clicked() {
                self.reset();
            }
            if !self.wave.guides.is_empty() {
                ui.toggle_value(&mut self.guides_enabled, "코너 가이드");
            }
            ui.colored_label(t.muted, "휠 확대·축소   /   Shift + 휠 이동");
        });
        ui.horizontal_wrapped(|ui| {
            let clips = self.clips();
            if !clips.is_empty() && !self.selected_clips.is_empty() {
                let total_sel: f64 = self
                    .selected_clips
                    .iter()
                    .filter_map(|&i| clips.get(i))
                    .map(|&(a, b)| (b - a).max(0.0))
                    .sum();
                ui.label(
                    RichText::new(format!(
                        "선택 클립 {}개   {}",
                        self.selected_clips.len(),
                        timestamp(total_sel)
                    ))
                    .color(t.amber)
                    .strong(),
                );
                if ui.button("선택 해제").clicked() {
                    self.selected_clips.clear();
                }
            } else {
                let min = 1.0 / f64::from(self.wave.rate);
                ui.strong("시작");
                let before = (self.first, self.last, self.wave.guides.clone());
                let start = ui.add(
                    egui::DragValue::new(&mut self.first)
                        .range(0.0..=(self.last - min).max(0.0))
                        .speed(0.01)
                        .fixed_decimals(3)
                        .suffix(" 초"),
                );
                ui.strong("끝");
                let end = ui.add(
                    egui::DragValue::new(&mut self.last)
                        .range((self.first + min).min(total)..=total)
                        .speed(0.01)
                        .fixed_decimals(3)
                        .suffix(" 초"),
                );
                if start.changed() || end.changed() {
                    self.stop();
                    if !start.dragged() && !end.dragged()
                        || start.drag_started()
                        || end.drag_started()
                    {
                        self.history.push(before);
                        self.redo_stack.clear();
                    }
                    self.cursor = if start.changed() {
                        self.first
                    } else {
                        self.last
                    };
                    if self.cursor < self.view.start
                        || self.cursor > self.view.start + self.view.span
                    {
                        self.view.start =
                            (self.cursor - self.view.span * 0.5).clamp(0., total - self.view.span);
                    }
                }
                ui.label(
                    RichText::new(format!("남길 구간   {}", timestamp(self.last - self.first)))
                        .color(t.wave)
                        .strong(),
                );
            }
        });
        if let Some(error) = &self.error {
            ui.colored_label(t.danger, error);
        }
    }

    fn snap(&self, time: f64, width: f32, alt_held: bool) -> (f64, Option<f64>) {
        if alt_held || !self.guides_enabled || self.wave.guides.is_empty() || width <= 0.0 {
            return (time, None);
        }
        let tolerance = 10.0 * self.view.span / f64::from(width);
        let nearest = self
            .wave
            .guides
            .iter()
            .copied()
            .filter(|&g| (g - time).abs() <= tolerance)
            .min_by(|a, b| (a - time).abs().total_cmp(&(b - time).abs()));
        match nearest {
            Some(guide) => (guide, Some(guide)),
            None => (time, None),
        }
    }

    fn timeline(&mut self, ui: &mut egui::Ui, t: Studio) {
        let total = self.duration();
        let has_clips = self.guides_enabled && !self.wave.guides.is_empty();
        let clip_bar_h = if has_clips { 24.0 } else { 0.0 };
        let (response, painter) = ui.allocate_painter(
            Vec2::new(ui.available_width().max(64.), 180.0 + clip_bar_h),
            Sense::click_and_drag(),
        );
        let bounds = response.rect;
        let ruler_bottom = bounds.top() + 28.0;
        let clip_bar = Rect::from_min_max(
            pos2(bounds.left(), ruler_bottom),
            pos2(bounds.right(), ruler_bottom + clip_bar_h),
        );
        let area = Rect::from_min_max(
            pos2(bounds.left(), clip_bar.bottom()),
            bounds.right_bottom(),
        );
        let fraction = |x: f32| f64::from(((x - bounds.left()) / bounds.width()).clamp(0., 1.));
        let pointer = ui.input(|i| i.pointer.hover_pos());
        let over = response.hovered() && pointer.is_some_and(|p| bounds.contains(p));
        if over && let Some(pos) = pointer {
            // egui remaps Shift+wheel to the horizontal axis on Windows.
            let (scroll, shift) = ui.input_mut(|i| {
                let scroll = i.smooth_scroll_delta;
                i.smooth_scroll_delta = Vec2::ZERO;
                (scroll, i.modifiers.shift)
            });
            if shift || scroll.x != 0. {
                let delta = if scroll.x.abs() > scroll.y.abs() {
                    scroll.x
                } else {
                    scroll.y
                };
                self.view.scroll(
                    -f64::from(delta) * self.view.span / f64::from(area.width()),
                    total,
                );
            } else if scroll.y != 0. {
                self.view.zoom(
                    fraction(pos.x),
                    (f64::from(scroll.y) * 0.006).exp().clamp(0.5, 2.0),
                    total,
                );
            }
        }
        let alt_held = ui.input(|i| i.modifiers.alt);
        let view = self.view;
        let x_at =
            |sec: f64| bounds.left() + ((sec - view.start) / view.span) as f32 * bounds.width();
        let (in_x, out_x) = (x_at(self.first), x_at(self.last));
        let hit_guide = |guides: &[f64], p: Pos2| -> Option<usize> {
            if !has_clips || p.y < clip_bar.top() {
                return None;
            }
            guides
                .iter()
                .enumerate()
                .filter(|&(_, &g)| (p.x - x_at(g)).abs() <= 7.0)
                .min_by(|&(_, &a), &(_, &b)| {
                    (p.x - x_at(a))
                        .abs()
                        .total_cmp(&(p.x - x_at(b)).abs())
                })
                .map(|(idx, _)| idx)
        };
        let clip_mode = has_clips && !self.selected_clips.is_empty();
        if response.clicked()
            && let Some(pos) = response.interact_pointer_pos()
        {
            if has_clips && clip_bar.contains(pos) && hit_guide(&self.wave.guides, pos).is_none() {
                let t_click = view.time(fraction(pos.x));
                let clips = self.clips();
                if let Some(idx) = clips
                    .iter()
                    .position(|&(a, b)| t_click >= a && t_click <= b)
                {
                    self.toggle_clip(idx);
                }
            } else {
                let (time, _) = self.snap(view.time(fraction(pos.x)), bounds.width(), alt_held);
                self.seek(time, self.player.is_some());
            }
        }
        if response.drag_started() {
            self.drag = ui.input(|i| i.pointer.press_origin()).map(|p| {
                if let Some(idx) = hit_guide(&self.wave.guides, p) {
                    Drag::Guide(idx)
                } else if !clip_mode && p.y >= area.top() && (p.x - in_x).abs() <= 7.0 {
                    Drag::In
                } else if !clip_mode && p.y >= area.top() && (p.x - out_x).abs() <= 7.0 {
                    Drag::Out
                } else {
                    Drag::Cursor
                }
            });
            if !matches!(self.drag, Some(Drag::Cursor)) {
                self.remember();
            }
            self.stop();
        }
        if (response.dragged() || response.drag_stopped())
            && let Some(pos) = response.interact_pointer_pos()
        {
            let raw_time = view.time(fraction(pos.x));
            let min = 1. / f64::from(self.wave.rate);
            match self.drag {
                Some(Drag::Guide(idx)) => {
                    if idx < self.wave.guides.len() {
                        let min_gap = 0.25_f64;
                        let lo = if idx == 0 {
                            min_gap
                        } else {
                            self.wave.guides[idx - 1] + min_gap
                        };
                        let hi = if idx + 1 >= self.wave.guides.len() {
                            (total - min_gap).max(lo)
                        } else {
                            (self.wave.guides[idx + 1] - min_gap).max(lo)
                        };
                        let moved = raw_time.clamp(lo, hi);
                        self.wave.guides[idx] = moved;
                        self.cursor = moved;
                    }
                }
                Some(Drag::In) => {
                    let (time, _) = self.snap(raw_time, bounds.width(), alt_held);
                    self.first = time.min(self.last - min).max(0.);
                    self.cursor = self.first;
                }
                Some(Drag::Out) => {
                    let (time, _) = self.snap(raw_time, bounds.width(), alt_held);
                    self.last = time.max(self.first + min).min(total);
                    self.cursor = self.last;
                }
                _ => {
                    let (time, _) = self.snap(raw_time, bounds.width(), alt_held);
                    self.cursor = time;
                }
            }
        }
        if response.drag_stopped() {
            self.drag = None;
        }
        let hovered_guide = if over && let Some(p) = pointer {
            hit_guide(&self.wave.guides, p)
        } else {
            None
        };
        if over && let Some(p) = pointer {
            let resize = hovered_guide.is_some()
                || (!clip_mode
                    && p.y >= area.top()
                    && ((p.x - in_x).abs() <= 7. || (p.x - out_x).abs() <= 7.));
            ui.ctx().set_cursor_icon(if resize {
                egui::CursorIcon::ResizeHorizontal
            } else if has_clips && clip_bar.contains(p) {
                egui::CursorIcon::PointingHand
            } else {
                egui::CursorIcon::Crosshair
            });
        }
        let paint = painter.with_clip_rect(bounds.intersect(ui.clip_rect()));
        paint.rect_filled(bounds, 6.0, t.transport);
        paint.rect_filled(area, 0.0, t.clip);

        let clips = self.clips();
        let clip_mode = !clips.is_empty() && !self.selected_clips.is_empty();
        let left = x_at(self.first).clamp(area.left(), area.right());
        let right = x_at(self.last).clamp(area.left(), area.right());
        if clip_mode {
            for &idx in &self.selected_clips {
                if let Some(&(a, b)) = clips.get(idx) {
                    let l = x_at(a).clamp(area.left(), area.right());
                    let r = x_at(b).clamp(area.left(), area.right());
                    if r > l {
                        paint.rect_filled(
                            Rect::from_min_max(pos2(l, area.top()), pos2(r, area.bottom())),
                            0.0,
                            t.selection,
                        );
                    }
                }
            }
        } else {
            let kept = Rect::from_min_max(pos2(left, area.top()), pos2(right, area.bottom()));
            paint.rect_filled(kept, 0.0, t.selection);
        }
        let center = area.center().y;
        paint.hline(area.x_range(), center, Stroke::new(1.0_f32, t.border));
        let major = [
            0.1, 0.2, 0.5, 1., 2., 5., 10., 15., 30., 60., 120., 300., 600., 900., 1800., 3600.,
            7200., 14400., 21600., 43200.,
        ]
        .into_iter()
        .find(|step| view.span / step <= (area.width() / 93.).max(1.) as f64)
        .unwrap_or(86400.);
        let tick = major / 5.;
        let mut mark = (view.start / tick).ceil() as u64;
        while mark as f64 * tick < view.start + view.span {
            let time = mark as f64 * tick;
            let x = x_at(time);
            let large = mark.is_multiple_of(5);
            paint.vline(
                x,
                bounds.top() + if large { 17.0 } else { 22.0 }..=ruler_bottom,
                Stroke::new(1.0_f32, t.muted),
            );
            if large {
                paint.text(
                    pos2(x + 3., bounds.top() + 1.),
                    Align2::LEFT_TOP,
                    short_time(time),
                    FontId::monospace(11.),
                    t.muted,
                );
                paint.vline(x, area.y_range(), Stroke::new(0.6_f32, t.border));
            }
            mark += 1;
        }
        if has_clips {
            paint.rect_filled(clip_bar, 0.0, t.deck_panel);
            for (idx, &(a, b)) in clips.iter().enumerate() {
                let l = x_at(a).clamp(clip_bar.left(), clip_bar.right());
                let r = x_at(b).clamp(clip_bar.left(), clip_bar.right());
                if r - l < 1.5 {
                    continue;
                }
                let seg = Rect::from_min_max(
                    pos2(l + 1.0, clip_bar.top() + 2.0),
                    pos2((r - 1.0).max(l + 1.0), clip_bar.bottom() - 2.0),
                );
                let selected = self.selected_clips.contains(&idx);
                let hovered = over
                    && hovered_guide.is_none()
                    && pointer.is_some_and(|p| seg.contains(p));
                let fill = if selected {
                    t.amber
                } else if hovered {
                    t.deck_border
                } else {
                    t.deck
                };
                let stroke = if selected {
                    Stroke::new(1.2_f32, t.amber)
                } else {
                    Stroke::new(1.0_f32, t.deck_border)
                };
                paint.rect(seg, 4.0, fill, stroke, egui::StrokeKind::Inside);
                let label_color = if selected {
                    egui::Color32::from_rgb(28, 22, 18)
                } else {
                    t.deck_ink
                };
                if seg.width() >= 48.0 {
                    paint.text(
                        seg.center(),
                        Align2::CENTER_CENTER,
                        format!("클립 {}", idx + 1),
                        FontId::proportional(11.5),
                        label_color,
                    );
                } else if seg.width() >= 18.0 {
                    paint.text(
                        seg.center(),
                        Align2::CENTER_CENTER,
                        format!("{}", idx + 1),
                        FontId::proportional(11.0),
                        label_color,
                    );
                }
            }
            paint.hline(
                clip_bar.x_range(),
                clip_bar.bottom(),
                Stroke::new(1.0_f32, t.deck_border),
            );
        }
        let pixels = area.width().ceil().max(1.) as usize;
        self.prepare_columns(pixels);
        let amplitude = area.height() * 0.455;
        let middle = (left + right) * 0.5;
        for (idx, &(low, high)) in self.columns.iter().enumerate() {
            let x = area.left() + idx as f32 + 0.5;
            let retained = if clip_mode {
                let sec = view.time(fraction(x));
                self.selected_clips
                    .iter()
                    .filter_map(|&i| clips.get(i))
                    .any(|&(a, b)| sec >= a && sec <= b)
            } else {
                (x - middle).abs() <= (right - left) / 2.
            };
            let col = if retained {
                t.wave
            } else {
                t.muted.gamma_multiply(0.52)
            };
            paint.line_segment(
                [
                    pos2(x, center - (high * amplitude).max(0.6)),
                    pos2(x, center - (low * amplitude).min(-0.6)),
                ],
                Stroke::new(1.0_f32, col),
            );
        }
        let hovered_snap = if over
            && hovered_guide.is_none()
            && !matches!(self.drag, Some(Drag::Guide(_)))
            && let Some(p) = pointer
            && p.y >= area.top()
        {
            self.snap(view.time(fraction(p.x)), bounds.width(), alt_held).1
        } else {
            None
        };
        if has_clips {
            for (idx, &guide) in self.wave.guides.iter().enumerate() {
                let gx = x_at(guide);
                if (area.left()..=area.right()).contains(&gx) {
                    let active = matches!(self.drag, Some(Drag::Guide(d)) if d == idx)
                        || hovered_guide == Some(idx)
                        || hovered_snap == Some(guide);
                    let color = if active {
                        t.amber
                    } else {
                        t.amber.gamma_multiply(0.65)
                    };
                    paint.vline(
                        gx,
                        clip_bar.top()..=area.bottom(),
                        Stroke::new(if active { 2.2_f32 } else { 1.2_f32 }, color),
                    );
                    paint.add(egui::Shape::convex_polygon(
                        vec![
                            pos2(gx, area.top()),
                            pos2(gx + 5.0, area.top() + 5.0),
                            pos2(gx, area.top() + 10.0),
                            pos2(gx - 5.0, area.top() + 5.0),
                        ],
                        color,
                        Stroke::NONE,
                    ));
                }
            }
        }
        if !clip_mode {
            for (xx, name, align) in [
                (x_at(self.first), "A", Align2::LEFT_TOP),
                (x_at(self.last), "S", Align2::RIGHT_TOP),
            ] {
                if (area.left() - 0.1..=area.right() + 0.1).contains(&xx) {
                    paint.vline(xx, area.y_range(), Stroke::new(2.0_f32, t.wave));
                    let sign = if align == Align2::LEFT_TOP { 1. } else { -1. };
                    paint.text(
                        pos2(xx + 5. * sign, area.top() + 4.),
                        align,
                        name,
                        FontId::monospace(13.),
                        t.wave,
                    );
                }
            }
        }
        let cursor = x_at(self.cursor);
        if (bounds.left()..=bounds.right()).contains(&cursor) {
            paint.vline(cursor, bounds.y_range(), Stroke::new(2.0_f32, t.accent));
            paint.add(egui::Shape::convex_polygon(
                vec![
                    pos2(cursor - 6., bounds.top()),
                    pos2(cursor + 6., bounds.top()),
                    pos2(cursor, bounds.top() + 8.),
                ],
                t.accent,
                Stroke::NONE,
            ));
        }
        if over && let Some(p) = pointer {
            let hover_time = hovered_snap.unwrap_or_else(|| view.time(fraction(p.x)));
            let hover_x = hovered_snap.map_or(p.x, x_at);
            paint.vline(
                hover_x,
                area.y_range(),
                Stroke::new(
                    1.0_f32,
                    if hovered_snap.is_some() {
                        t.warning
                    } else {
                        t.muted.gamma_multiply(0.5)
                    },
                ),
            );
            let x =
                hover_x.clamp(area.left() + 48., area.right().max(area.left() + 96.) - 48.);
            paint.text(
                pos2(x, area.bottom() - 5.),
                Align2::CENTER_BOTTOM,
                timestamp(hover_time),
                FontId::monospace(12.),
                if hovered_snap.is_some() {
                    t.amber
                } else {
                    t.deck_ink
                },
            );
        }
        let (track, drag) = ui.allocate_exact_size(
            Vec2::new(ui.available_width(), 15.0),
            Sense::click_and_drag(),
        );
        let nav = track.shrink2(Vec2::new(0., 4.));
        ui.painter().rect_filled(nav, 3.0, t.border);
        ui.painter().rect_filled(
            Rect::from_min_max(
                pos2(
                    nav.left() + nav.width() * (view.start / total) as f32,
                    nav.top(),
                ),
                pos2(
                    nav.left() + nav.width() * ((view.start + view.span) / total) as f32,
                    nav.bottom(),
                ),
            ),
            3.0,
            t.wave,
        );
        if let Some(pos) = drag.interact_pointer_pos() {
            let ratio = ((pos.x - nav.left()) / nav.width()).clamp(0., 1.);
            self.view.start =
                (total * f64::from(ratio) - view.span * 0.5).clamp(0., total - view.span);
        }
    }

    fn prepare_columns(&mut self, pixels: usize) {
        let key = (self.view.start, self.view.span, pixels);
        if self.cached == Some(key) {
            return;
        }
        self.cached = Some(key);
        self.columns.clear();
        let scale = self.wave.rate as f64 / self.wave.stride as f64;
        let step = self.view.span / pixels as f64;
        for index in 0..pixels {
            let time = self.view.start + index as f64 * step;
            let a = (time * scale).floor() as usize;
            let b = (((time + step) * scale).ceil() as usize)
                .max(a + 1)
                .min(self.wave.peaks.len());
            let mut lo = 0_f32;
            let mut hi = 0_f32;
            for &(min, max) in &self.wave.peaks[a.min(b)..b] {
                lo = lo.min(min);
                hi = hi.max(max);
            }
            self.columns.push((lo, hi));
        }
    }
}

fn timestamp(seconds: f64) -> String {
    let ms = (seconds * 1000.).round() as u64;
    format!(
        "{:02}:{:02}:{:02}.{:03}",
        ms / 3_600_000,
        ms / 60_000 % 60,
        ms / 1000 % 60,
        ms % 1000
    )
}

fn short_time(seconds: f64) -> String {
    let text = timestamp(seconds);
    if text.ends_with(".000") {
        text[..text.len() - 4].to_owned()
    } else {
        text
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui::{Event, Modifiers};

    fn fixture() -> Editor {
        Editor::new(
            PathBuf::new(),
            Waveform {
                frames: 600_000,
                rate: 1_000,
                stride: 2,
                peaks: vec![(0., 0.); 300_000],
                guides: vec![],
            },
            Arc::default(),
        )
    }

    #[test]
    fn wheel_keeps_the_time_under_the_pointer_and_pan_clamps_to_the_file() {
        let mut view = View {
            start: 0.,
            span: 3600.,
        };
        let anchor = view.time(0.75);
        view.zoom(0.75, 4., 3600.);
        assert_eq!(view.time(0.75), anchor);
        assert_eq!(view.span, 900.);
        view.scroll(9999., 3600.);
        assert_eq!(view.time(1.), 3600.);
        view.scroll(-9999., 3600.);
        assert_eq!(view.start, 0.);
        view.zoom(0.1, 0.001, 3600.);
        assert_eq!(view.span, 3600.);
        assert_eq!(view.start, 0.);
    }

    #[test]
    fn zoom_recomputes_the_actual_visible_peaks() {
        let mut editor = fixture();
        editor.wave.peaks[75_000] = (-1., 0.875);
        editor.prepare_columns(100);
        assert_eq!(editor.columns[25], (-1., 0.875));
        editor.view.zoom(0.25, 10., 600.);
        editor.view.scroll(220., 600.);
        editor.prepare_columns(100);
        assert!(editor.columns.iter().all(|&pair| pair == (0., 0.)));
    }

    #[test]
    fn trim_uses_the_playhead_preserves_original_coordinates_and_rejects_empty_cuts() {
        let mut e = fixture();
        e.seek(8.170, false);
        e.cut(true);
        e.seek(94.663, false);
        e.cut(false);
        assert_eq!(e.selection(), (8170, 94663));
        e.seek(96., false);
        e.cut(true);
        assert_eq!(e.selection(), (8170, 94663));
        e.undo();
        assert_eq!(e.selection(), (8170, 600000));
        e.reset();
        assert_eq!(e.selection(), (0, 600000));
    }

    fn frame(e: &mut Editor, ctx: &egui::Context, modifiers: Modifiers, events: Vec<Event>) {
        let raw = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(820., 600.))),
            modifiers,
            events,
            ..Default::default()
        };
        let _ = ctx.run(raw, |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| e.show(ui));
        });
    }

    #[test]
    fn mouse_and_keys_work_together_without_changing_the_export_until_trimmed() {
        let ctx = egui::Context::default();
        let mut e = fixture();
        frame(&mut e, &ctx, Modifiers::NONE, vec![]);
        let point = pos2(241., 110.);
        for pressed in [true, false] {
            frame(
                &mut e,
                &ctx,
                Modifiers::NONE,
                vec![
                    Event::PointerMoved(point),
                    Event::PointerButton {
                        pos: point,
                        button: egui::PointerButton::Primary,
                        pressed,
                        modifiers: Modifiers::NONE,
                    },
                ],
            );
        }
        let cursor = e.cursor;
        assert!((160.0..190.).contains(&cursor), "cursor {cursor}");
        assert_eq!(e.selection(), (0, 600000));
        let press = |key, modifiers| Event::Key {
            key,
            physical_key: Some(key),
            pressed: true,
            repeat: false,
            modifiers,
        };
        frame(
            &mut e,
            &ctx,
            Modifiers::NONE,
            vec![press(Key::A, Modifiers::NONE)],
        );
        assert_eq!(e.selection().0, (cursor * 1000.).round() as u32);
        let wheel = |delta, modifiers| Event::MouseWheel {
            unit: egui::MouseWheelUnit::Point,
            delta: Vec2::new(0., delta),
            modifiers,
        };
        frame(
            &mut e,
            &ctx,
            Modifiers::NONE,
            vec![Event::PointerMoved(point), wheel(35., Modifiers::NONE)],
        );
        let width = e.view.span;
        let start = e.view.start;
        assert!(width < 600.0 && start > 0.);
        frame(
            &mut e,
            &ctx,
            Modifiers::SHIFT,
            vec![Event::PointerMoved(point), wheel(-26., Modifiers::SHIFT)],
        );
        assert!(e.view.start > start);
        assert_eq!(e.view.span, width);
        let next = pos2(607., 110.);
        for pressed in [true, false] {
            frame(
                &mut e,
                &ctx,
                Modifiers::NONE,
                vec![
                    Event::PointerMoved(next),
                    Event::PointerButton {
                        pos: next,
                        button: egui::PointerButton::Primary,
                        pressed,
                        modifiers: Modifiers::NONE,
                    },
                ],
            );
        }
        let right = (e.cursor * 1000.).round() as u32;
        assert!(right > e.selection().0 && right < 600000);
        frame(
            &mut e,
            &ctx,
            Modifiers::NONE,
            vec![press(Key::S, Modifiers::NONE)],
        );
        assert_eq!(e.selection().1, right);
        frame(
            &mut e,
            &ctx,
            Modifiers::COMMAND,
            vec![press(Key::Z, Modifiers::COMMAND)],
        );
        assert_eq!(e.selection().1, 600000);
    }

    #[test]
    fn reserved_capture_prevents_launching_a_preview() {
        let mut e = fixture();
        e.gate.store(true, Ordering::Release);
        e.listen();
        assert!(e.player.is_none());
        assert!(e.error.is_some());
    }

    #[test]
    fn playhead_snaps_magnetically_to_nearby_corner_guide() {
        let mut e = fixture();
        e.wave.guides = vec![120.0, 300.0];
        // Within 10px of 120.0s on an 800px wide timeline (600s span -> 10px = 7.5s)
        let (snapped, hit) = e.snap(124.0, 800.0, false);
        assert_eq!(snapped, 120.0);
        assert_eq!(hit, Some(120.0));
        // Farther than 10px -> no snap
        let (free, miss) = e.snap(135.0, 800.0, false);
        assert_eq!(free, 135.0);
        assert_eq!(miss, None);
        // Alt bypasses snapping
        let (bypass, none) = e.snap(124.0, 800.0, true);
        assert_eq!(bypass, 124.0);
        assert_eq!(none, None);
        // Toggling guides off disables snapping
        e.guides_enabled = false;
        let (off, off_hit) = e.snap(124.0, 800.0, false);
        assert_eq!(off, 124.0);
        assert_eq!(off_hit, None);
    }

    #[test]
    fn guides_can_be_moved_and_clips_support_multi_select_toggle_and_export() {
        let mut e = fixture();
        e.wave.guides = vec![120.0, 300.0];
        e.initial_guides = e.wave.guides.clone();

        // Click clip 0 -> selected
        e.toggle_clip(0);
        assert_eq!(e.selected_clip_count(), 1);
        assert_eq!(e.export_segments(), vec![(0, 120_000)]);

        // Click clip 2 -> multi-selected (clips 0 and 2)
        e.toggle_clip(2);
        assert_eq!(e.selected_clip_count(), 2);
        assert_eq!(e.export_segments(), vec![(0, 120_000), (300_000, 600_000)]);

        // Moving guide 0 updates clip 0 boundary immediately
        e.remember();
        e.wave.guides[0] = 150.0;
        assert_eq!(e.export_segments(), vec![(0, 150_000), (300_000, 600_000)]);

        // Undo restores guide 0 position, redo reapplies it
        e.undo();
        assert_eq!(e.wave.guides[0], 120.0);
        e.redo();
        assert_eq!(e.wave.guides[0], 150.0);
        e.undo();
        assert_eq!(e.wave.guides[0], 120.0);

        // Z and Shift+Z keyboard shortcuts work directly in the editor
        let ctx = egui::Context::default();
        let press = |key, modifiers| Event::Key {
            key,
            physical_key: Some(key),
            pressed: true,
            repeat: false,
            modifiers,
        };
        frame(
            &mut e,
            &ctx,
            Modifiers::SHIFT,
            vec![press(Key::Z, Modifiers::SHIFT)],
        );
        assert_eq!(e.wave.guides[0], 150.0);
        frame(
            &mut e,
            &ctx,
            Modifiers::NONE,
            vec![press(Key::Z, Modifiers::NONE)],
        );
        assert_eq!(e.wave.guides[0], 120.0);

        // Clicking clip 0 again deselects it
        e.toggle_clip(0);
        assert_eq!(e.selected_clip_count(), 1);
        assert_eq!(e.export_segments(), vec![(300_000, 600_000)]);

        // Clicking clip 2 again clears clip selection and falls back to A..S
        e.toggle_clip(2);
        assert_eq!(e.selected_clip_count(), 0);
        assert_eq!(e.export_segments(), vec![(0, 600_000)]);
    }
}
