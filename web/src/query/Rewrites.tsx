import { useState } from 'react';
import type { Sketch, Step } from '../engine/types';

interface Line {
  depth: number;
  name: string;
  detail: string;
  /** Whether the step before had no such line. */
  isNew: boolean;
}

/** The plan as indented lines, compared with the one before. */
export function lines(plan: Sketch, before: Sketch | null): Line[] {
  const text = (s: Sketch) => `${s.name} ${s.detail}`;
  const known = new Map<string, number>();
  const collect = (s: Sketch) => {
    known.set(text(s), (known.get(text(s)) ?? 0) + 1);
    s.children.forEach(collect);
  };
  if (before) collect(before);
  const out: Line[] = [];
  const walk = (s: Sketch, depth: number) => {
    const left = known.get(text(s)) ?? 0;
    known.set(text(s), left - 1);
    out.push({ depth, name: s.name, detail: s.detail, isNew: before !== null && left <= 0 });
    for (const child of s.children) walk(child, depth + 1);
  };
  walk(plan, 0);
  return out;
}

export function Rewrites({ steps }: { steps: Step[] }) {
  const [chosen, setChosen] = useState(steps.length - 1);
  const at = Math.min(chosen, steps.length - 1);
  const step = steps[at];
  if (!step) return null;
  const before = steps[at - 1];
  return (
    <div className="rewrites">
      <ol>
        {steps.map((s, i) => (
          <li key={s.name}>
            <button type="button" aria-pressed={i === at} onClick={() => setChosen(i)}>
              {s.name}
            </button>
          </li>
        ))}
      </ol>
      <div className="rewritten">
        <p>{step.about}</p>
        <div className="sketch">
          {lines(step.plan, before?.plan ?? null).map((line, i) => (
            <div
              // biome-ignore lint/suspicious/noArrayIndexKey: lines are never reordered
              key={i}
              data-new={line.isNew || undefined}
              style={{ paddingLeft: `${line.depth * 20 + 12}px` }}
            >
              <b>{line.name}</b> {line.detail}
            </div>
          ))}
        </div>
        {before && <p className="hint">Marked lines are new since “{before.name}”.</p>}
      </div>
    </div>
  );
}
