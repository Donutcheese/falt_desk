// 页面巡检（Qt 迁移 parity 的证据脚本）：起一个隔离 API 实例托管 dist，用无头浏览器
// 逐页点开左侧导航，记录每页的标题、页签与各 data-region 的 data-state 取值，
// 任何区域落在 error / denied 就判这一页不通过。
//
// 用法：
//   npm run build                # 先用当前源码产出 dist，巡检的是构建产物
//   npm run test:pages           # 默认 1680×1000，报告写到 database_gui/.runtime/evidence/pages-<时间戳>
//   node scripts/audit-pages.mjs --shots            # 额外每页存一张 PNG
//   node scripts/audit-pages.mjs --api-base http://127.0.0.1:18443 --no-spawn
//                                                   # 对已在跑的实例巡检（只读，不写任何业务数据）
import { createRequire } from "node:module";
import { spawn } from "node:child_process";
import { access, mkdir, readFile, writeFile } from "node:fs/promises";
import path from "node:path";
import { fileURLToPath } from "node:url";

const web = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
const database = path.resolve(web, "..");
const argv = process.argv.slice(2);
const flag = (name) => argv.includes(`--${name}`);
const option = (name, fallback) => {
  const index = argv.indexOf(`--${name}`);
  return index >= 0 && argv[index + 1] ? argv[index + 1] : fallback;
};

const shots = flag("shots");
const spawnOwn = !flag("no-spawn");
const port = Number(option("port", "18452"));
const apiBase = option("api-base", `http://127.0.0.1:${port}`);
const out = path.resolve(option("out", path.join(database, ".runtime/evidence", `pages-${Date.now()}`)));
const dist = path.join(web, "dist");
const instance = path.join(out, "instance");

const require = createRequire(path.join(database, "tests/visual/package.json"));
const puppeteer = require("puppeteer-core");

function browserPath() {
  const candidates = [
    process.env.CHROME_PATH,
    "C:\\Program Files\\Google\\Chrome\\Application\\chrome.exe",
    "C:\\Program Files (x86)\\Microsoft\\Edge\\Application\\msedge.exe",
  ].filter(Boolean);
  return candidates[0];
}

async function exists(target) {
  try {
    await access(target);
    return true;
  } catch {
    return false;
  }
}

// 页面清单以 src/app/nav.ts 为准，避免脚本里另抄一份标签导致漂移。
async function navLabels() {
  const source = await readFile(path.join(web, "src/app/nav.ts"), "utf8");
  const labels = [...source.matchAll(/label:\s*"([^"]+)"/g)].map((match) => match[1]);
  if (labels.length < 5) throw new Error(`没能从 src/app/nav.ts 读到导航标签（读到 ${labels.length} 个）`);
  return labels;
}

async function waitFor(url) {
  for (let attempt = 0; attempt < 100; attempt++) {
    try {
      if ((await fetch(url)).ok) return;
    } catch {}
    await new Promise((resolve) => setTimeout(resolve, 200));
  }
  throw new Error(`服务未就绪：${url}`);
}

const SNAPSHOT = `(() => {
  const states = [...document.querySelectorAll("[data-state]")].map((node) => ({
    region: node.getAttribute("data-region") ?? "",
    state: node.getAttribute("data-state") ?? "",
  }));
  const tabs = [...document.querySelectorAll(".page-tabs button")].map((node) => node.textContent.trim());
  const heading = document.querySelector("h1")?.textContent?.trim() ?? "";
  const tabsActive = document.querySelector(".page-tabs button[aria-selected='true']")?.textContent?.trim() ?? "";
  return { heading, tabs, tabsActive, states };
})()`;

async function settle(page) {
  // 每页等到「至少一个区域有了最终状态」，最多 15 秒；loading 视为未就绪。
  for (let attempt = 0; attempt < 60; attempt++) {
    const snapshot = await page.evaluate(SNAPSHOT);
    const pending = snapshot.states.some((item) => item.state === "loading" || item.state === "");
    if (snapshot.states.length > 0 && !pending) return snapshot;
    await new Promise((resolve) => setTimeout(resolve, 250));
  }
  return page.evaluate(SNAPSHOT);
}

let api = null;
let browser;
let failures = 0;
try {
  if (!(await exists(path.join(dist, "index.html")))) throw new Error("dist 不存在，先跑一次 npm run build");
  await mkdir(instance, { recursive: true });
  await mkdir(path.join(out, "shots"), { recursive: true });
  if (spawnOwn) {
    // 隔离实例：临时库 + 本仓 dist，定时任务全关，避免巡检时自己造数据。
    const executable = (await exists(path.join(database, "rust_backend/target/debug/fault-platform-api.exe")))
      ? path.join(database, "rust_backend/target/debug/fault-platform-api.exe")
      : path.join(database, "rust_backend/target/release/fault-platform-api.exe");
    const env = {
      ...process.env,
      FAULT_PLATFORM_API_HOST: "127.0.0.1",
      FAULT_PLATFORM_API_PORT: String(port),
      FAULT_PLATFORM_DB: path.join(instance, "platform.db"),
      FAULT_PLATFORM_WEB_DIR: dist,
      FAULT_PLATFORM_ARCHIVE_INTERVAL_SECONDS: "0",
      FAULT_PLATFORM_PAIRING_SWEEP_SECONDS: "0",
      FAULT_PLATFORM_ALARM_PENDING_SWEEP_SECONDS: "0",
      FAULT_PLATFORM_PUSH_INTERVAL_SECONDS: "0",
    };
    delete env.DATABASE_URL;
    api = spawn(executable, [], { cwd: database, windowsHide: true, stdio: "ignore", env });
  }
  await waitFor(`${apiBase}/api/v1/health`);

  browser = await puppeteer.launch({
    executablePath: browserPath(),
    headless: true,
    args: ["--disable-extensions", "--no-first-run", "--no-default-browser-check"],
  });
  const page = await browser.newPage();
  await page.setViewport({ width: 1680, height: 1000 });
  const consoleErrors = [];
  page.on("pageerror", (error) => consoleErrors.push(String(error.message).slice(0, 200)));

  await page.goto(`${apiBase}/`, { waitUntil: "networkidle2", timeout: 60000 });
  await page.evaluate(() => {
    localStorage.setItem(
      "grok-ui.ui-prefs",
      JSON.stringify({ dark: false, motion: false, firstRunDone: true, motionMode: "transition", alarmSound: false }),
    );
  });
  await page.reload({ waitUntil: "networkidle2", timeout: 60000 });

  // 登录门：先切到用户管理页拿到表单，再用原生 setter 填值（React 受控输入）。
  await page.evaluate(() => {
    const trigger = [...document.querySelectorAll("button")].find((node) => node.textContent.trim() === "用户管理");
    trigger?.click();
  });
  await new Promise((resolve) => setTimeout(resolve, 1200));
  const submitted = await page.evaluate(() => {
    const user = document.querySelector('input[autocomplete="username"]');
    const password = document.querySelector('input[type="password"]');
    if (!user || !password) return false;
    const setValue = (element, value) => {
      const descriptor = Object.getOwnPropertyDescriptor(window.HTMLInputElement.prototype, "value").set;
      descriptor.call(element, value);
      element.dispatchEvent(new Event("input", { bubbles: true }));
    };
    setValue(user, "admin");
    setValue(password, "nari");
    const button = [...document.querySelectorAll("button")].find(
      (node) => node.textContent.trim() === "登录" && node.type === "submit",
    );
    button?.click();
    return Boolean(button);
  });
  if (!submitted) throw new Error("登录表单没找到，页面结构可能变了");
  await new Promise((resolve) => setTimeout(resolve, 3000));

  const rows = [];
  for (const label of await navLabels()) {
    const clicked = await page.evaluate((text) => {
      const button = [...document.querySelectorAll("#navigation button")].find(
        (node) => node.textContent.replace(/\s+/g, "") === text.replace(/\s+/g, ""),
      );
      button?.click();
      return Boolean(button);
    }, label);
    if (!clicked) {
      rows.push({ page: label, heading: "", tabs: [], states: [], bad: ["导航按钮点不到"], ok: false });
      failures += 1;
      continue;
    }
    const snapshot = await settle(page);
    const bad = snapshot.states
      .filter((item) => item.state === "error" || item.state === "denied")
      .map((item) => `${item.region || "(无名)"}=${item.state}`);
    const ok = bad.length === 0;
    if (!ok) failures += 1;
    rows.push({ page: label, heading: snapshot.heading, tabs: snapshot.tabs, states: snapshot.states, bad, ok });
    if (shots) {
      const safe = label.replace(/[\\/:*?"<>|]/g, "_");
      await page.screenshot({ path: path.join(out, "shots", `${String(rows.length).padStart(2, "0")}-${safe}.png`) });
    }
  }

  const lines = [
    `# 页面巡检报告（${new Date().toISOString()}）`,
    "",
    `- 实例：${apiBase}（${spawnOwn ? "脚本自起" : "复用外部实例"}）`,
    `- 前端产物：${path.relative(database, dist)}`,
    `- 页面数：${rows.length}，通过 ${rows.length - failures}，不通过 ${failures}`,
    "",
    "| 页面 | 标题 | 页签 | 区域状态 | 结论 |",
    "| --- | --- | --- | --- | --- |",
  ];
  for (const row of rows) {
    const states = row.states.map((item) => `${item.region || "(无名)"}:${item.state}`).join("、");
    lines.push(
      `| ${row.page} | ${row.heading || "—"} | ${row.tabs.join("/") || "—"} | ${states || "—"} | ${row.ok ? "✅" : `❌ ${row.bad.join("；")}`} |`,
    );
  }
  if (consoleErrors.length > 0) {
    lines.push("", "## 页面脚本报错", "", ...consoleErrors.map((text) => `- ${text}`));
  }
  const report = lines.join("\n");
  await writeFile(path.join(out, "report.md"), `${report}\n`, "utf8");
  await writeFile(path.join(out, "report.json"), JSON.stringify({ apiBase, rows, consoleErrors }, null, 2), "utf8");
  console.log(report);
  console.log(`\n报告目录：${out}`);
  if (consoleErrors.length > 0) failures += 1;
} finally {
  await browser?.close().catch(() => {});
  api?.kill();
}

if (failures > 0) {
  console.error(`巡检未通过：${failures} 项`);
  process.exitCode = 1;
} else {
  console.log("巡检通过：所有页面都没有 error / denied 区域");
}
