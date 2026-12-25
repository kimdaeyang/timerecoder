use std::{
    collections::{HashMap, VecDeque},
    fs,
    path::{Path, PathBuf},
    process::Command,
    sync::{Arc, mpsc},
    thread,
    time::{Duration, SystemTime},
};

use anyhow::{Context, Result, ensure};
use chrono::{DateTime, Datelike, NaiveDate, NaiveTime, Utc};
use chrono_tz::Tz;
use eframe::egui::{self, FontData, FontDefinitions, FontFamily, Frame, RichText, Stroke, Vec2};
use uuid::Uuid;

use crate::{
    audio,
    auth::GoogleAuth,
    clock::Status,
    engine::{Engine, Event},
    schedule::{Config, DAY_LABELS, Repeat, Schedule, Store, WEEKDAYS},
    trim,
    updater::{self, UpdateStatus},
};

use crate::{editor::Editor, theme::Studio};
struct Active {
    title: String,
    start: DateTime<Utc>,
    end: DateTime<Utc>,
    peak: Arc<audio::Peak>,
}

pub struct RecorderApp {
    state: Result<State>,
}

struct State {
    preview: Option<tempfile::TempDir>,
    preview_day: i64,
    preview_live: bool,
    encoder_ready: bool,
    store: Store,
    config: Config,
    engine: Engine,
    local_zone: Tz,
    settings_open: bool,
    editor_open: bool,
    monitor: audio::Monitor,
    draft: Draft,
    active: HashMap<Uuid, Active>,
    events: VecDeque<Notice>,
    message: Option<(String, bool)>,
    editor: Option<Editor>,
    edit_job: Option<mpsc::Receiver<Result<EditResult>>>,
    auth: GoogleAuth,
    auth_job: Option<mpsc::Receiver<Result<String>>>,
    update_status: UpdateStatus,
    update_job: Option<mpsc::Receiver<UpdateStatus>>,
    restarting: bool,
    archive: Vec<ArchiveEntry>,
    archive_query: String,
    archive_open: bool,
    export_name: String,
    logo: Option<egui::TextureHandle>,
    saved_window_height: Option<f32>,
    settings_needed_height: f32,
}

struct ArchiveEntry {
    path: PathBuf,
    name: String,
    date_label: String,
    modified: SystemTime,
}

#[derive(serde::Serialize, serde::Deserialize)]
struct Notice {
    start: Option<DateTime<Utc>>,
    id: Option<Uuid>,
    text: String,
    warning: bool,
    file: Option<PathBuf>,
}

struct Draft {
    id: Option<Uuid>,
    title: String,
    zone: String,
    date: String,
    auto_date: bool,
    start: String,
    end: String,
    repeat: Repeat,
    days: [bool; 7],
    enabled: bool,
}

impl Draft {
    fn new(zone: Tz, now: Option<DateTime<Utc>>) -> Self {
        let date = now.map(|now| now.with_timezone(&zone).date_naive().to_string());
        Self {
            id: None,
            title: String::new(),
            zone: zone.name().into(),
            date: date.clone().unwrap_or_default(),
            auto_date: date.is_none(),
            start: "09:00".into(),
            end: "10:00".into(),
            repeat: Repeat::Weekly,
            days: [true, true, true, true, true, false, false],
            enabled: true,
        }
    }

    fn from_schedule(value: &Schedule) -> Self {
        Self {
            id: Some(value.id),
            title: value.title.clone(),
            zone: value.timezone.name().into(),
            date: value.first_date.to_string(),
            auto_date: false,
            start: value.start.format("%H:%M:%S").to_string(),
            end: value.end.format("%H:%M:%S").to_string(),
            repeat: value.repeat,
            days: value.days,
            enabled: value.enabled,
        }
    }

    fn parse(&self) -> Result<Schedule> {
        let time = |input: &str| {
            NaiveTime::parse_from_str(input.trim(), "%H:%M:%S")
                .or_else(|_| NaiveTime::parse_from_str(input.trim(), "%H:%M"))
                .context("시각은 HH:MM 또는 HH:MM:SS 형식으로 입력하세요.")
        };
        let schedule = Schedule {
            id: self.id.unwrap_or_else(Uuid::new_v4),
            title: self.title.trim().to_owned(),
            timezone: self
                .zone
                .trim()
                .parse()
                .map_err(|_| anyhow::anyhow!("IANA 시간대를 확인하세요. 예: Asia/Seoul"))?,
            first_date: NaiveDate::parse_from_str(self.date.trim(), "%Y-%m-%d")
                .context("날짜는 YYYY-MM-DD 형식으로 입력하세요.")?,
            start: time(&self.start)?,
            end: time(&self.end)?,
            repeat: self.repeat,
            days: self.days,
            enabled: self.enabled,
        };
        schedule.validate()?;
        Ok(schedule)
    }
}

enum EditResult {
    Loaded(Box<Editor>),
    Exported(PathBuf),
}

impl RecorderApp {
    pub fn new(context: &eframe::CreationContext<'_>, preview: bool) -> Self {
        configure(&context.egui_ctx);
        let state = State::open(preview);
        if state.as_ref().is_ok_and(|state| state.config.owl) {
            Studio::apply(&context.egui_ctx, true);
        }
        Self { state }
    }
}

impl eframe::App for RecorderApp {
    fn update(&mut self, ctx: &egui::Context, _: &mut eframe::Frame) {
        match &mut self.state {
            Ok(state) => state.show(ctx),
            Err(error) => {
                egui::CentralPanel::default().show(ctx, |ui| {
                    ui.heading("녹음 톡");
                    ui.colored_label(
                        Studio::get(ui).warning,
                        format!("앱을 시작하지 못했습니다. {error:#}"),
                    );
                });
            }
        }
    }
}

impl Drop for State {
    fn drop(&mut self) {
        self.editor = None;
        // Include partial files finalized while the window was closing.
        self.editor = None;
        self.engine.shutdown();
        self.poll();
    }
}

impl State {
    fn open(preview: bool) -> Result<Self> {
        if preview {
            let dir = tempfile::tempdir()?;
            let (store, mut config) = Store::open_in(dir.path().to_owned())?;
            config.output = dir.path().join("미리보기");
            config.medium = [crate::studio::Medium::Radio, crate::studio::Medium::Music]
                .into_iter()
                .find(|medium| medium.installed());
            return Self::from_config(store, config, Some(dir));
        }
        let (store, config) = Store::open()?;
        let mut state = Self::from_config(store, config, None)?;
        state.start_update_check();
        Ok(state)
    }

    fn from_config(
        store: Store,
        config: Config,
        preview: Option<tempfile::TempDir>,
    ) -> Result<Self> {
        let local_zone = iana_time_zone::get_timezone()
            .ok()
            .and_then(|zone| zone.parse::<Tz>().ok())
            .unwrap_or(chrono_tz::Asia::Seoul);
        let auth = GoogleAuth::open(&store.directory);
        let engine = Engine::start(
            config.clone(),
            store.directory.clone(),
            preview.is_some(),
            auth.clone(),
        )?;
        let monitor = audio::Monitor::start(config.device_id.clone())?;
        let mut message = None;
        let mut events = store.history().unwrap_or_else(|error| {
            message = Some((format!("녹음 내역 불러오기 실패 · {error:#}"), true));
            VecDeque::new()
        });
        if let Some(folder) = preview.as_ref() {
            let path = folder.path().join("편집 연습용 무음.wav");
            let spec = hound::WavSpec {
                channels: 2,
                sample_rate: 48000,
                bits_per_sample: 16,
                sample_format: hound::SampleFormat::Int,
            };
            let mut writer = hound::WavWriter::create(&path, spec)?;
            for _ in 0..(48000 * 2 * 10) {
                writer.write_sample(0_i16)?;
            }
            writer.finalize()?;
            events.push_front(Notice {
                start: None,
                id: None,
                text: "편집 연습용 무음 · 10초".to_owned(),
                file: Some(path),
                warning: false,
            });
        }
        Ok(Self {
            preview,
            preview_day: 0,
            preview_live: false,
            encoder_ready: audio::encoder_available(),
            store,
            config,
            engine,
            local_zone,
            settings_open: false,
            editor_open: false,
            monitor,
            draft: Draft::new(local_zone, None),
            active: HashMap::new(),
            events,
            message,
            editor: None,
            edit_job: None,
            auth,
            auth_job: None,
            update_status: UpdateStatus::Idle,
            update_job: None,
            restarting: false,
            archive: Vec::new(),
            archive_query: String::new(),
            archive_open: false,
            export_name: String::new(),
            logo: None,
            saved_window_height: None,
            settings_needed_height: 0.0,
        })
    }

    fn show(&mut self, ctx: &egui::Context) {
        self.poll();
        if !self.restarting
            && self.active.is_empty()
            && !self
                .engine
                .recording
                .load(std::sync::atomic::Ordering::Acquire)
            && let UpdateStatus::ReadyToRestart { exe, .. } = self.update_status.clone()
        {
            self.restarting = true;
            self.editor = None;
            self.engine.shutdown();
            match updater::launch_updated(&exe) {
                Ok(()) => {
                    ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                    return;
                }
                Err(error) => {
                    self.restarting = false;
                    self.update_status = UpdateStatus::Failed(format!("{error:#}"));
                }
            }
        }
        let status = self.engine.clock.status();
        let now = status.now();
        if self.draft.auto_date
            && let Some(now) = now
        {
            let zone = self.draft.zone.parse::<Tz>().unwrap_or(self.local_zone);
            self.draft.date = now.with_timezone(&zone).date_naive().to_string();
            self.draft.auto_date = false;
        }
        let studio = Studio::palette(ctx.style().visuals.dark_mode);
        let mut display_now = now.unwrap_or_else(Utc::now);
        if self.preview.is_some() {
            egui::TopBottomPanel::top("preview-mode")
                .frame(
                    Frame::new()
                        .fill(studio.selection)
                        .inner_margin(egui::Margin::symmetric(18, 9)),
                )
                .show(ctx, |ui| {
                    ui.horizontal_wrapped(|ui| {
                        ui.colored_label(Studio::get(ui).warning, "미리보기 · 실제 녹음 꺼짐");
                        for option in [crate::studio::Medium::Radio, crate::studio::Medium::Music] {
                            if (self.auth.signed_in() || option.installed())
                                && ui
                                    .selectable_label(
                                        self.config.medium == Some(option),
                                        option.label(),
                                    )
                                    .clicked()
                            {
                                let mut next = self.config.clone();
                                next.medium = Some(option);
                                let result = self.commit(next);
                                self.report(result, "편성표를 확인하고 있습니다.");
                                self.preview_live = false;
                            }
                        }
                        ui.separator();
                        ui.selectable_value(&mut self.preview_day, 0, "오늘");
                        ui.selectable_value(&mut self.preview_day, 1, "내일");
                        ui.toggle_value(&mut self.preview_live, "녹음 중 화면 보기");
                    });
                });
            display_now += chrono::TimeDelta::days(self.preview_day);
            self.active.clear();
            if self.preview_live {
                let feed = self.engine.studio.snapshot.read().unwrap();
                let first = feed
                    .effective(&self.config)
                    .iter()
                    .flat_map(|schedule| {
                        schedule
                            .today(display_now, self.display_zone())
                            .map(move |item| (item, schedule))
                    })
                    .min_by_key(|(item, _)| item.start);
                if let Some((item, slot)) = first {
                    display_now = item.start + chrono::TimeDelta::seconds(1);
                    self.active.insert(
                        slot.id,
                        Active {
                            title: slot.title.clone(),
                            start: item.start,
                            end: item.end,
                            peak: Arc::default(),
                        },
                    );
                }
            }
        }
        let logo = self.logo.get_or_insert_with(|| {
            let image = egui::ColorImage::from_rgba_unmultiplied(
                [128, 128],
                include_bytes!("../assets/app-icon-128.rgba"),
            );
            ctx.load_texture("app-logo", image, egui::TextureOptions::LINEAR)
        });
        let logo_id = logo.id();
        let local = display_now.with_timezone(&self.display_zone());
        egui::TopBottomPanel::top("header")
            .frame(
                Frame::new()
                    .fill(studio.panel)
                    .inner_margin(egui::Margin::symmetric(22, 14)),
            )
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    let brand = ui.horizontal(|ui| {
                        ui.image((logo_id, Vec2::splat(28.0)));
                        ui.label(
                            RichText::new("녹음 톡")
                                .size(22.0)
                                .strong()
                                .color(studio.accent),
                        );
                    });
                    if ui
                        .interact(
                            brand.response.rect,
                            egui::Id::new("brand_home"),
                            egui::Sense::click(),
                        )
                        .on_hover_cursor(egui::CursorIcon::PointingHand)
                        .clicked()
                    {
                        self.settings_open = false;
                        self.editor_open = false;
                    }
                    ui.add_space(12.0);
                    ui.label(
                        RichText::new(format!(
                            "{} ({})",
                            local.format("%Y. %m. %d"),
                            DAY_LABELS[local.weekday().num_days_from_monday() as usize]
                        ))
                        .color(Studio::get(ui).muted),
                    );
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui.add(primary(ui, "설정")).clicked() {
                            self.editor_open = false;
                            self.settings_open = !self.settings_open;
                            if self.settings_open
                                && let Some(editor) = &mut self.editor
                            {
                                editor.stop();
                            }
                            self.message = None;
                        }
                        if ui.button("편집").clicked() {
                            self.settings_open = false;
                            self.editor_open = true;
                            if self.editor.is_none() {
                                self.archive_open = true;
                                self.refresh_archive();
                            }
                            self.message = None;
                        }
                    });
                });
            });
        if self.settings_open
            && !ctx.wants_keyboard_input()
            && ctx.input(|i| i.key_pressed(egui::Key::Escape))
        {
            self.settings_open = false;
        }
        let modal_area = ctx.available_rect().shrink2(Vec2::new(22.0, 18.0));
        let raw_slide =
            ctx.animate_bool_with_time(egui::Id::new("settings_slide"), self.settings_open, 0.24);
        let slide = raw_slide * raw_slide * (3.0 - 2.0 * raw_slide);
        let mut viewport_top = 0.0_f32;
        egui::CentralPanel::default()
            .frame(
                Frame::new()
                    .fill(studio.canvas)
                    .inner_margin(egui::Margin::ZERO),
            )
            .show(ctx, |ui| {
                let viewport = ui.max_rect();
                viewport_top = viewport.top();
                let width = viewport.width();
                if slide < 0.999 {
                    let home_rect = viewport.translate(Vec2::new(-slide * width, 0.0));
                    let clip = viewport.intersect(home_rect);
                    ui.scope_builder(egui::UiBuilder::new().max_rect(home_rect), |ui| {
                        ui.set_clip_rect(clip);
                        Frame::new()
                            .fill(studio.canvas)
                            .inner_margin(egui::Margin::same(22))
                            .show(ui, |ui| {
                                egui::ScrollArea::vertical()
                                    .id_salt("today")
                                    .auto_shrink([false, false])
                                    .show(ui, |ui| {
                                        if !self.settings_open && !self.editor_open {
                                            self.feedback(ui);
                                        }
                                        self.dashboard(ui, &status, display_now, now.is_some());
                                    });
                            });
                    });
                }
                if slide > 0.001 || self.settings_open {
                    let settings_rect = viewport.translate(Vec2::new((1.0 - slide) * width, 0.0));
                    let clip = viewport.intersect(settings_rect);
                    ui.scope_builder(egui::UiBuilder::new().max_rect(settings_rect), |ui| {
                        ui.set_clip_rect(clip);
                        Frame::new()
                            .fill(studio.canvas)
                            .inner_margin(egui::Margin::same(22))
                            .show(ui, |ui| {
                                let content = ui.vertical(|ui| {
                                    ui.heading("설정");
                                    ui.add_space(10.0);
                                    self.feedback(ui);
                                    self.schedules(ui, now);
                                });
                                self.settings_needed_height = content.response.rect.height();
                            });
                    });
                    if slide > 0.001 && slide < 0.999 {
                        ui.painter().vline(
                            settings_rect.left(),
                            viewport.y_range(),
                            Stroke::new(1.0_f32, studio.border),
                        );
                    }
                }
            });

        // Adjust window height only after the slide transition completes.
        if self.settings_open && slide >= 0.999 && self.settings_needed_height > 0.0 {
            let current = ctx.content_rect().size();
            let max_h = ctx
                .input(|i| i.viewport().monitor_size.map(|m| (m.y - 80.0).max(530.0)))
                .unwrap_or(960.0);
            let desired_h = (viewport_top + 52.0 + self.settings_needed_height).min(max_h);
            if desired_h > current.y + 4.0 {
                self.saved_window_height.get_or_insert(current.y);
                ctx.send_viewport_cmd(egui::ViewportCommand::InnerSize(Vec2::new(
                    current.x, desired_h,
                )));
            }
        } else if !self.settings_open
            && slide <= 0.001
            && let Some(restore_h) = self.saved_window_height.take()
        {
            let current = ctx.content_rect().size();
            if (current.y - restore_h).abs() > 2.0 {
                ctx.send_viewport_cmd(egui::ViewportCommand::InnerSize(Vec2::new(
                    current.x, restore_h,
                )));
            }
        }

        let window_frame = Frame::window(&ctx.style()).inner_margin(egui::Margin::same(16));
        let mut edit = self.editor_open;
        egui::Window::new("녹음 파일 편집")
            .open(&mut edit)
            .collapsible(false)
            .frame(window_frame)
            .constrain_to(modal_area)
            .pivot(egui::Align2::CENTER_CENTER)
            .default_pos(modal_area.center())
            .default_size(Vec2::new(
                modal_area.width().min(860.0),
                modal_area.height().min(520.0),
            ))
            .min_width(520.0_f32.min(modal_area.width()))
            .max_size(modal_area.size())
            .id(egui::Id::new("waveform editor"))
            .vscroll(true)
            .show(ctx, |ui| {
                self.feedback(ui);
                ui.add_enabled_ui(!self.settings_open, |ui| self.trimming(ui));
            });
        if !edit && let Some(editor) = &mut self.editor {
            editor.stop();
        }
        self.editor_open = edit;
        ctx.request_repaint_after(Duration::from_millis(50));
    }

    fn feedback(&self, ui: &mut egui::Ui) {
        if let Some((message, error)) = &self.message {
            ui.colored_label(
                if *error {
                    Studio::get(ui).warning
                } else {
                    Studio::get(ui).primary
                },
                message,
            );
            ui.add_space(6.0);
        }
    }

    fn display_zone(&self) -> Tz {
        if self.config.medium.is_some() {
            chrono_tz::Asia::Seoul
        } else {
            self.local_zone
        }
    }

    fn dashboard(
        &mut self,
        ui: &mut egui::Ui,
        status: &Status,
        now: DateTime<Utc>,
        synced: bool,
    ) {
        let zone = self.display_zone();
        card(ui).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                let time = if synced {
                    now.with_timezone(&zone).format("%H:%M:%S").to_string()
                } else {
                    "—:—:—".into()
                };
                ui.label(RichText::new(time).size(35.0).strong());
                ui.add_space(12.0);
                let studio = Studio::get(ui);
                let (channel_text, bg, fg) = match self.config.medium {
                    Some(medium) => (medium.label(), studio.accent, studio.on_solid),
                    None => ("직접 예약", studio.raised, studio.muted),
                };
                Frame::new()
                    .fill(bg)
                    .corner_radius(6)
                    .inner_margin(egui::Margin::symmetric(10, 4))
                    .show(ui, |ui| {
                        ui.label(RichText::new(channel_text).strong().color(fg));
                    });
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if refresh_icon_button(ui, !status.syncing)
                        .on_hover_text("시간 다시 동기화")
                        .clicked()
                    {
                        self.engine.clock.refresh();
                    }
                    if status.syncing {
                        ui.spinner();
                    }
                });
            });
            if !synced {
                ui.colored_label(
                    Studio::get(ui).warning,
                    "표준시가 확인되면 예약 녹음이 시작될 수 있습니다.",
                );
            }
            if let Some(error) = &status.error {
                ui.colored_label(Studio::get(ui).warning, error);
            }
        });
        ui.add_space(12.0);
        let endpoint = self.monitor.endpoints.read().unwrap().clone();
        let feed = self.engine.studio.snapshot.read().unwrap();
        let needs_feed = self
            .config
            .medium
            .is_some_and(|medium| !feed.ready(medium, now));
        let recording = self
            .active
            .values()
            .any(|job| now >= job.start && now < job.end);
        let incoming = self.monitor.peak.take();
        let mut captured = 0.0_f32;
        for job in self.active.values() {
            let value = job.peak.take();
            if now >= job.start && now < job.end {
                captured = captured.max(value);
            }
        }
        let label = if recording {
            "녹음 중"
        } else if !self.active.is_empty() {
            "녹음 준비 중"
        } else if !self.encoder_ready {
            "인코더 확인 필요"
        } else if endpoint.error.is_some() {
            "장치 확인 필요"
        } else if !synced {
            "표준시 대기 중"
        } else if needs_feed {
            if feed.loading || feed.error.is_none() {
                "편성 확인 중"
            } else {
                "편성 연결 확인 필요"
            }
        } else {
            "녹음 대기 중"
        };
        let level = if self.preview.is_some() && recording {
            let time = ui.ctx().input(|i| i.time) as f32;
            0.045 + 0.6 * (time * 3.7).sin().powi(4)
        } else if recording {
            captured
        } else {
            incoming
        };
        let current = ui.ctx().animate_value_with_time(
            egui::Id::new(("meter decay", recording)),
            level,
            0.16,
        );
        let displayed_peak = level.max(current);
        card(ui).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal_wrapped(|ui| {
                let color = if recording {
                    Studio::get(ui).danger
                } else if !synced || endpoint.error.is_some() || !self.encoder_ready || needs_feed {
                    Studio::get(ui).warning
                } else {
                    Studio::get(ui).primary
                };
                ui.label(
                    RichText::new(format!("●  {label}"))
                        .strong()
                        .size(20.0)
                        .color(color),
                );
                ui.add_space(10.0);
                ui.label(RichText::new(&endpoint.selected).color(Studio::get(ui).muted));
            });
            if !self.encoder_ready {
                ui.colored_label(Studio::get(ui).warning, "FFmpeg MP3 인코더를 확인하세요.");
            }
            if let Some(error) = &endpoint.error {
                ui.colored_label(Studio::get(ui).warning, error);
            }
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                ui.label(if self.preview.is_some() && recording {
                    "모의 레벨"
                } else if recording {
                    "녹음 레벨"
                } else {
                    "입력 레벨"
                });
                meter(ui, displayed_peak);
            });
        });
        ui.add_space(14.0);
        ui.horizontal_wrapped(|ui| {
            ui.heading(if self.preview_day == 1 {
                "내일의 녹음 예약"
            } else {
                "오늘의 녹음 예약"
            });
            if let Some(medium) = self.config.medium {
                ui.label(
                    RichText::new(medium.label())
                        .strong()
                        .color(Studio::get(ui).accent),
                );
                if feed.loading {
                    ui.spinner();
                }
                if feed.cached && !needs_feed {
                    ui.colored_label(Studio::get(ui).warning, "마지막 편성표 사용 중");
                } else if let Some(time) = feed.updated {
                    ui.colored_label(
                        Studio::get(ui).muted,
                        format!("{} 편성 확인", time.with_timezone(&zone).format("%H:%M:%S")),
                    );
                }
            } else {
                ui.label(RichText::new("직접 예약").color(Studio::get(ui).muted));
            }
        });
        if self.config.medium.is_some()
            && let Some(error) = &feed.error
        {
            ui.colored_label(Studio::get(ui).warning, error);
        }
        let mut rows = Vec::new();
        for schedule in feed.effective(&self.config) {
            for item in schedule.today(now, zone) {
                if self
                    .active
                    .get(&schedule.id)
                    .is_some_and(|job| job.start == item.start)
                    || self.events.iter().any(|event| {
                        event.id == Some(schedule.id) && event.start == Some(item.start)
                    })
                {
                    continue;
                }
                let state = if self.preview.is_some() {
                    if item.end <= now {
                        "방송 종료"
                    } else {
                        "녹음 대기 중"
                    }
                } else if item.start < now - chrono::TimeDelta::seconds(1) {
                    "녹음 누락"
                } else if !synced {
                    "표준시 대기 중"
                } else if !self.encoder_ready || endpoint.error.is_some() {
                    "설정 확인 필요"
                } else {
                    "녹음 대기 중"
                };
                rows.push((item.start, item.end, &schedule.title, state));
            }
        }
        for job in self.active.values() {
            let state = if now < job.start {
                "녹음 준비 중"
            } else if now >= job.end {
                "저장 중"
            } else {
                "녹음 중"
            };
            rows.push((job.start, job.end, &job.title, state));
        }
        rows.sort_by_key(|row| row.0);
        card(ui).show(ui, |ui| {
            ui.set_width(ui.available_width());
            if rows.is_empty() && needs_feed {
                ui.colored_label(
                    Studio::get(ui).warning,
                    "오늘의 편성표를 기다리고 있습니다.",
                );
            } else if rows.is_empty() {
                ui.colored_label(Studio::get(ui).muted, "오늘 남은 예약이 없습니다.");
            }
            egui::ScrollArea::vertical()
                .id_salt("lineup")
                .max_height(250.0)
                .show(ui, |ui| {
                    for (index, (start, end, title, state)) in rows.into_iter().enumerate() {
                        if index > 0 {
                            ui.separator();
                        }
                        let start = start.with_timezone(&zone);
                        let end = end.with_timezone(&zone);
                        let offset = (end.date_naive() - start.date_naive()).num_days();
                        let day = if offset > 0 {
                            format!(" +{offset}일")
                        } else {
                            String::new()
                        };
                        ui.horizontal(|ui| {
                            let color = match state {
                                "녹음 중" => Studio::get(ui).danger,
                                "녹음 대기 중" => Studio::get(ui).primary,
                                _ => Studio::get(ui).warning,
                            };
                            ui.add_sized(
                                [168.0, 29.0],
                                egui::Label::new(
                                    RichText::new(format!(
                                        "{} – {}{}",
                                        start.format("%H:%M:%S"),
                                        end.format("%H:%M:%S"),
                                        day
                                    ))
                                    .color(Studio::get(ui).muted),
                                ),
                            );
                            ui.add_sized(
                                [(ui.available_width() - 124.0).max(50.0), 29.0],
                                egui::Label::new(RichText::new(title).strong().size(16.0))
                                    .truncate(),
                            )
                            .on_hover_text(title);
                            ui.colored_label(color, state);
                        });
                    }
                });
        });
        ui.add_space(15.0);
        drop(feed);
        ui.horizontal(|ui| {
            ui.heading("녹음 완료");
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui.button("지난 녹음").clicked() {
                    self.settings_open = false;
                    self.editor_open = true;
                    self.archive_open = true;
                    self.refresh_archive();
                    self.message = None;
                }
            });
        });
        let mut open = None;
        card(ui).show(ui, |ui| {
            ui.set_width(ui.available_width());
            if self.events.is_empty() {
                ui.colored_label(Studio::get(ui).muted, "완료된 녹음이 없습니다.");
            }
            for (index, notice) in self.events.iter().enumerate() {
                if index > 0 {
                    ui.separator();
                }
                let when = notice
                    .start
                    .map(|time| {
                        time.with_timezone(&zone)
                            .format("%m/%d  %H:%M:%S")
                            .to_string()
                    })
                    .unwrap_or_default();
                let color = if notice.warning {
                    Studio::get(ui).warning
                } else {
                    Studio::get(ui).ink
                };
                if let Some(path) = &notice.file {
                    let label = format!("{when}      {}     ·     편집  ›", notice.text);
                    if ui
                        .add_enabled(
                            self.edit_job.is_none(),
                            egui::Button::new(RichText::new(label).color(color))
                                .min_size(Vec2::new(ui.available_width(), 32.0))
                                .frame(false),
                        )
                        .on_hover_text(path.display().to_string())
                        .clicked()
                    {
                        open = Some(path.clone());
                    }
                } else {
                    ui.colored_label(
                        Studio::get(ui).warning,
                        format!("{when}      {}", notice.text),
                    );
                }
            }
        });
        if let Some(path) = open {
            self.load(path);
        }
    }

    fn medium_settings(&mut self, ui: &mut egui::Ui) {
        use crate::studio::Medium;
        setting_row(ui, "스튜디오 콕", |ui| {
            if let Some(email) = self.auth.email() {
                ui.label(RichText::new(email).color(Studio::get(ui).muted));
                if ui.button("로그아웃").clicked() {
                    let result = self.auth.sign_out().and_then(|()| {
                        if let Some(medium) = self.config.medium
                            && !medium.installed()
                        {
                            let mut next = self.config.clone();
                            next.medium = None;
                            self.commit(next)?;
                        }
                        Ok(())
                    });
                    self.report(result, "로그아웃했습니다.");
                }
            } else if self.auth_job.is_some() {
                ui.spinner();
                ui.label(RichText::new("브라우저에서 로그인 중...").color(Studio::get(ui).muted));
            } else if GoogleAuth::configured() {
                if ui.add(primary(ui, "Google 로그인")).clicked() {
                    let auth = self.auth.clone();
                    let (send, recv) = mpsc::channel();
                    thread::spawn(move || {
                        let _ = send.send(auth.sign_in());
                    });
                    self.auth_job = Some(recv);
                    self.message = None;
                }
            }
        });
        ui.add_space(4.0);
        let signed_in = self.auth.signed_in();
        let mut medium = self.config.medium;
        setting_row(ui, "편성 매체", |ui| {
            ui.selectable_value(&mut medium, None, "직접 예약");
            for option in [Medium::Radio, Medium::Music] {
                ui.add_enabled_ui(signed_in || option.installed(), |ui| {
                    ui.selectable_value(&mut medium, Some(option), option.label());
                })
                .response
                .on_disabled_hover_text("Google 로그인 후 선택할 수 있습니다.");
            }
            if medium.is_some() && ui.button("편성 새로 고침").clicked() {
                self.engine.studio.fetch(medium);
            }
        });
        if medium != self.config.medium {
            let mut next = self.config.clone();
            next.medium = medium;
            let result = self.commit(next);
            self.report(
                result,
                if self.preview.is_some() {
                    "미리보기에서만 매체를 변경했습니다."
                } else {
                    "편성 매체를 저장했습니다."
                },
            );
        }
    }

    fn device_settings(&mut self, ui: &mut egui::Ui) {
        let endpoints = self.monitor.endpoints.read().unwrap().clone();
        let mut selected = self.config.device_id.clone();
        let name = selected.as_ref().map_or("Windows 기본 출력 장치", |id| {
            endpoints
                .devices
                .iter()
                .find(|(key, _)| key == id)
                .map_or("선택한 장치 연결 끊김", |(_, label)| {
                    label.as_str()
                })
        });
        setting_row(ui, "녹음 장치", |ui| {
            egui::ComboBox::from_id_salt("endpoint")
                .width(340.0)
                .selected_text(name)
                .show_ui(ui, |ui| {
                    ui.selectable_value(&mut selected, None, "Windows 기본 출력 장치");
                    for (id, label) in &endpoints.devices {
                        ui.selectable_value(&mut selected, Some(id.clone()), label);
                    }
                });
            if ui.button("새로 고침").clicked() {
                self.monitor.select(self.config.device_id.clone());
            }
        });
        if let Some(error) = endpoints.error {
            ui.colored_label(Studio::get(ui).warning, error);
        }
        if selected != self.config.device_id {
            let mut next = self.config.clone();
            next.device_id = selected;
            let result = self.commit(next);
            self.report(result, "녹음 장치를 저장했습니다.");
        }
    }

    fn schedules(&mut self, ui: &mut egui::Ui, now: Option<DateTime<Utc>>) {
        card(ui).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.add_enabled_ui(self.active.is_empty() || self.preview.is_some(), |ui| {
                self.medium_settings(ui);
                ui.add_space(6.0);
                ui.separator();
                ui.add_space(6.0);
                self.device_settings(ui);
                ui.add_space(4.0);
                self.storage(ui);
            });
            ui.add_space(6.0);
            ui.separator();
            ui.add_space(6.0);
            self.theme_settings(ui);
            ui.add_space(4.0);
            self.version_row(ui);
            if !self.active.is_empty() && self.preview.is_none() {
                ui.add_space(4.0);
                ui.colored_label(
                    Studio::get(ui).muted,
                    "녹음이 끝나면 설정을 변경할 수 있습니다.",
                );
            }
        });
        ui.add_space(14.0);
        if let Some(medium) = self.config.medium {
            card(ui).show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.heading(format!("{} 편성표", medium.label()));
                let feed = self.engine.studio.snapshot.read().unwrap();
                if let Some(error) = &feed.error {
                    ui.colored_label(Studio::get(ui).warning, error);
                }
                let items = feed.effective(&self.config);
                if items.is_empty() {
                    ui.add_space(4.0);
                    ui.colored_label(Studio::get(ui).muted, "표시할 편성이 없습니다.");
                }
                for (index, item) in items.iter().enumerate() {
                    if index > 0 {
                        ui.separator();
                    }
                    ui.horizontal(|ui| {
                        ui.add_sized(
                            [190.0, 26.0],
                            egui::Label::new(
                                RichText::new(format!(
                                    "{}   {} – {}",
                                    item.first_date.format("%m/%d"),
                                    item.start.format("%H:%M:%S"),
                                    item.end.format("%H:%M:%S")
                                ))
                                .color(Studio::get(ui).muted),
                            ),
                        );
                        ui.strong(&item.title);
                        if let Some(now) = now
                            && let Some(time) = item.on_date(item.first_date)
                            && time.start <= now
                            && now < time.end
                        {
                            ui.colored_label(Studio::get(ui).primary, "방송 시간");
                        }
                    });
                }
            });
            return;
        }
        ui.columns(2, |columns| {
            card(&columns[0]).show(&mut columns[0], |ui| {
                ui.horizontal(|ui| {
                    ui.heading("예약 목록");
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui.button("새 예약").clicked() {
                            self.message = None;
                            self.draft = Draft::new(self.local_zone, now);
                        }
                    });
                });
                if !self.encoder_ready {
                    ui.colored_label(Studio::get(ui).warning, "FFmpeg MP3 인코더를 확인하세요.");
                }
                ui.add_space(8.0);
                if self.config.schedules.is_empty() {
                    ui.label("등록한 예약이 없습니다.");
                }
                let mut edit = None;
                let mut toggle = None;
                for schedule in &self.config.schedules {
                    ui.push_id(schedule.id, |ui| {
                        ui.separator();
                        ui.horizontal(|ui| {
                            let mut enabled = schedule.enabled;
                            if ui
                                .checkbox(&mut enabled, "")
                                .on_hover_text("예약 켜기 / 끄기")
                                .changed()
                            {
                                toggle = Some((schedule.id, enabled));
                            }
                            ui.vertical(|ui| {
                                ui.strong(&schedule.title);
                                let days: Vec<_> = DAY_LABELS
                                    .iter()
                                    .zip(schedule.days)
                                    .filter_map(|(label, selected)| selected.then_some(*label))
                                    .collect();
                                let repeat = if schedule.repeat == Repeat::Once {
                                    format!("한 번 · {}", schedule.first_date)
                                } else {
                                    format!("{} · {}", schedule.repeat.label(), days.join(" "))
                                };
                                ui.label(
                                    RichText::new(format!(
                                        "{} · {}–{}",
                                        repeat,
                                        schedule.start.format("%H:%M:%S"),
                                        schedule.end.format("%H:%M:%S"),
                                    ))
                                    .color(Studio::get(ui).muted),
                                );
                            });
                            ui.with_layout(
                                egui::Layout::right_to_left(egui::Align::Center),
                                |ui| {
                                    if ui.button("수정").clicked() {
                                        edit = Some(Draft::from_schedule(schedule));
                                    }
                                },
                            );
                        });
                        if let Some(active) = self.active.get(&schedule.id) {
                            let activity = if now.is_some_and(|now| now < active.start) {
                                "녹음 준비 중"
                            } else {
                                "녹음 중"
                            };
                            ui.colored_label(Studio::get(ui).warning, activity);
                        } else if schedule.enabled
                            && let Some(now) = now
                        {
                            let next = schedule.next(now).map_or_else(
                                || "예정된 녹음 없음".into(),
                                |item| {
                                    format!(
                                        "다음 · {} {}",
                                        item.start
                                            .with_timezone(&schedule.timezone)
                                            .format("%m/%d %H:%M:%S"),
                                        schedule.timezone
                                    )
                                },
                            );
                            ui.label(RichText::new(next).color(Studio::get(ui).primary));
                        }
                    });
                }
                if let Some(draft) = edit {
                    self.message = None;
                    self.draft = draft;
                }
                if let Some((id, enabled)) = toggle {
                    let mut next = self.config.clone();
                    if let Some(schedule) =
                        next.schedules.iter_mut().find(|schedule| schedule.id == id)
                    {
                        schedule.enabled = enabled;
                        let result = self.commit(next);
                        self.report(
                            result,
                            if enabled {
                                "예약을 켰습니다."
                            } else {
                                "예약을 껐습니다."
                            },
                        );
                    }
                }
            });
            card(&columns[1]).show(&mut columns[1], |ui| self.form(ui, now));
        });
    }

    fn form(&mut self, ui: &mut egui::Ui, now: Option<DateTime<Utc>>) {
        ui.heading(if self.draft.id.is_some() {
            "예약 수정"
        } else {
            "새 예약"
        });
        ui.add_space(6.0);
        egui::Grid::new("schedule fields")
            .num_columns(2)
            .spacing([12.0, 8.0])
            .show(ui, |ui| {
                field(ui, "방송 이름", &mut self.draft.title, "예: 아침 방송");
                field(ui, "시간대", &mut self.draft.zone, "Asia/Seoul");
                if field(
                    ui,
                    if self.draft.repeat == Repeat::Once {
                        "날짜"
                    } else {
                        "기준 날짜"
                    },
                    &mut self.draft.date,
                    "YYYY-MM-DD",
                )
                .changed()
                {
                    self.draft.auto_date = false;
                }
                field(ui, "시작 시각", &mut self.draft.start, "HH:MM:SS");
                field(ui, "종료 시각", &mut self.draft.end, "HH:MM:SS");
                ui.label("반복");
                egui::ComboBox::from_id_salt("repeat")
                    .selected_text(self.draft.repeat.label())
                    .show_ui(ui, |ui| {
                        for repeat in [Repeat::Once, Repeat::Weekly, Repeat::Biweekly] {
                            ui.selectable_value(&mut self.draft.repeat, repeat, repeat.label());
                        }
                    });
                ui.end_row();
            });
        if self.draft.repeat != Repeat::Once {
            ui.add_space(5.0);
            ui.horizontal_wrapped(|ui| {
                for (index, day) in WEEKDAYS.iter().enumerate() {
                    let mut selected = self.draft.days[index];
                    if ui
                        .toggle_value(&mut selected, DAY_LABELS[index])
                        .on_hover_text(day.to_string())
                        .changed()
                    {
                        self.draft.days[index] = selected;
                    }
                }
            });
            if self.draft.repeat == Repeat::Biweekly {
                ui.label(
                    RichText::new("기준 날짜가 속한 월요일부터 2주 간격으로 반복합니다.")
                        .color(Studio::get(ui).muted),
                );
            }
        }
        ui.add_space(9.0);
        ui.horizontal(|ui| {
            if ui.add(primary(ui, "예약 저장")).clicked() {
                let result = self.save_draft(now);
                self.report(result, "예약을 저장했습니다.");
            }
            if let Some(id) = self.draft.id
                && ui.button("선택 예약 삭제").clicked()
            {
                let mut next = self.config.clone();
                next.schedules.retain(|schedule| schedule.id != id);
                let result = self.commit(next);
                if result.is_ok() {
                    self.draft = Draft::new(self.local_zone, now);
                }
                self.report(result, "예약을 삭제했습니다.");
            }
        });
    }

    fn save_draft(&mut self, now: Option<DateTime<Utc>>) -> Result<()> {
        let schedule = self.draft.parse()?;
        if let Some(now) = now
            && schedule.enabled
            && schedule.repeat == Repeat::Once
        {
            ensure!(
                schedule.next(now).is_some(),
                "한 번만 녹음하는 예약은 아직 지나지 않은 시각을 입력하세요."
            );
        }
        let mut next = self.config.clone();
        if let Some(current) = next
            .schedules
            .iter_mut()
            .find(|current| current.id == schedule.id)
        {
            *current = schedule;
        } else {
            next.schedules.push(schedule);
        }
        self.commit(next)?;
        self.draft = Draft::new(self.local_zone, now);
        Ok(())
    }

    fn storage(&mut self, ui: &mut egui::Ui) {
        setting_row(ui, "저장 폴더", |ui| {
            if ui.button("폴더 지정").clicked() {
                let mut dialog = rfd::FileDialog::new();
                if self.config.output.exists() {
                    dialog = dialog.set_directory(&self.config.output);
                }
                if let Some(folder) = dialog.pick_folder() {
                    let mut next = self.config.clone();
                    next.output = folder;
                    let result = self.commit(next);
                    if result.is_ok() {
                        self.refresh_archive();
                    }
                    self.report(result, "저장 폴더를 변경했습니다.");
                }
            }
            if ui.button("열기").clicked() {
                let result = fs::create_dir_all(&self.config.output).and_then(|()| {
                    Command::new("explorer.exe")
                        .arg(&self.config.output)
                        .spawn()
                });
                if let Err(error) = result {
                    self.message = Some((error.to_string(), true));
                }
            }
            let path_text = self.config.output.display().to_string();
            ui.add(
                egui::Label::new(RichText::new(&path_text).color(Studio::get(ui).muted)).truncate(),
            )
            .on_hover_text(path_text);
        });
    }

    fn theme_settings(&mut self, ui: &mut egui::Ui) {
        let mut dark = ui.visuals().dark_mode;
        setting_row(ui, "테마", |ui| {
            ui.selectable_value(&mut dark, false, "라이트");
            ui.selectable_value(&mut dark, true, "다크");
        });
        if dark != ui.visuals().dark_mode {
            let mut next = self.config.clone();
            next.owl = dark;
            match self.commit(next) {
                Ok(()) => Studio::apply(ui.ctx(), dark),
                Err(err) => self.message = Some((format!("{err:#}"), true)),
            }
        }
    }

    fn version_row(&mut self, ui: &mut egui::Ui) {
        setting_row(ui, "버전", |ui| {
            ui.label(
                RichText::new(format!("v{}", updater::CURRENT_VERSION))
                    .color(Studio::get(ui).muted),
            );
            match &self.update_status {
                UpdateStatus::Checking => {
                    ui.spinner();
                    ui.label(RichText::new("업데이트 확인 중...").color(Studio::get(ui).muted));
                }
                UpdateStatus::UpToDate => {
                    ui.label(RichText::new("최신 버전").color(Studio::get(ui).muted));
                }
                UpdateStatus::ReadyToRestart { version, .. } => {
                    ui.colored_label(
                        Studio::get(ui).primary,
                        format!("{version} 업데이트 준비 완료"),
                    );
                }
                UpdateStatus::Failed(err) => {
                    ui.colored_label(Studio::get(ui).warning, err);
                }
                UpdateStatus::Idle => {}
            }
            if self.preview.is_none()
                && !matches!(
                    self.update_status,
                    UpdateStatus::Checking | UpdateStatus::ReadyToRestart { .. }
                )
                && ui.button("업데이트 확인").clicked()
            {
                self.start_update_check();
            }
        });
    }

    fn start_update_check(&mut self) {
        if self.update_job.is_some() {
            return;
        }
        self.update_status = UpdateStatus::Checking;
        self.update_job = Some(updater::check_in_background());
    }

    fn trimming(&mut self, ui: &mut egui::Ui) {
        let mut pick = None;
        card(ui).show(ui, |ui| {
            ui.horizontal_wrapped(|ui| {
                ui.heading("파형 편집");
                if ui
                    .toggle_value(&mut self.archive_open, "지난 녹음")
                    .clicked()
                    && self.archive_open
                {
                    self.refresh_archive();
                }
                if ui
                    .add_enabled(self.edit_job.is_none(), egui::Button::new("다른 파일 열기"))
                    .clicked()
                    && let Some(file) = rfd::FileDialog::new()
                        .add_filter("오디오 파일", &["mp3", "wav"])
                        .set_directory(&self.config.output)
                        .pick_file()
                {
                    pick = Some(file);
                }
                if self.edit_job.is_some() {
                    ui.spinner();
                    ui.label("오디오 처리 중");
                }
            });
            if self.archive_open || self.editor.is_none() {
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    ui.add(
                        egui::TextEdit::singleline(&mut self.archive_query)
                            .hint_text("방송 이름 · 날짜 검색")
                            .desired_width((ui.available_width() - 104.0).max(140.0)),
                    );
                    if ui.button("새로고침").clicked() {
                        self.refresh_archive();
                    }
                });
                ui.add_space(4.0);
                let query = self.archive_query.trim().to_lowercase();
                let filtered: Vec<_> = self
                    .archive
                    .iter()
                    .filter(|entry| {
                        query.is_empty()
                            || entry.name.to_lowercase().contains(&query)
                            || entry.date_label.to_lowercase().contains(&query)
                    })
                    .collect();
                egui::ScrollArea::vertical()
                    .id_salt("archive_browser")
                    .max_height(if self.editor.is_some() { 160.0 } else { 320.0 })
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        if self.archive.is_empty() {
                            ui.colored_label(Studio::get(ui).muted, "저장된 녹음 파일이 없습니다.");
                        } else if filtered.is_empty() {
                            ui.colored_label(Studio::get(ui).muted, "일치하는 녹음이 없습니다.");
                        }
                        for (index, entry) in filtered.iter().enumerate() {
                            if index > 0 {
                                ui.separator();
                            }
                            let label = format!(
                                "{}      {}     ·     열기  ›",
                                entry.date_label, entry.name
                            );
                            if ui
                                .add_enabled(
                                    self.edit_job.is_none(),
                                    egui::Button::new(RichText::new(label).color(Studio::get(ui).ink))
                                        .min_size(Vec2::new(ui.available_width(), 30.0))
                                        .frame(false),
                                )
                                .on_hover_text(entry.path.display().to_string())
                                .clicked()
                            {
                                pick = Some(entry.path.clone());
                            }
                        }
                    });
                if self.editor.is_some() {
                    ui.separator();
                }
            }
            let Some(editor) = &mut self.editor else {
                return;
            };
            ui.add(
                egui::Label::new(
                    RichText::new(
                        editor
                            .path
                            .file_name()
                            .unwrap_or_default()
                            .to_string_lossy(),
                    )
                    .color(Studio::get(ui).muted),
                )
                .truncate(),
            )
            .on_hover_text(editor.path.display().to_string());
            ui.add_space(4.0);
            ui.add_enabled_ui(self.edit_job.is_none(), |ui| editor.show(ui));
            ui.add_space(10.0);
            let mut export = false;
            ui.horizontal_wrapped(|ui| {
                let (start, end) = editor.selection();
                let valid = self.edit_job.is_none() && end > start;
                ui.label("파일 이름");
                ui.add_enabled(
                    self.edit_job.is_none(),
                    egui::TextEdit::singleline(&mut self.export_name)
                        .hint_text("내보낼 파일 이름")
                        .desired_width(240.0),
                );
                if ui
                    .add_enabled(valid, primary(ui, "MP3 내보내기"))
                    .clicked()
                {
                    export = true;
                }
            });
            if export {
                editor.stop();
                let base = sanitize_filename(&self.export_name);
                let stem = if base.is_empty() {
                    default_export_name(&editor.path)
                } else {
                    base
                };
                let default_name = format!("{stem}.mp3");
                let dialog = rfd::FileDialog::new()
                    .set_file_name(default_name)
                    .add_filter("MP3", &["mp3"]);
                let dialog = if let Some(parent) = editor.path.parent() {
                    dialog.set_directory(parent)
                } else {
                    dialog
                };
                if let Some(target) = dialog.save_file() {
                    let target = ensure_mp3_extension(target);
                    let source = editor.path.clone();
                    let (first, last) = editor.selection();
                    self.edit_job = Some(job(move || {
                        trim::export(&source, &target, first, last)?;
                        Ok(EditResult::Exported(target))
                    }));
                    self.message = None;
                }
            }
        });
        if let Some(path) = pick {
            self.load(path);
        }
    }

    fn refresh_archive(&mut self) {
        self.archive = scan_archive(&self.config.output, self.display_zone());
    }

    fn load(&mut self, path: PathBuf) {
        self.settings_open = false;
        self.editor_open = true;
        self.archive_open = false;
        self.editor = None;
        self.export_name = default_export_name(&path);
        self.message = None;
        let gate = self.engine.recording.clone();
        self.edit_job = Some(job(move || {
            let waveform = trim::waveform(&path)?;
            Ok(EditResult::Loaded(Box::new(Editor::new(
                path, waveform, gate,
            ))))
        }));
    }

    fn poll(&mut self) {
        while let Ok(event) = self.engine.events.try_recv() {
            let notice = match event {
                Event::Armed {
                    id,
                    title,
                    start,
                    end,
                    peak,
                } => {
                    self.active.insert(
                        id,
                        Active {
                            title,
                            start,
                            end,
                            peak,
                        },
                    );
                    continue;
                }
                Event::Finished { id, title, result } => {
                    let start = self.active.remove(&id).map(|active| active.start);
                    match result {
                        Ok(Some(saved)) => Notice {
                            start,
                            id: Some(id),
                            text: saved.warning.clone().map_or_else(
                                || format!("{title} · MP3 보관 완료"),
                                |warning| format!("{title} · {warning}"),
                            ),
                            warning: saved.warning.is_some(),
                            file: Some(saved.path),
                        },
                        Ok(None) => continue,
                        Err(error) => Notice {
                            start,
                            id: Some(id),
                            text: format!("{title} · 녹음 실패 · {error:#}"),
                            warning: true,
                            file: None,
                        },
                    }
                }
                Event::Skipped { id, title, start } => Notice {
                    start: Some(start),
                    id: Some(id),
                    text: format!("{title} · 시작 시각을 지나 예약을 건너뛰었습니다."),
                    warning: true,
                    file: None,
                },
            };
            self.events.push_front(notice);
            self.events.truncate(100);
            if let Err(error) = self.store.save_history(&self.events) {
                self.message = Some((format!("녹음 내역 저장 실패 · {error:#}"), true));
            }
        }
        if let Some(job) = &self.update_job {
            let completed = match job.try_recv() {
                Ok(status) => Some(status),
                Err(mpsc::TryRecvError::Empty) => None,
                Err(mpsc::TryRecvError::Disconnected) => {
                    Some(UpdateStatus::Failed("업데이트 확인이 중단되었습니다.".into()))
                }
            };
            if let Some(status) = completed {
                self.update_job = None;
                self.update_status = status;
            }
        }
        if let Some(job) = &self.auth_job {
            let completed = match job.try_recv() {
                Ok(result) => Some(result),
                Err(mpsc::TryRecvError::Empty) => None,
                Err(mpsc::TryRecvError::Disconnected) => {
                    Some(Err(anyhow::anyhow!("로그인 작업이 중단되었습니다.")))
                }
            };
            if let Some(result) = completed {
                self.auth_job = None;
                match result {
                    Ok(email) => {
                        self.message = Some((format!("로그인 완료 · {email}"), false));
                        if self.config.medium.is_some() {
                            self.engine.studio.fetch(self.config.medium);
                        }
                    }
                    Err(error) => self.message = Some((format!("{error:#}"), true)),
                }
            }
        }
        if let Some(job) = &self.edit_job {
            let completed = match job.try_recv() {
                Ok(result) => Some(result),
                Err(mpsc::TryRecvError::Empty) => None,
                Err(mpsc::TryRecvError::Disconnected) => {
                    Some(Err(anyhow::anyhow!("오디오 작업이 중단되었습니다.")))
                }
            };
            if let Some(result) = completed {
                self.edit_job = None;
                match result {
                    Ok(EditResult::Loaded(editor)) => {
                        self.export_name = default_export_name(&editor.path);
                        self.editor = Some(*editor);
                    }
                    Ok(EditResult::Exported(path)) => {
                        self.message = Some((format!("저장 완료 · {}", path.display()), false))
                    }
                    Err(error) => self.message = Some((format!("{error:#}"), true)),
                }
            }
        }
    }

    fn commit(&mut self, next: Config) -> Result<()> {
        self.store.save(&next)?;
        if self.config.device_id != next.device_id {
            self.monitor.select(next.device_id.clone());
        }
        self.engine.replace(&next);
        self.config = next;
        Ok(())
    }

    fn report(&mut self, result: Result<()>, success: &str) {
        self.message = Some(match result {
            Ok(()) => (success.to_owned(), false),
            Err(error) => (format!("{error:#}"), true),
        });
    }
}

fn scan_archive(root: &Path, zone: Tz) -> Vec<ArchiveEntry> {
    let mut entries = Vec::new();
    collect_archive(root, zone, 0, &mut entries);
    entries.sort_by(|a, b| b.modified.cmp(&a.modified).then_with(|| b.name.cmp(&a.name)));
    entries
}

fn collect_archive(dir: &Path, zone: Tz, depth: usize, out: &mut Vec<ArchiveEntry>) {
    if depth > 3 {
        return;
    }
    let Ok(read) = fs::read_dir(dir) else {
        return;
    };
    for item in read.flatten() {
        let path = item.path();
        let Ok(meta) = item.metadata() else {
            continue;
        };
        if meta.is_dir() {
            collect_archive(&path, zone, depth + 1, out);
        } else if meta.is_file()
            && path.extension().is_some_and(|ext| {
                ext.eq_ignore_ascii_case("mp3") || ext.eq_ignore_ascii_case("wav")
            })
        {
            let modified = meta.modified().unwrap_or(SystemTime::UNIX_EPOCH);
            let date_label = DateTime::<Utc>::from(modified)
                .with_timezone(&zone)
                .format("%Y-%m-%d %H:%M")
                .to_string();
            let name = path
                .file_stem()
                .unwrap_or_default()
                .to_string_lossy()
                .into_owned();
            out.push(ArchiveEntry {
                path,
                name,
                date_label,
                modified,
            });
        }
    }
}

fn default_export_name(path: &Path) -> String {
    let stem = path
        .file_stem()
        .unwrap_or_default()
        .to_string_lossy()
        .trim()
        .to_owned();
    if stem.is_empty() {
        "편집본".to_owned()
    } else {
        format!("{stem}_편집")
    }
}

fn sanitize_filename(input: &str) -> String {
    let trimmed = input.trim();
    let without_ext = if trimmed.len() >= 4 && trimmed[trimmed.len() - 4..].eq_ignore_ascii_case(".mp3") {
        &trimmed[..trimmed.len() - 4]
    } else {
        trimmed
    };
    without_ext
        .chars()
        .map(|c| {
            if c.is_control() || "<>:\"/\\|?*".contains(c) {
                '_'
            } else {
                c
            }
        })
        .collect::<String>()
        .trim_matches(['.', ' '])
        .to_owned()
}

fn ensure_mp3_extension(path: PathBuf) -> PathBuf {
    if path
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("mp3"))
    {
        path
    } else {
        let mut os = path.into_os_string();
        os.push(".mp3");
        PathBuf::from(os)
    }
}

fn job(
    task: impl FnOnce() -> Result<EditResult> + Send + 'static,
) -> mpsc::Receiver<Result<EditResult>> {
    let (send, result) = mpsc::channel();
    thread::spawn(move || {
        let _ = send.send(task());
    });
    result
}

fn field(ui: &mut egui::Ui, label: &str, value: &mut String, hint: &str) -> egui::Response {
    ui.label(label);
    let response = ui.add(
        egui::TextEdit::singleline(value)
            .hint_text(hint)
            .desired_width(192.0),
    );
    ui.end_row();
    response
}

fn meter(ui: &mut egui::Ui, peak: f32) {
    let db = 20.0 * peak.log10();
    let fraction = ((db + 60.0) / 60.0).clamp(0.0, 1.0);
    let (rect, _) = ui.allocate_exact_size(
        Vec2::new((ui.available_width() - 100.0).max(48.0), 13.0),
        egui::Sense::hover(),
    );
    let count = (rect.width() / 8.0).floor().max(1.0) as usize;
    let step = rect.width() / count as f32;
    for index in 0..count {
        let value = index as f32 / count as f32;
        let color = if value >= fraction {
            Studio::get(ui).border
        } else if value >= 0.95 {
            Studio::get(ui).danger
        } else if value >= 0.8 {
            Studio::get(ui).warning
        } else {
            Studio::get(ui).primary
        };
        let pos = rect.min + Vec2::new(index as f32 * step, 0.0);
        ui.painter().rect_filled(
            egui::Rect::from_min_size(pos, Vec2::new(step - 2.0, rect.height())),
            1.0,
            color,
        );
    }
    ui.label(if peak > 0.001 {
        format!("{db:.1} dBFS")
    } else {
        "–∞ dBFS".to_owned()
    });
}

fn setting_row(ui: &mut egui::Ui, label: &str, add_contents: impl FnOnce(&mut egui::Ui)) {
    ui.horizontal(|ui| {
        ui.add_sized(
            [88.0, 26.0],
            egui::Label::new(RichText::new(label).strong()),
        );
        ui.horizontal_wrapped(add_contents);
    });
}

fn card(ui: &egui::Ui) -> Frame {
    Frame::new()
        .fill(Studio::get(ui).panel)
        .stroke(Stroke::new(1.0_f32, Studio::get(ui).border))
        .corner_radius(12)
        .inner_margin(egui::Margin::same(15))
}

fn refresh_icon_button(ui: &mut egui::Ui, enabled: bool) -> egui::Response {
    let sense = if enabled {
        egui::Sense::click()
    } else {
        egui::Sense::hover()
    };
    let (rect, response) = ui.allocate_exact_size(Vec2::splat(28.0), sense);
    let visuals = if enabled {
        ui.style().interact(&response)
    } else {
        &ui.style().visuals.widgets.noninteractive
    };
    let painter = ui.painter();
    painter.rect(
        rect,
        6.0,
        visuals.bg_fill,
        visuals.bg_stroke,
        egui::StrokeKind::Inside,
    );
    let center = rect.center();
    let radius = 6.2_f32;
    let color = if enabled {
        Studio::get(ui).ink
    } else {
        Studio::get(ui).muted
    };
    let stroke = Stroke::new(1.6_f32, color);
    let steps = 18;
    let start = -std::f32::consts::FRAC_PI_4;
    let sweep = std::f32::consts::TAU * 0.78;
    let points: Vec<egui::Pos2> = (0..=steps)
        .map(|i| {
            let angle = start + sweep * (i as f32 / steps as f32);
            center + Vec2::new(angle.cos() * radius, angle.sin() * radius)
        })
        .collect();
    painter.add(egui::Shape::line(points, stroke));
    let tip = center + Vec2::new(start.cos() * radius, start.sin() * radius);
    painter.line_segment([tip, tip + Vec2::new(-4.5, -0.5)], stroke);
    painter.line_segment([tip, tip + Vec2::new(0.5, -4.5)], stroke);
    response
}

fn primary<'a>(ui: &egui::Ui, label: &'a str) -> egui::Button<'a> {
    let t = Studio::get(ui);
    egui::Button::new(RichText::new(label).strong().color(t.on_solid)).fill(t.primary)
}

fn configure(ctx: &egui::Context) {
    Studio::apply(ctx, false);
    ctx.all_styles_mut(|style| {
        style.spacing.item_spacing = Vec2::new(9.0, 8.0);
        style.spacing.button_padding = Vec2::new(9.0, 4.0);
        style
            .text_styles
            .insert(egui::TextStyle::Body, egui::FontId::proportional(14.0));
        style
            .text_styles
            .insert(egui::TextStyle::Button, egui::FontId::proportional(14.0));
        style
            .text_styles
            .insert(egui::TextStyle::Heading, egui::FontId::proportional(20.0));
    });
    let windows = std::env::var_os("WINDIR").unwrap_or_else(|| "C:\\Windows".into());
    let font = Path::new(&windows).join("Fonts").join("malgun.ttf");
    if let Ok(bytes) = fs::read(font) {
        let mut fonts = FontDefinitions::default();
        let name = "malgun".to_owned();
        fonts
            .font_data
            .insert(name.clone(), FontData::from_owned(bytes).into());
        for family in [FontFamily::Proportional, FontFamily::Monospace] {
            fonts.families.entry(family).or_default().push(name.clone());
        }
        ctx.set_fonts(fonts);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn render(
        state: &mut State,
        ctx: &egui::Context,
        input: Vec<egui::Event>,
    ) -> Vec<(String, egui::Pos2)> {
        render_at(state, ctx, None, input)
    }

    fn render_at(
        state: &mut State,
        ctx: &egui::Context,
        time: Option<f64>,
        input: Vec<egui::Event>,
    ) -> Vec<(String, egui::Pos2)> {
        let raw = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                Vec2::new(940.0, 700.0),
            )),
            time,
            events: input,
            ..Default::default()
        };
        let frame = ctx.run(raw, |ctx| state.show(ctx));
        frame
            .shapes
            .into_iter()
            .filter_map(|shape| {
                if let egui::Shape::Text(text) = shape.shape {
                    Some((
                        text.galley.job.text.clone(),
                        text.visual_bounding_rect().center(),
                    ))
                } else {
                    None
                }
            })
            .collect()
    }

    fn click(state: &mut State, ctx: &egui::Context, label: &str) {
        let frame = render(state, ctx, vec![]);
        let pos = frame
            .iter()
            .find(|(text, _)| text.contains(label))
            .unwrap_or_else(|| panic!("missing {label} in {frame:?}"))
            .1;
        for pressed in [true, false] {
            render(
                state,
                ctx,
                vec![
                    egui::Event::PointerMoved(pos),
                    egui::Event::PointerButton {
                        pos,
                        button: egui::PointerButton::Primary,
                        pressed,
                        modifiers: egui::Modifiers::NONE,
                    },
                ],
            );
        }
    }

    #[test]
    fn preview_uses_temporary_settings_and_the_silent_edit_fixture() -> Result<()> {
        let mut state = State::open(true)?;
        let dir = state.preview.as_ref().unwrap().path().to_owned();
        assert_eq!(state.store.directory, dir);
        assert!(state.config.output.starts_with(&dir));
        let fixture = state
            .events
            .front()
            .and_then(|row| row.file.as_ref())
            .unwrap();
        assert!(fixture.starts_with(&dir));
        let reader = hound::WavReader::open(fixture)?;
        assert_eq!(reader.duration(), 10 * reader.spec().sample_rate);
        drop(reader);
        let ctx = egui::Context::default();
        configure(&ctx);
        render(&mut state, &ctx, vec![]);
        click(&mut state, &ctx, "내일");
        assert_eq!(state.preview_day, 1);
        click(&mut state, &ctx, "녹음 중 화면 보기");
        assert!(state.preview_live);
        assert!(state.config.schedules.is_empty());
        assert!(!state.config.output.exists());
        Ok(())
    }

    #[test]
    fn dashboard_opens_settings_and_completed_files_only_on_click() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let (store, config) = Store::open_in(dir.path().to_owned())?;
        assert!(config.schedules.is_empty());
        let archive = dir.path().join("fixture.wav");
        let mut writer = hound::WavWriter::create(
            &archive,
            hound::WavSpec {
                channels: 2,
                sample_rate: 48_000,
                bits_per_sample: 16,
                sample_format: hound::SampleFormat::Int,
            },
        )?;
        for _ in 0..96 {
            writer.write_sample(0_i16)?;
        }
        writer.finalize()?;
        let notices = VecDeque::from([Notice {
            start: Some(Utc::now()),
            id: Some(Uuid::nil()),
            text: "완료방송".into(),
            warning: false,
            file: Some(archive.clone()),
        }]);
        store.save_history(&notices)?;
        let mut state = State::from_config(store, config, None)?;
        let ctx = egui::Context::default();
        configure(&ctx);
        render(&mut state, &ctx, vec![]);
        let initial = render(&mut state, &ctx, vec![]);
        assert!(
            initial
                .iter()
                .any(|(text, _)| text.contains("오늘의 녹음 예약"))
        );
        assert!(initial.iter().any(|(text, _)| text.contains("입력 레벨")));
        assert!(!initial.iter().any(|(text, _)| text.contains("방송 이름")));
        // Exercise the running UI state independently of WASAPI and the scheduler.
        state.active.insert(
            Uuid::nil(),
            Active {
                title: "진행방송".into(),
                start: "2020-01-01T00:00:00Z".parse()?,
                end: "2099-01-01T01:00:00Z".parse()?,
                peak: Arc::default(),
            },
        );
        let live = render(&mut state, &ctx, vec![]);
        for name in ["진행방송", "녹음 중", "녹음 레벨"] {
            assert!(live.iter().any(|(text, _)| text.contains(name)));
        }
        state.active.clear();
        click(&mut state, &ctx, "설정");
        assert!(state.settings_open);
        let form = render_at(&mut state, &ctx, Some(1.0), vec![]);
        assert!(form.iter().any(|(text, _)| text.contains("녹음 장치")));
        assert!(form.iter().any(|(text, _)| text.contains("방송 이름")));
        assert!(form.iter().any(|(text, _)| text.contains("라이트")));
        assert!(form.iter().any(|(text, _)| text.contains("다크")));
        assert!(
            form.iter()
                .any(|(text, _)| text.contains(&format!("v{}", updater::CURRENT_VERSION)))
        );
        assert!(!form.iter().any(|(text, _)| text.contains("오늘의 녹음 예약")));
        state.settings_open = false;
        render_at(&mut state, &ctx, Some(2.0), vec![]);
        click(&mut state, &ctx, "완료방송");
        assert!(state.editor_open);
        for _ in 0..100 {
            state.poll();
            if state.edit_job.is_none() {
                break;
            }
            thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(
            state.editor.as_ref().map(|editor| &editor.path),
            Some(&archive)
        );
        let edited = render(&mut state, &ctx, vec![]);
        assert!(edited.iter().any(|(text, _)| text.contains("MP3 내보내기")));
        assert!(!edited.iter().any(|(text, _)| text.contains("WAV 저장")));
        Ok(())
    }

    #[test]
    fn fox_and_owl_themes_keep_identical_button_and_text_sizing() {
        let ctx = egui::Context::default();
        configure(&ctx);
        let fox = ctx.style();
        Studio::apply(&ctx, true);
        let owl = ctx.style();
        assert_eq!(fox.spacing.button_padding, owl.spacing.button_padding);
        assert_eq!(fox.spacing.item_spacing, owl.spacing.item_spacing);
        assert_eq!(fox.text_styles, owl.text_styles);
    }

    #[test]
    fn past_recordings_can_be_discovered_opened_and_renamed_for_export() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let (store, mut config) = Store::open_in(dir.path().to_owned())?;
        let output = dir.path().join("recordings");
        let show_dir = output.join("00000000000000000000000000000001 - 아침방송");
        fs::create_dir_all(&show_dir)?;
        let past = show_dir.join("2026122008_아침방송.wav");
        let mut writer = hound::WavWriter::create(
            &past,
            hound::WavSpec {
                channels: 2,
                sample_rate: 48_000,
                bits_per_sample: 16,
                sample_format: hound::SampleFormat::Int,
            },
        )?;
        for _ in 0..96 {
            writer.write_sample(0_i16)?;
        }
        writer.finalize()?;
        fs::write(show_dir.join("incomplete.mp3.part"), b"partial")?;
        config.output = output;

        let found = scan_archive(&config.output, chrono_tz::Asia::Seoul);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].name, "2026122008_아침방송");
        assert_eq!(found[0].path, past);

        assert_eq!(default_export_name(&past), "2026122008_아침방송_편집");
        assert_eq!(sanitize_filename("  홍길동:인터뷰.MP3 "), "홍길동_인터뷰");
        assert_eq!(
            ensure_mp3_extension(PathBuf::from("12.24_홍길동")),
            PathBuf::from("12.24_홍길동.mp3")
        );
        assert_eq!(
            ensure_mp3_extension(PathBuf::from("홍길동.mp3")),
            PathBuf::from("홍길동.mp3")
        );

        let mut state = State::from_config(store, config, None)?;
        let ctx = egui::Context::default();
        configure(&ctx);
        render(&mut state, &ctx, vec![]);
        click(&mut state, &ctx, "지난 녹음");
        assert!(state.editor_open);
        assert!(state.archive_open);
        let browser = render(&mut state, &ctx, vec![]);
        assert!(
            browser
                .iter()
                .any(|(text, _)| text.contains("2026122008_아침방송"))
        );
        click(&mut state, &ctx, "2026122008_아침방송");
        for _ in 0..100 {
            state.poll();
            if state.edit_job.is_none() {
                break;
            }
            thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(
            state.editor.as_ref().map(|editor| &editor.path),
            Some(&past)
        );
        assert_eq!(state.export_name, "2026122008_아침방송_편집");
        Ok(())
    }
}
