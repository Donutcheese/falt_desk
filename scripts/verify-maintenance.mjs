// 隔离 SQLite 与本机 API 的真实浏览器流程，不操作安装实例的数据。
import { createRequire } from "node:module";
import { spawn } from "node:child_process";
import { readFile, mkdir, writeFile, stat } from "node:fs/promises";
import path from "node:path";
import { fileURLToPath } from "node:url";

const web=path.resolve(path.dirname(fileURLToPath(import.meta.url)),"..");
const database=path.resolve(web,"..");
const evidence=path.join(database,".runtime/evidence/codex-20261018");
const instance=path.join(evidence,`maintenance-${Date.now()}`);
await mkdir(instance,{recursive:true});
const require=createRequire(path.join(database,"tests/visual/package.json"));
const puppeteer=require("puppeteer-core");
const executable=path.join(database,"rust_backend/target/debug",process.platform==="win32"?"fault-platform-api.exe":"fault-platform-api");
const environment={...process.env,FAULT_PLATFORM_DB:path.join(instance,"source.sqlite"),FAULT_PLATFORM_API_PORT:"18445"};
delete environment.DATABASE_URL;delete environment.FAULT_PLATFORM_DATABASE_URL_FILE;
const api=spawn(executable,[],{cwd:database,env:environment,windowsHide:true,stdio:"ignore"});
const vite=spawn(process.execPath,[path.join(web,"node_modules/vite/bin/vite.js"),"--host","127.0.0.1","--port","18764","--strictPort"],{
  cwd:web,env:{...process.env,VITE_API_BASE:"http://127.0.0.1:18445"},windowsHide:true,stdio:"ignore",
});
let browser;
let page;
const responses=[];
async function ready(url) {
  for(let i=0;i<100;i++) {try{if((await fetch(url)).ok)return;}catch{} await new Promise(resolve=>setTimeout(resolve,100));}
  throw new Error(`服务未就绪：${url}`);
}
try {
  await ready("http://127.0.0.1:18445/api/v1/health");await ready("http://127.0.0.1:18764/");
  browser=await puppeteer.launch({executablePath:process.env.CHROME_PATH || "C:\\Program Files\\Google\\Chrome\\Application\\chrome.exe",headless:true});
  page=await browser.newPage();await page.setViewport({width:1440,height:900});
  const errors=[];page.on("pageerror",error=>errors.push(error.message));
  page.on("response",response=>{const pathname=new URL(response.url()).pathname;if(pathname.startsWith("/api/") && responses.length<100)responses.push({path:pathname,status:response.status()});});
  await page.goto("http://127.0.0.1:18764/",{waitUntil:"domcontentloaded"});
  await page.waitForSelector('button[data-view="user"]');
  await page.evaluate(()=>[...document.querySelectorAll("button")].find(button=>button.textContent==="前往登录")?.click());
  await page.click('button[data-view="user"]');
  const source=await readFile(path.join(database,"rust_backend/crates/api/src/default_admin.rs"),"utf8");
  const password=source.match(/DEFAULT_ADMIN_PASSWORD\s*:\s*&str\s*=\s*"([^"]+)"/)[1];
  await page.waitForSelector('input[autocomplete="username"]');
  await page.type('input[autocomplete="username"]',"admin");
  await page.type('input[autocomplete="current-password"]',password);
  await page.evaluate(()=>[...document.querySelectorAll("button")].find(button=>button.textContent==="登录")?.click());
  await page.waitForFunction(()=>document.querySelector("header")?.textContent.includes("admin"));
  await page.click('button[data-view="user"]');
  await page.evaluate(()=>[...document.querySelectorAll("button")].find(button=>button.textContent==="备份与迁移")?.click());
  await page.waitForSelector('[data-region="user.backup"]');
  await page.evaluate(()=>[...document.querySelectorAll("button")].find(button=>button.textContent==="创建数据库备份")?.click());
  await page.waitForFunction(()=>document.querySelector('[data-region="user.backup"]')?.textContent.includes("digest"),{timeout:15000});
  await page.evaluate(()=>[...document.querySelectorAll("button")].find(button=>button.textContent==="预览迁移")?.click());
  await page.waitForFunction(()=>document.querySelector('[data-region="user.migration"]')?.textContent.includes("结构版本"));
  const select='[data-region="user.migration"] select';
  await page.waitForFunction(selector=>document.querySelector(selector)?.options.length>1,{},select);
  const backup=await page.$eval(select,element=>element.options[1].value);await page.select(select,backup);
  await page.type('[placeholder="例如 migration.sqlite"]',"ui-migrated.sqlite");
  const inputs=await page.$$('[data-region="user.migration"] input');
  await inputs[1].type("确认执行旧表迁移");
  await page.evaluate(()=>[...document.querySelectorAll("button")].find(button=>button.textContent==="执行迁移")?.click());
  await page.waitForFunction(()=>document.querySelector('[data-region="user.migration"] [role="status"]')?.textContent.includes("succeeded"),{timeout:15000});
  if(!(await stat(path.join(instance,"ui-migrated.sqlite"))).isFile())throw new Error("未生成实际迁移数据库");
  if(errors.length)throw new Error(errors.join("; "));
  await page.screenshot({path:path.join(evidence,"maintenance-smoke.png"),fullPage:false});
  const result={status:"pass",flow:"登录→V2备份任务→预览→幂等迁移任务→实际隔离SQLite",page:await page.title(),source:instance,backup_id:backup,runtime_errors:errors};
  await writeFile(path.join(evidence,"maintenance-smoke.json"),JSON.stringify(result,null,2));
  console.log("隔离维护流程完成：真实备份与迁移任务成功，SQLite 已生成，浏览器无运行时错误。");
} catch(error) {
  if(page) {
    await page.screenshot({path:path.join(evidence,"maintenance-failure.png"),fullPage:false});
    await writeFile(path.join(evidence,"maintenance-failure.txt"),await page.$eval("body",element=>element.innerText));
  }
  console.log(JSON.stringify(responses));
  throw error;
} finally {
  await browser?.close();api.kill();vite.kill();
}
