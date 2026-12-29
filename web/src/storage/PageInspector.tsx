import { useEffect, useRef, useState } from 'react';
import { ask } from '../engine/client';
import type { Page } from '../engine/types';
import { count, plural } from '../ui/format';

const SIZE = 4096;
const WIDTH = 16;

export function PageInspector({
  root,
  id,
  version,
  want,
  onPage,
}: {
  root: number;
  id: number;
  version: number;
  want: string;
  onPage(id: number): void;
}) {
  const [page, setPage] = useState<Page | null>(null);
  const [cell, setCell] = useState<number | null>(null);

  // biome-ignore lint/correctness/useExhaustiveDependencies: a new version is a changed database
  useEffect(() => {
    let stale = false;
    setCell(null);
    ask('page', root, id).then(
      (next) => !stale && setPage(next),
      () => !stale && setPage(null),
    );
    return () => {
      stale = true;
    };
  }, [root, id, version]);

  const list = useRef<HTMLOListElement>(null);
  useEffect(() => {
    const found = page?.cells.findIndex((c) => c.key === want) ?? -1;
    if (found < 0) return;
    setCell(found);
    list.current?.children[found]?.scrollIntoView({ block: 'nearest' });
  }, [page, want]);

  if (!page) return <aside className="page" />;
  const marked = cell === null ? undefined : page.cells[cell];
  const slots = page.header + page.cells.length * 2;
  const percent = (n: number) => `${(n / SIZE) * 100}%`;
  return (
    <aside className="page" aria-label={`Page ${page.id}`}>
      <h2>Page {page.id}</h2>
      <p>
        {page.kind === 'leaf' ? 'A leaf' : page.kind === 'internal' ? 'An inner page' : page.kind}{' '}
        with {plural(page.cells.length, 'cell')} and {count(SIZE - page.header - page.used)} free
        bytes. Checksum <code>{page.checksum}</code>.
      </p>
      <div className="bytes" role="img" aria-label="Where the cells lie in the page">
        <i data-part="header" style={{ left: 0, width: percent(page.header) }} />
        <i
          data-part="slots"
          style={{ left: percent(page.header), width: percent(slots - page.header) }}
        />
        {page.cells.map((c, i) => (
          <i
            key={c.offset}
            data-part="cell"
            data-marked={i === cell || undefined}
            style={{ left: percent(c.offset), width: percent(c.length) }}
          />
        ))}
      </div>
      <p className="ends">
        <span>Header, then slots in key order</span>
        <span>Cells, filled from the back</span>
      </p>
      <ol className="cells" ref={list}>
        {page.cells.map((c, i) => (
          <li key={c.offset}>
            <button
              type="button"
              aria-pressed={i === cell}
              onClick={() => (c.child ? onPage(c.child) : setCell(i === cell ? null : i))}
              onPointerEnter={() => setCell(i)}
            >
              <b>
                {c.child ? 'below ' : ''}
                {c.key}
              </b>
              <span>
                {c.child
                  ? `go to page ${c.child}`
                  : c.row && (c.row.length > 1 ? c.row.slice(1).join(', ') : `row ${c.row[0]}`)}
              </span>
            </button>
          </li>
        ))}
        {page.kind === 'internal' && (
          <li>
            <button type="button" onClick={() => onPage(page.link)}>
              <b>all others</b>
              <span>go to page {page.link}</span>
            </button>
          </li>
        )}
      </ol>
      <HexDump
        bytes={page.bytes}
        from={marked?.offset ?? 0}
        length={marked?.length ?? page.header}
      />
    </aside>
  );
}

/** The bytes around a cell, or the start of the page. */
function HexDump({ bytes, from, length }: { bytes: string; from: number; length: number }) {
  const first = Math.max(Math.floor(from / WIDTH), 0);
  const rows = Array.from({ length: 8 }, (_, i) => Math.min(first, SIZE / WIDTH - 8) + i);
  const at = (n: number) => bytes.slice(n * 2, n * 2 + 2);
  return (
    <div className="hex">
      {rows.map((row) => (
        <div key={row}>
          <small>{(row * WIDTH).toString(16).padStart(4, '0')}</small>
          <span>
            {Array.from({ length: WIDTH }, (_, i) => row * WIDTH + i).map((n) => (
              <i key={n} data-marked={(n >= from && n < from + length) || undefined}>
                {at(n)}
              </i>
            ))}
          </span>
          <span>
            {Array.from({ length: WIDTH }, (_, i) => {
              const code = Number.parseInt(at(row * WIDTH + i), 16);
              return code >= 32 && code < 127 ? String.fromCharCode(code) : '·';
            }).join('')}
          </span>
        </div>
      ))}
    </div>
  );
}
