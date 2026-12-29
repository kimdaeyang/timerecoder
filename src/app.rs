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

use crate::{deck, editor::Editor, theme::Studio};
struct Active {
    title: String,
    start: DateTime<Utc>,
    end: DateTime<Utc>,
    peak: Arc<audio::Peak>,
}

pub struct RecorderApp {
    tray: Option<crate::tray::Tray>,
    state: Result<State>,
}

struct State {
    preview: Option<tempfile::TempDir>,
    preview_day: i64,
    preview_live: bool,
    encoder_ready: bool,
    encoder_download: EncoderDownload,
    encoder_job: Option<mpsc::Receiver<Result<PathBuf>>>,
    store: Store,
    config: Config,
    engine: Engine,
    local_zone: Tz,
    startup: Option<Result<bool, String>>,
    settings_open: bool,
    schedule_open: bool,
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
    cassette: Option<egui::TextureHandle>,
    metal: Option<egui::TextureHandle>,
    initial_fit: bool,
    home_needed_height: f32,
    editor_needed_height: f32,
    settings_needed_height: f32,
}

enum EncoderDownload {
    Idle,
    Downloading,
    Failed(String),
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
    #[serde(default)]
    from_schedule: bool,
}

impl Notice {
    fn is_from_schedule(&self) -> bool {
        self.from_schedule || self.id.is_some_and(|id| id.get_version_num() == 5)
    }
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
        let mut state = state;
        let mut tray = None;
        if !preview && let Ok(app) = &mut state {
            match crate::tray::Tray::new(context) {
                Ok(icon) => tray = Some(icon),
                Err(error) => {
                    app.message = Some((
                        format!("트레이 아이콘 생성 실패 · 닫으면 앱이 종료됩니다. {error}"),
                        true,
                    ))
                }
            }
        }
        Self { state, tray }
    }
}

impl eframe::App for RecorderApp {
    fn update(&mut self, ctx: &egui::Context, _: &mut eframe::Frame) {
        match &mut self.state {
            Ok(state) => {
                if !state.restarting
                    && let Some(tray) = &mut self.tray
                    && tray.update(ctx)
                {
                    state.poll();
                    ctx.request_repaint_after(Duration::from_secs(1));
                    return;
                }
                state.show(ctx);
            }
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
                from_schedule: false,
            });
        }
        Ok(Self {
            preview,
            preview_day: 0,
            preview_live: false,
            encoder_ready: audio::encoder_available(),
            encoder_download: EncoderDownload::Idle,
            encoder_job: None,
            store,
            config,
            engine,
            local_zone,
            startup: None,
            settings_open: false,
            schedule_open: false,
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
            cassette: None,
            metal: None,
            initial_fit: true,
            home_needed_height: 0.0,
            editor_needed_height: 0.0,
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
                    .fill(studio.canvas)
                    .stroke(Stroke::new(1.0_f32, studio.border))
                    .inner_margin(egui::Margin::symmetric(20, 12)),
            )
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    let brand = ui.horizontal(|ui| {
                        ui.image((logo_id, Vec2::splat(34.0)));
                        ui.label(
                            RichText::new("녹음 톡")
                                .font(egui::FontId::new(25.0, FontFamily::Name("brand".into())))
                                .color(studio.ink),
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
                        self.close_editor();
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
                            self.close_editor();
                            self.settings_open = !self.settings_open;
                            self.startup = None;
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
        if (self.settings_open || self.editor_open)
            && !ctx.wants_keyboard_input()
            && ctx.input(|i| i.key_pressed(egui::Key::Escape))
        {
            self.settings_open = false;
            self.close_editor();
        }
        // The editor enters from below, settings from the right.
        const SLIDE_SECONDS: f32 = 0.4;
        let editor_slide = ctx.animate_bool_with_time(
            egui::Id::new("editor_slide"),
            self.editor_open,
            SLIDE_SECONDS,
        );
        let settings_slide = ctx.animate_bool_with_time(
            egui::Id::new("settings_slide"),
            self.settings_open,
            SLIDE_SECONDS,
        );
        let raw_slide = settings_slide - editor_slide;
        let slide = raw_slide * raw_slide.abs() * (3.0 - 2.0 * raw_slide.abs());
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
                if slide.abs() < 0.999 {
                    let home_rect = viewport.translate(Vec2::new(
                        -slide.max(0.0) * width,
                        slide.min(0.0) * viewport.height(),
                    ));
                    let clip = viewport.intersect(home_rect);
                    ui.scope_builder(egui::UiBuilder::new().max_rect(home_rect), |ui| {
                        ui.set_clip_rect(clip);
                        Frame::new()
                            .fill(studio.canvas)
                            .inner_margin(egui::Margin::symmetric(20, 18))
                            .show(ui, |ui| {
                                let content = ui.vertical(|ui| {
                                    if !self.settings_open && !self.editor_open {
                                        self.feedback(ui);
                                    }
                                    self.dashboard(ui, &status, display_now, now.is_some());
                                });
                                self.home_needed_height = content.response.rect.height();
                            });
                    });
                }
                if slide < -0.001 || self.editor_open {
                    let editor_rect =
                        viewport.translate(Vec2::new(0.0, (1.0 + slide) * viewport.height()));
                    ui.scope_builder(egui::UiBuilder::new().max_rect(editor_rect), |ui| {
                        ui.set_clip_rect(viewport.intersect(editor_rect));
                        Frame::new()
                            .fill(studio.canvas)
                            .inner_margin(egui::Margin::symmetric(20, 18))
                            .show(ui, |ui| {
                                let content = ui.vertical(|ui| {
                                    ui.set_width(ui.available_width());
                                    ui.horizontal(|ui| {
                                        ui.heading("녹음 파일 편집");
                                        ui.with_layout(
                                            egui::Layout::right_to_left(egui::Align::Center),
                                            |ui| {
                                                if ui.button("닫기").clicked() {
                                                    self.close_editor();
                                                }
                                                if self.editor.is_some()
                                                    && ui
                                                        .add_enabled(
                                                            self.edit_job.is_none(),
                                                            egui::Button::new("지난 녹음 목록"),
                                                        )
                                                        .clicked()
                                                {
                                                    self.return_to_archive();
                                                }
                                            },
                                        );
                                    });
                                    ui.add_space(10.0);
                                    if !self.editor_open {
                                        ui.disable();
                                    }
                                    self.feedback(ui);
                                    self.trimming(ui);
                                });
                                self.editor_needed_height = content.response.rect.height();
                            });
                    });
                    if slide > -0.999 {
                        ui.painter().hline(
                            viewport.x_range(),
                            editor_rect.top(),
                            Stroke::new(1.0_f32, studio.border),
                        );
                    }
                }
                if slide > 0.001 || self.settings_open {
                    let settings_rect = viewport.translate(Vec2::new((1.0 - slide) * width, 0.0));
                    let clip = viewport.intersect(settings_rect);
                    ui.scope_builder(egui::UiBuilder::new().max_rect(settings_rect), |ui| {
                        ui.set_clip_rect(clip);
                        Frame::new()
                            .fill(studio.canvas)
                            .inner_margin(egui::Margin::symmetric(20, 18))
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

        // Auto-fit window height to content (only when slide transition is settled, never mid-slide).
        let target_content = if self.settings_open && slide >= 0.999 {
            Some(self.settings_needed_height)
        } else if self.editor_open && slide <= -0.999 {
            Some(self.editor_needed_height)
        } else if !self.settings_open && !self.editor_open && slide.abs() <= 0.001 {
            Some(self.home_needed_height)
        } else {
            None
        };
        if let Some(content_h) = target_content
            && content_h > 0.0
        {
            let current = ctx.content_rect().size();
            let max_h = ctx
                .input(|i| i.viewport().monitor_size.map(|m| (m.y - 80.0).max(520.0)))
                .unwrap_or(960.0);
            let desired_h = (viewport_top + 60.0 + content_h).clamp(480.0, max_h);
            let initial_fit = std::mem::take(&mut self.initial_fit);
            if (desired_h - current.y).abs() > 4.0 {
                // Keep the startup center fixed when the dashboard first resizes.
                if initial_fit && let Some(outer) = ctx.input(|i| i.viewport().outer_rect) {
                    let offset = (current.y - desired_h) * 0.5;
                    ctx.send_viewport_cmd(egui::ViewportCommand::OuterPosition(
                        outer.min + Vec2::new(0.0, offset),
                    ));
                } else if let Some(outer) = ctx.input(|i| i.viewport().outer_rect)
                    && let Some(monitor) = ctx.input(|i| i.viewport().monitor_size)
                    && outer.min.y >= 0.0
                    && outer.min.y < monitor.y
                {
                    let chrome_h = (outer.height() - current.y).max(32.0);
                    let max_bottom = (monitor.y - 48.0).max(desired_h + chrome_h);
                    if outer.min.y + desired_h + chrome_h > max_bottom {
                        let new_y = (max_bottom - desired_h - chrome_h).max(16.0);
                        ctx.send_viewport_cmd(egui::ViewportCommand::OuterPosition(egui::pos2(
                            outer.min.x,
                            new_y,
                        )));
                    }
                }
                ctx.send_viewport_cmd(egui::ViewportCommand::InnerSize(Vec2::new(
                    current.x, desired_h,
                )));
            }
        }

        ctx.request_repaint_after(Duration::from_millis(50));
    }

    fn close_editor(&mut self) {
        if self.editor_open
            && let Some(editor) = &mut self.editor
        {
            editor.stop();
        }
        self.editor_open = false;
    }

    fn return_to_archive(&mut self) {
        if let Some(editor) = &mut self.editor {
            editor.stop();
        }
        self.editor = None;
        self.archive_open = true;
        self.refresh_archive();
        self.message = None;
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

    fn dashboard(&mut self, ui: &mut egui::Ui, status: &Status, now: DateTime<Utc>, synced: bool) {
        let zone = self.display_zone();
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
        let mut captured = [0.0_f32; 2];
        for job in self.active.values() {
            let value = job.peak.take();
            if now >= job.start && now < job.end {
                for (channel, peak) in captured.iter_mut().zip(value) {
                    *channel = channel.max(peak);
                }
            }
        }
        let label = if recording {
            "녹음 중"
        } else if !self.active.is_empty() {
            "녹음 준비 중"
        } else if !self.encoder_ready {
            if matches!(self.encoder_download, EncoderDownload::Downloading) {
                "인코더 다운로드 중"
            } else {
                "인코더 확인 필요"
            }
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
            [3.7_f32, 2.9].map(|rate| 0.045 + 0.6 * (time * rate).sin().powi(4))
        } else if recording {
            captured
        } else {
            incoming
        };
        let displayed_peak = std::array::from_fn(|channel| {
            let current = ui.ctx().animate_value_with_time(
                egui::Id::new(("meter decay", recording, channel)),
                level[channel],
                0.16,
            );
            level[channel].max(current)
        });

        let mut download_encoder = false;
        let studio = Studio::get(ui);
        let reel_angle = if recording {
            (ui.ctx().input(|i| i.time) as f32 * 1.45) % std::f32::consts::TAU
        } else {
            0.35
        };
        deck::deck_frame(studio)
            .corner_radius(10)
            .inner_margin(egui::Margin {
                bottom: 12,
                ..egui::Margin::symmetric(20, 18)
            })
            .show(ui, |ui| {
                deck::faceplate(ui, &mut self.metal);
                ui.set_width(ui.available_width());
                ui.allocate_ui_with_layout(
                    Vec2::new(ui.available_width(), 131.0),
                    egui::Layout::left_to_right(egui::Align::Center),
                    |ui| {
                        let tape = self
                            .cassette
                            .get_or_insert_with(|| deck::cassette_texture(ui.ctx()));
                        deck::cassette_window(ui, tape.id(), reel_angle, recording);
                        ui.add_space(18.0);
                        let time = if synced {
                            now.with_timezone(&zone).format("%H:%M:%S").to_string()
                        } else {
                            "—:—:—".into()
                        };
                        let height = ((ui.available_width() - 179.0) / 5.9).clamp(25.0, 46.0);
                        let clock_width = height * 5.89;
                        let print = egui::Color32::from_rgb(47, 44, 39);
                        let left = ui.cursor().left();
                        let mid = ui.max_rect().center().y;
                        let painter = ui.painter();
                        let caption = egui::FontId::monospace(11.0);
                        painter.text(
                            egui::pos2(left, mid - 53.0),
                            egui::Align2::LEFT_CENTER,
                            "BROADCAST TIMER",
                            caption.clone(),
                            print,
                        );
                        let right = left + clock_width;
                        for (i, color) in [
                            print,
                            egui::Color32::from_rgb(189, 58, 17),
                            egui::Color32::from_rgb(239, 111, 23),
                        ]
                        .into_iter()
                        .enumerate()
                        {
                            let x = right - 42.0 + i as f32 * 14.0;
                            painter.rect_filled(
                                egui::Rect::from_min_size(
                                    egui::pos2(x, mid - 56.0),
                                    Vec2::new(13.0, 6.0),
                                ),
                                0,
                                color,
                            );
                        }
                        let device = egui::Rect::from_min_size(
                            egui::pos2(left, mid + 40.0),
                            Vec2::new(clock_width, 24.0),
                        );
                        painter
                            .with_clip_rect(device.intersect(ui.clip_rect()))
                            .text(
                                device.left_center(),
                                egui::Align2::LEFT_CENTER,
                                &endpoint.selected,
                                egui::FontId::proportional(13.0),
                                print,
                            );
                        ui.interact(device, ui.id().with("audio_device"), egui::Sense::hover())
                            .on_hover_text(&endpoint.selected);
                        deck::vfd_display(ui, &time, height);
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            let meter_label = if self.preview.is_some() && recording {
                                "모의 레벨"
                            } else if recording {
                                "녹음 레벨"
                            } else {
                                "입력 레벨"
                            };
                            deck::led_vu_meter(ui, meter_label, displayed_peak);
                            ui.vertical_centered(|ui| {
                                ui.add_space(19.0);
                                match self.config.medium {
                                    Some(medium) => deck::deck_badge(ui, medium.label(), true),
                                    None => deck::deck_badge(ui, "직접 예약", false),
                                }
                                ui.add_space(10.0);
                                if deck::deck_refresh_button(ui, !status.syncing)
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
                    },
                );
                ui.spacing_mut().item_spacing.y = 4.0;
                ui.add_space(20.0);
                ui.horizontal_wrapped(|ui| {
                    let led_color = if recording {
                        studio.led_red
                    } else if !synced
                        || endpoint.error.is_some()
                        || !self.encoder_ready
                        || needs_feed
                    {
                        studio.led_amber
                    } else {
                        studio.amber
                    };
                    let (dot_rect, _) =
                        ui.allocate_exact_size(Vec2::splat(12.0), egui::Sense::hover());
                    ui.painter().circle_filled(
                        dot_rect.center(),
                        6.0,
                        led_color.gamma_multiply(0.28),
                    );
                    ui.painter()
                        .circle_filled(dot_rect.center(), 4.0, led_color);
                    ui.label(
                        RichText::new(label)
                            .strong()
                            .size(16.0)
                            .color(studio.deck_ink),
                    );
                });
                if !synced {
                    ui.colored_label(
                        studio.led_amber,
                        "표준시가 확인되면 예약 녹음이 시작될 수 있습니다.",
                    );
                }
                if let Some(error) = &status.error {
                    ui.colored_label(studio.led_amber, error);
                }
                if !self.encoder_ready {
                    download_encoder |=
                        encoder_warning(ui, studio.led_amber, &self.encoder_download);
                }
                if let Some(error) = &endpoint.error {
                    ui.colored_label(studio.led_amber, error);
                }
            });
        ui.add_space(16.0);
        ui.horizontal(|ui| {
            ui.heading(if self.preview_day == 1 {
                "내일의 녹음 예약"
            } else {
                "오늘의 녹음 예약"
            });
            if let Some(medium) = self.config.medium {
                deck::inline_badge(ui, medium.label());
                if feed.loading {
                    ui.spinner();
                }
                if feed.cached && !needs_feed {
                    ui.colored_label(Studio::get(ui).warning, "마지막 편성표 사용 중");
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
        let mut open = None;
        let mut rows: Vec<(DateTime<Utc>, DateTime<Utc>, &str, &str, Option<PathBuf>)> = Vec::new();
        for schedule in feed.effective(&self.config) {
            for item in schedule.today(now, zone) {
                if self
                    .active
                    .get(&schedule.id)
                    .is_some_and(|job| job.start == item.start)
                {
                    continue;
                }
                if let Some(notice) = self.events.iter().find(|event| {
                    event.id == Some(schedule.id) && event.start == Some(item.start)
                }) {
                    if self.config.medium.is_some() {
                        let state = if notice.file.is_some() {
                            "녹음완료"
                        } else if notice.text.contains("건너뛰었습니다") {
                            "녹음 누락"
                        } else {
                            "녹음 실패"
                        };
                        rows.push((
                            item.start,
                            item.end,
                            schedule.title.as_str(),
                            state,
                            notice.file.clone(),
                        ));
                    }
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
                rows.push((item.start, item.end, schedule.title.as_str(), state, None));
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
            rows.push((job.start, job.end, job.title.as_str(), state, None));
        }
        rows.sort_by_key(|row| row.0);
        deck::jcard(ui, |ui| {
            ui.spacing_mut().item_spacing.y = 6.0;
            if rows.is_empty() && needs_feed {
                ui.colored_label(
                    Studio::get(ui).warning,
                    "오늘의 편성표를 기다리고 있습니다.",
                );
            } else if rows.is_empty() {
                ui.colored_label(Studio::get(ui).muted, "오늘 남은 예약이 없습니다.");
            }
            for (index, (start, end, title, state, file)) in rows.into_iter().enumerate() {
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
                    let completed_color = if ui.visuals().dark_mode {
                        studio.led_green
                    } else {
                        egui::Color32::from_rgb(36, 132, 68)
                    };
                    let color = match state {
                        "녹음 중" => Studio::get(ui).danger,
                        "녹음 대기 중" => Studio::get(ui).accent,
                        "녹음완료" => completed_color,
                        "방송 종료" => studio.muted,
                        "녹음 누락" | "녹음 실패" => studio.danger,
                        _ => Studio::get(ui).warning,
                    };
                    ui.allocate_ui_with_layout(
                        Vec2::new(124.0, 30.0),
                        egui::Layout::left_to_right(egui::Align::Center),
                        |ui| {
                            ui.label(
                                RichText::new(format!(
                                    "{} – {}{}",
                                    start.format("%H:%M"),
                                    end.format("%H:%M"),
                                    day
                                ))
                                .color(Studio::get(ui).muted),
                            );
                        },
                    );
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if let Some(path) = file {
                            let enabled = self.edit_job.is_none();
                            if ui
                                .add_enabled(enabled, egui::Button::new("편집"))
                                .on_hover_text(path.display().to_string())
                                .clicked()
                            {
                                open = Some(path);
                            }
                        }
                        status_badge(ui, state, color);
                        ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                            ui.add(
                                egui::Label::new(RichText::new(title).strong().size(15.0))
                                    .truncate(),
                            )
                            .on_hover_text(title);
                        });
                    });
                });
            }
        });
        ui.add_space(15.0);
        drop(feed);
        if download_encoder {
            self.start_encoder_download();
        }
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
        let manual_events: Vec<&Notice> = self
            .events
            .iter()
            .filter(|notice| !notice.is_from_schedule())
            .take(5)
            .collect();
        deck::jcard(ui, |ui| {
            ui.spacing_mut().item_spacing.y = 6.0;
            if manual_events.is_empty() {
                ui.colored_label(Studio::get(ui).muted, "완료된 녹음이 없습니다.");
            }
            for (index, notice) in manual_events.into_iter().enumerate() {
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
                    let enabled = self.edit_job.is_none();
                    let mut edit_clicked = false;
                    let row = ui.horizontal(|ui| {
                        ui.set_min_height(30.0);
                        ui.add_sized(
                            Vec2::new(124.0, 30.0),
                            egui::Label::new(RichText::new(when).color(studio.muted))
                                .halign(egui::Align::Min),
                        );
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            let badge = status_badge(ui, "편집", studio.accent);
                            if enabled {
                                edit_clicked = badge
                                    .interact(egui::Sense::click())
                                    .on_hover_cursor(egui::CursorIcon::PointingHand)
                                    .clicked();
                            }
                            ui.with_layout(
                                egui::Layout::left_to_right(egui::Align::Center),
                                |ui| {
                                    ui.add(
                                        egui::Label::new(
                                            RichText::new(&notice.text).size(15.0).color(color),
                                        )
                                        .truncate(),
                                    );
                                },
                            );
                        });
                    });
                    let response = row
                        .response
                        .interact(if enabled {
                            egui::Sense::click()
                        } else {
                            egui::Sense::hover()
                        })
                        .on_hover_text(path.display().to_string());
                    if edit_clicked
                        || enabled
                            && response
                                .on_hover_cursor(egui::CursorIcon::PointingHand)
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
                .width(280.0)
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
        deck::jcard(ui, |ui| {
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
            self.startup_settings(ui);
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
            deck::jcard(ui, |ui| {
                let feed = self.engine.studio.snapshot.read().unwrap();
                let items = feed.effective(&self.config);
                ui.horizontal(|ui| {
                    let arrow = if self.schedule_open { "▾" } else { "▸" };
                    let heading = format!("{} 편성표 ({}건)", medium.label(), items.len());
                    if ui
                        .add(
                            egui::Button::new(
                                RichText::new(format!("{arrow}  {heading}"))
                                    .size(15.0)
                                    .strong()
                                    .color(Studio::get(ui).ink),
                            )
                            .frame(false),
                        )
                        .clicked()
                    {
                        self.schedule_open = !self.schedule_open;
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let toggle_label = if self.schedule_open { "접기" } else { "펼치기" };
                        if ui.button(toggle_label).clicked() {
                            self.schedule_open = !self.schedule_open;
                        }
                    });
                });
                if let Some(error) = &feed.error {
                    ui.add_space(4.0);
                    ui.colored_label(Studio::get(ui).warning, error);
                }
                if self.schedule_open {
                    ui.add_space(8.0);
                    if items.is_empty() {
                        ui.colored_label(Studio::get(ui).muted, "표시할 편성이 없습니다.");
                    } else {
                        let monitor_h = ui
                            .ctx()
                            .input(|i| i.viewport().monitor_size.map(|m| m.y))
                            .unwrap_or(960.0);
                        let max_scroll_h = (monitor_h - 560.0).clamp(180.0, 320.0);
                        egui::ScrollArea::vertical()
                            .id_salt("settings_schedule_list")
                            .max_height(max_scroll_h)
                            .auto_shrink([false, true])
                            .show(ui, |ui| {
                                ui.set_width(ui.available_width());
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
                    }
                }
            });
            return;
        }
        ui.columns(2, |columns| {
            deck::jcard(&mut columns[0], |ui| {
                ui.horizontal(|ui| {
                    ui.heading("예약 목록");
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui.button("새 예약").clicked() {
                            self.message = None;
                            self.draft = Draft::new(self.local_zone, now);
                        }
                    });
                });
                if !self.encoder_ready
                    && encoder_warning(ui, Studio::get(ui).warning, &self.encoder_download)
                {
                    self.start_encoder_download();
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
            deck::jcard(&mut columns[1], |ui| self.form(ui, now));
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

    fn startup_settings(&mut self, ui: &mut egui::Ui) {
        setting_row(ui, "자동 실행", |ui| {
            let label = "Windows 로그인 시 자동 실행";
            if self.preview.is_some() {
                ui.add_enabled(false, egui::Checkbox::new(&mut false, label))
                    .on_disabled_hover_text("정식 실행 파일에서 설정할 수 있습니다.");
                return;
            }
            let status = self
                .startup
                .get_or_insert_with(|| crate::startup::enabled().map_err(|e| e.to_string()));
            let mut enabled = match status {
                Ok(value) => *value,
                Err(error) => {
                    ui.colored_label(
                        Studio::get(ui).warning,
                        format!("자동 실행 확인 실패 · {error}"),
                    );
                    return;
                }
            };
            if ui.checkbox(&mut enabled, label).changed() {
                match crate::startup::set(enabled) {
                    Ok(()) => self.startup = Some(Ok(enabled)),
                    Err(err) => {
                        self.startup = None;
                        self.message = Some((format!("자동 실행 변경 실패 · {err}"), true));
                    }
                }
            }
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

    fn start_encoder_download(&mut self) {
        if self.encoder_job.is_some() {
            return;
        }
        self.encoder_download = EncoderDownload::Downloading;
        self.encoder_job = Some(audio::download_ffmpeg_in_background());
    }

    fn trimming(&mut self, ui: &mut egui::Ui) {
        let mut pick = None;
        let mut back_to_archive = false;
        deck::jcard(ui, |ui| {
            ui.horizontal_wrapped(|ui| {
                ui.heading(if self.editor.is_some() {
                    "파형 편집"
                } else {
                    "지난 녹음"
                });
                if self.editor.is_some()
                    && ui
                        .add_enabled(self.edit_job.is_none(), egui::Button::new("← 지난 녹음"))
                        .clicked()
                {
                    back_to_archive = true;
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
                        let enabled = self.edit_job.is_none();
                        for (index, entry) in filtered.iter().enumerate() {
                            if index > 0 {
                                ui.separator();
                            }
                            ui.horizontal(|ui| {
                                ui.allocate_ui_with_layout(
                                    Vec2::new(124.0, 30.0),
                                    egui::Layout::left_to_right(egui::Align::Center),
                                    |ui| {
                                        ui.label(
                                            RichText::new(&entry.date_label)
                                                .color(Studio::get(ui).muted),
                                        );
                                    },
                                );
                                ui.with_layout(
                                    egui::Layout::right_to_left(egui::Align::Center),
                                    |ui| {
                                        if ui
                                            .add_enabled(enabled, egui::Button::new("편집"))
                                            .on_hover_text(entry.path.display().to_string())
                                            .clicked()
                                        {
                                            pick = Some(entry.path.clone());
                                        }
                                        ui.with_layout(
                                            egui::Layout::left_to_right(egui::Align::Center),
                                            |ui| {
                                                let name_resp = ui
                                                    .add(
                                                        egui::Label::new(
                                                            RichText::new(&entry.name)
                                                                .strong()
                                                                .size(15.0)
                                                                .color(Studio::get(ui).ink),
                                                        )
                                                        .truncate()
                                                        .sense(if enabled {
                                                            egui::Sense::click()
                                                        } else {
                                                            egui::Sense::hover()
                                                        }),
                                                    )
                                                    .on_hover_text(
                                                        entry.path.display().to_string(),
                                                    );
                                                if enabled
                                                    && name_resp
                                                        .on_hover_cursor(
                                                            egui::CursorIcon::PointingHand,
                                                        )
                                                        .clicked()
                                                {
                                                    pick = Some(entry.path.clone());
                                                }
                                            },
                                        );
                                    },
                                );
                            });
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
                let segments = editor.export_segments();
                let valid = self.edit_job.is_none() && !segments.is_empty();
                ui.label("파일 이름");
                ui.add_enabled(
                    self.edit_job.is_none(),
                    egui::TextEdit::singleline(&mut self.export_name)
                        .hint_text("내보낼 파일 이름")
                        .desired_width(240.0),
                );
                let button_label = match editor.selected_clip_count() {
                    0 => "MP3 내보내기".to_owned(),
                    1 => "선택 클립 MP3 내보내기".to_owned(),
                    n => format!("선택 클립 {n}개 MP3 내보내기"),
                };
                if ui.add_enabled(valid, primary(ui, &button_label)).clicked() {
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
                    let segments = editor.export_segments();
                    self.edit_job = Some(job(move || {
                        trim::export_segments(&source, &target, &segments)?;
                        Ok(EditResult::Exported(target))
                    }));
                    self.message = None;
                }
            }
        });
        if back_to_archive {
            self.return_to_archive();
        } else if let Some(path) = pick {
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
                Event::Finished {
                    id,
                    title,
                    from_schedule,
                    result,
                } => {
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
                            from_schedule,
                        },
                        Ok(None) => continue,
                        Err(error) => Notice {
                            start,
                            id: Some(id),
                            text: format!("{title} · 녹음 실패 · {error:#}"),
                            warning: true,
                            file: None,
                            from_schedule,
                        },
                    }
                }
                Event::Skipped {
                    id,
                    title,
                    start,
                    from_schedule,
                } => Notice {
                    start: Some(start),
                    id: Some(id),
                    text: format!("{title} · 시작 시각을 지나 예약을 건너뛰었습니다."),
                    warning: true,
                    file: None,
                    from_schedule,
                },
            };
            self.events.push_front(notice);
            self.events.truncate(100);
            if let Err(error) = self.store.save_history(&self.events) {
                self.message = Some((format!("녹음 내역 저장 실패 · {error:#}"), true));
            }
        }
        if let Some(job) = &self.encoder_job {
            let completed = match job.try_recv() {
                Ok(result) => Some(result),
                Err(mpsc::TryRecvError::Empty) => None,
                Err(mpsc::TryRecvError::Disconnected) => {
                    Some(Err(anyhow::anyhow!("인코더 다운로드가 중단되었습니다.")))
                }
            };
            if let Some(result) = completed {
                self.encoder_job = None;
                match result {
                    Ok(_) => {
                        self.encoder_ready = audio::encoder_available();
                        if self.encoder_ready {
                            self.encoder_download = EncoderDownload::Idle;
                            self.message =
                                Some(("FFmpeg MP3 인코더를 설치했습니다.".into(), false));
                        } else {
                            self.encoder_download = EncoderDownload::Failed(
                                "설치 후에도 libmp3lame 인코더를 찾지 못했습니다.".into(),
                            );
                        }
                    }
                    Err(error) => {
                        self.encoder_download = EncoderDownload::Failed(format!("{error:#}"));
                    }
                }
            }
        }
        if let Some(job) = &self.update_job {
            let completed = match job.try_recv() {
                Ok(status) => Some(status),
                Err(mpsc::TryRecvError::Empty) => None,
                Err(mpsc::TryRecvError::Disconnected) => Some(UpdateStatus::Failed(
                    "업데이트 확인이 중단되었습니다.".into(),
                )),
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
    entries.sort_by(|a, b| {
        b.modified
            .cmp(&a.modified)
            .then_with(|| b.name.cmp(&a.name))
    });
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
    let without_ext = trimmed
        .len()
        .checked_sub(4)
        .filter(|&idx| trimmed.is_char_boundary(idx) && trimmed[idx..].eq_ignore_ascii_case(".mp3"))
        .map_or(trimmed, |idx| &trimmed[..idx]);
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
            .desired_width(156.0),
    );
    ui.end_row();
    response
}

fn encoder_warning(
    ui: &mut egui::Ui,
    color: egui::Color32,
    state: &EncoderDownload,
) -> bool {
    match state {
        EncoderDownload::Downloading => {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.colored_label(color, "FFmpeg MP3 인코더를 다운로드하고 있습니다...");
            });
            false
        }
        EncoderDownload::Idle | EncoderDownload::Failed(_) => {
            let button = ui
                .add(
                    egui::Button::new(
                        RichText::new("FFmpeg MP3 인코더를 확인하세요. (클릭하여 다운로드)")
                            .color(color)
                            .underline(),
                    )
                    .frame(false),
                )
                .on_hover_cursor(egui::CursorIcon::PointingHand)
                .on_hover_text("클릭하면 FFmpeg를 자동으로 내려받아 앱 폴더에 설치합니다.");
            if let EncoderDownload::Failed(err) = state {
                ui.colored_label(color, format!("인코더 다운로드 실패 · {err}"));
            }
            button.clicked()
        }
    }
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

fn primary<'a>(ui: &egui::Ui, label: &'a str) -> egui::Button<'a> {
    let t = Studio::get(ui);
    egui::Button::new(RichText::new(label).strong().color(t.on_solid)).fill(t.primary)
}

fn status_badge(ui: &mut egui::Ui, text: &str, color: egui::Color32) -> egui::Response {
    egui::Frame::new()
        .fill(color.linear_multiply(0.09))
        .corner_radius(12)
        .inner_margin(egui::Margin::symmetric(9, 4))
        .show(ui, |ui| {
            ui.label(RichText::new(text).size(13.0).color(color));
            let (dot, _) = ui.allocate_exact_size(Vec2::splat(7.0), egui::Sense::hover());
            ui.painter().circle_filled(dot.center(), 3.0, color);
        })
        .response
}

fn configure(ctx: &egui::Context) {
    Studio::apply(ctx, false);
    ctx.all_styles_mut(|style| {
        style.spacing.item_spacing = Vec2::new(9.0, 8.0);
        style.spacing.button_padding = Vec2::new(13.0, 6.0);
        style
            .text_styles
            .insert(egui::TextStyle::Body, egui::FontId::proportional(14.0));
        style
            .text_styles
            .insert(egui::TextStyle::Button, egui::FontId::proportional(14.0));
        style
            .text_styles
            .insert(egui::TextStyle::Heading, egui::FontId::proportional(18.0));
    });
    let windows = std::env::var_os("WINDIR").unwrap_or_else(|| "C:\\Windows".into());
    let font = Path::new(&windows).join("Fonts").join("malgun.ttf");
    let mut fonts = FontDefinitions::default();
    fonts.font_data.insert(
        "brand".into(),
        FontData::from_static(include_bytes!("../assets/brand-ko.ttf")).into(),
    );
    fonts
        .families
        .insert(FontFamily::Name("brand".into()), vec!["brand".into()]);
    if let Ok(bytes) = fs::read(font) {
        let name = "malgun".to_owned();
        fonts
            .font_data
            .insert(name.clone(), FontData::from_owned(bytes).into());
        for family in [FontFamily::Proportional, FontFamily::Monospace] {
            fonts.families.entry(family).or_default().push(name.clone());
        }
    }
    ctx.set_fonts(fonts);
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
            .rfind(|(text, _)| text == label)
            .or_else(|| frame.iter().find(|(text, _)| text.contains(label)))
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
            from_schedule: false,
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
        assert!(
            !form
                .iter()
                .any(|(text, _)| text.contains("오늘의 녹음 예약"))
        );
        state.settings_open = false;
        render_at(&mut state, &ctx, Some(2.0), vec![]);
        click(&mut state, &ctx, "편집");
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
        render(&mut state, &ctx, vec![]);
        let halfway = render_at(&mut state, &ctx, Some(2.22), vec![]);
        let edited = render_at(&mut state, &ctx, Some(3.0), vec![]);
        let heading = |frame: &[(String, egui::Pos2)]| {
            frame
                .iter()
                .find(|(text, _)| text == "녹음 파일 편집")
                .unwrap()
                .1
        };
        assert!((heading(&halfway).x - heading(&edited).x).abs() < 1.0);
        assert!(heading(&halfway).y > heading(&edited).y);
        assert!(edited.iter().any(|(text, _)| text.contains("MP3 내보내기")));
        assert!(!edited.iter().any(|(text, _)| text.contains("WAV 저장")));
        assert!(
            !edited
                .iter()
                .any(|(text, _)| text.contains("오늘의 녹음 예약"))
        );
        click(&mut state, &ctx, "닫기");
        assert!(!state.editor_open);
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
        assert_eq!(
            sanitize_filename("2026122008_아침방송_편집"),
            "2026122008_아침방송_편집"
        );
        assert_eq!(sanitize_filename("편집"), "편집");
        assert_eq!(sanitize_filename("가"), "가");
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
        render(&mut state, &ctx, vec![]);
        let browser = render_at(&mut state, &ctx, Some(3.0), vec![]);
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

        // Return from waveform editor back to the archive list screen.
        let editing_frame = render_at(&mut state, &ctx, Some(4.0), vec![]);
        assert!(editing_frame.iter().any(|(text, _)| text == "지난 녹음 목록"));
        click(&mut state, &ctx, "지난 녹음 목록");
        assert!(state.editor_open);
        assert!(state.editor.is_none());
        assert!(state.archive_open);
        let returned = render_at(&mut state, &ctx, Some(5.0), vec![]);
        assert!(returned.iter().any(|(text, _)| text == "2026122008_아침방송"));
        assert!(returned.iter().any(|(text, _)| text == "편집"));
        Ok(())
    }

    #[test]
    fn settings_schedule_starts_collapsed_and_toggles_with_bounded_height() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let (store, mut config) = Store::open_in(dir.path().to_owned())?;
        config.medium = Some(crate::studio::Medium::Radio);
        let mut state = State::from_config(store, config, None)?;
        {
            let mut snapshot = state.engine.studio.snapshot.write().unwrap();
            let schedules = (0..15)
                .map(|i| Schedule {
                    id: Uuid::from_u128((i + 1) as u128),
                    title: format!("테스트방송{i}"),
                    enabled: true,
                    timezone: chrono_tz::Asia::Seoul,
                    first_date: chrono::NaiveDate::from_ymd_opt(2026, 12, 28).unwrap(),
                    start: chrono::NaiveTime::from_hms_opt(8 + (i % 12), 0, 0).unwrap(),
                    end: chrono::NaiveTime::from_hms_opt(9 + (i % 12), 0, 0).unwrap(),
                    repeat: Repeat::Once,
                    days: [false; 7],
                })
                .collect();
            snapshot.set_for_test(crate::studio::Medium::Radio, schedules);
        }
        let ctx = egui::Context::default();
        configure(&ctx);
        state.settings_open = true;
        let collapsed = render_at(&mut state, &ctx, Some(1.0), vec![]);
        assert!(!state.schedule_open);
        assert!(collapsed.iter().any(|(text, _)| text.contains("1R 편성표 (15건)")));
        assert!(collapsed.iter().any(|(text, _)| text == "펼치기"));
        assert!(!collapsed.iter().any(|(text, _)| text.contains("테스트방송0")));
        let collapsed_h = state.settings_needed_height;

        click(&mut state, &ctx, "펼치기");
        assert!(state.schedule_open);
        let expanded = render_at(&mut state, &ctx, Some(2.0), vec![]);
        assert!(expanded.iter().any(|(text, _)| text == "접기"));
        assert!(expanded.iter().any(|(text, _)| text.contains("테스트방송0")));
        let expanded_h = state.settings_needed_height;
        assert!(expanded_h > collapsed_h);
        assert!(expanded_h - collapsed_h <= 360.0);

        click(&mut state, &ctx, "접기");
        assert!(!state.schedule_open);
        Ok(())
    }

    #[test]
    fn missing_encoder_warning_is_clickable_and_reflects_download_state() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let (store, config) = Store::open_in(dir.path().to_owned())?;
        let mut state = State::from_config(store, config, None)?;
        state.encoder_ready = false;
        let ctx = egui::Context::default();
        configure(&ctx);
        let initial = render(&mut state, &ctx, vec![]);
        assert!(
            initial
                .iter()
                .any(|(text, _)| text.contains("FFmpeg MP3 인코더를 확인하세요. (클릭하여 다운로드)"))
        );
        state.encoder_download = EncoderDownload::Downloading;
        let downloading = render(&mut state, &ctx, vec![]);
        assert!(
            downloading
                .iter()
                .any(|(text, _)| text.contains("인코더 다운로드 중"))
        );
        assert!(
            downloading
                .iter()
                .any(|(text, _)| text.contains("FFmpeg MP3 인코더를 다운로드하고 있습니다..."))
        );
        Ok(())
    }

    #[test]
    fn schedule_recordings_show_in_today_list_and_manual_in_completed_list() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let (store, mut config) = Store::open_in(dir.path().to_owned())?;
        config.medium = Some(crate::studio::Medium::Radio);

        let make_wav = |name: &str| -> Result<PathBuf> {
            let path = dir.path().join(name);
            let mut writer = hound::WavWriter::create(
                &path,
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
            Ok(path)
        };
        let studio_file = make_wav("studio_done.wav")?;
        let manual_file = make_wav("manual_done.wav")?;

        let today = Utc::now().with_timezone(&chrono_tz::Asia::Seoul).date_naive();
        let done_id = Uuid::new_v5(&Uuid::NAMESPACE_URL, b"timerecoder/1r/morning");
        let waiting_id = Uuid::new_v5(&Uuid::NAMESPACE_URL, b"timerecoder/1r/evening");
        let done_schedule = Schedule {
            id: done_id,
            title: "아침방송".into(),
            enabled: true,
            timezone: chrono_tz::Asia::Seoul,
            first_date: today,
            start: chrono::NaiveTime::from_hms_opt(8, 0, 0).unwrap(),
            end: chrono::NaiveTime::from_hms_opt(9, 0, 0).unwrap(),
            repeat: Repeat::Once,
            days: [false; 7],
        };
        let waiting_schedule = Schedule {
            id: waiting_id,
            title: "저녁방송".into(),
            enabled: true,
            timezone: chrono_tz::Asia::Seoul,
            first_date: today,
            start: chrono::NaiveTime::from_hms_opt(23, 0, 0).unwrap(),
            end: chrono::NaiveTime::from_hms_opt(23, 30, 0).unwrap(),
            repeat: Repeat::Once,
            days: [false; 7],
        };
        let done_start = done_schedule.on_date(today).unwrap().start;

        let notices = VecDeque::from([
            Notice {
                start: Some(done_start),
                id: Some(done_id),
                text: "아침방송 · MP3 보관 완료".into(),
                warning: false,
                file: Some(studio_file.clone()),
                from_schedule: true,
            },
            Notice {
                start: Some(Utc::now()),
                id: Some(Uuid::new_v4()),
                text: "직접예약방송 · MP3 보관 완료".into(),
                warning: false,
                file: Some(manual_file),
                from_schedule: false,
            },
        ]);
        store.save_history(&notices)?;

        let mut state = State::from_config(store, config, None)?;
        {
            let mut snapshot = state.engine.studio.snapshot.write().unwrap();
            snapshot.set_for_test(
                crate::studio::Medium::Radio,
                vec![done_schedule, waiting_schedule],
            );
        }

        let ctx = egui::Context::default();
        configure(&ctx);
        render(&mut state, &ctx, vec![]);
        let frame = render(&mut state, &ctx, vec![]);

        // Schedule items appear in "오늘의 녹음 예약" (completed with 녹음완료 + 편집, plus waiting)
        assert!(frame.iter().any(|(text, _)| text == "아침방송"));
        assert!(frame.iter().any(|(text, _)| text == "녹음완료"));
        assert!(frame.iter().any(|(text, _)| text == "저녁방송"));
        // Schedule recording must NOT appear in the bottom "녹음 완료" section
        assert!(!frame.iter().any(|(text, _)| text == "아침방송 · MP3 보관 완료"));
        // Manual recording DOES appear in the bottom "녹음 완료" section
        assert!(frame.iter().any(|(text, _)| text == "직접예약방송 · MP3 보관 완료"));

        // Click the "편집" button on the "아침방송" row in "오늘의 녹음 예약"
        let morning_y = frame
            .iter()
            .find(|(text, _)| text == "아침방송")
            .unwrap()
            .1
            .y;
        let top_edit_pos = frame
            .iter()
            .filter(|(text, pos)| text == "편집" && (pos.y - morning_y).abs() < 20.0)
            .map(|(_, pos)| *pos)
            .next()
            .unwrap();
        for pressed in [true, false] {
            render(
                &mut state,
                &ctx,
                vec![
                    egui::Event::PointerMoved(top_edit_pos),
                    egui::Event::PointerButton {
                        pos: top_edit_pos,
                        button: egui::PointerButton::Primary,
                        pressed,
                        modifiers: egui::Modifiers::NONE,
                    },
                ],
            );
        }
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
            Some(&studio_file)
        );
        Ok(())
    }
}
