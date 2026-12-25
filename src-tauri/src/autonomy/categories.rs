//! 记忆与能力的共享「分类」体系（`docs/autonomy-architecture.md` §5.5.1 / §6.7.1）：
//! 纯函数关键词/别名映射、slug 校验、项目技术栈探测。供规则分层注入、跨项目错误升级分类踩坑、Skill/MCP 分类挂载共用。

use std::path::Path;

use super::store::truncate_chars;

/// 标准分类白名单（slug 仅小写字母数字与连字符，安全作文件名 `category-<slug>.json` / `cat-<slug>.json` 一部分）。
pub(crate) const KNOWN_CATEGORIES: [&str; 13] = [
    "git", "github", "build", "test", "terminal", "ui", "network", "feishu", "model", "storage", "quant", "security", "general",
];

/// 各类别中英文关键词（与 `nezha-hook.mjs` 的 `CATEGORY_KEYWORDS` 保持一致语义）。
const CATEGORY_KEYWORDS: [(&str, &[&str]); 12] = [
    ("git", &["git", "worktree", "分支", "合并", "merge", "rebase", "checkout", "cherry-pick", "暂存", "stash", "冲突解决", "commit"]),
    ("github", &["github", "gh auth", "gh cli", "api.github.com", "codeload", "pull request", "github token", "github actions", "ghcr"]),
    ("build", &["构建", "编译", "打包", "签名", "发版", "bundle", "cargo build", "cargo check", "tauri build", "vite build", "outdir", "codesign", "notary", "dmg", "tauri.conf"]),
    ("test", &["测试", "单测", "vitest", "pytest", "cargo test", "断言", "assert", "e2e", "测试用例", "test failed", "覆盖率", "测试失败"]),
    ("terminal", &["终端", "xterm", "pty", "resize", "重绘", "sigwinch", "光标", "转义", "ansi", "回滚区", "宽字符", "ime", "终端尺寸"]),
    ("ui", &["前端", "react", "组件", "css", "样式", "弹窗", "按钮", "布局", "主题", "图标", "ui", "tsx", "颜色", "界面", "下拉"]),
    ("network", &["网络", "超时", "timeout", "http", "代理", "proxy", "dns", "重试", "429", "403", "502", "503", "限流", "断连", "tls", "证书"]),
    ("feishu", &["飞书", "feishu", "lark", "cc-connect", "机器人", "卡片", "远程审批", "webhook", "权限卡片", "long connection"]),
    ("model", &["模型", "model", "kimi", "deepseek", "claude", "prompt", "上下文", "路由", "协同", "planner", "reviewer", "两档", "分流"]),
    ("storage", &["sqlite", "数据库", "sql", "json", "序列化", "缓存", "存储", "原子写", "chmod", "0600", "0700", "toml", "文件权限"]),
    ("quant", &["量化", "聚宽", "jqdata", "akshare", "股票", "选股", "a股", "策略", "回测", "k线", "行情", "因子", "持仓", "tushare", "jquan"]),
    ("security", &["安全", "审计", "audit", "权限审批", "注入", "injection", "脱敏", "白名单", "密钥", "secret", "鉴权", "g0", "g1", "g2"]),
];

/// 常见别名 → 标准 slug（接受中文、英文大小写不敏感）。
pub(crate) fn normalize_category_alias(raw: &str) -> Option<String> {
    let s = raw.trim().to_lowercase();
    if s.is_empty() {
        return None;
    }
    let alias = match s.as_str() {
        "前端" | "react" | "ui" | "组件" | "界面" => "ui",
        "构建" | "打包" | "编译" | "build" | "compile" | "bundle" => "build",
        "测试" | "单测" | "test" | "testing" | "tests" => "test",
        "git" | "分支" | "版本控制" => "git",
        "github" | "gh" => "github",
        "终端" | "terminal" | "pty" | "shell" => "terminal",
        "网络" | "network" | "http" | "api" => "network",
        "飞书" | "feishu" | "lark" | "机器人" | "bot" => "feishu",
        "模型" | "model" | "models" | "路由" | "routing" | "协同" => "model",
        "存储" | "storage" | "db" | "database" | "数据" => "storage",
        "量化" | "quant" | "量化交易" | "股票" => "quant",
        "安全" | "security" | "权限" | "审批" | "审计" => "security",
        "通用" | "general" => "general",
        _ => return validate_category_slug(&s).ok(),
    };
    Some(alias.to_string())
}

/// 校验自定义 category slug：`^[a-z0-9][a-z0-9-]{0,31}$`。
pub(crate) fn validate_category_slug(raw: &str) -> Result<String, String> {
    let s = raw.trim().to_lowercase();
    let chars: Vec<char> = s.chars().collect();
    if chars.is_empty() || chars.len() > 32 {
        return Err("category slug length must be 1..=32".to_string());
    }
    if !chars[0].is_ascii_alphanumeric() {
        return Err("category slug must start with alphanumeric".to_string());
    }
    if !chars.iter().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || *c == '-') {
        return Err(format!("invalid category slug: {s}"));
    }
    Ok(s)
}

fn score_categories(text: &str) -> Vec<(usize, &str, usize)> {
    let q = text.to_lowercase();
    let mut out: Vec<(usize, &str, usize)> = Vec::new();
    for (idx, (slug, kws)) in CATEGORY_KEYWORDS.iter().enumerate() {
        let mut hits = 0usize;
        for kw in *kws {
            if !kw.is_empty() && q.contains(kw) {
                hits += 1;
            }
        }
        if hits > 0 {
            out.push((hits, *slug, idx));
        }
    }
    out.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.2.cmp(&b.2)));
    out
}

/// 从一段文本推断最多 `limit` 个命中的非 `general` 分类（按命中关键词数降序，稳定次序）。
pub(crate) fn infer_prompt_categories(text: &str, limit: usize) -> Vec<String> {
    score_categories(&truncate_chars(text, 2000).0)
        .into_iter()
        .take(limit)
        .map(|(_, slug, _)| slug.to_string())
        .collect()
}

/// 单标签自动归类（无信号回落 `"general"`）。
pub(crate) fn infer_primary_category(text: &str) -> String {
    infer_prompt_categories(text, 1).into_iter().next().unwrap_or_else(|| "general".to_string())
}

/// Skill / MCP 分类标签推断：优先吸收显式 tags 中的标准/别名分类，否则从名称与描述推断；空则 `["general"]`。
pub(crate) fn infer_capability_categories(name: &str, description: &str, tags: &[String]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for t in tags {
        if let Some(c) = normalize_category_alias(t) {
            if !out.contains(&c) {
                out.push(c);
            }
        }
    }
    let has_specific = out.iter().any(|c| c != "general");
    if has_specific {
        out.retain(|c| c != "general");
        out.truncate(3);
        return out;
    }
    if out.is_empty() {
        out = infer_prompt_categories(&format!("{name} {description}"), 3);
    }
    if out.is_empty() {
        out.push("general".to_string());
    }
    out
}

/// 项目固有技术栈分类（只读轻量探测，不递归扫文件、不执行命令）。
pub(crate) fn infer_project_categories(root: &Path) -> Vec<String> {
    let mut set: Vec<&'static str> = Vec::new();
    if root.join(".git").exists() {
        set.push("git");
    }
    if root.join("package.json").is_file() {
        set.push("ui");
        set.push("build");
    }
    if root.join("Cargo.toml").is_file() || root.join("src-tauri").is_dir() {
        set.push("build");
    }
    let root_lower = root.to_string_lossy().to_lowercase();
    let mut quant = root_lower.contains("quant") || root_lower.contains("jquan") || root_lower.contains("策略");
    if !quant {
        for fname in ["pyproject.toml", "requirements.txt"] {
            if let Ok(raw) = std::fs::read_to_string(root.join(fname)) {
                let head = truncate_chars(&raw, 32_000).0.to_lowercase();
                if ["akshare", "pandas", "jqdatasdk", "baostock", "tushare"].iter().any(|k| head.contains(k)) {
                    quant = true;
                    break;
                }
            }
        }
    }
    if quant {
        set.push("quant");
    }
    let mut out: Vec<String> = Vec::new();
    for slug in KNOWN_CATEGORIES {
        if set.contains(&slug) && !out.iter().any(|x| x == slug) {
            out.push(slug.to_string());
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::autonomy::store::test_support::temp_dir;
    use std::fs;

    #[test]
    fn slug_validation_and_aliases() {
        assert_eq!(validate_category_slug(" Git ").ok().as_deref(), Some("git"));
        assert_eq!(validate_category_slug("category-1").ok().as_deref(), Some("category-1"));
        let long_slug = "a".repeat(33);
        for bad in ["", "-git", "../git", "a/b", "git.json", "通用分类中文", long_slug.as_str()] {
            assert!(validate_category_slug(bad).is_err(), "must reject {bad}");
        }
        assert_eq!(normalize_category_alias("前端").as_deref(), Some("ui"));
        assert_eq!(normalize_category_alias("打包").as_deref(), Some("build"));
    }

    #[test]
    fn prompt_and_primary_category_inference() {
        assert_eq!(infer_primary_category("git worktree 合并分支冲突"), "git");
        assert_eq!(infer_primary_category("飞书卡片按钮远程审批"), "feishu");
        assert_eq!(infer_primary_category("聚宽策略回测选股"), "quant");
        assert_eq!(infer_primary_category("今天天气怎么样"), "general");
        let multi = infer_prompt_categories("用 pnpm build 打包时 vitest 单测失败 429 限流", 3);
        assert_eq!(multi.len(), 3);
        assert!(multi.contains(&"build".to_string()) || multi.contains(&"test".to_string()));
    }

    #[test]
    fn capability_and_project_categories() {
        assert_eq!(infer_capability_categories("git-helper", "merge helper", &["分支".into()]), vec!["git"]);
        assert_eq!(infer_capability_categories("unknown", "", &[]), vec!["general"]);
        let tmp = temp_dir("proj-cats");
        fs::create_dir_all(tmp.path.join(".git")).unwrap();
        fs::create_dir_all(tmp.path.join("src-tauri")).unwrap();
        fs::write(tmp.path.join("package.json"), "{}").unwrap();
        let cats = infer_project_categories(&tmp.path);
        assert!(cats.contains(&"git".to_string()) && cats.contains(&"ui".to_string()) && cats.contains(&"build".to_string()));
    }
}
