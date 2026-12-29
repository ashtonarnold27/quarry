import { useEffect } from 'react';
import { CrashView } from './crash/CrashView';
import { QueryView } from './query/QueryView';
import { StorageView } from './storage/StorageView';
import { useStore } from './store/store';
import { TransactionsView } from './transactions/TransactionsView';
import { DropZone } from './ui/DropZone';
import { TopBar } from './ui/TopBar';

let started = false;

export function App() {
  const view = useStore((s) => s.view);
  const problem = useStore((s) => s.problem);

  useEffect(() => {
    if (started) return;
    started = true;
    const { load, execute } = useStore.getState();
    void load('night-trains').then(() => {
      // Only a question may run by itself.
      if (/^\s*(select|with)\b/i.test(useStore.getState().sql)) void execute();
    });
  }, []);

  return (
    <div className="app">
      <TopBar />
      {problem && (
        <div className="problem" role="alert">
          <span>{problem}</span>
          <button type="button" onClick={() => void useStore.getState().load('night-trains')}>
            Start again with the sample
          </button>
        </div>
      )}
      <main>
        {view === 'query' && <QueryView />}
        {view === 'storage' && <StorageView />}
        {view === 'transactions' && <TransactionsView />}
        {view === 'crash' && <CrashView />}
      </main>
      <DropZone />
    </div>
  );
}
