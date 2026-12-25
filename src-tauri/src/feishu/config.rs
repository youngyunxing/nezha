//! 飞书私有落盘（`~/.nezha/channels/feishu/`：目录 0700、文件 0600）：config / bindings / dedup / state。
//! 凭证只写此目录，绝不写 `AppSettings` 或 telemetry。

use std::collections::{HashSet, VecDeque};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::autonomy::store::{
    ensure_private_dir, ensure_private_file, read_json_from, write_json_atomic,
};

use super::model::{clean_id_list, normalize_feishu_domain, FeishuBindingRecord, FeishuConfig};

pub(crate) fn feishu_dir_in(home: &Path) -> PathBuf {
    home.join(".nezha").join("channels").join("feishu")
}

pub(crate) fn feishu_dir_prod() -> Result<PathBuf, String> {
    let home = crate::platform::home_dir().ok_or_else(|| "no home dir".to_string())?;
    let dir = feishu_dir_in(&home);
    ensure_private_dir(&dir)?;
    Ok(dir)
}

fn write_private_json<T: Serialize>(path: &Path, value: &T) -> Result<(), String> {
    write_json_atomic(path, value)?;
    ensure_private_file(path)
}

pub(crate) fn load_config_in(dir: &Path) -> FeishuConfig {
    let mut cfg: FeishuConfig = read_json_from(&dir.join("config.json"), FeishuConfig::default());
    cfg.domain = normalize_feishu_domain(&cfg.domain);
    cfg.allowed_user_open_ids = clean_id_list(&cfg.allowed_user_open_ids);
    cfg.allowed_chat_ids = clean_id_list(&cfg.allowed_chat_ids);
    cfg
}

pub(crate) fn save_config_in(dir: &Path, cfg: &FeishuConfig) -> Result<(), String> {
    ensure_private_dir(dir)?;
    write_private_json(&dir.join("config.json"), cfg)
}

#[derive(Serialize, Deserialize, Default)]
struct BindingsFile {
    #[serde(default = "one_v")]
    v: u32,
    #[serde(default)]
    items: Vec<FeishuBindingRecord>,
}

fn one_v() -> u32 {
    1
}

pub(crate) fn load_bindings_in(dir: &Path) -> Vec<FeishuBindingRecord> {
    read_json_from::<BindingsFile>(&dir.join("bindings.json"), BindingsFile { v: 1, items: Vec::new() }).items
}

pub(crate) fn save_bindings_in(dir: &Path, items: &[FeishuBindingRecord]) -> Result<(), String> {
    ensure_private_dir(dir)?;
    write_private_json(&dir.join("bindings.json"), &BindingsFile { v: 1, items: items.to_vec() })
}

pub(crate) fn upsert_binding_in(dir: &Path, item: FeishuBindingRecord) -> Result<Vec<FeishuBindingRecord>, String> {
    let mut items = load_bindings_in(dir);
    items.retain(|b| b.binding_key != item.binding_key);
    items.push(item);
    if items.len() > 500 {
        items.sort_by_key(|b| std::cmp::Reverse(b.updated_at));
        items.truncate(500);
    }
    save_bindings_in(dir, &items)?;
    Ok(items)
}

pub(crate) fn remove_binding_in(dir: &Path, binding_key: &str) -> Result<Vec<FeishuBindingRecord>, String> {
    let mut items = load_bindings_in(dir);
    let before = items.len();
    items.retain(|b| b.binding_key != binding_key);
    if items.len() != before {
        save_bindings_in(dir, &items)?;
    }
    Ok(items)
}

/// `message_id` 去重集合：内存有界队列 + 最近 1000 条落盘（重启后重推也不会重复执行）。
pub(crate) struct DedupSet {
    set: HashSet<String>,
    order: VecDeque<String>,
    capacity: usize,
}

impl DedupSet {
    pub(crate) fn new(capacity: usize) -> Self {
        Self { set: HashSet::new(), order: VecDeque::new(), capacity: capacity.max(1) }
    }

    pub(crate) fn from_ids(ids: Vec<String>, capacity: usize) -> Self {
        let mut s = Self::new(capacity);
        for id in ids {
            s.insert_memory(&id);
        }
        s
    }

    fn insert_memory(&mut self, id: &str) {
        if self.set.insert(id.to_string()) {
            self.order.push_back(id.to_string());
            while self.order.len() > self.capacity {
                if let Some(old) = self.order.pop_front() {
                    self.set.remove(&old);
                }
            }
        }
    }

    /// 返回 true = 首次见到（应处理）；false = 重复推送（跳过）。
    pub(crate) fn insert_if_new(&mut self, id: &str) -> bool {
        if self.set.contains(id) {
            return false;
        }
        self.insert_memory(id);
        true
    }

    pub(crate) fn snapshot_ids(&self) -> Vec<String> {
        self.order.iter().cloned().collect()
    }
}

#[derive(Serialize, Deserialize, Default)]
struct DedupFile {
    #[serde(default)]
    ids: Vec<String>,
}

pub(crate) fn load_dedup_ids_in(dir: &Path) -> Vec<String> {
    read_json_from::<DedupFile>(&dir.join("dedup.json"), DedupFile { ids: Vec::new() }).ids
}

pub(crate) fn save_dedup_ids_in(dir: &Path, ids: &[String]) -> Result<(), String> {
    ensure_private_dir(dir)?;
    write_private_json(&dir.join("dedup.json"), &DedupFile { ids: ids.to_vec() })
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(rename_all = "camelCase")]
pub struct FeishuLocalState {
    #[serde(default)]
    pub last_offline_ts: Option<i64>,
    #[serde(default)]
    pub last_online_ts: Option<i64>,
}

pub(crate) fn load_local_state_in(dir: &Path) -> FeishuLocalState {
    read_json_from(&dir.join("state.json"), FeishuLocalState::default())
}

pub(crate) fn save_local_state_in(dir: &Path, s: &FeishuLocalState) -> Result<(), String> {
    ensure_private_dir(dir)?;
    write_private_json(&dir.join("state.json"), s)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::autonomy::store::test_support::temp_dir;

    #[cfg(unix)]
    #[test]
    fn config_and_bindings_saved_with_0600_perms() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = temp_dir("feishu-cfg");
        let dir = tmp.path.join("nested").join("feishu");
        let mut cfg = FeishuConfig { app_id: "cli_x".into(), app_secret: "s3cr3t".into(), enabled: true, domain: "https://evil.tld".into(), allowed_user_open_ids: vec![" ou_a ".into(), "ou_a".into(), "bad id".into()], ..Default::default() };
        save_config_in(&dir, &cfg).unwrap();
        let mode = std::fs::metadata(dir.join("config.json")).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);

        // 读回时会 normalize domain、清洗 id 列表
        cfg.domain = "https://evil.tld".into();
        save_config_in(&dir, &cfg).unwrap();
        let loaded = load_config_in(&dir);
        assert_eq!(loaded.domain, super::super::model::DEFAULT_FEISHU_DOMAIN);
        assert_eq!(loaded.allowed_user_open_ids, vec!["ou_a".to_string()]);

        upsert_binding_in(&dir, FeishuBindingRecord { binding_key: "p2p:oc1".into(), task_id: "t1".into(), project_id: "p1".into(), label: "任务1".into(), chat_id: "oc1".into(), updated_at: 1 }).unwrap();
        assert_eq!(load_bindings_in(&dir).len(), 1);
        remove_binding_in(&dir, "p2p:oc1").unwrap();
        assert!(load_bindings_in(&dir).is_empty());
    }

    #[test]
    fn dedup_set_evicts_oldest_and_roundtrips_disk() {
        let mut d = DedupSet::new(3);
        assert!(d.insert_if_new("m1"));
        assert!(d.insert_if_new("m2"));
        assert!(!d.insert_if_new("m1"));
        d.insert_if_new("m3");
        d.insert_if_new("m4"); // m1 evicted
        assert!(d.insert_if_new("m1"), "evicted id can be seen again only after capacity eviction");

        let tmp = temp_dir("feishu-dedup");
        let ids = d.snapshot_ids();
        save_dedup_ids_in(&tmp.path, &ids).unwrap();
        let restored = load_dedup_ids_in(&tmp.path);
        let d2 = DedupSet::from_ids(restored, 2000);
        assert_eq!(d2.snapshot_ids().len(), ids.len());
    }
}
