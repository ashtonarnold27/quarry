export interface Example {
  title: string;
  /** What there is to see. */
  about: string;
  sql: string;
}

export const EXAMPLES: Example[] = [
  {
    title: 'The busiest stations',
    about: 'Three joins. The planner picks their order, whatever order you write.',
    sql: `SELECT s.city, count(*) AS tickets, round(sum(t.price)) AS revenue
FROM tickets t
JOIN trips tr ON tr.id = t.trip
JOIN legs l ON l.id = tr.leg
JOIN stations s ON s.id = l.origin
WHERE t.class = 'suite'
GROUP BY s.city
ORDER BY revenue DESC
LIMIT 8;`,
  },
  {
    title: 'One passenger’s journeys',
    about: 'Indexes find a few rows among 40,000 and read only a handful of pages.',
    sql: `SELECT tr.day, o.city AS origin, d.city AS destination, t.class, t.price
FROM tickets t
JOIN trips tr ON tr.id = t.trip
JOIN legs l ON l.id = tr.leg
JOIN stations o ON o.id = l.origin
JOIN stations d ON d.id = l.destination
WHERE t.passenger = 1234
ORDER BY tr.day;`,
  },
  {
    title: 'Later than usual',
    about: 'The subquery would run once per trip. Quarry turns it into one join.',
    sql: `SELECT n.name, count(*) AS very_late
FROM trips t
JOIN trains n ON n.id = t.train
WHERE t.delay > (
  SELECT 4 * avg(u.delay) FROM trips u WHERE u.train = t.train
)
GROUP BY n.name
ORDER BY very_late DESC;`,
  },
  {
    title: 'Lisbon to Stockholm',
    about:
      'A recursive query walks the network, and an array remembers the way so that no city comes twice.',
    sql: `WITH RECURSIVE route(at, path, minutes, rides) AS (
  SELECT id, ARRAY[city], 0, 0 FROM stations WHERE city = 'Lisbon'
  UNION ALL
  SELECT s.id, r.path || s.city, r.minutes + l.minutes, r.rides + 1
  FROM route r
  JOIN legs l ON l.origin = r.at
  JOIN stations s ON s.id = l.destination
  WHERE r.rides < 10 AND s.city <> ALL (r.path)
)
SELECT r.minutes / 60 AS hours, r.rides, array_to_string(r.path, ' – ') AS path
FROM route r
JOIN stations s ON s.id = r.at
WHERE s.city = 'Stockholm'
ORDER BY r.minutes
LIMIT 5;`,
  },
  {
    title: 'Best month of each operator',
    about: 'Window functions rank rows inside each group.',
    sql: `WITH monthly AS (
  SELECT n.operator, extract(month FROM tr.day) AS month, sum(t.price) AS revenue
  FROM tickets t
  JOIN trips tr ON tr.id = t.trip
  JOIN trains n ON n.id = tr.train
  GROUP BY n.operator, extract(month FROM tr.day)
)
SELECT operator, month, revenue
FROM (
  SELECT operator, month, revenue,
         rank() OVER (PARTITION BY operator ORDER BY revenue DESC) AS place
  FROM monthly
) AS ranked
WHERE place = 1
ORDER BY revenue DESC;`,
  },
  {
    title: 'The last seven days',
    about:
      'A window can span a time, however many rows that is, and a median ignores the odd night.',
    sql: `SELECT day,
       percentile_cont(0.5)
         WITHIN GROUP (ORDER BY delay) AS median,
       round(avg(avg(delay)) OVER week, 1) AS week
FROM trips
GROUP BY day
WINDOW week AS (
  ORDER BY day
  RANGE INTERVAL '6 days' PRECEDING
)
ORDER BY week DESC
LIMIT 10;`,
  },
  {
    title: 'An outer join that is not',
    about: 'The filter drops unmatched rows anyway, so an inner join will do.',
    sql: `SELECT p.name, t.price
FROM passengers p
LEFT JOIN tickets t ON t.passenger = p.id
WHERE t.class = 'suite' AND p.country = 'Norway'
ORDER BY t.price DESC
LIMIT 10;`,
  },
  {
    title: 'An index is missing',
    about: 'Reads all 40,000 tickets to find a few. Improve tells which index would help.',
    sql: `SELECT t.id, p.name, t.class, t.price
FROM tickets t
JOIN passengers p ON p.id = t.passenger
WHERE t.booked = '2025-03-01'
ORDER BY t.price DESC;`,
  },
  {
    title: 'Never slept in a suite',
    about: 'NOT EXISTS becomes an anti join.',
    sql: `SELECT p.country, count(*) AS passengers
FROM passengers p
WHERE NOT EXISTS (
  SELECT 1 FROM tickets t
  WHERE t.passenger = p.id AND t.class = 'suite'
)
GROUP BY p.country
ORDER BY passengers DESC;`,
  },
  {
    title: 'Sales with subtotals',
    about: 'ROLLUP groups three ways in one pass: by both, by operator, and all.',
    sql: `SELECT CASE WHEN grouping(n.operator) = 1 THEN 'All' ELSE n.operator END AS operator,
       coalesce(t.class, 'Total') AS class,
       count(*) AS tickets, round(sum(t.price)) AS revenue
FROM tickets t
JOIN trips tr ON tr.id = t.trip
JOIN trains n ON n.id = tr.train
GROUP BY ROLLUP (n.operator, t.class)
ORDER BY grouping(n.operator), n.operator, grouping(t.class), revenue DESC;`,
  },
  {
    title: 'Two worst nights of each train',
    about: 'LATERAL runs a query once for every train, and an index keeps each run short.',
    sql: `CREATE INDEX IF NOT EXISTS trips_late ON trips (train, delay) WHERE delay > 60;

SELECT n.name, worst.day, worst.delay
FROM trains n
CROSS JOIN LATERAL (
  SELECT t.day, t.delay FROM trips t
  WHERE t.train = n.id AND t.delay > 60
  ORDER BY t.delay DESC
  LIMIT 2
) AS worst
ORDER BY worst.delay DESC;`,
  },
  {
    title: 'The next page',
    about: 'Two values compare as one, so page 200 costs no more than page 1.',
    sql: `SELECT day, id, train, delay
FROM trips
WHERE (day, id) > ('2025-06-01', 3320)
ORDER BY day, id
LIMIT 10;`,
  },
  {
    title: 'Break a rule',
    about: 'The second change breaks a foreign key, so the whole statement is undone.',
    sql: `UPDATE trips SET delay = 0
WHERE day = '2025-06-01' AND delay > 0
RETURNING id, train, day;

DELETE FROM stations WHERE city = 'Vienna';`,
  },
];
