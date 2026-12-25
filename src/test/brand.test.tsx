import { cleanup, render, screen } from "@testing-library/react";
import { afterEach, describe, expect, test } from "vitest";
import { APP_BRAND_EN, APP_BRAND_NAME, APP_BRAND_TAGLINE, APP_BRAND_ZH } from "../constants/brand";
import { ProjectDrawer } from "../components/ProjectDrawer";
import { I18nProvider } from "../i18n";
import tauriConf from "../../src-tauri/tauri.conf.json";
import indexHtml from "../../index.html?raw";
import pubSvg from "../../public/fenliu-logo.svg?raw";
import srcSvg from "../assets/fenliu-logo.svg?raw";
import i18nSrc from "../i18n.tsx?raw";
import readmeZh from "../../README.md?raw";
import readmeEn from "../../README_EN.md?raw";

afterEach(() => {
  cleanup();
  localStorage.removeItem("nezha:rail-collapsed");
});

describe("品牌「Flow Router（飞流）」与方向 A 换标护栏", () => {
  test("tauri.conf.json、index.html、brand 常量与 i18n 显示名同步，bundle id 与图标路径护栏不变", () => {
    expect(tauriConf.productName).toBe(APP_BRAND_NAME);
    expect(tauriConf.productName).toBe("Flow Router");
    expect(tauriConf.app.windows[0].title).toBe(APP_BRAND_NAME);
    expect(tauriConf.identifier).toBe("com.hanshutx.nezha");
    expect(tauriConf.bundle.icon.every((p: string) => p.endsWith(".png"))).toBe(true);

    expect(indexHtml).toContain("<title>Flow Router</title>");
    expect(indexHtml).toContain('href="/fenliu-logo.svg"');
    expect(indexHtml).not.toContain("/vite.svg");

    expect(APP_BRAND_ZH).toBe("飞流");
    expect(APP_BRAND_EN).toBe("Flow Router");
    expect(APP_BRAND_TAGLINE).toContain("分流");
    expect(i18nSrc).toContain(`"brand.name": "${APP_BRAND_NAME}"`);
    expect(i18nSrc).toContain(`"brand.nameEn": "${APP_BRAND_EN}"`);

    expect(pubSvg).toContain("#FF6A00");
    expect(pubSvg).toContain("#FFFFFF");
    expect(pubSvg).not.toContain("<linearGradient");
    expect(pubSvg).not.toContain("#FF8E1A");
    expect(pubSvg).not.toContain("#1B2A5B");
    expect(pubSvg).not.toContain("#2D67F2");
    expect(pubSvg.trim()).toBe(srcSvg.trim());
    expect(readmeZh).toContain("Flow Router（飞流）");
    expect(readmeEn).toContain("Flow Router (飞流)");
  });

  function renderDrawer() {
    return render(
      <I18nProvider>
        <ProjectDrawer
          projects={[]}
          allTasks={[]}
          attentionSeen={{}}
          activeProjectId=""
          attentionBadge={true}
          onSwitch={() => {}}
          onCommitProjectOrder={() => {}}
          onOpen={() => {}}
          onUpdateProjectAvatar={() => {}}
          onDelete={() => {}}
          onRenameProject={async () => ({ ok: false, error: "save_failed" })}
          themeVariant="dark"
          onToggleTheme={() => {}}
          terminalFontSize={13}
          onTerminalFontSizeChange={() => {}}
          taskDisplayWindow="all"
          onTaskDisplayWindowChange={() => {}}
          onAttentionBadgeChange={() => {}}
          terminalScrollback={2000}
          onTerminalScrollbackChange={() => {}}
          uiFontFamily=""
          onUiFontFamilyChange={() => {}}
          monoFontFamily=""
          onMonoFontFamilyChange={() => {}}
        />
      </I18nProvider>,
    );
  }

  test("项目栏展开态顶部显示「Flow Router 飞流」品牌标，收起态只留方向 A 图标", () => {
    localStorage.removeItem("nezha:rail-collapsed");
    const first = renderDrawer();
    const header = screen.getByTestId("rail-brand-header");
    expect(header.textContent).toContain("Flow Router");
    expect(header.textContent).toContain("飞流");
    expect(screen.getByAltText("Flow Router").getAttribute("src")).toBeTruthy();
    first.unmount();

    localStorage.setItem("nezha:rail-collapsed", "true");
    const second = renderDrawer();
    const drawer = second.container.querySelector(".rail-drawer");
    expect(drawer?.getAttribute("data-collapsed")).toBe("true");
    expect(screen.getByTestId("rail-brand-header")).toBeTruthy();
    expect(screen.getByAltText("Flow Router")).toBeTruthy();
  });
});
