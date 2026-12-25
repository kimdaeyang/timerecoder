use anyhow::{Context, Result, ensure};
use windows_registry::CURRENT_USER;

const RUN: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
const NAME: &str = "TimeRecorder";

fn command() -> Result<String> {
    let exe = std::env::current_exe()?;
    let path = exe.to_str().context("실행 파일 경로를 읽을 수 없습니다.")?;
    let command = format!(r#""{path}""#);
    ensure!(
        command.encode_utf16().count() <= 260,
        "자동 실행 경로가 너무 깁니다."
    );
    Ok(command)
}

pub fn enabled() -> Result<bool> {
    let expected = command()?;
    match CURRENT_USER.open(RUN).and_then(|key| key.get_string(NAME)) {
        Ok(value) => Ok(value == expected),
        // The Run key itself may be absent on a new account.
        Err(err) if err.code().0 as u32 == 0x80070002 => Ok(false),
        Err(err) => Err(err.into()),
    }
}

pub fn set(enabled: bool) -> Result<()> {
    if enabled {
        let value = command()?;
        CURRENT_USER.create(RUN)?.set_string(NAME, value)?;
    } else if self::enabled()? {
        CURRENT_USER
            .options()
            .write()
            .open(RUN)?
            .remove_value(NAME)?;
    }
    ensure!(
        self::enabled()? == enabled,
        "자동 실행 등록 상태를 확인할 수 없습니다."
    );
    Ok(())
}
