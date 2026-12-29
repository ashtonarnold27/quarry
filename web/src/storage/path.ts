import type { Tree } from '../engine/types';

/** The way from the root to the leaf that would hold a row. */
export function pathTo(tree: Tree, rowid: number): number[] {
  const byId = new Map(tree.pages.map((p) => [p.id, p]));
  const leaves = tree.pages.filter((p) => p.leaf && p.first !== null);
  const leaf = leaves.findLast((p) => Number(p.first) <= rowid) ?? leaves[0];
  if (!leaf) return [tree.root];
  const path = [leaf.id];
  for (;;) {
    const child = path[0] as number;
    const parent = tree.pages.find((p) => p.children.includes(child));
    if (!parent || !byId.has(parent.id)) return path;
    path.unshift(parent.id);
  }
}
