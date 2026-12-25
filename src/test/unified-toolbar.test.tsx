import { cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, describe, expect, test } from "vitest";
import { RightToolbar } from "../components/RightToolbar";
import { I18nProvider } from "../i18n";
import { useProjectPanels } from "../hooks/useProjectPanels";

afterEach(() => cleanup());

function HookHarness() {
  const p = useProjectPanels();
  return (
    <div>
      <span data-testid="cur-panel">{p.rightPanel ?? "none"}</span>
      <button type="button" onClick={() => p.openPanel("unified")}>打开统一会话</button>
      <button type="button" onClick={() => p.handleTogglePanel("unified")}>关闭切换</button>
    </div>
  );
}

describe("右侧工具栏「统一会话」入口位置、聊天图标与默认面板", () => {
  test("「统一会话」用聊天 MessageSquare 图标排在右栏第一位（文件/大脑上面），右栏不再放远程入口按钮", () => {
    const clicked: string[] = [];
    const { container } = render(
      <I18nProvider>
        <RightToolbar activePanel={null} onToggle={(k) => clicked.push(k)} />
      </I18nProvider>,
    );
    const btns = Array.from(container.querySelectorAll("button"));
    expect(btns.length).toBe(5);
    expect(btns[0].getAttribute("title")).toBe("统一会话（⌘K）");
    const svgClasses = btns.map((b) => b.querySelector("svg")?.getAttribute("class") ?? "");
    expect(svgClasses[0]).toContain("lucide-message-square");
    expect(svgClasses[0]).not.toContain("lucide-sparkles");
    expect(new Set(svgClasses).size).toBe(5);
    expect(btns.some((b) => (b.getAttribute("title") || "").includes("远程入口"))).toBe(false);
    fireEvent.click(btns[0]);
    expect(clicked).toEqual(["unified"]);

    render(<HookHarness />);
    // 重启或首次打开默认显示统一入口（unified），而不是文件浏览器
    expect(screen.getByTestId("cur-panel").textContent).toBe("unified");
    fireEvent.click(screen.getByRole("button", { name: "关闭切换" }));
    expect(screen.getByTestId("cur-panel").textContent).toBe("none");
    fireEvent.click(screen.getByRole("button", { name: "打开统一会话" }));
    expect(screen.getByTestId("cur-panel").textContent).toBe("unified");
  });
});
