//! 采集模式偏好（`capture-prefs.json`）的读取、校验与原子写入。
//!
//! 规范：[docs/12-capture-privilege-modes.md](../../../docs/12-capture-privilege-modes.md) §3。
//!
//! 安全要点：
//! - 只读写固定目录下的固定文件名 `capture-prefs.json`，不接受外部路径；
//! - 只解析 `captureMode` / `consentSchema` 两个字段，未知字段忽略（向前兼容）；
//! - 文件缺失、损坏、超限、schema 变化时都**只会让程序更少提权**：
//!   生效模式一律回落到 [`CaptureMode::Standard`]，绝不默认 `full`；
//! - 不记录文件内容，错误信息只描述分类，不回显原始 JSON。

use std::io::Write;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// 当前同意书 schema 版本；与配置里的 `consentSchema` 不一致时重新征询用户。
pub const CONSENT_SCHEMA: u32 = 1;

/// 配置文件大小上限（64 KiB）：超过一律视为损坏，避免异常输入。
const MAX_PREFS_BYTES: u64 = 64 * 1024;
/// 配置文件名（固定，不接受调用方指定）。
const PREFS_FILE: &str = "capture-prefs.json";
/// 同目录临时文件名（写入后原子 rename）。
const PREFS_TMP_FILE: &str = "capture-prefs.json.tmp";

/// 采集组件权限模式。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CaptureMode {
    /// 管理员权限采集（计划任务 / UAC）。
    Full,
    /// 普通权限采集（默认；不弹 UAC）。
    Standard,
}

/// 落盘的偏好内容。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CapturePrefs {
    /// 用户选择的采集模式。
    pub capture_mode: CaptureMode,
    /// 写入时的同意书 schema 版本（见 [`CONSENT_SCHEMA`]）。
    pub consent_schema: u32,
}

impl CapturePrefs {
    /// 用当前 schema 版本构造一份偏好。
    pub fn new(capture_mode: CaptureMode) -> Self {
        Self {
            capture_mode,
            consent_schema: CONSENT_SCHEMA,
        }
    }
}

/// [`read_prefs`] / [`parse_prefs_bytes`] 的解析结果。
#[derive(Clone, Debug, PartialEq)]
pub enum PrefsLoad {
    /// 文件存在且完全合法。
    Configured(CapturePrefs),
    /// 文件不存在（首次启动 / 用户删掉了）。
    Missing,
    /// 非法 UTF-8 / 非法 JSON / 字段类型错误 / 未知模式 / 超过 64 KiB。
    Corrupt(String),
    /// 结构合法，但 `consentSchema` 不是当前版本。
    SchemaChanged { found: u32 },
}

/// 启动时使用的偏好状态（含派生标志，避免调用方重复判断）。
#[derive(Clone, Debug)]
pub struct CapturePrefsState {
    /// 原始解析结果。
    pub load: PrefsLoad,
    /// 是否需要弹出一次采集模式选择（缺失 / 损坏 / schema 变化）。
    pub needs_consent: bool,
    /// 配置是否损坏（损坏时不得提权）。
    pub corrupt: bool,
}

impl CapturePrefsState {
    /// 由解析结果派生状态。
    pub fn from_load(load: PrefsLoad) -> Self {
        let needs_consent = matches!(
            &load,
            PrefsLoad::Missing | PrefsLoad::Corrupt(_) | PrefsLoad::SchemaChanged { .. }
        );
        let corrupt = matches!(&load, PrefsLoad::Corrupt(_));
        Self {
            load,
            needs_consent,
            corrupt,
        }
    }

    /// 读取 `dir/capture-prefs.json` 并派生状态。
    pub fn load_from_dir(dir: &Path) -> Self {
        Self::from_load(read_prefs(dir))
    }

    /// 落盘且仍可信的偏好模式；缺失/损坏/schema 变化时为 `None`。
    ///
    /// 注：[`PrefsLoad::SchemaChanged`] 只带 `found`，不带旧模式，因此这里返回
    /// `None`，由 [`Self::effective_mode`] 安全回落到普通采集。
    pub fn persisted_mode(&self) -> Option<CaptureMode> {
        match &self.load {
            PrefsLoad::Configured(prefs) => Some(prefs.capture_mode),
            PrefsLoad::Missing | PrefsLoad::Corrupt(_) | PrefsLoad::SchemaChanged { .. } => None,
        }
    }

    /// 本次进程实际应采用的模式：无配置 / 损坏一律普通采集，绝不默认完整采集。
    pub fn effective_mode(&self) -> CaptureMode {
        self.persisted_mode().unwrap_or(CaptureMode::Standard)
    }
}

/// 偏好文件路径：`dir/capture-prefs.json`。
pub fn prefs_path(dir: &Path) -> PathBuf {
    dir.join(PREFS_FILE)
}

/// 纯函数：解析文件字节（不碰文件系统，便于穷举测试）。
pub fn parse_prefs_bytes(bytes: &[u8]) -> PrefsLoad {
    if bytes.len() as u64 > MAX_PREFS_BYTES {
        return PrefsLoad::Corrupt(format!(
            "采集模式配置超过 {} KiB 上限",
            MAX_PREFS_BYTES / 1024
        ));
    }
    // 容忍手写/记事本保存时可能出现的 UTF-8 BOM；其余非 UTF-8 一律视为损坏。
    let bytes = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF][..]).unwrap_or(bytes);
    let Ok(text) = std::str::from_utf8(bytes) else {
        return PrefsLoad::Corrupt("采集模式配置不是合法的 UTF-8 文本".to_string());
    };
    let prefs: CapturePrefs = match serde_json::from_str(text) {
        Ok(prefs) => prefs,
        Err(err) => {
            let kind = match err.classify() {
                serde_json::error::Category::Io => "读取错误",
                serde_json::error::Category::Syntax => "JSON 语法错误",
                serde_json::error::Category::Data => "字段类型或取值错误",
                serde_json::error::Category::Eof => "内容不完整",
            };
            return PrefsLoad::Corrupt(format!("采集模式配置无效（{kind}）"));
        }
    };
    if prefs.consent_schema != CONSENT_SCHEMA {
        return PrefsLoad::SchemaChanged {
            found: prefs.consent_schema,
        };
    }
    PrefsLoad::Configured(prefs)
}

/// 读取 `dir/capture-prefs.json`。
///
/// 先看元数据再读内容：超过 64 KiB 的文件直接判损坏，不读进内存。
pub fn read_prefs(dir: &Path) -> PrefsLoad {
    let path = prefs_path(dir);
    let meta = match std::fs::metadata(&path) {
        Ok(meta) => meta,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return PrefsLoad::Missing,
        Err(_) => return PrefsLoad::Corrupt("无法读取采集模式配置".to_string()),
    };
    if !meta.is_file() {
        return PrefsLoad::Corrupt("采集模式配置不是普通文件".to_string());
    }
    if meta.len() > MAX_PREFS_BYTES {
        return PrefsLoad::Corrupt(format!(
            "采集模式配置超过 {} KiB 上限",
            MAX_PREFS_BYTES / 1024
        ));
    }
    match std::fs::read(&path) {
        Ok(bytes) => parse_prefs_bytes(&bytes),
        // 检查与读取之间文件被删：按缺失处理（下次启动会重新征询）。
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => PrefsLoad::Missing,
        Err(_) => PrefsLoad::Corrupt("无法读取采集模式配置".to_string()),
    }
}

/// 原子写入 `dir/capture-prefs.json`。
///
/// 流程：`create_dir_all` → 同目录 `capture-prefs.json.tmp` 写入并 `sync_all`
/// → `rename` 覆盖目标。任何一步失败都不留半截 JSON，也不留 `.tmp` 残留。
/// 写前不读取旧文件（用户的选择直接覆盖）。
pub fn write_prefs(dir: &Path, prefs: &CapturePrefs) -> Result<(), String> {
    std::fs::create_dir_all(dir).map_err(|err| format!("无法创建配置目录：{err}"))?;

    let mut json =
        serde_json::to_vec_pretty(prefs).map_err(|err| format!("生成采集模式配置失败：{err}"))?;
    json.push(b'\n');

    let target = prefs_path(dir);
    let tmp = dir.join(PREFS_TMP_FILE);

    let write_tmp = || -> std::io::Result<()> {
        let mut file = std::fs::File::create(&tmp)?;
        file.write_all(&json)?;
        file.sync_all()?;
        Ok(())
    };
    if let Err(err) = write_tmp() {
        let _ = std::fs::remove_file(&tmp);
        return Err(format!("写入采集模式配置失败：{err}"));
    }
    if let Err(err) = std::fs::rename(&tmp, &target) {
        let _ = std::fs::remove_file(&tmp);
        return Err(format!("替换采集模式配置失败：{err}"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    /// 每个测试一个独立临时目录，避免并行测试互相踩。
    fn temp_dir(tag: &str) -> PathBuf {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let unique = format!(
            "hp-capture-prefs-{}-{}-{tag}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        );
        let dir = std::env::temp_dir().join(unique);
        std::fs::create_dir_all(&dir).expect("创建临时目录");
        dir
    }

    fn cleanup(dir: &Path) {
        let _ = std::fs::remove_dir_all(dir);
    }

    fn configured_bytes(mode: &str, schema: u32) -> Vec<u8> {
        format!("{{\"captureMode\":\"{mode}\",\"consentSchema\":{schema}}}").into_bytes()
    }

    #[test]
    fn prefs_path_uses_fixed_file_name() {
        let dir = Path::new("data");
        assert_eq!(prefs_path(dir), dir.join("capture-prefs.json"));
        assert_eq!(
            prefs_path(dir).file_name().unwrap(),
            std::ffi::OsStr::new("capture-prefs.json")
        );
    }

    #[test]
    fn missing_file_needs_consent_and_falls_back_to_standard() {
        let dir = temp_dir("missing");
        let state = CapturePrefsState::load_from_dir(&dir);
        assert_eq!(state.load, PrefsLoad::Missing);
        assert!(state.needs_consent);
        assert!(!state.corrupt);
        assert_eq!(state.persisted_mode(), None);
        assert_eq!(state.effective_mode(), CaptureMode::Standard);
        cleanup(&dir);
    }

    #[test]
    fn valid_full_and_standard_round_trip() {
        for mode in [CaptureMode::Full, CaptureMode::Standard] {
            let dir = temp_dir("roundtrip");
            let prefs = CapturePrefs::new(mode);
            write_prefs(&dir, &prefs).expect("写入偏好");

            let state = CapturePrefsState::load_from_dir(&dir);
            assert_eq!(
                state.load,
                PrefsLoad::Configured(CapturePrefs {
                    capture_mode: mode,
                    consent_schema: CONSENT_SCHEMA,
                })
            );
            assert!(!state.needs_consent);
            assert!(!state.corrupt);
            assert_eq!(state.persisted_mode(), Some(mode));
            assert_eq!(state.effective_mode(), mode);
            cleanup(&dir);
        }
    }

    #[test]
    fn write_format_is_pretty_json_with_trailing_newline() {
        let dir = temp_dir("format");
        write_prefs(&dir, &CapturePrefs::new(CaptureMode::Full)).unwrap();
        let text = std::fs::read_to_string(prefs_path(&dir)).unwrap();
        assert_eq!(
            text,
            "{\n  \"captureMode\": \"full\",\n  \"consentSchema\": 1\n}\n"
        );
        // 无 BOM
        assert!(!text.as_bytes().starts_with(&[0xEF, 0xBB, 0xBF]));
        cleanup(&dir);
    }

    #[test]
    fn unknown_fields_are_ignored() {
        let load = parse_prefs_bytes(
            br#"{"captureMode":"full","consentSchema":1,"future":{"a":1},"note":"x"}"#,
        );
        assert_eq!(
            load,
            PrefsLoad::Configured(CapturePrefs {
                capture_mode: CaptureMode::Full,
                consent_schema: 1,
            })
        );
    }

    #[test]
    fn missing_fields_are_corrupt() {
        for raw in [
            &br#"{"captureMode":"full"}"#[..],
            &br#"{"consentSchema":1}"#[..],
            &br#"{}"#[..],
        ] {
            let load = parse_prefs_bytes(raw);
            assert!(
                matches!(load, PrefsLoad::Corrupt(_)),
                "缺失字段应判损坏：{raw:?}"
            );
            let state = CapturePrefsState::from_load(load);
            assert!(state.needs_consent && state.corrupt);
            assert_eq!(state.effective_mode(), CaptureMode::Standard);
        }
    }

    #[test]
    fn wrong_field_types_are_corrupt() {
        for raw in [
            &br#"{"captureMode":1,"consentSchema":1}"#[..],
            &br#"{"captureMode":"full","consentSchema":"1"}"#[..],
            &br#"{"captureMode":null,"consentSchema":1}"#[..],
            &br#"{"captureMode":"full","consentSchema":-1}"#[..],
            &br#"{"captureMode":"full","consentSchema":1.5}"#[..],
        ] {
            assert!(
                matches!(parse_prefs_bytes(raw), PrefsLoad::Corrupt(_)),
                "字段类型错误应判损坏：{raw:?}"
            );
        }
    }

    #[test]
    fn unknown_capture_mode_is_corrupt() {
        for raw in [
            &br#"{"captureMode":"turbo","consentSchema":1}"#[..],
            &br#"{"captureMode":"Full","consentSchema":1}"#[..],
            &br#"{"captureMode":"","consentSchema":1}"#[..],
        ] {
            assert!(
                matches!(parse_prefs_bytes(raw), PrefsLoad::Corrupt(_)),
                "未知模式应判损坏：{raw:?}"
            );
        }
    }

    #[test]
    fn invalid_json_and_utf8_are_corrupt() {
        for raw in [
            &b"{not json"[..],
            b"",
            b"null",
            b"[]",
            b"{\"captureMode\":\"full\",\"consentSchema\":1",
            &[0xFF, 0xFE, 0x00, 0xD8],
        ] {
            assert!(
                matches!(parse_prefs_bytes(raw), PrefsLoad::Corrupt(_)),
                "非法 JSON/UTF-8 应判损坏：{raw:?}"
            );
        }
    }

    #[test]
    fn utf8_bom_is_tolerated() {
        let mut bytes = vec![0xEF, 0xBB, 0xBF];
        bytes.extend_from_slice(&configured_bytes("standard", 1));
        assert_eq!(
            parse_prefs_bytes(&bytes),
            PrefsLoad::Configured(CapturePrefs {
                capture_mode: CaptureMode::Standard,
                consent_schema: 1,
            })
        );
    }

    #[test]
    fn schema_change_requests_consent_without_corrupt_flag() {
        let load = parse_prefs_bytes(&configured_bytes("full", 2));
        assert_eq!(load, PrefsLoad::SchemaChanged { found: 2 });
        let state = CapturePrefsState::from_load(load);
        assert!(state.needs_consent);
        assert!(!state.corrupt);
        // `SchemaChanged` 不携带旧模式，按安全策略回落普通采集（绝不默认完整采集）。
        assert_eq!(state.persisted_mode(), None);
        assert_eq!(state.effective_mode(), CaptureMode::Standard);
    }

    #[test]
    fn oversized_bytes_are_corrupt() {
        let mut bytes = vec![b' '; MAX_PREFS_BYTES as usize + 1];
        // 内容本身可能合法，但超过上限必须先判损坏。
        bytes[0] = b'{';
        let load = parse_prefs_bytes(&bytes);
        match load {
            PrefsLoad::Corrupt(reason) => assert!(reason.contains("上限"), "{reason}"),
            other => panic!("超大文件应判损坏，实际：{other:?}"),
        }
        // 恰好等于上限不算超限（由 JSON 语法决定是否合法）。
        let at_limit = vec![b' '; MAX_PREFS_BYTES as usize];
        match parse_prefs_bytes(&at_limit) {
            PrefsLoad::Corrupt(reason) => assert!(!reason.contains("上限"), "{reason}"),
            other => panic!("64 KiB 空白不应因大小判损坏：{other:?}"),
        }
    }

    #[test]
    fn oversized_file_on_disk_is_corrupt_without_reading() {
        let dir = temp_dir("oversized");
        let path = prefs_path(&dir);
        std::fs::write(&path, vec![b' '; MAX_PREFS_BYTES as usize + 1]).unwrap();
        match read_prefs(&dir) {
            PrefsLoad::Corrupt(reason) => assert!(reason.contains("上限"), "{reason}"),
            other => panic!("超大文件应判损坏，实际：{other:?}"),
        }
        cleanup(&dir);
    }

    #[test]
    fn atomic_write_leaves_no_tmp_file() {
        let dir = temp_dir("atomic");
        for mode in [CaptureMode::Standard, CaptureMode::Full] {
            write_prefs(&dir, &CapturePrefs::new(mode)).unwrap();
            assert!(!dir.join(PREFS_TMP_FILE).exists(), "写入后不应残留临时文件");
            assert!(prefs_path(&dir).is_file());
            assert_eq!(
                CapturePrefsState::load_from_dir(&dir).persisted_mode(),
                Some(mode)
            );
        }
        cleanup(&dir);
    }

    #[test]
    fn write_creates_missing_directories() {
        let dir = temp_dir("nested").join("a").join("b");
        write_prefs(&dir, &CapturePrefs::new(CaptureMode::Full)).unwrap();
        assert!(prefs_path(&dir).is_file());
        cleanup(dir.parent().unwrap().parent().unwrap());
    }

    #[test]
    fn from_load_derives_flags() {
        let configured = CapturePrefsState::from_load(PrefsLoad::Configured(CapturePrefs::new(
            CaptureMode::Full,
        )));
        assert!(!configured.needs_consent && !configured.corrupt);
        assert_eq!(configured.effective_mode(), CaptureMode::Full);

        let corrupt = CapturePrefsState::from_load(PrefsLoad::Corrupt("坏文件".to_string()));
        assert!(corrupt.needs_consent && corrupt.corrupt);
        assert_eq!(corrupt.effective_mode(), CaptureMode::Standard);
    }

    #[test]
    fn non_file_at_prefs_path_is_corrupt() {
        let dir = temp_dir("dir-as-file");
        std::fs::create_dir_all(prefs_path(&dir)).unwrap();
        assert!(matches!(read_prefs(&dir), PrefsLoad::Corrupt(_)));
        cleanup(&dir);
    }
}
