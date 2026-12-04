import { cleanup, render, screen } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import { FlowHandoff, handoffTargets } from "../components/running-view/FlowHandoff";
import { I18nProvider } from "../i18n";

afterEach(cleanup);

function renderHandoff(defaultTarget: "claude") {
  render(
    <I18nProvider>
      <FlowHandoff
        open
        sourceLabel="Claude Code"
        defaultTarget={defaultTarget}
        onOpenChange={vi.fn()}
        onHandoff={vi.fn(async () => true)}
      />
    </I18nProvider>,
  );
}

describe("流转会话的目标 agent", () => {
  it("目标只有 Claude Code", () => {
    expect(handoffTargets.map((target) => target.value)).toEqual(["claude"]);
    expect(handoffTargets.map((target) => target.label)).toEqual(["Claude Code"]);
  });

  it("弹窗里显示 Claude Code", () => {
    renderHandoff("claude");
    expect(screen.getAllByText("Claude Code").length).toBeGreaterThan(0);
  });
});
