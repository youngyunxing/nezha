#!/usr/bin/env python3
"""飞流「删文件自动去废纸篓」安全助手（由 PreToolUse Hook 改写 rm 后调用）。

契约：
- 只把目标移入废纸篓（默认 ~/.Trash，可用 NEZHA_TRASH_DIR 覆盖测试路径），绝不永久 rm；
- 同名不覆盖：自动追加时间戳与序号，废纸篓原有内容永远不动；
- 保护系统根、家目录根、废纸篓本身等高危目标：遇到直接拒绝并返回非 0，绝不回退 rm；
- 语义对齐 `rm -f`：目标本来就不存在视为跳过成功（返回 0），方便 `rm -rf x && mkdir x` 一次跑通；
- 软链接只移动链接本身，不追进去动真实目录；
- 每次移动追加写一行审计 JSON 到 ~/.nezha/trash-audit.jsonl（可用 NEZHA_DATA_DIR 覆盖目录）。
"""

import datetime
import json
import os
import shutil
import sys

FLAG_SET = {"-f", "-r", "-R", "-rf", "-fr", "-i", "-d", "-P", "--force", "--recursive", "--directory"}


def normalize(p: str) -> str:
    s = p.strip()
    if not s:
        return ""
    home = os.path.expanduser("~")
    if s == "~":
        s = home
    elif s.startswith("~/"):
        s = home + s[1:]
    # 去掉末尾多余斜杠，避免 `rm -rf /tmp/dir/` 被当成「目录内容」语义之外的怪异输入
    if len(s) > 1:
        s = s.rstrip("/") or "/"
    return os.path.normpath(s)


def protected_paths(trash_dir: str) -> set[str]:
    home = os.path.normpath(os.path.expanduser("~"))
    roots = {
        "/",
        "/System",
        "/usr",
        "/bin",
        "/sbin",
        "/etc",
        "/private",
        "/private/etc",
        "/Library",
        "/Applications",
        "/Volumes",
        "/Users",
        os.path.normpath(home),
        os.path.normpath(trash_dir),
    }
    return roots


def is_protected(abs_path: str, protected: set[str]) -> bool:
    if abs_path in protected:
        return True
    # 目录里的关键目录本体也保护（如 ~/.Trash 或废纸篓子根）
    if os.path.normpath(abs_path) == os.path.normpath(os.path.expanduser("~/.Trash")):
        return True
    # 非软链接时校验 realpath 不为 / 或家目录根（防路径里含 .. 绕过）
    if not os.path.islink(abs_path):
        try:
            real = os.path.normpath(os.path.realpath(abs_path))
        except OSError:
            real = abs_path
        if real in {"/", os.path.normpath(os.path.expanduser("~"))}:
            return True
    return False


def unique_dest(trash_dir: str, src_abs: str) -> str:
    base = os.path.basename(src_abs.rstrip("/")) or "item"
    stamp = datetime.datetime.now().strftime("%Y%m%d-%H%M%S")
    candidate = os.path.join(trash_dir, f"{base}.{stamp}")
    idx = 1
    while os.path.lexists(candidate):
        candidate = os.path.join(trash_dir, f"{base}.{stamp}.{idx}")
        idx += 1
    return candidate


def append_audit(data_dir: str, entry: dict) -> None:
    try:
        os.makedirs(data_dir, exist_ok=True)
        log_path = os.path.join(data_dir, "trash-audit.jsonl")
        line = json.dumps(entry, ensure_ascii=False) + "\n"
        fd = os.open(log_path, os.O_WRONLY | os.O_CREAT | os.O_APPEND, 0o600)
        try:
            os.write(fd, line.encode("utf-8"))
        finally:
            os.close(fd)
        os.chmod(log_path, 0o600)
    except OSError:
        # 审计写失败不影响垃圾移动本身
        pass


def main(argv: list[str]) -> int:
    args = list(argv)

    home = os.path.normpath(os.path.expanduser("~"))
    trash_dir = normalize(os.environ.get("NEZHA_TRASH_DIR") or os.path.join(home, ".Trash"))
    data_dir = os.environ.get("NEZHA_DATA_DIR") or os.path.join(home, ".nezha")

    targets = []
    seen_dash = False
    for a in args:
        if not seen_dash and a == "--":
            seen_dash = True
            continue
        if not seen_dash and a.startswith("-"):
            # 保险：即便 hook 已滤过 flag，这里再忽略任何残留选项，不把 -rf 当文件名
            continue
        targets.append(a)

    if not targets:
        print("nezha-trash: no targets (nothing removed)")
        return 0

    try:
        os.makedirs(trash_dir, exist_ok=True)
    except OSError as e:
        print(f"nezha-trash: cannot create trash dir {trash_dir}: {e}", file=sys.stderr)
        return 1

    protected = protected_paths(trash_dir)
    moved = []
    failed = 0

    for raw in targets:
        norm = normalize(raw)
        if not norm:
            continue
        abs_p = norm if os.path.isabs(norm) else os.path.normpath(os.path.join(os.getcwd(), norm))
        if not os.path.lexists(abs_p):
            # rm -f 语义：不存在即成功跳过
            skipped_line = f"skip (not exists): {abs_p}"
            print(skipped_line)
            append_audit(data_dir, {"ts": datetime.datetime.now().isoformat(), "action": "skip_missing", "src": abs_p})
            continue
        if is_protected(abs_p, protected):
            print(f"nezha-trash: REFUSE protected path (not deleted): {abs_p}", file=sys.stderr)
            append_audit(data_dir, {"ts": datetime.datetime.now().isoformat(), "action": "refuse_protected", "src": abs_p})
            failed += 1
            continue

        dest = unique_dest(trash_dir, abs_p)
        try:
            os.rename(abs_p, dest)
        except OSError as e:
            # EXDEV（跨文件系统）等场景退化为 shutil.move（先完整复制到废纸篓成功后再清理源）
            if getattr(e, "errno", None) == 18:  # EXDEV
                try:
                    shutil.move(abs_p, dest)
                except Exception as e2:  # noqa: BLE001
                    print(f"nezha-trash: FAILED to move to trash: {abs_p} ({e2})", file=sys.stderr)
                    append_audit(data_dir, {"ts": datetime.datetime.now().isoformat(), "action": "error", "src": abs_p, "error": str(e2)[:200]})
                    failed += 1
                    continue
            else:
                print(f"nezha-trash: FAILED to move to trash: {abs_p} ({e})", file=sys.stderr)
                append_audit(data_dir, {"ts": datetime.datetime.now().isoformat(), "action": "error", "src": abs_p, "error": str(e)[:200]})
                failed += 1
                continue
        moved.append((abs_p, dest))
        print(f"moved to Trash (recoverable): {abs_p} -> {dest}")
        append_audit(
            data_dir,
            {"ts": datetime.datetime.now().isoformat(), "action": "move_to_trash", "src": abs_p, "dest": dest},
        )

    if moved:
        print(f"[nezha-trash] {len(moved)} item(s) moved to Trash (~/.Trash), recoverable, NOT permanently deleted.")
    return 1 if failed > 0 else 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
