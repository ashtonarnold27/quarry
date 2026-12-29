export type Point = [number, number];

/** Where the plan lies in its frame, and how large it is. */
export interface View {
  x: number;
  y: number;
  scale: number;
}

export function pan(view: View, from: Point, to: Point): View {
  return { ...view, x: view.x + to[0] - from[0], y: view.y + to[1] - from[1] };
}

/** Makes the plan larger or smaller while one point stays where it is. */
export function zoom(view: View, by: number, [px, py]: Point): View {
  const scale = Math.min(Math.max(view.scale * by, 0.25), 2);
  const ratio = scale / view.scale;
  return { scale, x: px - (px - view.x) * ratio, y: py - (py - view.y) * ratio };
}

const distance = (a: Point, b: Point) => Math.hypot(a[0] - b[0], a[1] - b[1]);
const middle = (a: Point, b: Point): Point => [(a[0] + b[0]) / 2, (a[1] + b[1]) / 2];

/** One of two fingers moves. `corner` is where the frame begins on the page. */
export function pinch(view: View, from: Point, to: Point, other: Point, corner: Point): View {
  const center = middle(to, other);
  const moved = pan(view, middle(from, other), center);
  const by = distance(to, other) / Math.max(distance(from, other), 1);
  return zoom(moved, by, [center[0] - corner[0], center[1] - corner[1]]);
}
