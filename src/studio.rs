use std::{
    collections::HashSet,
    fs,
    io::Write,
    path::{Path, PathBuf},
    sync::{Arc, RwLock, mpsc},
    thread,
    time::Duration,
};

use anyhow::{Context, Result, ensure};
use chrono::{DateTime, NaiveDate, NaiveTime, Utc};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::{
    auth::GoogleAuth,
    clock::Clock,
    schedule::{Config, Repeat, Schedule},
};

const URL: &str = "https://us-central1-studio-kkok.cloudfunctions.net/recorderSchedule";
const INTERVAL: Duration = Duration::from_secs(120);
const RETRY: Duration = Duration::from_secs(30);

#[derive(Debug, Clone, Copy, Deserialize, Serialize, PartialEq, Eq)]
pub enum Medium {
    #[serde(rename = "1r")]
    Radio,
    #[serde(rename = "music")]
    Music,
}

impl Medium {
    pub fn installed(self) -> bool {
        std::env::current_exe().is_ok_and(|exe| exe.with_file_name(self.key_name()).is_file())
    }

    fn key_name(self) -> String {
        format!("studio-{}.key", self.code())
    }

    fn code(self) -> &'static str {
        match self {
            Self::Radio => "1r",
            Self::Music => "music",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Radio => "1R",
            Self::Music => "음악FM",
        }
    }
}

#[derive(Deserialize, Serialize)]
struct Slot {
    id: String,
    date: NaiveDate,
    title: String,
    start: String,
    end: String,
}

#[derive(Deserialize, Serialize)]
struct Feed {
    version: u8,
    medium: Medium,
    today: NaiveDate,
    slots: Vec<Slot>,
}

impl Feed {
    fn schedules(&self, medium: Medium, today: NaiveDate, cached: bool) -> Result<Vec<Schedule>> {
        ensure!(
            self.version == 1 && self.medium == medium,
            "요청한 매체의 편성표와 응답이 다릅니다."
        );
        let tomorrow = self.today.succ_opt().context("편성 날짜 오류")?;
        ensure!(
            today == self.today || (cached && today == tomorrow),
            "편성표 날짜가 한국 표준시와 다릅니다."
        );
        let mut seen = HashSet::new();
        let mut result = Vec::new();
        for item in &self.slots {
            ensure!(
                item.date == self.today || item.date == tomorrow,
                "편성 범위를 벗어난 날짜입니다."
            );
            ensure!(
                !item.id.is_empty() && seen.insert((item.date, &item.id)),
                "방송 식별자가 없거나 중복되었습니다."
            );
            let parse = |value: &str| {
                NaiveTime::parse_from_str(value, "%H:%M")
                    .or_else(|_| NaiveTime::parse_from_str(value, "%H:%M:%S"))
                    .context("편성 시각 형식 오류")
            };
            let start = parse(&item.start)?;
            let end = if item.end == "24:00" {
                NaiveTime::MIN
            } else {
                parse(&item.end)?
            };
            let key = format!("timerecoder/{}/{}", medium.code(), item.id);
            let schedule = Schedule {
                id: Uuid::new_v5(&Uuid::NAMESPACE_URL, key.as_bytes()),
                title: item.title.trim().to_string(),
                enabled: true,
                timezone: chrono_tz::Asia::Seoul,
                first_date: item.date,
                start,
                end,
                repeat: Repeat::Once,
                days: [false; 7],
            };
            schedule.validate()?;
            result.push(schedule);
        }
        result.sort_by_key(|slot| (slot.first_date, slot.start));
        Ok(result)
    }
}

#[derive(Default)]
pub struct Snapshot {
    through: Option<NaiveDate>,
    medium: Option<Medium>,
    schedules: Vec<Schedule>,
    pub updated: Option<DateTime<Utc>>,
    pub error: Option<String>,
    pub cached: bool,
    pub loading: bool,
}

impl Snapshot {
    pub fn ready(&self, medium: Medium, now: DateTime<Utc>) -> bool {
        let today = now.with_timezone(&chrono_tz::Asia::Seoul).date_naive();
        self.medium == Some(medium) && self.through.is_some_and(|day| today <= day)
    }

    pub fn effective<'a>(&'a self, config: &'a Config) -> &'a [Schedule] {
        match config.medium {
            None => &config.schedules,
            Some(_) if config.medium == self.medium => &self.schedules,
            Some(_) => &[],
        }
    }

    #[cfg(test)]
    pub fn set_for_test(&mut self, medium: Medium, schedules: Vec<Schedule>) {
        self.medium = Some(medium);
        self.schedules = schedules;
    }
}

pub struct Sync {
    pub snapshot: Arc<RwLock<Snapshot>>,
    commands: mpsc::Sender<Option<Medium>>,
}

impl Sync {
    pub fn start(
        medium: Option<Medium>,
        directory: PathBuf,
        clock: Arc<Clock>,
        auth: GoogleAuth,
    ) -> Result<Self> {
        let (commands, receiver) = mpsc::channel();
        let snapshot = Arc::new(RwLock::new(Snapshot::default()));
        let shared = Arc::clone(&snapshot);
        thread::Builder::new()
            .name("studio schedule".into())
            .spawn(move || {
                run(medium, &directory, &clock, &auth, &shared, receiver);
            })?;
        Ok(Self { snapshot, commands })
    }

    pub fn fetch(&self, medium: Option<Medium>) {
        let _ = self.commands.send(medium);
    }
}

fn run(
    mut selected: Option<Medium>,
    directory: &Path,
    clock: &Clock,
    auth: &GoogleAuth,
    shared: &RwLock<Snapshot>,
    commands: mpsc::Receiver<Option<Medium>>,
) {
    let agent = ureq::Agent::config_builder()
        .https_only(true)
        .max_redirects(0)
        .timeout_global(Some(Duration::from_secs(12)))
        .build()
        .new_agent();
    loop {
        let Some(medium) = selected else {
            *shared.write().unwrap() = Snapshot::default();
            let Ok(next) = commands.recv() else { return };
            selected = next;
            continue;
        };
        let cache = directory.join(format!("studio-cache-{}.json", medium.code()));
        if shared.read().unwrap().medium != selected {
            let cached = fs::read(&cache)
                .ok()
                .and_then(|bytes| serde_json::from_slice::<Feed>(&bytes).ok())
                .and_then(|feed| {
                    // A PC may start with an incorrect local date. The scheduler still
                    // requires an NTP sample and only arms date-specific occurrences.
                    let today = clock.status().now().map_or(feed.today, |now| {
                        now.with_timezone(&chrono_tz::Asia::Seoul).date_naive()
                    });
                    feed.schedules(medium, today, true)
                        .ok()
                        .map(|s| (feed.today.succ_opt(), s))
                });
            let through = cached.as_ref().and_then(|(through, _)| *through);
            *shared.write().unwrap() = Snapshot {
                medium: selected,
                through,
                cached: cached.is_some(),
                schedules: cached.map(|(_, slots)| slots).unwrap_or_default(),
                ..Snapshot::default()
            };
        }
        shared.write().unwrap().loading = true;
        let response = fetch_feed(&agent, medium, auth).and_then(|feed| {
            let today = clock.status().now().map_or(feed.today, |now| {
                now.with_timezone(&chrono_tz::Asia::Seoul).date_naive()
            });
            let schedules = feed.schedules(medium, today, false)?;
            let saved = save_cache(&cache, &feed);
            Ok((schedules, feed.today.succ_opt(), saved))
        });
        let delay = {
            let mut snapshot = shared.write().unwrap();
            snapshot.loading = false;
            match response {
                Ok((schedules, through, saved)) => {
                    snapshot.through = through;
                    snapshot.schedules = schedules;
                    snapshot.cached = false;
                    snapshot.updated = clock.status().now().or_else(|| Some(Utc::now()));
                    snapshot.error = saved.err().map(|e| format!("편성표 캐시 저장 실패 · {e}"));
                    INTERVAL
                }
                Err(error) => {
                    snapshot.error = Some(format!("{error:#}"));
                    snapshot.cached |= snapshot.updated.is_some();
                    RETRY
                }
            }
        };
        match commands.recv_timeout(delay) {
            Ok(next) => selected = next,
            Err(mpsc::RecvTimeoutError::Disconnected) => return,
            Err(mpsc::RecvTimeoutError::Timeout) => {}
        }
    }
}

fn fetch_feed(agent: &ureq::Agent, medium: Medium, auth: &GoogleAuth) -> Result<Feed> {
    if let Some(id_token) = auth.valid_id_token(agent)? {
        return request_with_token(agent, medium, &id_token);
    }
    let exe = std::env::current_exe().map_err(anyhow::Error::from)?;
    let dir = exe.parent().context("설치 경로 오류")?;
    if dir.join(medium.key_name()).is_file() {
        return request(agent, medium, dir);
    }
    anyhow::bail!("예약 설정에서 Google 로그인해 주세요.")
}

fn request_with_token(agent: &ureq::Agent, medium: Medium, id_token: &str) -> Result<Feed> {
    let mut response = agent
        .get(format!("{URL}?medium={}", medium.code()))
        .header("Authorization", format!("Bearer {id_token}"))
        .call()
        .map_err(|error| match error {
            ureq::Error::StatusCode(401 | 403) => {
                anyhow::anyhow!("스튜디오 콕 접근 권한을 확인하거나 다시 로그인해 주세요.")
            }
            _ => anyhow::anyhow!("스튜디오 콕 편성표 연결 실패 · {error}"),
        })?;
    ensure!(response.status().as_u16() == 200, "편성표 응답 오류");
    let bytes = response
        .body_mut()
        .with_config()
        .limit(1_048_576)
        .read_to_vec()?;
    serde_json::from_slice(&bytes).context("편성표 응답을 읽을 수 없습니다.")
}

fn request(agent: &ureq::Agent, medium: Medium, directory: &Path) -> Result<Feed> {
    let filename = medium.key_name();
    let path = directory.join(&filename);
    let key = fs::read_to_string(path)
        .with_context(|| format!("설치 폴더에서 {filename} 키를 확인하세요."))?;
    let key = key.trim();
    ensure!(
        key.len() == 43
            && key
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b"-_".contains(&byte)),
        "매체 인증 키 형식 오류"
    );
    let mut response = agent
        .get(format!("{URL}?medium={}", medium.code()))
        .header("X-Recorder-Key", key)
        .call()
        .map_err(|error| match error {
            ureq::Error::StatusCode(401 | 403) => {
                anyhow::anyhow!("매체와 설치용 인증 키가 일치하는지 확인하세요.")
            }
            _ => anyhow::anyhow!("스튜디오 콕 편성표 연결 실패 · {error}"),
        })?;
    ensure!(response.status().as_u16() == 200, "편성표 응답 오류");
    let bytes = response
        .body_mut()
        .with_config()
        .limit(1_048_576)
        .read_to_vec()?;
    serde_json::from_slice(&bytes).context("편성표 응답을 읽을 수 없습니다.")
}

fn save_cache(path: &Path, feed: &Feed) -> Result<()> {
    let mut temp = tempfile::NamedTempFile::new_in(path.parent().context("캐시 경로 오류")?)?;
    serde_json::to_writer(&mut temp, feed)?;
    temp.flush()?;
    temp.as_file().sync_all()?;
    temp.persist(path)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture() -> Feed {
        serde_json::from_str(
            r#"{
            "version":1,"medium":"1r","today":"2026-12-24",
            "slots":[
                {"id":"show","date":"2026-12-24","title":"아침방송","start":"08:30","end":"09:00"},
                {"id":"show","date":"2026-12-25","title":"아침방송","start":"08:40","end":"09:00"}
            ]
        }"#,
        )
        .unwrap()
    }

    #[test]
    fn different_days_share_program_identity_but_only_fire_on_their_own_date() -> Result<()> {
        let feed = fixture();
        let rows = feed.schedules(Medium::Radio, feed.today, false)?;
        assert_eq!(rows[0].id, rows[1].id);
        let today = rows[0].on_date(feed.today).unwrap();
        assert_eq!(today.start.to_rfc3339(), "2026-12-23T23:30:00+00:00");
        assert!(
            rows[0]
                .recording_path(Path::new("out"), today)
                .ends_with("2026122408_아침방송.mp3")
        );
        assert!(rows[1].on_date(feed.today).is_none());
        assert_eq!(rows[1].start.to_string(), "08:40:00");
        Ok(())
    }

    #[test]
    fn cache_expires_and_cross_studio_or_malformed_responses_are_rejected() -> Result<()> {
        let mut feed = fixture();
        let tomorrow = feed.today.succ_opt().unwrap();
        assert!(feed.schedules(Medium::Music, feed.today, true).is_err());
        assert!(feed.schedules(Medium::Radio, tomorrow, false).is_err());
        assert!(
            feed.schedules(Medium::Radio, tomorrow.succ_opt().unwrap(), true)
                .is_err()
        );
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("feed.json");
        save_cache(&path, &feed)?;
        let cached: Feed = serde_json::from_slice(&fs::read(path)?)?;
        assert_eq!(cached.schedules(Medium::Radio, tomorrow, true)?.len(), 2);
        feed.slots[0].start = "25:00".into();
        assert!(feed.schedules(Medium::Radio, feed.today, false).is_err());
        feed.slots.clear();
        assert!(feed.schedules(Medium::Radio, feed.today, false)?.is_empty());
        Ok(())
    }

    #[test]
    fn switching_media_never_merges_with_local_or_another_studio() -> Result<()> {
        let feed = fixture();
        let snapshot = Snapshot {
            medium: Some(Medium::Radio),
            schedules: feed.schedules(Medium::Radio, feed.today, false)?,
            ..Snapshot::default()
        };
        let mut config = Config {
            owl: false,
            medium: None,
            device_id: None,
            output: PathBuf::new(),
            schedules: vec![snapshot.schedules[0].clone()],
        };
        assert_eq!(snapshot.effective(&config).len(), 1);
        config.medium = Some(Medium::Music);
        assert!(snapshot.effective(&config).is_empty());
        config.medium = Some(Medium::Radio);
        assert_eq!(snapshot.effective(&config).len(), 2);
        Ok(())
    }

    #[test]
    #[ignore = "requires both locally provisioned studio keys"]
    fn production_read_only_feed_for_both_media() -> Result<()> {
        let Some(path) = std::env::var_os("TIMERECODER_TEST_KEY_DIR") else {
            return Ok(());
        };
        let agent = ureq::Agent::config_builder()
            .https_only(true)
            .max_redirects(0)
            .timeout_global(Some(Duration::from_secs(18)))
            .build()
            .new_agent();
        for medium in [Medium::Radio, Medium::Music] {
            let feed = request(&agent, medium, Path::new(&path))?;
            let slots = feed.schedules(medium, feed.today, false)?;
            println!(
                "{} · {} · {} slots",
                medium.label(),
                feed.today,
                slots.len()
            );
        }
        Ok(())
    }
}
