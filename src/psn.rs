//! PSN sign-in and what the account is playing, through the PlayStation App's
//! API with the endpoints, parameters and public app credentials PSNAWP uses
//! (psnawp_api/core/authenticator.py, presence). It's unofficial:
//! Sony can change it. Signing in trades an NPSSO cookie for a refresh token
//! (about 2 months), kept in %APPDATA%\ps5-remote\psn.txt; each session trades
//! that for a 1-hour access token. Tokens are secrets: never print or commit them.

use crate::http;
use serde_json::Value;
use std::error::Error;
use std::io::Write;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::{env, fs};

const OAUTH: &str = "https://ca.account.sony.com/api/authz/v3/oauth";
const CLIENT_ID: &str = "09515159-7237-4370-9b40-3806e67c0891";
/// The PlayStation App's own client ID and secret, published in PSNAWP; not the user's.
const CLIENT_AUTH: &str = "Basic MDk1MTUxNTktNzIzNy00MzcwLTliNDAtMzgwNmU2N2MwODkxOnVjUGprYTV0bnRCMktxc1A=";
// URL-encoded, for both query strings and form bodies.
const REDIRECT: &str = "com.scee.psxandroid.scecompcall%3A%2F%2Fredirect";
const SCOPE: &str = "psn%3Amobile.v2.core%20psn%3Aclientapp";
const USER_AGENT: &str = "com.sony.snei.np.android.sso.share.oauth.versa.USER_AGENT";

fn path() -> Result<PathBuf, Box<dyn Error>> {
    Ok(PathBuf::from(env::var("APPDATA")?).join("ps5-remote").join("psn.txt"))
}

/// A string for a curl config file.
fn quoted(s: &str) -> String {
    format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\""))
}

/// An HTTPS request through Windows' own curl.exe. The whole request goes in as
/// a curl config on stdin, so tokens never appear in the process list.
// ponytail: a process per request; fine for a few per session, WinHTTP if it ever matters.
fn curl(config: &str) -> Result<Vec<u8>, Box<dyn Error>> {
    let mut child = Command::new("curl.exe")
        .args(["--silent", "--show-error", "--fail-with-body", "--max-time", "15", "--config", "-"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    child.stdin.take().unwrap().write_all(config.as_bytes())?;
    let out = child.wait_with_output()?;
    if !out.status.success() {
        let body: String = String::from_utf8_lossy(&out.stdout).chars().take(200).collect();
        return Err(format!("{} {body}", String::from_utf8_lossy(&out.stderr).trim()).into());
    }
    Ok(out.stdout)
}

fn token_request(body: &str) -> Result<Value, Box<dyn Error>> {
    let json = curl(&format!(
        "url = \"{OAUTH}/token\"\nheader = \"Authorization: {CLIENT_AUTH}\"\n\
         header = \"Content-Type: application/x-www-form-urlencoded\"\nuser-agent = \"{USER_AGENT}\"\ndata = {}\n",
        quoted(body)
    ))?;
    Ok(serde_json::from_slice(&json)?)
}

/// Keeps a refresh token from a token response, if it has one; returns its days left.
fn save_refresh_token(tokens: &Value) -> Result<Option<u64>, Box<dyn Error>> {
    let Some(refresh) = tokens["refresh_token"].as_str() else { return Ok(None) };
    let path = path()?;
    fs::create_dir_all(path.parent().unwrap())?;
    fs::write(&path, format!("Refresh-Token: {refresh}\n"))?;
    Ok(Some(tokens["refresh_token_expires_in"].as_u64().unwrap_or(0) / 86_400))
}

/// The NPSSO from what the user copied: the whole {"npsso":"..."} page or just the value.
fn parse_npsso(text: &str) -> Option<String> {
    let text = text.trim();
    let value = match serde_json::from_str::<Value>(text) {
        Ok(v) => v.get("npsso")?.as_str()?.to_string(),
        Err(_) => text.trim_matches('"').to_string(),
    };
    (value.len() == 64 && value.bytes().all(|b| b.is_ascii_alphanumeric())).then_some(value)
}

/// The code in the sign-in redirect ("com.scee...://redirect?code=v3.X&cid=..."),
/// or Sony's error (4165 means the NPSSO expired or is wrong).
fn auth_code(location: &str) -> Result<String, Box<dyn Error>> {
    let query = location.split_once('?').map_or("", |(_, q)| q);
    let field = |k: &str| query.split('&').find_map(|p| p.strip_prefix(k)?.strip_prefix('='));
    if let Some(code) = field("code") {
        return Ok(code.to_string());
    }
    if field("error_code").is_some_and(|c| c.contains("4165")) {
        return Err("PSN says the NPSSO has expired or is wrong. Copy a fresh one.".into());
    }
    Err(format!("PSN sign-in failed ({}).", field("error").unwrap_or("no redirect")).into())
}

/// `ps5-remote psn-login`: signs in with the NPSSO on the clipboard.
pub fn login() -> Result<(), Box<dyn Error>> {
    let clipboard = Command::new("powershell").args(["-NoProfile", "-NonInteractive", "-Command", "Get-Clipboard"]).output()?;
    let npsso = parse_npsso(&String::from_utf8_lossy(&clipboard.stdout)).ok_or(
        "The clipboard has no NPSSO. Sign in at https://www.playstation.com, open \
         https://ca.account.sony.com/api/v1/ssocookie, copy the whole page, then run this again.",
    )?;
    // PSNAWP derives this correlation ID from the MAC address; a random one keeps that private.
    let mut b = [0u8; 16];
    getrandom::fill(&mut b)?;
    let hex: String = b.iter().map(|x| format!("{x:02x}")).collect();
    let cid = format!("{}-{}-{}-{}-{}", &hex[..8], &hex[8..12], &hex[12..16], &hex[16..20], &hex[20..]);

    let authorize = format!(
        "{OAUTH}/authorize?access_type=offline&cid={cid}&client_id={CLIENT_ID}&device_base_font_size=10\
         &device_profile=mobile&elements_visibility=no_aclink&enable_scheme_error_code=true&no_captcha=true\
         &PlatformPrivacyWs1=minimal&redirect_uri={REDIRECT}&response_type=code&scope={SCOPE}\
         &service_entity=urn%3Aservice-entity%3Apsn&service_logo=ps&smcid=psapp%3Asignin\
         &support_scheme=sneiprls&turnOnTrustedBrowser=true&ui=pr"
    );
    let location = curl(&format!(
        "url = {}\nheader = \"Cookie: npsso={npsso}\"\nheader = \"X-Requested-With: com.scee.psxandroid\"\n\
         output = \"NUL\"\nwrite-out = \"%header{{location}}\"\n",
        quoted(&authorize)
    ))?;
    let code = auth_code(&String::from_utf8_lossy(&location))?;
    let tokens = token_request(&format!(
        "cid={cid}&code={code}&grant_type=authorization_code&redirect_uri={REDIRECT}&scope={SCOPE}&token_format=jwt"
    ))?;
    let days = save_refresh_token(&tokens)?.ok_or("PSN sent no refresh token.")?;
    println!("Signed in to PSN. Game icons are on for about {days} days; then run `psn-login` again.");
    Ok(())
}

/// A signed-in PSN session.
pub struct Psn {
    access_token: String,
}

impl Psn {
    /// Signs in with the saved refresh token; None if `psn-login` was never run.
    // ponytail: one access token per session (it lasts an hour; sessions at most 10 minutes).
    pub fn sign_in() -> Result<Option<Psn>, Box<dyn Error>> {
        let Ok(text) = fs::read_to_string(path()?) else { return Ok(None) };
        let refresh = http::parse_headers(&text).remove("Refresh-Token").ok_or("psn.txt has no refresh token")?;
        let tokens = token_request(&format!(
            "refresh_token={refresh}&grant_type=refresh_token&scope={SCOPE}&token_format=jwt"
        ))
        .map_err(|e| format!("{e} (the sign-in may have expired: run `psn-login` again)"))?;
        save_refresh_token(&tokens)?;
        let access_token = tokens["access_token"].as_str().ok_or("PSN sent no access token")?.to_string();
        Ok(Some(Psn { access_token }))
    }

    /// The game this account is playing now, from its PSN presence (what friends
    /// see). The PS5's own discovery replies don't say.
    pub fn now_playing(&self) -> Result<Option<Playing>, Box<dyn Error>> {
        let json = curl(&format!(
            "url = \"https://m.np.playstation.com/api/userProfile/v1/internal/users/me/basicPresences?type=primary\"\n\
             header = \"Authorization: Bearer {}\"\n",
            self.access_token
        ))?;
        Ok(playing(&serde_json::from_slice(&json)?))
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Playing {
    pub name: String,
    pub icon_url: Option<String>,
}

fn playing(presence: &Value) -> Option<Playing> {
    let game = &presence["basicPresence"]["gameTitleInfoList"][0];
    // PS5 games carry conceptIconUrl; PS4 games npTitleIconUrl (per the psn-api
    // docs; not seen here yet).
    let icon = game["conceptIconUrl"].as_str().or(game["npTitleIconUrl"].as_str());
    Some(Playing { name: game["titleName"].as_str()?.to_string(), icon_url: icon.map(str::to_string) })
}

/// An image from Sony's image server.
pub fn download(url: &str) -> Result<Vec<u8>, Box<dyn Error>> {
    if !url.starts_with("https://") {
        return Err("the image isn't HTTPS".into());
    }
    curl(&format!("url = {}\n", quoted(url)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_npsso_as_copied() {
        let npsso = "a".repeat(64);
        assert_eq!(parse_npsso(&format!("{{\"npsso\":\"{npsso}\"}}\r\n")), Some(npsso.clone()));
        assert_eq!(parse_npsso(&format!("  {npsso}\n")), Some(npsso));
        assert_eq!(parse_npsso("{\"error\":\"not signed in\"}"), None);
        assert_eq!(parse_npsso("short"), None);
    }

    #[test]
    fn reads_the_sign_in_redirect() {
        let ok = "com.scee.psxandroid.scecompcall://redirect/?code=v3.AbC123&cid=x";
        assert_eq!(auth_code(ok).unwrap(), "v3.AbC123");
        let expired = "com.scee.psxandroid.scecompcall://redirect/?error=login_required&error_code=4165&cid=x";
        assert!(auth_code(expired).unwrap_err().to_string().contains("expired"));
        assert!(auth_code("").is_err());
    }

    #[test]
    fn reads_what_is_playing() {
        let presence = serde_json::json!({"basicPresence": {"availability": "availableToPlay", "gameTitleInfoList": [{
            "conceptIconUrl": "https://image.api.playstation.com/x.png", "format": "PS5",
            "npTitleId": "PPSA00000_00", "titleName": "Some Game"}]}});
        let expected = Playing { name: "Some Game".into(), icon_url: Some("https://image.api.playstation.com/x.png".into()) };
        assert_eq!(playing(&presence), Some(expected));
        assert_eq!(playing(&serde_json::json!({"basicPresence": {"availability": "availableToPlay"}})), None);
    }

    /// Needs `psn-login` first, and a game running.
    #[test]
    #[ignore]
    fn follows_what_is_playing() {
        let psn = Psn::sign_in().unwrap().expect("run psn-login first");
        let game = psn.now_playing().unwrap().expect("start a game first");
        let icon = download(game.icon_url.as_deref().unwrap()).unwrap();
        println!("{}: {} bytes of icon", game.name, icon.len());
        crate::window::icon_from_image(&icon).unwrap();
    }
}
