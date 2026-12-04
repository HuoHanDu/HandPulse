// 把采集组件作为 Tauri sidecar 打包。
//
// 为什么需要：Tauri 的 externalBin 要求文件名为 `<name>-<target-triple>.exe`，
// 而 `cargo build` 产物是 `handpulse-capture-helper.exe`。这个脚本负责：
//   1. `cargo build --release -p handpulse-capture-helper`
//   2. 复制到 `src-tauri/binaries/handpulse-capture-helper-<triple>.exe`
//
// 运行：`npm run build:helper`（`tauri build` 的 beforeBuildCommand 会自动调用）。

import { execFileSync } from 'node:child_process';
import fs from 'node:fs';
import path from 'node:path';

const repoRoot = path.resolve(import.meta.dirname, '..');
const appDir = path.join(repoRoot, 'app');

function hostTriple() {
  const out = execFileSync('rustc', ['-vV'], { encoding: 'utf8' });
  const match = out.match(/^host:\s*(\S+)$/m);
  if (!match) throw new Error('无法从 rustc -vV 解析 host triple');
  return match[1];
}

const triple = process.env.CARGO_BUILD_TARGET || hostTriple();
const cargoArgs = ['build', '--release', '-p', 'handpulse-capture-helper'];
if (process.env.CARGO_BUILD_TARGET) {
  cargoArgs.push('--target', process.env.CARGO_BUILD_TARGET);
}

console.log(`[sidecar] cargo ${cargoArgs.join(' ')}`);
execFileSync('cargo', cargoArgs, { cwd: appDir, stdio: 'inherit' });

const exe = process.platform === 'win32' ? '.exe' : '';
const src = process.env.CARGO_BUILD_TARGET
  ? path.join(appDir, 'target', process.env.CARGO_BUILD_TARGET, 'release', `handpulse-capture-helper${exe}`)
  : path.join(appDir, 'target', 'release', `handpulse-capture-helper${exe}`);

if (!fs.existsSync(src)) {
  throw new Error(`找不到采集组件产物：${src}`);
}

const outDir = path.join(appDir, 'src-tauri', 'binaries');
fs.mkdirSync(outDir, { recursive: true });
const dest = path.join(outDir, `handpulse-capture-helper-${triple}${exe}`);
fs.copyFileSync(src, dest);

const sizeMb = (fs.statSync(dest).size / 1024 / 1024).toFixed(1);
console.log(`[sidecar] -> ${path.relative(appDir, dest)} (${sizeMb} MB)`);
