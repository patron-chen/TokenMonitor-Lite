use std::{fs, path::Path, ptr};

use serde::{Deserialize, Serialize};
use tauri::Url;
use windows_sys::Win32::{
    Foundation::LocalFree,
    Security::Cryptography::{
        BCryptGenRandom, CryptProtectData, CryptUnprotectData, BCRYPT_USE_SYSTEM_PREFERRED_RNG,
        CRYPTPROTECT_UI_FORBIDDEN, CRYPT_INTEGER_BLOB,
    },
};

use super::data::label;

pub(crate) const INTERVALS: [u64; 4] = [0, 600_000, 1_200_000, 1_800_000];

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Binding
{
    pub url: String,
    pub hub_id: String,
    pub secret: String,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Profile
{
    pub id: String,
    pub name: String,
    #[serde(flatten)]
    pub binding: Binding,
    pub share_titles: bool,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Config
{
    pub device_id: String,
    pub device_name: String,
    pub interval_ms: u64,
    pub active: Option<String>,
    pub profiles: Vec<Profile>,
    pub revocations: Vec<Binding>,
}

impl Config
{
    pub fn load(root: &Path) -> Result<Self, String>
    {
        match fs::read(root.join("sync.json"))
        {
            Ok(bytes) => serde_json::from_slice(&bytes).map_err(|_| "settingsUnreadable".into()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Self::fresh(),
            Err(_) => Err("settingsUnreadable".into()),
        }
    }

    pub fn fresh() -> Result<Self, String>
    {
        let device_name = std::env::var("COMPUTERNAME").ok().map(|name| label(&name, 120))
            .filter(|name| !name.is_empty()).unwrap_or_else(|| "Windows".to_string());
        Ok(Self {
            device_id: random_id()?, device_name, interval_ms: 0, active: None,
            profiles: Vec::new(), revocations: Vec::new(),
        })
    }

    pub fn save(&self, root: &Path) -> Result<(), String>
    {
        let bytes = serde_json::to_vec(self).map_err(|_| "saveFailed")?;
        write(root, "sync.json", &bytes).map_err(|_| "saveFailed".into())
    }

    pub fn active(&self) -> Option<&Profile>
    {
        self.active.as_deref().and_then(|id| self.profiles.iter().find(|profile| profile.id == id))
    }

    pub fn stop_sharing(&mut self)
    {
        if let Some(profile) = self.profiles.iter_mut().find(|profile| Some(&profile.id) == self.active.as_ref())
        {
            if profile.share_titles
            {
                self.revocations.push(profile.binding.clone());
                profile.share_titles = false;
            }
        }
    }
}

pub(crate) fn write(root: &Path, name: &str, bytes: &[u8]) -> std::io::Result<()>
{
    let temp = root.join(format!("{name}.tmp"));
    fs::write(&temp, bytes)?;
    fs::rename(temp, root.join(name))
}

pub(crate) fn url(value: &str) -> Result<String, String>
{
    let url: Url = value.trim().parse().map_err(|_| "invalidUrl")?;
    if url.scheme() != "https" || url.host().is_none() || !url.username().is_empty() || url.password().is_some()
        || url.path() != "/" || url.query().is_some() || url.fragment().is_some()
    {
        return Err("invalidUrl".into());
    }
    Ok(url.origin().ascii_serialization())
}

pub(crate) fn validate_secret(value: &str) -> Result<(), String>
{
    if (16..=256).contains(&value.len()) && value.bytes().all(|ch| (0x21..=0x7e).contains(&ch))
    {
        Ok(())
    }
    else { Err("invalidSecret".into()) }
}

pub(crate) fn random_id() -> Result<String, String>
{
    let mut bytes = [0u8; 16];
    // CNG uses the system RNG when the algorithm handle is null.
    let status = unsafe {
        BCryptGenRandom(ptr::null_mut(), bytes.as_mut_ptr(), bytes.len() as u32, BCRYPT_USE_SYSTEM_PREFERRED_RNG)
    };
    if status != 0 { return Err("credentialsUnavailable".into()); }
    Ok(encode(&bytes))
}

pub(crate) fn protect(value: &str) -> Result<String, String>
{
    let mut bytes = value.as_bytes().to_vec();
    let result = crypt(&mut bytes, true).map(|bytes| encode(&bytes));
    bytes.fill(0);
    result
}

pub(crate) fn unprotect(encoded: &str) -> Result<String, String>
{
    if encoded.len() % 2 != 0 || !encoded.bytes().all(|ch| ch.is_ascii_hexdigit())
    {
        return Err("credentialsUnavailable".into());
    }
    let mut bytes = (0..encoded.len()).step_by(2)
        .map(|index| u8::from_str_radix(&encoded[index..index + 2], 16).expect("hex")).collect::<Vec<_>>();
    String::from_utf8(crypt(&mut bytes, false)?).map_err(|_| "credentialsUnavailable".into())
}

fn crypt(bytes: &mut [u8], protect: bool) -> Result<Vec<u8>, String>
{
    let input = CRYPT_INTEGER_BLOB { cbData: bytes.len() as u32, pbData: bytes.as_mut_ptr() };
    let mut output = CRYPT_INTEGER_BLOB::default();
    // DPAPI allocates the output; release it with LocalFree after copying.
    unsafe {
        let ok = if protect
        {
            CryptProtectData(&input, ptr::null(), ptr::null(), ptr::null(), ptr::null(), CRYPTPROTECT_UI_FORBIDDEN, &mut output)
        }
        else
        {
            CryptUnprotectData(&input, ptr::null_mut(), ptr::null(), ptr::null(), ptr::null(), CRYPTPROTECT_UI_FORBIDDEN, &mut output)
        };
        if ok == 0 { return Err("credentialsUnavailable".into()); }
        let protected = std::slice::from_raw_parts_mut(output.pbData, output.cbData as usize);
        let result = protected.to_vec();
        protected.fill(0);
        LocalFree(output.pbData.cast());
        Ok(result)
    }
}

pub(super) fn encode(bytes: &[u8]) -> String
{
    use std::fmt::Write;
    let mut value = String::with_capacity(bytes.len() * 2);
    for byte in bytes { write!(value, "{byte:02x}").expect("hex"); }
    value
}

#[cfg(test)]
mod tests
{
    use super::*;

    #[test]
    fn requires_a_tls_origin_and_a_printable_secret()
    {
        assert_eq!(url(" https://EXAMPLE.org/ ").unwrap(), "https://example.org");
        for url_text in ["http://example.org", "https://example.org/path", "https://example.org/?x=1",
            "https://user:password@example.org", "https://example.org/#fragment"]
        {
            assert!(url(url_text).is_err(), "{url_text}");
        }
        assert!(validate_secret("a-valid-test-secret").is_ok());
        assert!(validate_secret("no-newline-allowed\n").is_err());
    }

    #[test]
    fn dpapi_round_trips_a_hub_key()
    {
        let key = "local-test-key-only";
        let ciphertext = protect(key).unwrap();
        assert!(!ciphertext.contains(key));
        assert_eq!(unprotect(&ciphertext).unwrap(), key);
    }
}
