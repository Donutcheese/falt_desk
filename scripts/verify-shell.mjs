/**
 * T01 浏览器验收。visual：九页浅色截图，并与冻结原型背景采样对照。
 * e2e：深色、减少动效、连续导航、缩放抽屉、焦点与渲染器不重建。
 * 截图只写入 .runtime/evidence/T01，不覆盖冻结参考图。
 */
import { createRequire } from "node:module";
import { spawn } from "node:child_process";
import { mkdir, writeFile } from "node:fs/promises";
import { execFileSync } from "node:child_process";
import path from "node:path";
import { fileURLToPath } from "node:url";

const here = path.dirname(fileURLToPath(import.meta.url));
const webRoot = path.resolve(here, "..");
const databaseRoot = path.resolve(webRoot, "..");
const evidence = process.env.T01_EVIDENCE
  ? path.resolve(process.env.T01_EVIDENCE)
  : path.join(databaseRoot, ".runtime/evidence/T01");
const require = createRequire(path.join(databaseRoot, "tests/visual/package.json"));
const puppeteer = require("puppeteer-core");

const pages = ["fault", "wave", "result", "device", "topo", "user", "admin", "proto", "report"];
const pans = {
  fault: [0, 0],
  wave: [-12, -18],
  result: [-8, -32],
  device: [-22, -8],
  topo: [-18, -40],
  user: [-28, -22],
  admin: [-26, -28],
  proto: [-6, -48],
  report: [-30, -36],
};
const appUrl = "http://127.0.0.1:18762/";
const prototypeUrl = "http://127.0.0.1:18761/preview/";

function chromePath() {
  if (process.env.CHROME_PATH) return process.env.CHROME_PATH;
  if (process.platform === "darwin") return "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome";
  if (process.platform === "win32") return "C:\\Program Files\\Google\\Chrome\\Application\\chrome.exe";
  return "google-chrome";
}

function start(command, args, cwd) {
  const child = spawn(command, args, { cwd, stdio: "ignore" });
  return child;
}

async function waitFor(url) {
  for (let attempt = 0; attempt < 80; attempt += 1) {
    try {
      const response = await fetch(url);
      if (response.ok) return;
    } catch {
      await new Promise((resolve) => setTimeout(resolve, 150));
    }
  }
  throw new Error(`服务没有起来：${url}`);
}

async function shot(page, file) {
  const viewport = page.viewport() || { width: 1440, height: 900 };
  const client = await page.createCDPSession();
  const result = await client.send("Page.captureScreenshot", {
    format: "png",
    clip: { x: 0, y: 0, width: viewport.width, height: viewport.height, scale: 1 },
  });
  await writeFile(file, Buffer.from(result.data, "base64"));
  await client.detach();
}

async function settle(page, id) {
  const [x, y] = pans[id];
  await page.waitForFunction((viewId, panX, panY) => {
    const canvas = document.querySelector("#background");
    const button = document.querySelector(`button[data-view="${viewId}"]`);
    if (!canvas || !button) return false;
    const px = Number(canvas.dataset.panX);
    const py = Number(canvas.dataset.panY);
    const busy = document.getAnimations().some((item) => item.playState === "running" || item.playState === "pending");
    return button.classList.contains("active")
      && canvas.dataset.idle === "1"
      && !busy
      && Math.abs(px - panX) <= 0.01
      && Math.abs(py - panY) <= 0.01;
  }, { timeout: 8000 }, id, x, y);
  await new Promise((resolve) => setTimeout(resolve, 300));
}

async function readCanvas(page) {
  return page.$eval("#background", (canvas) => ({
    creates: canvas.dataset.creates,
    frames: canvas.dataset.frames,
    idle: canvas.dataset.idle,
    panX: canvas.dataset.panX,
    panY: canvas.dataset.panY,
    pixelRatio: canvas.dataset.pixelRatio,
    count: document.querySelectorAll("canvas").length,
  }));
}

async function samplePrototype(page, id, suffix = "") {
  await page.click(`button[data-view="${id}"]`);
  await page.waitForFunction((viewId) => {
    const button = document.querySelector(`button[data-view="${viewId}"]`);
    const state = document.getElementById("renderer-state")?.textContent || "";
    return button?.classList.contains("active") && state.includes("空闲已停帧");
  }, { timeout: 8000 }, id);
  await new Promise((resolve) => setTimeout(resolve, 900));
  const file = path.join(evidence, `prototype${suffix}-${id}.png`);
  await page.evaluate(() => {
    for (const node of document.querySelectorAll(".shell,.topbar,.sidebar,main,.inspector,.footer")) node.style.visibility = "hidden";
  });
  await shot(page, file);
  await page.evaluate(() => {
    for (const node of document.querySelectorAll(".shell,.topbar,.sidebar,main,.inspector,.footer")) node.style.visibility = "";
  });
  return file;
}

async function openApp(browser) {
  const page = await browser.newPage();
  await page.setViewport({ width: 1440, height: 900, deviceScaleFactor: 1 });
  await page.goto(appUrl, { waitUntil: "domcontentloaded" });
  await page.evaluate(() => document.fonts.ready);
  console.log("page loaded");
  await settle(page, "fault");
  console.log("fault settled");
  return page;
}

async function waitPrototype(page, id) {
  await page.bringToFront();
  await page.waitForSelector(`button[data-view="${id}"]`, { timeout: 8000 });
  await page.evaluate((viewId) => document.querySelector(`button[data-view="${viewId}"]`)?.click(), id);
  await page.waitForFunction((viewId) => {
    const button = document.querySelector(`button[data-view="${viewId}"]`);
    const state = document.getElementById("renderer-state")?.textContent || "";
    return button?.classList.contains("active") && state.includes("空闲已停帧");
  }, { timeout: 8000 }, id);
  await new Promise((resolve) => setTimeout(resolve, 900));
}

async function captureShells(browser) {
  const pairs = [];
  for (const viewport of [
    { width: 1440, height: 900 },
    { width: 1920, height: 1080 },
  ]) {
    for (const theme of ["light", "dark"]) {
      const proto = await browser.newPage();
      const fixture = await browser.newPage();
      proto.setDefaultTimeout(12000);
      fixture.setDefaultTimeout(12000);
      await proto.setViewport({ ...viewport, deviceScaleFactor: 1 });
      await fixture.setViewport({ ...viewport, deviceScaleFactor: 1 });
      await proto.goto(prototypeUrl, { waitUntil: "networkidle0" });
      await proto.setViewport({ ...viewport, deviceScaleFactor: 1 });
      const protoWidth = await proto.evaluate(() => window.innerWidth);
      console.log("proto innerWidth", protoWidth, viewport.width);
      if (theme === "dark") {
        await proto.evaluate(() => document.querySelector("#theme")?.click());
        await waitPrototype(proto, "fault");
      }
      for (const id of ["fault", "wave"]) {
        console.log("shell", theme, viewport.width, id);
        await waitPrototype(proto, id);
        await proto.setViewport({ ...viewport, deviceScaleFactor: 1 });
        await proto.evaluate(() => document.fonts.ready);
        const protoSize = await proto.evaluate(() => ({ w: window.innerWidth, h: window.innerHeight, shell: Math.round(document.querySelector(".shell").getBoundingClientRect().height) }));
        console.log("shell proto ready", id, protoSize);
        const protoFile = path.join(evidence, `shell-proto-${theme}-${viewport.width}-${id}.png`);
        await shot(proto, protoFile);
        await fixture.bringToFront();
        await fixture.goto(`${appUrl}fixture.html?view=${id}&dark=${theme === "dark" ? "1" : "0"}`, { waitUntil: "domcontentloaded" });
        await fixture.setViewport({ ...viewport, deviceScaleFactor: 1 });
        await fixture.evaluate(() => document.fonts.ready);
        const appSize = await fixture.evaluate(() => ({ w: window.innerWidth, h: window.innerHeight, shell: Math.round(document.querySelector(".shell").getBoundingClientRect().height) }));
        console.log("shell app", id, appSize);
        await fixture.waitForFunction(() => document.querySelector("#background")?.dataset.idle === "1", { timeout: 8000 });
        await new Promise((resolve) => setTimeout(resolve, 400));
        const appFile = path.join(evidence, `shell-app-${theme}-${viewport.width}-${id}.png`);
        await shot(fixture, appFile);
        pairs.push([appFile, protoFile]);
      }
      await proto.close();
      await fixture.close();
    }
  }
  const probePage = await browser.newPage();
  await probePage.setViewport({ width: 1440, height: 900, deviceScaleFactor: 1 });
  await probePage.goto(`${appUrl}fixture.html?view=fault&dark=0`, { waitUntil: "domcontentloaded" });
  await probePage.waitForFunction(() => document.querySelector("#background")?.dataset.idle === "1", { timeout: 8000 });
  await probePage.addStyleTag({ content: ".topbar,.workspace,#inspector{outline:12px solid rgb(220,20,20) !important;}" });
  const probeFile = path.join(evidence, "shell-style-probe.png");
  await shot(probePage, probeFile);
  await probePage.close();
  return pairs;
}

async function runVisual(browser) {
  const page = await openApp(browser);
  const geometry = await page.evaluate(() => {
    const shell = document.querySelector(".shell");
    const columns = getComputedStyle(shell).gridTemplateColumns.split(" ").map((item) => Math.round(parseFloat(item)));
    const rows = getComputedStyle(shell).gridTemplateRows.split(" ").map((item) => Math.round(parseFloat(item)));
    return { columns, rows, gap: getComputedStyle(shell).gap, view: document.querySelector("button.active")?.dataset.view };
  });
  const shots = [];
  for (const id of pages) {
    console.log("page", id);
    await page.click(`button[data-view="${id}"]`);
    await settle(page, id);
    const file = path.join(evidence, `light-${id}.png`);
    await shot(page, file);
    await page.evaluate(() => {
      const shell = document.querySelector(".shell");
      const skip = document.querySelector(".skip-link");
      if (shell) shell.style.visibility = "hidden";
      if (skip) skip.style.visibility = "hidden";
    });
    const backgroundFile = path.join(evidence, `background-${id}.png`);
    await shot(page, backgroundFile);
    await page.evaluate(() => {
      const shell = document.querySelector(".shell");
      const skip = document.querySelector(".skip-link");
      if (shell) shell.style.visibility = "";
      if (skip) skip.style.visibility = "";
    });
    shots.push({ id, file: path.relative(databaseRoot, file), background: path.relative(databaseRoot, backgroundFile), canvas: await readCanvas(page) });
  }
  let prototype = null;
  try {
    const proto = await browser.newPage();
    await proto.setViewport({ width: 1440, height: 900, deviceScaleFactor: 1 });
    await proto.goto(prototypeUrl, { waitUntil: "domcontentloaded" });
    prototype = [];
    for (const id of pages) {
      console.log("prototype", id);
      try {
        const protoFile = await samplePrototype(proto, id);
        prototype.push({ id, file: path.relative(databaseRoot, protoFile) });
      } catch (error) {
        prototype.push({ id, error: String(error) });
      }
    }
    await proto.click("#theme");
    for (const id of pages) {
      console.log("prototype-dark", id);
      try {
        const protoFile = await samplePrototype(proto, id, "-dark");
        prototype.push({ id: `dark-${id}`, file: path.relative(databaseRoot, protoFile) });
      } catch (error) {
        prototype.push({ id: `dark-${id}`, error: String(error) });
      }
    }
    await proto.close();
  } catch (error) {
    prototype = { error: String(error) };
  }
  await page.setViewport({ width: 1440, height: 900, deviceScaleFactor: 1 });
  await page.evaluate(() => {
    const button = [...document.querySelectorAll("button")].find((item) => item.textContent?.includes("浅色"));
    button?.click();
  });
  await page.waitForFunction(() => document.body.classList.contains("dark"));
  const darkShots = [];
  for (const id of pages) {
    await page.click(`button[data-view="${id}"]`);
    await settle(page, id);
    await page.evaluate(() => {
      const shell = document.querySelector(".shell");
      if (shell) shell.style.visibility = "hidden";
    });
    const backgroundFile = path.join(evidence, `background-dark-${id}.png`);
    await shot(page, backgroundFile);
    await page.evaluate(() => {
      const shell = document.querySelector(".shell");
      if (shell) shell.style.visibility = "";
    });
    darkShots.push(path.relative(databaseRoot, backgroundFile));
  }
  await page.close();
  const columns = geometry.columns;
  const rows = geometry.rows;
  const geometryOk = columns.length === 3
    && Math.abs(columns[0] - 220) <= 1
    && Math.abs(columns[2] - 292) <= 1
    && Math.abs(rows[0] - 60) <= 1
    && Math.abs(rows[2] - 32) <= 1
    && geometry.gap === "16px";
  const pairs = [];
  for (const id of pages) {
    pairs.push(path.join(evidence, `background-${id}.png`), path.join(evidence, `prototype-${id}.png`));
    pairs.push(path.join(evidence, `background-dark-${id}.png`), path.join(evidence, `prototype-dark-${id}.png`));
  }
  const shellPairs = await captureShells(browser);
  for (const [left, right] of shellPairs) pairs.push(left, right);
  let compare = "";
  let compareOk = false;
  try {
    compare = execFileSync(process.env.PYTHON || "/opt/homebrew/Caskroom/miniconda/base/envs/p311/bin/python", [path.join(here, "pixel_gate.py"), ...pairs], { encoding: "utf8" });
    compareOk = true;
  } catch (error) {
    compare = `${error.stdout || ""}${error.stderr || ""}${error.message}`;
  }
  let shellProbeOk = false;
  try {
    execFileSync(process.env.PYTHON || "/opt/homebrew/Caskroom/miniconda/base/envs/p311/bin/python", [path.join(here, "pixel_gate.py"), path.join(evidence, "shell-app-light-1440-fault.png"), path.join(evidence, "shell-style-probe.png")], { encoding: "utf8" });
  } catch (error) {
    shellProbeOk = true;
    compare += `\n壳样式负例已失败，符合预期\n${error.stdout || ""}`;
  }
  let negativeOk = false;
  try {
    execFileSync(process.env.PYTHON || "/opt/homebrew/Caskroom/miniconda/base/envs/p311/bin/python", [path.join(here, "pixel_gate.py"), "--negative", path.join(evidence, "background-fault.png")], { encoding: "utf8" });
    negativeOk = true;
  } catch (error) {
    compare += `\n${error.stdout || ""}${error.stderr || ""}`;
  }
  const webglOk = shots.every((item) => item.canvas.idle === "1" && Number(item.canvas.count) === 1);
  const prototypeOk = Array.isArray(prototype) && prototype.every((item) => item.file && !item.error);
  const failures = [];
  if (!geometryOk) failures.push("壳列宽、行高或间距不符合 220/292/60/32/16");
  if (!compareOk) failures.push("背景或整壳超过 threshold=0.15 / maxDiffPixelRatio=0.005，或采集失败");
  if (!negativeOk) failures.push("偏差负例没有让比较失败");
  if (!shellProbeOk) failures.push("改变壳样式后比较仍然通过");
  if (!webglOk) failures.push("WebGL 未就绪或画布数量不对");
  if (!prototypeOk) failures.push("原型采集失败");
  return { shots, darkShots, geometry, prototype, compare, failures };
}

async function runE2e(browser) {
  const page = await openApp(browser);
  await page.keyboard.press("Tab");
  const skipFocused = await page.evaluate(() => document.activeElement?.className || "");
  const before = await readCanvas(page);
  await page.click('button[data-view="wave"]');
  await page.click('button[data-view="topo"]');
  await page.click('button[data-view="fault"]');
  await settle(page, "fault");
  const afterRapid = await readCanvas(page);
  const framesAtIdle = Number(afterRapid.frames);
  await new Promise((resolve) => setTimeout(resolve, 2000));
  const afterWait = await readCanvas(page);
  await page.click('button[data-view="report"]');
  await page.evaluate(() => {
    Object.defineProperty(document, "hidden", { configurable: true, get: () => true });
    document.dispatchEvent(new Event("visibilitychange"));
  });
  const hiddenMid = await readCanvas(page);
  await page.evaluate(() => {
    Object.defineProperty(document, "hidden", { configurable: true, get: () => false });
    document.dispatchEvent(new Event("visibilitychange"));
  });
  const restored = await readCanvas(page);
  await page.evaluate(() => {
    Object.defineProperty(document, "hidden", { configurable: true, get: () => true });
    document.dispatchEvent(new Event("visibilitychange"));
  });
  await page.click('button[data-view="wave"]');
  await page.evaluate(() => {
    Object.defineProperty(document, "hidden", { configurable: true, get: () => false });
    document.dispatchEvent(new Event("visibilitychange"));
  });
  const restoredTarget = await readCanvas(page);
  const createsBeforeTheme = await page.evaluate(() => window.__bgCreates);
  await page.click('button[data-view="topo"]');
  await page.evaluate(() => {
    const button = [...document.querySelectorAll("button")].find((item) => item.textContent?.includes("浅色") || item.textContent?.includes("深色"));
    button?.click();
  });
  await settle(page, "topo");
  const themeMid = await readCanvas(page);
  const createsAfterTheme = await page.evaluate(() => window.__bgCreates);
  await page.click('button[data-view="fault"]');
  await settle(page, "fault");
  const darkFile = path.join(evidence, "dark-fault.png");
  await shot(page, darkFile);
  await page.emulateMediaFeatures([{ name: "prefers-reduced-motion", value: "reduce" }]);
  await page.reload({ waitUntil: "domcontentloaded" });
  const reducedStarted = Date.now();
  await page.click('button[data-view="report"]');
  await page.waitForFunction(() => {
    const canvas = document.querySelector("#background");
    return Math.abs(Number(canvas?.dataset.panX) + 30) <= 0.01 && Math.abs(Number(canvas?.dataset.panY) + 36) <= 0.01;
  }, { timeout: 150 });
  const reducedImmediateMs = Date.now() - reducedStarted;
  const reduced = await readCanvas(page);
  const reducedFile = path.join(evidence, "reduced-report.png");
  await shot(page, reducedFile);
  await page.setViewport({ width: 1100, height: 800, deviceScaleFactor: 1 });
  await page.click('button[data-view="fault"]');
  await settle(page, "fault");
  await page.evaluate(() => {
    const button = [...document.querySelectorAll("button")].find((item) => item.textContent?.trim() === "详情");
    button?.click();
  });
  const drawer = await page.$eval(".inspector", (node) => getComputedStyle(node).display);
  const drawerFile = path.join(evidence, "drawer-1100.png");
  await shot(page, drawerFile);
  await page.keyboard.press("Escape");
  await page.focus(".drawer-toggle");
  await page.keyboard.press("Enter");
  const drawerKeyboard = await page.$eval(".inspector", (node) => node.classList.contains("drawer-open"));
  await page.setViewport({ width: 1440, height: 900, deviceScaleFactor: 1 });
  await page.keyboard.down("Control");
  await page.keyboard.press("KeyK");
  await page.keyboard.up("Control");
  const focused = await page.evaluate(() => document.activeElement?.id);
  const search = await page.$eval("#nav-search", (node) => node.value);
  await page.type("#nav-search", "协议");
  const visible = await page.$$eval("button[data-view]", (nodes) => nodes.map((node) => node.dataset.view));
  await page.evaluate(() => {
    const input = document.querySelector("#nav-search");
    const setter = Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")?.set;
    setter?.call(input, "");
    input?.dispatchEvent(new Event("input", { bubbles: true }));
  });
  const widths = {};
  for (const width of [360, 375, 1100, 1440, 1920]) {
    const height = width < 800 ? 812 : 900;
    await page.setViewport({ width, height, deviceScaleFactor: 1 });
    widths[width] = await page.evaluate(() => ({
      scrollWidth: document.documentElement.scrollWidth,
      innerWidth: window.innerWidth,
    }));
  }
  await page.emulateMediaFeatures([{ name: "prefers-reduced-motion", value: "no-preference" }]);
  await page.reload({ waitUntil: "domcontentloaded" });
  await settle(page, "fault");
  const motionButton = await page.evaluate(() => {
    const button = [...document.querySelectorAll("button")].find((item) => item.textContent?.includes("动效"));
    const enabled = Boolean(button && !button.disabled && button.getAttribute("aria-pressed") === "true");
    button?.click();
    return enabled;
  });
  await page.setViewport({ width: 1440, height: 900, deviceScaleFactor: 1 });
  const motionStarted = Date.now();
  await page.click('button[data-view="wave"]');
  await page.waitForFunction(() => {
    const canvas = document.querySelector("#background");
    return Math.abs(Number(canvas?.dataset.panX) + 12) <= 0.01 && Math.abs(Number(canvas?.dataset.panY) + 18) <= 0.01;
  }, { timeout: 120 });
  const motionImmediateMs = Date.now() - motionStarted;
  let creates = await page.evaluate(() => window.__bgCreates);
  for (let round = 0; round < 20; round += 1) {
    await page.click(`button[data-view="${pages[round % pages.length]}"]`);
  }
  await settle(page, pages[19 % pages.length]);
  const afterRounds = await page.evaluate(() => window.__bgCreates);
  await page.setViewport({ width: 800, height: 600, deviceScaleFactor: 2 });
  await page.evaluate(() => window.dispatchEvent(new Event("resize")));
  await new Promise((resolve) => setTimeout(resolve, 200));
  const sized = await page.evaluate(() => {
    const canvas = document.querySelector("#background");
    return { width: canvas.width, css: canvas.clientWidth, ratio: canvas.dataset.pixelRatio };
  });
  const lost = await page.evaluate(() => new Promise((resolve) => {
    const canvas = document.querySelector("#background");
    const gl = canvas.getContext("webgl2") || canvas.getContext("webgl");
    const extension = gl?.getExtension("WEBGL_lose_context");
    if (!extension) {
      resolve(false);
      return;
    }
    canvas.addEventListener("webglcontextlost", () => resolve(canvas.hidden), { once: true });
    extension.loseContext();
    setTimeout(() => resolve(canvas.hidden), 500);
  }));
  await page.click('button[data-view="fault"]');
  const stillNavigates = await page.$eval('button[data-view="fault"]', (node) => node.classList.contains("active"));
  const disposed = await page.evaluate(() => {
    const beforeDispose = window.__bgDisposes || 0;
    window.__unmountApp?.();
    return {
      before: beforeDispose,
      after: window.__bgDisposes || 0,
      listeners: window.__bgListeners || 0,
      parts: window.__bgDisposedParts || "",
      unmounted: typeof window.__unmountApp === "function",
    };
  });
  await page.close();
  const failures = [];
  if (before.creates !== afterRapid.creates) failures.push("切页后重建了渲染器");
  if (Number(before.count) !== 1 || Number(afterRapid.count) !== 1) failures.push("canvas 数量不是 1");
  if (Math.abs(Number(afterRapid.panX)) > 0.01 || Math.abs(Number(afterRapid.panY)) > 0.01) failures.push("连续导航没有停在故障页");
  if (Number(afterWait.frames) !== framesAtIdle) failures.push("空闲后仍在绘制");
  if (Math.abs(Number(reduced.panX) - pans.report[0]) > 0.01) failures.push("减少动效没有直接到达");
  if (reducedImmediateMs > 150) failures.push(`减少动效 ${reducedImmediateMs}ms 才到达`);
  if (drawer === "none") failures.push("窄窗口详情抽屉没有打开");
  if (focused !== "nav-search") failures.push("Ctrl K 没有聚焦导航搜索");
  if (search !== "") failures.push("搜索框初始值不为空");
  if (!visible.includes("proto") || visible.includes("fault")) failures.push("导航搜索没有按标签过滤");
  for (const [width, box] of Object.entries(widths)) {
    if (box.scrollWidth > box.innerWidth) failures.push(`${width}px 横向溢出 ${box.scrollWidth}>${box.innerWidth}`);
  }
  if (motionImmediateMs > 100) failures.push(`关闭动效后 ${motionImmediateMs}ms 才到达`);
  if (creates !== afterRounds) failures.push("20 轮导航重建了渲染器");
  if (Number(sized.ratio) > 1.5 || Number(sized.width) < Number(sized.css)) failures.push("缩放后画布尺寸或 DPR 不正确");
  if (!lost) failures.push("WebGL 丢失后画布没有降级");
  if (!stillNavigates) failures.push("WebGL 丢失后不能导航");
  if (!disposed.unmounted || disposed.after <= disposed.before) failures.push("卸载没有释放渲染器");
  if (disposed.listeners !== 0 || !String(disposed.parts).includes("renderer")) failures.push("卸载后监听器或 GPU 资源没有释放");
  if (hiddenMid.idle !== "0") failures.push("动画中途隐藏后仍标为空闲");
  if (Math.abs(Number(restored.panX) + 30) > 0.01 || Math.abs(Number(restored.panY) + 36) > 0.01 || restored.idle !== "1") failures.push("恢复后没有直接到达 report");
  if (Math.abs(Number(restoredTarget.panX) + 12) > 0.01 || Math.abs(Number(restoredTarget.panY) + 18) > 0.01 || restoredTarget.idle !== "1") failures.push("隐藏期间更换目标后没有到达 wave");
  if (createsBeforeTheme !== createsAfterTheme) failures.push("主题中途切换重建了渲染器");
  if (Math.abs(Number(themeMid.panX) + 18) > 0.01 || Math.abs(Number(themeMid.panY) + 40) > 0.01) failures.push("主题中途切换后取景不对");
  if (!motionButton) failures.push("关闭动效前按钮不可用");
  if (!drawerKeyboard) failures.push("详情抽屉不能用键盘打开");
  return {
    failures,
    before,
    afterRapid,
    afterWait,
    reduced,
    drawer,
    focused,
    visible,
    widths,
    motionImmediateMs,
    creates,
    afterRounds,
    sized,
    lost,
    stillNavigates,
    hiddenMid,
    restored,
    restoredTarget,
    themeMid,
    disposed,
    drawerKeyboard,
    skipFocused,
    files: [darkFile, reducedFile, drawerFile].map((file) => path.relative(databaseRoot, file)),
  };
}

async function readFrame(page) {
  return page.evaluate(() => {
    const toggle = document.querySelector(".drawer-toggle");
    const canvas = document.querySelector("#background");
    const tracker = window;
    return {
      dpr: window.devicePixelRatio,
      innerWidth: window.innerWidth,
      innerHeight: window.innerHeight,
      scrollWidth: document.documentElement.scrollWidth,
      visualScale: window.visualViewport ? window.visualViewport.scale : null,
      nav: [...document.querySelectorAll("button[data-view]")].map((node) => node.dataset.view),
      search: Boolean(document.querySelector("#nav-search")),
      active: document.querySelector("button[data-view].active")?.dataset.view ?? null,
      drawerVisible: Boolean(toggle && getComputedStyle(toggle).display !== "none"),
      drawerExpanded: toggle?.getAttribute("aria-expanded") ?? null,
      focus: document.activeElement ? `${document.activeElement.tagName}.${document.activeElement.className}` : null,
      creates: tracker.__bgCreates ?? null,
      canvasCount: document.querySelectorAll("canvas").length,
      idle: canvas?.dataset.idle ?? null,
      frames: canvas?.dataset.frames ?? null,
      sampleText: document.body.innerText.includes("动效样稿"),
      fixture: location.pathname.includes("fixture"),
    };
  });
}

async function dispatchZoomKey(page, virtualKey, key, code) {
  const client = await page.createCDPSession();
  await client.send("Input.dispatchKeyEvent", {
    type: "keyDown",
    modifiers: 2,
    key,
    code,
    windowsVirtualKeyCode: virtualKey,
    nativeVirtualKeyCode: virtualKey,
  });
  await client.send("Input.dispatchKeyEvent", {
    type: "keyUp",
    modifiers: 2,
    key,
    code,
    windowsVirtualKeyCode: virtualKey,
    nativeVirtualKeyCode: virtualKey,
  });
  await client.detach();
}

async function resetBrowserZoom(page) {
  await page.bringToFront();
  await page.click("body");
  const client = await page.createCDPSession();
  await client.send("Emulation.setPageScaleFactor", { pageScaleFactor: 1 });
  await client.detach();
  await dispatchZoomKey(page, 48, "0", "Digit0");
  await new Promise((resolve) => setTimeout(resolve, 200));
}

async function operableBox(page, selector) {
  return page.evaluate((target) => {
    const node = document.querySelector(target);
    if (!node) return null;
    const box = node.getBoundingClientRect();
    const inside = box.width > 1 && box.height > 1 && box.top >= 0 && box.left >= 0 && box.right <= window.innerWidth && box.bottom <= window.innerHeight;
    const hit = document.elementFromPoint(box.left + box.width / 2, box.top + box.height / 2);
    if (!inside || !hit || (hit !== node && !node.contains(hit))) return null;
    return { x: box.left + box.width / 2, y: box.top + box.height / 2, top: box.top, left: box.left, right: box.right, bottom: box.bottom, width: box.width, height: box.height };
  }, selector);
}

function layoutZoomOk(state, base, ratio) {
  const dprRatio = base.dpr ? state.dpr / base.dpr : 0;
  const widthRatio = base.innerWidth ? state.innerWidth / base.innerWidth : 0;
  return nearRatio(dprRatio, ratio) && nearRatio(widthRatio, 1 / ratio);
}

async function browserZoomSteps(page, steps, ratio) {
  await page.setViewport({ width: 1440, height: 900, deviceScaleFactor: 1 });
  await page.evaluate(() => document.querySelector('button[data-view="fault"]')?.click());
  await page.evaluate(() => {
    const node = document.querySelector("#nav-search");
    if (!node) return;
    const setter = Object.getOwnPropertyDescriptor(window.HTMLInputElement.prototype, "value")?.set;
    setter?.call(node, "");
    node.dispatchEvent(new Event("input", { bubbles: true }));
  });
  await resetBrowserZoom(page);
  for (let index = 0; index < steps; index += 1) {
    await dispatchZoomKey(page, 107, "+", "NumpadAdd");
  }
  await new Promise((resolve) => setTimeout(resolve, 300));
  const afterKeys = await readFrame(page);
  const realBrowserZoom = layoutZoomOk(afterKeys, { dpr: page.__baseDpr, innerWidth: page.__baseWidth }, ratio);
  if (!realBrowserZoom) {
    await page.setViewport({
      width: Math.round(1440 / ratio),
      height: Math.round(900 / ratio),
      deviceScaleFactor: ratio,
    });
    await new Promise((resolve) => setTimeout(resolve, 300));
  }
  return {
    afterKeys,
    realBrowserZoom,
    method: realBrowserZoom
      ? "Ctrl+NumpadAdd 改变了 DPR 和布局视口"
      : "真实浏览器缩放快捷键未改变 DPR 与 innerWidth。随后使用固定物理视口的布局等效：CSS 视口按比例缩小，deviceScaleFactor 设为缩放比。这只覆盖布局和渲染等效，不能宣称真实浏览器缩放已完成。不是 CSS zoom，也不是 Emulation.setPageScaleFactor。",
  };
}

function nearRatio(actual, expected) {
  return Math.abs(actual - expected) / expected <= 0.08;
}

async function runZoom(browser, url) {
  const page = await browser.newPage();
  await page.setViewport({ width: 1440, height: 900, deviceScaleFactor: 1 });
  await page.goto(url, { waitUntil: "networkidle0" });
  await page.waitForSelector('button[data-view="fault"]');
  const failures = [];
  if (layoutZoomOk({ dpr: 1, innerWidth: 1440, visualScale: 1.25 }, { dpr: 1, innerWidth: 1440 }, 1.25)) {
    failures.push("负例失效：仅 visualScale 或未缩小的视口被当成缩放通过");
  }
  await page.evaluate(() => {
    const node = document.querySelector('button[data-view="wave"]');
    if (!node) return;
    node.dataset.zoomProbe = "offscreen";
    node.style.position = "relative";
    node.style.left = "-4000px";
  });
  const offscreen = await operableBox(page, 'button[data-view="wave"]');
  await page.evaluate(() => {
    const node = document.querySelector('button[data-view="wave"]');
    if (!node) return;
    node.style.position = "";
    node.style.left = "";
    delete node.dataset.zoomProbe;
  });
  if (offscreen) failures.push("负例失效：移出可视区域的导航仍会被接受");
  const base = await readFrame(page);
  page.__baseDpr = base.dpr;
  page.__baseWidth = base.innerWidth;
  if (base.fixture || base.sampleText) failures.push("缩放检查打开了样稿页面");
  if (base.nav.length !== 9) failures.push(`100% 导航不是九页: ${base.nav.join(",")}`);
  const levels = [];
  for (const [label, steps, ratio] of [["125%", 2, 1.25], ["150%", 3, 1.5]]) {
    const zoomed = await browserZoomSteps(page, steps, ratio);
    const state = await readFrame(page);
    const shot = path.join(evidence, `zoom-${label.replace("%", "")}.png`);
    await page.screenshot({ path: shot });
    let drawer = null;
    if (state.innerWidth <= 1250) {
      if (!state.drawerVisible) failures.push(`${label} 窄视口没有可见的详情按钮`);
      else {
        const box = await operableBox(page, ".drawer-toggle");
        if (!box) failures.push(`${label} 详情按钮不可见或被遮挡`);
        else await page.mouse.click(box.x, box.y);
        const opened = await readFrame(page);
        await page.keyboard.press("Escape");
        const closed = await readFrame(page);
        drawer = { opened: opened.drawerExpanded, closed: closed.drawerExpanded };
        if (opened.drawerExpanded !== "true" || closed.drawerExpanded !== "false") failures.push(`${label} 详情抽屉不能用点击和 Escape 开关`);
      }
    }
    const waveBox = await operableBox(page, 'button[data-view="wave"]');
    if (!waveBox) failures.push(`${label} 波形导航不在可视区域或被遮挡`);
    else await page.mouse.click(waveBox.x, waveBox.y);
    const wave = await readFrame(page);
    await page.click("#nav-search");
    await page.$eval("#nav-search", (node) => {
      const setter = Object.getOwnPropertyDescriptor(window.HTMLInputElement.prototype, "value")?.set;
      setter?.call(node, "");
      node.dispatchEvent(new Event("input", { bubbles: true }));
    });
    await page.type("#nav-search", "故障");
    const query = await page.$eval("#nav-search", (node) => node.value);
    if (!layoutZoomOk(state, base, ratio)) {
      failures.push(`${label} 布局等效未生效: dpr ${base.dpr}->${state.dpr} width ${base.innerWidth}->${state.innerWidth}`);
    }
    if (state.scrollWidth > state.innerWidth + 1) failures.push(`${label} 横向溢出 ${state.scrollWidth}>${state.innerWidth}`);
    if (!waveBox || wave.active !== "wave" || waveBox.width < 1 || waveBox.top < 0 || waveBox.left < 0) failures.push(`${label} 波形导航不可操作`);
    if (query !== "故障") failures.push(`${label} 搜索框不能输入`);
    levels.push({
      label,
      steps,
      expectedRatio: ratio,
      realBrowserZoom: zoomed.realBrowserZoom,
      method: zoomed.method,
      keyAttempt: zoomed.afterKeys,
      state,
      waveBox,
      query,
      drawer,
      file: path.relative(databaseRoot, shot),
    });
  }
  await page.close();
  return {
    failures,
    base,
    levels,
    realBrowserZoomCompleted: levels.every((item) => item.realBrowserZoom),
    limits: "快捷键未控制 Edge 的真实浏览器缩放。通过项是布局等效：缩小 CSS 视口并提高 deviceScaleFactor。不能据此宣称真实浏览器缩放已完成。",
  };
}

async function runPreview(browser, url) {
  const page = await browser.newPage();
  await page.setViewport({ width: 1440, height: 900, deviceScaleFactor: 1 });
  await page.goto(url, { waitUntil: "networkidle0" });
  await page.waitForSelector('button[data-view="fault"]');
  const failures = [];
  const startState = await readFrame(page);
  if (startState.fixture || startState.sampleText) failures.push("生产入口包含样稿");
  if (startState.canvasCount !== 1) failures.push(`生产画布数量 ${startState.canvasCount}`);
  const seen = [];
  for (const id of pages) {
    await page.click(`button[data-view="${id}"]`);
    seen.push((await readFrame(page)).active);
  }
  if (seen.join(",") !== pages.join(",")) failures.push(`九页导航未走完: ${seen.join(",")}`);
  const beforeRounds = await readFrame(page);
  for (let round = 0; round < 20; round += 1) {
    await page.click(`button[data-view="${pages[round % pages.length]}"]`);
  }
  const afterRounds = await readFrame(page);
  if (afterRounds.creates !== beforeRounds.creates || afterRounds.canvasCount !== 1) {
    failures.push(`切页重建了渲染器 ${beforeRounds.creates}->${afterRounds.creates} canvas=${afterRounds.canvasCount}`);
  }
  await page.evaluate(() => {
    Object.defineProperty(document, "hidden", { configurable: true, get: () => true });
    document.dispatchEvent(new Event("visibilitychange"));
  });
  await new Promise((resolve) => setTimeout(resolve, 200));
  const hidden = await readFrame(page);
  await new Promise((resolve) => setTimeout(resolve, 400));
  const hiddenLater = await readFrame(page);
  await page.evaluate(() => {
    Object.defineProperty(document, "hidden", { configurable: true, get: () => false });
    document.dispatchEvent(new Event("visibilitychange"));
  });
  await page.click('button[data-view="fault"]');
  const restored = await readFrame(page);
  if (hidden.idle !== "0" || hidden.frames !== hiddenLater.frames) failures.push("隐藏后仍在增加帧");
  if (restored.active !== "fault" || restored.creates !== afterRounds.creates) failures.push("恢复后导航或渲染器异常");
  const lost = await page.evaluate(() => new Promise((resolve) => {
    const canvas = document.querySelector("#background");
    const gl = canvas.getContext("webgl2") || canvas.getContext("webgl");
    const extension = gl?.getExtension("WEBGL_lose_context");
    if (!extension) { resolve(false); return; }
    canvas.addEventListener("webglcontextlost", () => resolve(canvas.hidden), { once: true });
    extension.loseContext();
    setTimeout(() => resolve(canvas.hidden), 500);
  }));
  await page.click('button[data-view="wave"]');
  const afterLoss = await readFrame(page);
  if (!lost) failures.push("生产页 WebGL 丢失后画布没有降级");
  if (afterLoss.active !== "wave") failures.push("生产页 WebGL 丢失后不能导航");
  await page.close();
  return { failures, startState, seen, beforeRounds, afterRounds, hidden, restored, lost, afterLoss };
}

async function main() {
  const mode = process.argv[2] || "visual";
  await mkdir(evidence, { recursive: true });
  const production = mode === "zoom" || mode === "preview";
  const vite = production
    ? start(process.execPath, [path.join(webRoot, "node_modules/vite/bin/vite.js"), "preview", "--host", "127.0.0.1", "--port", "18763", "--strictPort"], webRoot)
    : start(process.execPath, [path.join(webRoot, "node_modules/vite/bin/vite.js"), "--host", "127.0.0.1", "--port", "18762", "--strictPort"], webRoot);
  const python = process.env.PYTHON || "/opt/homebrew/Caskroom/miniconda/base/envs/p311/bin/python";
  const preview = production ? null : start(python, ["-m", "http.server", "18761", "--bind", "127.0.0.1"], path.join(databaseRoot, "docs/design/three-rust-2026-09-30"));
  const url = production ? "http://127.0.0.1:18763/" : appUrl;
  let browser;
  try {
    await waitFor(url);
    console.log("app ready");
    if (mode === "visual") {
      await waitFor(prototypeUrl);
      console.log("prototype ready");
    }
    console.log("launch chrome");
    browser = await puppeteer.launch({
      executablePath: chromePath(),
      headless: true,
      args: [...(mode === "zoom" ? [] : ["--hide-scrollbars"]), "--force-color-profile=srgb", "--window-size=1440,900"],
    });
    const version = await browser.version();
    const result = mode === "e2e"
      ? await runE2e(browser)
      : mode === "zoom"
        ? await runZoom(browser, url)
        : mode === "preview"
          ? await runPreview(browser, url)
          : await runVisual(browser);
    const report = { mode, browser: version, platform: process.platform, viewport: production ? "production preview" : "1440x900 dpr 1", result };
    await writeFile(path.join(evidence, `${mode}.json`), JSON.stringify(report, null, 2));
    if (result.failures?.length) {
      console.error(result.failures.join("\n"));
      if (result.compare) console.error(result.compare);
      process.exitCode = 1;
    } else {
      console.log(`${mode} ok ${version}`);
    }
  } finally {
    if (browser) await browser.close();
    vite.kill();
    if (preview) preview.kill();
  }
}

main().catch((error) => {
  console.error(error);
  process.exit(1);
});
