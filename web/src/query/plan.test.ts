import { describe, expect, it } from 'vitest';
import type { PlanNode, Sketch, Stats, TraceEvent } from '../engine/types';
import { CARD, layout, misjudged, momentAt, ownTime } from './layout';
import { lines } from './Rewrites';

function node(id: number, children: PlanNode[] = [], stats: Partial<Stats> = {}): PlanNode {
  return {
    id,
    name: 'Table Scan',
    detail: '',
    filter: null,
    role: null,
    rows: 10,
    cost: 1,
    columns: [],
    stats: { rows: 10, loops: 1, cut: 0, time: 0, hits: 0, misses: 0, jumped: 0, ...stats },
    children,
  };
}

describe('layout', () => {
  it('puts a parent above the middle of its inputs, without overlaps', () => {
    const { nodes, width } = layout(node(0, [node(1, [node(2), node(3)]), node(4)]));
    const at = (id: number) => nodes.find((n) => n.node.id === id);
    expect(at(1)?.x).toBe(((at(2)?.x ?? 0) + (at(3)?.x ?? 0)) / 2);
    expect(at(0)?.x).toBe(((at(1)?.x ?? 0) + (at(4)?.x ?? 0)) / 2);
    expect((at(4)?.x ?? 0) - (at(3)?.x ?? 0)).toBeGreaterThan(CARD.width);
    expect(width).toBe((at(4)?.x ?? 0) + CARD.width);
  });
});

describe('measurements', () => {
  it('leaves the time of the inputs out', () => {
    expect(ownTime(node(0, [node(1, [], { time: 3 })], { time: 5 }))).toBe(2);
  });

  it('compares the estimate with the rows of one run', () => {
    expect(misjudged(node(0, [], { rows: 1000, loops: 100 }))).toBe(1);
    expect(misjudged(node(0, [], { rows: 1000 }))).toBe(100);
    expect(misjudged(node(0, [], { rows: 0 }))).toBe(10);
    expect(misjudged(node(0, [], { rows: 0, loops: 0 }))).toBe(1);
    expect(misjudged(node(0, [], { rows: 1, cut: 1 }))).toBe(1);
    expect(misjudged(node(0, [], { rows: 100, cut: 1 }))).toBe(10);
  });

  it('replays events up to a point', () => {
    const events: TraceEvent[] = [[1, 7, true], [1, ['a']], [0, ['a']], [1]];
    expect(momentAt(events, 2, 2)).toMatchObject({
      rows: [0, 1],
      pages: [0, 1],
      done: [false, false],
    });
    expect(momentAt(events, 4, 2)).toMatchObject({ rows: [1, 1], done: [false, true] });
  });
});

describe('rewrites', () => {
  const sketch = (name: string, ...children: Sketch[]): Sketch => ({ name, detail: '', children });

  it('marks only lines that the plan before did not have', () => {
    const before = sketch('Filter', sketch('Join', sketch('Scan'), sketch('Scan')));
    const after = sketch(
      'Join',
      sketch('Filter', sketch('Scan')),
      sketch('Filter', sketch('Scan')),
    );
    expect(lines(after, before).map((l) => [l.name, l.isNew])).toEqual([
      ['Join', false],
      ['Filter', false],
      ['Scan', false],
      ['Filter', true],
      ['Scan', false],
    ]);
    expect(lines(before, null).some((l) => l.isNew)).toBe(false);
  });
});
