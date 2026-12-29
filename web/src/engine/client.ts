import type { Calls } from './types';
import EngineWorker from './worker?worker';

type Waiting = { resolve(value: unknown): void; reject(error: Error): void };

const waiting = new Map<number, Waiting>();
let worker: Worker | undefined;
let last = 0;

function start(): Worker {
  const started = new EngineWorker();
  started.onmessage = (message: MessageEvent<{ id: number; value?: unknown; error?: string }>) => {
    const { id, value, error } = message.data;
    const call = waiting.get(id);
    waiting.delete(id);
    if (error === undefined) call?.resolve(value);
    else call?.reject(new Error(error));
  };
  started.onerror = (event) => {
    const error = new Error(event.message || 'The database could not start.');
    for (const call of waiting.values()) call.reject(error);
    waiting.clear();
  };
  return started;
}

/** Asks the database, which lives in a worker. */
export function ask<Name extends keyof Calls>(
  name: Name,
  ...args: Parameters<Calls[Name]>
): Promise<ReturnType<Calls[Name]>> {
  worker ??= start();
  last += 1;
  const id = last;
  worker.postMessage({ id, name, args });
  return new Promise((resolve, reject) => {
    waiting.set(id, { resolve: resolve as (value: unknown) => void, reject });
  });
}
