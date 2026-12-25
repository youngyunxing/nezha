import "@testing-library/jest-dom";
import { beforeEach, describe, expect, it, vi } from "vitest";
import { fireEvent, render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import type { ModelPolicy, ModelProfile, ModelsState, Task } from "../types";
import { I18nProvider } from "../i18n";
import {
  normalizeModelInput,
  resolveModelSelection,
  taskModelLabel,
} from "../utils/modelSelection";
import { NewTaskDialog } from "../components/new-task/NewTaskDialog";
import { ModelRoutingPanel } from "../components/app-settings/ModelRoutingPanel";
import { TaskListItem } from "../components/task-panel/TaskListItem";

const { invokeMock } = vi.hoisted(() => ({ invokeMock: vi.fn() }));
vi.mock("@tauri-apps/api/core", () => ({ invoke: invokeMock }));

// jsdom 中 modal Dialog 的 FocusScope 会与外挂到 body 的 Select Portal 抢焦点导致死循环；
// 测试里只 mock Select 原语为等价的内联受控实现（生产代码仍用真实 Radix Select 不变）。
vi.mock("@radix-ui/react-select", async () => {
  const React = await import("react");
  interface CtxVal {
    value: string;
    onValueChange: (v: string) => void;
    open: boolean;
    setOpen: (o: boolean) => void;
  }
  const Ctx = React.createContext<CtxVal | null>(null);
  const useCtx = () => {
    const c = React.useContext(Ctx);
    if (!c) throw new Error("Select context missing");
    return c;
  };
  return {
    Root: (props: { value: string; onValueChange: (v: string) => void; children?: React.ReactNode }) => {
      const [open, setOpen] = React.useState(false);
      return React.createElement(
        Ctx.Provider,
        { value: { value: props.value, onValueChange: props.onValueChange, open, setOpen } },
        props.children,
      );
    },
    Trigger: (props: Record<string, unknown> & { children?: React.ReactNode }) => {
      const ctx = useCtx();
      const rest = { ...props };
      delete rest.children;
      return React.createElement(
        "button",
        {
          ...rest,
          type: "button",
          role: "combobox",
          "aria-expanded": ctx.open,
          onClick: () => ctx.setOpen(!ctx.open),
        },
        props.children,
      );
    },
    Value: (props: { children?: React.ReactNode }) =>
      React.createElement("span", null, props.children),
    Icon: (props: { children?: React.ReactNode }) =>
      React.createElement("span", null, props.children),
    Portal: (props: { children?: React.ReactNode }) =>
      React.createElement(React.Fragment, null, props.children),
    Content: (props: { children?: React.ReactNode }) => {
      const ctx = useCtx();
      return ctx.open ? React.createElement("div", { role: "listbox" }, props.children) : null;
    },
    Viewport: (props: { children?: React.ReactNode }) =>
      React.createElement(React.Fragment, null, props.children),
    Item: (props: { value: string; children?: React.ReactNode }) => {
      const ctx = useCtx();
      return React.createElement(
        "button",
        {
          type: "button",
          role: "option",
          "aria-selected": ctx.value === props.value,
          onClick: () => {
            ctx.onValueChange(props.value);
            ctx.setOpen(false);
          },
        },
        props.children,
      );
    },
    ItemText: (props: { children?: React.ReactNode }) =>
      React.createElement("span", null, props.children),
    ItemIndicator: (props: { children?: React.ReactNode }) =>
      React.createElement("span", null, props.children),
  };
});

const FAST_ID = "ccs-claude-ollama--deepseek-v4.1-flash";
const KIMI_ID = "ccs-claude-kimi--k3.2-flash";

function profile(id: string, label: string, provider: string): ModelProfile {
  return { id, label, provider, oneM: true, source: "cc-switch-stack" };
}

function makePolicy(): ModelPolicy {
  return {
    tiers: { fast: FAST_ID, standard: KIMI_ID, deep: KIMI_ID },
    roles: { router: "fast", subagent: "fast" },
    thresholds: { fastUpToDifficulty: 2, deepAtDifficulty: 4 },
    reviewCrossModel: true,
    maxDelegationDepth: 1,
    maxSubtasks: 4,
  };
}

function makeState(): ModelsState {
  return {
    profiles: [
      profile(FAST_ID, "ollama · deepseek-v4.1-flash", "ollama"),
      profile(KIMI_ID, "kimi · k3.2-flash", "kimi"),
    ],
    policy: makePolicy(),
    proxyHealthy: true,
    stackModeActive: true,
    baseUrl: "http://127.0.0.1:15721",
    ccSwitchAutoImportError: null,
  };
}

function mockInvokeBase(state: ModelsState) {
  invokeMock.mockImplementation(async (cmd: string, args?: Record<string, unknown>) => {
    if (cmd === "models_get_state") return state;
    if (cmd === "models_save") return (args as { policy: ModelPolicy }).policy;
    if (cmd === "models_add_manual") return (args as { input: unknown }).input;
    if (cmd === "models_probe_model") {
      const id = (args as { id: string }).id;
      return { modelId: id, ok: true, latencyMs: 1234, error: null };
    }
    return {};
  });
}

beforeEach(() => {
  invokeMock.mockReset();
  mockInvokeBase(makeState());
});

describe("model selection pure helpers", () => {
  it("① 自动选择返回空 modelId/modelTier（不传 --model）", () => {
    expect(resolveModelSelection("auto", makePolicy())).toEqual({});
    expect(resolveModelSelection("", makePolicy())).toEqual({});
  });

  it("② 档位选择解析出 modelTier 与基础 modelId（剥 [1m]；未映射档只记 tier）", () => {
    const p = makePolicy();
    p.tiers.fast = `${FAST_ID}[1m]`;
    expect(resolveModelSelection("tier:fast", p)).toEqual({
      modelId: FAST_ID,
      modelTier: "fast",
    });
    p.tiers.standard = "";
    expect(resolveModelSelection("tier:standard", p)).toEqual({ modelTier: "standard" });
  });

  it("③ 具体模型选择只给 modelId 并归一 [1m]，normalizeModelInput 拆 oneM", () => {
    expect(resolveModelSelection(`model:${KIMI_ID}[1m]`, makePolicy())).toEqual({
      modelId: KIMI_ID,
    });
    expect(normalizeModelInput(" my-model[1m] ")).toEqual({ id: "my-model", oneM: true });
  });

  it("⑧ 任务模型标签：有模型返回短标签，老任务返回 null；TaskListItem 按此渲染徽标", () => {
    expect(taskModelLabel({ modelId: KIMI_ID, modelTier: "deep" })).toBe("k3.2-flash");
    expect(taskModelLabel({ modelTier: "fast" })).toBe("fast");
    expect(taskModelLabel({})).toBeNull();

    const baseTask: Task = {
      id: "t1",
      projectId: "p1",
      prompt: "测试任务",
      name: "测试任务",
      agent: "claude",
      permissionMode: "ask",
      status: "idle",
      createdAt: 1,
      modelId: KIMI_ID,
    };
    const { rerender } = render(
      <I18nProvider>
        <TaskListItem
          task={baseTask}
          selected={false}
          onClick={() => {}}
          onContextMenu={() => {}}
          renaming={false}
          onRenameSubmit={() => {}}
          onRenameCancel={() => {}}
        />
      </I18nProvider>,
    );
    expect(screen.getByText("k3.2-flash")).toBeInTheDocument();
    const oldTask: Task = { ...baseTask, modelId: undefined };
    rerender(
      <I18nProvider>
        <TaskListItem
          task={oldTask}
          selected={false}
          onClick={() => {}}
          onContextMenu={() => {}}
          renaming={false}
          onRenameSubmit={() => {}}
          onRenameCancel={() => {}}
        />
      </I18nProvider>,
    );
    expect(screen.queryByText("k3.2-flash")).not.toBeInTheDocument();
  });
});

describe("NewTaskDialog model field", () => {
  it("④ 选择 fast 档提交带 modelId/modelTier；默认自动提交不带 modelId", async () => {
    const user = userEvent.setup();
    const onCreateA = vi.fn();
    const first = render(
      <I18nProvider>
        <NewTaskDialog projectPath="/tmp/p" repoPath="/tmp/p" onCancel={() => {}} onCreate={onCreateA} />
      </I18nProvider>,
    );
    const trigger = await screen.findByRole("combobox", { name: "模型" });
    await user.click(trigger);
    const allOptions = screen.getAllByRole("option");
    expect(allOptions).toHaveLength(5);
    expect(allOptions.some((o) => (o.textContent ?? "").includes("均衡标准"))).toBe(false);
    const fastOption = screen.getByRole("option", { name: /基础 \/ 快速/ });
    expect(fastOption.textContent).toContain("deepseek-v4.1-flash");
    expect(screen.getByRole("option", { name: /高级 \/ 复杂/ }).textContent).toContain("k3.2-flash");
    await user.click(fastOption);
    const submitBtn = document.querySelector('button[type="submit"]') as HTMLButtonElement;
    await user.click(submitBtn);
    expect(onCreateA).toHaveBeenCalledTimes(1);
    expect(onCreateA.mock.calls[0][0]).toMatchObject({
      modelTier: "fast",
      modelId: FAST_ID,
    });
    first.unmount();

    const onCreateAuto = vi.fn();
    render(
      <I18nProvider>
        <NewTaskDialog projectPath="/tmp/p" repoPath="/tmp/p" onCancel={() => {}} onCreate={onCreateAuto} />
      </I18nProvider>,
    );
    await screen.findByRole("combobox", { name: "模型" });
    const submitAuto = document.querySelector('button[type="submit"]') as HTMLButtonElement;
    await user.click(submitAuto);
    expect(onCreateAuto).toHaveBeenCalledTimes(1);
    expect(onCreateAuto.mock.calls[0][0].modelId).toBeUndefined();
    expect(onCreateAuto.mock.calls[0][0].modelTier).toBeUndefined();
  });
});

describe("ModelRoutingPanel", () => {
  it("⑤ 简洁两档卡布局（角色默认折叠）展示状态；改高级卡映射保存时 policy 正确且无 [1m]", async () => {
    const user = userEvent.setup();
    render(
      <I18nProvider>
        <ModelRoutingPanel />
      </I18nProvider>,
    );
    await screen.findByText("本地代理正常");
    // 两档卡标题清晰展示
    expect(screen.getByText("基础 / 快速")).toBeInTheDocument();
    expect(screen.getByText("高级 / 复杂")).toBeInTheDocument();
    // 高级角色折叠区默认收起，不干扰主界面
    expect(screen.queryByRole("combobox", { name: "子代理" })).toBeNull();
    expect(invokeMock.mock.calls.some((c) => c[0] === "models_probe_model")).toBe(false);

    await user.click(screen.getByRole("combobox", { name: "高级 / 复杂模型" }));
    const altOption = await screen.findByRole("option", {
      name: "ollama · deepseek-v4.1-flash",
    });
    await user.click(altOption);
    await user.click(screen.getByRole("button", { name: "保存" }));
    await screen.findByText("已保存");

    const saveCalls = invokeMock.mock.calls.filter((c) => c[0] === "models_save");
    expect(saveCalls.length).toBeGreaterThan(0);
    const savedPolicy = saveCalls[saveCalls.length - 1][1].policy as ModelPolicy;
    expect(savedPolicy.tiers.deep).toBe(FAST_ID);
    expect(savedPolicy.tiers.standard).toBe(savedPolicy.tiers.fast);
    expect(JSON.stringify(savedPolicy.tiers)).not.toContain("[1m]");
  });

  it("⑨ 展开高级角色后子代理选「关闭覆盖」保存 roles.subagent 为 \"\"（不注入 env）", async () => {
    const user = userEvent.setup();
    render(
      <I18nProvider>
        <ModelRoutingPanel />
      </I18nProvider>,
    );
    await screen.findByText("本地代理正常");
    await user.click(screen.getByRole("button", { name: /高级角色设置/ }));
    await user.click(screen.getByRole("combobox", { name: "子代理" }));
    await user.click(screen.getByRole("option", { name: /关闭覆盖/ }));
    await user.click(screen.getByRole("button", { name: "保存" }));
    await screen.findByText("已保存");
    const saveCalls = invokeMock.mock.calls.filter((c) => c[0] === "models_save");
    const saved = saveCalls[saveCalls.length - 1][1].policy as ModelPolicy;
    expect(saved.roles.subagent).toBe("");
  });

  it("⑥ 手动添加带 [1m] 后缀的模型时传基础 id 与 oneM=true 给 models_add_manual", async () => {
    render(
      <I18nProvider>
        <ModelRoutingPanel />
      </I18nProvider>,
    );
    const input = await screen.findByLabelText("手动添加模型 ID");
    fireEvent.change(input, { target: { value: "my-custom-model[1m]" } });
    screen.getByRole("button", { name: "添加" }).click();
    await waitFor(() => {
      const calls = invokeMock.mock.calls.filter((c) => c[0] === "models_add_manual");
      expect(calls.length).toBe(1);
      expect(calls[0][1]).toMatchObject({ input: { id: "my-custom-model", oneM: true } });
    });
  });

  it("⑦ 挂载时不自动探测；点「测试」按钮后才调用 models_probe_model 并显示可用延迟", async () => {
    render(
      <I18nProvider>
        <ModelRoutingPanel />
      </I18nProvider>,
    );
    await screen.findByText("本地代理正常");
    expect(invokeMock.mock.calls.filter((c) => c[0] === "models_probe_model")).toHaveLength(0);

    screen.getAllByRole("button", { name: "测试" })[0].click();
    await screen.findByText(/可用 · 1\.2s/);
    const probeCalls = invokeMock.mock.calls.filter((c) => c[0] === "models_probe_model");
    expect(probeCalls).toHaveLength(1);
    expect(probeCalls[0][1]).toEqual({ id: FAST_ID });
  });
});
