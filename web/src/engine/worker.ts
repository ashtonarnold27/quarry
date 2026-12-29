// The database runs in a worker, so that a long query never freezes the page.

import init, { CrashLab, Engine } from './pkg/quarry_wasm.js';
import wasmUrl from './pkg/quarry_wasm_bg.wasm?url';
import type { Calls } from './types';

let engine: Engine | undefined;
let bank: Engine | undefined;
let lab: CrashLab | undefined;
let ready: Promise<unknown> | undefined;

const BANK = `
  CREATE TABLE accounts (
    id INTEGER PRIMARY KEY, owner TEXT, balance INTEGER CHECK (balance >= 0)
  );
  INSERT INTO accounts VALUES (1, 'Ada', 100), (2, 'Grace', 100), (3, 'Edsger', 100)`;

function database(): Engine {
  if (!engine) throw new Error('There is no database yet.');
  return engine;
}

function crashLab(): CrashLab {
  if (!lab) throw new Error('The lab is not set up yet.');
  return lab;
}

function replace(next: Engine): null {
  engine?.free();
  engine = next;
  return null;
}

/** Files from older spreadsheets are not UTF-8. */
function decode(bytes: Uint8Array): string {
  if (bytes[0] === 0xff && bytes[1] === 0xfe) return new TextDecoder('utf-16le').decode(bytes);
  try {
    return new TextDecoder('utf-8', { fatal: true }).decode(bytes);
  } catch {
    return new TextDecoder('windows-1252').decode(bytes);
  }
}

const calls: Calls = {
  sample: (name) => replace(new Engine(name)),
  open: (bytes) => replace(Engine.open(bytes)),
  export: () => database().export(),
  backup: () => [database().file(), database().log()],
  recover: (file, log) => replace(Engine.recover(file, log)),
  run: (session, sql, trace, off) => JSON.parse(database().run(session, sql, trace, off)),
  suggest: (sql, off) => JSON.parse(database().suggest(sql, off)),
  load: (file, bytes) => JSON.parse(database().load(file, decode(bytes))),
  csv: (sql) => database().csv(sql),
  schema: () => JSON.parse(database().schema()),
  tree: (root) => JSON.parse(database().tree(root)),
  page: (root, id) => JSON.parse(database().page(root, id)),
  storage: () => JSON.parse(database().storage()),
  check: () => database().check(),
  bank: () => {
    bank?.free();
    bank = new Engine('empty');
    bank.run(0, BANK, 0, 0);
    return null;
  },
  say: (session, sql) => {
    if (!bank) throw new Error('The bank is not open yet.');
    return {
      run: JSON.parse(bank.run(session, sql, 0, 0)),
      sessions: JSON.parse(bank.transactions()),
    };
  },
  lab: (sync, seed) => {
    lab?.free();
    lab = new CrashLab(sync, seed);
    return null;
  },
  transfer: () => JSON.parse(crashLab().transfer()),
  look: () => JSON.parse(crashLab().look()),
  crash: (after) => JSON.parse(crashLab().crash(after)),
  restart: () => JSON.parse(crashLab().restart()),
};

self.onmessage = async (
  message: MessageEvent<{ id: number; name: keyof Calls; args: never[] }>,
) => {
  const { id, name, args } = message.data;
  try {
    ready ??= init({ module_or_path: wasmUrl });
    await ready;
    const call = calls[name] as (...args: never[]) => unknown;
    self.postMessage({ id, value: call(...args) });
  } catch (error) {
    // After a trap the memory of the engine can no longer be trusted.
    const broken = error instanceof WebAssembly.RuntimeError;
    const text = error instanceof Error ? error.message : String(error);
    self.postMessage({ id, error: text, broken });
  }
};
