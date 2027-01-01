//! 配对码留在本机。扩展和桥接程序用两端各自的随机数互相验证，避免把配对码写进 URL。
use hmac::{Hmac, KeyInit, Mac};
use sha2::Sha256;
use std::{
    env, fs,
    io::{self, Write},
    path::PathBuf,
};
use tools_browser::hex;

pub const ORIGIN: &str = "chrome-extension://ccocfnjhmnfkagkjiemlelpllimmgcgm";

pub fn nonce() -> String {
    let mut bytes = [0u8; 16];
    getrandom::fill(&mut bytes).expect("系统随机源不可用");
    hex(&bytes)
}

pub fn valid_hex(s: &str, len: usize) -> bool {
    s.len() == len && s.bytes().all(|b| b.is_ascii_hexdigit())
}

pub fn pairing_key() -> io::Result<(String, bool)> {
    if let Ok(key) = env::var("ZENPIE_BROWSER_KEY") {
        return Ok((check(&key)?, false));
    }
    let home = env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" })
        .ok_or_else(|| io::Error::other("找不到用户目录，请设置 ZENPIE_BROWSER_KEY"))?;
    let dir = PathBuf::from(home).join(".config/zenpie-browser");
    fs::create_dir_all(&dir)?;
    let file = dir.join("pairing-key");
    let mut opts = fs::OpenOptions::new();
    opts.create_new(true).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    match opts.open(&file) {
        Ok(mut f) => {
            let key = format!("{}{}", nonce(), nonce());
            writeln!(f, "{key}")?;
            Ok((key, true))
        }
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
            let meta = fs::symlink_metadata(&file)?;
            if !meta.is_file() || meta.len() > 128 {
                return Err(io::Error::other("配对码文件无效"));
            }
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                if meta.permissions().mode() & 0o077 != 0 {
                    return Err(io::Error::other("配对码文件权限过宽，请改为 0600"));
                }
            }
            Ok((check(&fs::read_to_string(file)?)?, false))
        }
        Err(e) => Err(e),
    }
}

fn check(s: &str) -> io::Result<String> {
    let s = s.trim();
    if !valid_hex(s, 64) {
        return Err(io::Error::other("配对码必须为 64 位十六进制字符串"));
    }
    Ok(s.to_owned())
}

fn mac(key: &str, message: &str) -> Hmac<Sha256> {
    let mut h = Hmac::new_from_slice(key.as_bytes()).expect("HMAC 密钥长度不限");
    h.update(message.as_bytes());
    h
}

pub fn sign(key: &str, message: &str) -> String {
    hex(&mac(key, message).finalize().into_bytes())
}

pub fn verify(key: &str, message: &str, proof: &str) -> bool {
    if !valid_hex(proof, 64) {
        return false;
    }
    let mut bytes = [0u8; 32];
    for (i, byte) in bytes.iter_mut().enumerate() {
        let Ok(b) = u8::from_str_radix(&proof[i * 2..i * 2 + 2], 16) else {
            return false;
        };
        *byte = b;
    }
    mac(key, message).verify_slice(&bytes).is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn proof_is_bound_to_direction_and_both_nonces() {
        let key = nonce();
        let proof = sign(&key, "extension:a:b");
        assert!(verify(&key, "extension:a:b", &proof));
        assert!(!verify(&key, "bridge:a:b", &proof));
        assert!(!verify(&key, "extension:c:b", &proof));
        assert!(!verify("other", "extension:a:b", &proof));
        assert!(!verify(&key, "extension:a:b", "错误"));
    }
}
