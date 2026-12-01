// 隔离浏览器工装：使用明确标注的合成样点验证绘图，不写数据库、不启动采集。
import assert from "node:assert/strict";
import { createRequire } from "node:module";
import { spawn } from "node:child_process";
import { mkdir, writeFile } from "node:fs/promises";
import path from "node:path";
const web = process.cwd();
const evidence = path.resolve(web, "../.runtime/evidence/ui-precision-20261028");
await mkdir(evidence, { recursive: true });
const require = createRequire(path.resolve(web, "../tests/visual/package.json"));
const puppeteer = require("puppeteer-core");
const server = spawn(process.execPath, ["node_modules/vite/bin/vite.js", "--host", "127.0.0.1", "--port", "18770", "--strictPort"], { cwd: web, windowsHide: true, stdio: "ignore" });
let browser;
try {
  for (let i = 0; i < 60; i++) {
    try { if ((await fetch("http://127.0.0.1:18770")).ok) break; } catch {}
    await new Promise(r => setTimeout(r, 150));
  }
  browser = await puppeteer.launch({ executablePath: process.env.CHROME_PATH || "C:/Program Files (x86)/Microsoft/Edge/Application/msedge.exe", headless: true, dumpio: true, args: ["--no-sandbox", "--enable-webgl", "--use-angle=swiftshader", "--enable-unsafe-swiftshader"] });
  const page = await browser.newPage();
  await page.setViewport({ width: 1440, height: 1000, deviceScaleFactor: 2 });
  const errors = []; page.on("pageerror", error => errors.push(error.message));
  const record = { wave_id: "precision-fixture-2048", device_id: "独立验收数据", wave_kind: "行波电流", encoding: "i32", sample_count: 2048, sample_rate_hz: 1000000, integrity: "complete", channel_count: 1 };
  const longRecord = { ...record, wave_id: "precision-fixture-20000", sample_count: 20000 };
  const remoteRecord = { ...record, wave_id: "precision-fixture-outside-list" };
  const faults = [
    { record_id: "preview-fault-1", occurred_at: "2026-10-29T00:00:00Z", line: "隔离验收线路", fault_type: "单相接地", distance_a_km: 12.5, confidence: .95, status: "pending", review_revision: 0, review_note: "仅用于预览跳转验收", wave_file_ids: [record.wave_id, longRecord.wave_id] },
    { record_id: "preview-fault-empty", occurred_at: "2026-10-29T00:00:00Z", line: "未关联录波样例", fault_type: "未知", distance_a_km: null, confidence: null, status: "pending", review_revision: 0, review_note: "", wave_file_ids: [] },
  ];
  faults.push({ ...faults[0], record_id: 'preview-fault-outside-list', wave_file_ids: [remoteRecord.wave_id] });
  let waveReadRequests = 0;
  let failExactWindow = false;
  let failMetadata = true;
  const waveReadUrls = [];
  await page.setRequestInterception(true);
  page.on("request", request => {
    const url = new URL(request.url());
    if (!url.pathname.startsWith("/api/")) { void request.continue(); return; }
    if (failMetadata && url.pathname === `/api/v2/waves/${remoteRecord.wave_id}`) {
      void request.respond({ status: 404, contentType: 'application/json', headers: { 'access-control-allow-origin': '*' }, body: JSON.stringify({ code: 'not_found', message: '波形不存在' }) }); return;
    }
    if (failExactWindow && url.pathname.endsWith('/window') && url.searchParams.get('max_bins') === '8192') {
      void request.respond({ status: 503, contentType: 'application/json', headers: { 'access-control-allow-origin': '*' }, body: JSON.stringify({ code: 'unavailable', message: '隔离验收：样点存储暂不可用', detail: '隔离验收：样点存储暂不可用' }) }); return;
    }
    if (/\/waves\/[^/]+\/(window|samples)$/.test(url.pathname)) { waveReadRequests++; waveReadUrls.push(url.pathname + url.search); }
    let data = { records: [], total: 0, offset: 0, limit: 30 };
    if (url.pathname === "/api/v1/operations/fault-records" || url.pathname === "/api/v2/faults") data = { records: faults, total: faults.length, offset: 0, limit: 30 };
    else if (url.pathname.startsWith('/api/v2/faults/')) { const selected = faults.find(item => url.pathname.endsWith('/' + item.record_id)) ?? faults[0]; data = { record: selected, waves: selected.wave_file_ids, result: null, span: null, type_judgement: null }; }
    else if (url.pathname === "/api/v2/waves") data = { records: [record, longRecord], total: 2, offset: 0, limit: 30 };
    else if (url.pathname.endsWith("/window")) {
      const start = Number(url.searchParams.get("start_sample") || 0), end = Number(url.searchParams.get("end_sample_exclusive") || 2048);
      data = { start_sample: start, end_sample_exclusive: end, sample_rate_hz: 1000000, unit: "code", mode: "envelope", bins: Array.from({ length: Math.max(0, end - start) }, (_, offset) => { const index = start + offset, value = Math.round(Math.sin(index * .03) * 1200); return { start_index: index, end_index_exclusive: index + 1, min: value, max: value, min_index: index, max_index: index }; }) };
    } else if (url.pathname.endsWith("/samples")) { const index = Number(url.searchParams.get("index")); data = { index, raw_value: Math.round(Math.sin(index * .03) * 1200) }; }
    else if (url.pathname === `/api/v2/waves/${record.wave_id}`) data = record;
    else if (url.pathname === `/api/v2/waves/${longRecord.wave_id}`) data = longRecord;
    else if (url.pathname === `/api/v2/waves/${remoteRecord.wave_id}`) data = remoteRecord;
    void request.respond({ status: 200, contentType: "application/json", headers: { "access-control-allow-origin": "*" }, body: JSON.stringify(data) });
  });
  await page.goto("http://127.0.0.1:18770", { waitUntil: "networkidle0" });
  await page.evaluate(async () => {
    const ReactModule = await import("/node_modules/.vite/deps/react.js");
    const React = ReactModule.default ?? ReactModule;
    const Client = await import("/node_modules/.vite/deps/react-dom_client.js");
    const { createRoot } = Client.default ?? Client;
    const { PrecisionWaveChart } = await import("/src/features/wave/PrecisionWaveChart.tsx");
    document.querySelectorAll("dialog[open]").forEach(dialog => dialog.close());
    const host = document.createElement("div"); host.id = "precision-fixture";
    host.style.cssText = "position:fixed;inset:28px;z-index:9999;padding:28px;border-radius:22px;background:var(--reading);backdrop-filter:blur(28px);overflow:auto";
    document.body.append(host);
    function Fixture() {
      const [windowRange, setRange] = React.useState([0, 2048]);
      const [a, setA] = React.useState(450); const [b, setB] = React.useState(950);
      const [start, end] = windowRange;
      const bins = Array.from({ length: end - start }, (_, offset) => {
        const index = start + offset;
        const value = Math.round(Math.sin(index * .025) * 1200 + Math.sin(index * .31) * 80 + (index === 1000 ? 2600 : 0));
        return { start_index: index, end_index_exclusive: index + 1, min: value, max: value, min_index: index, max_index: index };
      });
      window.__precision = { start, end, a, b };
      return React.createElement(React.Fragment, null,
        React.createElement("h1", null, "波形工作台 · 合成样点交互验收"),
        React.createElement("p", null, "独立测试数据，不代表设备实测"),
        React.createElement(PrecisionWaveChart, { plot: { start_sample: start, end_sample_exclusive: end, bins, sample_rate_hz: 1000000, unit: "code", mode: "envelope" }, total: 2048, rate: 1000000, a, b, onWindow: (left, right) => setRange([left, right]), onCaliper: (which, index) => which === "A" ? setA(index) : setB(index) }));
    }
    createRoot(host).render(React.createElement(Fixture));
  });
  await page.waitForSelector("#precision-fixture canvas");
  await new Promise(r => setTimeout(r, 700));
  const canvas = await page.$eval("#precision-fixture canvas", node => ({ width: node.width, css: node.clientWidth }));
  assert.ok(canvas.width >= canvas.css * 1.9, "高分屏画布应按设备像素绘制");
  await page.screenshot({ path: path.join(evidence, "wave-light.png") });
  await page.$eval("#precision-fixture .wave-tools", node => [...node.querySelectorAll("button")].find(b => b.textContent === "放大 ＋").click());
  await page.waitForFunction(() => window.__precision.end - window.__precision.start < 2048);
  const plot = await page.$("#precision-fixture .wave-plot"); const box = await plot.boundingBox();
  await page.$eval("#precision-fixture .wave-tools", node => [...node.querySelectorAll("button")].find(b => b.textContent === "卡尺 A").click());
  await page.mouse.click(box.x + box.width * .6, box.y + box.height * .5);
  const before = await page.evaluate(() => window.__precision.a);
  await plot.focus(); await page.keyboard.press("ArrowRight");
  assert.equal(await page.evaluate(() => window.__precision.a), before + 1);
  await page.$eval("#precision-fixture .wave-tools", node => [...node.querySelectorAll("button")].find(b => b.textContent === "拖动").click());
  const wheelBefore = await page.evaluate(() => ({ ...window.__precision }));
  await page.evaluate(() => { window.__wheelPrevented = null; document.addEventListener("wheel", event => setTimeout(() => { window.__wheelPrevented = event.defaultPrevented; }, 0), { once: true }); });
  await page.mouse.move(box.x + box.width / 2, box.y + box.height / 2);
  await page.mouse.wheel({ deltaY: 90 });
  await new Promise(resolve => setTimeout(resolve, 200));
  assert.equal(await page.evaluate(() => window.__precision.start), wheelBefore.start, "普通滚轮不应缩放波形");
  assert.equal(await page.evaluate(() => window.__precision.end), wheelBefore.end);
  assert.equal(await page.evaluate(() => window.__wheelPrevented), false, "普通滚轮应交给页面原生滚动");
  await page.$eval("#precision-fixture", node => { node.scrollTop = 0; });
  await page.keyboard.down("Control"); await page.mouse.wheel({ deltaY: -60 }); await page.keyboard.up("Control");
  await page.waitForFunction(width => window.__precision.end - window.__precision.start < width, {}, wheelBefore.end - wheelBefore.start);
  const panBox = await plot.boundingBox();
  const panBefore = await page.evaluate(() => ({ ...window.__precision }));
  await page.mouse.move(panBox.x + panBox.width / 2, panBox.y + panBox.height / 2);
  await page.mouse.down(); await page.mouse.move(panBox.x + panBox.width / 2 - 45, panBox.y + panBox.height / 2 + 10, { steps: 8 }); await page.mouse.up();
  await page.waitForFunction(start => window.__precision.start !== start, {}, panBefore.start);
  const nav = await page.$("#precision-fixture .wave-navigator-track"); const navBox = await nav.boundingBox();
  const navBefore = await page.evaluate(() => ({ ...window.__precision }));
  const navCenter = navBox.x + navBox.width * ((navBefore.start + navBefore.end) / 2 / 2048);
  await page.mouse.move(navCenter, navBox.y + navBox.height / 2); await page.mouse.down(); await page.mouse.move(navCenter - 25, navBox.y + navBox.height / 2, { steps: 8 }); await page.mouse.up();
  await page.waitForFunction(start => window.__precision.start !== start, {}, navBefore.start);
  assert.equal(await page.evaluate(() => window.__precision.end - window.__precision.start), navBefore.end - navBefore.start, "拖动缩略选框应保持窗口宽度");
  for (let i = 0; i < 12; i++) {
    await page.$eval("#precision-fixture .wave-tools", node => [...node.querySelectorAll("button")].find(b => b.textContent === "放大 ＋").click());
    await page.$eval("#precision-fixture .wave-tools", node => [...node.querySelectorAll("button")].find(b => b.textContent === "缩小 −").click());
  }
  assert.equal(await page.$eval("#precision-fixture canvas", node => node.dataset.rendererCreates), "1", "反复缩放不能重建渲染器");
  await page.$eval('#precision-fixture input[aria-label="导航窗口起点"]', input => { const setter = Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value").set; setter.call(input, 700); input.dispatchEvent(new Event("input", { bubbles: true })); input.dispatchEvent(new Event("change", { bubbles: true })); });
  await page.waitForFunction(() => window.__precision.start === 700);
  await page.$eval("#precision-fixture .wave-tools", node => [...node.querySelectorAll("button")].find(b => b.textContent === "仪器绘图区").click());
  await page.waitForSelector('#precision-fixture [data-surface="ink"]');
  await page.$eval("#precision-fixture .wave-tools", node => [...node.querySelectorAll("button")].find(b => b.textContent === "跟随背景").click());
  await page.waitForSelector('#precision-fixture [data-surface="glass"]');
  await page.screenshot({ path: path.join(evidence, "wave-glass.png") });
  await page.$eval('button[title="切换深浅主题"]', button => { if (button.getAttribute("aria-pressed") !== "true") button.click(); });
  await new Promise(resolve => setTimeout(resolve, 250));
  const darkControl = await page.$eval("#precision-fixture .wave-tools button", button => ({ body: document.body.className, color: getComputedStyle(button).color, disabled: button.disabled, opacity: getComputedStyle(button).opacity }));
  console.log("深色工具键检查", darkControl);
  assert.notEqual(darkControl.color, "rgb(37, 55, 75)", "深色工具键应使用浅色文字");
  await page.screenshot({ path: path.join(evidence, "wave-dark.png") });
  await page.setViewport({ width: 640, height: 850, deviceScaleFactor: 2 });
  await page.screenshot({ path: path.join(evidence, "wave-compact.png") });
  const contextTested = await page.$eval("#precision-fixture canvas", node => { const gl = node.getContext("webgl2"); const extension = gl?.getExtension("WEBGL_lose_context"); if (!extension) return false; extension.loseContext(); return true; });
  assert.ok(contextTested, "测试环境必须支持模拟上下文丢失");
  await page.waitForSelector("#precision-fixture .wave-svg-fallback");
  await page.setViewport({ width: 1440, height: 1000, deviceScaleFactor: 1 });
  await page.evaluate(() => document.querySelector("#precision-fixture").remove());
  await page.$eval('button[title="切换深浅主题"]', button => { if (button.getAttribute("aria-pressed") === "true") button.click(); });
  await page.click('[data-view="wave"]');
  await page.waitForSelector('tr[aria-label="分析波形 precision-fixture-2048"]');
  await page.click('tr[aria-label="分析波形 precision-fixture-2048"]');
  await page.waitForSelector('.wave-analysis-pane:not([hidden]) .precision-wave');
  await page.waitForSelector('.wave-analysis-pane:not([hidden]) canvas[data-rendered-points="2048"]');
  await page.waitForFunction(() => { const plot = document.querySelector('.wave-analysis-pane:not([hidden]) .wave-plot'); if (!plot) return false; const box = plot.getBoundingClientRect(); return box.top > 0 && box.bottom < innerHeight; });
  const bounds = await page.$eval('.wave-analysis-pane .wave-plot', node => { const r = node.getBoundingClientRect(); return { top: r.top, bottom: r.bottom }; });
  await page.screenshot({ path: path.join(evidence, "wave-integrated.png") });
  console.log("集成主图边界", bounds);
  assert.ok(bounds.top > 0 && bounds.bottom < 1000, "点击记录后主图应直接位于首屏");
  await page.$eval('.wave-analysis-heading', node => [...node.querySelectorAll('button')].find(b => b.textContent === '返回波形库').click());
  await page.click('tr[aria-label="分析波形 precision-fixture-20000"]');
  await page.waitForSelector('.wave-analysis-pane:not([hidden]) canvas[data-rendered-points="20000"]');
  const longBox = await (await page.$('.wave-analysis-pane .wave-plot')).boundingBox();
  await page.mouse.move(longBox.x + longBox.width * .51, longBox.y + longBox.height / 2);
  await page.waitForSelector('.wave-analysis-pane .scope-hover');
  const text = await page.$eval('.wave-analysis-pane .scope-hover', node => node.textContent);
  assert.ok(text.includes('X ·') && text.includes('Y ·') && text.includes('采样点 #'), '悬停应显示真实样点及双轴数值');
  await new Promise(resolve => setTimeout(resolve, 300));
  const readsBefore = waveReadRequests;
  await page.$eval('.wave-analysis-pane .wave-tools', node => [...node.querySelectorAll('button')].find(b => b.textContent === '卡尺 A').click());
  await page.mouse.move(longBox.x + longBox.width * .2, longBox.y + longBox.height / 2); await page.mouse.down();
  await page.mouse.move(longBox.x + longBox.width * .75, longBox.y + longBox.height / 2, { steps: 30 }); await page.mouse.up();
  await new Promise(resolve => setTimeout(resolve, 300));
  assert.equal(waveReadRequests, readsBefore, '已加载窗口内拖动卡尺不能反复读取后台');
  // 真实WavePage回归：不只测试孤立绘图组件，还验证缓存、加载状态与容器稳定性。
  await page.evaluate(() => {
    const region = document.querySelector('[data-region="wave.raw"]');
    window.__waveLoadingTransitions = 0;
    window.__waveCanvas = region.querySelector('canvas');
    window.__waveObserver = new MutationObserver(() => { if (region.dataset.state === 'loading') window.__waveLoadingTransitions++; });
    window.__waveObserver.observe(region, { attributes: true, attributeFilter: ['data-state'] });
  });
  const createsBefore = await page.$eval('.wave-analysis-pane canvas', node => node.dataset.rendererCreates);
  const heightBefore = await page.$eval('.wave-analysis-pane .wave-plot', node => node.getBoundingClientRect().height);
  const cachedReadsBefore = waveReadRequests;
  await page.$eval('.wave-analysis-pane .wave-tools', node => [...node.querySelectorAll('button')].find(b => b.textContent === '放大 ＋').click());
  await page.waitForFunction(() => Number(document.querySelector('.wave-analysis-pane .precision-wave')?.dataset.windowStart) > 0);
  await page.$eval('.wave-analysis-pane .wave-tools', node => [...node.querySelectorAll('button')].find(b => b.textContent === '拖动').click());
  const currentPlot = await (await page.$('.wave-analysis-pane .wave-plot')).boundingBox();
  const startBeforePan = await page.$eval('.wave-analysis-pane .precision-wave', node => node.dataset.windowStart);
  await page.mouse.move(currentPlot.x + currentPlot.width / 2, currentPlot.y + currentPlot.height / 2); await page.mouse.down(); await page.mouse.move(currentPlot.x + currentPlot.width / 2 - 40, currentPlot.y + currentPlot.height / 2, { steps: 12 }); await page.mouse.up();
  await page.waitForFunction(start => document.querySelector('.wave-analysis-pane .precision-wave')?.dataset.windowStart !== start, {}, startBeforePan);
  const actualRange = await page.$eval('.wave-analysis-pane .precision-wave', node => [Number(node.dataset.windowStart), Number(node.dataset.windowEnd)]);
  const actualNav = await (await page.$('.wave-analysis-pane .wave-navigator-track')).boundingBox();
  const center = actualNav.x + actualNav.width * ((actualRange[0] + actualRange[1]) / 2 / 20000);
  await page.mouse.move(center, actualNav.y + actualNav.height / 2); await page.mouse.down(); await page.mouse.move(center - 20, actualNav.y + actualNav.height / 2, { steps: 12 }); await page.mouse.up();
  await page.waitForFunction(start => Number(document.querySelector('.wave-analysis-pane .precision-wave')?.dataset.windowStart) !== start, {}, actualRange[0]);
  await new Promise(resolve => setTimeout(resolve, 250));
  if (waveReadRequests !== cachedReadsBefore) console.log("重复读取明细", waveReadUrls.slice(cachedReadsBefore));
  assert.equal(waveReadRequests, cachedReadsBefore, '缩放、拖动主图和缩略框的已加载子区间必须零补取');
  assert.equal(await page.evaluate(() => window.__waveLoadingTransitions), 0, '换窗不能进入整卡加载状态');
  assert.equal(await page.$eval('.wave-analysis-pane canvas', node => node.dataset.rendererCreates), createsBefore);
  assert.ok(await page.evaluate(() => window.__waveCanvas === document.querySelector('.wave-analysis-pane canvas')), '画布DOM不能被替换');
  assert.ok(Math.abs(await page.$eval('.wave-analysis-pane .wave-plot', node => node.getBoundingClientRect().height) - heightBefore) <= 1, '图表高度必须稳定');
  await page.evaluate(() => window.__waveObserver.disconnect());
  await page.click('[data-view="fault"]');
  await page.waitForSelector('.inspector .fault-wave-thumb svg');
  assert.equal(await page.$$eval('table[aria-label="故障记录"] .fault-wave-preview', nodes => nodes.length), 0, '列表中不显示波形预览');
  assert.equal(await page.$$eval('table[aria-label="故障记录"] th', nodes => nodes.length), 7, '列表移除波形列');
  assert.equal(await page.$$eval('.inspector .inspector-wave-card', nodes => nodes.length), 2, '右侧应展示两份关联录波');
  await page.screenshot({ path: path.join(evidence, 'fault-preview.png') });
  await page.$eval('.inspector button[aria-label="打开波形 precision-fixture-20000"]', button => button.click());
  await page.waitForFunction(() => document.querySelector('.wave-analysis-heading')?.textContent.includes('precision-fixture-20000'));
  await page.click('[data-view="fault"]');
  await page.waitForSelector('tr[aria-label="打开故障 preview-fault-1 的波形"]');
  await page.click('tr[aria-label="打开故障 preview-fault-1 的波形"] td:nth-child(3)');
  await page.waitForFunction(() => document.querySelector('.wave-analysis-heading')?.textContent.includes('precision-fixture-2048'));
  await page.click('[data-view="fault"]');
  await page.waitForSelector('tr[aria-label="打开故障 preview-fault-1 的波形"]');
  await page.$eval('tr[aria-label="打开故障 preview-fault-1 的波形"] .fault-record-select', button => button.click());
  assert.ok(await page.$('[data-view="fault"][aria-current="page"]'), '选择详情应保留故障页');
  await page.waitForSelector('.inspector-wave-link');
  await page.$$eval('.inspector-wave-link', buttons => buttons.find(button => button.textContent === 'precision-fixture-20000').click());
  await page.waitForFunction(() => document.querySelector('.wave-analysis-heading')?.textContent.includes('precision-fixture-20000'));
  await page.click('[data-view="fault"]');
  await page.waitForSelector('tr[aria-label="打开故障 preview-fault-empty 的波形"]');
  await page.click('tr[aria-label="打开故障 preview-fault-empty 的波形"] td:nth-child(3)');
  await page.waitForFunction(() => document.querySelector('.inspector .wave-empty')?.textContent.includes('没有关联录波'));
  assert.ok(await page.$('[data-view="fault"][aria-current="page"]'), '无录波不应错误跳转');
  assert.equal(await page.$$eval('.inspector .fault-wave-thumb svg', nodes => nodes.length), 0, '无录波不能显示上一条记录的波形');
  await page.$eval('tr[aria-label="打开故障 preview-fault-1 的波形"] .fault-record-select', button => button.click());
  await page.waitForSelector('.inspector .fault-wave-thumb svg');
  failExactWindow = true;
  await page.$eval('.inspector button[aria-label="打开波形 precision-fixture-2048"]', button => button.click());
  await page.waitForFunction(() => document.querySelector('[data-region="wave.raw"]')?.textContent.includes('样点存储暂不可用'), { timeout: 4000 });
  failExactWindow = false;
  await page.$eval('[data-region="wave.raw"]', node => [...node.querySelectorAll('button')].find(button => button.textContent === '重试').click());
  await page.waitForSelector('.wave-analysis-pane canvas[data-rendered-points="2048"]');
  await page.click('[data-view="fault"]');
  await page.waitForSelector('tr[aria-label="打开故障 preview-fault-outside-list 的波形"]');
  await page.click('tr[aria-label="打开故障 preview-fault-outside-list 的波形"] td:nth-child(3)');
  await page.waitForFunction(() => document.querySelector('[data-region="wave.raw"][data-state="error"]')?.textContent.includes('关联录波不存在或已清理'));
  failMetadata = false;
  await page.$eval('[data-region="wave.raw"]', node => [...node.querySelectorAll('button')].find(button => button.textContent === '重试录波信息').click());
  await page.waitForSelector('.wave-analysis-pane canvas[data-rendered-points="2048"]');
  assert.ok(await page.$eval('.wave-analysis-heading', node => node.textContent.includes('precision-fixture-outside-list')), '列表外录波重试后保持准确目标');
  await page.$eval('.wave-fine-controls', node => { node.open = true; });
  await page.$eval('.wave-fine-controls input[type="number"]', input => { const setter = Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value').set; setter.call(input, 999999); input.dispatchEvent(new Event('input', { bubbles: true })); input.dispatchEvent(new Event('change', { bubbles: true })); });
  await page.waitForFunction(() => document.querySelector('.wave-fine-controls input[type="number"]')?.value === '0' && document.querySelector('.wave-analysis-pane .precision-wave')?.dataset.windowStart === '0');
  await page.click('[data-view="home"]');
  await page.waitForSelector('.glass-wave-sculpture');
  await new Promise(r => setTimeout(r, 300));
  await page.screenshot({ path: path.join(evidence, "home-modules.png") });
  assert.equal(errors.length, 0, errors.join("\n"));
  await writeFile(path.join(evidence, "result.json"), JSON.stringify({ passed: true, canvas, bounds, checked: ["高分屏渲染", "普通滚轮保留原生滚动", "Ctrl滚轮缩放", "左键主图平移", "左键缩略框平移且宽度不变", "24次缩放复用一个渲染器", "WebGL上下文丢失兼容回退", "已加载窗口内30步卡尺拖动不新增样点/窗口读取", "真实WavePage缩放、主图及缩略框移动零补取", "整卡loading状态零切换、画布DOM不替换且高度稳定", "卡尺点击与键盘逐点", "全局导航区间改变", "主题与窄屏截图", "真实页面点击记录后主图首屏可见（隔离 API 样例）", "20000个点实际绘图缓冲与悬停双轴值"], errors }, null, 2));
  console.log("浏览器验收通过：高分屏、缩放、卡尺、逐点键盘、双主题与窄屏截图");
} finally { await browser?.close(); server.kill(); }
