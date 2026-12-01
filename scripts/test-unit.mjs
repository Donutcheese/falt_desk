// 递归收集新增的 API、状态和页面单元测试，避免手工清单漏测。
import { readdirSync } from "node:fs";
import { join } from "node:path";
import { spawnSync } from "node:child_process";

function collect(directory) {
  return readdirSync(directory, { withFileTypes: true }).flatMap((entry) => {
    const path = join(directory, entry.name);
    return entry.isDirectory() ? collect(path) : path.endsWith(".test.ts") ? [path] : [];
  });
}

const result = spawnSync(process.execPath, [
  "--experimental-strip-types", "--test", "--test-timeout=120000", ...collect("src").sort(),
], { stdio: "inherit" });
if (result.error) console.error(result.error.message);
process.exit(result.status ?? 1);
