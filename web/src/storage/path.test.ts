import { expect, it } from 'vitest';
import type { Tree } from '../engine/types';
import { pathTo } from './path';

it('finds the way to the leaf of a row', () => {
  const page = { cells: 2, used: 0.5, leaf: true, depth: 1, children: [] };
  const tree: Tree = {
    root: 1,
    height: 2,
    pages: [
      { ...page, id: 1, depth: 0, leaf: false, first: '10', last: '20', children: [2, 3, 4] },
      { ...page, id: 2, first: '1', last: '9' },
      { ...page, id: 3, first: '10', last: '19' },
      { ...page, id: 4, first: '20', last: '40' },
    ],
  };
  expect(pathTo(tree, 12)).toEqual([1, 3]);
  expect(pathTo(tree, 20)).toEqual([1, 4]);
  expect(pathTo(tree, 999)).toEqual([1, 4]);
  expect(pathTo(tree, -5)).toEqual([1, 2]);
});
