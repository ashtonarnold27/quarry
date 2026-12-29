import {
  autocompletion,
  closeBrackets,
  closeBracketsKeymap,
  completionKeymap,
} from '@codemirror/autocomplete';
import { defaultKeymap, history, historyKeymap, indentWithTab } from '@codemirror/commands';
import { SQLDialect, sql } from '@codemirror/lang-sql';
import { bracketMatching, HighlightStyle, syntaxHighlighting } from '@codemirror/language';
import { type Diagnostic, setDiagnostics } from '@codemirror/lint';
import { Compartment, EditorState, Prec } from '@codemirror/state';
import { EditorView, keymap, lineNumbers, placeholder } from '@codemirror/view';
import { tags } from '@lezer/highlight';
import { useEffect, useRef } from 'react';
import type { Schema, SqlError } from '../engine/types';

const dialect = SQLDialect.define({
  keywords:
    'add all alter analyze and as asc begin between by cascade case check checkpoint column commit conflict constraint create cross cube current default delete desc distinct do drop else end escape except exists explain extract filter first following foreign from full group grouping having if ilike immediate in index inner insert intersect into is join key last lateral left like limit natural not nothing null nulls offset on or order outer over partition preceding primary range recursive references release rename restrict returning right rollback rollup row rows savepoint select set sets table then to transaction unbounded union unique update using vacuum values view when where with excluded true false after always any generated groups indexes matched merge new old others stored suggest ties trigger truncate window within',
  types: 'integer int real numeric text varchar boolean date timestamp interval',
  builtin:
    'count sum avg min max string_agg array_agg array_to_string unnest cardinality percentile_cont rank dense_rank row_number lag lead first_value last_value abs round length upper lower substr trim replace coalesce nullif generate_series',
  doubleQuotedStrings: false,
});

const colors = HighlightStyle.define([
  { tag: tags.keyword, color: '#dfd84f' },
  { tag: [tags.string, tags.special(tags.string)], color: '#e39ab3' },
  { tag: [tags.number, tags.bool, tags.null], color: '#e39ab3' },
  { tag: [tags.typeName, tags.standard(tags.name)], color: '#8fb2f5' },
  { tag: tags.comment, color: '#8b857a', fontStyle: 'italic' },
  { tag: [tags.operator, tags.punctuation], color: '#b4ad9f' },
]);

const theme = EditorView.theme(
  {
    '&': { height: '100%', color: 'var(--ink)', backgroundColor: 'transparent' },
    '.cm-scroller': { fontFamily: 'var(--mono)', fontSize: '13.5px', lineHeight: '1.6' },
    '.cm-content': { padding: '14px 0', caretColor: 'var(--accent)' },
    '.cm-line': { padding: '0 16px 0 8px' },
    '.cm-gutters': { backgroundColor: 'transparent', color: 'var(--faint)', border: 'none' },
    '.cm-lineNumbers .cm-gutterElement': { padding: '0 6px 0 14px' },
    '&.cm-focused': { outline: 'none' },
    '&.cm-focused .cm-cursor': { borderLeftColor: 'var(--accent)', borderLeftWidth: '2px' },
    '.cm-selectionBackground, &.cm-focused > .cm-scroller > .cm-selectionLayer .cm-selectionBackground':
      { backgroundColor: 'rgba(223, 216, 79, 0.2)' },
    '&.cm-focused .cm-matchingBracket': { backgroundColor: 'rgba(223, 216, 79, 0.22)' },
    '.cm-placeholder': { color: 'var(--faint)' },
    '.cm-tooltip': {
      backgroundColor: 'var(--raised)',
      border: '1px solid var(--line-strong)',
      borderRadius: '8px',
      overflow: 'hidden',
    },
    '.cm-tooltip-autocomplete > ul': { fontFamily: 'var(--mono)', fontSize: '12.5px' },
    '.cm-tooltip-autocomplete > ul > li': { padding: '4px 10px' },
    '.cm-tooltip-autocomplete > ul > li[aria-selected]': {
      backgroundColor: 'var(--accent)',
      color: 'var(--ground)',
    },
  },
  { dark: true },
);

interface Props {
  value: string;
  label: string;
  schema: Schema | null;
  error?: SqlError | null;
  hint?: string;
  onChange(value: string): void;
  onRun(): void;
}

export function SqlEditor({ value, label, schema, error, hint, onChange, onRun }: Props) {
  const host = useRef<HTMLDivElement>(null);
  const view = useRef<EditorView>(null);
  const language = useRef(new Compartment());
  const latest = useRef({ onChange, onRun });
  latest.current = { onChange, onRun };

  // biome-ignore lint/correctness/useExhaustiveDependencies: later values go in below
  useEffect(() => {
    if (!host.current) return;
    const run = () => {
      latest.current.onRun();
      return true;
    };
    const editor = new EditorView({
      parent: host.current,
      state: EditorState.create({
        doc: value,
        extensions: [
          Prec.highest(keymap.of([{ key: 'Mod-Enter', run }])),
          lineNumbers(),
          history(),
          bracketMatching(),
          closeBrackets(),
          autocompletion({ icons: false }),
          keymap.of([
            ...closeBracketsKeymap,
            ...defaultKeymap,
            ...historyKeymap,
            ...completionKeymap,
            indentWithTab,
          ]),
          language.current.of(sql({ dialect })),
          syntaxHighlighting(colors),
          theme,
          placeholder(hint ?? 'Write SQL here'),
          EditorView.contentAttributes.of({ 'aria-label': label }),
          EditorView.lineWrapping,
          EditorView.updateListener.of((update) => {
            if (update.docChanged) latest.current.onChange(update.state.doc.toString());
          }),
        ],
      }),
    });
    view.current = editor;
    return () => editor.destroy();
  }, []);

  useEffect(() => {
    const editor = view.current;
    if (editor && editor.state.doc.toString() !== value) {
      editor.dispatch({ changes: { from: 0, to: editor.state.doc.length, insert: value } });
    }
  }, [value]);

  useEffect(() => {
    const tables = Object.fromEntries(
      (schema?.tables ?? []).map((t) => [t.name, t.columns.map((c) => c.name)]),
    );
    view.current?.dispatch({
      effects: language.current.reconfigure(sql({ dialect, schema: tables })),
    });
  }, [schema]);

  useEffect(() => {
    const editor = view.current;
    if (!editor) return;
    const marks: Diagnostic[] = [];
    if (error?.span) {
      const end = editor.state.doc.length;
      const from = Math.min(error.span[0], end);
      const to = Math.min(Math.max(error.span[1], from + 1), end);
      marks.push({ from: Math.min(from, to), to, severity: 'error', message: error.message });
    }
    editor.dispatch(setDiagnostics(editor.state, marks));
  }, [error]);

  return <div className="editor" ref={host} />;
}
