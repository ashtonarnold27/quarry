/** A link to a query holds its whole text, because there is no server that
 * could remember it. The part behind the # never leaves the browser. */

const KEY = '#sql=';

export function linkTo(sql: string, page = location.href): string {
  const bytes = new TextEncoder().encode(sql);
  const text = btoa(String.fromCharCode(...bytes));
  const safe = text.replaceAll('+', '-').replaceAll('/', '_').replace(/=+$/, '');
  return page.replace(/#.*/s, '') + KEY + safe;
}

/** The query that a link leads to, if there is one. */
export function sharedSql(page = globalThis.location?.href ?? ''): string | null {
  const at = page.indexOf(KEY);
  if (at < 0) return null;
  try {
    const text = page
      .slice(at + KEY.length)
      .replaceAll('-', '+')
      .replaceAll('_', '/');
    const bytes = Uint8Array.from(atob(text), (c) => c.charCodeAt(0));
    return new TextDecoder('utf-8', { fatal: true }).decode(bytes);
  } catch {
    return null;
  }
}
