//! 内部小工具：哈希、只读文本读取、时间戳、字符串归一化。

use std::fs;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use sha2::{Digest, Sha256};

use crate::model::TokenId;

/// 对若干段字节做带长度前缀的 SHA-256（避免 `ab`+`c` 与 `a`+`bc` 冲突），返回小写十六进制。
pub(crate) fn sha256_hex(parts: &[&[u8]]) -> String {
    let mut hasher = Sha256::new();
    for part in parts {
        hasher.update((part.len() as u64).to_le_bytes());
        hasher.update(part);
    }
    let digest = hasher.finalize();
    let mut out = String::with_capacity(64);
    for byte in digest {
        use std::fmt::Write as _;
        let _ = write!(out, "{byte:02x}");
    }
    out
}

pub(crate) fn unix_ts(time: SystemTime) -> Option<i64> {
    match time.duration_since(UNIX_EPOCH) {
        Ok(dur) => i64::try_from(dur.as_secs()).ok(),
        Err(_) => None,
    }
}

pub(crate) fn file_mtime_ts(meta: &fs::Metadata) -> Option<i64> {
    meta.modified().ok().and_then(unix_ts)
}

/// 只读读取文本文件；超过上限（字节）时报错而不是占用大量内存。非法 UTF-8 用替换字符容错。
pub(crate) fn read_text_capped(path: &Path, max_bytes: u64) -> Result<String, String> {
    let meta = fs::metadata(path).map_err(|err| format!("{}: {err}", path.display()))?;
    if !meta.is_file() {
        return Err(format!("{}: 不是普通文件", path.display()));
    }
    if meta.len() > max_bytes {
        return Err(format!(
            "{}: 文件过大（{} 字节，上限 {max_bytes}）",
            path.display(),
            meta.len()
        ));
    }
    let bytes = fs::read(path).map_err(|err| format!("{}: {err}", path.display()))?;
    let text = String::from_utf8_lossy(&bytes).into_owned();
    Ok(text.strip_prefix('\u{feff}').unwrap_or(&text).to_string())
}

/// 从 action_id / 事件名生成可读标签：去前导 `+`，下划线与点转空格，拆 camelCase。
pub(crate) fn humanize_identifier(id: &str) -> String {
    let id = id.trim().trim_start_matches('+');
    let mut out = String::with_capacity(id.len() + 4);
    let mut prev_lower = false;
    for ch in id.chars() {
        if ch == '_' || ch == '.' || ch == '-' || ch.is_whitespace() {
            if !out.is_empty() && !out.ends_with(' ') {
                out.push(' ');
            }
            prev_lower = false;
            continue;
        }
        if ch.is_uppercase() && prev_lower && !out.is_empty() && !out.ends_with(' ') {
            out.push(' ');
        }
        out.push(ch);
        prev_lower = ch.is_lowercase() || ch.is_ascii_digit();
    }
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// 把 JSON 标量转成字符串（字符串原样、数字/布尔取字面量、null 返回 None）。
pub(crate) fn json_scalar_to_string(value: &serde_json::Value) -> Option<String> {
    match value {
        serde_json::Value::String(s) => Some(s.clone()),
        serde_json::Value::Number(n) => Some(n.to_string()),
        serde_json::Value::Bool(b) => Some(b.to_string()),
        _ => None,
    }
}

/// 路径转字符串用于 `config_paths`（非 UTF-8 用 lossy）。
pub(crate) fn path_string(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

/// 路径是否"同一路径"（Windows 文件系统大小写不敏感；用 lossy 小写字符串比较，不做 canonicalize）。
pub(crate) fn path_eq(a: &Path, b: &Path) -> bool {
    path_string(a).to_lowercase() == path_string(b).to_lowercase()
}

/// 两段动作 Token/修饰键是否相等（顺序无关的集合比较；用于判断"是否仍为默认绑定"）。
pub(crate) fn same_token_set(a: &[TokenId], b: &[TokenId]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut left: Vec<TokenId> = a.to_vec();
    let mut right: Vec<TokenId> = b.to_vec();
    left.sort_unstable();
    right.sort_unstable();
    left.dedup();
    right.dedup();
    left == right
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sha256_is_order_and_boundary_sensitive() {
        let ab_c = sha256_hex(&[b"ab", b"c"]);
        let a_bc = sha256_hex(&[b"a", b"bc"]);
        assert_eq!(ab_c.len(), 64);
        assert_ne!(ab_c, a_bc);
        assert_eq!(ab_c, sha256_hex(&[b"ab", b"c"]));
    }

    #[test]
    fn humanize_handles_camel_and_snake() {
        assert_eq!(humanize_identifier("+move_forward"), "move forward");
        assert_eq!(humanize_identifier("evtFooBar"), "evt Foo Bar");
        assert_eq!(
            humanize_identifier("mymod.ability_one"),
            "mymod ability one"
        );
    }
}
