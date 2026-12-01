/**
 * 浏览器截取宁夏沙盘：首启关闭、背景模糊隐藏、仅 canvas Playwright 截图（与 Tauri WebView 同路径）。
 */
import { mkdirSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { chromium } from "playwright";

const variant = process.argv[2] ?? "after";
const outDir = process.argv[3] ?? join(process.cwd(), `../../.runtime/evidence/terrain-skirt-fix/${variant}`);
mkdirSync(outDir, { recursive: true });

const port = Number(process.env.PREVIEW_PORT ?? 4173);
const baseUrl = `http://127.0.0.1:${port}/`;

const viewports = [
  { name: "1920x1080", width: 1920, height: 1080 },
  { name: "1366x768", width: 1366, height: 768 },
];

async function waitMapReady(page) {
  await page.goto(baseUrl, { waitUntil: "domcontentloaded", timeout: 120_000 });
  const dismiss = page.locator("dialog.first-run-dialog button", { hasText: "已了解" });
  if (await dismiss.count()) await dismiss.first().click();
  await page.waitForFunction(() => {
    const canvas = document.querySelector("canvas.nx-canvas");
    const status = document.querySelector(".nx-status");
    const probe = window.__ningxiaMapProbe?.();
    return (
      canvas
      && canvas.dataset.nxPhase === "ready"
      && !status
      && !document.querySelector("dialog.first-run-dialog[open]")
      && probe?.phase === "ready"
      && (probe?.triangles ?? 0) > 2_400_000
    );
  }, { timeout: 180_000, polling: 250 });
  await page.evaluate(() => {
    window.__ningxiaMapSeek?.(0);
    for (const id of ["background", "gradient-fallback"]) {
      const el = document.getElementById(id);
      if (el) el.style.visibility = "hidden";
    }
  });
  let stable = 0;
  let lastTri = 0;
  for (let i = 0; i < 40; i += 1) {
    await page.evaluate(() => window.__ningxiaMapProbe?.());
    await page.waitForTimeout(100);
    const probe = await page.evaluate(() => window.__ningxiaMapProbe?.());
    const tri = probe?.triangles ?? 0;
    if (tri === lastTri && tri > 2_400_000 && probe?.userPaused) stable += 1;
    else stable = 0;
    if (stable >= 5) break;
    lastTri = tri;
  }
}

const browser = await chromium.launch({
  headless: true,
  args: ["--use-angle=vulkan", "--ignore-gpu-blocklist", "--enable-webgl"],
});
const context = await browser.newContext({ deviceScaleFactor: 1 });
await context.addInitScript(() => {
  localStorage.setItem(
    "grok-ui.ui-prefs",
    JSON.stringify({ dark: false, motion: false, firstRunDone: true, motionMode: "full", alarmSound: false }),
  );
});

for (const vp of viewports) {
  const page = await context.newPage({ viewport: { width: vp.width, height: vp.height } });
  await waitMapReady(page);
  const canvas = page.locator("canvas.nx-canvas");
  await canvas.waitFor({ state: "visible" });
  const probe = await page.evaluate(() => window.__ningxiaMapProbe?.());
  const readiness = await page.evaluate(() => ({
    canvasPhase: document.querySelector("canvas.nx-canvas")?.dataset.nxPhase ?? null,
    hasStatusOverlay: !!document.querySelector(".nx-status"),
    hasFirstRun: !!document.querySelector("dialog.first-run-dialog[open]"),
    userPaused: window.__ningxiaMapProbe?.().userPaused ?? false,
    backgroundHidden: document.getElementById("background")?.style.visibility === "hidden",
  }));

  await canvas.screenshot({ path: join(outDir, `full-${vp.name}.png`), type: "png" });

  const box = await canvas.boundingBox();
  if (!box) throw new Error("canvas box missing");
  const crop = {
    x: Math.floor(box.width * 0.01),
    y: Math.floor(box.height * 0.56),
    width: Math.floor(box.width * 0.38),
    height: Math.floor(box.height * 0.4),
  };
  await canvas.screenshot({
    path: join(outDir, `crop-sw-front-${vp.name}.png`),
    clip: crop,
    type: "png",
  });

  writeFileSync(
    join(outDir, `meta-${vp.name}.json`),
    JSON.stringify(
      {
        variant,
        viewport: vp,
        probe,
        readiness,
        crop,
        canvasClient: { width: box.width, height: box.height },
        camera: probe?.camera ?? null,
        yaw: probe?.yaw ?? null,
      },
      null,
      2,
    ),
  );
  writeFileSync(join(outDir, `probe-${vp.name}.json`), JSON.stringify(probe, null, 2));
  await page.close();
}

await browser.close();
console.log("evidence:", outDir);
