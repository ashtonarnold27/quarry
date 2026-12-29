import { create } from 'zustand';
import { ask, Gone, stop } from '../engine/client';
import type { Result, Run, Schema, Suggestion } from '../engine/types';
import { EXAMPLES } from '../query/examples';
import { sharedSql } from '../query/share';

/** Whether a statement only asked, so that it may run again. */
export function isQuestion(result: Result): boolean {
  return Boolean(result.rows) && /^\s*(select|with|values)/i.test(result.sql ?? '');
}

export type View = 'query' | 'storage' | 'transactions' | 'crash';

/** Events to record. More would not be watched, and take time to hand over. */
const TRACE = 4000;
const SQL_KEY = 'quarry.sql';
/** What a database file holds right after the header of its first page. */
const MAGIC = 'QUARRYDB';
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
  /** Indexes that would help the statement that is shown. */
  suggestions: Suggestion[];
  /** The index that was just made, and the time of the query before that. */
  made: { sql: string; before: number } | null;
  /** Planner abilities that are switched off, as bits. */
  off: number;
  show(view: View): void;
  setSql(sql: string): void;
  load(sample: string): Promise<void>;
  /** Opens a database, or makes a table of each CSV file. */
  openFiles(files: File[]): Promise<void>;
  execute(sql?: string): Promise<void>;
  /** Creates an index and runs the query again. */
  make(suggestion: Suggestion): Promise<void>;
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

/** The bytes of the first file that is a database, whatever its name. */
async function findDatabase(files: File[]): Promise<Uint8Array | null> {
  for (const file of files) {
    if ((await file.slice(0, 64).text()).includes(MAGIC)) return bytesOf(file);
  }
  return null;
}

async function bytesOf(file: File): Promise<Uint8Array> {
  return new Uint8Array(await file.arrayBuffer());
}

/** Brings the database back as it was after the last commit. */
let restore: () => Promise<unknown> = () => ask('sample', 'night-trains');

async function keep() {
  const [file, log] = await ask('backup');
  restore = () => ask('recover', file, log);
}

/** What was asked for while something else was running. */
let next: string | undefined;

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
  const suggest = async () => {
    const { run, shown, off } = get();
    const result = run?.results[shown];
    const fits = result?.sql && !result.error && isQuestion(result);
    const suggestions = fits ? await ask('suggest', result.sql ?? '', off) : [];
    // Something else may be shown by now.
    if (get().run === run && get().shown === shown) set({ suggestions });
  };
  return {
    view: 'query',
    problem: null,
    loading: true,
    running: false,
    schema: null,
    version: 0,
    sql: sharedSql() ?? remembered() ?? EXAMPLES[0]?.sql ?? '',
    ranSql: '',
    run: null,
    shown: 0,
    suggestions: [],
    made: null,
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
    openFiles: async (files) => {
      if (get().running || get().loading) return;
      const saved = await findDatabase(files);
      if (saved) {
        return replace(async () => {
          await ask('open', saved);
          restore = () => ask('open', saved);
        });
      }
      let table: string | undefined;
      let failure: Result | undefined;
      await replace(async () => {
        for (const file of files) {
          const loaded = await ask('load', file.name, await bytesOf(file));
          if (loaded.error) {
            failure = {
              error: { ...loaded.error, message: `${file.name}: ${loaded.error.message}` },
            };
            break;
          }
          table = loaded.table;
        }
        if (table) await keep();
      });
      set({ view: 'query' });
      if (failure) {
        set({ run: { parsing: 0, results: [failure] }, shown: 0 });
      } else if (table) {
        get().setSql(`SELECT * FROM ${table} LIMIT 100;`);
        await get().execute();
      }
    },
    execute: async (given) => {
      const sql = given ?? get().sql;
      if (!sql.trim()) return;
      if (get().running) {
        next = sql;
        return;
      }
      set({ running: true });
      try {
        const run = await ask('run', 0, sql, TRACE, get().off);
        set({ run, ranSql: sql, shown: mostTelling(run.results), suggestions: [], made: null });
        if (run.results.some((r) => r.changed || r.message)) await keep();
        await get().refresh();
        await suggest();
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
      if (next) {
        const wanted = next;
        next = undefined;
        await get().execute(wanted);
      }
    },
    make: async ({ sql }) => {
      const result = get().run?.results[get().shown];
      if (get().running || !result?.sql) return;
      const before = result.time ?? 0;
      await get().execute(sql);
      if (get().run?.results.some((r) => r.error)) return;
      await get().execute(result.sql);
      set({ made: { sql, before } });
    },
    toggle: (bit) => {
      set({ off: get().off ^ (1 << bit) });
      const { ranSql, run } = get();
      // Only questions may be asked again; a change would happen twice.
      if (ranSql && run?.results.every(isQuestion)) void get().execute(ranSql);
    },
    select: (shown) => {
      set({ shown, suggestions: [], made: null });
      void suggest();
    },
    stop: () => {
      next = undefined;
      stop(STOPPED);
    },
    refresh: async () => {
      const schema = await ask('schema');
      set({ schema, version: get().version + 1 });
    },
  };
});
