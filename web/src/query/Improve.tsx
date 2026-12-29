import { CircleCheck } from 'lucide-react';
import type { Suggestion } from '../engine/types';
import { useStore } from '../store/store';
import { bytes, cost, time } from '../ui/format';

/** Indexes that would help, and what one did after it was made. */
export function Improve() {
  const suggestions = useStore((s) => s.suggestions);
  const made = useStore((s) => s.made);
  const now = useStore((s) => s.run?.results[s.shown]?.time);
  return (
    <div className="improve">
      {made && now !== undefined && (
        <div className="made">
          <CircleCheck size={17} aria-hidden="true" />
          <div>
            <p>
              The index is there. The query took {time(made.before)} without it and {time(now)} with
              it.
            </p>
            <code>{made.sql}</code>
          </div>
        </div>
      )}
      {suggestions.length > 0 ? (
        <>
          <p className="about">
            The planner was shown indexes that do not exist and asked again how it would run the
            query. {suggestions.length === 1 ? 'This one' : 'These'} would help most.
          </p>
          {suggestions.map((suggestion) => (
            <Idea key={suggestion.sql} suggestion={suggestion} />
          ))}
        </>
      ) : (
        <p className="about">
          {made ? 'No other index' : 'No new index'} would make this query much cheaper.
        </p>
      )}
    </div>
  );
}

function Idea({ suggestion }: { suggestion: Suggestion }) {
  const running = useStore((s) => s.running);
  const { sql, before, after, kb } = suggestion;
  return (
    <section className="idea">
      <code>{sql}</code>
      <dl>
        {[
          { name: 'Cost now', value: before },
          { name: 'With it', value: after },
        ].map(({ name, value }) => (
          <div key={name}>
            <dt>{name}</dt>
            <dd className="bar">
              <span style={{ width: `${Math.max((value / before) * 100, 0.5)}%` }} />
            </dd>
            <dd className="cost">{cost(value)}</dd>
          </div>
        ))}
      </dl>
      <div className="make">
        <button
          type="button"
          className="run"
          disabled={running}
          onClick={() => void useStore.getState().make(suggestion)}
        >
          Create it and run again
        </button>
        <small>It would take about {bytes(kb * 1024)}, and a little time at every change.</small>
      </div>
    </section>
  );
}
