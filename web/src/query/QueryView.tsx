import { Play, Square } from 'lucide-react';
import { useEffect, useState } from 'react';
import { useStore } from '../store/store';
import { SqlEditor } from '../ui/SqlEditor';
import { Journey } from './Journey';
import { Results } from './Results';
import { Sidebar } from './Sidebar';

/** True once something has been running for a while, so that nothing flickers. */
function useSlow(running: boolean): boolean {
  const [slow, setSlow] = useState(false);
  useEffect(() => {
    if (!running) return;
    const timer = setTimeout(() => setSlow(true), 300);
    return () => {
      clearTimeout(timer);
      setSlow(false);
    };
  }, [running]);
  return slow;
}

export function QueryView() {
  const sql = useStore((s) => s.sql);
  const schema = useStore((s) => s.schema);
  const loading = useStore((s) => s.loading);
  const slow = useSlow(useStore((s) => s.running));
  const run = useStore((s) => s.run);
  const error = useStore((s) => (s.sql === s.ranSql ? s.run?.results[s.shown]?.error : null));
  const { setSql, execute, stop } = useStore.getState();
  return (
    <div className="query">
      <Sidebar />
      <section className="work" aria-label="SQL">
        <div className="write">
          <SqlEditor
            label="SQL"
            value={sql}
            schema={schema}
            error={error ?? null}
            onChange={setSql}
            onRun={() => void execute()}
          />
          {slow && !loading ? (
            <button type="button" className="run stop" onClick={stop}>
              <Square size={12} fill="currentColor" aria-hidden="true" />
              Stop
            </button>
          ) : (
            <button type="button" className="run" disabled={loading} onClick={() => void execute()}>
              <Play size={14} fill="currentColor" aria-hidden="true" />
              Run
              <kbd>{navigator.platform.startsWith('Mac') ? '⌘' : 'Ctrl'} ↵</kbd>
            </button>
          )}
        </div>
        {run ? <Results /> : <p className="empty">Results appear here.</p>}
      </section>
      <Journey />
    </div>
  );
}
