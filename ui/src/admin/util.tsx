// SPDX-License-Identifier: GPL-3.0-or-later
// Small helpers the admin pages share.

import type { ComponentChildren } from "preact";
import { useEffect, useRef, useState } from "preact/hooks";
import { t, tn } from "../i18n.ts";

/** Call `f` now and every `ms` while mounted. */
export function usePoll(f: () => Promise<void>, ms: number) {
  const ref = useRef(f);
  ref.current = f;
  useEffect(() => {
    let stop = false;
    let timer: number | undefined;
    const run = async () => {
      await ref.current().catch(() => {});
      if (!stop) timer = window.setTimeout(run, ms);
    };
    void run();
    return () => {
      stop = true;
      clearTimeout(timer);
    };
  }, [ms]);
}

/** How long ago a Unix time was: "12 s", "5 min", "2 h 3 min". */
export function ago(unixS: number): string {
  const s = Math.max(0, Date.now() / 1000 - unixS);
  if (s < 60) return `${s.toFixed(0)} s`;
  if (s < 3600) return `${(s / 60).toFixed(0)} min`;
  return `${Math.floor(s / 3600)} h ${Math.floor((s % 3600) / 60)} min`;
}


/** The top of Status and Clock: how things are in a sentence, a line of
 * facts, and what needs a look (each a list item). */
export function Health({ title, bad, problems, facts, children }: { title: string; bad?: boolean; problems: (string | false | null | undefined)[]; facts?: string; children?: ComponentChildren }) {
  const list = problems.filter(Boolean);
  return (
    <div class="health">
      <div>
        <h2 class={bad || list.length ? "warn" : ""}>{title}</h2>
        {facts && <p class="dim">{facts}</p>}
        {list.length > 0 && (
          <ul class="warn" role="status">
            {list.map((p, i) => (
              <li key={i}>{p}</li>
            ))}
          </ul>
        )}
      </div>
      {children}
    </div>
  );
}

/** A long list cut to its first `n`, with a button for the rest. */
export function useSome<T>(list: T[], n: number): [T[], ComponentChildren] {
  const [all, setAll] = useState(false);
  // one more isn't worth a button
  if (list.length <= n + 1) return [list, null];
  return [
    all ? list : list.slice(0, n),
    <button class="all" aria-expanded={all} onClick={() => setAll(!all)}>
      {all ? t("Show fewer") : tn("Show {n} more", "Show {n} more", list.length - n)}
    </button>,
  ];
}
