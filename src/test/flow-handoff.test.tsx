import { cleanup, render, screen } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import { FlowHandoff, handoffTargets } from "../components/running-view/FlowHandoff";
import { I18nProvider } from "../i18n";

afterEach(cleanup);

function renderHandoff(defaultTarget: "claude" | "codex") {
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
  it("两个目标都在：Claude Code / Codex", () => {
    expect(handoffTargets.map((target) => target.value)).toEqual(["claude", "codex"]);
    expect(handoffTargets.map((target) => target.label)).toEqual(["Claude Code", "Codex"]);
  });

  it("默认目标选 codex 时，弹窗里显示的就是 Codex", () => {
    renderHandoff("codex");
    expect(screen.getAllByText("Codex").length).toBeGreaterThan(0);
  });
});
