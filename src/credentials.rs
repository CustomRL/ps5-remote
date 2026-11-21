//! The keys from pairing, kept outside the repo in %APPDATA%\ps5-remote\ps5.txt
//! as "Key: value" lines. They are secrets: never print or commit them.

use crate::http;
use std::collections::HashMap;
use std::env;
use std::error::Error;
use std::fs;
use std::path::PathBuf;

/// Pairing response fields that later phases need. Everything else (e.g. Wi-Fi AP keys) is dropped.
pub const KEPT_FIELDS: [&str; 5] = ["PS5-Nickname", "PS5-Mac", "PS5-RegistKey", "RP-Key", "RP-KeyType"];

pub struct Credentials {
    /// Zero-padded, as chiaki stores it.
    pub regist_key: [u8; 16],
    /// RP-Key; chiaki calls it "morning".
    pub morning: [u8; 16],
}

fn path() -> Result<PathBuf, Box<dyn Error>> {
    Ok(PathBuf::from(env::var("APPDATA")?).join("ps5-remote").join("ps5.txt"))
}

pub fn save(fields: &HashMap<String, String>) -> Result<PathBuf, Box<dyn Error>> {
    let path = path()?;
    fs::create_dir_all(path.parent().unwrap())?;
    let text: String = KEPT_FIELDS
        .iter()
        .filter_map(|k| fields.get(*k).map(|v| format!("{k}: {v}\n")))
        .collect();
    fs::write(&path, text)?;
    Ok(path)
}

pub fn load() -> Result<Credentials, Box<dyn Error>> {
    let path = path()?;
    let text = fs::read_to_string(&path)
        .map_err(|e| format!("Can't read {} ({e}). Pair first with `ps5-remote pair`.", path.display()))?;
    let fields = http::parse_headers(&text);
    let get = |k: &str| fields.get(k).ok_or(format!("{} is missing {k}. Pair again.", path.display()));

    let key = hex(get("PS5-RegistKey")?)?;
    if key.len() > 16 {
        return Err("PS5-RegistKey is too long. Pair again.".into());
    }
    let mut regist_key = [0u8; 16];
    regist_key[..key.len()].copy_from_slice(&key);
    let morning = hex(get("RP-Key")?)?.try_into().map_err(|_| "RP-Key must be 16 bytes. Pair again.")?;
    Ok(Credentials { regist_key, morning })
}

fn hex(s: &str) -> Result<Vec<u8>, Box<dyn Error>> {
    if s.len() % 2 != 0 || !s.is_ascii() {
        return Err("bad hex in credentials file. Pair again.".into());
    }
    (0..s.len()).step_by(2).map(|i| Ok(u8::from_str_radix(&s[i..i + 2], 16)?)).collect()
}
