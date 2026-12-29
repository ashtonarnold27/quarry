import { create } from 'zustand';
import { ask } from '../engine/client';
import type { Result, Run, Schema } from '../engine/types';
import { EXAMPLES } from '../query/examples';

export type View = 'query' | 'storage' | 'transactions' | 'crash';

/** Events to record. More would not be watched, and take time to hand over. */
const TRACE = 4000;
const SQL_KEY = 'quarry.sql';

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
}

/** The statement to show first: one that failed, or the last with a plan. */
export function mostTelling(results: Result[]): number {
  const failed = results.findIndex((r) => r.error);
  if (failed >= 0) return failed;
  const planned = results.findLastIndex((r) => r.report);
  return planned >= 0 ? planned : results.length - 1;
}

export const useStore = create<State>((set, get) => {
  const replace = async (make: () => Promise<unknown>) => {
    set({ loading: true, problem: null });
    try {
      await make();
      set({ run: null });
      await get().refresh();
    } catch (error) {
      set({ problem: error instanceof Error ? error.message : String(error) });
    }
    set({ loading: false });
  };
  return {
    view: 'query',
    problem: null,
    loading: true,
    running: false,
    schema: null,
    version: 0,
    sql: localStorage.getItem(SQL_KEY) ?? EXAMPLES[0]?.sql ?? '',
    ranSql: '',
    run: null,
    shown: 0,
    off: 0,
    show: (view) => set({ view }),
    setSql: (sql) => {
      localStorage.setItem(SQL_KEY, sql);
      set({ sql });
    },
    load: (sample) => replace(() => ask('sample', sample)),
    openFile: (bytes) => replace(() => ask('open', bytes)),
    execute: async (given) => {
      const sql = given ?? get().sql;
      if (get().running || !sql.trim()) return;
      set({ running: true });
      try {
        const run = await ask('run', 0, sql, TRACE, get().off);
        set({ run, ranSql: sql, shown: mostTelling(run.results) });
        await get().refresh();
      } catch (error) {
        set({ problem: error instanceof Error ? error.message : String(error) });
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
    refresh: async () => {
      const schema = await ask('schema');
      set({ schema, version: get().version + 1 });
    },
  };
});
