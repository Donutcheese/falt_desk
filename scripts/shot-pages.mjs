/**
 * 通用页面截图：按导航文本进页、等稳定后截图。
 *
 * 用法：node scripts/shot-pages.mjs [页面名...]
 * 页面名支持：home / result / import / fault / device
 */
import { createRequire } from 'node:module';
import { mkdirSync } from 'node:fs';
import path from 'node:path';

const require = createRequire(path.resolve('..', 'tests', 'visual', 'package.json'));
const puppeteer = require('puppeteer-core');

const chrome = process.env.CHROME_PATH
  || path.join(process.env.LOCALAPPDATA || '', 'Google', 'Chrome', 'Application', 'chrome.exe');
const appUrl = process.env.SHOT_URL || 'http://localhost:18775/';
const out = path.resolve('..', '.runtime', 'evidence', 'ui-cool');
mkdirSync(out, { recursive: true });

const PAGES = {
  home: { nav: null, file: '10-home-light.png' },
  result: { nav: '测距结果', file: '11-result-light.png' },
  import: { nav: '波形数据', tab: '导入录波', file: '12-import-light.png' },
  fault: { nav: '故障记录', file: '13-fault-light.png' },
  device: { nav: '设备配置', file: '14-device-light.png' },
  wave: { nav: '波形数据', file: '15-wave-light.png' },
};

const targets = process.argv.slice(2).length > 0 ? process.argv.slice(2) : ['home', 'result', 'import'];

const browser = await puppeteer.launch({
  executablePath: chrome,
  headless: true,
  args: ['--use-angle=swiftshader', '--enable-unsafe-swiftshader', '--window-size=1600,1000'],
  defaultViewport: { width: 1600, height: 1000 },
});
const page = await browser.newPage();
const wait = (ms) => new Promise((resolve) => setTimeout(resolve, ms));
const clickText = (text) => page.evaluate((needle) => {
  const nodes = [...document.querySelectorAll('button, a, [role=button], .nav-item, .tab, li')];
  const hit = nodes.find((node) => (node.textContent || '').replace(/\s+/g, '').trim() === needle)
    || nodes.find((node) => (node.textContent || '').replace(/\s+/g, '').includes(needle));
  if (!hit) return false;
  hit.click();
  return true;
}, text);

try {
  await page.goto(appUrl, { waitUntil: 'networkidle2', timeout: 90000 });
  await page.waitForFunction(() => document.body.innerText.includes('运行总览'), { timeout: 45000 });
  await wait(1200);
  for (const label of ['已了解，不再自动弹出', '已了解', '关闭', '知道了']) {
    if (await clickText(label)) break;
  }
  await wait(600);

  for (const name of targets) {
    const spec = PAGES[name];
    if (!spec) {
      console.warn(`未知页面: ${name}`);
      continue;
    }
    if (spec.nav) {
      await clickText(spec.nav);
      await wait(2400);
    }
    if (spec.tab) {
      await clickText(spec.tab);
      await wait(2000);
    }
    await wait(900);
    await page.screenshot({ path: path.join(out, spec.file) });
    console.log(`shot ${name} -> ${spec.file}`);
  }
} finally {
  await browser.close();
}
