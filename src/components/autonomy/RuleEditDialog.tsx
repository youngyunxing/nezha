import { useState } from "react";
import * as Dialog from "@radix-ui/react-dialog";
import { Plus, X } from "lucide-react";
import type { Rule, RuleTrigger } from "../../types";
import { ruleKindLabel } from "./autonomyFormat";

const KINDS = ["preference", "pitfall", "process", "fact", "decision", "safety"];

export function RuleEditDialog({
  open,
  initial,
  busy,
  onClose,
  onSubmit,
}: {
  open: boolean;
  /** null = 新建 manual 规则；非空 = 编辑已有规则 */
  initial: Rule | null;
  busy: boolean;
  onClose: () => void;
  onSubmit: (payload: {
    isNew: boolean;
    baseRule: Rule | null;
    title: string;
    statement: string;
    kind: string;
    scope: string;
    triggers: RuleTrigger[];
    rationale: string;
  }) => void;
}) {
  const [title, setTitle] = useState(initial?.title ?? "");
  const [statement, setStatement] = useState(initial?.statement ?? "");
  const [kind, setKind] = useState<string>(initial?.kind ?? "process");
  const [scope, setScope] = useState<string>(initial?.scope === "global" ? "global" : "project");
  const [triggers, setTriggers] = useState<RuleTrigger[]>(initial?.triggers ?? []);
  const [kwInput, setKwInput] = useState("");
  const [rationale, setRationale] = useState(initial?.rationale ?? "用户手动维护的规则");
  const [error, setError] = useState("");

  const addTrigger = () => {
    const v = kwInput.trim().slice(0, 60);
    if (!v) return;
    if (triggers.some((t) => t.value.toLowerCase() === v.toLowerCase())) {
      setKwInput("");
      return;
    }
    if (triggers.length >= 4) {
      setError("触发词最多 4 个");
      return;
    }
    setTriggers([...triggers, { kind: "keyword", value: v }]);
    setKwInput("");
    setError("");
  };

  const submit = () => {
    const st = statement.trim();
    if (!st) {
      setError("请填写规则内容");
      return;
    }
    if (Array.from(st).length > 200) {
      setError("规则内容请控制在 200 字以内");
      return;
    }
    if (triggers.length === 0) {
      setError("请至少添加 1 个触发关键词，便于按当前输入命中这条规则");
      return;
    }
    if (!rationale.trim()) {
      setError("请填写一句依据说明");
      return;
    }
    setError("");
    onSubmit({
      isNew: !initial,
      baseRule: initial,
      title: title.trim() || st.slice(0, 20),
      statement: st,
      kind,
      scope: initial ? initial.scope : scope,
      triggers,
      rationale: rationale.trim(),
    });
  };

  return (
    <Dialog.Root open={open} onOpenChange={(o) => !o && onClose()}>
      <Dialog.Portal>
        <Dialog.Overlay className="au-overlay" />
        <Dialog.Content className="au-dialog-content" aria-describedby={undefined}>
          <div className="au-card-head">
            <Dialog.Title asChild>
              <span className="au-card-title">{initial ? "编辑规则" : "手动新增规则"}</span>
            </Dialog.Title>
            <button type="button" className="au-icon-btn" aria-label="关闭规则编辑" onClick={onClose}>
              <X size={15} />
            </button>
          </div>

          <div className="au-field">
            <span className="au-field-label">规则内容（一句话可执行要求，≤200 字）</span>
            <textarea
              className="au-textarea"
              aria-label="规则内容"
              placeholder="例如：构建验证使用临时 outDir，避免触发 safe-delete 拦截"
              value={statement}
              onChange={(e) => setStatement(e.target.value)}
            />
          </div>

          <div className="au-field">
            <span className="au-field-label">标题（可选）</span>
            <input
              className="au-input"
              aria-label="规则标题"
              value={title}
              onChange={(e) => setTitle(e.target.value)}
              placeholder="简短标题，不填则自动截取"
            />
          </div>

          <div className="au-field">
            <span className="au-field-label">类型</span>
            <div className="au-chips" role="group" aria-label="规则类型">
              {KINDS.map((k) => (
                <button
                  key={k}
                  type="button"
                  className="au-chip"
                  aria-pressed={kind === k}
                  onClick={() => setKind(k)}
                >
                  {ruleKindLabel(k)}
                </button>
              ))}
            </div>
          </div>

          {!initial && (
            <div className="au-field">
              <span className="au-field-label">范围（项目规则可同步进项目 CLAUDE.md 托管区块；全局规则只走动态注入）</span>
              <div className="au-chips" role="group" aria-label="规则范围">
                <button type="button" className="au-chip" aria-pressed={scope === "project"} onClick={() => setScope("project")}>
                  仅当前项目
                </button>
                <button type="button" className="au-chip" aria-pressed={scope === "global"} onClick={() => setScope("global")}>
                  全局所有项目
                </button>
              </div>
            </div>
          )}

          <div className="au-field">
            <span className="au-field-label">触发关键词（输入含这些词时才注入，不会每轮都占 token）</span>
            {triggers.length > 0 && (
              <div className="au-chips">
                {triggers.map((t, i) => (
                  <span key={`${t.kind}-${t.value}`} className="au-trigger-chip">
                    {t.kind !== "keyword" ? `${t.kind}:` : ""}
                    {t.value}
                    <button
                      type="button"
                      className="au-trigger-remove"
                      aria-label={`移除触发词 ${t.value}`}
                      onClick={() => setTriggers(triggers.filter((_, idx) => idx !== i))}
                    >
                      <X size={11} />
                    </button>
                  </span>
                ))}
              </div>
            )}
            <div className="au-toolbar">
              <input
                className="au-input"
                aria-label="新触发关键词"
                placeholder="输入触发词后回车或点添加"
                value={kwInput}
                onChange={(e) => setKwInput(e.target.value)}
                onKeyDown={(e) => {
                  if (e.key === "Enter" && !e.nativeEvent.isComposing) {
                    e.preventDefault();
                    addTrigger();
                  }
                }}
              />
              <button type="button" className="au-btn" onClick={addTrigger}>
                <Plus size={12} />
                添加
              </button>
            </div>
          </div>

          <div className="au-field">
            <span className="au-field-label">依据说明</span>
            <input
              className="au-input"
              aria-label="依据说明"
              value={rationale}
              onChange={(e) => setRationale(e.target.value)}
            />
          </div>

          {error && (
            <div className="au-notice" data-tone="error" role="alert">
              {error}
            </div>
          )}
          <div className="au-footer-end">
            <button type="button" className="au-btn au-btn-ghost" onClick={onClose}>
              取消
            </button>
            <button type="button" className="au-btn au-btn-primary" disabled={busy} onClick={submit}>
              {initial ? "保存修改" : "创建并启用"}
            </button>
          </div>
        </Dialog.Content>
      </Dialog.Portal>
    </Dialog.Root>
  );
}
