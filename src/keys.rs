//! The vault key: 32 random bytes, kept in the macOS Keychain, with a printable
//! recovery code. SQLCipher gets it as a raw key, so opening needs no slow KDF.

use std::path::{Path, PathBuf};

use zeroize::Zeroizing;

use crate::R;

pub type Key = Zeroizing<[u8; 32]>;

pub fn home_dir() -> R<PathBuf> {
    if let Some(p) = std::env::var_os("MEVAULT_HOME").filter(|v| !v.is_empty()) {
        return Ok(p.into());
    }
    let home = std::env::var_os("HOME").ok_or("HOME is not set")?;
    Ok(PathBuf::from(home).join("Library/Application Support/mevault"))
}

pub fn generate() -> R<Key> {
    let mut k = Zeroizing::new([0u8; 32]);
    getrandom::getrandom(&mut k[..]).map_err(crate::s)?;
    Ok(k)
}

pub fn hex(k: &Key) -> Zeroizing<String> {
    Zeroizing::new(k.iter().map(|b| format!("{b:02x}")).collect())
}

fn checksum(hex: &str) -> String {
    let h = hex.bytes().fold(0x811c_9dc5u32, |h, b| {
        (h ^ b as u32).wrapping_mul(0x0100_0193)
    });
    format!("{:04x}", (h >> 16) ^ (h & 0xffff))
}

pub fn to_recovery_code(k: &Key) -> Zeroizing<String> {
    let h = hex(k);
    let full = Zeroizing::new(format!("{}{}", *h, checksum(&h)).to_uppercase());
    let groups: Vec<&str> = (0..full.len())
        .step_by(4)
        .map(|i| &full[i..i + 4])
        .collect();
    Zeroizing::new(groups.join("-"))
}

pub fn from_recovery_code(code: &str) -> R<Key> {
    let clean: Zeroizing<String> = Zeroizing::new(
        code.chars()
            .filter(|c| c.is_ascii_alphanumeric())
            .collect::<String>()
            .to_lowercase(),
    );
    if clean.len() != 68 || !clean.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err("A recovery code is 17 groups of 4 characters (0-9, A-F).".into());
    }
    let (h, sum) = clean.split_at(64);
    if checksum(h) != sum {
        return Err("That recovery code has a typo: its check digits do not match.".into());
    }
    let mut k = Zeroizing::new([0u8; 32]);
    for (i, b) in k.iter_mut().enumerate() {
        *b = u8::from_str_radix(&h[i * 2..i * 2 + 2], 16).map_err(crate::s)?;
    }
    Ok(k)
}

const SERVICE: &str = "mevault";

/// Vaults in another MEVAULT_HOME get their own Keychain item.
fn account(home: &Path) -> String {
    if std::env::var_os("MEVAULT_HOME").is_some() {
        format!("vault-key:{}", home.display())
    } else {
        "vault-key".into()
    }
}

/// Debug builds (tests) may read the key from a file. Release builds cannot.
fn dev_key_file() -> Option<PathBuf> {
    if cfg!(debug_assertions) {
        std::env::var_os("MEVAULT_DEV_KEY_FILE").map(Into::into)
    } else {
        None
    }
}

#[cfg(target_os = "macos")]
pub fn load(home: &Path) -> R<Option<Key>> {
    if let Some(f) = dev_key_file() {
        return match std::fs::read_to_string(f) {
            Ok(t) => from_recovery_code(&t).map(Some),
            Err(_) => Ok(None),
        };
    }
    use security_framework::passwords::get_generic_password;
    match get_generic_password(SERVICE, &account(home)) {
        Ok(bytes) => {
            let bytes = Zeroizing::new(bytes);
            let arr: [u8; 32] = bytes
                .as_slice()
                .try_into()
                .map_err(|_| "The Keychain key is damaged.")?;
            Ok(Some(Zeroizing::new(arr)))
        }
        Err(e) if e.code() == -25300 => Ok(None), // errSecItemNotFound
        Err(e) => Err(format!(
            "Could not read the vault key from the Keychain: {e}"
        )),
    }
}

#[cfg(target_os = "macos")]
pub fn save(home: &Path, k: &Key) -> R<()> {
    if let Some(f) = dev_key_file() {
        return std::fs::write(f, to_recovery_code(k).as_bytes()).map_err(crate::s);
    }
    security_framework::passwords::set_generic_password(SERVICE, &account(home), &k[..])
        .map_err(|e| format!("Could not save the vault key to the Keychain: {e}"))
}

/// Remove the key. Without the recovery code, every copy of the vault is then unreadable.
#[cfg(target_os = "macos")]
pub fn delete(home: &Path) -> R<()> {
    if let Some(f) = dev_key_file() {
        return std::fs::remove_file(f).map_err(crate::s);
    }
    match security_framework::passwords::delete_generic_password(SERVICE, &account(home)) {
        Err(e) if e.code() != -25300 => {
            Err(format!("Could not remove the key from the Keychain: {e}"))
        }
        _ => Ok(()),
    }
}

#[cfg(not(target_os = "macos"))]
pub fn delete(_: &Path) -> R<()> {
    let f = dev_key_file().ok_or("mevault only supports macOS for now")?;
    std::fs::remove_file(f).map_err(crate::s)
}

#[cfg(not(target_os = "macos"))]
pub fn load(_: &Path) -> R<Option<Key>> {
    let f = dev_key_file().ok_or("mevault only supports macOS for now")?;
    std::fs::read_to_string(f)
        .map_err(crate::s)
        .and_then(|t| from_recovery_code(&t))
        .map(Some)
}

#[cfg(not(target_os = "macos"))]
pub fn save(_: &Path, k: &Key) -> R<()> {
    let f = dev_key_file().ok_or("mevault only supports macOS for now")?;
    std::fs::write(f, to_recovery_code(k).as_bytes()).map_err(crate::s)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn recovery_round_trip_and_typo() {
        let k = generate().unwrap();
        let code = to_recovery_code(&k);
        assert_eq!(*from_recovery_code(&code).unwrap(), *k);
        let mut bad = code.to_string();
        let flip = if bad.starts_with('A') { "B" } else { "A" };
        bad.replace_range(0..1, flip);
        assert!(from_recovery_code(&bad).is_err());
    }
}
