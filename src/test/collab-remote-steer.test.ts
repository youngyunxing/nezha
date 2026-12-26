import { describe, expect, test, vi } from "vitest";
import type { CollabRunRecord } from "../types";
import { pickCollabRunForRemoteSteer } from "../utils/collabLogic";
import { CollabRunner, dispatchRemoteCollabSteer } from "../utils/collabRunner";

function run(id: string, stage: string, updatedAt: number, objective = `目标${id}`): CollabRunRecord {
  return {
    runId: id,
    projectId: "p1",
    objective,
    originalPrompt: objective,
    stage,
    statusNote: "",
    limits: { maxSubtasks: 4, maxFixRounds: 1, maxDurationMinutes: 0, maxTotalTokens: 1000, maxEstimatedCostUsd: 1 },
    parallelWorkers: false,
    allowVerify: false,
    permissionMode: "full_access",
    workerTaskIds: [],
    fixRoundsCompleted: 0,
    reviews: [],
    startedAt: 1,
    updatedAt,
    stageStartedAt: 1,
    executorStartedAt: 1,
    budgetWindowStartedAt: 1,
    usedTotalTokens: 0,
  } as CollabRunRecord;
}

describe("远程微信/飞书「给协同说…」派发到协同总入口", () => {
  test("pickCollabRunForRemoteSteer 优先最近活跃协同，无活跃回落最近未取消，全取消返回 null", () => {
    expect(
      pickCollabRunForRemoteSteer([
        run("done", "done", 900),
        run("act1", "executing", 500),
        run("act2", "executing", 800),
        run("cancelled", "cancelled", 999),
      ])?.runId,
    ).toBe("act2");

    expect(pickCollabRunForRemoteSteer([run("done1", "done", 10), run("done2", "done", 20)])?.runId).toBe("done2");
    expect(pickCollabRunForRemoteSteer([run("c", "cancelled", 100)])).toBeNull();
    expect(pickCollabRunForRemoteSteer([])).toBeNull();
  });

  test("dispatchRemoteCollabSteer 找到目标 run 调 steerFromUser 并把回执发回原 channel/chatKey", async () => {
    const r = run("r_active", "executing", 500, "小红书收益图文");
    const runner = {
      getSnapshot: () => [run("r_old", "paused_budget", 100), r],
      steerFromUser: vi.fn(async () => ({ ok: true, replyText: "✅ 已下发：图文卡片（优先打磨封面）" })),
    } as unknown as CollabRunner;
    const sendReply = vi.fn(async (_ch: string, _ck: string, _text: string) => {});

    await dispatchRemoteCollabSteer(runner, { instruction: "只做图文", channel: "wechat", chatKey: "chat_123" }, sendReply);
    expect(runner.steerFromUser).toHaveBeenCalledWith("r_active", "只做图文");
    expect(sendReply).toHaveBeenCalledTimes(1);
    expect(sendReply.mock.calls[0][0]).toBe("wechat");
    expect(sendReply.mock.calls[0][1]).toBe("chat_123");
    expect(sendReply.mock.calls[0][2]).toContain("小红书收益图文");
    expect(sendReply.mock.calls[0][2]).toContain("已下发：图文卡片");
  });

  test("后端分拣指定 targetRunId 时优先发给该协同而非默认活跃协同，回执携带 runId 供下一条追问延续", async () => {
    const activeMl = run("r_ml", "executing", 900, "机器学习模型部署");
    const videoR = run("r_video", "done", 100, "小红书收益视频");
    const runner = {
      getSnapshot: () => [activeMl, videoR],
      steerFromUser: vi.fn(async () => ({ ok: true, replyText: "已调整封面" })),
    } as unknown as CollabRunner;
    const sendReply = vi.fn(async (_ch: string, _ck: string, _text: string, _opts?: { runId?: string; instruction?: string }) => {});

    await dispatchRemoteCollabSteer(
      runner,
      { instruction: "封面换白底", channel: "feishu", chatKey: "oc_1", targetRunId: "r_video" },
      sendReply,
    );
    expect(runner.steerFromUser).toHaveBeenCalledWith("r_video", "封面换白底");
    expect(sendReply.mock.calls[0][3]).toEqual({ runId: "r_video", instruction: "封面换白底" });
  });

  test("无协同 run 时明确回执提示而不误走普通路由；失败原因如实带回；空指令给用法提示", async () => {
    const runner = {
      getSnapshot: () => [],
      steerFromUser: vi.fn(),
    } as unknown as CollabRunner;
    const sendReply = vi.fn(async (_ch: string, _ck: string, _text: string) => {});

    await dispatchRemoteCollabSteer(runner, { instruction: "先做图文", channel: "feishu", chatKey: "oc_1" }, sendReply);
    expect(runner.steerFromUser).not.toHaveBeenCalled();
    expect(sendReply.mock.calls[0][0]).toBe("feishu");
    expect(sendReply.mock.calls[0][2]).toContain("当前没有可对话的协同任务");

    sendReply.mockClear();
    const runner2 = {
      getSnapshot: () => [run("r1", "executing", 10)],
      steerFromUser: vi.fn(async () => ({ ok: false, error: "这条协同已取消" })),
    } as unknown as CollabRunner;
    await dispatchRemoteCollabSteer(runner2, { instruction: "改一下", channel: "wechat", chatKey: "c1" }, sendReply);
    expect(sendReply.mock.calls[0][2]).toContain("这条协同已取消");

    sendReply.mockClear();
    await dispatchRemoteCollabSteer(runner2, { instruction: "   ", channel: "wechat", chatKey: "c1" }, sendReply);
    expect(sendReply.mock.calls[0][2]).toContain("请带上要对协同总入口说的话");
  });
});
