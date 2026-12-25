//! Step 11 能力闭环纯策略函数（零磁盘/零网络，单测全覆盖）：
//! 权限子集与扩权、跨 major 版本判断、L1 自动安装条件、静默升级条件、G2 代码试跑前置安全闸、
//! Skill 根目录定位、网络域名提取、URL query 编码、目录内容哈希（排除 `manifest.json` 自身）。

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use regex::Regex;

use crate::autonomy::store::{sha256_bytes_hex, sha256_hex, truncate_chars};

use super::CapabilityPermissions;

fn vec_subset(a: &[String], b: &[String]) -> bool {
    a.iter().all(|x| b.iter().any(|y| y == x))
}

pub(crate) fn permissions_is_subset(new: &CapabilityPermissions, old: &CapabilityPermissions) -> bool {
    vec_subset(&new.fs_read, &old.fs_read)
        && vec_subset(&new.fs_write, &old.fs_write)
        && vec_subset(&new.network, &old.network)
        && vec_subset(&new.env, &old.env)
        && (!new.shell || old.shell)
}

pub(crate) fn permissions_expanded(old: &CapabilityPermissions, new: &CapabilityPermissions) -> bool {
    !permissions_is_subset(new, old)
}

/// 解析版本号首位 major 数字（容忍 `v` 前缀，非数字返回 None）。
pub(crate) fn major_version(v: &str) -> Option<u64> {
    let t = v.trim().trim_start_matches('v');
    let first = t.split(['.', '-', '+']).next()?;
    if first.is_empty() || !first.chars().all(|c| c.is_ascii_digit()) {
        return None;
    }
    first.parse::<u64>().ok()
}

pub(crate) fn is_cross_major_upgrade(old_v: &str, new_v: &str) -> bool {
    match (major_version(old_v), major_version(new_v)) {
        (Some(a), Some(b)) => a != b,
        _ => false,
    }
}

/// L1 自动安装条件（D1）：必须是 **Skill**、来源为 T1 官方/权威（trustTier==1）、审计结论 `pass`/`pass-with-restrictions`、
/// 非硬拒绝、无需补环境变量，且 `autonomy_auto_install_l1` 开启。
/// L2（第三方/GitHub 搜索等）只有 `autonomy_auto_install_l2=true` 且结论 `pass`（非 needs-confirmation）才自动；
/// MCP 安装默认永远要授权确认（D5/FR-A23：只有 `autonomy_auto_install_l2` 显式开且结论 pass 的非 MCP Skill 才走自动；
/// 为稳妥本实现 **MCP 一律不自动安装**，即便自动开关打开也要求 G3 确认）。
pub(crate) fn decide_auto_install(
    kind: &str,
    trust_tier: u8,
    verdict: &str,
    hard_reject: bool,
    needs_auth: bool,
    l1_enabled: bool,
    l2_enabled: bool,
) -> bool {
    if hard_reject || needs_auth || kind != "skill" {
        return false;
    }
    if verdict != "pass" {
        return false;
    }
    if trust_tier == 1 {
        l1_enabled
    } else if trust_tier == 2 {
        // 知名社区市场（T2）默认也不静默装，除非显式开了 L2 自动
        l2_enabled
    } else {
        false // T3/T4 低信任来源绝不走自动安装（即使误开 L2 也不放行 T3/T4）
    }
}

/// 静默升级条件（D6 / FR-A39）：开关开启 + 审计通过（`pass`/`pass-with-restrictions`）+ 权限未扩大 + 非跨 major +
/// 外部包已完成可用审计（G0 必过；若要求 G1 则 `g1_ran` 为 true）+ 无需补新密钥 + 非硬拒绝。
pub(crate) fn can_silent_upgrade(
    setting_enabled: bool,
    verdict: &str,
    permissions_ok: bool,
    cross_major: bool,
    need_auth: bool,
    hard_reject: bool,
    audit_complete: bool,
) -> bool {
    setting_enabled
        && !hard_reject
        && !cross_major
        && !need_auth
        && permissions_ok
        && audit_complete
        && (verdict == "pass" || verdict == "pass-with-restrictions")
}

/// G2 代码试跑前置安全闸：只有 MCP stdio 且审计结论为 `pass`/`pass-with-restrictions` 且非硬拒绝时才允许执行代码探针；
/// 已有 `needs-confirmation` 或 `reject` 的包跳过代码试跑（只展示静态报告交 G3 审阅）。
pub(crate) fn should_run_g2_mcp(kind: &str, transport: Option<&str>, verdict: &str, hard_reject: bool) -> bool {
    if kind != "mcp" || hard_reject {
        return false;
    }
    if let Some(t) = transport {
        if t != "stdio" {
            return false; // http/sse 远程 MCP 只做 HTTP HEAD/GET 探活，不启动本地进程
        }
    }
    verdict == "pass" || verdict == "pass-with-restrictions"
}

/// 计算目录内容哈希：按相对路径排序所有普通文件（排除 `manifest.json` 与 symlink，与 `copy_dir_sanitized` 复制集合完全一致），拼 `rel:sha256(bytes)\n` 后 sha256。
pub(crate) fn compute_dir_content_hash(root: &Path) -> Result<String, String> {
    let mut pairs: Vec<(String, String)> = Vec::new();
    fn walk(dir: &Path, root: &Path, out: &mut Vec<(String, String)>) {
        let Ok(rd) = fs::read_dir(dir) else { return };
        for e in rd.flatten() {
            let p = e.path();
            let name = e.file_name().to_string_lossy().into_owned();
            if name == ".git" || name == ".DS_Store" {
                continue;
            }
            let Ok(meta) = fs::symlink_metadata(&p) else { continue };
            if meta.file_type().is_symlink() {
                // 与 copy_dir_sanitized 保持一致：symlink 从不复制进包目录，因此不计入内容哈希（避免复制后哈希误判不一致）。
                continue;
            }
            if meta.is_dir() {
                walk(&p, root, out);
            } else if meta.is_file() && name != "manifest.json" {
                if let Ok(b) = fs::read(&p) {
                    out.push((rel_slash(&p, root), sha256_bytes_hex(&b)));
                }
            }
        }
    }
    walk(root, root, &mut pairs);
    pairs.sort_by(|a, b| a.0.cmp(&b.0));
    let mut s = String::new();
    for (k, v) in pairs {
        s.push_str(&k);
        s.push(':');
        s.push_str(&v);
        s.push('\n');
    }
    Ok(sha256_hex(&s))
}

fn rel_slash(p: &Path, root: &Path) -> String {
    p.strip_prefix(root).unwrap_or(p).to_string_lossy().replace('\\', "/")
}

/// 在解压/克隆出来的目录里定位 Skill 根（包含 `SKILL.md` 的目录）：
/// 优先 `preferred_subdir` 直接存在 `SKILL.md`；其次根目录自身有 `SKILL.md`；再按名称匹配子目录；最后全树搜首个 `SKILL.md`。
pub(crate) fn locate_skill_root(root: &Path, preferred_subdir: Option<&str>, name_hint: Option<&str>) -> Option<PathBuf> {
    if let Some(sub) = preferred_subdir.map(str::trim).filter(|s| !s.is_empty() && !s.contains("..")) {
        let cand = root.join(sub);
        if cand.join("SKILL.md").is_file() {
            return Some(cand);
        }
    }
    if root.join("SKILL.md").is_file() {
        return Some(root.to_path_buf());
    }
    let mut all = Vec::new();
    collect_skill_md_dirs(root, root, &mut all, 0);
    if all.is_empty() {
        return None;
    }
    if let Some(hint) = name_hint.map(str::trim).filter(|s| !s.is_empty()) {
        let hl = hint.to_lowercase();
        if let Some(found) = all.iter().find(|p| {
            p.file_name().map(|n| n.to_string_lossy().to_lowercase().contains(&hl)).unwrap_or(false)
        }) {
            return Some(found.clone());
        }
    }
    all.sort_by_key(|p| p.components().count());
    all.into_iter().next()
}

fn collect_skill_md_dirs(dir: &Path, root: &Path, out: &mut Vec<PathBuf>, depth: usize) {
    if depth > 5 || out.len() >= 50 {
        return;
    }
    let Ok(rd) = fs::read_dir(dir) else { return };
    for e in rd.flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        if name.starts_with('.') || name == "node_modules" {
            continue;
        }
        let p = e.path();
        let Ok(meta) = fs::symlink_metadata(&p) else { continue };
        if meta.is_dir() && !meta.file_type().is_symlink() && p.starts_with(root) {
            if p.join("SKILL.md").is_file() {
                out.push(p.clone());
            }
            collect_skill_md_dirs(&p, root, out, depth + 1);
        }
    }
}

pub(crate) fn extract_domains(text: &str) -> Vec<String> {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| Regex::new(r#"https?://([A-Za-z0-9][A-Za-z0-9.-]{1,120})"#).unwrap());
    let mut set = BTreeSet::new();
    for cap in re.captures_iter(text) {
        if let Some(m) = cap.get(1) {
            let d = m.as_str().to_lowercase().trim_end_matches('.').to_string();
            if !d.is_empty() && d != "localhost" && d != "127.0.0.1" {
                set.insert(d);
            }
        }
    }
    set.into_iter().take(12).collect()
}

/// 环境变量名合法性校验（只允许标准 shell 变量名，防 env 键注入奇怪字符）。
pub(crate) fn is_valid_env_var_name(name: &str) -> bool {
    let mut chars = name.chars();
    match chars.next() {
        Some(c) if c.is_ascii_alphabetic() || c == '_' => {}
        _ => return false,
    }
    name.len() <= 80 && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// 百分号编码 query 参数（UTF-8 非 unreserved 字节转 `%XX`），不新增 urlencoding crate。
pub(crate) fn percent_encode_query(s: &str) -> String {
    let mut out = String::new();
    for b in s.as_bytes() {
        let c = *b as char;
        if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | '~') {
            out.push(c);
        } else {
            use std::fmt::Write as _;
            let _ = write!(out, "%{b:02X}");
        }
    }
    out
}

pub(crate) fn short_display_name(full_name: &str) -> String {
    let t = full_name.trim();
    let last = t.rsplit('/').next().unwrap_or(t);
    let scoped = last.strip_prefix('@').unwrap_or(last);
    let base = if let Some((_, after_scope)) = scoped.split_once('/') { after_scope } else { scoped };
    truncate_chars(if base.is_empty() { t } else { base }, 80).0
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::autonomy::store::test_support::temp_dir;

    #[test]
    fn permission_expansion_and_cross_major_pure_logic() {
        let old = CapabilityPermissions {
            fs_read: vec!["a".into()],
            fs_write: vec![],
            network: vec!["example.com".into()],
            env: vec!["KEY_A".into()],
            shell: false,
        };
        assert!(!permissions_expanded(&old, &CapabilityPermissions::default()));
        let new_net = CapabilityPermissions { network: vec!["example.com".into(), "evil.io".into()], ..old.clone() };
        assert!(permissions_expanded(&old, &new_net));
        assert!(permissions_expanded(&old, &CapabilityPermissions { shell: true, ..old.clone() }));

        assert_eq!(major_version("v2.3.1"), Some(2));
        assert!(is_cross_major_upgrade("1.9.0", "2.0.0"));
        assert!(!is_cross_major_upgrade("1.2.0", "1.3.0"));
        assert!(!is_cross_major_upgrade("unknown", "1.0.0"));
    }

    #[test]
    fn auto_install_policy_l1_only_and_never_mcp_or_hard_reject_or_low_trust() {
        // T1 官方 Skill + pass + L1 开关开 → 自动安装
        assert!(decide_auto_install("skill", 1, "pass", false, false, true, false));
        // 关闭 L1 开关后不自动
        assert!(!decide_auto_install("skill", 1, "pass", false, false, false, false));
        // L1 来源但结论 needs-confirmation 或受限 pass → 仍需确认（L1 自动仅限干净 pass）
        assert!(!decide_auto_install("skill", 1, "needs-confirmation", false, false, true, true));
        assert!(!decide_auto_install("skill", 1, "pass-with-restrictions", false, false, true, true));
        // MCP 即便 T1 pass 也必须确认（D5/FR-A23）
        assert!(!decide_auto_install("mcp", 1, "pass", false, false, true, true));
        // 硬拒绝、缺密钥、T3 GitHub 搜索低信任都绝不自动装
        assert!(!decide_auto_install("skill", 1, "pass", true, false, true, true));
        assert!(!decide_auto_install("skill", 1, "pass", false, true, true, true));
        assert!(!decide_auto_install("skill", 3, "pass", false, false, true, true));
        // T2 社区市场仅在显式开 L2 自动时才自动 pass
        assert!(decide_auto_install("skill", 2, "pass", false, false, false, true));
        assert!(!decide_auto_install("skill", 2, "pass", false, false, true, false));
    }

    #[test]
    fn silent_upgrade_and_g2_gate_conditions() {
        assert!(can_silent_upgrade(true, "pass", true, false, false, false, true));
        assert!(!can_silent_upgrade(false, "pass", true, false, false, false, true));
        assert!(!can_silent_upgrade(true, "pass", true, true, false, false, true), "cross major never silent");
        assert!(!can_silent_upgrade(true, "pass", false, false, false, false, true), "permission expanded never silent");
        assert!(!can_silent_upgrade(true, "needs-confirmation", true, false, false, false, true));
        assert!(!can_silent_upgrade(true, "pass", true, false, false, false, false), "unaudited never silent");

        assert!(should_run_g2_mcp("mcp", Some("stdio"), "pass", false));
        assert!(!should_run_g2_mcp("mcp", Some("stdio"), "needs-confirmation", false), "suspicious package never executed in G2");
        assert!(!should_run_g2_mcp("mcp", Some("http"), "pass", false), "http MCP does not spawn local process");
        assert!(!should_run_g2_mcp("skill", None, "pass", false));
    }

    #[test]
    fn content_hash_excludes_manifest_and_locates_nested_skill_root() {
        let tmp = temp_dir("skill-hash");
        let skill_dir = tmp.path.join("repo-main/skills/pdf-tool");
        fs::create_dir_all(&skill_dir).unwrap();
        fs::write(skill_dir.join("SKILL.md"), "---\nname: pdf-tool\n---\n正文").unwrap();
        fs::write(skill_dir.join("helper.py"), "print('hi')").unwrap();

        let located = locate_skill_root(&tmp.path, Some("repo-main/skills/pdf-tool"), None).unwrap();
        assert_eq!(located, skill_dir);

        let h1 = compute_dir_content_hash(&skill_dir).unwrap();
        // 写入 manifest.json 后重算 hash 不变（manifest 不参与哈希，TOCTOU 校验稳定）
        fs::write(skill_dir.join("manifest.json"), r#"{"contentHash":"x"}"#).unwrap();
        let h2 = compute_dir_content_hash(&skill_dir).unwrap();
        assert_eq!(h1, h2);

        fs::write(skill_dir.join("helper.py"), "print('changed')").unwrap();
        let h3 = compute_dir_content_hash(&skill_dir).unwrap();
        assert_ne!(h1, h3);
    }

    #[test]
    fn percent_encode_domains_and_env_names_helpers() {
        assert_eq!(percent_encode_query("pdf 提取&a=1"), "pdf%20%E6%8F%90%E5%8F%96%26a%3D1");
        assert_eq!(short_display_name("com.pulsemcp/server-filesystem"), "server-filesystem");
        assert_eq!(short_display_name("@scope/pkg"), "pkg");
        let d = extract_domains("见 https://api.github.com/x 和 https://localhost:8080/y 以及 https://example.com/a");
        assert!(d.contains(&"api.github.com".to_string()) && d.contains(&"example.com".to_string()));
        assert!(!d.iter().any(|s| s == "localhost"));

        assert!(is_valid_env_var_name("API_KEY_1"));
        assert!(is_valid_env_var_name("_TOKEN"));
        assert!(!is_valid_env_var_name("1BAD"));
        assert!(!is_valid_env_var_name("BAD-KEY"));
    }
}
