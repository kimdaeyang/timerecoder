use std::{
    fs,
    io::{Read, Write},
    net::TcpListener,
    path::{Path, PathBuf},
    process::Command,
    sync::{Arc, RwLock},
    time::{Duration, Instant},
};

use anyhow::{Context, Result, ensure};
use chrono::{DateTime, TimeDelta, Utc};
use serde::{Deserialize, Serialize};

pub const ADMIN_EMAIL: &str = "gangneung.r@gmail.com";

const CLIENT_ID: Option<&str> = option_env!("STUDIO_OAUTH_CLIENT_ID");
const CLIENT_SECRET: Option<&str> = option_env!("STUDIO_OAUTH_CLIENT_SECRET");
const AUTH_URL: &str = "https://accounts.google.com/o/oauth2/v2/auth";
const TOKEN_URL: &str = "https://oauth2.googleapis.com/token";
const LOGIN_TIMEOUT: Duration = Duration::from_secs(180);

#[derive(Clone, Debug, Serialize, Deserialize)]
struct Session {
    email: String,
    refresh_token: String,
    id_token: String,
    expires_at: DateTime<Utc>,
}

#[derive(Clone)]
pub struct GoogleAuth {
    path: PathBuf,
    session: Arc<RwLock<Option<Session>>>,
}

impl GoogleAuth {
    pub fn open(directory: &Path) -> Self {
        let path = directory.join("google-auth.json");
        let session = fs::read(&path)
            .ok()
            .and_then(|bytes| serde_json::from_slice::<Session>(&bytes).ok())
            .filter(|s| s.email.eq_ignore_ascii_case(ADMIN_EMAIL) && !s.refresh_token.is_empty());
        Self {
            path,
            session: Arc::new(RwLock::new(session)),
        }
    }

    pub fn configured() -> bool {
        CLIENT_ID.is_some() && CLIENT_SECRET.is_some()
    }

    pub fn email(&self) -> Option<String> {
        self.session
            .read()
            .unwrap()
            .as_ref()
            .map(|session| session.email.clone())
    }

    pub fn signed_in(&self) -> bool {
        self.session.read().unwrap().is_some()
    }

    pub fn sign_out(&self) -> Result<()> {
        *self.session.write().unwrap() = None;
        if self.path.exists() {
            fs::remove_file(&self.path).context("로그인 정보를 삭제하지 못했습니다.")?;
        }
        Ok(())
    }

    pub fn sign_in(&self) -> Result<String> {
        let (client_id, client_secret) = credentials()?;
        let listener = TcpListener::bind("127.0.0.1:0")
            .context("로그인 응답을 받을 로컬 포트를 열지 못했습니다.")?;
        listener.set_nonblocking(true)?;
        let port = listener.local_addr()?.port();
        let redirect_uri = format!("http://127.0.0.1:{port}");

        let state = random_token(24)?;
        let verifier = random_token(48)?;
        let challenge = base64url(&sha256(verifier.as_bytes()));

        let url = format!(
            "{AUTH_URL}?client_id={}&redirect_uri={}&response_type=code&scope={}&access_type=offline&prompt={}&login_hint={}&state={}&code_challenge={}&code_challenge_method=S256",
            percent_encode(client_id),
            percent_encode(&redirect_uri),
            percent_encode("openid email"),
            percent_encode("select_account consent"),
            percent_encode(ADMIN_EMAIL),
            percent_encode(&state),
            percent_encode(&challenge),
        );
        open_browser(&url)?;

        let code = wait_for_code(&listener, &state)?;
        let agent = http_agent();
        let mut response = agent
            .post(TOKEN_URL)
            .send_form([
                ("client_id", client_id),
                ("client_secret", client_secret),
                ("code", code.as_str()),
                ("code_verifier", verifier.as_str()),
                ("redirect_uri", redirect_uri.as_str()),
                ("grant_type", "authorization_code"),
            ])
            .context("Google 로그인 토큰을 받지 못했습니다.")?;
        let bytes = response
            .body_mut()
            .with_config()
            .limit(65_536)
            .read_to_vec()
            .context("Google 토큰 응답을 읽지 못했습니다.")?;
        let token: TokenResponse =
            serde_json::from_slice(&bytes).context("Google 토큰 응답을 해석하지 못했습니다.")?;
        let id_token = token.id_token.context("Google ID 토큰이 없습니다.")?;
        let refresh_token = token
            .refresh_token
            .filter(|s| !s.is_empty())
            .context("자동 로그인용 갱신 토큰을 받지 못했습니다. 다시 로그인해 주세요.")?;
        let email = verify_admin_email(&id_token)?;
        let session = Session {
            email: email.clone(),
            refresh_token,
            id_token,
            expires_at: Utc::now() + TimeDelta::seconds(token.expires_in.unwrap_or(3600) as i64),
        };
        save_session(&self.path, &session)?;
        *self.session.write().unwrap() = Some(session);
        Ok(email)
    }

    pub fn valid_id_token(&self, agent: &ureq::Agent) -> Result<Option<String>> {
        let current = self.session.read().unwrap().clone();
        let Some(mut session) = current else {
            return Ok(None);
        };
        if session.expires_at > Utc::now() + TimeDelta::minutes(5) {
            return Ok(Some(session.id_token));
        }
        let (client_id, client_secret) = credentials()?;
        let mut response = agent
            .post(TOKEN_URL)
            .send_form([
                ("client_id", client_id),
                ("client_secret", client_secret),
                ("refresh_token", session.refresh_token.as_str()),
                ("grant_type", "refresh_token"),
            ])
            .context("Google 로그인 갱신에 실패했습니다. 다시 로그인해 주세요.")?;
        let bytes = response
            .body_mut()
            .with_config()
            .limit(65_536)
            .read_to_vec()
            .context("Google 갱신 응답을 읽지 못했습니다.")?;
        let token: TokenResponse =
            serde_json::from_slice(&bytes).context("Google 갱신 응답을 해석하지 못했습니다.")?;
        let id_token = token.id_token.context("갱신된 Google ID 토큰이 없습니다.")?;
        let email = verify_admin_email(&id_token)?;
        session.email = email;
        session.id_token = id_token.clone();
        if let Some(refresh) = token.refresh_token.filter(|s| !s.is_empty()) {
            session.refresh_token = refresh;
        }
        session.expires_at =
            Utc::now() + TimeDelta::seconds(token.expires_in.unwrap_or(3600) as i64);
        let _ = save_session(&self.path, &session);
        *self.session.write().unwrap() = Some(session);
        Ok(Some(id_token))
    }
}

#[derive(Deserialize)]
struct TokenResponse {
    id_token: Option<String>,
    refresh_token: Option<String>,
    expires_in: Option<u64>,
}

#[derive(Deserialize)]
struct JwtClaims {
    email: Option<String>,
    email_verified: Option<bool>,
}

fn credentials() -> Result<(&'static str, &'static str)> {
    let id = CLIENT_ID.context("이 빌드에는 Google 로그인 설정이 포함되어 있지 않습니다.")?;
    let secret =
        CLIENT_SECRET.context("이 빌드에는 Google 로그인 설정이 포함되어 있지 않습니다.")?;
    Ok((id, secret))
}

fn http_agent() -> ureq::Agent {
    ureq::Agent::config_builder()
        .https_only(true)
        .max_redirects(0)
        .timeout_global(Some(Duration::from_secs(15)))
        .build()
        .new_agent()
}

fn open_browser(url: &str) -> Result<()> {
    Command::new("rundll32.exe")
        .args(["url.dll,FileProtocolHandler", url])
        .spawn()
        .context("기본 브라우저를 열지 못했습니다.")?;
    Ok(())
}

fn wait_for_code(listener: &TcpListener, expected_state: &str) -> Result<String> {
    let deadline = Instant::now() + LOGIN_TIMEOUT;
    loop {
        match listener.accept() {
            Ok((mut stream, _)) => {
                let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
                let mut buf = [0_u8; 4096];
                let n = stream.read(&mut buf).unwrap_or(0);
                let request = String::from_utf8_lossy(&buf[..n]);
                let Some(path) = request
                    .lines()
                    .next()
                    .and_then(|line| line.split_whitespace().nth(1))
                else {
                    continue;
                };
                if path.starts_with("/favicon") {
                    let _ = stream.write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n\r\n");
                    continue;
                }
                let params = parse_query(path);
                if let Some(err) = params.iter().find(|(k, _)| k == "error").map(|(_, v)| v) {
                    write_html(
                        &mut stream,
                        "로그인이 취소되었습니다. 이 창을 닫아 주세요.",
                    );
                    anyhow::bail!("Google 로그인이 취소되었습니다 ({err}).");
                }
                let state = params
                    .iter()
                    .find(|(k, _)| k == "state")
                    .map(|(_, v)| v.as_str());
                let code = params
                    .iter()
                    .find(|(k, _)| k == "code")
                    .map(|(_, v)| v.clone());
                if state != Some(expected_state) {
                    write_html(&mut stream, "잘못된 로그인 요청입니다. 다시 시도해 주세요.");
                    anyhow::bail!("로그인 상태 검증에 실패했습니다.");
                }
                let Some(code) = code.filter(|s| !s.is_empty()) else {
                    write_html(&mut stream, "인증 코드를 받지 못했습니다. 다시 시도해 주세요.");
                    anyhow::bail!("Google 인증 코드를 받지 못했습니다.");
                };
                write_html(
                    &mut stream,
                    "로그인이 완료되었습니다. 이 창을 닫고 녹음 톡으로 돌아가세요.",
                );
                return Ok(code);
            }
            Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                ensure!(
                    Instant::now() < deadline,
                    "로그인 시간이 초과되었습니다. 다시 시도해 주세요."
                );
                std::thread::sleep(Duration::from_millis(120));
            }
            Err(err) => return Err(err.into()),
        }
    }
}

fn write_html(stream: &mut impl Write, message: &str) {
    let body = format!(
        "<!doctype html><html lang=\"ko\"><meta charset=\"utf-8\"><title>녹음 톡</title><body style=\"font-family:sans-serif;text-align:center;padding:60px 20px;\"><h2>녹음 톡</h2><p>{message}</p></body></html>"
    );
    let response = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    let _ = stream.write_all(response.as_bytes());
    let _ = stream.flush();
}

fn verify_admin_email(id_token: &str) -> Result<String> {
    let payload = id_token
        .split('.')
        .nth(1)
        .context("Google ID 토큰 형식이 올바르지 않습니다.")?;
    let bytes = base64url_decode(payload).context("Google ID 토큰을 해독하지 못했습니다.")?;
    let claims: JwtClaims =
        serde_json::from_slice(&bytes).context("Google 계정 정보를 읽지 못했습니다.")?;
    ensure!(
        claims.email_verified == Some(true),
        "이메일 인증이 완료된 Google 계정으로 로그인해 주세요."
    );
    let email = claims.email.context("Google 이메일 정보가 없습니다.")?;
    ensure!(
        email.eq_ignore_ascii_case(ADMIN_EMAIL),
        "{ADMIN_EMAIL} 계정으로 로그인해 주세요. (현재: {email})"
    );
    Ok(email)
}

fn save_session(path: &Path, session: &Session) -> Result<()> {
    let parent = path.parent().context("로그인 정보 저장 경로 오류")?;
    fs::create_dir_all(parent)?;
    let mut temp = tempfile::NamedTempFile::new_in(parent)?;
    serde_json::to_writer(&mut temp, session)?;
    temp.flush()?;
    temp.as_file().sync_all()?;
    temp.persist(path)?;
    Ok(())
}

fn random_token(len: usize) -> Result<String> {
    let mut bytes = vec![0_u8; len];
    getrandom::fill(&mut bytes).map_err(|err| anyhow::anyhow!("난수 생성 실패: {err}"))?;
    Ok(base64url(&bytes))
}

fn percent_encode(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for byte in input.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            out.push(byte as char);
        } else {
            out.push_str(&format!("%{:02X}", byte));
        }
    }
    out
}

fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'+' {
            out.push(b' ');
            i += 1;
        } else if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let Ok(val) = u8::from_str_radix(&input[i + 1..i + 3], 16)
        {
            out.push(val);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn parse_query(path: &str) -> Vec<(String, String)> {
    let Some((_, query)) = path.split_once('?') else {
        return Vec::new();
    };
    query
        .split('&')
        .filter(|pair| !pair.is_empty())
        .map(|pair| match pair.split_once('=') {
            Some((k, v)) => (percent_decode(k), percent_decode(v)),
            None => (percent_decode(pair), String::new()),
        })
        .collect()
}

fn base64url(data: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for chunk in data.chunks(3) {
        let b0 = u32::from(chunk[0]);
        let b1 = u32::from(*chunk.get(1).unwrap_or(&0));
        let b2 = u32::from(*chunk.get(2).unwrap_or(&0));
        let n = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((n >> 18) & 63) as usize] as char);
        out.push(TABLE[((n >> 12) & 63) as usize] as char);
        if chunk.len() > 1 {
            out.push(TABLE[((n >> 6) & 63) as usize] as char);
        }
        if chunk.len() > 2 {
            out.push(TABLE[(n & 63) as usize] as char);
        }
    }
    out
}

fn base64url_decode(input: &str) -> Result<Vec<u8>> {
    let val = |b: u8| -> Result<u8> {
        match b {
            b'A'..=b'Z' => Ok(b - b'A'),
            b'a'..=b'z' => Ok(b - b'a' + 26),
            b'0'..=b'9' => Ok(b - b'0' + 52),
            b'-' | b'+' => Ok(62),
            b'_' | b'/' => Ok(63),
            _ => anyhow::bail!("invalid base64url byte"),
        }
    };
    let clean: Vec<u8> = input.bytes().filter(|&b| b != b'=').collect();
    let mut out = Vec::with_capacity(clean.len() * 3 / 4);
    for chunk in clean.chunks(4) {
        ensure!(chunk.len() >= 2, "invalid base64url length");
        let a = u32::from(val(chunk[0])?);
        let b = u32::from(val(chunk[1])?);
        out.push(((a << 2) | (b >> 4)) as u8);
        if chunk.len() > 2 {
            let c = u32::from(val(chunk[2])?);
            out.push((((b & 0xF) << 4) | (c >> 2)) as u8);
            if chunk.len() > 3 {
                let d = u32::from(val(chunk[3])?);
                out.push((((c & 0x3) << 6) | d) as u8);
            }
        }
    }
    Ok(out)
}

fn sha256(data: &[u8]) -> [u8; 32] {
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4,
        0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe,
        0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f,
        0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7,
        0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc,
        0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b,
        0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116,
        0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7,
        0xc67178f2,
    ];
    let mut h: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
        0x5be0cd19,
    ];
    let bit_len = (data.len() as u64) * 8;
    let mut msg = data.to_vec();
    msg.push(0x80);
    while msg.len() % 64 != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bit_len.to_be_bytes());
    for block in msg.chunks_exact(64) {
        let mut w = [0_u32; 64];
        for i in 0..16 {
            w[i] = u32::from_be_bytes([
                block[i * 4],
                block[i * 4 + 1],
                block[i * 4 + 2],
                block[i * 4 + 3],
            ]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh] = h;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let t1 = hh
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let t2 = s0.wrapping_add(maj);
            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(t1);
            d = c;
            c = b;
            b = a;
            a = t1.wrapping_add(t2);
        }
        for (slot, delta) in h.iter_mut().zip([a, b, c, d, e, f, g, hh]) {
            *slot = slot.wrapping_add(delta);
        }
    }
    let mut digest = [0_u8; 32];
    for (i, word) in h.iter().enumerate() {
        digest[i * 4..i * 4 + 4].copy_from_slice(&word.to_be_bytes());
    }
    digest
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sha256_and_base64url_match_rfc7636_pkce_vector() {
        let verifier = b"dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk";
        let challenge = base64url(&sha256(verifier));
        assert_eq!(challenge, "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM");
    }

    #[test]
    fn verifies_only_the_configured_admin_google_account() {
        let make = |json: &str| format!("hdr.{}.sig", base64url(json.as_bytes()));
        let ok = make(r#"{"email":"gangneung.r@gmail.com","email_verified":true}"#);
        assert_eq!(verify_admin_email(&ok).unwrap(), ADMIN_EMAIL);
        let other = make(r#"{"email":"someone@gmail.com","email_verified":true}"#);
        assert!(verify_admin_email(&other).is_err());
        let unverified = make(r#"{"email":"gangneung.r@gmail.com","email_verified":false}"#);
        assert!(verify_admin_email(&unverified).is_err());
    }

    #[test]
    fn parses_callback_query_and_persists_session() -> Result<()> {
        let params = parse_query("/?code=4%2Fabc%2B1&state=xyz");
        assert_eq!(params[0], ("code".into(), "4/abc+1".into()));
        assert_eq!(params[1], ("state".into(), "xyz".into()));

        let dir = tempfile::tempdir()?;
        let auth = GoogleAuth::open(dir.path());
        assert!(!auth.signed_in());
        let session = Session {
            email: ADMIN_EMAIL.into(),
            refresh_token: "refresh".into(),
            id_token: "id".into(),
            expires_at: Utc::now() + TimeDelta::hours(1),
        };
        save_session(&auth.path, &session)?;
        let reloaded = GoogleAuth::open(dir.path());
        assert_eq!(reloaded.email().as_deref(), Some(ADMIN_EMAIL));
        reloaded.sign_out()?;
        assert!(!reloaded.signed_in());
        Ok(())
    }
}
