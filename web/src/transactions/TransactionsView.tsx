import { Play, RotateCcw } from 'lucide-react';
import { useEffect, useRef, useState } from 'react';
import { ask } from '../engine/client';
import type { Result, Session } from '../engine/types';
import { ResultView } from '../query/Results';
import { SqlEditor } from '../ui/SqlEditor';
import { SCENARIOS } from './scenarios';

interface Entry {
  session: 0 | 1;
  sql: string;
  results: Result[];
  note?: string;
  /** Whether each session had a transaction open after this. */
  open: [boolean, boolean];
}

const NAMES = ['Session A', 'Session B'] as const;
const CLOSED: Session = { open: false, writing: false, snapshot: null };

export function TransactionsView() {
  const [chosen, setChosen] = useState(0);
  const [step, setStep] = useState(0);
  const [entries, setEntries] = useState<Entry[]>([]);
  const [sessions, setSessions] = useState<Session[]>([CLOSED, CLOSED]);
  const [drafts, setDrafts] = useState<[string, string]>(['', '']);
  const busy = useRef(false);
  const end = useRef<HTMLDivElement>(null);
  const scenario = SCENARIOS[chosen];
  const next = scenario?.moves[step];

  const restart = async (index: number) => {
    setChosen(index);
    setStep(0);
    setEntries([]);
    setSessions([CLOSED, CLOSED]);
    await ask('bank');
  };

  // biome-ignore lint/correctness/useExhaustiveDependencies: once, when the view opens
  useEffect(() => {
    void restart(0);
  }, []);

  // biome-ignore lint/correctness/useExhaustiveDependencies: follows the newest entry
  useEffect(() => {
    end.current?.scrollIntoView({ block: 'nearest' });
  }, [entries]);

  const say = async (session: 0 | 1, sql: string, note?: string) => {
    if (busy.current || !sql.trim()) return;
    busy.current = true;
    const answer = await ask('say', session, sql);
    setSessions(answer.sessions);
    const open: [boolean, boolean] = [
      answer.sessions[0]?.open ?? false,
      answer.sessions[1]?.open ?? false,
    ];
    setEntries((all) => [
      ...all,
      { session, sql, results: answer.run.results, open, ...(note ? { note } : {}) },
    ]);
    busy.current = false;
  };

  return (
    <div className="transactions">
      <aside className="sidebar">
        <h2>Stories</h2>
        <ul className="examples">
          {SCENARIOS.map((s, i) => (
            <li key={s.title}>
              <button type="button" aria-pressed={i === chosen} onClick={() => void restart(i)}>
                {s.title}
                <small>{s.about}</small>
              </button>
            </li>
          ))}
        </ul>
        <p className="hint">
          Both sessions work on one database with one table, accounts. You can also write your own
          statements below.
        </p>
      </aside>
      <section className="talk">
        <header>
          {NAMES.map((name, i) => (
            <div key={name}>
              <h2>{name}</h2>
              <Badge session={sessions[i] ?? CLOSED} />
            </div>
          ))}
        </header>
        <div className="lanes">
          {entries.map((entry, i) => {
            const before = entries[i - 1]?.open ?? [false, false];
            return (
              // biome-ignore lint/suspicious/noArrayIndexKey: entries are only ever added
              <div className="moment" key={i}>
                {[0, 1].map((lane) => (
                  <div
                    key={lane}
                    className="lane"
                    data-open={entry.open[lane] || before[lane] || undefined}
                  >
                    {entry.session === lane && <Said entry={entry} />}
                  </div>
                ))}
              </div>
            );
          })}
          {entries.length === 0 && (
            <p className="empty">Time runs downwards. Take the first step of the story.</p>
          )}
          <div ref={end} />
        </div>
        <div className="next">
          {next ? (
            <>
              <button
                type="button"
                className="primary"
                onClick={() => {
                  setStep(step + 1);
                  void say(next.session, next.sql, next.note);
                }}
              >
                <Play size={14} fill="currentColor" aria-hidden="true" />
                {NAMES[next.session]}
              </button>
              <code>{next.sql}</code>
            </>
          ) : (
            <>
              <button type="button" className="primary" onClick={() => void restart(chosen)}>
                <RotateCcw size={14} aria-hidden="true" />
                Start again
              </button>
              <span className="hint">The story is over. The sessions are yours.</span>
            </>
          )}
        </div>
        <div className="consoles">
          {([0, 1] as const).map((lane) => (
            <div key={lane}>
              <SqlEditor
                label={`SQL for ${NAMES[lane]}`}
                value={drafts[lane]}
                schema={null}
                hint={`Write to ${NAMES[lane]}, then Ctrl Enter`}
                onChange={(text) => setDrafts((d) => (lane === 0 ? [text, d[1]] : [d[0], text]))}
                onRun={() => {
                  void say(lane, drafts[lane]);
                  setDrafts((d) => (lane === 0 ? ['', d[1]] : [d[0], '']));
                }}
              />
            </div>
          ))}
        </div>
      </section>
    </div>
  );
}

function Badge({ session }: { session: Session }) {
  if (!session.open) return <span className="badge">No open transaction</span>;
  return (
    <span className="badge" data-state={session.writing ? 'writing' : 'reading'}>
      {session.writing ? 'Holds the permit to write' : `Reads as of commit ${session.snapshot}`}
    </span>
  );
}

function Said({ entry }: { entry: Entry }) {
  return (
    <div className="said">
      <code>{entry.sql}</code>
      {entry.results.map((result, i) => (
        // biome-ignore lint/suspicious/noArrayIndexKey: results never move
        <ResultView key={i} result={{ ...result, time: undefined }} />
      ))}
      {entry.note && <p className="note">{entry.note}</p>}
    </div>
  );
}
