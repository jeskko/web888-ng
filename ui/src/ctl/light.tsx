// SPDX-License-Identifier: GPL-3.0-or-later
// The traffic light of a station's chance to be heard here (chance.ts).

import { chanceTitle, chanceWord, type Chance } from "../chance.ts";
import { t } from "../i18n.ts";

export function Light({ chance, word, broadcast }: { chance: Chance | null | undefined; word?: boolean; broadcast?: boolean }) {
  if (!chance)
    return (
      <span class="dim" title={t("Reception here: no forecast")}>
        –
      </span>
    );
  return (
    <span class="light" title={chanceTitle(chance, broadcast)}>
      <span class={`disc ${chance.level}`} role="img" aria-label={chanceWord(chance.level)} />
      {word && (
        <span class="word" aria-hidden="true">
          {" "}
          {chanceWord(chance.level)}
        </span>
      )}
    </span>
  );
}
