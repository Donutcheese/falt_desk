/**
 * 交叉验证：浏览器端 `allDecoder.ts` 与离线 Python 解码器读同一个 `.all` 是否一致。
 *
 * 用法：node scripts/verify-all-decode.mjs <path/to/file.all>
 */
import { readFileSync } from 'node:fs';
import { decodeAll, allSummaryText } from '../src/features/wave/allDecoder.ts';

const file = process.argv[2];
if (!file) {
  console.error('用法: node scripts/verify-all-decode.mjs <file.all>');
  process.exit(2);
}

const bytes = readFileSync(file);
const decoded = decodeAll(bytes, file);
const head = decoded.interleaved.slice(0, 9);
const tail = decoded.interleaved.slice(-9);
console.log(
  JSON.stringify(
    {
      summary: allSummaryText(decoded),
      timestamp: decoded.timestamp,
      sampleCount: decoded.sampleCount,
      paddedCount: decoded.paddedCount,
      mode: decoded.mode,
      sampleRateHz: decoded.sampleRateHz,
      head,
      tail,
      header: decoded.headerText.slice(0, 120),
    },
    null,
    2,
  ),
);
