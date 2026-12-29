import { expect, it } from 'vitest';
import { linkTo, sharedSql } from './share';

it('leads back to the same text', () => {
  const page = 'https://example.com/quarry/?a=1';
  for (const sql of ['SELECT 1', "SELECT '\u00fc \u{1f686} >>>???' -- \n;", '']) {
    const link = linkTo(sql, `${page}#sql=old`);
    expect(link.startsWith(`${page}#sql=`)).toBe(true);
    expect(link.slice(page.length + 1)).toMatch(/^[\w=-]*$/);
    expect(sharedSql(link)).toBe(sql);
  }
});

it('ignores links that make no sense', () => {
  expect(sharedSql('https://example.com/')).toBeNull();
  expect(sharedSql('https://example.com/#sql=%%%')).toBeNull();
  expect(sharedSql('https://example.com/#sql=_w')).toBeNull();
});
