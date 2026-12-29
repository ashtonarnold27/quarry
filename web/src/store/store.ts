import { create } from 'zustand';
import { ask, Gone, stop } from '../engine/client';
import type { Result, Run, Schema } from '../engine/types';
import { EXAMPLES } from '../query/examples';

export type View = 'query' | 'storage' | 'transactions' | 'crash';

/** Events to record. More would not be watched, and take time to hand over. */
const TRACE = 4000;
const SQL_KEY = 'quarry.sql';
const STOPPED = 'stopped';

interface State {
  view: View;
  /** Why there is no database, if there is none. */
  problem: string | null;
  loading: boolean;
  running: boolean;
  schema: Schema | null;
  /** Goes up whenever the database may have changed. */
  version: number;
  sql: string;
  /** The text that the results belong to. */
  ranSql: string;
  run: Run | null;
  /** The statement whose result and plan are shown. */
  shown: number;
  /** Planner abilities that are switched off, as bits. */
  off: number;
  show(view: View): void;
  setSql(sql: string): void;
  load(sample: string): Promise<void>;
  openFile(bytes: Uint8Array): Promise<void>;
  execute(sql?: string): Promise<void>;
  toggle(bit: number): void;
  select(statement: number): void;
  refresh(): Promise<void>;
  stop(): void;
}

/** The text from the last visit, where the browser lets a page keep one. */
function remembered(): string | null {
  try {
    return localStorage.getItem(SQL_KEY);
  } catch {
    return null;
  }
}

/** The statement to show first: one that failed, or the last with a plan. */
export function mostTelling(results: Result[]): number {
  const failed = results.findIndex((r) => r.error);
  if (failed >= 0) return failed;
  const planned = results.findLastIndex((r) => r.report);
  return planned >= 0 ? planned : results.length - 1;
}

/** Brings the database back as it was after the last commit. */
let restore: () => Promise<unknown> = () => ask('sample', 'night-trains');

async function keep() {
  const [file, log] = await ask('backup');
  restore = () => ask('recover', file, log);
}

export const useStore = create<State>((set, get) => {
  const replaceWith = async (make: () => Promise<unknown>) => {
    set({ loading: true, problem: null });
    try {
      await make();
      await get().refresh();
    } catch (error) {
      set({ problem: error instanceof Error ? error.message : String(error) });
    }
    set({ loading: false });
  };
  const replace = (make: () => Promise<unknown>) => {
    set({ run: null });
    return replaceWith(make);
  };
  return {
    view: 'query',
    problem: null,
    loading: true,
    running: false,
    schema: null,
    version: 0,
    sql: remembered() ?? EXAMPLES[0]?.sql ?? '',
    ranSql: '',
    run: null,
    shown: 0,
    off: 0,
    show: (view) => set({ view }),
    setSql: (sql) => {
      try {
        localStorage.setItem(SQL_KEY, sql);
      } catch {
        // Not allowed here. The text just does not outlive the page.
      }
      set({ sql });
    },
    load: (sample) =>
      replace(() => {
        restore = () => ask('sample', sample);
        return restore();
      }),
    openFile: (bytes) =>
      replace(async () => {
        await ask('open', bytes);
        restore = () => ask('open', bytes);
      }),
    execute: async (given) => {
      const sql = given ?? get().sql;
      if (get().running || !sql.trim()) return;
      set({ running: true });
      try {
        const run = await ask('run', 0, sql, TRACE, get().off);
        set({ run, ranSql: sql, shown: mostTelling(run.results) });
        if (run.results.some((r) => r.changed || r.message)) await keep();
        await get().refresh();
      } catch (error) {
        const message = error instanceof Error ? error.message : String(error);
        if (error instanceof Gone) {
          const stopped = message === STOPPED;
          const why = {
            kind: stopped ? 'Stopped' : 'The engine broke down',
            message: 'The database is back as it was after the last commit.',
            hint: null,
            span: null,
          };
          await replaceWith(restore);
          set({
            run: { parsing: 0, results: [{ sql, error: why }] },
            ranSql: sql,
            shown: 0,
            running: false,
          });
        } else {
          set({ problem: message });
        }
      }
      set({ running: false });
    },
    toggle: (bit) => {
      set({ off: get().off ^ (1 << bit) });
      const { ranSql, run } = get();
      // Only questions may be asked again; a change would happen twice.
      const isQuestion = run?.results.every(
        (r) => r.rows && /^\s*(select|with|values)/i.test(r.sql ?? ''),
      );
      if (ranSql && isQuestion) void get().execute(ranSql);
    },
    select: (shown) => set({ shown }),
    stop: () => stop(STOPPED),
    refresh: async () => {
      const schema = await ask('schema');
      set({ schema, version: get().version + 1 });
    },
  };
});
