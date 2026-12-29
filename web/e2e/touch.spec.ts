import { expect, type Locator, test } from '@playwright/test';

test.beforeEach(async ({ page }) => {
  await page.goto('/');
  await expect(page.locator('.card').first()).toBeVisible();
});

/** Moves one or two fingers over an element, as a phone would report it. */
async function drag(on: Locator, fingers: { from: [number, number]; to: [number, number] }[]) {
  await on.evaluate((element, fingers) => {
    const { left, top } = element.getBoundingClientRect();
    const send = (type: string, part: number) => {
      for (const [i, { from, to }] of fingers.entries()) {
        const x = left + from[0] + (to[0] - from[0]) * part;
        const y = top + from[1] + (to[1] - from[1]) * part;
        element.dispatchEvent(
          new PointerEvent(type, {
            pointerId: 100 + i,
            pointerType: 'touch',
            isPrimary: i === 0,
            bubbles: true,
            clientX: x,
            clientY: y,
          }),
        );
      }
    };
    // Only real fingers can be captured.
    element.setPointerCapture = () => {};
    send('pointerdown', 0);
    for (let part = 0.1; part < 1.05; part += 0.1) send('pointermove', part);
    send('pointerup', 1);
  }, fingers);
}

test('a tap on an operator shows its details', async ({ page }) => {
  await page.locator('.card', { hasText: 'Hash Join' }).first().tap();
  await expect(page.locator('.details')).toContainText('Rows passed on');
});

test('fingers move and enlarge the plan', async ({ page }) => {
  const canvas = page.locator('.canvas');
  const card = page.locator('.card').first();
  const before = await card.boundingBox();
  await drag(canvas, [{ from: [200, 200], to: [120, 200] }]);
  const after = await card.boundingBox();
  expect(Math.round((before?.x ?? 0) - (after?.x ?? 0))).toBe(80);
  await drag(canvas, [
    { from: [180, 200], to: [120, 200] },
    { from: [220, 200], to: [280, 200] },
  ]);
  const larger = await card.boundingBox();
  expect(larger?.width).toBeGreaterThan(1.5 * (after?.width ?? 0));
});

test('everything can be reached with a thumb', async ({ page }) => {
  await page.getByRole('button', { name: 'Never slept in a suite' }).tap();
  await expect(page.locator('tbody tr').first()).toBeVisible();
  await page.getByRole('button', { name: 'Storage' }).tap();
  await page.locator('.level button').first().tap();
  await expect(page.locator('.cells button').first()).toBeVisible();
  await page.getByRole('button', { name: 'Transactions', exact: true }).tap();
  await page.locator('.next .primary').tap();
  await expect(page.locator('.said')).toHaveCount(1);
  await page.getByRole('button', { name: 'Crash lab' }).tap();
  await page.getByRole('button', { name: 'Cut the power' }).tap();
  await page.getByRole('button', { name: 'Turn it on again' }).tap();
  await expect(page.locator('[data-verdict]')).toBeVisible();
});
