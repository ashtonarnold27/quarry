import { ChevronRight, KeyRound, Link2, Plus } from 'lucide-react';
import { useState } from 'react';
import type { Table } from '../engine/types';
import { useStore } from '../store/store';
import { pickFiles } from '../ui/files';
import { count } from '../ui/format';
import { EXAMPLES } from './examples';

export function Sidebar() {
  const schema = useStore((s) => s.schema);
  const sql = useStore((s) => s.sql);
  const { setSql, execute } = useStore.getState();
  const isSample = schema?.tables.some((t) => t.name === 'tickets');
  return (
    <aside className="sidebar">
      {isSample && (
        <section>
          <h2>Try</h2>
          <ul className="examples">
            {EXAMPLES.map((example) => (
              <li key={example.title}>
                <button
                  type="button"
                  aria-pressed={sql === example.sql}
                  onClick={() => {
                    setSql(example.sql);
                    void execute(example.sql);
                  }}
                >
                  {example.title}
                  <small>{example.about}</small>
                </button>
              </li>
            ))}
          </ul>
        </section>
      )}
      <section>
        <h2>Tables</h2>
        {schema && schema.tables.length === 0 && (
          <p className="hint">None yet. CREATE TABLE makes one, and so does a CSV file.</p>
        )}
        <ul className="tables">
          {schema?.tables.map((table) => (
            <TableItem key={table.name} table={table} />
          ))}
          {schema?.views.map((view) => (
            <li key={view.name} className="view-item" title={view.sql}>
              {view.name}
              <small>view</small>
            </li>
          ))}
        </ul>
        <button type="button" className="add" onClick={() => pickFiles('.csv,.tsv,.txt')}>
          <Plus size={13} aria-hidden="true" />
          Add a CSV file
        </button>
      </section>
    </aside>
  );
}

function TableItem({ table }: { table: Table }) {
  const [open, setOpen] = useState(false);
  return (
    <li>
      <button type="button" aria-expanded={open} onClick={() => setOpen(!open)}>
        <ChevronRight size={13} aria-hidden="true" />
        {table.name}
        <small>{count(table.rows)}</small>
      </button>
      {open && (
        <ul className="columns">
          {table.columns.map((column) => (
            <li key={column.name}>
              <span>{column.name}</span>
              {column.key && <KeyRound size={11} aria-label="primary key" />}
              {column.parent && <Link2 size={12} aria-label={`refers to ${column.parent}`} />}
              <small>{column.type.toLowerCase()}</small>
            </li>
          ))}
          {table.indexes
            .filter((index) => !index.automatic)
            .map((index) => (
              <li key={index.name} className="index">
                index on {index.columns}
                {index.filter && <> where {index.filter}</>}
              </li>
            ))}
          {table.triggers.map((trigger) => (
            <li key={trigger.name} className="index" title={trigger.sql}>
              trigger {trigger.name}
            </li>
          ))}
        </ul>
      )}
    </li>
  );
}
