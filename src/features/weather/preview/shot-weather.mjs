/**
 * 天气卡 / 地图氛围层截图：临时起一个 Vite dev server，用 headless Chrome 截 1600×1000。
 * 用法：node src/features/weather/preview/shot-weather.mjs
 * 输出：database_gui/.runtime/evidence/weather-nx/weather-{cards,overlays}-1600x1000.png
 * 结束后关闭浏览器与 dev server，不留长驻进程。
 */
import { existsSync } from "node:fs";
import { mkdir } from "node:fs/promises";
import { createRequire } from "node:module";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { createServer } from "vite";

const here = path.dirname(fileURLToPath(import.meta.url));
const webRoot = path.resolve(here, "../../../..");
const databaseRoot = path.resolve(webRoot, "..");
const require = createRequire(path.join(databaseRoot, "tests/visual/package.json"));
const puppeteer = require("puppeteer-core");

const outDir = process.env.WEATHER_SHOT_DIR
  ? path.resolve(process.env.WEATHER_SHOT_DIR)
  : path.join(databaseRoot, ".runtime/evidence/weather-nx");

const PREVIEW_PATH = "src/features/weather/preview/preview.html";

function findChrome() {
  const candidates = [
    process.env.CHROME_PATH,
    path.join(process.env.LOCALAPPDATA || "", "Google", "Chrome", "Application", "chrome.exe"),
    "C:\\Program Files\\Google\\Chrome\\Application\\chrome.exe",
    "C:\\Program Files (x86)\\Microsoft\\Edge\\Application\\msedge.exe",
  ].filter(Boolean);
  return candidates.find((candidate) => existsSync(candidate)) || null;
}

function sleep(ms) {
  return new Promise((resolve) => setTimeout(resolve, ms));
}

const server = await createServer({
  root: webRoot,
  logLevel: "warn",
  server: { host: "127.0.0.1", port: 18873, strictPort: false },
});

await server.listen();
const baseUrl = server.resolvedUrls?.local?.[0] ?? "http://127.0.0.1:18873/";
const chrome = findChrome();

try {
  await mkdir(outDir, { recursive: true });
  if (!chrome) throw new Error("未找到 Chrome/Edge 可执行文件");

  const browser = await puppeteer.launch({
    executablePath: chrome,
    headless: true,
    protocolTimeout: 120000,
    args: [
      "--headless=new",
      "--no-sandbox",
      "--use-angle=swiftshader",
      "--enable-unsafe-swiftshader",
      "--disable-gpu-sandbox",
      "--hide-scrollbars",
      "--window-size=1600,1000",
    ],
  });

  try {
    const page = await browser.newPage();
    await page.setViewport({ width: 1600, height: 1000, deviceScaleFactor: 1 });
    const pageErrors = [];
    page.on("pageerror", (error) => pageErrors.push(String(error).slice(0, 500)));
    page.on("console", (message) => {
      if (message.type() === "error") pageErrors.push(`console: ${message.text().slice(0, 300)}`);
    });

    for (const view of ["cards", "overlays"]) {
      await page.goto(`${baseUrl}${PREVIEW_PATH}?view=${view}`, { waitUntil: "load", timeout: 120000 });
      await page.waitForSelector(".preview", { timeout: 60000 });
      await page.evaluate(() => document.fonts.ready);
      if (view === "overlays") {
        // 低频闪光在 9s 周期里只亮 ~0.5s；截图时把闪光定格在峰值，便于验收这一帧。
        await page.evaluate(() => {
          const flash = document.querySelector('.preview__tile[data-kind="thunder"] .nx-weather-layer__flash');
          if (flash instanceof HTMLElement) {
            flash.style.animation = "none";
            flash.style.opacity = "0.7";
          }
        });
      }
      // 等字体、CSS 动画进入中段，避免截到首帧。
      await sleep(1200);

      const metrics = await page.evaluate(() => ({
        scrollWidth: document.documentElement.scrollWidth,
        scrollHeight: document.documentElement.scrollHeight,
        cards: document.querySelectorAll(".nx-weather-card").length,
        overlays: document.querySelectorAll(".nx-weather-layer").length,
      }));
      console.log(`[${view}]`, JSON.stringify(metrics), "errors:", pageErrors.length ? pageErrors : "none");

      const file = path.join(outDir, `weather-${view}-1600x1000.png`);
      await page.screenshot({ path: file });
      console.log("shot:", file);
    }
  } finally {
    await browser.close().catch(() => {});
  }
} finally {
  await server.close();
}
