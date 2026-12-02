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
    /// PS5-Mac: the "host-id" in the paired PS5's discovery replies.
    pub mac: Option<String>,
}

impl Credentials {
    /// The number a WAKEUP packet carries. The regist key's bytes are themselves
    /// hex text (up to 8 characters); chiaki's GUI reads them as a hex number.
    pub fn wake_credential(&self) -> Option<u64> {
        let len = self.regist_key.iter().position(|&b| b == 0).unwrap_or(16);
        let text = std::str::from_utf8(&self.regist_key[..len]).ok()?;
        if text.is_empty() || text.len() > 8 {
            return None;
        }
        u64::from_str_radix(text, 16).ok()
    }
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
    Ok(Credentials { regist_key, morning, mac: fields.get("PS5-Mac").cloned() })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wake_credential_reads_the_key_as_hex_text() {
        let mut regist_key = [0u8; 16];
        regist_key[..8].copy_from_slice(b"0a1b2c3d");
        let c = Credentials { regist_key, morning: [0; 16], mac: None };
        assert_eq!(c.wake_credential(), Some(0x0a1b2c3d));
        regist_key[..8].copy_from_slice(b"0a1b2c3z");
        assert_eq!(Credentials { regist_key, morning: [0; 16], mac: None }.wake_credential(), None);
    }
}

fn hex(s: &str) -> Result<Vec<u8>, Box<dyn Error>> {
    if s.len() % 2 != 0 || !s.is_ascii() {
        return Err("bad hex in credentials file. Pair again.".into());
    }
    (0..s.len()).step_by(2).map(|i| Ok(u8::from_str_radix(&s[i..i + 2], 16)?)).collect()
}
