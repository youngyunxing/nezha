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

describe("右侧工具栏「统一会话」入口位置与默认面板", () => {
  test("「统一会话」按钮排在右栏第一位（文件浏览器上面、大脑上面），点击打开 unified 面板", () => {
    const clicked: string[] = [];
    const { container } = render(
      <I18nProvider>
        <RightToolbar activePanel={null} onToggle={(k) => clicked.push(k)} />
      </I18nProvider>,
    );
    const btns = Array.from(container.querySelectorAll("button"));
    expect(btns.length).toBe(6);
    expect(btns[0].getAttribute("title")).toBe("统一会话（⌘K）");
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
