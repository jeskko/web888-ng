// SPDX-License-Identifier: GPL-3.0-or-later
// URLs next to the page. Built with `new URL` against the page's base, never
// by joining strings: a page at `http://rx//` would otherwise turn
// "api/login" into the protocol-relative "//api/login" (host "api").

/** Absolute URL of a server path (relative, e.g. "api/login") next to the
 * page; `base` defaults to the document's base URI. */
export function apiUrl(path: string, base: string = document.baseURI): string {
  return new URL(path, base).href;
}

/** The same page over HTTPS (same host and port, path, query and hash). */
export function httpsUrl(loc: Pick<Location, "host" | "pathname" | "search" | "hash">): string {
  return `https://${loc.host}${loc.pathname}${loc.search}${loc.hash}`;
}

/** `u` if it is an https:// link, otherwise "" (render no link). */
export function httpsOnly(u: string | null | undefined): string {
  return typeof u === "string" && u.startsWith("https://") ? u : "";
}
