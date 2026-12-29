import { useEffect, useMemo, useState } from 'react';
import { ask } from '../engine/client';
import type { Storage, Tree, TreePage } from '../engine/types';
import { useStore } from '../store/store';
import { bytes, count, plural } from '../ui/format';
import { PageInspector } from './PageInspector';
import { pathTo } from './path';

interface Choice {
  name: string;
  root: number;
  /** The column that numbers search for, in the trees of tables. */
  isTable: boolean;
}

export function StorageView() {
  const schema = useStore((s) => s.schema);
  const version = useStore((s) => s.version);
  const report = useStore((s) => s.run?.results[s.shown]?.report);
  const [storage, setStorage] = useState<Storage | null>(null);
  const [chosen, setChosen] = useState<string | null>(null);
  const [tree, setTree] = useState<Tree | null>(null);
  const [page, setPage] = useState<number | null>(null);
  /** The key to point out in the page. */
  const [want, setWant] = useState('');

  const trees = useMemo<Choice[]>(
    () =>
      (schema?.tables ?? []).flatMap((table) => [
        { name: table.name, root: table.root, isTable: true },
        ...table.indexes.map((i) => ({ name: i.name, root: i.root, isTable: false })),
      ]),
    [schema],
  );
  const largest = schema?.tables.toSorted((a, b) => b.rows - a.rows)[0]?.name;
  const current = trees.find((t) => t.name === chosen) ?? trees.find((t) => t.name === largest);
  const root = current?.root;

  // biome-ignore lint/correctness/useExhaustiveDependencies: a new version is a changed database
  useEffect(() => {
    void ask('storage').then(setStorage);
  }, [version]);

  // biome-ignore lint/correctness/useExhaustiveDependencies: a new version is a changed database
  useEffect(() => {
    if (root === undefined) return;
    let stale = false;
    void ask('tree', root).then((next) => {
      if (stale) return;
      setTree(next);
      setPage(next.root);
    });
    return () => {
      stale = true;
    };
  }, [root, version]);

  /** Pages that the last query read, as far as they were recorded. */
  const touched = useMemo(() => {
    const pages = new Set<number>();
    for (const event of report?.events ?? []) if (event.length === 3) pages.add(event[1]);
    return pages;
  }, [report]);

  if (!storage || !current || !tree) {
    return (
      <p className="empty">{schema?.tables.length ? 'One moment…' : 'There are no tables yet.'}</p>
    );
  }
  return (
    <div className="storage">
      <aside className="sidebar">
        <h2>Trees in the file</h2>
        <ul className="trees">
          {trees.map((t) => (
            <li key={t.name} data-index={!t.isTable || undefined}>
              <button
                type="button"
                aria-pressed={t.name === current.name}
                onClick={() => setChosen(t.name)}
                title={t.name}
              >
                {t.name}
              </button>
            </li>
          ))}
        </ul>
      </aside>
      <section className="structure">
        <FileMap storage={storage} owner={storage.owners.indexOf(current.name)} />
        <TreeView
          key={current.name}
          tree={tree}
          choice={current}
          touched={touched}
          page={page}
          onPage={setPage}
          onFind={setWant}
        />
      </section>
      {page !== null && (
        <PageInspector root={tree.root} id={page} version={version} want={want} onPage={setPage} />
      )}
    </div>
  );
}

function FileMap({ storage, owner }: { storage: Storage; owner: number }) {
  const own = storage.pages.filter(([o]) => o === owner).length;
  return (
    <div className="file">
      <h2>The file</h2>
      <p>
        {bytes(storage.size)} in {plural(storage.pages.length, 'page')} of 4 KB. {count(own)} of
        them belong to this tree. {plural(storage.frames, 'newer page version')} wait in the log.
      </p>
      <div
        className="map"
        role="img"
        aria-label={`${own} of ${storage.pages.length} pages are marked`}
      >
        {storage.pages.map(([o, kind], id) => (
          <i
            // biome-ignore lint/suspicious/noArrayIndexKey: the index is the page number
            key={id}
            data-own={o === owner || undefined}
            data-kind={kind}
            title={`Page ${id}: ${storage.owners[o]}, ${kind}`}
          />
        ))}
      </div>
    </div>
  );
}

function TreeView({
  tree,
  choice,
  touched,
  page,
  onPage,
  onFind,
}: {
  tree: Tree;
  choice: Choice;
  touched: Set<number>;
  page: number | null;
  onPage(id: number): void;
  onFind(key: string): void;
}) {
  const [key, setKey] = useState('');
  const levels = useMemo(() => {
    const found: TreePage[][] = [];
    for (const p of tree.pages) {
      const level = found[p.depth];
      if (level) level.push(p);
      else found[p.depth] = [p];
    }
    return found;
  }, [tree]);
  const rowid = key.trim() === '' ? Number.NaN : Number(key);
  const path = useMemo(
    () => new Set(Number.isNaN(rowid) ? [] : pathTo(tree, rowid)),
    [tree, rowid],
  );
  const leaves = levels.at(-1) ?? [];
  const cells = leaves.reduce((sum, p) => sum + p.cells, 0);
  const full = leaves.reduce((sum, p) => sum + p.used, 0) / Math.max(leaves.length, 1);
  const read = tree.pages.filter((p) => touched.has(p.id)).length;
  return (
    <div className="tree">
      <header>
        <div>
          <h2>{choice.name}</h2>
          <p>
            {plural(cells, choice.isTable ? 'row' : 'entry', choice.isTable ? 'rows' : 'entries')}{' '}
            in {plural(leaves.length, 'leaf', 'leaves')}, {Math.round(full * 100)}% full.{' '}
            {plural(tree.height, 'page read')} to find any one of them.
          </p>
        </div>
        {choice.isTable && (
          <label>
            Find row
            <input
              id="find-row"
              inputMode="numeric"
              placeholder="id"
              value={key}
              onChange={(event) => {
                setKey(event.target.value);
                onFind(event.target.value.trim());
                const id = Number(event.target.value);
                if (event.target.value.trim() && !Number.isNaN(id)) {
                  onPage(pathTo(tree, id).at(-1) ?? tree.root);
                }
              }}
            />
          </label>
        )}
      </header>
      {levels.map((level, depth) => (
        // biome-ignore lint/suspicious/noArrayIndexKey: the index is the depth
        <div className="level" key={depth}>
          <span>
            {depth === 0 ? 'Root' : depth === levels.length - 1 ? 'Leaves' : 'Inner pages'}
          </span>
          <div>
            {level.map((p) => (
              <button
                type="button"
                key={p.id}
                data-leaf={p.leaf || undefined}
                data-path={path.has(p.id) || undefined}
                data-touched={touched.has(p.id) || undefined}
                aria-pressed={p.id === page}
                aria-label={`Page ${p.id}`}
                title={`Page ${p.id}\n${p.first} to ${p.last}\n${plural(p.cells, 'cell')}, ${Math.round(p.used * 100)}% full`}
                onClick={() => onPage(p.id)}
              >
                <i style={{ height: `${p.used * 100}%` }} />
              </button>
            ))}
          </div>
        </div>
      ))}
      <p className="hint">
        The height of the fill is how full a page is.
        {read > 0 &&
          ` In the steps that were recorded, the last query read the ${count(read)} pages in blue.`}
      </p>
    </div>
  );
}
