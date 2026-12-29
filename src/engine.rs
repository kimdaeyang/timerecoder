use std::{
    collections::HashMap,
    path::PathBuf,
    sync::{
        Arc, RwLock,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

use anyhow::Result;
use chrono::{DateTime, TimeDelta, Utc};
use uuid::Uuid;

use crate::{audio, auth::GoogleAuth, clock::Clock, schedule::Config, studio};

const ARM_AHEAD: TimeDelta = TimeDelta::seconds(2);
const TICK: Duration = Duration::from_millis(40);

pub enum Event {
    Armed {
        id: Uuid,
        title: String,
        start: DateTime<Utc>,
        end: DateTime<Utc>,
        peak: Arc<audio::Peak>,
    },
    Finished {
        id: Uuid,
        title: String,
        from_schedule: bool,
        result: Result<Option<audio::Saved>>,
    },
    Skipped {
        id: Uuid,
        start: DateTime<Utc>,
        title: String,
        from_schedule: bool,
    },
}

pub struct Engine {
    pub studio: studio::Sync,
    pub clock: Arc<Clock>,
    pub recording: Arc<AtomicBool>,
    pub events: mpsc::Receiver<Event>,
    config: Arc<RwLock<Config>>,
    stop: Arc<AtomicBool>,
    worker: Option<JoinHandle<()>>,
}

impl Engine {
    pub fn start(
        config: Config,
        directory: PathBuf,
        preview: bool,
        auth: GoogleAuth,
    ) -> Result<Self> {
        let config = Arc::new(RwLock::new(config));
        let stop = Arc::new(AtomicBool::new(false));
        let clock = Arc::new(Clock::start()?);
        let studio =
            studio::Sync::start(config.read().unwrap().medium, directory, clock.clone(), auth)?;
        let schedules = studio.snapshot.clone();
        let recording = Arc::new(AtomicBool::new(false));
        let busy = recording.clone();
        let (send, events) = mpsc::channel();
        let running_config = Arc::clone(&config);
        let running_stop = Arc::clone(&stop);
        let running_clock = Arc::clone(&clock);
        // Preview never starts the job dispatcher, even with a live studio feed.
        let worker = if preview {
            None
        } else {
            Some(
                thread::Builder::new()
                    .name("scheduler".into())
                    .spawn(move || {
                        run(
                            &running_config,
                            &schedules,
                            &running_clock,
                            &running_stop,
                            &busy,
                            &send,
                        );
                    })?,
            )
        };
        Ok(Self {
            studio,
            clock,
            events,
            recording,
            config,
            stop,
            worker,
        })
    }

    pub fn replace(&self, config: &Config) {
        let mut current = self.config.write().unwrap();
        if current.medium != config.medium {
            self.studio.fetch(config.medium);
        }
        *current = config.clone();
    }

    pub fn shutdown(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

impl Drop for Engine {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn run(
    config: &RwLock<Config>,
    studio: &RwLock<studio::Snapshot>,
    clock: &Clock,
    stop: &Arc<AtomicBool>,
    busy: &AtomicBool,
    events: &mpsc::Sender<Event>,
) {
    let mut handled = HashMap::<Uuid, DateTime<Utc>>::new();
    let mut jobs = Vec::<JoinHandle<()>>::new();
    let mut last_seen = None;
    let mut tick_at = Instant::now();
    let mut require_sample_after = None;
    let lateness = TimeDelta::from_std(audio::MAX_LATE).unwrap();
    while !stop.load(Ordering::Relaxed) {
        let tick = Instant::now();
        if tick.duration_since(tick_at) > Duration::from_secs(2) {
            require_sample_after = Some(tick);
            clock.refresh();
        }
        tick_at = tick;
        jobs.retain(|job| !job.is_finished());
        if jobs.is_empty() {
            busy.store(false, Ordering::Release);
        }
        let status = clock.status();
        let sample_is_current = status.sample.as_ref().is_some_and(|sample| {
            require_sample_after.is_none_or(|after| sample.received >= after)
        });
        if sample_is_current && let Some(now) = status.now() {
            let observed = Instant::now();
            let config = config.read().unwrap();
            let from_schedule = config.medium.is_some();
            let feed = studio.read().unwrap();
            for schedule in feed
                .effective(&config)
                .iter()
                .filter(|schedule| schedule.enabled)
            {
                let seen = handled.get(&schedule.id).copied();
                let floor = now - lateness;
                let mut missed_from = last_seen.unwrap_or(floor);
                if let Some(seen) = seen {
                    missed_from = missed_from.max(seen + TimeDelta::nanoseconds(1));
                }
                if missed_from < floor
                    && let Some(missed) = schedule
                        .next(missed_from)
                        .filter(|occurrence| occurrence.start < floor)
                {
                    let _ = events.send(Event::Skipped {
                        id: schedule.id,
                        start: missed.start,
                        title: schedule.title.clone(),
                        from_schedule,
                    });
                }
                let earliest =
                    seen.map_or(floor, |seen| floor.max(seen + TimeDelta::nanoseconds(1)));
                let Some(occurrence) = schedule
                    .next(earliest)
                    .filter(|occurrence| occurrence.start <= now + ARM_AHEAD)
                else {
                    continue;
                };
                handled.insert(schedule.id, occurrence.start);
                let offset = occurrence.start - now;
                let start = if offset < TimeDelta::zero() {
                    observed - (-offset).to_std().unwrap()
                } else {
                    observed + offset.to_std().unwrap()
                };
                let duration = (occurrence.end - occurrence.start).to_std().unwrap();
                let path: PathBuf = schedule.recording_path(&config.output, occurrence);
                let desktop_copy = dirs::desktop_dir()
                    .and_then(|desktop| schedule.desktop_copy_path(&desktop, occurrence));
                let id = schedule.id;
                let title = schedule.title.clone();
                let source = audio::Source {
                    device_id: config.device_id.clone(),
                    peak: Arc::new(audio::Peak::default()),
                };
                busy.store(true, Ordering::Release);
                let _ = events.send(Event::Armed {
                    id,
                    title: title.clone(),
                    start: occurrence.start,
                    end: occurrence.end,
                    peak: source.peak.clone(),
                });
                let job_stop = Arc::clone(stop);
                let job_events = events.clone();
                let job_title = title.clone();
                match thread::Builder::new()
                    .name("loopback capture".into())
                    .spawn(move || {
                        let mut result =
                            audio::record(&path, start, duration, &job_stop, &source);
                        if let Ok(Some(saved)) = &mut result
                            && let Some(desktop_target) = &desktop_copy
                            && let Err(err) =
                                audio::copy_numeric_backup(&saved.path, desktop_target)
                        {
                            let note = format!("바탕화면 추가 저장 실패 · {err:#}");
                            saved.warning = Some(match saved.warning.take() {
                                Some(existing) => format!("{existing} / {note}"),
                                None => note,
                            });
                        }
                        let _ = job_events.send(Event::Finished {
                            id,
                            title: job_title,
                            from_schedule,
                            result,
                        });
                    }) {
                    Ok(job) => jobs.push(job),
                    Err(error) => {
                        let _ = events.send(Event::Finished {
                            id,
                            title,
                            from_schedule,
                            result: Err(error.into()),
                        });
                    }
                }
            }
            last_seen = Some(now);
        }
        thread::sleep(TICK);
    }
    for job in jobs {
        let _ = job.join();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preview_has_no_scheduler_even_after_config_updates() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let (_, config) = crate::schedule::Store::open_in(directory.path().to_owned())?;
        let engine = Engine::start(
            config.clone(),
            directory.path().to_owned(),
            true,
            GoogleAuth::open(directory.path()),
        )?;
        assert!(engine.worker.is_none());
        engine.replace(&config);
        assert!(engine.worker.is_none());
        assert!(matches!(
            engine.events.try_recv(),
            Err(mpsc::TryRecvError::Disconnected)
        ));
        Ok(())
    }
}
