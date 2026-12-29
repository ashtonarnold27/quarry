export interface Move {
  session: 0 | 1;
  sql: string;
  /** What to notice once it ran. */
  note: string;
}

export interface Scenario {
  title: string;
  about: string;
  moves: Move[];
}

const TOTAL = 'SELECT sum(balance) AS total FROM accounts';

export const SCENARIOS: Scenario[] = [
  {
    title: 'Readers never wait',
    about: 'A transaction sees the database as it was when it began.',
    moves: [
      {
        session: 0,
        sql: 'BEGIN',
        note: 'Session A remembers which commit is the newest. That is its snapshot.',
      },
      { session: 0, sql: TOTAL, note: 'Three accounts with 100 each.' },
      {
        session: 1,
        sql: 'UPDATE accounts SET balance = balance + 50 WHERE id = 1',
        note: 'Session B writes new versions of the pages to the log. It did not have to wait for A.',
      },
      {
        session: 0,
        sql: TOTAL,
        note: 'Still 300. A skips page versions that are newer than its snapshot.',
      },
      { session: 0, sql: 'COMMIT', note: 'A gives up its snapshot.' },
      { session: 0, sql: TOTAL, note: 'Now A sees what B did.' },
    ],
  },
  {
    title: 'No update gets lost',
    about: 'Two sessions read the same balance, and both want to change it.',
    moves: [
      { session: 0, sql: 'BEGIN', note: 'A takes its snapshot.' },
      {
        session: 0,
        sql: 'SELECT balance FROM accounts WHERE id = 1',
        note: 'A reads 100 and plans to pay in 10.',
      },
      {
        session: 1,
        sql: 'UPDATE accounts SET balance = balance - 30 WHERE id = 1',
        note: 'Meanwhile B takes out 30 and commits.',
      },
      {
        session: 0,
        sql: 'UPDATE accounts SET balance = 110 WHERE id = 1',
        note: 'If this were allowed, the 30 that B took would be back. A read something that is no longer true, so it must start again.',
      },
      { session: 0, sql: 'ROLLBACK', note: 'A starts over.' },
      {
        session: 0,
        sql: 'UPDATE accounts SET balance = balance + 10 WHERE id = 1 RETURNING balance',
        note: 'On a fresh snapshot it works, and both changes count.',
      },
    ],
  },
  {
    title: 'One writer at a time',
    about: 'Many can read together, but only one can write.',
    moves: [
      { session: 0, sql: 'BEGIN', note: 'A begins.' },
      {
        session: 0,
        sql: 'UPDATE accounts SET balance = 0 WHERE id = 2',
        note: 'With its first change A takes the only permit to write.',
      },
      {
        session: 1,
        sql: 'UPDATE accounts SET balance = 500 WHERE id = 3',
        note: 'B is turned away at once. It could never deadlock with A.',
      },
      {
        session: 1,
        sql: 'SELECT owner, balance FROM accounts',
        note: 'B can still read. It does not see what A has not committed.',
      },
      { session: 0, sql: 'COMMIT', note: 'A returns the permit.' },
      {
        session: 1,
        sql: 'UPDATE accounts SET balance = 500 WHERE id = 3',
        note: 'Now it is B’s turn.',
      },
    ],
  },
  {
    title: 'All or nothing',
    about: 'A statement that fails halfway leaves no trace.',
    moves: [
      { session: 0, sql: 'BEGIN', note: 'A begins.' },
      {
        session: 0,
        sql: 'UPDATE accounts SET balance = balance - 20 WHERE id = 1',
        note: 'This works, and is not committed yet.',
      },
      {
        session: 0,
        sql: 'UPDATE accounts SET balance = balance - 40 * id',
        note: 'Ada and Grace could pay, but Edsger cannot pay 120. So nobody pays.',
      },
      {
        session: 0,
        sql: 'SELECT owner, balance FROM accounts',
        note: 'Only the failed statement was undone. The change before it is still there.',
      },
      { session: 0, sql: 'ROLLBACK', note: 'And this undoes the rest.' },
      {
        session: 0,
        sql: 'SELECT owner, balance FROM accounts',
        note: 'As if nothing had happened.',
      },
    ],
  },
];
