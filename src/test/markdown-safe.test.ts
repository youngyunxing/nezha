import { describe, expect, test } from "vitest";
import { renderSafeMarkdownHtml } from "../utils/markdownSafe";
import { ruleMatchesFilter, summarizeEventData } from "../components/autonomy/autonomyFormat";
import type { Rule } from "../types";

describe("markdownSafe & autonomyFormat", () => {
  test("renders gfm markdown and strips scripts/handlers", () => {
    const html = renderSafeMarkdownHtml(
      "# 标题\n\n- 第一项\n- 第二项\n\n<script>alert(1)</script><img src=\"x\" onerror=\"alert(2)\">"
    );
    expect(html).toContain("<h1>");
    expect(html).toContain("第一项");
    expect(html).not.toContain("<script");
    expect(html).not.toContain("onerror");
  });

  test("empty markdown returns safe empty string", () => {
    expect(renderSafeMarkdownHtml("").trim()).toBe("");
  });

  test("summarizeEventData extracts key fields without dumping full json", () => {
    const s = summarizeEventData({ ruleId: "r_ab12", version: 3, extraLong: "x".repeat(500), note: "n" });
    expect(s).toContain("r_ab12");
    expect(s).toContain("3");
    expect(s.length).toBeLessThan(80);
  });

  test("ruleMatchesFilter partitions statuses", () => {
    const mk = (status: Rule["status"]) => ({ status }) as Rule;
    expect(ruleMatchesFilter(mk("proposed"), "proposed")).toBe(true);
    expect(ruleMatchesFilter(mk("active"), "proposed")).toBe(false);
    expect(ruleMatchesFilter(mk("deprecated"), "inactive")).toBe(true);
    expect(ruleMatchesFilter(mk("rejected"), "active")).toBe(false);
  });
});
