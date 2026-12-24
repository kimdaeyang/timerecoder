use std::{
    env, fs,
    path::{Path, PathBuf},
    process::Command,
};

fn main() {
    embed_oauth();
    embed_windows_icon();
}

fn embed_oauth() {
    let path = Path::new("studio-oauth.local.json");
    println!("cargo:rerun-if-changed={}", path.display());
    let Ok(text) = fs::read_to_string(path) else {
        return;
    };
    if let Some(id) = extract(&text, "client_id") {
        println!("cargo:rustc-env=STUDIO_OAUTH_CLIENT_ID={id}");
    }
    if let Some(secret) = extract(&text, "client_secret") {
        println!("cargo:rustc-env=STUDIO_OAUTH_CLIENT_SECRET={secret}");
    }
}

fn embed_windows_icon() {
    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    let rc_file = Path::new("assets/app.rc");
    let ico_file = Path::new("assets/app-icon.ico");
    println!("cargo:rerun-if-changed={}", rc_file.display());
    println!("cargo:rerun-if-changed={}", ico_file.display());
    if !rc_file.is_file() || !ico_file.is_file() {
        return;
    }
    let Some(rc_exe) = find_rc() else {
        println!("cargo:warning=rc.exe not found; skipping Windows EXE icon embedding");
        return;
    };
    let out_dir = PathBuf::from(env::var("OUT_DIR").unwrap());
    let res_file = out_dir.join("app.res");
    let status = Command::new(&rc_exe)
        .arg("/nologo")
        .arg("/fo")
        .arg(&res_file)
        .arg(rc_file)
        .status();
    if let Ok(status) = status
        && status.success()
    {
        println!("cargo:rustc-link-arg-bin=timerecoder={}", res_file.display());
    } else {
        println!("cargo:warning=rc.exe failed to compile assets/app.rc");
    }
}

fn find_rc() -> Option<PathBuf> {
    if Command::new("rc.exe").arg("/?").output().is_ok() {
        return Some(PathBuf::from("rc.exe"));
    }
    let kits = Path::new(r"C:\Program Files (x86)\Windows Kits\10\bin");
    let mut versions: Vec<PathBuf> = fs::read_dir(kits)
        .ok()?
        .flatten()
        .map(|entry| entry.path().join("x64").join("rc.exe"))
        .filter(|path| path.is_file())
        .collect();
    versions.sort();
    versions.pop()
}

fn extract(json: &str, key: &str) -> Option<String> {
    let needle = format!("\"{key}\"");
    let after_key = json.split_once(&needle)?.1;
    let after_colon = after_key.split_once(':')?.1.trim_start();
    let rest = after_colon.strip_prefix('"')?;
    let end = rest.find('"')?;
    Some(rest[..end].to_owned())
}
