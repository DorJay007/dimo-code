import { spawnSync } from 'node:child_process';
import { fileURLToPath } from 'node:url';
import { performance } from 'node:perf_hooks';
import { FullScreenFrame } from '../src/ui/screen.js';
import { buildViewportLines } from '../src/ui/transcript.js';

const bin = fileURLToPath(new URL('../bin/dimo-code.js', import.meta.url));
function sample(run, count = 20) {
  run(); // warm-up; each CLI launch still gets a fresh Node process
  const times = Array.from({ length: count }, () => {
    const start = performance.now();
    run();
    return performance.now() - start;
  }).sort((a, b) => a - b);
  const percentile = p => Number(times[Math.ceil(count * p) - 1].toFixed(3));
  return { count, p50Ms: percentile(.5), p95Ms: percentile(.95) };
}

const version = sample(() => {
  const child = spawnSync(process.execPath, [bin, '--version'], { timeout: 10000 });
  if (child.status !== 0) throw child.error ?? new Error(child.stderr.toString());
});
const history = Array.from({ length: 1000 }, (_, i) => i % 2
  ? { kind: 'assistant', markdown: `已检查 **模块 ${i}**，请运行 \`npm test\`。` }
  : { kind: 'user', text: `请分析模块 ${i} 的性能。` });
const tail = { kind: 'assistant', markdown: '进度' };
history.push(tail);
const layout = sample(() => {
  tail.markdown += '.';
  buildViewportLines(history, { width: 100 });
});
let bytes = 0;
const frame = new FullScreenFrame({ write: text => { bytes += Buffer.byteLength(text); } });
const rows = Array.from({ length: 30 }, (_, i) => `row ${i} ${'x'.repeat(80)}`);
frame.paint(rows);
bytes = 0;
for (let i = 0; i < 100; i++) {
  rows[28] = `进度 ${i}`;
  frame.paint(rows, { row: 28, col: 9 });
}
console.log(JSON.stringify({ node: process.version, platform: process.platform,
  arch: process.arch, version, layout, bytesFor100Updates: bytes }, null, 2));