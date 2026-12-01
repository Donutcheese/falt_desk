// 真实隔离 API + 浏览器验收；不写入安装实例，不重启系统服务。
import assert from "node:assert/strict";
import { DatabaseSync } from "node:sqlite";
import { createRequire } from "node:module";
import { spawn } from "node:child_process";
import { readFile, mkdir, writeFile } from "node:fs/promises";
import path from "node:path";
import { fileURLToPath } from "node:url";

const web = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
const database = path.resolve(web, "..");
const evidence = path.join(database, ".runtime/evidence/vertical-20261018");
await mkdir(evidence, { recursive: true });
const instance = path.join(evidence, `instance-${Date.now()}`);
await mkdir(instance);
const require = createRequire(path.join(database, "tests/visual/package.json"));
const puppeteer = require("puppeteer-core");
const env = { ...process.env, FAULT_PLATFORM_DB: path.join(instance, "test.sqlite"), FAULT_PLATFORM_API_PORT: "18446" };
delete env.DATABASE_URL; delete env.FAULT_PLATFORM_DATABASE_URL_FILE;
const api = spawn(path.join(database, "rust_backend/target/debug/fault-platform-api.exe"), [], { cwd: database, env, windowsHide: true, stdio: "ignore" });
const vite = spawn(process.execPath, [path.join(web, "node_modules/vite/bin/vite.js"), "--host", "127.0.0.1", "--port", "18765", "--strictPort"], { cwd: web, env: { ...process.env, VITE_API_BASE: "http://127.0.0.1:18446" }, windowsHide: true, stdio: "ignore" });
let browser;
let page;
const errors = [];
const measurements = [];
async function ready(url) {
  for (let attempt = 0; attempt < 100; attempt++) {
    try { if ((await fetch(url)).ok) return; } catch {}
    await new Promise(resolve => setTimeout(resolve, 100));
  }
  throw new Error(`服务未就绪：${url}`);
}
async function button(text) {
  await page.evaluate(label => {
    const found = [...document.querySelectorAll("button")].find(item => item.textContent.trim() === label);
    if (!found) throw new Error(`未找到按钮 ${label}`);
    found.click();
  }, text);
}
async function screenshot(name) {
  await page.screenshot({ path: path.join(evidence, `${name}.png`) });
}
try {
  await ready("http://127.0.0.1:18446/api/v1/health"); await ready("http://127.0.0.1:18765/");
  const fixture = new DatabaseSync(path.join(instance, "test.sqlite"));
  const insert = fixture.prepare("INSERT INTO fault_records(record_id,occurred_at,line,line_id,fault_type,distance_a_km,status,review_note,review_revision,wave_file_ids) VALUES (?,?,?,?,?,?,?,?,?,?)");
  for (let index = 0; index < 8; index++) insert.run(`QA-${index}`, new Date(Date.now() - index * 86400000).toISOString(), "验收样例线路", "QA-LINE", "A相接地", index === 1 ? null : 12.5 + index, index % 3 ? "pending" : "confirmed", "", 0, "[]");
  fixture.close();
  browser = await puppeteer.launch({ executablePath: process.env.CHROME_PATH || "C:\\Program Files\\Google\\Chrome\\Application\\chrome.exe", headless: true });
  page = await browser.newPage(); await page.setViewport({ width: 1440, height: 1000 });
  page.on("pageerror", error => errors.push(error.message));
  await page.goto("http://127.0.0.1:18765/", { waitUntil: "networkidle0" });
  await page.waitForSelector("dialog[open]");
  await screenshot("dialog-light");
  for (let index = 0; index < 8; index++) {
    await page.keyboard.press("Tab");
    assert.equal(await page.evaluate(() => document.querySelector("dialog").contains(document.activeElement)), true, "弹窗焦点必须留在弹窗中");
  }
  await page.keyboard.press("Escape");
  assert.equal(await page.$("dialog[open]"), null);
  await page.evaluate(() => document.querySelector(".skip-link").focus());
  assert.equal(await page.$eval(".skip-link", element => {
    const rect = element.getBoundingClientRect();
    return document.elementFromPoint(rect.x + rect.width / 2, rect.y + rect.height / 2) === element;
  }), true, "跳到内容链接不能被顶栏遮挡");
  await page.keyboard.press("Enter");
  assert.ok(await page.$('[data-region="home.overview"]'), "默认主页应为运行总览");
  await screenshot("home-logged-out");
  await page.click('[data-view="user"]');
  await page.type('[autocomplete="username"]', "admin");
  await page.type('[autocomplete="current-password"]', "incorrect-test-password");
  await button("登录");
  await page.waitForSelector('[data-toast-kind="danger"]');
  await screenshot("login-error");
  await page.click("[data-toast-close]");
  const source = await readFile(path.join(database, "rust_backend/crates/api/src/default_admin.rs"), "utf8");
  const password = source.match(/DEFAULT_ADMIN_PASSWORD\s*:\s*&str\s*=\s*"([^"]+)"/)[1];
  await page.type('[autocomplete="current-password"]', password);
  const loginResponse = page.waitForResponse(response => response.url().endsWith("/api/v2/auth/login") && response.status() === 200);
  await button("登录");
  const token = (await (await loginResponse).json()).token;
  await page.waitForSelector(".user-menu-trigger");
  await page.click('[data-view="home"]');
  await page.waitForFunction(() => document.querySelector(".overview-metrics")?.textContent.includes("8"));
  assert.equal(await page.$eval(".overview-metrics .metric-card strong", element => element.textContent), "8条");
  await page.waitForSelector(".recent-panel tbody tr");
  assert.equal(await page.$$eval(".recent-panel tbody tr", elements => elements.length), 5);
  await page.click('.recent-panel button[aria-label="查看故障 QA-0"]');
  await page.waitForFunction(() => document.querySelector('[data-view="fault"]')?.getAttribute("aria-current") === "page");
  await page.click('[data-view="home"]');
  await page.select('select[aria-label="背景动效"]', "transition");
  await page.waitForFunction(() => document.querySelector("#background")?.dataset.idle === "1");
  const stoppedFrames = await page.$eval("#background", canvas => canvas.dataset.frames);
  await new Promise(resolve => setTimeout(resolve, 300));
  assert.equal(await page.$eval("#background", canvas => canvas.dataset.frames), stoppedFrames, "仅切页模式停留后应停止绘制");
  await page.select('select[aria-label="背景动效"]', "full");
  await page.waitForFunction(frames => Number(document.querySelector("#background")?.dataset.frames) > Number(frames) + 2, {}, stoppedFrames);
  await page.waitForFunction(() => document.querySelector("#background")?.dataset.idle === "1");
  const idleStart = Number(await page.$eval("#background", canvas => canvas.dataset.frames));
  await new Promise(resolve => setTimeout(resolve, 1000));
  const idleDelta = Number(await page.$eval("#background", canvas => canvas.dataset.frames)) - idleStart;
  assert.ok(idleDelta > 2 && idleDelta < 20, `停留流动帧数超出低频预算：${idleDelta}`);
  const blank = await browser.newPage(); await blank.bringToFront();
  await page.waitForFunction(() => document.hidden);
  const hiddenStart = await page.$eval("#background", canvas => canvas.dataset.frames);
  await new Promise(resolve => setTimeout(resolve, 250));
  assert.equal(await page.$eval("#background", canvas => canvas.dataset.frames), hiddenStart, "后台页面应暂停渲染");
  await page.bringToFront(); await blank.close();
  await page.click(".user-menu-trigger");
  assert.equal(await page.evaluate(() => document.activeElement?.getAttribute("role")), "menuitem");
  await page.keyboard.press("ArrowDown");
  assert.equal(await page.evaluate(() => document.activeElement?.textContent), "账号与会话");
  await screenshot("account-menu");
  await page.keyboard.press("Escape");
  assert.equal(await page.evaluate(() => document.activeElement?.classList.contains("user-menu-trigger")), true);
  await page.click(".connection");
  await page.setViewport({ width: 800, height: 1000 });
  assert.ok(await page.$eval(".connection", element => element.getAttribute("aria-label")?.includes("查看运行详情")));
  await page.setViewport({ width: 1440, height: 1000 });

  const topology = { nodes: [{ id: "A" }, { id: "B" }], edges: [{ from: "A", to: "B", length_km: 12.5 }] };
  async function seedTopology(expected) {
    const response = await fetch("http://127.0.0.1:18446/api/v2/topology", { method: "PUT", headers: { authorization: `Bearer ${token}`, "content-type": "application/json" }, body: JSON.stringify({ expected_version: expected, body: topology }) });
    assert.equal(response.status, 200);
  }
  await seedTopology(0);
  await page.click('[data-view="topo"]');
  await page.waitForFunction(() => document.querySelector("#content")?.textContent.includes("version=1"));
  await seedTopology(1);
  await button("保存拓扑（提交服务端）");
  await page.waitForFunction(() => document.querySelector("#content")?.textContent.includes("409 服务端冲突"));
  await button("重新读取（替换草稿）");
  await page.waitForFunction(() => document.querySelector("#content")?.textContent.includes("version=2") && !document.querySelector("#content")?.textContent.includes("409 服务端冲突"));
  await button("保存拓扑（提交服务端）");
  await page.waitForFunction(() => document.querySelector("#content")?.textContent.includes("version=3"));
  await screenshot("service-connected");
  await page.click(".connection");
  await page.evaluate(() => document.querySelectorAll("[data-toast-close]").forEach(button => button.click()));

  const views = ["home", "fault", "wave", "result", "device", "topo", "user", "admin", "proto", "report"];
  for (const theme of ["light", "dark"]) {
    if (theme === "dark") await page.click('.theme-control[title="切换深浅主题"]');
    if (theme === "dark") assert.equal(await page.evaluate(() => getComputedStyle(document.body).backgroundColor), "rgba(0, 0, 0, 0)", "暗夜页面底色不能遮挡渐变画布");
    for (const view of views) {
      await page.click(`[data-view="${view}"]`);
      await page.waitForFunction(id => document.querySelector(`[data-view="${id}"]`)?.getAttribute("aria-current") === "page" && document.querySelector("#background")?.dataset.idle === "1", {}, view);
      await screenshot(`${theme}-${view}`);
    }
  }
  await page.click('.theme-control[title="切换深浅主题"]');
  for (const width of [375, 768, 1024, 1920]) {
    await page.setViewport({ width, height: width === 375 ? 900 : 1000 });
    for (const view of views) {
      await page.click(`[data-view="${view}"]`);
      const metrics = await page.evaluate(() => ({ width: innerWidth, document: document.documentElement.scrollWidth, content: document.querySelector("#content").getBoundingClientRect().width }));
      measurements.push({ view, ...metrics });
      assert.ok(metrics.document <= width + 1, `${view} 在 ${width}px 发生全页横向溢出：${metrics.document}`);
      await screenshot(`${width}-${view}`);
    }
  }
  await page.setViewport({ width: 1024, height: 720 });
  await page.click('[data-view="fault"]');
  await page.click(".drawer-toggle");
  assert.ok(await page.$(".inspector.drawer-open"));
  await page.keyboard.press("Escape");
  assert.equal(await page.$(".inspector.drawer-open"), null);
  await page.emulateMediaFeatures([{ name: "prefers-reduced-motion", value: "reduce" }]);
  await page.waitForFunction(() => document.querySelector('.theme-control[title="遵循系统减少动效设置"]')?.disabled);
  await page.setViewport({ width: 1440, height: 900 });
  await page.click('[data-view="home"]');
  await screenshot("final-light");
  api.kill();
  await page.waitForSelector('.connection[data-state="offline"]', { timeout: 35000 });
  await screenshot("service-offline");
  await page.emulateMediaFeatures([{ name: "prefers-reduced-motion", value: "no-preference" }]);
  await page.evaluate(() => { const canvas = document.querySelector("#background"); const gl = canvas.getContext("webgl2"); gl.getExtension("WEBGL_lose_context").loseContext(); });
  await page.waitForFunction(() => document.querySelector("#background")?.hidden);
  const lostFrames = await page.$eval("#background", canvas => canvas.dataset.frames);
  await page.evaluate(() => document.dispatchEvent(new Event("visibilitychange")));
  await new Promise(resolve => setTimeout(resolve, 300));
  assert.equal(await page.$eval("#background", canvas => canvas.dataset.frames), lostFrames, "上下文丢失后不能因可见性事件重新绘制");
  await screenshot("webgl-fallback");
  assert.deepEqual(errors, []);
  await writeFile(path.join(evidence, "verification.json"), JSON.stringify({ status: "pass", runtimeErrors: errors, measurements, checks: ["弹窗焦点约束及 Escape", "跳到内容链接焦点可见", "窄窗口服务状态有可访问名称", "错误通知", "真实登录", "账户键盘导航", "真实服务信息与离线", "十页面双主题", "真实隔离数据统计与近期五条", "仅切页停帧与完整流动", "375/768/1024/1920无全页溢出", "详情抽屉 Escape", "系统减少动效"] }, null, 2));
  console.log(`运行总览验收通过：十页双主题、四种宽度、真实隔离统计、流动与停帧；运行时错误 0。截图：${evidence}`);
} catch (error) {
  if (page) await screenshot("failure");
  console.error(JSON.stringify({ runtimeErrors: errors, lastMeasurement: measurements.at(-1) }));
  throw error;
} finally {
  await browser?.close(); api.kill(); vite.kill();
}
