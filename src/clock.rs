use std::{
    net::{ToSocketAddrs, UdpSocket},
    sync::{Arc, RwLock, mpsc},
    thread,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, ensure};
use chrono::{DateTime, TimeDelta, Utc};

const SERVERS: [&str; 3] = ["time.cloudflare.com", "time.google.com", "time.windows.com"];
const REFRESH: Duration = Duration::from_secs(15 * 60);
const RETRY: Duration = Duration::from_secs(30);
const VALID_FOR: Duration = Duration::from_secs(2 * 60 * 60);
const SOCKET_TIMEOUT: Duration = Duration::from_millis(1_250);
const NTP_EPOCH_OFFSET: u64 = 2_208_988_800;

#[derive(Clone)]
pub struct Sample {
    #[allow(dead_code)]
    pub server: &'static str,
    pub utc: DateTime<Utc>,
    pub received: Instant,
    #[allow(dead_code)]
    pub round_trip: Duration,
}

impl Sample {
    pub fn now(&self) -> Option<DateTime<Utc>> {
        let elapsed = self.received.elapsed();
        (elapsed <= VALID_FOR).then(|| self.utc + TimeDelta::from_std(elapsed).unwrap())
    }
}

#[derive(Clone, Default)]
pub struct Status {
    pub sample: Option<Sample>,
    pub error: Option<String>,
    pub syncing: bool,
}

impl Status {
    pub fn now(&self) -> Option<DateTime<Utc>> {
        self.sample.as_ref()?.now()
    }
}

pub struct Clock {
    status: Arc<RwLock<Status>>,
    refresh: mpsc::SyncSender<()>,
}

impl Clock {
    pub fn start() -> Result<Self> {
        let status = Arc::new(RwLock::new(Status {
            syncing: true,
            ..Status::default()
        }));
        let shared = Arc::clone(&status);
        let (refresh, requests) = mpsc::sync_channel(1);
        thread::Builder::new()
            .name("standard time".into())
            .spawn(move || {
                loop {
                    shared.write().unwrap().syncing = true;
                    let result = synchronize();
                    let delay = {
                        let mut status = shared.write().unwrap();
                        status.syncing = false;
                        match result {
                            Ok(sample) => {
                                status.sample = Some(sample);
                                status.error = None;
                                REFRESH
                            }
                            Err(error) => {
                                status.error = Some(error.to_string());
                                RETRY
                            }
                        }
                    };
                    if requests.recv_timeout(delay) == Err(mpsc::RecvTimeoutError::Disconnected) {
                        break;
                    }
                }
            })?;
        Ok(Self { status, refresh })
    }

    pub fn status(&self) -> Status {
        self.status.read().unwrap().clone()
    }

    pub fn refresh(&self) {
        let _ = self.refresh.try_send(());
    }
}

fn synchronize() -> Result<Sample> {
    let mut errors = Vec::new();
    for server in SERVERS {
        match query(server) {
            Ok(sample) => return Ok(sample),
            Err(error) => errors.push(format!("{server} ({error})")),
        }
    }
    anyhow::bail!("표준시 서버에 연결하지 못했습니다. {}", errors.join(", "))
}

fn query(server: &'static str) -> Result<Sample> {
    let addresses: Vec<_> = (server, 123).to_socket_addrs()?.collect();
    let peer = addresses
        .iter()
        .find(|addr| addr.is_ipv4())
        .or(addresses.first())
        .context("서버 주소를 찾을 수 없습니다.")?;
    let socket = UdpSocket::bind(if peer.is_ipv4() {
        "0.0.0.0:0"
    } else {
        "[::]:0"
    })?;
    socket.connect(peer)?;
    socket.set_read_timeout(Some(SOCKET_TIMEOUT))?;
    socket.set_write_timeout(Some(SOCKET_TIMEOUT))?;
    let mut request = [0_u8; 48];
    request[0] = 0x23; // NTPv4 client.
    getrandom::fill(&mut request[40..48]).map_err(|error| anyhow::anyhow!("{error}"))?;
    let sent = Instant::now();
    socket.send(&request)?;
    let mut response = [0_u8; 512];
    let size = socket.recv(&mut response)?;
    let received = Instant::now();
    let elapsed = received.duration_since(sent);
    let (utc, round_trip) = decode(&response[..size], &request[40..48], elapsed)?;
    Ok(Sample {
        server,
        utc,
        received,
        round_trip,
    })
}

fn decode(response: &[u8], nonce: &[u8], elapsed: Duration) -> Result<(DateTime<Utc>, Duration)> {
    ensure!(response.len() >= 48, "NTP 응답이 짧습니다.");
    let header = response[0];
    ensure!(
        header >> 6 != 3
            && matches!((header >> 3) & 7, 3 | 4)
            && header & 7 == 4
            && (1..=15).contains(&response[1]),
        "동기화되지 않은 NTP 서버 응답입니다."
    );
    ensure!(
        &response[24..32] == nonce,
        "요청과 일치하지 않는 NTP 응답입니다."
    );
    ensure!(elapsed <= SOCKET_TIMEOUT, "NTP 응답 지연이 너무 깁니다.");
    let arrived = ntp_timestamp(&response[32..40])?;
    let transmitted = ntp_timestamp(&response[40..48])?;
    let processing = (transmitted - arrived)
        .to_std()
        .context("NTP 타임스탬프 순서 오류")?;
    ensure!(
        processing <= elapsed,
        "NTP 처리 시간이 왕복 시간을 초과합니다."
    );
    let round_trip = elapsed - processing;
    Ok((
        transmitted + TimeDelta::from_std(round_trip / 2)?,
        round_trip,
    ))
}

fn ntp_timestamp(bytes: &[u8]) -> Result<DateTime<Utc>> {
    let seconds = u64::from(u32::from_be_bytes(bytes[..4].try_into()?));
    let fraction = u64::from(u32::from_be_bytes(bytes[4..8].try_into()?));
    ensure!(
        seconds != 0 || fraction != 0,
        "비어 있는 NTP 타임스탬프입니다."
    );
    // Resolve the 2036 wrap without consulting the computer clock.
    let first_supported = NTP_EPOCH_OFFSET + 1_577_836_800; // 2020-01-01 UTC.
    let seconds = if seconds < first_supported {
        seconds + (1 << 32)
    } else {
        seconds
    };
    let unix_seconds = seconds - NTP_EPOCH_OFFSET;
    ensure!(
        unix_seconds < 4_102_444_800,
        "지원 날짜를 벗어난 NTP 응답입니다."
    );
    let nanos = ((fraction * 1_000_000_000) >> 32) as u32;
    DateTime::from_timestamp(unix_seconds as i64, nanos).context("잘못된 NTP 타임스탬프")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "requires outbound NTP"]
    fn synchronizes_with_a_live_standard_time_server() {
        let sample = synchronize().unwrap();
        println!(
            "{} {} RTT {:?}",
            sample.server, sample.utc, sample.round_trip
        );
        assert!(sample.now().is_some());
    }

    #[test]
    fn uses_server_transmit_time_and_half_network_delay() {
        let nonce = [1_u8; 8];
        let mut packet = [0_u8; 48];
        packet[0] = 0x24;
        packet[1] = 2;
        packet[24..32].copy_from_slice(&nonce);
        let stamp = ((NTP_EPOCH_OFFSET + 1_767_225_600) as u32).to_be_bytes();
        packet[32..36].copy_from_slice(&stamp);
        packet[40..44].copy_from_slice(&stamp);
        let (time, rtt) = decode(&packet, &nonce, Duration::from_millis(40)).unwrap();
        assert_eq!(time.to_rfc3339(), "2026-01-01T00:00:00.020+00:00");
        assert_eq!(rtt, Duration::from_millis(40));
        assert!(decode(&packet, &[0; 8], rtt).is_err());
        packet[0] |= 0xc0;
        assert!(decode(&packet, &nonce, rtt).is_err());
    }

    #[test]
    fn resolves_ntp_era_after_2036_wrap() {
        let unix = 2_208_988_800_u64; // 2040-01-01 UTC.
        let stamp = ((unix + NTP_EPOCH_OFFSET) << 32).to_be_bytes();
        assert_eq!(ntp_timestamp(&stamp).unwrap().timestamp(), unix as i64);
    }
}
