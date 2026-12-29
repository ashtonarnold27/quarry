import type { Calls } from './types';
import EngineWorker from './worker?worker';

/** The engine is gone, and with it all that was not kept. */
export class Gone extends Error {}

type Waiting = { resolve(value: unknown): void; reject(error: Error): void };

const waiting = new Map<number, Waiting>();
let worker: Worker | undefined;
let last = 0;

function start(): Worker {
  const started = new EngineWorker();
  started.onmessage = (
    message: MessageEvent<{ id: number; value?: unknown; error?: string; broken?: boolean }>,
  ) => {
    const { id, value, error, broken } = message.data;
    const call = waiting.get(id);
    waiting.delete(id);
    if (error === undefined) call?.resolve(value);
    else call?.reject(broken ? new Gone(error) : new Error(error));
    if (broken) stop(error ?? '');
  };
  started.onerror = (event) => {
    const error = new Error(event.message || 'The database could not start.');
    for (const call of waiting.values()) call.reject(error);
    waiting.clear();
  };
  return started;
}

/** Ends the worker, whatever it is doing. The next question starts a new one. */
export function stop(reason: string) {
  worker?.terminate();
  worker = undefined;
  for (const call of waiting.values()) call.reject(new Gone(reason));
  waiting.clear();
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
