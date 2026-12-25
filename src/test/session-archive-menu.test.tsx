import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, test, vi } from "vitest";
import { SessionManageMenu } from "../components/running-view/SessionManageMenu";
import { I18nProvider } from "../i18n";
import { ToastProvider } from "../components/Toast";

const invokeMock = vi.fn();
vi.mock("@tauri-apps/api/core", () => ({
  invoke: (...args: unknown[]) => invokeMock(...args),
}));

beforeEach(() => {
  invokeMock.mockReset();
  invokeMock.mockImplementation(async (cmd: string, args?: { pinned?: boolean }) => {
    if (cmd === "session_archive_get_info") {
      return { pinned: false, archived: false, reason: "冷却观察中" };
    }
    if (cmd === "session_archive_set_pin") {
      if (args?.pinned) return { pinned: true, archived: true, decision: "pinned", reason: "已手动钉住，永久保留在飞流归档库" };
      return { pinned: false, archived: false, decision: "skipped", reason: "一次性轻量操作，不归档" };
    }
    return null;
  });
});

afterEach(cleanup);

describe("会话管理菜单：手动按需归档钉住", () => {
  test("显示归档按钮，点击钉住后文案变为取消钉住，再次点击取消钉住", async () => {
    render(
      <I18nProvider>
        <ToastProvider>
          <SessionManageMenu
            sessionPath="/tmp/session-abc.jsonl"
            assistantLabel="Claude"
            canFork={false}
            canExport={false}
            exporting={false}
            onFork={() => {}}
            onHandoff={() => {}}
            onExport={() => {}}
          />
        </ToastProvider>
      </I18nProvider>,
    );

    fireEvent.click(screen.getByTitle("会话管理"));
    const btn = await screen.findByTestId("session-archive-pin-btn");
    await waitFor(() => expect(btn.textContent).toContain("归档此会话"));

    fireEvent.click(btn);
    await waitFor(() => {
      expect(invokeMock.mock.calls.some(([c, a]) => c === "session_archive_set_pin" && (a as { pinned?: boolean })?.pinned === true)).toBe(true);
    });
    await screen.findByText("取消手动归档钉住");

    fireEvent.click(screen.getByTestId("session-archive-pin-btn"));
    await waitFor(() => {
      expect(invokeMock.mock.calls.some(([c, a]) => c === "session_archive_set_pin" && (a as { pinned?: boolean })?.pinned === false)).toBe(true);
    });
    await waitFor(() => expect(screen.getByTestId("session-archive-pin-btn").textContent).toContain("归档此会话"));
  });
});
