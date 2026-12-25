//! 自主能力共用的底层文件工具：私有权限（0700/0600）、原子写、JSONL 追加、
//! sha256 摘要、字符截断与 id 路径组件校验。所有函数接收显式路径或纯字符串，
//! 不隐式依赖全局状态，方便用临时目录直接单测。

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};

use serde::de::DeserializeOwned;
use serde::Serialize;
use sha2::{Digest, Sha256};

pub(crate) fn sha256_hex(input: &str) -> String {
    sha256_bytes_hex(input.as_bytes())
}

pub(crate) fn sha256_bytes_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut out = String::with_capacity(64);
    for b in digest {
        use std::fmt::Write as _;
        let _ = write!(out, "{b:02x}");
    }
    out
}

pub(crate) fn hash16_hex(input: &str) -> String {
    sha256_hex(input)[..16].to_string()
}

pub(crate) fn autonomy_root() -> Result<PathBuf, String> {
    let home = crate::platform::home_dir().ok_or_else(|| "no home dir".to_string())?;
    let dir = home.join(".nezha").join("autonomy");
    ensure_private_dir(&dir)?;
    Ok(dir)
}

pub(crate) fn write_text_atomic(path: &Path, content: &str) -> Result<(), String> {
    if let Some(dir) = path.parent() {
        ensure_private_dir(dir)?;
    }
    crate::storage::atomic_write(path, content)?;
    ensure_private_file(path)
}

pub(crate) fn read_json_from<T: DeserializeOwned>(path: &Path, default: T) -> T {
    match fs::read_to_string(path) {
        Ok(raw) => serde_json::from_str(&raw).unwrap_or(default),
        Err(_) => default,
    }
}

/// 校验 id 字段可以安全地放进 JSONL 信封或后续拼接子目录名（拒绝路径分隔符、`..`、控制符）。
pub(crate) fn validate_id_component(value: &str) -> Result<&str, String> {
    if value.is_empty() {
        return Err("id must not be empty".to_string());
    }
    if value.trim() != value {
        return Err("id must not have leading/trailing whitespace".to_string());
    }
    if value.chars().count() > 128 {
        return Err("id exceeds 128 chars".to_string());
    }
    if value.contains('/') || value.contains('\\') || value.contains("..") {
        return Err("id contains forbidden path characters".to_string());
    }
    if value.chars().any(|c| c.is_control()) {
        return Err("id contains control characters".to_string());
    }
    Ok(value)
}

/// 按 Unicode 字符数截断（不切断多字节中文），返回 `(截断后文本, 是否发生过截断)`。
pub(crate) fn truncate_chars(input: &str, max_chars: usize) -> (String, bool) {
    let mut iter = input.chars();
    let out: String = iter.by_ref().take(max_chars).collect();
    let truncated = iter.next().is_some();
    (out, truncated)
}

pub(crate) fn ensure_private_dir(path: &Path) -> Result<(), String> {
    fs::create_dir_all(path).map_err(|e| format!("create dir {}: {e}", path.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o700))
            .map_err(|e| format!("chmod 0700 {}: {e}", path.display()))?;
    }
    Ok(())
}

pub(crate) fn ensure_private_file(path: &Path) -> Result<(), String> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o600))
            .map_err(|e| format!("chmod 0600 {}: {e}", path.display()))?;
    }
    #[cfg(not(unix))]
    let _ = path;
    Ok(())
}

pub(crate) fn write_json_atomic<T: Serialize>(path: &Path, value: &T) -> Result<(), String> {
    if let Some(dir) = path.parent() {
        ensure_private_dir(dir)?;
    }
    let raw = serde_json::to_string_pretty(value).map_err(|e| e.to_string())?;
    crate::storage::atomic_write(path, &raw)?;
    ensure_private_file(path)?;
    Ok(())
}

/// 追加一行紧凑 JSON（自带 `\n` 并 flush）。用于低频小文件与单测试；
/// 高频 telemetry 写入走后台单写线程调用它，天然无多线程交叉写。
pub(crate) fn append_jsonl_line<T: Serialize>(path: &Path, value: &T) -> Result<(), String> {
    if let Some(dir) = path.parent() {
        ensure_private_dir(dir)?;
    }
    let mut line = serde_json::to_string(value).map_err(|e| e.to_string())?;
    line.push('\n');
    let mut options = OpenOptions::new();
    options.create(true).append(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options
        .open(path)
        .map_err(|e| format!("open {}: {e}", path.display()))?;
    file.write_all(line.as_bytes())
        .map_err(|e| format!("write {}: {e}", path.display()))?;
    file.flush().map_err(|e| format!("flush {}: {e}", path.display()))?;
    ensure_private_file(path)?;
    Ok(())
}

#[cfg(test)]
pub(crate) mod test_support {
    use super::*;
    use std::path::PathBuf;

    pub(crate) struct TempDirGuard {
        pub path: PathBuf,
    }

    pub(crate) fn temp_dir(tag: &str) -> TempDirGuard {
        let path = std::env::temp_dir().join(format!(
            "nezha-test-{tag}-{}-{}",
            std::process::id(),
            uuid::Uuid::new_v4()
        ));
        fs::create_dir_all(&path).expect("create temp test dir");
        TempDirGuard { path }
    }

    impl Drop for TempDirGuard {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.path);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::test_support::{temp_dir, TempDirGuard};
    use super::*;
    use serde_json::{json, Value};
    use std::path::PathBuf;

    #[test]
    fn atomic_json_roundtrip_no_tmp_left() {
        let tmp = temp_dir("store-atomic");
        let file = tmp.path.join("nested").join("data.json");
        write_json_atomic(&file, &json!({"name": "分流", "count": 3})).unwrap();
        let raw = fs::read_to_string(&file).unwrap();
        let parsed: Value = serde_json::from_str(&raw).unwrap();
        assert_eq!(parsed["name"], "分流");
        assert_eq!(parsed["count"], 3);
        let entries: Vec<_> = fs::read_dir(file.parent().unwrap())
            .unwrap()
            .flatten()
            .collect();
        assert_eq!(entries.len(), 1, "only target file, no leftover tmp files");
    }

    #[test]
    fn private_permissions_0700_0600() {
        let tmp = temp_dir("store-perm");
        let dir = tmp.path.join("private");
        ensure_private_dir(&dir).unwrap();
        let file = dir.join("secret.json");
        write_json_atomic(&file, &json!({"ok": true})).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let dir_mode = fs::metadata(&dir).unwrap().permissions().mode() & 0o777;
            let file_mode = fs::metadata(&file).unwrap().permissions().mode() & 0o777;
            assert_eq!(dir_mode, 0o700);
            assert_eq!(file_mode, 0o600);
        }
    }

    #[test]
    fn append_jsonl_multiple_lines_valid() {
        let tmp = temp_dir("store-jsonl");
        let file = tmp.path.join("events.jsonl");
        append_jsonl_line(&file, &json!({"i": 1, "text": "第一行"})).unwrap();
        append_jsonl_line(&file, &json!({"i": 2, "text": "第二行\n含换行"})).unwrap();
        append_jsonl_line(&file, &json!({"i": 3})).unwrap();
        let raw = fs::read_to_string(&file).unwrap();
        let lines: Vec<&str> = raw.lines().collect();
        assert_eq!(lines.len(), 3);
        for line in lines {
            let _: Value = serde_json::from_str(line).expect("each line valid JSON");
        }
    }

    #[test]
    fn reject_unsafe_id_components() {
        for bad in ["", "  ", "../escape", "a/b", "a\\b", "foo..bar", "a\nb", &"x".repeat(129)] {
            assert!(validate_id_component(bad).is_err(), "should reject {bad:?}");
        }
        assert_eq!(
            validate_id_component("82d5516a-83e1-4ec2-9b4c-88c83da3e4a8").unwrap(),
            "82d5516a-83e1-4ec2-9b4c-88c83da3e4a8"
        );
    }

    #[test]
    fn temp_dir_drop_removes_directory() {
        let path: PathBuf;
        {
            let guard: TempDirGuard = temp_dir("store-drop");
            fs::write(guard.path.join("marker.txt"), b"hello").unwrap();
            path = guard.path.clone();
            assert!(path.exists());
        }
        assert!(!path.exists(), "TempDirGuard drop must clean directory");
    }

    #[test]
    fn truncate_chars_handles_cjk_boundaries() {
        let (s, was) = truncate_chars("中文分流abc", 4);
        assert_eq!(s, "中文分流");
        assert!(was);
        let (s2, was2) = truncate_chars("短文本", 10);
        assert_eq!(s2, "短文本");
        assert!(!was2);
    }

    #[test]
    fn sha256_hex_matches_known_vector_and_truncates_16() {
        assert_eq!(
            sha256_hex("abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert_eq!(hash16_hex("abc"), "ba7816bf8f01cfea");
    }

    #[test]
    fn write_text_and_read_json_atomic_roundtrip() {
        let tmp = temp_dir("store-text");
        let txt = tmp.path.join("sub").join("a.md");
        write_text_atomic(&txt, "第一版\n").unwrap();
        assert_eq!(fs::read_to_string(&txt).unwrap(), "第一版\n");
        let jp = tmp.path.join("sub").join("a.json");
        write_json_atomic(&jp, &json!({"x": 7})).unwrap();
        assert_eq!(read_json_from::<Value>(&jp, json!({}))["x"], json!(7));
        assert_eq!(
            read_json_from::<Value>(&tmp.path.join("missing.json"), json!({"d": 1}))["d"],
            json!(1)
        );
    }
}
