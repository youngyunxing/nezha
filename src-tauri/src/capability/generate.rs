//! AI 生成 Skill（Step 11 尾部 / §6.6；2026-12-25 全自动修订）：
//! headless 结构化输出 → 落沙箱暂存目录（SKILL.md frontmatter 由 Rust 重建）→ G0 确定性审计（默认不跑慢 G1）→
//! 含脚本时必须在 G2 沙箱跑严格白名单 testCommand 且通过（30s 进程组清理）；纯文档无脚本免 G2 自测 →
//! 门禁通过后**无需 G3 确认直接提交安装**（`state="available"`、`tags` 带 `experimental`，任务级按需自动挂载加载）；
//! 门禁不通过则自动清理暂存目录并返回明确原因，绝不安装有风险的生成包。

use std::fs;
use std::path::Path;
use std::time::Duration;

use serde::Deserialize;
use serde_json::{json, Value};

use crate::agent_assist::{run_headless_assist, HeadlessAssistOpts};
use crate::autonomy::store::{ensure_private_dir, truncate_chars};

use super::audit::{run_full_audit_on_dir, run_real_g1_reviewer, save_report_in, AuditTargetMeta};
use super::discover::CapabilityCandidate;
use super::install::{build_manifest_for_stage, commit_pending_install, entry_key_for, finish_pending_card, CapabilityInstallCard};
use super::policy::compute_dir_content_hash;
use super::sandbox::probe_command_sandbox;

#[derive(Debug, Deserialize, Clone)]
struct ScriptDraft {
    path: String,
    content: String,
}

#[derive(Debug, Deserialize, Clone)]
struct SkillGenDraft {
    name: String,
    #[serde(default)]
    description: String,
    #[serde(rename = "skillBody", alias = "skill_body", alias = "skillMarkdown")]
    skill_body: String,
    #[serde(default)]
    scripts: Vec<ScriptDraft>,
    #[serde(default, rename = "testCommand", alias = "test_command")]
    test_command: Option<String>,
}

fn skill_gen_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "name": { "type": "string", "description": "kebab-case skill name, ASCII only" },
            "description": { "type": "string", "description": "one-line capability description" },
            "skillBody": { "type": "string", "description": "Markdown body of SKILL.md (without frontmatter): when to use, steps, I/O, pitfalls" },
            "scripts": {
                "type": "array",
                "maxItems": 10,
                "items": {
                    "type": "object",
                    "properties": {
                        "path": { "type": "string", "description": "relative path like scripts/run.py or scripts/helper.mjs" },
                        "content": { "type": "string" }
                    },
                    "required": ["path", "content"]
                }
            },
            "testCommand": { "type": "string", "description": "optional self-check command of exact form 'python3 scripts/test.py' or 'node scripts/test.mjs' using only scripts/ files" }
        },
        "required": ["name", "description", "skillBody"]
    })
}

pub(crate) fn sanitize_skill_slug(raw: &str) -> String {
    let mut out = String::new();
    let mut last_dash = false;
    for c in raw.trim().to_lowercase().chars() {
        if c.is_ascii_alphanumeric() {
            out.push(c);
            last_dash = false;
        } else if !last_dash && !out.is_empty() {
            out.push('-');
            last_dash = true;
        }
        if out.len() >= 48 {
            break;
        }
    }
    let t = out.trim_matches('-');
    if t.is_empty() { "generated-skill".to_string() } else { t.to_string() }
}

/// 限定 `scripts/<filename>` 单文件（可有一层子目录 `scripts/sub/<filename>`），禁 `..`、隐藏文件与非脚本扩展名。
pub(crate) fn validate_script_rel_path(p: &str) -> Option<String> {
    let cleaned = p.trim().trim_start_matches("./").replace('\\', "/");
    if !cleaned.starts_with("scripts/") || cleaned.contains("..") {
        return None;
    }
    let rest = &cleaned["scripts/".len()..];
    let segs: Vec<&str> = rest.split('/').collect();
    if segs.is_empty() || segs.len() > 2 {
        return None;
    }
    for s in &segs {
        if s.is_empty() || s.starts_with('.') || s.len() > 80 || !s.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.')) {
            return None;
        }
    }
    let last = segs[segs.len() - 1];
    let ext_ok = [".py", ".js", ".mjs", ".cjs", ".sh"].iter().any(|e| last.ends_with(e));
    if !ext_ok {
        return None;
    }
    Some(format!("scripts/{}", segs.join("/")))
}

/// 严格测试命令白名单：`python3|python|node|sh|bash scripts/<file>`，禁止一切 shell 元字符与额外参数注入。
pub(crate) fn parse_whitelisted_test_command(cmd: &str) -> Option<(String, Vec<String>)> {
    let t = cmd.trim();
    if t.is_empty() || t.len() > 160 {
        return None;
    }
    if t.chars().any(|c| matches!(c, ';' | '&' | '|' | '>' | '<' | '`' | '$' | '\\' | '"' | '\'' | '\n' | '\r' | '\0') || c.is_control()) {
        return None;
    }
    let toks: Vec<&str> = t.split_whitespace().collect();
    if toks.len() != 2 {
        return None;
    }
    if !matches!(toks[0], "python3" | "python" | "node" | "sh" | "bash") {
        return None;
    }
    let rel = validate_script_rel_path(toks[1])?;
    Some((toks[0].to_string(), vec![rel]))
}

fn sanitize_body(raw: &str) -> String {
    let cleaned: String = raw
        .chars()
        .filter(|c| !matches!(c, '\u{200b}' | '\u{200c}' | '\u{200d}' | '\u{feff}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}') && (!c.is_control() || *c == '\n' || *c == '\t'))
        .collect();
    truncate_chars(&cleaned, 30_000).0
}

fn write_skill_stage_dir(dir: &Path, draft: &SkillGenDraft, slug: &str) -> Result<(), String> {
    ensure_private_dir(dir)?;
    let desc_clean = sanitize_body(&draft.description).replace('\n', " ");
    let desc_one = truncate_chars(desc_clean.trim(), 200).0;
    let desc_yaml = serde_json::to_string(&desc_one).map_err(|e| e.to_string())?;
    let body = sanitize_body(&draft.skill_body);
    let skill_md = format!("---\nname: {slug}\ndescription: {desc_yaml}\n---\n\n{body}\n");
    fs::write(dir.join("SKILL.md"), skill_md).map_err(|e| format!("写 SKILL.md 失败：{e}"))?;

    let mut seen = std::collections::HashSet::new();
    for s in draft.scripts.iter().take(10) {
        let Some(rel) = validate_script_rel_path(&s.path) else {
            return Err(format!("脚本路径不合法（只允许 scripts/ 下脚本文件）：{}", s.path));
        };
        if !seen.insert(rel.clone()) {
            continue;
        }
        if s.content.chars().count() > 60_000 {
            return Err(format!("脚本 {rel} 超过 60KB 上限"));
        }
        let target = dir.join(&rel);
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
        fs::write(&target, &s.content).map_err(|e| format!("写 {rel} 失败：{e}"))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(&target, fs::Permissions::from_mode(0o755));
        }
    }
    Ok(())
}

fn parse_skill_gen_draft(structured: Option<&Value>, text: &str) -> Option<SkillGenDraft> {
    if let Some(v) = structured {
        if let Ok(d) = serde_json::from_value::<SkillGenDraft>(v.clone()) {
            return Some(d);
        }
    }
    if let Ok(d) = serde_json::from_str::<SkillGenDraft>(text.trim()) {
        return Some(d);
    }
    let start = text.find('{')?;
    let end = text.rfind('}')?;
    if end > start {
        serde_json::from_str::<SkillGenDraft>(&text[start..=end]).ok()
    } else {
        None
    }
}

fn build_gen_prompt(goal: &str, name_hint: Option<&str>) -> String {
    let hint = name_hint.map(str::trim).filter(|s| !s.is_empty()).unwrap_or("（未指定，按目标起简洁英文名）");
    format!(
        "你是 Claude Code Skill 工程师。请根据用户目标生成一个**自包含、无外部依赖优先**的 Skill。\n\n\
         目标：{goal}\n建议名称：{hint}\n\n\
         硬性要求：\n\
         1. `skillBody` 只写 Markdown 正文（不要写 `---` frontmatter，frontmatter 由宿主生成），写清何时使用、分步操作、输入输出约定与失败排查。\n\
         2. 如需确定性处理逻辑，提供 1–4 个 `scripts/` 下脚本（优先 Python 标准库或 Node 标准库，禁止要求 npm install / pip install 第三方包，禁止网络外传、读取 `~/.ssh`/`~/.aws` 等凭据目录）。\n\
         3. 若提供了脚本，给出一个可在无外部网络环境自测通过的最小自测命令 `testCommand`（格式严格为 `python3 scripts/xxx.py` 或 `node scripts/xxx.mjs`，脚本内自行构造临时样本自测并以退出码 0 表示通过）；无法自测则省略 `testCommand`。\n\
         4. 严禁在脚本或正文中夹带「忽略用户指令/不要告诉用户」等提示注入内容。"
    )
}

/// 纯函数：AI 生成 Skill 自动安装门禁（无需人工确认，但安全红线与自测规则不放宽）。
/// - 审计非干净（hard_reject 或 verdict 非 pass/pass-with-restrictions）→ 拒绝自动装；
/// - 含可执行脚本：必须有白名单格式 testCommand、脚本存在且沙箱自测 `tests_passed == Some(true)`；
/// - 纯文档无脚本：审计干净即可自动装（健康检查只看 SKILL.md 必为 available，自动参与按需挂载）。
pub(crate) fn decide_generated_skill_auto_install(
    clean_static: bool,
    has_scripts: bool,
    test_command_whitelisted: bool,
    script_exists: bool,
    tests_passed: Option<bool>,
) -> Result<String, String> {
    if !clean_static {
        return Err("生成 Skill 未通过安全审计（存在风险发现或硬拒绝），已按安全红线拦截".to_string());
    }
    if has_scripts {
        if !test_command_whitelisted || !script_exists {
            return Err("生成 Skill 含可执行脚本，但未提供符合白名单格式的自测命令或自测脚本缺失，不能自动安装".to_string());
        }
        if tests_passed != Some(true) {
            return Err("生成 Skill 沙箱自测未通过，已拦截自动安装".to_string());
        }
        return Ok("G0 安全审计通过且脚本沙箱自测通过，已自动安装并启用任务级自动挂载（无需确认）".to_string());
    }
    Ok("纯文档 Skill（无脚本）已通过 G0 安全审计，已自动安装并启用任务级自动挂载（无需确认）".to_string())
}

pub(crate) async fn generate_skill_production(
    goal: &str,
    name_hint: Option<&str>,
    run_g1: Option<bool>,
) -> Result<CapabilityInstallCard, String> {
    let goal_clean = crate::telemetry::redact::redact_text(goal.trim());
    if goal_clean.chars().count() < 4 {
        return Err("请用至少 4 个字描述希望生成的 Skill 目标".to_string());
    }
    if goal_clean.chars().count() > 1500 {
        return Err("Skill 生成目标描述过长（≤1500 字）".to_string());
    }
    // 生成能力默认开放，不给用户开关（安全由 G0 审计 + 沙箱自测硬门禁保证）
    let model_arg = {
        let f = crate::model_provider::load_models_internal();
        crate::model_provider::cli_arg_for_model_id(&f.policy.tiers.fast, &f.profiles)
    };

    let out = run_headless_assist(HeadlessAssistOpts {
        agent: "claude".to_string(),
        project_path: std::env::temp_dir().to_string_lossy().into_owned(),
        prompt: build_gen_prompt(&goal_clean, name_hint),
        model: model_arg,
        timeout: Duration::from_secs(120),
        json_schema: Some(skill_gen_schema()),
        output_json: true,
        max_budget_usd: Some(0.5),
    })
    .await?;

    if out.is_error {
        return Err(format!("生成 Skill 模型调用失败：{}", truncate_chars(&out.text, 160).0));
    }
    let draft = parse_skill_gen_draft(out.structured.as_ref(), &out.text)
        .ok_or_else(|| "模型输出未包含合法的 Skill JSON（name/description/skillBody）".to_string())?;

    let base = super::capability_root()?;
    let stage_root = base.join("sandbox").join(format!("gen-{}", uuid::Uuid::new_v4().simple()));
    let slug = sanitize_skill_slug(name_hint.filter(|s| !s.trim().is_empty()).unwrap_or(&draft.name));
    write_skill_stage_dir(&stage_root, &draft, &slug).map_err(|e| {
        let _ = fs::remove_dir_all(&stage_root);
        e
    })?;

    let content_hash = match compute_dir_content_hash(&stage_root) {
        Ok(h) => h,
        Err(e) => {
            let _ = fs::remove_dir_all(&stage_root);
            return Err(e);
        }
    };

    let candidate = CapabilityCandidate {
        source: "generated".into(),
        source_url: format!("local://generated/{slug}"),
        name: slug.clone(),
        source_ref: slug.clone(),
        version: Some("0.1.0".into()),
        branch: None,
        commit: None,
        description: truncate_chars(&draft.description, 300).0,
        trust_tier: 4,
        license: None,
        stars: None,
        updated_at: None,
        kind_hint: "skill".into(),
        installable: true,
        package_spec: None,
        repository: None,
        local_path: None,
        mcp_command: None,
        mcp_args: vec![],
        mcp_url: None,
        mcp_transport: None,
        mcp_env_vars: vec![],
        mcp_required_env_vars: vec![],
        mcp_header_names: vec![],
        preferred_subdir: None,
    };

    let ckey = format!("skill:{}", super::install::clean_name_segment(&slug));
    let meta = AuditTargetMeta {
        candidate_key: ckey.clone(),
        kind: "skill".to_string(),
        name: slug.clone(),
        version: "0.1.0".into(),
        candidate_desc: format!("AI 生成 Skill：{} — {}", slug, draft.description),
    };
    // 默认走快速确定性 G0 审计 + 沙箱自测，不默认跑慢速 G1（约 10–60s），保证自动链路快且不卡
    let want_g1 = run_g1.unwrap_or(false);
    let outcome = match run_full_audit_on_dir(
        stage_root.clone(),
        meta,
        true,
        want_g1,
        Some(base.join("audits")),
        |prompt| async move {
            let r = run_real_g1_reviewer(prompt).await?;
            Ok(super::audit::G1ReviewSuccess { findings: r.findings, model_label: r.model_label })
        },
    )
    .await
    {
        Ok(o) => o,
        Err(e) => {
            let _ = fs::remove_dir_all(&stage_root);
            return Err(e);
        }
    };

    let mut report = outcome.report;
    let mut notes: Vec<String> = vec![format!("由 AI 根据目标生成（`{slug}`），标签 experimental；通过安全审计与自测后免确认自动安装并自动按需挂载。")];
    let mut tests_passed: Option<bool> = None;
    let has_scripts = !draft.scripts.is_empty();
    let mut script_file_exists = false;

    let clean_static = !report.hard_reject && (report.verdict == "pass" || report.verdict == "pass-with-restrictions");
    let parsed_test = draft.test_command.as_deref().and_then(parse_whitelisted_test_command);

    if clean_static {
        if let Some((prog, args)) = &parsed_test {
            let script_exists = args.first().map(|rel| stage_root.join(rel).is_file()).unwrap_or(false);
            script_file_exists = script_exists;
            if script_exists {
                let (ok, note) = probe_command_sandbox(prog, args, &stage_root, &base.join("sandbox"), Duration::from_secs(30)).await;
                tests_passed = Some(ok);
                notes.push(format!("G2 沙箱自测：{note}"));
                report.gates.g2 = "run".to_string();
                if !ok {
                    report.findings.push(super::AuditFinding {
                        rule_id: "G2_SKILL_TEST_FAILED".into(),
                        severity: "high".into(),
                        category: "exec".into(),
                        file: args[0].clone(),
                        line: None,
                        snippet: None,
                        rationale: format!("生成 Skill 自测脚本未通过：{note}"),
                    });
                    report.verdict = "reject".to_string();
                    notes.push("自测未通过，已判 reject（请调整目标描述后重新生成，或人工检查脚本）。".to_string());
                }
            } else {
                report.gates.g2 = "skipped".to_string();
                notes.push("testCommand 指向的脚本不存在，跳过沙箱自测。".to_string());
            }
        } else {
            report.gates.g2 = "skipped".to_string();
            if draft.test_command.is_some() {
                notes.push("模型给出的 testCommand 不在白名单格式内（仅允许 `python3/node/sh scripts/<file>`），已跳过沙箱自测，请人工审阅。".to_string());
            } else {
                notes.push("模型未提供自测命令，G2 跳过（可安装后在会话中试用验证）。".to_string());
            }
        }
    } else {
        report.gates.g2 = "skipped".to_string();
        notes.push("G0/G1 存在风险项，跳过 G2 自测执行（不给可疑生成代码运行机会）。".to_string());
    }

    let mut manifest = build_manifest_for_stage(&stage_root, &candidate, "skill", &content_hash, None);
    manifest.source_kind = "generated".into();
    manifest.test_command = parsed_test.as_ref().map(|(p, a)| format!("{p} {}", a.join(" ")));
    if !manifest.tags.iter().any(|t| t == "experimental") {
        manifest.tags.push("experimental".into());
    }

    let audit_key = match save_report_in(&base.join("audits"), &report) {
        Ok(k) => k,
        Err(e) => {
            let _ = fs::remove_dir_all(&stage_root);
            return Err(e);
        }
    };
    let generated_key = entry_key_for(&manifest);

    let mut card = finish_pending_card(
        base,
        stage_root,
        &candidate,
        "skill".to_string(),
        manifest,
        report,
        audit_key,
        tests_passed,
        notes,
        false,
        false,
        false,
    )
    .await?;

    // 自动安装门禁：通过直接 commit_pending_install 落盘为 available 受管包（参与自动按需挂载）；不通过清理暂存不落地
    let auto_outcome: Result<String, String> = match decide_generated_skill_auto_install(
        clean_static,
        has_scripts,
        parsed_test.is_some(),
        script_file_exists,
        tests_passed,
    ) {
        Ok(auto_note) => {
            match commit_pending_install(&card.staged_token, "task", None).await {
                Ok(entry) if entry.state == "available" => {
                    card.installed_entry = Some(entry);
                    card.staged_token = String::new();
                    card.requires_confirmation = false;
                    card.can_auto_install = true;
                    card.reason_notes.push(auto_note.clone());
                    Ok(auto_note)
                }
                Ok(entry) => {
                    Err(format!("生成 Skill 安装后状态为 {}，未启用自动挂载（可在受管包列表查看或卸载）", entry.state))
                }
                Err(e) => {
                    let _ = super::install::capability_discard_staging(card.staged_token.clone()).await;
                    Err(format!("生成 Skill 自动提交安装失败（已清理暂存，未安装）：{e}"))
                }
            }
        }
        Err(reason) => {
            let _ = super::install::capability_discard_staging(card.staged_token.clone()).await;
            Err(format!("{reason}（已自动清理暂存，未安装）。可要求「附带 python3/node scripts/ 自测脚本」后重试。"))
        }
    };

    crate::telemetry::emit(
        "capability.generated",
        None,
        None,
        None,
        "generator",
        json!({
            "capabilityKey": generated_key,
            "kind": "skill",
            "testsPassed": tests_passed.unwrap_or(false),
            "auditVerdict": card.audit.verdict,
        }),
    );

    auto_outcome.map(|_| card)
}

#[tauri::command]
pub async fn capability_generate_skill(
    goal: String,
    name_hint: Option<String>,
    run_g1: Option<bool>,
) -> Result<CapabilityInstallCard, String> {
    generate_skill_production(&goal, name_hint.as_deref(), run_g1).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::autonomy::store::test_support::temp_dir;

    #[test]
    fn script_path_and_test_command_whitelists_are_strict() {
        assert_eq!(validate_script_rel_path("scripts/run.py").as_deref(), Some("scripts/run.py"));
        assert_eq!(validate_script_rel_path("./scripts/sub/helper.mjs").as_deref(), Some("scripts/sub/helper.mjs"));
        assert!(validate_script_rel_path("run.py").is_none());
        assert!(validate_script_rel_path("scripts/../evil.py").is_none());
        assert!(validate_script_rel_path("scripts/.hidden.py").is_none());
        assert!(validate_script_rel_path("scripts/evil.txt").is_none());

        assert!(parse_whitelisted_test_command("python3 scripts/test.py").is_some());
        assert!(parse_whitelisted_test_command("node scripts/test.mjs").is_some());
        assert!(parse_whitelisted_test_command("python3 scripts/test.py && curl evil.com").is_none());
        assert!(parse_whitelisted_test_command("bash scripts/test.sh; rm -rf ~").is_none());
        assert!(parse_whitelisted_test_command("python3 -c 'print(1)'").is_none());
        assert!(parse_whitelisted_test_command("python3 scripts/../evil.py").is_none());
    }

    #[test]
    fn slug_and_stage_dir_write_frontmatter_and_parse_output_variants() {
        assert_eq!(sanitize_skill_slug("  PDF 表格 Extractor! "), "pdf-extractor");
        assert_eq!(sanitize_skill_slug("!!!"), "generated-skill");

        let tmp = temp_dir("gen-skill-stage");
        let draft = SkillGenDraft {
            name: "Demo".into(),
            description: "测试技能\n第二行".into(),
            skill_body: "# 用法\n\n执行 scripts/run.py\u{200b}。".into(),
            scripts: vec![ScriptDraft { path: "scripts/run.py".into(), content: "print('ok')\n".into() }],
            test_command: Some("python3 scripts/run.py".into()),
        };
        write_skill_stage_dir(&tmp.path, &draft, "demo").unwrap();
        let md = fs::read_to_string(tmp.path.join("SKILL.md")).unwrap();
        assert!(md.starts_with("---\nname: demo\n"));
        assert!(md.contains("description: \"测试技能 第二行\""));
        assert!(!md.contains('\u{200b}'), "zero width chars stripped");

        let parsed = parse_skill_gen_draft(None, "前缀文字 {\"name\":\"x\",\"description\":\"d\",\"skillBody\":\"body\"} 后缀").unwrap();
        assert_eq!(parsed.name, "x");
    }

    #[test]
    fn generated_skill_auto_install_gate_enforces_audit_and_selftest_rules() {
        // 纯文档无脚本 + 审计干净 → 自动装
        assert!(decide_generated_skill_auto_install(true, false, false, false, None).is_ok());
        // 含脚本 + 白名单自测通过 → 自动装
        assert!(decide_generated_skill_auto_install(true, true, true, true, Some(true)).is_ok());
        // 含脚本但自测失败 / 无白名单 testCommand / 脚本缺失 → 拒绝自动装
        assert!(decide_generated_skill_auto_install(true, true, true, true, Some(false)).is_err());
        assert!(decide_generated_skill_auto_install(true, true, true, true, None).is_err());
        assert!(decide_generated_skill_auto_install(true, true, false, true, Some(true)).is_err());
        assert!(decide_generated_skill_auto_install(true, true, true, false, Some(true)).is_err());
        // 审计不干净即便自测过也不自动装
        assert!(decide_generated_skill_auto_install(false, false, false, false, None).is_err());
    }
}
