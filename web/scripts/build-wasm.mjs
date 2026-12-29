// Compiles the engine for the browser: cargo, then wasm-bindgen, then wasm-opt.
import { execFileSync } from 'node:child_process';
import { readFileSync, statSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { gzipSync } from 'node:zlib';

const root = join(dirname(fileURLToPath(import.meta.url)), '../..');
const out = join(root, 'web/src/engine/pkg');
const run = (command, args) => execFileSync(command, args, { cwd: root, stdio: 'inherit' });

const WASM_BINDGEN = '0.2.131';
let installed = '';
try {
  installed = execFileSync('wasm-bindgen', ['--version'], { encoding: 'utf8' }).trim();
} catch {
  // Reported below.
}
if (installed !== `wasm-bindgen ${WASM_BINDGEN}`) {
  console.error(
    `Needs wasm-bindgen ${WASM_BINDGEN}, found: ${installed || 'none'}.\n` +
      `Run: cargo install wasm-bindgen-cli --version ${WASM_BINDGEN} --locked`,
  );
  process.exit(1);
}

run('cargo', ['build', '--release', '--target', 'wasm32-unknown-unknown', '-p', 'quarry-wasm']);
const built = join(root, 'target/wasm32-unknown-unknown/release/quarry_wasm.wasm');
run('wasm-bindgen', [built, '--target', 'web', '--out-dir', out]);

const wasm = join(out, 'quarry_wasm_bg.wasm');
const features = ['--enable-bulk-memory', '--enable-nontrapping-float-to-int'];
const more = [
  '--enable-sign-ext',
  '--enable-mutable-globals',
  '--enable-reference-types',
  '--enable-multivalue',
];
run(process.execPath, [
  join(root, 'web/node_modules/binaryen/bin/wasm-opt'),
  wasm,
  '-O3',
  ...features,
  ...more,
  '-o',
  wasm,
]);

const kilobytes = (bytes) => `${Math.round(bytes / 1024)} KB`;
const packed = gzipSync(readFileSync(wasm)).length;
console.log(`Engine: ${kilobytes(statSync(wasm).size)}, ${kilobytes(packed)} compressed`);
