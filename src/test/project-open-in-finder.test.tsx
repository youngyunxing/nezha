import { fireEvent, render, screen, waitFor } from "@testing-library/react";
import { useState } from "react";
import { beforeEach, describe, expect, it, vi } from "vitest";
import { invoke } from "@tauri-apps/api/core";
import { RailItem, type RailItemPanel } from "../components/project-rail/RailItem";
import { I18nProvider } from "../i18n";

vi.mock("@tauri-apps/api/core", () => ({ invoke: vi.fn() }));

const project = {
  id: "project-1",
  name: "nezha",
  path: "/workspace/nezha",
  lastOpenedAt: 1,
};
const onResume = vi.fn();

function Harness() {
  const [panel, setPanel] = useState<RailItemPanel | null>(null);
  return (
    <I18nProvider>
      <RailItem
        project={project}
        isActive={false}
        status={null}
        attentionCount={0}
        showBadge={false}
        waveNonce={0}
        isDragging={false}
        translateY={0}
        panel={panel}
        menuEnabled
        onPointerDown={vi.fn()}
        onClick={vi.fn()}
        onPanelChange={(_, next) => setPanel(next)}
        onUpdateAvatar={vi.fn()}
        onDelete={vi.fn()}
        onRename={vi.fn().mockResolvedValue({ ok: true })}
        onResume={onResume}
      />
    </I18nProvider>
  );
}

describe("项目右键菜单", () => {
  beforeEach(() => {
    vi.mocked(invoke).mockReset();
    vi.mocked(invoke).mockResolvedValue(undefined);
    onResume.mockReset();
    (globalThis as unknown as { ResizeObserver: unknown }).ResizeObserver = class {
      observe() {}
      unobserve() {}
      disconnect() {}
    };
  });

  it("使用项目根路径调用系统文件管理器", async () => {
    render(<Harness />);
    fireEvent.contextMenu(screen.getByRole("button", { name: project.name }));
    fireEvent.click(await screen.findByRole("menuitem", { name: "在 Finder 打开" }));

    await waitFor(() => {
      expect(invoke).toHaveBeenCalledWith("open_in_system_file_manager", {
        path: project.path,
        projectPath: project.path,
      });
    });
    expect(screen.queryByRole("menu")).not.toBeInTheDocument();
  });

  it("恢复会话时把项目交给恢复流程并关闭菜单", async () => {
    render(<Harness />);
    fireEvent.contextMenu(screen.getByRole("button", { name: project.name }));
    fireEvent.click(await screen.findByRole("menuitem", { name: "恢复会话" }));

    expect(onResume).toHaveBeenCalledWith(project);
    expect(screen.queryByRole("menu")).not.toBeInTheDocument();
  });
});
