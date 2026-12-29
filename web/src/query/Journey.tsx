import { useState } from 'react';
import type { Report } from '../engine/types';
import { useStore } from '../store/store';
import { count, plural, time } from '../ui/format';
import { Choices } from './Choices';
import { flatten } from './layout';
import { PlanGraph } from './PlanGraph';
import { Rewrites } from './Rewrites';

type Stage = 'rewrite' | 'choose' | 'run';

/** How a query got from text to rows. */
export function Journey() {
  const [stage, setStage] = useState<Stage>('run');
  const run = useStore((s) => s.run);
  const result = useStore((s) => s.run?.results[s.shown]);
  const report = result?.report;

  if (!run || !report) {
    return (
      <section className="journey" aria-label="How it ran">
        <p className="empty">
          {run
            ? 'This statement has no plan. Queries and changes to rows do.'
            : 'Run a query to see how it is rewritten, planned and executed.'}
        </p>
      </section>
    );
  }
  const stages: { id: Stage; name: string; fact: string }[] = [
    {
      id: 'rewrite',
      name: 'Rewrite',
      fact: plural(report.steps.length - 1, 'change'),
    },
    {
      id: 'choose',
      name: 'Choose',
      fact: `${plural(report.alternatives.length, 'plan')} weighed`,
    },
    { id: 'run', name: 'Run', fact: ran(report) },
  ];
  return (
    <section className="journey" aria-label="How it ran">
      <div className="stages" role="tablist" aria-label="Stages">
        <div className="parsed">
          Parse
          <small>{time(run.parsing)}</small>
        </div>
        {stages.map(({ id, name, fact }) => (
          <button
            type="button"
            role="tab"
            key={id}
            aria-selected={stage === id}
            onClick={() => setStage(id)}
          >
            {name}
            <small>{fact}</small>
          </button>
        ))}
      </div>
      {stage === 'rewrite' && <Rewrites steps={report.steps} />}
      {stage === 'choose' && <Choices alternatives={report.alternatives} />}
      {stage === 'run' && <PlanGraph key={result?.sql} report={report} />}
    </section>
  );
}

function ran(report: Report): string {
  const pages = flatten(report.plan).reduce(
    (sum, node) => sum + (node.stats ? node.stats.hits + node.stats.misses : 0),
    0,
  );
  const ms = report.plan.stats?.time;
  return ms === undefined ? 'not run' : `${time(ms)}, ${count(pages)} pages`;
}
