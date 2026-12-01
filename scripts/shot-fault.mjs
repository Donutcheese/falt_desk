/**
 * 宁夏沙盘故障态截图：同一机位先截“正常”，再触发故障演示截“故障”。
 * 用法：node scripts/shot-fault.mjs [输出目录]
 * 依赖：vite preview/build 产物已在 http://localhost:18763 提供。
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

const appUrl = process.env.NINGXIA_URL || "http://localhost:18763/";
const outDir = process.argv[2]
  ? path.resolve(process.argv[2])
  : path.join(databaseRoot, ".runtime/evidence/ningxia-toon");
const lineId = process.env.NINGXIA_FAULT_LINE || "";

async function capture(page, file) {
  const client = await page.createCDPSession();
  const result = await client.send("Page.captureScreenshot", {
    format: "png",
    clip: { x: 0, y: 0, width: 1600, height: 1000, scale: 1 },
  });
  await writeFile(file, Buffer.from(result.data, "base64"));
  await client.detach();
}

function findChrome() {
  const candidates = [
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
  await page.evaluate(() => {
    const labels = ["已了解，不再自动弹出", "已了解", "关闭", "知道了"];
    for (const label of labels) {
      for (const button of document.querySelectorAll("button")) {
        if (button.textContent?.includes(label)) {
          button.click();
          return;
        }
      }
    }
  });
  await new Promise((resolve) => setTimeout(resolve, 1200));

  // 保持巡游自然运行（暂停后再渲染容易拍到空帧），等画面稳定后先拍正常态。
  await page.evaluate(() => window.__ningxiaMapSeek?.(12));
  await new Promise((resolve) => setTimeout(resolve, 3000));
  await page.evaluate(() => window.__ningxiaMapSeek?.(12));
  await new Promise((resolve) => setTimeout(resolve, 3000));
  const normalFile = path.join(outDir, "normal.png");
  await capture(page, normalFile);
  console.log("shot:", normalFile);

  const fault = await page.evaluate((id) => window.__ningxiaMapDemoFault?.(id || undefined) ?? null, lineId);
  console.log("fault:", JSON.stringify(fault));
  await new Promise((resolve) => setTimeout(resolve, 3200));
  const faultFile = path.join(outDir, "fault.png");
  await capture(page, faultFile);
  console.log("shot:", faultFile);

  const probe = await page.evaluate(() => {
    const snapshot = window.__ningxiaMapProbe?.();
    return {
      phase: snapshot?.phase,
      triangles: snapshot?.triangles,
      calls: snapshot?.calls,
      camera: snapshot?.camera,
      picks: snapshot?.networkPicks?.length,
    };
  });
  console.log("probe:", JSON.stringify(probe));
} finally {
  await browser.close().catch(() => {});
}
