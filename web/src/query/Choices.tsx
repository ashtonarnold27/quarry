import { Check } from 'lucide-react';
import type { Alternative } from '../engine/types';
import { useStore } from '../store/store';
import { cost, plural } from '../ui/format';

const ABILITIES = [
  'Simplify',
  'Decorrelate',
  'Push down',
  'Prune',
  'Reorder joins',
  'Index scans',
  'Hash joins',
  'Merge joins',
  'Index joins',
];
/** Of many losers, the cheapest say the most. */
const MOST = 6;

function group(alternatives: Alternative[]): [string, Alternative[]][] {
  const groups = new Map<string, Alternative[]>();
  for (const alternative of alternatives) {
    const list = groups.get(alternative.subject);
    if (list) list.push(alternative);
    else groups.set(alternative.subject, [alternative]);
  }
  return [...groups]
    .filter(([, list]) => list.length > 1)
    .map(([subject, list]) => [subject, [...list].sort((a, b) => a.cost - b.cost)]);
}

export function Choices({ alternatives }: { alternatives: Alternative[] }) {
  const off = useStore((s) => s.off);
  const groups = group(alternatives);
  // The decisions that made it into the plan come first.
  groups.sort((a, b) => Number(b[1].some((x) => x.chosen)) - Number(a[1].some((x) => x.chosen)));
  return (
    <div className="choices">
      <fieldset>
        <legend>Take an ability away from the planner and see what it does without it</legend>
        {ABILITIES.map((name, bit) => (
          <label key={name}>
            <input
              type="checkbox"
              checked={!((off >> bit) & 1)}
              onChange={() => useStore.getState().toggle(bit)}
            />
            {name}
          </label>
        ))}
      </fieldset>
      {groups.length === 0 && <p className="hint">There was only one way to run this.</p>}
      {groups.map(([subject, list]) => (
        <Decision key={subject} subject={subject} list={list} />
      ))}
    </div>
  );
}

function Decision({ subject, list }: { subject: string; list: Alternative[] }) {
  const chosen = list.find((a) => a.chosen);
  const best = list.slice(0, MOST);
  const shown = chosen && !best.includes(chosen) ? [chosen, ...best.slice(0, MOST - 1)] : best;
  const most = Math.max(...shown.map((a) => a.cost), 1);
  return (
    <section className="decision">
      <h3>
        {subject}
        {!chosen && <small>not part of the best plan</small>}
      </h3>
      <ul>
        {shown.map((a, i) => (
          // biome-ignore lint/suspicious/noArrayIndexKey: two plans can read the same
          <li key={i} data-chosen={a.chosen || undefined}>
            <span className="what">
              {a.chosen && <Check size={13} aria-label="chosen" />}
              <b>{a.name}</b> {a.detail}
            </span>
            <span className="bar">
              <span style={{ width: `${Math.max((a.cost / most) * 100, 0.5)}%` }} />
            </span>
            <span className="cost">{cost(a.cost)}</span>
          </li>
        ))}
      </ul>
      {list.length > shown.length && (
        <p className="hint">and {plural(list.length - shown.length, 'costlier plan')}</p>
      )}
    </section>
  );
}
