// 全站布局巡检：隔离只读API样例，不启动Rust服务或写入业务数据库。
import assert from "node:assert/strict";
import { createRequire } from "node:module";
import { spawn } from "node:child_process";
import { mkdir, readFile, writeFile } from "node:fs/promises";
import path from "node:path";
const web = process.cwd(), out = path.resolve(web, "../.runtime/evidence/ui-scale-20261029");
await mkdir(out, { recursive: true });
const require = createRequire(path.resolve(web, "../tests/visual/package.json"));
const puppeteer = require("puppeteer-core");
const source = await readFile(path.join(web, "src/app/nav.ts"), "utf8");
const views = [...source.matchAll(/id: "(\w+)", label:/g)].map(match => match[1]);
assert.equal(views.length, 12);
const server = spawn(process.execPath, ["node_modules/vite/bin/vite.js", "--host", "127.0.0.1", "--port", "18771", "--strictPort"], { windowsHide: true, stdio: "ignore" });
let browser;
const rows = [], errors = [];
try {
  for (let i = 0; i < 80; i++) { try { if ((await fetch("http://127.0.0.1:18771")).ok) break; } catch {} await new Promise(r => setTimeout(r, 100)); }
  browser = await puppeteer.launch({ executablePath: process.env.CHROME_PATH || "C:/Users/jinni/AppData/Local/Google/Chrome/Application/chrome.exe", headless: true, args: ["--enable-unsafe-swiftshader", "--use-angle=swiftshader"] });
  const page = await browser.newPage(); page.on("pageerror", error => errors.push(error.message));
  await page.setRequestInterception(true);
  page.on("request", request => {
    const url = new URL(request.url());
    if (!url.pathname.startsWith("/api/")) { void request.continue(); return; }
    const list = url.pathname === "/api/v2/waves" || url.pathname === "/api/v2/faults";
    void request.respond({ status: list ? 200 : 403, contentType: "application/json", headers: { "access-control-allow-origin": "*" }, body: JSON.stringify(list ? { records: [], total: 0, offset: 0, limit: 30 } : { code: "forbidden", message: "布局验收：未登录的隔离只读样例" }) });
  });
  const sizes = [
    { width: 1920, height: 1080, deviceScaleFactor: 1 },
    { width: 1536, height: 864, deviceScaleFactor: 1.25 },
    { width: 1280, height: 720, deviceScaleFactor: 1.5 },
    { width: 960, height: 540, deviceScaleFactor: 2 },
    { width: 768, height: 1024, deviceScaleFactor: 2 },
    { width: 390, height: 844, deviceScaleFactor: 3 },
  ];
  await page.setViewport(sizes[0]); await page.goto("http://127.0.0.1:18771", { waitUntil: "networkidle0" });
  if (await page.$('button[aria-label="关闭使用说明"]')) await page.$eval('button[aria-label="关闭使用说明"]', button => button.click());
  for (const size of sizes) {
    await page.setViewport(size);
    await page.$eval('button[title="切换深浅主题"]', (button, dark) => { if ((button.getAttribute('aria-pressed') === 'true') !== dark) button.click(); }, size.width === 1280);
    await new Promise(resolve => setTimeout(resolve, 200));
    for (const view of views) {
      await page.$eval(`[data-view="${view}"]`, button => button.click());
      await page.waitForSelector(`[data-view="${view}"][aria-current="page"]`);
      await new Promise(r => setTimeout(r, 180));
      // 清理隔离403样例产生的通知，仅用于无遮挡的布局截图；不隐藏实际页面状态。
      await page.$$eval('.toast-stack .toast button', buttons => buttons.forEach(button => button.click()));
      const snapshot = await page.evaluate(() => {
        const visible = node => node.getClientRects().length && getComputedStyle(node).visibility !== "hidden";
        return {
          overflow: document.documentElement.scrollWidth - innerWidth,
          dark: document.body.classList.contains('dark'),
          checkboxes: [...document.querySelectorAll('input[type="checkbox"],input[type="radio"]')].filter(visible).map(node => ({ width: node.getBoundingClientRect().width, height: node.getBoundingClientRect().height })),
          heading: document.querySelector('.page-heading h1') ? { size: parseFloat(getComputedStyle(document.querySelector('.page-heading h1')).fontSize), padding: getComputedStyle(document.querySelector('#main>.toolbar')).paddingLeft } : null,
          icons: [...document.querySelectorAll('.nav-button>svg.lucide:not(.nav-chevron)')].filter(visible).map(node => node.getBoundingClientRect().width),
          clippedButtons: [...document.querySelectorAll('#content button')].filter(visible).filter(node => node.scrollWidth > node.clientWidth + 3).map(node => node.textContent.trim()).slice(0, 8),
        };
      });
      rows.push({ size, view, ...snapshot });
      if (size.width === 1536) {
        const tabs = await page.evaluate(() => {
          const group = [...document.querySelectorAll('#content .page-tabs')].find(node => node.getClientRects().length);
          return group ? [...group.querySelectorAll('button')].map(node => node.textContent.trim()) : [];
        });
        for (const tab of tabs) {
          await page.evaluate(text => {
            const group = [...document.querySelectorAll('#content .page-tabs')].find(node => node.getClientRects().length);
            [...group?.querySelectorAll('button') ?? []].find(node => node.textContent.trim() === text)?.click();
          }, tab);
          await new Promise(resolve => setTimeout(resolve, 120));
          const detail = await page.evaluate(() => ({
            overflow: document.documentElement.scrollWidth - innerWidth,
            checkboxes: [...document.querySelectorAll('input[type="checkbox"],input[type="radio"]')].filter(node => node.getClientRects().length).map(node => ({ width: node.getBoundingClientRect().width, height: node.getBoundingClientRect().height })),
            icons: [], clippedButtons: [...document.querySelectorAll('#content button')].filter(node => node.getClientRects().length && node.scrollWidth > node.clientWidth + 3).map(node => node.textContent.trim()).slice(0, 8),
          }));
          rows.push({ size, view, tab, ...detail });
        }
        if (tabs.length) await page.evaluate(text => { const group = [...document.querySelectorAll('#content .page-tabs')].find(node => node.getClientRects().length); [...group?.querySelectorAll('button') ?? []].find(node => node.textContent.trim() === text)?.click(); }, tabs[0]);
        await new Promise(resolve => setTimeout(resolve, 150));
        await page.$$eval('.toast-stack .toast button', buttons => buttons.forEach(button => button.click()));
      }
      if (size.width === 1536 || (size.width === 1280 && ['home','wave','user'].includes(view)) || (view === "wave" && (size.width === 390 || size.width === 960))) await page.screenshot({ path: path.join(out, `${view}-${size.width}.png`), fullPage: size.width < 901 });
    }
  }
  await writeFile(path.join(out, "result.json"), JSON.stringify({ rows, errors }, null, 2));
  const bad = rows.filter(row => row.overflow > 2 || row.checkboxes.some(box => box.width < 16 || box.width > 20 || box.height > 24) || row.icons.some(width => width < 16 || width > 21) || row.clippedButtons.length);
  console.log(JSON.stringify({ pages: views.length, combinations: rows.length, errors, bad }, null, 2));
  assert.equal(errors.length, 0, "页面不得出现未处理异常"); assert.equal(bad.length, 0, "布局不应溢出、控件畸形或截断");
} finally { await browser?.close(); server.kill(); }
