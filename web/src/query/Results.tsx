import { CircleAlert, CircleCheck, Download } from 'lucide-react';
import { ask } from '../engine/client';
import type { Result } from '../engine/types';
import { isQuestion, useStore } from '../store/store';
import { saveFile } from '../ui/files';
import { count, plural, time } from '../ui/format';

/** The first words of a statement, for its tab. */
function label(result: Result): string {
  const words = (result.sql ?? 'Error').replace(/\s+/g, ' ');
  return words.length > 22 ? `${words.slice(0, 21)}…` : words;
}

export function Results() {
  const results = useStore((s) => s.run?.results ?? []);
  const shown = useStore((s) => s.shown);
  const result = results[shown];
  return (
    <div className="results">
      {results.length > 1 && (
        <div className="statements" role="tablist" aria-label="Statements">
          {results.map((r, i) => (
            <button
              type="button"
              role="tab"
              // biome-ignore lint/suspicious/noArrayIndexKey: statements have no other identity
              key={i}
              aria-selected={i === shown}
              className={r.error ? 'failed' : undefined}
              onClick={() => useStore.getState().select(i)}
            >
              {label(r)}
            </button>
          ))}
        </div>
      )}
      {result && <ResultView result={result} />}
    </div>
  );
}

export function ResultView({ result }: { result: Result }) {
  const { error, rows, columns, changed, message, time: ms } = result;
  if (error) {
    return (
      <div className="error" role="alert">
        <CircleAlert size={17} aria-hidden="true" />
        <div>
          <strong>{error.kind}</strong>
          <p>{error.message}</p>
          {error.hint && <p className="hint">{error.hint}</p>}
        </div>
      </div>
    );
  }
  const took = ms === undefined ? '' : ` in ${time(ms)}`;
  if (!rows || !columns) {
    const text = message ?? `${plural(changed ?? 0, 'row')} changed`;
    return (
      <p className="done">
        <CircleCheck size={16} aria-hidden="true" />
        {text}
        <small>{took}</small>
      </p>
    );
  }
  const total = result.count ?? rows.length;
  return (
    <>
      <p className="summary">
        <span>
          {plural(total, 'row')}
          {took}
          {total > rows.length && `, the first ${count(rows.length)} shown`}
        </span>
        {isQuestion(result) && rows.length > 0 && (
          <button type="button" onClick={() => void saveCsv(result)}>
            <Download size={13} aria-hidden="true" />
            Save as CSV
          </button>
        )}
      </p>
      <div className="table">
        <table>
          <thead>
            <tr>
              {columns.map((column, i) => (
                // biome-ignore lint/suspicious/noArrayIndexKey: names can repeat
                <th key={i} data-number={isNumber(column.type) || undefined}>
                  {column.name}
                </th>
              ))}
            </tr>
          </thead>
          <tbody>
            {rows.map((row, i) => (
              // biome-ignore lint/suspicious/noArrayIndexKey: rows have no other identity
              <tr key={i}>
                {row.map((cell, j) => (
                  <td
                    // biome-ignore lint/suspicious/noArrayIndexKey: columns never move
                    key={j}
                    data-number={isNumber(columns[j]?.type) || undefined}
                    data-null={cell === null || undefined}
                  >
                    {cell ?? 'null'}
                  </td>
                ))}
              </tr>
            ))}
          </tbody>
        </table>
      </div>
    </>
  );
}

async function saveCsv(result: Result) {
  try {
    saveFile(await ask('csv', result.sql ?? ''), 'result.csv');
  } catch (error) {
    useStore.setState({ problem: error instanceof Error ? error.message : String(error) });
  }
}

function isNumber(type: string | null | undefined): boolean {
  return type === 'INTEGER' || type === 'REAL' || type === 'NUMERIC';
}
