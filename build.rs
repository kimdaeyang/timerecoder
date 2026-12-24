use std::{fs, path::Path};

fn main() {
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

fn extract(json: &str, key: &str) -> Option<String> {
    let needle = format!("\"{key}\"");
    let after_key = json.split_once(&needle)?.1;
    let after_colon = after_key.split_once(':')?.1.trim_start();
    let rest = after_colon.strip_prefix('"')?;
    let end = rest.find('"')?;
    Some(rest[..end].to_owned())
}
