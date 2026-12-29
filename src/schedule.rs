use std::{fs, io::Write, path::PathBuf};

use anyhow::{Context, Result, ensure};
use chrono::{DateTime, Datelike, Days, LocalResult, NaiveDate, NaiveTime, TimeZone, Utc, Weekday};
use chrono_tz::Tz;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

pub const WEEKDAYS: [Weekday; 7] = [
    Weekday::Mon,
    Weekday::Tue,
    Weekday::Wed,
    Weekday::Thu,
    Weekday::Fri,
    Weekday::Sat,
    Weekday::Sun,
];
pub const DAY_LABELS: [&str; 7] = ["월", "화", "수", "목", "금", "토", "일"];

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Repeat {
    Once,
    Weekly,
    Biweekly,
}

impl Repeat {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Once => "한 번",
            Self::Weekly => "매주",
            Self::Biweekly => "격주",
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Schedule {
    pub id: Uuid,
    pub title: String,
    pub enabled: bool,
    pub timezone: Tz,
    pub first_date: NaiveDate,
    pub start: NaiveTime,
    pub end: NaiveTime,
    pub repeat: Repeat,
    pub days: [bool; 7],
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Occurrence {
    pub start: DateTime<Utc>,
    pub end: DateTime<Utc>,
}

impl Schedule {
    pub fn validate(&self) -> Result<()> {
        ensure!(!self.title.trim().is_empty(), "방송 이름을 입력하세요.");
        ensure!(self.start != self.end, "시작과 종료 시간은 달라야 합니다.");
        ensure!(
            self.repeat == Repeat::Once || self.days.contains(&true),
            "반복 요일을 하나 이상 선택하세요."
        );
        ensure!(
            self.repeat != Repeat::Once || self.on_date(self.first_date).is_some(),
            "해당 날짜의 시작 또는 종료 시각이 시간대에 존재하지 않습니다."
        );
        Ok(())
    }

    pub fn on_date(&self, date: NaiveDate) -> Option<Occurrence> {
        if date < self.first_date {
            return None;
        }
        if self.repeat == Repeat::Once {
            if date != self.first_date {
                return None;
            }
        } else {
            if !self.days[date.weekday().num_days_from_monday() as usize] {
                return None;
            }
            // Count calendar weeks from the Monday of the first week.
            let days_since_monday = (date - self.first_date).num_days()
                + i64::from(self.first_date.weekday().num_days_from_monday());
            if self.repeat == Repeat::Biweekly && days_since_monday / 7 % 2 != 0 {
                return None;
            }
        }
        let end_date = if self.end < self.start {
            date.succ_opt()?
        } else {
            date
        };
        let resolve =
            |date: NaiveDate, time| match self.timezone.from_local_datetime(&date.and_time(time)) {
                LocalResult::Single(time) => Some(time.to_utc()),
                LocalResult::Ambiguous(first, second) => Some(first.min(second).to_utc()),
                LocalResult::None => None,
            };
        let start = resolve(date, self.start)?;
        let end = resolve(end_date, self.end)?;
        (end > start).then_some(Occurrence { start, end })
    }

    /// Include overnight broadcasts and convert both calendar boundaries across zones.
    pub fn today(&self, now: DateTime<Utc>, zone: Tz) -> impl Iterator<Item = Occurrence> + '_ {
        let today = now.with_timezone(&zone).date_naive();
        let local = now.with_timezone(&self.timezone).date_naive();
        (-2..=2)
            .filter(move |_| self.enabled)
            .filter_map(move |offset| local.checked_add_signed(chrono::TimeDelta::days(offset)))
            .filter_map(|date| self.on_date(date))
            .filter(move |item| {
                item.start.with_timezone(&zone).date_naive() == today
                    || (item.start <= now && now < item.end)
            })
    }

    pub fn next(&self, at_or_after: DateTime<Utc>) -> Option<Occurrence> {
        let local_date = at_or_after.with_timezone(&self.timezone).date_naive();
        let first = local_date.max(self.first_date);
        (0..=28)
            .filter_map(|days| first.checked_add_days(Days::new(days)))
            .filter_map(|date| self.on_date(date))
            .find(|occurrence| occurrence.start >= at_or_after)
    }

    pub fn recording_path(&self, root: &std::path::Path, occurrence: Occurrence) -> PathBuf {
        let title = self
            .title
            .chars()
            .map(|c| {
                if c.is_control() || "<>:\"/\\|?*".contains(c) {
                    '_'
                } else {
                    c
                }
            })
            .take(50)
            .collect::<String>();
        let title = title.trim_matches(['.', ' ']);
        let local_time = occurrence.start.with_timezone(&self.timezone);
        let year = local_time.format("%Y").to_string();
        let name = if title.is_empty() { "방송" } else { title };
        root.join(year)
            .join(format!("{}_{name}.mp3", local_time.format("%Y%m%d%H")))
    }

    pub fn desktop_copy_path(
        &self,
        desktop: &std::path::Path,
        occurrence: Occurrence,
    ) -> Option<PathBuf> {
        if !is_podbbang_program(&self.title) {
            return None;
        }
        let local_time = occurrence.start.with_timezone(&self.timezone);
        Some(desktop.join(format!("{}.mp3", local_time.format("%Y%m%d%H"))))
    }
}

pub fn is_podbbang_program(title: &str) -> bool {
    let normalized: String = title
        .chars()
        .filter(|c| !c.is_whitespace())
        .collect::<String>()
        .to_lowercase();
    normalized.contains("영동포커스")
        || normalized.contains("시사정보4u")
        || normalized.contains("시사정포4u")
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Config {
    #[serde(default)]
    pub owl: bool,
    #[serde(default)]
    pub medium: Option<crate::studio::Medium>,
    #[serde(default)]
    pub device_id: Option<String>,
    pub output: PathBuf,
    pub schedules: Vec<Schedule>,
}

pub struct Store {
    config_path: PathBuf,
    pub directory: PathBuf,
    _instance: fs::File,
}

impl Store {
    pub fn history<T: serde::de::DeserializeOwned + Default>(&self) -> Result<T> {
        match fs::read(self.directory.join("history.json")) {
            Ok(data) => Ok(serde_json::from_slice(&data)?),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(T::default()),
            Err(error) => Err(error.into()),
        }
    }

    pub fn open() -> Result<(Self, Config)> {
        let directory = dirs::data_local_dir()
            .context("Windows 사용자 데이터 폴더를 찾을 수 없습니다.")?
            .join("timerecoder");
        Self::open_in(directory)
    }

    pub(crate) fn open_in(directory: PathBuf) -> Result<(Self, Config)> {
        fs::create_dir_all(&directory)?;
        let instance = fs::File::options()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(directory.join("app.lock"))?;
        let mut locked = false;
        for attempt in 0..15 {
            if instance.try_lock().is_ok() {
                locked = true;
                break;
            }
            if attempt < 14 {
                std::thread::sleep(std::time::Duration::from_millis(200));
            }
        }
        ensure!(
            locked,
            "녹음 톡이 이미 실행 중이거나 앱 데이터를 잠글 수 없습니다."
        );
        let store = Self {
            config_path: directory.join("config.json"),
            directory,
            _instance: instance,
        };
        let config = match fs::read(&store.config_path) {
            Ok(data) => serde_json::from_slice(&data).context("config.json을 읽을 수 없습니다.")?,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Config {
                owl: false,
                medium: None,
                device_id: None,
                output: dirs::audio_dir()
                    .unwrap_or_else(|| store.directory.clone())
                    .join("timerecoder"),
                schedules: Vec::new(),
            },
            Err(err) => return Err(err.into()),
        };
        Ok((store, config))
    }

    pub fn save(&self, config: &Config) -> Result<()> {
        self.write_json(&self.config_path, config)
    }

    pub fn save_history(&self, history: &impl Serialize) -> Result<()> {
        self.write_json(&self.directory.join("history.json"), history)
    }

    fn write_json(&self, path: &std::path::Path, data: &impl Serialize) -> Result<()> {
        let mut file = tempfile::NamedTempFile::new_in(&self.directory)?;
        serde_json::to_writer_pretty(&mut file, data)?;
        file.flush()?;
        file.as_file().sync_all()?;
        file.persist(path)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn schedule(repeat: Repeat) -> Schedule {
        Schedule {
            id: Uuid::nil(),
            title: "방송".into(),
            enabled: true,
            timezone: chrono_tz::Asia::Seoul,
            first_date: "2026-01-07".parse().unwrap(),
            start: "23:30:00".parse().unwrap(),
            end: "00:30:00".parse().unwrap(),
            repeat,
            days: [true, true, true, true, true, false, false],
        }
    }

    #[test]
    fn today_respects_time_zones_overnight_and_disabled_schedules() {
        let mut item = schedule(Repeat::Once);
        let now = "2026-01-07T15:20:00Z".parse().unwrap();
        assert_eq!(item.today(now, chrono_tz::Asia::Seoul).count(), 1);
        let later = "2026-01-07T16:00:00Z".parse().unwrap();
        assert_eq!(item.today(later, chrono_tz::Asia::Seoul).count(), 0);
        assert_eq!(item.today(later, chrono_tz::America::New_York).count(), 1);
        item.enabled = false;
        assert_eq!(item.today(now, chrono_tz::Asia::Seoul).count(), 0);
    }

    #[test]
    fn old_config_uses_default_output_and_selected_endpoint_round_trips() {
        let mut config: Config =
            serde_json::from_str(r#"{"output":"archive","schedules":[]}"#).unwrap();
        assert_eq!(config.device_id, None);
        config.device_id = Some("sound card id".into());
        let saved: Config = serde_json::from_slice(&serde_json::to_vec(&config).unwrap()).unwrap();
        assert_eq!(saved.device_id, config.device_id);
    }

    #[test]
    fn archive_name_uses_local_start_hour_and_broadcast_name() {
        let mut item = schedule(Repeat::Once);
        item.title = "아침방송".into();
        item.first_date = "2026-12-24".parse().unwrap();
        item.start = "08:30:00".parse().unwrap();
        item.end = "20:30:00".parse().unwrap();
        item.validate().unwrap();
        let occurrence = item.on_date(item.first_date).unwrap();
        assert_eq!(
            item.recording_path(std::path::Path::new("녹음"), occurrence),
            std::path::Path::new("녹음")
                .join("2026")
                .join("2026122408_아침방송.mp3")
        );

        let mut other = schedule(Repeat::Once);
        other.id = Uuid::from_u128(2);
        other.title = "저녁방송".into();
        other.first_date = "2026-12-24".parse().unwrap();
        other.start = "18:00:00".parse().unwrap();
        other.end = "19:00:00".parse().unwrap();
        let other_occurrence = other.on_date(other.first_date).unwrap();
        assert_eq!(
            other.recording_path(std::path::Path::new("녹음"), other_occurrence),
            std::path::Path::new("녹음")
                .join("2026")
                .join("2026122418_저녁방송.mp3")
        );

        item.first_date = "2027-01-01".parse().unwrap();
        let next_year = item.on_date(item.first_date).unwrap();
        assert_eq!(
            item.recording_path(std::path::Path::new("녹음"), next_year),
            std::path::Path::new("녹음")
                .join("2027")
                .join("2027010108_아침방송.mp3")
        );
    }

    #[test]
    fn weekdays_and_overnight_follow_local_calendar() {
        let schedule = schedule(Repeat::Weekly);
        let friday = schedule.on_date("2026-01-09".parse().unwrap()).unwrap();
        assert_eq!(friday.start.to_rfc3339(), "2026-01-09T14:30:00+00:00");
        assert_eq!(friday.end.to_rfc3339(), "2026-01-09T15:30:00+00:00");
        assert!(schedule.on_date("2026-01-10".parse().unwrap()).is_none());
    }

    #[test]
    fn biweekly_uses_monday_boundary_and_honors_first_date() {
        let schedule = schedule(Repeat::Biweekly);
        assert!(schedule.on_date("2026-01-05".parse().unwrap()).is_none());
        assert!(schedule.on_date("2026-01-09".parse().unwrap()).is_some());
        assert!(schedule.on_date("2026-01-14".parse().unwrap()).is_none());
        let at = "2026-01-10T00:00:00Z".parse().unwrap();
        assert_eq!(
            schedule.next(at).unwrap().start.to_rfc3339(),
            "2026-01-19T14:30:00+00:00"
        );
    }

    #[test]
    fn daylight_saving_uses_earlier_fold_and_skips_gap() {
        let mut schedule = schedule(Repeat::Weekly);
        schedule.timezone = chrono_tz::America::New_York;
        schedule.days = [false, false, false, false, false, false, true];
        schedule.start = "02:30:00".parse().unwrap();
        schedule.end = "03:30:00".parse().unwrap();
        assert!(schedule.on_date("2026-03-08".parse().unwrap()).is_none());
        schedule.start = "01:30:00".parse().unwrap();
        let occurrence = schedule.on_date("2026-11-01".parse().unwrap()).unwrap();
        assert_eq!(occurrence.start.to_rfc3339(), "2026-11-01T05:30:00+00:00");
        assert_eq!(occurrence.end.to_rfc3339(), "2026-11-01T08:30:00+00:00");
    }

    #[test]
    fn podbbang_desktop_path_uses_digits_only_for_target_programs_only() {
        let desktop = std::path::Path::new("바탕화면");
        let make = |title: &str, hour: u32| Schedule {
            id: Uuid::nil(),
            title: title.into(),
            enabled: true,
            timezone: chrono_tz::Asia::Seoul,
            first_date: NaiveDate::from_ymd_opt(2026, 12, 29).unwrap(),
            start: NaiveTime::from_hms_opt(hour, 30, 0).unwrap(),
            end: NaiveTime::from_hms_opt(hour + 1, 0, 0).unwrap(),
            repeat: Repeat::Once,
            days: [false; 7],
        };
        let day = NaiveDate::from_ymd_opt(2026, 12, 29).unwrap();

        let focus = make("영동포커스", 8);
        assert_eq!(
            focus.desktop_copy_path(desktop, focus.on_date(day).unwrap()),
            Some(desktop.join("2026122908.mp3"))
        );

        for variant in ["시사정보4U", "시사정포4U", "시사정보 4u"] {
            let show = make(variant, 16);
            assert_eq!(
                show.desktop_copy_path(desktop, show.on_date(day).unwrap()),
                Some(desktop.join("2026122916.mp3"))
            );
        }

        let other = make("음악이 있는 아침", 9);
        assert_eq!(
            other.desktop_copy_path(desktop, other.on_date(day).unwrap()),
            None
        );
    }
}
