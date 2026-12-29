import { expect, it } from 'vitest';
import { type Point, pinch, type View, zoom } from './camera';

/** The point of the plan that lies under a point of the frame. */
const under = (view: View, [x, y]: Point) => [(x - view.x) / view.scale, (y - view.y) / view.scale];

it('zooms around a point, within limits', () => {
  const view = { x: 10, y: 20, scale: 1 };
  expect(under(zoom(view, 1.5, [100, 100]), [100, 100])).toEqual(under(view, [100, 100]));
  expect(zoom(view, 100, [0, 0]).scale).toBe(2);
});

it('keeps both fingers on what they touched', () => {
  const view = { x: 0, y: 0, scale: 1 };
  const corner: Point = [50, 50];
  const [from, to, other]: Point[] = [
    [100, 100],
    [60, 100],
    [140, 100],
  ];
  const next = pinch(view, from as Point, to as Point, other as Point, corner);
  expect(next.scale).toBe(2);
  expect(under(next, [10, 50])).toEqual(under(view, [50, 50]));
  expect(under(next, [90, 50])).toEqual(under(view, [90, 50]));
});
