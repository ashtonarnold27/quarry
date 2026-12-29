import { Power, PowerOff, Send } from 'lucide-react';
import { useCallback, useEffect, useRef, useState } from 'react';
import { ask } from '../engine/client';
import type { Frame, LabState, Recovery } from '../engine/types';
import { bytes, count, plural } from '../ui/format';

const OWNERS = ['Ada', 'Grace', 'Edsger', 'Barbara', 'Alan', 'Frances'];
/** Without waiting there is nothing to confirm, only the write. */
const MOMENTS = {
  waits: ['while the commit is written', 'while the disk confirms it', 'just after it is reported'],
  hurries: ['while the commit is written', 'just after it is reported'],
};

export function CrashView() {
  const [sync, setSync] = useState(true);
  const [state, setState] = useState<LabState | null>(null);
  const [moment, setMoment] = useState(1);
  const [recovery, setRecovery] = useState<Recovery | null>(null);
  /** The log as it was before the power went. */
  const [before, setBefore] = useState<Frame[]>([]);
  const [last, setLast] = useState<string>('');
  const busy = useRef(false);

  const look = useCallback(async () => {
    const next = await ask('look');
    setState(next);
    if (next.frames) setBefore(next.frames);
  }, []);

  const reset = useCallback(
    async (waits: boolean) => {
      setSync(waits);
      setRecovery(null);
      setMoment(1);
      setLast('');
      await ask('lab', waits, Date.now() % 100_000);
      for (let i = 0; i < 3; i++) await ask('transfer');
      await look();
    },
    [look],
  );

  useEffect(() => {
    void reset(true);
  }, [reset]);

  const act = async (action: () => Promise<void>) => {
    if (busy.current) return;
    busy.current = true;
    await action();
    await look();
    busy.current = false;
  };

  const transfer = () =>
    act(async () => {
      setRecovery(null);
      const t = await ask('transfer');
      setLast(`${OWNERS[t.sender - 1]} sent ${t.amount} to ${OWNERS[t.receiver - 1]}.`);
    });
  const cut = () =>
    act(async () => {
      setRecovery(null);
      const t = await ask('crash', moment);
      const [sender, receiver] = [OWNERS[t.sender - 1], OWNERS[t.receiver - 1]];
      setLast(
        t.done
          ? `${sender} sent ${t.amount} to ${receiver}. Then the power went.`
          : `${sender} was sending ${t.amount} to ${receiver} when the power went.`,
      );
    });
  const restart = () => act(async () => setRecovery(await ask('restart')));

  if (!state) return <p className="empty">One moment…</p>;
  const frames = state.power ? (state.frames ?? []) : before;
  return (
    <div className="crash">
      <section className="controls">
        <h1>Cut the power while money moves</h1>
        <p>
          Six people send each other money. Each transfer takes from one account, adds to another
          and writes a receipt. The disk is simulated: writes that it has not confirmed may survive,
          be torn in half or vanish.
        </p>
        <label className="switch">
          <input type="checkbox" checked={sync} onChange={() => void reset(!sync)} />
          <span>
            A commit waits until the disk confirms it
            <small>
              {sync
                ? 'Every reported transfer must survive.'
                : 'Faster, but the newest transfers can be lost.'}
            </small>
          </span>
        </label>
        {state.power ? (
          <>
            <button type="button" className="primary" onClick={() => void transfer()}>
              <Send size={14} aria-hidden="true" />
              Send money
            </button>
            <div className="cut">
              <button type="button" onClick={() => void cut()}>
                <PowerOff size={15} aria-hidden="true" />
                Cut the power
              </button>
              <select
                aria-label="Moment of the power cut"
                value={moment}
                onChange={(event) => setMoment(Number(event.target.value))}
              >
                {MOMENTS[sync ? 'waits' : 'hurries'].map((name, i) => (
                  <option key={name} value={i}>
                    {name}
                  </option>
                ))}
              </select>
            </div>
          </>
        ) : (
          <button type="button" className="primary" onClick={() => void restart()}>
            <Power size={15} aria-hidden="true" />
            Turn it on again
          </button>
        )}
        <div aria-live="polite">
          {last && <p>{last}</p>}
          {recovery && <Story recovery={recovery} />}
        </div>
      </section>
      <section className="scene" data-dark={!state.power || undefined}>
        <Accounts state={state} />
        <Log frames={frames} state={state} />
      </section>
    </div>
  );
}

function Story({ recovery: r }: { recovery: Recovery }) {
  return (
    <div className="story">
      <p>
        The database followed the checksums through the log and found{' '}
        {plural(r.commits, 'whole commit')} in {plural(r.frames, 'page version')}.
        {r.discarded > 0 &&
          ` It left out ${plural(r.discarded, 'version')} of a commit that never finished.`}
      </p>
      {r.unreported > 0 && (
        <p>
          The last transfer had reached the disk, although the power went before it was reported.
        </p>
      )}
      <p data-verdict={r.lost > 0 ? 'lost' : 'kept'}>
        {r.damage ??
          (r.lost > 0
            ? `${plural(r.lost, 'reported transfer')} got lost, but what is left is whole: the accounts still hold ${count(r.total)}.`
            : `Every reported transfer is there, and the accounts still hold ${count(r.total)}.`)}
      </p>
    </div>
  );
}

function Accounts({ state }: { state: LabState }) {
  const [balances, setBalances] = useState<number[]>([]);
  useEffect(() => {
    if (state.balances) setBalances(state.balances.map(Number));
  }, [state]);
  const total = balances.reduce((sum, b) => sum + b, 0);
  const most = Math.max(...balances.map(Math.abs), 160);
  return (
    <div className="accounts">
      <h2>
        {state.power ? `${count(total)} in all` : 'No power'}
        <small>{plural(state.reported, 'transfer')} reported as done</small>
      </h2>
      <ul>
        {balances.map((balance, i) => (
          <li key={OWNERS[i]}>
            <span>{OWNERS[i]}</span>
            <i>
              <i style={{ width: `${(Math.max(balance, 0) / most) * 100}%` }} />
            </i>
            <b>{balance}</b>
          </li>
        ))}
      </ul>
    </div>
  );
}

/** The log: one block for each version of a page, grouped by commit. */
function Log({ frames, state }: { frames: Frame[]; state: LabState }) {
  const commits = new Map<number, Frame[]>();
  for (const frame of frames) commits.set(frame[1], [...(commits.get(frame[1]) ?? []), frame]);
  return (
    <div className="log">
      <h2>
        The log
        <small>
          {state.unsynced > 0
            ? `${bytes(state.unsynced)} not confirmed by the disk`
            : 'All of it is confirmed by the disk'}
        </small>
      </h2>
      <p className="hint">
        Each block is a new version of one page. A commit counts once its last block, the light one,
        is there and every checksum before it is right.
      </p>
      <ol>
        {[...commits].map(([commit, list]) => (
          <li key={commit}>
            <span>
              {list.map(([page, , ends], i) => (
                // biome-ignore lint/suspicious/noArrayIndexKey: frames never move
                <i key={i} data-end={ends || undefined} title={`Page ${page}`}>
                  {page}
                </i>
              ))}
            </span>
            <small>commit {commit}</small>
          </li>
        ))}
      </ol>
      {frames.length === 0 && <p className="hint">It is empty. Everything is in the main file.</p>}
    </div>
  );
}
