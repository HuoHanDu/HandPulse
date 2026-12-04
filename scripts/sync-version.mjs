import fs from 'node:fs';
import path from 'node:path';

const version = process.argv[2];
if (!version || !/^\d+\.\d+\.\d+/.test(version)) {
  throw new Error('usage: node scripts/sync-version.mjs <x.y.z>');
}

const pkgPath = 'app/package.json';
const pkg = JSON.parse(fs.readFileSync(pkgPath, 'utf8'));
pkg.version = version;
fs.writeFileSync(pkgPath, JSON.stringify(pkg, null, 2) + '\n');

const cargoPath = 'app/src-tauri/Cargo.toml';
let cargo = fs.readFileSync(cargoPath, 'utf8');
cargo = cargo.replace(/^version = ".*?"$/m, `version = "${version}"`);
fs.writeFileSync(cargoPath, cargo);

// workspace 成员（capture-core / protocol / ipc / helper）各自有 version，
// 一起同步，避免 helper 的 HelperHello.helper_version 与安装包版本漂移。
const cratesDir = 'app/crates';
if (fs.existsSync(cratesDir)) {
  for (const entry of fs.readdirSync(cratesDir, { withFileTypes: true })) {
    if (!entry.isDirectory()) continue;
    const cratePath = path.join(cratesDir, entry.name, 'Cargo.toml');
    if (!fs.existsSync(cratePath)) continue;
    const before = fs.readFileSync(cratePath, 'utf8');
    const after = before.replace(/^version = ".*?"$/m, `version = "${version}"`);
    if (after !== before) {
      fs.writeFileSync(cratePath, after);
      console.log(`version -> ${version} (${entry.name})`);
    }
  }
}

const confPath = 'app/src-tauri/tauri.conf.json';
const conf = JSON.parse(fs.readFileSync(confPath, 'utf8'));
conf.version = version;
fs.writeFileSync(confPath, JSON.stringify(conf, null, 2) + '\n');

// app/Cargo.lock 里的版本号会在下一次 cargo 构建时自动刷新，无需手改。
console.log(`version -> ${version}`);
