import { expect, type Page, test } from '@playwright/test';
import { EXAMPLES } from '../src/query/examples';
import { SCENARIOS } from '../src/transactions/scenarios';

const problems: string[] = [];

test.beforeEach(async ({ page }) => {
  problems.length = 0;
  page.on('pageerror', (error) => problems.push(error.message));
  page.on('console', (m) => m.type() === 'error' && problems.push(m.text()));
  await page.goto('/');
  await expect(page.locator('.card').first()).toBeVisible();
});

test.afterEach(() => expect(problems).toEqual([]));

async function write(page: Page, sql: string) {
  await page.getByRole('textbox', { name: 'SQL' }).fill(sql);
  await page.keyboard.press('Control+Enter');
}

test('every example runs and shows its plan', async ({ page }) => {
  for (const example of EXAMPLES.slice(0, -1)) {
    await page.getByRole('button', { name: example.title }).click();
    await expect(page.locator('.summary')).toContainText('row');
    await expect(page.locator('tbody tr').first()).toBeVisible();
    await expect(page.locator('.card').first()).toBeVisible();
  }
  await page.getByRole('button', { name: EXAMPLES.at(-1)?.title }).click();
  await expect(page.getByRole('alert')).toContainText('still refer');
});

test('a mistake is explained and marked in the text', async ({ page }) => {
  await write(page, 'SELECT cty FROM stations');
  await expect(page.getByRole('alert')).toContainText('there is no column cty');
  await expect(page.getByRole('alert')).toContainText('did you mean city?');
  await expect(page.locator('.cm-lintRange-error')).toHaveText('cty');
});

test('the planner explains itself and can lose an ability', async ({ page }) => {
  await write(page, 'SELECT count(*) FROM trips t JOIN trains n ON n.id = t.train');
  await expect(page.locator('tbody')).toHaveText('8000');
  await expect(page.locator('.card', { hasText: 'Hash Join' })).toBeVisible();
  await page.getByRole('tab', { name: /Choose/ }).click();
  await page.getByLabel('Hash joins').uncheck();
  await page.getByRole('tab', { name: /Run/ }).click();
  await expect(page.locator('.card', { hasText: 'Hash Join' })).toBeHidden();
  await expect(page.locator('tbody')).toHaveText('8000');
  await page.getByRole('tab', { name: /Rewrite/ }).click();
  await expect(page.locator('.sketch')).toContainText('Scan');
});

test('a query that never ends can be stopped, and changes stay', async ({ page }) => {
  await write(page, 'CREATE TABLE kept (x INTEGER); INSERT INTO kept VALUES (7)');
  await expect(page.locator('.tables')).toContainText('kept');
  await write(
    page,
    'WITH RECURSIVE r(n) AS (SELECT 1 UNION ALL SELECT n + 1 FROM r) SELECT count(*) FROM r',
  );
  await page.getByRole('button', { name: 'Stop' }).click();
  await expect(page.getByRole('alert')).toContainText('Stopped');
  await write(page, 'SELECT x FROM kept');
  await expect(page.locator('tbody')).toHaveText('7');
});

test('a query that wants too much memory ends with an error', async ({ page }) => {
  await write(page, 'SELECT * FROM tickets a CROSS JOIN tickets b');
  await expect(page.getByRole('alert')).toContainText('512 MB', { timeout: 20_000 });
  await write(page, 'SELECT 1 + 1');
  await expect(page.locator('tbody')).toHaveText('2');
});

test('a run can be replayed step by step', async ({ page }) => {
  await write(page, 'SELECT city FROM stations LIMIT 2');
  await expect(page.locator('tbody tr')).toHaveCount(2);
  await page.getByRole('button', { name: 'One step' }).click();
  await expect(page.locator('.replay p')).toContainText('reads page');
  await page.getByLabel('Speed').selectOption('60');
  await page.getByRole('button', { name: 'Replay' }).click();
  await expect(page.locator('.replay p')).toContainText('is done');
});

test('storage leads to the page of a row', async ({ page }) => {
  await page.getByRole('button', { name: 'Storage' }).click();
  await page.getByLabel('Find row').fill('31415');
  await expect(page.locator('[data-path]')).toHaveCount(3);
  await expect(page.locator('.cells [aria-pressed=true]')).toContainText('31415');
  await expect(page.locator('.hex [data-marked]').first()).toBeVisible();
});

test('each transaction story ends as told', async ({ page }) => {
  await page.getByRole('button', { name: 'Transactions' }).click();
  const endings = ['350', '80', '1 row changed', '100'];
  for (const [i, scenario] of SCENARIOS.entries()) {
    await page.getByRole('button', { name: scenario.title }).click();
    await expect(page.locator('.said')).toHaveCount(0);
    for (const [j, move] of scenario.moves.entries()) {
      await page.locator('.next .primary').click();
      await expect(page.locator('.said')).toHaveCount(j + 1);
      await expect(page.locator('.said').last()).toContainText(move.note);
    }
    await expect(page.locator('.said').last()).toContainText(endings[i] ?? '');
  }
});

test('transfers survive a power cut', async ({ page }) => {
  await page.getByRole('button', { name: 'Crash lab' }).click();
  for (const moment of ['0', '1', '2']) {
    await page.getByRole('button', { name: 'Send money' }).click();
    await page.getByLabel('Moment of the power cut').selectOption(moment);
    await page.getByRole('button', { name: 'Cut the power' }).click();
    await page.getByRole('button', { name: 'Turn it on again' }).click();
    await expect(page.locator('[data-verdict]')).toHaveText(
      'Every reported transfer is there, and the accounts still hold 600.',
    );
  }
});

test('a database can be saved and opened again', async ({ page }) => {
  await write(page, "CREATE TABLE notes (body TEXT); INSERT INTO notes VALUES ('hello')");
  await expect(page.locator('.tables')).toContainText('notes');
  await page.getByRole('button', { name: 'Database' }).click();
  const [download] = await Promise.all([
    page.waitForEvent('download'),
    page.getByRole('menuitem', { name: /Save/ }).click(),
  ]);
  const path = await download.path();
  await page.getByRole('button', { name: 'Database' }).click();
  await page.getByRole('menuitem', { name: /New database/ }).click();
  await expect(page.locator('.tables')).not.toContainText('notes');
  await page.locator('input[type=file]').setInputFiles(path);
  await expect(page.locator('.tables')).toContainText('notes');
  await write(page, 'SELECT * FROM notes');
  await expect(page.locator('tbody')).toHaveText('hello');
});

test('nothing is cut off on a phone', async ({ page }) => {
  await page.setViewportSize({ width: 390, height: 844 });
  for (const name of ['Query', 'Storage', 'Transactions', 'Crash lab']) {
    await page.getByRole('button', { name, exact: true }).click();
    const width = await page.evaluate(() => document.documentElement.scrollWidth);
    expect(width).toBe(390);
  }
});
