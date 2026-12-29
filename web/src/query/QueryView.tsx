import { Play } from 'lucide-react';
import { useStore } from '../store/store';
import { SqlEditor } from '../ui/SqlEditor';
import { Journey } from './Journey';
import { Results } from './Results';
import { Sidebar } from './Sidebar';

export function QueryView() {
  const sql = useStore((s) => s.sql);
  const schema = useStore((s) => s.schema);
  const busy = useStore((s) => s.running || s.loading);
  const run = useStore((s) => s.run);
  const error = useStore((s) => (s.sql === s.ranSql ? s.run?.results[s.shown]?.error : null));
  const { setSql, execute } = useStore.getState();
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
          <button type="button" className="run" disabled={busy} onClick={() => void execute()}>
            <Play size={14} fill="currentColor" aria-hidden="true" />
            Run
            <kbd>{navigator.platform.startsWith('Mac') ? '⌘' : 'Ctrl'} ↵</kbd>
          </button>
        </div>
        {run ? <Results /> : <p className="empty">Results appear here.</p>}
      </section>
      <Journey />
    </div>
  );
}
