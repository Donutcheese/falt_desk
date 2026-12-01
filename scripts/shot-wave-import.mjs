/**
 * 验证「导入录波 → 本地解码直接出图」：
 * 1. 打开波形数据页的「导入录波」；
 * 2. 往 file input 塞一个真实 `.all`；
 * 3. 断言出现波形 canvas 与「本地解码完成」提示，并截图。
 *
 * 用法：node scripts/shot-wave-import.mjs <file.all>
 */
import { createRequire } from 'node:module';
import { mkdirSync } from 'node:fs';
import path from 'node:path';

const require = createRequire(path.resolve('..', 'tests', 'visual', 'package.json'));
const puppeteer = require('puppeteer-core');

const chrome = process.env.CHROME_PATH
  || path.join(process.env.LOCALAPPDATA || '', 'Google', 'Chrome', 'Application', 'chrome.exe');
const appUrl = process.env.WAVE_URL || 'http://localhost:18775/';
const file = process.argv[2];
const out = path.resolve('..', '.runtime', 'evidence', 'wave-import');
mkdirSync(out, { recursive: true });
if (!file) {
  console.error('用法: node scripts/shot-wave-import.mjs <file.all>');
  process.exit(2);
}

const browser = await puppeteer.launch({
  executablePath: chrome,
  headless: true,
  args: ['--use-angle=swiftshader', '--enable-unsafe-swiftshader', '--window-size=1600,1000'],
  defaultViewport: { width: 1600, height: 1000 },
});
const page = await browser.newPage();
const wait = (ms) => new Promise((resolve) => setTimeout(resolve, ms));
const clickText = (text) => page.evaluate((needle) => {
  const nodes = [...document.querySelectorAll('button, a, [role=button], .tab, li')];
  const hit = nodes.find((node) => (node.textContent || '').replace(/\s+/g, '').includes(needle));
  if (!hit) return false;
  hit.click();
  return true;
}, text);

try {
  await page.goto(appUrl, { waitUntil: 'networkidle2', timeout: 90000 });
  // 首次打开会先播启动片（约 10s），主界面在片子结束后才挂载，所以这里等导航出现再操作。
  await page.waitForFunction(() => document.body.innerText.includes('波形数据'), { timeout: 45000 });
  await wait(1200);
  // 关闭首屏说明弹层
  for (const label of ['已了解，不再自动弹出', '已了解', '关闭', '知道了']) {
    if (await clickText(label)) break;
  }
  await wait(600);
  await clickText('波形数据');
  await wait(2200);
  await clickText('导入录波');
  await page.waitForSelector('input[type=file]', { timeout: 20000 });
  await wait(800);

  const input = await page.$('input[type=file]');
  if (!input) throw new Error('页面上找不到 file input');
  await input.uploadFile(file);
  await wait(3500);

  const probe = await page.evaluate(() => {
    const canvases = [...document.querySelectorAll('canvas')].map((node) => ({
      w: node.clientWidth,
      h: node.clientHeight,
      hasPixels: node.width > 0 && node.height > 0,
    }));
    const text = document.body.innerText.replace(/\s+/g, ' ');
    return {
      canvases,
      localDecoded: text.includes('本地解码完成'),
      notUploaded: text.includes('未上传、未入库'),
      heading: text.includes('波形工作台'),
    };
  });
  await page.screenshot({ path: path.join(out, 'wave-import-local.png') });
  console.log(JSON.stringify(probe));
} finally {
  await browser.close();
}
