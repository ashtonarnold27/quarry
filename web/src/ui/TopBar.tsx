import { Database, Download, FilePlus2, FolderOpen, TrainFront } from 'lucide-react';
import { useEffect, useRef, useState } from 'react';
import { ask } from '../engine/client';
import { useStore, type View } from '../store/store';

const VIEWS: { id: View; name: string }[] = [
  { id: 'query', name: 'Query' },
  { id: 'storage', name: 'Storage' },
  { id: 'transactions', name: 'Transactions' },
  { id: 'crash', name: 'Crash lab' },
];

export function TopBar() {
  const view = useStore((s) => s.view);
  return (
    <header className="topbar">
      <a className="brand" href="./" aria-label="Quarry">
        <svg viewBox="0 0 26 26" aria-hidden="true">
          <path d="M2 18h22v6H2z" />
          <path d="M2 10h14v6H2z" />
          <path d="M2 2h8v6H2z" />
          <path d="m18 10 6 0v6h-6z" opacity="0.35" />
        </svg>
        Quarry
      </a>
      <nav aria-label="Views">
        {VIEWS.map(({ id, name }) => (
          <button
            type="button"
            key={id}
            aria-current={view === id ? 'page' : undefined}
            onClick={() => useStore.getState().show(id)}
          >
            {name}
          </button>
        ))}
      </nav>
      <DatabaseMenu />
    </header>
  );
}

function DatabaseMenu() {
  const [open, setOpen] = useState(false);
  const box = useRef<HTMLDivElement>(null);
  const file = useRef<HTMLInputElement>(null);
  const store = useStore.getState();

  useEffect(() => {
    if (!open) return;
    const close = (event: Event) => {
      const outside = !box.current?.contains(event.target as Node);
      if (outside || (event as KeyboardEvent).key === 'Escape') setOpen(false);
    };
    window.addEventListener('pointerdown', close);
    window.addEventListener('keydown', close);
    return () => {
      window.removeEventListener('pointerdown', close);
      window.removeEventListener('keydown', close);
    };
  }, [open]);

  const save = async () => {
    try {
      const content = await ask('export');
      const link = document.createElement('a');
      link.href = URL.createObjectURL(new Blob([content as Uint8Array<ArrayBuffer>]));
      link.download = 'playground.quarry';
      link.click();
      setTimeout(() => URL.revokeObjectURL(link.href), 10_000);
    } catch (error) {
      useStore.setState({ problem: error instanceof Error ? error.message : String(error) });
    }
  };

  const choose = (action: () => unknown) => () => {
    setOpen(false);
    action();
  };

  return (
    <div className="menu" ref={box}>
      <button
        type="button"
        aria-expanded={open}
        aria-haspopup="menu"
        onClick={() => setOpen(!open)}
      >
        <Database size={15} aria-hidden="true" />
        Database
      </button>
      {open && (
        <div role="menu" className="menu-items">
          <button type="button" role="menuitem" onClick={choose(() => store.load('night-trains'))}>
            <TrainFront size={16} aria-hidden="true" />
            <span>
              Night trains
              <small>The sample, as it was at the start</small>
            </span>
          </button>
          <button type="button" role="menuitem" onClick={choose(() => store.load('empty'))}>
            <FilePlus2 size={16} aria-hidden="true" />
            <span>
              New database
              <small>Empty, for your own tables</small>
            </span>
          </button>
          <button type="button" role="menuitem" onClick={choose(() => file.current?.click())}>
            <FolderOpen size={16} aria-hidden="true" />
            <span>
              Open a file
              <small>It stays on your computer</small>
            </span>
          </button>
          <button type="button" role="menuitem" onClick={choose(save)}>
            <Download size={16} aria-hidden="true" />
            <span>
              Save as a file
              <small>The command line opens it too</small>
            </span>
          </button>
        </div>
      )}
      <input
        ref={file}
        type="file"
        hidden
        accept=".quarry"
        onChange={async (event) => {
          const chosen = event.target.files?.[0];
          event.target.value = '';
          if (chosen) await store.openFile(new Uint8Array(await chosen.arrayBuffer()));
        }}
      />
    </div>
  );
}
