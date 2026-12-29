// The JSON that `crates/wasm` writes.

export type SqlType =
  'INTEGER' | 'REAL' | 'NUMERIC' | 'TEXT' | 'BOOLEAN' | 'DATE' | 'TIMESTAMP' | 'INTERVAL';

export interface SqlError {
  kind: string;
  message: string;
  hint: string | null;
  span: [number, number] | null;
}

export interface Stats {
  rows: number;
  loops: number;
  /** Loops that ended before the last row, because nobody wanted more. */
  cut: number;
  /** Milliseconds, inputs included. */
  time: number;
  hits: number;
  misses: number;
  /** Keys of a join that a scan looked up instead of reading everything. */
  jumped: number;
}

export interface PlanNode {
  id: number;
  name: string;
  detail: string;
  filter: string | null;
  /** What a subquery is for. */
  role: string | null;
  /** The estimate; the real number is in `stats`. */
  rows: number;
  cost: number;
  columns: string[];
  stats: Stats | null;
  children: PlanNode[];
}

export interface Sketch {
  name: string;
  detail: string;
  children: Sketch[];
}

export interface Step {
  name: string;
  about: string;
  plan: Sketch;
}

export interface Alternative {
  subject: string;
  name: string;
  detail: string;
  rows: number;
  cost: number;
  chosen: boolean;
}

/** An operator passed on a row, read a page (id, cached), or finished. */
export type TraceEvent = [number, (string | null)[]] | [number, number, boolean] | [number];

export interface Report {
  planning: number | null;
  steps: Step[];
  alternatives: Alternative[];
  plan: PlanNode;
  events: TraceEvent[];
}

export interface Result {
  sql?: string;
  span?: [number, number];
  time?: number;
  columns?: { name: string; type: SqlType | null }[];
  rows?: (string | null)[][];
  count?: number;
  changed?: number;
  message?: string;
  report?: Report | null;
  error?: SqlError;
}

export interface Run {
  parsing: number;
  results: Result[];
}

export interface Column {
  name: string;
  type: SqlType;
  required: boolean;
  key: boolean;
  parent: string | null;
  distinct: number | null;
  nulls: number | null;
}

export interface Index {
  name: string;
  root: number;
  columns: string;
  unique: boolean;
  automatic: boolean;
  /** The condition of an index that holds only some rows. */
  filter: string | null;
}

export interface Table {
  name: string;
  root: number;
  rows: number;
  analyzed: boolean;
  columns: Column[];
  indexes: Index[];
  triggers: { name: string; sql: string }[];
  sql: string;
}

export interface Schema {
  tables: Table[];
  views: { name: string; sql: string }[];
}

export interface TreePage {
  id: number;
  depth: number;
  leaf: boolean;
  cells: number;
  /** Share of the page in use. */
  used: number;
  first: string | null;
  last: string | null;
  children: number[];
}

export interface Tree {
  root: number;
  height: number;
  pages: TreePage[];
}

export interface Cell {
  offset: number;
  length: number;
  key: string;
  row?: string[] | null;
  child?: number;
  spills?: number | null;
}

export type PageKind = 'meta' | 'internal' | 'leaf' | 'overflow' | 'free';

export interface Page {
  id: number;
  kind: PageKind;
  header: number;
  link: number;
  used: number;
  checksum: string;
  cells: Cell[];
  bytes: string;
}

/** Page, commit, and whether it ends the commit. */
export type Frame = [number, number, boolean];

export interface Storage {
  size: number;
  owners: string[];
  /** For each page: its owner and its kind. */
  pages: [number, PageKind][];
  frames: number;
  log: Frame[];
  hits: number;
  misses: number;
  commits: number;
  checkpoints: number;
}

export interface Session {
  open: boolean;
  writing: boolean;
  snapshot: number | null;
}

export interface Transfer {
  sender: number;
  receiver: number;
  amount: number;
  done: boolean;
}

export interface LabState {
  power: boolean;
  reported: number;
  unsynced: number;
  balances?: string[];
  transfers?: number;
  frames?: Frame[];
}

export interface Recovery {
  commits: number;
  frames: number;
  discarded: number;
  transfers: number;
  lost: number;
  /** Commits that reached the disk, although nobody was told. */
  unreported: number;
  total: number;
  damage: string | null;
}

/** An index that does not exist, but would help. */
export interface Suggestion {
  sql: string;
  /** The cost of the query without it and with it. */
  before: number;
  after: number;
  kb: number;
}

/** The table that a CSV file turned into, by its name in SQL. */
export type Loaded =
  { table: string; columns: number; rows: number; error?: undefined } | { error: SqlError };

/** Everything that the worker can do. */
export interface Calls {
  sample(name: string): null;
  open(bytes: Uint8Array): null;
  export(): Uint8Array;
  /** Copies of the database file and its log, and how to go on from them. */
  backup(): [Uint8Array, Uint8Array];
  recover(file: Uint8Array, log: Uint8Array): null;
  run(session: number, sql: string, trace: number, off: number): Run;
  /** Indexes that would make a query cheaper. */
  suggest(sql: string, off: number): Suggestion[];
  /** Makes a table of a CSV file. */
  load(file: string, bytes: Uint8Array): Loaded;
  /** The whole result of a question, as a CSV file. */
  csv(sql: string): string;
  schema(): Schema;
  tree(root: number): Tree;
  page(root: number, id: number): Page;
  storage(): Storage;
  check(): number;
  /** A small bank for the two sessions of the transactions view. */
  bank(): null;
  say(session: number, sql: string): { run: Run; sessions: Session[] };
  lab(sync: boolean, seed: number): null;
  transfer(): Transfer;
  look(): LabState;
  crash(after: number): Transfer;
  restart(): Recovery;
}
