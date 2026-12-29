import { Maximize, Pause, Play, RotateCcw, SkipForward } from 'lucide-react';
import { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import type { PlanNode, Report, TraceEvent } from '../engine/types';
import { count, plural, time } from '../ui/format';
import { type Point, pan, pinch, zoom } from './camera';
import {
  CARD,
  family,
  flatten,
  layout,
  type Moment,
  misjudged,
  momentAt,
  ownTime,
  type Placed,
} from './layout';

const SPEEDS = [2, 10, 60, 400];
/** Estimates further off than this are pointed out. */
const FAR_OFF = 10;

export function PlanGraph({ report }: { report: Report }) {
  const placed = useMemo(() => layout(report.plan), [report]);
  const nodes = useMemo(() => flatten(report.plan), [report]);
  const [selected, setSelected] = useState<number | null>(null);
  const replay = useReplay(report.events);
  const moment = useMemo(
    () =>
      replay.at === null ? null : momentAt(report.events, Math.floor(replay.at), nodes.length),
    [report, nodes, replay.at],
  );
  const total = report.plan.stats?.time ?? 0;
  const node = nodes.find((n) => n.id === selected);

  return (
    <div className="plan">
      <div className="stage">
        <Canvas width={placed.width} height={placed.height}>
          <Edges
            placed={placed.nodes}
            moment={moment}
            events={report.events}
            at={replay.at}
            speed={replay.speed}
          />
          {placed.nodes.map((p) => (
            <Card
              key={p.node.id}
              placed={p}
              total={total}
              moment={moment}
              isSelected={p.node.id === selected}
              onSelect={() => setSelected(p.node.id === selected ? null : p.node.id)}
            />
          ))}
        </Canvas>
        {node && <Details node={node} onClose={() => setSelected(null)} />}
      </div>
      {report.events.length > 0 && (
        <ReplayBar replay={replay} events={report.events} nodes={nodes} moment={moment} />
      )}
    </div>
  );
}

// The canvas, which can be dragged and zoomed.

function Canvas({
  width,
  height,
  children,
}: {
  width: number;
  height: number;
  children: React.ReactNode;
}) {
  const box = useRef<HTMLDivElement>(null);
  const [view, setView] = useState({ x: 0, y: 0, scale: 1 });
  const moved = useRef(false);
  const fingers = useRef(new Map<number, Point>());
  const dragged = useRef(0);

  const fitView = useCallback(() => {
    const element = box.current;
    if (!element) return;
    const { clientWidth, clientHeight } = element;
    const scale = Math.min((clientWidth - 48) / width, (clientHeight - 40) / height, 1);
    const readable = Math.max(scale, 0.55);
    setView({
      x: Math.max((clientWidth - width * readable) / 2, 24),
      y: Math.max((clientHeight - height * readable) / 2, 20),
      scale: readable,
    });
  }, [width, height]);

  useEffect(() => {
    const element = box.current;
    if (!element) return;
    const watch = new ResizeObserver(() => {
      if (!moved.current) fitView();
    });
    watch.observe(element);
    const wheel = (event: WheelEvent) => {
      event.preventDefault();
      moved.current = true;
      const { left, top } = element.getBoundingClientRect();
      const [px, py]: Point = [event.clientX - left, event.clientY - top];
      setView((v) => {
        if (!event.ctrlKey && !event.metaKey) {
          return { ...v, x: v.x - event.deltaX, y: v.y - event.deltaY };
        }
        return zoom(v, Math.exp(-event.deltaY / 300), [px, py]);
      });
    };
    element.addEventListener('wheel', wheel, { passive: false });
    return () => {
      watch.disconnect();
      element.removeEventListener('wheel', wheel);
    };
  }, [fitView]);

  return (
    <div
      className="canvas"
      ref={box}
      onPointerDown={(e) => {
        if ((e.target as Element).closest('.fit')) return;
        fingers.current.set(e.pointerId, [e.clientX, e.clientY]);
        if (fingers.current.size === 1) dragged.current = 0;
      }}
      onPointerMove={(e) => {
        const before = fingers.current.get(e.pointerId);
        if (!before) return;
        const now: Point = [e.clientX, e.clientY];
        dragged.current += Math.hypot(now[0] - before[0], now[1] - before[1]);
        // A press that trembles is still a press on a card.
        if (dragged.current < 5) return;
        e.currentTarget.setPointerCapture(e.pointerId);
        moved.current = true;
        fingers.current.set(e.pointerId, now);
        const other = [...fingers.current].find(([id]) => id !== e.pointerId)?.[1];
        const { left, top } = e.currentTarget.getBoundingClientRect();
        setView((v) => (other ? pinch(v, before, now, other, [left, top]) : pan(v, before, now)));
      }}
      onPointerUp={(e) => fingers.current.delete(e.pointerId)}
      // The browser takes the finger back when it scrolls the page.
      onPointerCancel={(e) => fingers.current.delete(e.pointerId)}
      onClickCapture={(e) => {
        if (dragged.current >= 5) e.stopPropagation();
        dragged.current = 0;
      }}
    >
      <div
        className="sheet"
        style={{
          width,
          height,
          transform: `translate(${view.x}px, ${view.y}px) scale(${view.scale})`,
        }}
      >
        {children}
      </div>
      <button
        type="button"
        className="fit"
        aria-label="Fit the plan"
        title="Fit the plan. Ctrl and wheel zooms."
        onClick={() => {
          moved.current = false;
          fitView();
        }}
      >
        <Maximize size={15} aria-hidden="true" />
      </button>
    </div>
  );
}

// Edges carry rows from an operator up to the one that asked for them.

function curve(from: Placed, to: Placed): [number, number][] {
  const x1 = from.x + CARD.width / 2;
  const x2 = to.x + CARD.width / 2;
  const y2 = to.y + CARD.height;
  const bend = (from.y - y2) / 2;
  return [
    [x1, from.y],
    [x1, from.y - bend],
    [x2, y2 + bend],
    [x2, y2],
  ];
}

function along(points: [number, number][], t: number): [number, number] {
  const [a, b, c, d] = points as [
    [number, number],
    [number, number],
    [number, number],
    [number, number],
  ];
  const s = 1 - t;
  const mix = (i: 0 | 1) =>
    s * s * s * a[i] + 3 * s * s * t * b[i] + 3 * s * t * t * c[i] + t * t * t * d[i];
  return [mix(0), mix(1)];
}

function Edges({
  placed,
  moment,
  events,
  at,
  speed,
}: {
  placed: Placed[];
  moment: Moment | null;
  events: TraceEvent[];
  at: number | null;
  speed: number;
}) {
  const byId = new Map(placed.map((p) => [p.node.id, p]));
  const most = Math.max(...placed.map((p) => p.node.stats?.rows ?? 0), 1);
  const dots: { key: number; x: number; y: number }[] = [];
  if (at !== null) {
    // A dot needs a third of a second to its parent.
    const flight = Math.max(speed / 3, 1);
    for (let i = Math.max(Math.floor(at - flight), 0); i < Math.min(at, events.length); i++) {
      const event = events[i];
      if (event?.length !== 2) continue;
      const from = byId.get(event[0]);
      const to = from?.parent == null ? undefined : byId.get(from.parent);
      if (!from || !to) continue;
      const [x, y] = along(curve(from, to), Math.min((at - i) / flight, 1));
      dots.push({ key: i, x, y });
    }
  }
  return (
    <svg className="edges" aria-hidden="true">
      {placed.map((p) => {
        const parent = p.parent === null ? undefined : byId.get(p.parent);
        if (!parent) return null;
        const rows = p.node.stats?.rows ?? 0;
        const [a, b, c, d] = curve(p, parent);
        // Rows differ by orders of magnitude, and so the width follows the logarithm.
        const width = 1.5 + 8 * (Math.log1p(rows) / Math.log1p(most));
        const shown = moment ? (moment.rows[p.node.id] ?? 0) : rows;
        return (
          <g key={p.node.id} data-idle={shown === 0 || undefined}>
            <path d={`M${a} C${b} ${c} ${d}`} strokeWidth={width} />
            {p.node.stats && (
              <text
                x={(a?.[0] ?? 0) + (parent.x > p.x ? -10 : 10)}
                y={p.y - 9}
                textAnchor={parent.x > p.x ? 'end' : 'start'}
              >
                {count(shown)}
              </text>
            )}
          </g>
        );
      })}
      {dots.map((dot) => (
        <circle key={dot.key} cx={dot.x} cy={dot.y} r={5} />
      ))}
    </svg>
  );
}

function Card({
  placed,
  total,
  moment,
  isSelected,
  onSelect,
}: {
  placed: Placed;
  total: number;
  moment: Moment | null;
  isSelected: boolean;
  onSelect(): void;
}) {
  const { node, x, y } = placed;
  const own = ownTime(node);
  const share = total > 0 ? own / total : 0;
  const active = moment?.last?.[0] === node.id;
  const off = misjudged(node);
  const never = node.stats?.loops === 0;
  return (
    <button
      type="button"
      className="card"
      data-family={family(node.name)}
      data-active={active || undefined}
      data-done={moment?.done[node.id] || undefined}
      data-never={never || undefined}
      aria-pressed={isSelected}
      style={{ left: x, top: y, width: CARD.width, height: CARD.height }}
      onClick={onSelect}
    >
      <span className="name">
        <i />
        {node.name}
        {node.role && <em>subquery</em>}
      </span>
      <span className="detail">{node.detail || node.filter || ' '}</span>
      <span className="facts">
        {moment ? (
          <span>
            {plural(moment.rows[node.id] ?? 0, 'row')}
            {(moment.pages[node.id] ?? 0) > 0 && `, ${plural(moment.pages[node.id] ?? 0, 'page')}`}
          </span>
        ) : never ? (
          <span>never needed</span>
        ) : node.stats ? (
          <>
            <span>{time(own)}</span>
            {off >= FAR_OFF && <span className="off">guess {count(Math.round(off))}× off</span>}
          </>
        ) : (
          <span>about {plural(Math.round(node.rows), 'row')}</span>
        )}
      </span>
      <span className="share" style={{ width: `${share * 100}%` }} />
    </button>
  );
}

function Details({ node, onClose }: { node: PlanNode; onClose(): void }) {
  const { stats } = node;
  return (
    <div className="details">
      <h3>
        {node.name}
        <button type="button" onClick={onClose}>
          Close
        </button>
      </h3>
      {node.role && <p>{node.role}</p>}
      {node.detail && <code>{node.detail}</code>}
      {node.filter && (
        <p>
          Then keeps rows where <code>{node.filter}</code>
        </p>
      )}
      <dl>
        <dt>Rows expected</dt>
        <dd>{count(Math.round(node.rows))}</dd>
        {stats && (
          <>
            <dt>Rows passed on</dt>
            <dd>
              {count(stats.rows)}
              {stats.loops > 1 && ` in ${plural(stats.loops, 'run')}`}
              {stats.cut > 0 && stats.cut === stats.loops && ', then nobody wanted more'}
            </dd>
            {stats.jumped > 0 && (
              <>
                <dt>Change of plan</dt>
                <dd>looked up {plural(stats.jumped, 'key')} instead of reading everything</dd>
              </>
            )}
            <dt>Time, with inputs</dt>
            <dd>{time(stats.time)}</dd>
            <dt>Pages read</dt>
            <dd>
              {count(stats.hits + stats.misses)}
              {stats.misses > 0 && `, ${count(stats.misses)} from the file`}
            </dd>
          </>
        )}
        <dt>Cost, with inputs</dt>
        <dd>{count(node.cost)}</dd>
        {node.columns.length > 0 && (
          <>
            <dt>Columns</dt>
            <dd>{node.columns.join(', ')}</dd>
          </>
        )}
      </dl>
    </div>
  );
}

// The replay of what each operator did, in order.

interface Replay {
  /** Events so far, with a fraction while it plays, or null when it is over. */
  at: number | null;
  playing: boolean;
  speed: number;
  setSpeed(speed: number): void;
  seek(at: number | null): void;
  toggle(): void;
}

function useReplay(events: TraceEvent[]): Replay {
  const [at, setAt] = useState<number | null>(null);
  const [playing, setPlaying] = useState(false);
  const [speed, setSpeed] = useState(10);

  useEffect(() => {
    if (!playing) return;
    let before = performance.now();
    let frame = requestAnimationFrame(function tick(now) {
      const passed = Math.min(now - before, 100) / 1000;
      before = now;
      setAt((t) => Math.min((t ?? 0) + passed * speed, events.length));
      frame = requestAnimationFrame(tick);
    });
    return () => cancelAnimationFrame(frame);
  }, [playing, speed, events]);

  useEffect(() => {
    if (at !== null && at >= events.length) setPlaying(false);
  }, [at, events]);

  return {
    at,
    playing,
    speed,
    setSpeed,
    seek: (to) => {
      setPlaying(false);
      setAt(to);
    },
    toggle: () => {
      if (!playing && (at === null || at >= events.length)) setAt(0);
      setPlaying(!playing);
    },
  };
}

function ReplayBar({
  replay,
  events,
  nodes,
  moment,
}: {
  replay: Replay;
  events: TraceEvent[];
  nodes: PlanNode[];
  moment: Moment | null;
}) {
  const step = Math.floor(replay.at ?? events.length);
  return (
    <div className="replay">
      <button type="button" className="primary" onClick={replay.toggle}>
        {replay.playing ? (
          <Pause size={14} fill="currentColor" aria-hidden="true" />
        ) : (
          <Play size={14} fill="currentColor" aria-hidden="true" />
        )}
        {replay.playing ? 'Pause' : 'Replay'}
      </button>
      <button
        type="button"
        aria-label="One step"
        title="One step"
        onClick={() => replay.seek(Math.min(replay.at === null ? 1 : step + 1, events.length))}
      >
        <SkipForward size={15} aria-hidden="true" />
      </button>
      <button
        type="button"
        aria-label="Back to the totals"
        title="Back to the totals"
        disabled={replay.at === null}
        onClick={() => replay.seek(null)}
      >
        <RotateCcw size={15} aria-hidden="true" />
      </button>
      <input
        type="range"
        aria-label="Step"
        min={0}
        max={events.length}
        value={step}
        onChange={(event) => replay.seek(Number(event.target.value))}
      />
      <select
        aria-label="Speed"
        value={replay.speed}
        onChange={(event) => replay.setSpeed(Number(event.target.value))}
      >
        {SPEEDS.map((speed) => (
          <option key={speed} value={speed}>
            {speed} steps a second
          </option>
        ))}
      </select>
      <p>{moment ? tell(moment.last, nodes) : `${plural(events.length, 'step')} recorded`}</p>
    </div>
  );
}

function tell(event: TraceEvent | null, nodes: PlanNode[]): string {
  if (!event) return 'Nothing has happened yet';
  const name = nodes.find((n) => n.id === event[0])?.name ?? 'An operator';
  if (event.length === 1) return `${name} is done`;
  if (event.length === 3) {
    return `${name} reads page ${event[1]}${event[2] ? '' : ' from the file'}`;
  }
  return `${name} passes on (${event[1].map((v) => v ?? 'null').join(', ')})`;
}
