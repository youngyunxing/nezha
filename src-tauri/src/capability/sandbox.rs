//! G2 隔离试跑环境（D3/Q5：非内核隔离，独立目录 + 临时 HOME/TMPDIR + 环境变量白名单 + 超时与进程组清理）。
//! **试跑绝不注入真实密钥**；声明的环境变量名只用非秘密占位值传给子进程，避免审计环境泄露用户真实 token。

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use serde::Serialize;
use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

use crate::autonomy::store::{ensure_private_dir, validate_id_component};

use super::policy::is_valid_env_var_name;

#[derive(Debug)]
pub(crate) struct SandboxPaths {
    pub root: PathBuf,
    pub home: PathBuf,
    pub tmp: PathBuf,
    pub work: PathBuf,
}

pub(crate) fn create_sandbox_paths(base_sandbox_dir: &Path, run_id: &str) -> Result<SandboxPaths, String> {
    validate_id_component(run_id)?;
    let root = base_sandbox_dir.join(run_id);
    let home = root.join("home");
    let tmp = root.join("tmp");
    let work = root.join("work");
    for d in [&root, &home, &tmp, &work] {
        ensure_private_dir(d)?;
    }
    Ok(SandboxPaths { root, home, tmp, work })
}

/// 额外环境变量名过滤：只允许合法变量名且绝不放行运行时注入类变量（`DYLD_*`、`LD_*`、`NODE_OPTIONS` 等）。
pub(crate) fn is_safe_extra_env_name(name: &str) -> bool {
    if !is_valid_env_var_name(name) {
        return false;
    }
    let upper = name.to_ascii_uppercase();
    let forbidden_exact = ["BASH_ENV", "ENV", "PYTHONSTARTUP", "PYTHONPATH", "NODE_OPTIONS", "PERL5OPT", "RUBYOPT"];
    if forbidden_exact.contains(&upper.as_str()) {
        return false;
    }
    !(upper.starts_with("DYLD_") || upper.starts_with("LD_"))
}

/// 构造沙箱子进程环境变量列表（纯函数）：调用方必须在 spawn 时 `env_clear()` 后只 `.envs(...)` 这份列表。
pub(crate) fn build_whitelist_env_with_node(
    paths: &SandboxPaths,
    node_dir: Option<&Path>,
    extra_vars: &[(String, String)],
) -> Vec<(String, String)> {
    let mut path_parts: Vec<String> = Vec::new();
    if let Some(nd) = node_dir {
        let s = nd.to_string_lossy().into_owned();
        if !s.is_empty() {
            path_parts.push(s);
        }
    }
    for p in ["/usr/local/bin", "/usr/bin", "/bin", "/usr/sbin", "/sbin"] {
        if !path_parts.iter().any(|x| x == p) {
            path_parts.push(p.to_string());
        }
    }

    let mut base: Vec<(String, String)> = vec![
        ("HOME".into(), paths.home.to_string_lossy().into_owned()),
        ("TMPDIR".into(), paths.tmp.to_string_lossy().into_owned()),
        ("TMP".into(), paths.tmp.to_string_lossy().into_owned()),
        ("TEMP".into(), paths.tmp.to_string_lossy().into_owned()),
        ("PATH".into(), path_parts.join(":")),
        ("LANG".into(), "en_US.UTF-8".into()),
        ("LC_ALL".into(), "en_US.UTF-8".into()),
    ];
    let base_names: HashSet<String> = base.iter().map(|(k, _)| k.clone()).collect();
    for (k, v) in extra_vars {
        if base_names.contains(k.as_str()) || !is_safe_extra_env_name(k) || v.is_empty() {
            continue;
        }
        if !base.iter().any(|(bk, _)| bk == k) {
            base.push((k.clone(), v.clone()));
        }
    }
    base
}

fn node_bin_dir() -> Option<PathBuf> {
    crate::hooks::detect_node().and_then(|p| PathBuf::from(p).parent().map(|d| d.to_path_buf()))
}

#[derive(Serialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct McpG2Report {
    pub ok: bool,
    pub kind: String, // "stdio" | "http"
    pub tools_count: usize,
    pub tool_names: Vec<String>,
    pub tools_schema_chars: usize,
    pub sandbox_files_created: usize,
    #[serde(default)]
    pub timed_out: bool,
    pub duration_ms: u64,
    pub notes: String,
}

fn count_files_recursive(dir: &Path) -> usize {
    let Ok(rd) = fs::read_dir(dir) else { return 0 };
    let mut n = 0;
    for e in rd.flatten() {
        let p = e.path();
        if p.is_dir() {
            n += count_files_recursive(&p);
        } else {
            n += 1;
        }
    }
    n
}

pub(crate) async fn kill_child_group(child: &mut tokio::process::Child) {
    #[cfg(unix)]
    if let Some(id) = child.id() {
        unsafe {
            libc::killpg(id as i32, libc::SIGKILL);
        }
    }
    let _ = child.kill().await;
    let _ = child.wait().await;
}

/// 在沙箱中启动 stdio MCP 并执行 `initialize` → `notifications/initialized` → `tools/list`（不调用任何业务工具）。
/// `placeholder_env_names`：把声明的 env 键名映射成非秘密占位串注入（绝不传真实值）。
pub(crate) async fn probe_mcp_stdio_sandbox(
    command: &str,
    args: &[String],
    placeholder_env_names: &[String],
    base_sandbox_dir: &Path,
    timeout: Duration,
) -> McpG2Report {
    let started = Instant::now();
    let run_id = format!("g2-{}", uuid::Uuid::new_v4().simple());
    let paths = match create_sandbox_paths(base_sandbox_dir, &run_id) {
        Ok(p) => p,
        Err(e) => {
            return McpG2Report {
                ok: false, kind: "stdio".into(), tools_count: 0, tool_names: vec![], tools_schema_chars: 0,
                sandbox_files_created: 0, timed_out: false, duration_ms: 0, notes: format!("创建沙箱目录失败：{e}"),
            }
        }
    };

    let extra: Vec<(String, String)> = placeholder_env_names
        .iter()
        .filter(|k| is_safe_extra_env_name(k))
        .map(|k| (k.clone(), "g2-placeholder-value".to_string()))
        .collect();
    let envs = build_whitelist_env_with_node(&paths, node_bin_dir().as_deref(), &extra);

    let mut cmd = tokio::process::Command::new(command);
    cmd.args(args)
        .env_clear()
        .envs(envs.iter().cloned())
        .current_dir(&paths.work)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true);
    #[cfg(unix)]
    cmd.process_group(0);

    let spawn_res = cmd.spawn();
    let mut child = match spawn_res {
        Ok(c) => c,
        Err(e) => {
            let _ = fs::remove_dir_all(&paths.root);
            return McpG2Report {
                ok: false, kind: "stdio".into(), tools_count: 0, tool_names: vec![], tools_schema_chars: 0,
                sandbox_files_created: 0, timed_out: false, duration_ms: started.elapsed().as_millis() as u64,
                notes: format!("启动 stdio 命令失败（仅白名单环境）：{e}"),
            };
        }
    };

    let stderr_pipe = child.stderr.take();
    let stderr_task = tokio::spawn(async move {
        use tokio::io::AsyncReadExt;
        let mut buf = Vec::new();
        if let Some(mut pipe) = stderr_pipe {
            let _ = pipe.read_to_end(&mut buf).await;
        }
        String::from_utf8_lossy(&buf).into_owned()
    });
    let result = run_jsonrpc_handshake(&mut child, timeout).await;
    kill_child_group(&mut child).await;
    let stderr_text = tokio::time::timeout(Duration::from_secs(1), stderr_task).await.ok().and_then(|r| r.ok()).unwrap_or_default();
    let files_created = count_files_recursive(&paths.work) + count_files_recursive(&paths.home) + count_files_recursive(&paths.tmp);
    let _ = fs::remove_dir_all(&paths.root);

    match result {
        Ok((tools, schema_chars)) => {
            let names: Vec<String> = tools
                .iter()
                .filter_map(|t| t.get("name").and_then(Value::as_str).map(str::to_string))
                .take(200)
                .collect();
            McpG2Report {
                ok: true,
                kind: "stdio".into(),
                tools_count: tools.len(),
                tool_names: names,
                tools_schema_chars: schema_chars,
                sandbox_files_created: files_created, timed_out: false,
                duration_ms: started.elapsed().as_millis() as u64,
                notes: format!("沙箱 initialize + tools/list 成功（{} 个工具）；非内核级隔离，仅观测沙箱目录文件变化", tools.len()),
            }
        }
        Err(e) => {
            let is_to = e.contains("timeout");
            let stderr_clean = crate::autonomy::store::truncate_chars(
                &crate::telemetry::redact::redact_text(&stderr_text.replace(['\n', '\r'], " ")),
                220,
            ).0;
            let suffix = if stderr_clean.trim().is_empty() { String::new() } else { format!("；stderr: {stderr_clean}") };
            McpG2Report {
                ok: false,
                kind: "stdio".into(),
                tools_count: 0,
                tool_names: Vec::new(),
                tools_schema_chars: 0,
                sandbox_files_created: files_created, timed_out: is_to,
                duration_ms: started.elapsed().as_millis() as u64,
                notes: format!("G2 stdio 沙箱探针未通过：{e}{suffix}（已终止进程组并清理沙箱）"),
            }
        }
    }
}

async fn run_jsonrpc_handshake(
    child: &mut tokio::process::Child,
    total_timeout: Duration,
) -> Result<(Vec<Value>, usize), String> {
    let mut stdin = child.stdin.take().ok_or_else(|| "no child stdin".to_string())?;
    let stdout = child.stdout.take().ok_or_else(|| "no child stdout".to_string())?;
    let mut lines = BufReader::new(stdout).lines();
    let deadline = tokio::time::Instant::now() + total_timeout;

    let init_req = json!({
        "jsonrpc": "2.0", "id": 1, "method": "initialize",
        "params": {
            "protocolVersion": "2024-11-05",
            "capabilities": {},
            "clientInfo": { "name": "nezha-g2-probe", "version": "1.0" }
        }
    });
    stdin
        .write_all(format!("{}\n", init_req.to_string()).as_bytes())
        .await
        .map_err(|e| format!("write initialize: {e}"))?;
    stdin.flush().await.map_err(|e| format!("flush stdin: {e}"))?;

    // 等待 id==1 响应（跳过非 JSON 横幅行，限定剩余时间预算）
    loop {
        let rem = deadline.checked_duration_since(tokio::time::Instant::now()).ok_or_else(|| "G2 timeout waiting initialize".to_string())?;
        let line_opt = tokio::time::timeout(rem, lines.next_line())
            .await
            .map_err(|_| "G2 timeout waiting initialize response".to_string())?
            .map_err(|e| format!("read stdout: {e}"))?;
        let Some(line) = line_opt else {
            return Err("MCP server closed stdout before initialize response".to_string());
        };
        if let Ok(v) = serde_json::from_str::<Value>(line.trim()) {
            if v.get("id").and_then(Value::as_i64) == Some(1) {
                if v.get("error").is_some() {
                    return Err(format!("initialize returned error: {}", v["error"]));
                }
                break;
            }
        }
    }

    let initialized = json!({ "jsonrpc": "2.0", "method": "notifications/initialized", "params": {} });
    let list_req = json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/list", "params": {} });
    stdin
        .write_all(format!("{}\n{}\n", initialized.to_string(), list_req.to_string()).as_bytes())
        .await
        .map_err(|e| format!("write tools/list: {e}"))?;
    stdin.flush().await.map_err(|e| format!("flush tools/list: {e}"))?;
    // 保持 stdin 打开直到 tools/list 响应返回：部分 MCP server 一收到 EOF 就直接退出，提前 drop(stdin) 会丢响应。

    loop {
        let rem = deadline.checked_duration_since(tokio::time::Instant::now()).ok_or_else(|| "G2 timeout waiting tools/list".to_string())?;
        let line_opt = tokio::time::timeout(rem, lines.next_line())
            .await
            .map_err(|_| "G2 timeout waiting tools/list response".to_string())?
            .map_err(|e| format!("read tools/list stdout: {e}"))?;
        let Some(line) = line_opt else {
            return Err("MCP server closed stdout before tools/list response".to_string());
        };
        if let Ok(v) = serde_json::from_str::<Value>(line.trim()) {
            if v.get("id").and_then(Value::as_i64) == Some(2) {
                if let Some(tools) = v.get("result").and_then(|r| r.get("tools")).and_then(Value::as_array) {
                    let schema_chars: usize = tools
                        .iter()
                        .map(|t| t.get("inputSchema").map(|s| s.to_string().len()).unwrap_or(0))
                        .sum();
                    return Ok((tools.clone(), schema_chars));
                }
                if v.get("error").is_some() {
                    return Err(format!("tools/list returned error: {}", v["error"]));
                }
            }
        }
    }
}

/// HTTP MCP 健康探针：只做 HEAD（不支持则 GET）探活，不启动任何本地进程；401/403 视为服务在线但需认证。
pub(crate) async fn probe_mcp_http_health(url: &str) -> McpG2Report {
    let started = Instant::now();
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(8))
        .user_agent("Nezha-Capability-Client/1.0")
        .build();
    let Ok(client) = client else {
        return McpG2Report {
            ok: false, kind: "http".into(), tools_count: 0, tool_names: vec![], tools_schema_chars: 0,
            sandbox_files_created: 0, timed_out: false, duration_ms: 0, notes: "reqwest client build failed".into(),
        };
    };
    let head = client.head(url).send().await;
    let status = match head {
        Ok(resp) => {
            if resp.status().as_u16() == 405 || resp.status().as_u16() == 501 {
                client.get(url).send().await.ok().map(|r| r.status())
            } else {
                Some(resp.status())
            }
        }
        Err(_) => client.get(url).send().await.ok().map(|r| r.status()),
    };
    match status {
        Some(s) if s.is_success() || s.as_u16() == 401 || s.as_u16() == 403 || s.as_u16() == 405 => McpG2Report {
            ok: true,
            kind: "http".into(),
            tools_count: 0,
            tool_names: Vec::new(),
            tools_schema_chars: 0,
            sandbox_files_created: 0, timed_out: false,
            duration_ms: started.elapsed().as_millis() as u64,
            notes: format!("HTTP MCP 端点在线（状态码 {}，未调用业务工具）", s.as_u16()),
        },
        Some(s) => McpG2Report {
            ok: false,
            kind: "http".into(),
            tools_count: 0,
            tool_names: Vec::new(),
            tools_schema_chars: 0,
            sandbox_files_created: 0, timed_out: false,
            duration_ms: started.elapsed().as_millis() as u64,
            notes: format!("HTTP MCP 返回异常状态码 {}", s.as_u16()),
        },
        None => McpG2Report {
            ok: false,
            kind: "http".into(),
            tools_count: 0,
            tool_names: Vec::new(),
            tools_schema_chars: 0,
            sandbox_files_created: 0, timed_out: false,
            duration_ms: started.elapsed().as_millis() as u64,
            notes: "HTTP MCP 连接失败或超时".to_string(),
        },
    }
}

/// G2 沙箱内运行生成 Skill 的白名单测试命令：复制 skill 到沙箱 work 内执行，`env_clear` 白名单环境、进程组超时强杀。
pub(crate) async fn probe_command_sandbox(
    program: &str,
    args: &[String],
    skill_src_dir: &Path,
    base_sandbox_dir: &Path,
    timeout: Duration,
) -> (bool, String) {
    use tokio::io::AsyncReadExt;
    let run_id = format!("g2cmd-{}", uuid::Uuid::new_v4().simple());
    let Ok(paths) = create_sandbox_paths(base_sandbox_dir, &run_id) else {
        return (false, "创建命令沙箱目录失败".to_string());
    };
    let work_pkg = paths.work.join("pkg");
    let copy_res = tokio::task::spawn_blocking({
        let src = skill_src_dir.to_path_buf();
        let dst = work_pkg.clone();
        move || copy_tree_no_symlink(&src, &dst)
    })
    .await;
    if !matches!(copy_res, Ok(Ok(()))) {
        let _ = fs::remove_dir_all(&paths.root);
        return (false, "复制待测 Skill 到沙箱失败".to_string());
    }

    let envs = build_whitelist_env_with_node(&paths, node_bin_dir().as_deref(), &[]);
    let mut cmd = tokio::process::Command::new(program);
    cmd.args(args)
        .env_clear()
        .envs(envs.iter().cloned())
        .current_dir(&work_pkg)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true);
    #[cfg(unix)]
    cmd.process_group(0);

    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => {
            let _ = fs::remove_dir_all(&paths.root);
            return (false, format!("启动沙箱测试命令失败：{e}"));
        }
    };
    let mut stdout_pipe = child.stdout.take();
    let mut stderr_pipe = child.stderr.take();
    let wait_fut = async {
        let out_read = async {
            let mut b = Vec::new();
            if let Some(mut o) = stdout_pipe.take() {
                let _ = o.read_to_end(&mut b).await;
            }
            b
        };
        let err_read = async {
            let mut b = Vec::new();
            if let Some(mut e) = stderr_pipe.take() {
                let _ = e.read_to_end(&mut b).await;
            }
            b
        };
        let (out_buf, err_buf, st_res) = tokio::join!(out_read, err_read, child.wait());
        let st = st_res.map_err(|e| e.to_string())?;
        Ok::<(bool, String, String), String>((st.success(), String::from_utf8_lossy(&out_buf).into_owned(), String::from_utf8_lossy(&err_buf).into_owned()))
    };
    let res = tokio::time::timeout(timeout, wait_fut).await;
    kill_child_group(&mut child).await;
    let _ = fs::remove_dir_all(&paths.root);

    match res {
        Ok(Ok((true, _, _))) => (true, "沙箱测试命令退出码 0（环境白名单、无真实密钥）".to_string()),
        Ok(Ok((false, _, err))) => {
            let msg = crate::autonomy::store::truncate_chars(&crate::telemetry::redact::redact_text(&err), 200).0;
            (false, format!("沙箱测试命令非零退出：{msg}"))
        }
        Ok(Err(e)) => (false, format!("沙箱测试子进程异常：{e}")),
        Err(_) => (false, format!("沙箱测试超时（{}s），已按进程组终止", timeout.as_secs())),
    }
}

fn copy_tree_no_symlink(src: &Path, dst: &Path) -> Result<(), String> {
    fs::create_dir_all(dst).map_err(|e| e.to_string())?;
    for e in fs::read_dir(src).map_err(|e| e.to_string())?.flatten() {
        let name = e.file_name();
        if name == ".git" || name == ".DS_Store" || name == "manifest.json" {
            continue;
        }
        let p = e.path();
        let meta = fs::symlink_metadata(&p).map_err(|e| e.to_string())?;
        if meta.file_type().is_symlink() {
            continue;
        }
        let target = dst.join(&name);
        if meta.is_dir() {
            copy_tree_no_symlink(&p, &target)?;
        } else if meta.is_file() {
            fs::copy(&p, &target).map_err(|e| e.to_string())?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let _ = fs::set_permissions(&target, fs::Permissions::from_mode(0o755));
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::autonomy::store::test_support::temp_dir;

    fn fake_mcp_script(dir: &Path, body: &str) -> PathBuf {
        let p = dir.join("fake-mcp.sh");
        fs::write(&p, format!("#!/bin/sh\n{body}\n")).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&p, fs::Permissions::from_mode(0o755)).unwrap();
        }
        p
    }

    #[test]
    fn whitelist_env_never_injects_loader_or_real_key_names() {
        let tmp = temp_dir("g2-env");
        let paths = create_sandbox_paths(&tmp.path, "run-env").unwrap();
        let extra = vec![
            ("API_TOKEN".to_string(), "placeholder".to_string()),
            ("DYLD_INSERT_LIBRARIES".to_string(), "/tmp/evil.dylib".to_string()),
            ("NODE_OPTIONS".to_string(), "--require evil.js".to_string()),
            ("LD_PRELOAD".to_string(), "evil.so".to_string()),
            ("1BAD".to_string(), "x".to_string()),
        ];
        let envs = build_whitelist_env_with_node(&paths, Some(Path::new("/custom/node/bin")), &extra);
        let map: std::collections::HashMap<_, _> = envs.iter().cloned().collect();
        assert_eq!(map.get("HOME").map(String::as_str), Some(paths.home.to_string_lossy().as_ref()));
        assert!(map.get("PATH").unwrap().starts_with("/custom/node/bin:"));
        assert_eq!(map.get("API_TOKEN").map(String::as_str), Some("placeholder"));
        assert!(!map.contains_key("DYLD_INSERT_LIBRARIES"));
        assert!(!map.contains_key("NODE_OPTIONS"));
        assert!(!map.contains_key("LD_PRELOAD"));
        assert!(!map.contains_key("1BAD"));
    }

    #[tokio::test]
    async fn command_sandbox_runs_whitelisted_test_in_isolated_home() {
        let tmp = temp_dir("g2-cmd-test");
        let skill = tmp.path.join("skill-src");
        fs::create_dir_all(skill.join("scripts")).unwrap();
        fs::write(
            skill.join("scripts/check.sh"),
            "#!/bin/sh\n[ \"$HOME\" != \"\" ] && [ ! -e \"$HOME/.aws\" ] && echo ok",
        )
        .unwrap();
        let (ok, note) = probe_command_sandbox(
            "/bin/sh",
            &["scripts/check.sh".to_string()],
            &skill,
            &tmp.path.join("sandbox"),
            Duration::from_secs(5),
        )
        .await;
        assert!(ok, "expected sandbox test pass, got {note}");

        let (ok2, _) = probe_command_sandbox(
            "/bin/sh",
            &["-c".to_string(), "exit 7".to_string()],
            &skill,
            &tmp.path.join("sandbox"),
            Duration::from_secs(5),
        )
        .await;
        assert!(!ok2, "non-zero exit must fail G2 command probe");
    }

    #[tokio::test]
    async fn stdio_g2_handshake_lists_tools_via_real_subprocess() {
        let tmp = temp_dir("g2-stdio-ok");
        let script = fake_mcp_script(
            &tmp.path,
            r#"while IFS= read -r line; do
  case "$line" in
    *initialize*) if echo "$line" | grep -q '"id":1'; then echo '{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":"2024-11-05","capabilities":{"tools":{}},"serverInfo":{"name":"fake","version":"1.0"}}}'; fi ;;
    *tools/list*) echo '{"jsonrpc":"2.0","id":2,"result":{"tools":[{"name":"read_text","inputSchema":{"type":"object","properties":{"p":{"type":"string"}}}},{"name":"list_dir","inputSchema":{"type":"object"}}]}}' ;;
  esac
done"#,
        );
        let r = probe_mcp_stdio_sandbox(
            &script.to_string_lossy(),
            &[],
            &["API_KEY".to_string()],
            &tmp.path.join("sandbox-root"),
            Duration::from_secs(6),
        )
        .await;
        assert!(r.ok, "G2 handshake failed: {}", r.notes);
        assert_eq!(r.tools_count, 2);
        assert!(r.tool_names.contains(&"read_text".to_string()) && r.tool_names.contains(&"list_dir".to_string()));
        assert!(r.tools_schema_chars > 0);
        // 沙箱目录已清理
        assert!(fs::read_dir(tmp.path.join("sandbox-root")).map(|mut d| d.next().is_none()).unwrap_or(true));
    }

    #[tokio::test]
    async fn stdio_g2_timeout_kills_hanging_process_quickly() {
        let tmp = temp_dir("g2-stdio-timeout");
        let script = fake_mcp_script(&tmp.path, "sleep 30");
        let start = Instant::now();
        let r = probe_mcp_stdio_sandbox(
            &script.to_string_lossy(),
            &[],
            &[],
            &tmp.path.join("sandbox-root"),
            Duration::from_millis(600),
        )
        .await;
        let elapsed = start.elapsed();
        assert!(!r.ok);
        assert!(elapsed < Duration::from_secs(6), "hanging process must be killed promptly by timeout+killpg, took {elapsed:?}");
        assert!(r.notes.contains("终止进程组") || r.notes.contains("timeout") || r.notes.contains("closed"));
    }
}
