// 量沙盘在 workspace 模块内的 inset：检测图例/画布是否越出模块边界。
import path from "node:path";
import { fileURLToPath } from "node:url";
import { createRequire } from "node:module";

const here = path.dirname(fileURLToPath(import.meta.url));
const databaseRoot = path.resolve(here, "..", "..");
const requireFromVisual = createRequire(path.join(databaseRoot, "tests/visual/package.json"));
const puppeteer = requireFromVisual("puppeteer-core");

const appUrl = process.env.NINGXIA_URL ?? "http://localhost:18763/";
const chromePath =
  process.env.CHROME_PATH ??
  path.join(process.env.LOCALAPPDATA ?? "", "Google/Chrome/Application/chrome.exe");

const sizes = [[1600, 1000]];

const browser = await puppeteer.launch({
  executablePath: chromePath,
  headless: "new",
  args: [
    "--no-sandbox",
    "--use-angle=swiftshader",
    "--enable-unsafe-swiftshader",
    "--disable-gpu-sandbox",
    "--hide-scrollbars",
  ],
});

try {
  for (const [width, height] of sizes) {
    const page = await browser.newPage();
    await page.setViewport({ width, height, deviceScaleFactor: 1 });
    await page.goto(appUrl, { waitUntil: "networkidle2", timeout: 120000 });
    await page
      .waitForFunction(
        () => {
          const probe = window.__ningxiaMapProbe?.();
          return probe && probe.triangles > 1000;
        },
        { timeout: 120000, polling: 500 },
      )
      .catch(() => {});
    await new Promise((resolve) => setTimeout(resolve, 1500));

    const measured = await page.evaluate(() => {
      const rect = (el) => {
        if (!el) return null;
        const r = el.getBoundingClientRect();
        return {
          left: Math.round(r.left * 10) / 10,
          top: Math.round(r.top * 10) / 10,
          right: Math.round(r.right * 10) / 10,
          bottom: Math.round(r.bottom * 10) / 10,
          width: Math.round(r.width * 10) / 10,
          height: Math.round(r.height * 10) / 10,
        };
      };
      const workspace = document.querySelector("section.workspace");
      const content = document.querySelector("#content");
      const root = document.querySelector(".home-map-root");
      const stage = document.querySelector(".nx-stage");
      const canvas = document.querySelector(".nx-canvas");
      const controls = document.querySelector(".nx-controls");
      const legend = document.querySelector(".nx-legend");
      const overflow = (el) =>
        el
          ? {
              scrollWidth: el.scrollWidth,
              clientWidth: el.clientWidth,
              scrollHeight: el.scrollHeight,
              clientHeight: el.clientHeight,
              clippedX: el.scrollWidth > el.clientWidth + 1,
              clippedY: el.scrollHeight > el.clientHeight + 1,
            }
          : null;
      return {
        probe: (() => {
          const p = window.__ningxiaMapProbe?.();
          if (!p) return null;
          return {
            phase: p.phase,
            camera: p.camera,
            box: p.box,
            yaw: p.yaw,
            pan: p.pan,
            pitchOffset: p.pitchOffset,
            elapsed: p.elapsed,
            animating: p.animating,
            triangles: p.triangles,
          };
        })(),
        workspace: rect(workspace),
        canvasSize: canvas ? { clientWidth: canvas.clientWidth, clientHeight: canvas.clientHeight, width: canvas.width, height: canvas.height } : null,
        canvasStyle: canvas
          ? {
              maskImage: getComputedStyle(canvas).maskImage?.slice(0, 120),
              maskComposite: getComputedStyle(canvas).maskComposite,
              webkitMaskComposite: getComputedStyle(canvas).webkitMaskComposite,
              opacity: getComputedStyle(canvas).opacity,
              visibility: getComputedStyle(canvas).visibility,
            }
          : null,
        content: rect(content),
        root: rect(root),
        stage: rect(stage),
        canvas: rect(canvas),
        controls: rect(controls),
        legend: rect(legend),
        controlsOverflow: overflow(controls),
        controlsChildren: controls
          ? [...controls.children].map((el) => ({ cls: el.className, ...rect(el) }))
          : [],
      };
    });

    const ws = measured.workspace;
    const ctl = measured.controls;
    const canvas = measured.canvas;
    const violations = [];
    if (ws && ctl) {
      if (ctl.bottom > ws.bottom + 0.5) violations.push(`controls 下缘超出 workspace ${(ctl.bottom - ws.bottom).toFixed(1)}px`);
      if (ctl.left < ws.left - 0.5) violations.push(`controls 左缘越出 workspace ${(ws.left - ctl.left).toFixed(1)}px`);
      if (ctl.right > ws.right + 0.5) violations.push(`controls 右缘越出 workspace ${(ctl.right - ws.right).toFixed(1)}px`);
    }
    if (ws && canvas) {
      if (canvas.bottom > ws.bottom + 0.5) violations.push(`canvas 下缘超出 workspace ${(canvas.bottom - ws.bottom).toFixed(1)}px`);
    }
    if (measured.controlsOverflow?.clippedY) violations.push("controls 内容纵向被裁切");
    if (measured.controlsOverflow?.clippedX) violations.push("controls 内容横向被裁切");

    console.log(
      JSON.stringify(
        { size: `${width}x${height}`, violations, probe: measured.probe, workspace: ws, canvasRect: measured.canvas, canvasSize: measured.canvasSize, canvasStyle: measured.canvasStyle, stage: measured.stage, controls: ctl, legend: measured.legend, overflow: measured.controlsOverflow },
        null,
        1,
      ),
    );
    await page.close();
  }
} finally {
  await browser.close().catch(() => {});
}
