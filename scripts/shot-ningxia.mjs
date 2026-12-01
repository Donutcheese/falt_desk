/**
 * 宁夏沙盘截图验收：截首页三维地图的多个巡游时刻，用于比对资产风格是否统一。
 * 用法：node scripts/shot-ningxia.mjs [输出目录]
 * 依赖：vite 已在 127.0.0.1:18762 运行（node_modules/vite/bin/vite.js --port 18762）。
 */
import { createRequire } from "node:module";
import { existsSync } from "node:fs";
import { mkdir, writeFile } from "node:fs/promises";
import path from "node:path";
import { fileURLToPath } from "node:url";

const here = path.dirname(fileURLToPath(import.meta.url));
const webRoot = path.resolve(here, "..");
const databaseRoot = path.resolve(webRoot, "..");
const require = createRequire(path.join(databaseRoot, "tests/visual/package.json"));
const puppeteer = require("puppeteer-core");

const appUrl = process.env.NINGXIA_URL || "http://localhost:18762/";
const outDir = process.argv[2]
  ? path.resolve(process.argv[2])
  : path.join(databaseRoot, ".runtime/evidence/ningxia-toon");
const seconds = [2, 8, 14, 20];

async function capture(page, file) {
  const client = await page.createCDPSession();
  const result = await client.send("Page.captureScreenshot", {
    format: "png",
    clip: { x: 0, y: 0, width: 1600, height: 1000, scale: 1 },
  });
  await writeFile(file, Buffer.from(result.data, "base64"));
  await client.detach();
}

function findChrome() {  const candidates = [
    process.env.CHROME_PATH,
    "C:\\Program Files\\Google\\Chrome\\Application\\chrome.exe",
    path.join(process.env.LOCALAPPDATA || "", "Google", "Chrome", "Application", "chrome.exe"),
  ].filter(Boolean);
  return candidates.find((p) => existsSync(p)) || null;
}

await mkdir(outDir, { recursive: true });

const browser = await puppeteer.launch({
  executablePath: findChrome(),
  headless: true,
  protocolTimeout: 120000,
  args: [
    "--headless=new",
    "--no-sandbox",
    "--use-angle=swiftshader",
    "--enable-unsafe-swiftshader",
    "--disable-gpu-sandbox",
    "--window-size=1600,1000",
  ],
});

try {
  const page = await browser.newPage();
  await page.setViewport({ width: 1600, height: 1000, deviceScaleFactor: 1 });
  page.on("console", (message) => {
    const text = message.text();
    if (/error|warn/i.test(message.type()) || /error/i.test(text)) console.log("[page]", message.type(), text.slice(0, 300));
  });
  page.on("pageerror", (error) => console.log("[pageerror]", String(error).slice(0, 500)));
  await page.goto(appUrl, { waitUntil: "domcontentloaded" });
  await page.evaluate(() => document.fonts.ready);

  await page.waitForFunction(() => typeof window.__ningxiaMapProbe === "function", { timeout: 60000 });
  await page.waitForFunction(
    () => {
      const probe = window.__ningxiaMapProbe?.();
      return probe && probe.triangles > 1000 && probe.networkPicks?.length > 0;
    },
    { timeout: 120000, polling: 500 },
  );

  // 关掉「首次使用说明」等首屏弹层，避免遮挡三维地图。
  const dismissed = await page.evaluate(() => {
    const labels = ["已了解，不再自动弹出", "已了解", "关闭", "知道了"];
    for (const label of labels) {
      for (const button of document.querySelectorAll("button")) {
        if (button.textContent?.includes(label)) {
          button.click();
          return label;
        }
      }
    }
    return null;
  });
  console.log("dismissed:", dismissed);
  await new Promise((resolve) => setTimeout(resolve, 1200));

  const initial = await page.evaluate(() => window.__ningxiaMapProbe?.());
  console.log("probe:", JSON.stringify({
    phase: initial?.phase,
    triangles: initial?.triangles,
    calls: initial?.calls,
    geometries: initial?.geometries,
    gpu: initial?.gpu,
    networkPicks: initial?.networkPicks?.length,
    corridorKinds: initial?.corridorKinds,
  }));

  for (const second of seconds) {
    await page.evaluate((value) => window.__ningxiaMapSeek?.(value), second);
    await new Promise((resolve) => setTimeout(resolve, 1800));
    const file = path.join(outDir, `tour-${String(second).padStart(2, "0")}s.png`);
    await capture(page, file);
    console.log("shot:", file);

    // 近景：拉近相机看厂站/图标/线路细节
    await page.evaluate(() => window.__ningxiaMapZoom?.(0.16));
    await new Promise((resolve) => setTimeout(resolve, 1400));
    const closeFile = path.join(outDir, `close-${String(second).padStart(2, "0")}s.png`);
    await capture(page, closeFile);
    console.log("shot:", closeFile);
    await page.evaluate(() => window.__ningxiaMapZoom?.(1 / 0.16));
    await new Promise((resolve) => setTimeout(resolve, 600));
  }

  const stats = await page.evaluate(() => window.__ningxiaMapProbe?.());
  console.log("final:", JSON.stringify({
    triangles: stats?.triangles,
    calls: stats?.calls,
    frameP95: stats?.frameP95,
    networkPicks: stats?.networkPicks?.length,
  }));
} finally {
  await browser.close().catch(() => {});
}
