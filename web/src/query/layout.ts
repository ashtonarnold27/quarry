import type { PlanNode, TraceEvent } from '../engine/types';

export const CARD = { width: 216, height: 80 };
const GAP = { x: 22, y: 42 };

export interface Placed {
  node: PlanNode;
  x: number;
  y: number;
  parent: number | null;
}

export interface Layout {
  nodes: Placed[];
  width: number;
  height: number;
}

/** Places a plan as a tree, inputs below. Every parent sits above the middle
 * of its inputs. */
export function layout(root: PlanNode): Layout {
  const nodes: Placed[] = [];
  let right = 0;
  let deepest = 0;
  const place = (node: PlanNode, depth: number, parent: number | null): number => {
    deepest = Math.max(deepest, depth);
    const placed: Placed = { node, x: 0, y: depth * (CARD.height + GAP.y), parent };
    nodes.push(placed);
    if (node.children.length === 0) {
      placed.x = right;
      right += CARD.width + GAP.x;
      return placed.x;
    }
    const middles = node.children.map((child) => place(child, depth + 1, node.id));
    placed.x = ((middles[0] ?? 0) + (middles.at(-1) ?? 0)) / 2;
    return placed.x;
  };
  place(root, 0, null);
  return {
    nodes,
    width: Math.max(right - GAP.x, CARD.width),
    height: deepest * (CARD.height + GAP.y) + CARD.height,
  };
}

export function flatten(node: PlanNode): PlanNode[] {
  return [node, ...node.children.flatMap(flatten)];
}

/** The time that an operator took itself, without its inputs. */
export function ownTime(node: PlanNode): number {
  const inputs = node.children.reduce((sum, child) => sum + (child.stats?.time ?? 0), 0);
  return Math.max((node.stats?.time ?? 0) - inputs, 0);
}

/** How far the estimate was off, as a factor of 1 or more. Estimates are per
 * loop, and so is the number that they are held against. An operator that was
 * stopped early proves only that there were at least so many rows. */
export function misjudged(node: PlanNode): number {
  if (!node.stats || node.stats.loops === 0) return 1;
  const real = Math.max(node.stats.rows / node.stats.loops, 1);
  const guess = Math.max(node.rows, 1);
  return Math.max(real / guess, node.stats.cut > 0 ? 1 : guess / real);
}

export type Family = 'read' | 'combine' | 'shape' | 'plain';

/** Operators that do the same kind of work look alike. */
export function family(name: string): Family {
  if (/scan|lookup|values|series|working|index only|min|max/i.test(name)) return 'read';
  if (/join|loop|union|intersect|except|recursive/i.test(name)) return 'combine';
  if (/aggregate|sort|top|window|distinct|group/i.test(name)) return 'shape';
  return 'plain';
}

export interface Moment {
  /** Rows passed on so far, by operator. */
  rows: number[];
  pages: number[];
  done: boolean[];
  /** The event that just happened. */
  last: TraceEvent | null;
}

/** What the plan looked like after the first `count` events. */
export function momentAt(events: TraceEvent[], count: number, operators: number): Moment {
  const moment: Moment = {
    rows: Array(operators).fill(0),
    pages: Array(operators).fill(0),
    done: Array(operators).fill(false),
    last: events[count - 1] ?? null,
  };
  for (const event of events.slice(0, count)) {
    const op = event[0];
    if (event.length === 1) moment.done[op] = true;
    else if (event.length === 3) moment.pages[op] = (moment.pages[op] ?? 0) + 1;
    else moment.rows[op] = (moment.rows[op] ?? 0) + 1;
  }
  return moment;
}
