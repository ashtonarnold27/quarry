import { Link, Play, Square } from 'lucide-react';
import { useEffect, useState } from 'react';
import { useStore } from '../store/store';
import { SqlEditor } from '../ui/SqlEditor';
import { Journey } from './Journey';
import { Results } from './Results';
import { Sidebar } from './Sidebar';
import { linkTo } from './share';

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

function ShareButton({ sql }: { sql: string }) {
  const [said, setSaid] = useState('');
  useEffect(() => {
    if (!said) return;
    const timer = setTimeout(() => setSaid(''), 2500);
    return () => clearTimeout(timer);
  }, [said]);
  const share = async () => {
    const link = linkTo(sql);
    try {
      await navigator.clipboard.writeText(link);
      setSaid('Link copied');
    } catch {
      // Not every browser lets a page do that.
      history.replaceState(null, '', link);
      setSaid('The link is in the address bar');
    }
  };
  return (
    <button type="button" className="link" title="Copy a link to this query" onClick={share}>
      <Link size={14} aria-hidden="true" />
      <span aria-live="polite">{said || 'Share'}</span>
    </button>
  );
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
          <div className="actions">
            <ShareButton sql={sql} />
            {slow && !loading ? (
              <button type="button" className="run stop" onClick={stop}>
                <Square size={12} fill="currentColor" aria-hidden="true" />
                Stop
              </button>
            ) : (
              <button
                type="button"
                className="run"
                disabled={loading}
                onClick={() => void execute()}
              >
                <Play size={14} fill="currentColor" aria-hidden="true" />
                Run
                <kbd>{navigator.platform.startsWith('Mac') ? '⌘' : 'Ctrl'} ↵</kbd>
              </button>
            )}
          </div>
        </div>
        {run ? <Results /> : <p className="empty">Results appear here.</p>}
      </section>
      <Journey />
    </div>
  );
}
